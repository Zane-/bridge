//! Persistent SQLite operations for first-class approval/decision cards and forum thread follows.

use bridge_core::{
    ApprovalFilter, ApprovalOption, ApprovalOptionInput, ApprovalProofPolicy, ApprovalRequest,
    ApprovalState, BridgeError, BridgeResult, CreateApproval, DEFAULT_APPROVAL_TTL_SECS,
    DecideApproval, MAX_APPROVAL_TTL_SECS, MIN_APPROVAL_TTL_SECS, PostMessage, ProofDecision,
    ThreadFollow, is_expired, now_rfc3339, now_utc, rfc3339_after_secs_from,
};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params, params_from_iter};
use uuid::Uuid;

use crate::approval_proofs;
use crate::helpers::{map_sqlite_err, parse_stored_enum, require_non_empty, usize_to_i64};
use crate::messages::{PostedMessageOutcome, insert_message_in_tx};

const APPROVAL_COLUMNS: &str = "
    id, project_slug, channel, message_seq, requester_id, action_kind, title, target,
    details, options_json, option_specs_json, state, decision, decision_approved,
    decision_note, decided_by, decided_at, used_at, used_by, expires_at, created_at, updated_at
";

const MAX_APPROVAL_OPTIONS: usize = 6;
const MAX_OPTION_LABEL_CHARS: usize = 80;
const MAX_ACTION_KIND_CHARS: usize = 80;
const MAX_TITLE_CHARS: usize = 200;
const MAX_TARGET_CHARS: usize = 400;

fn is_forbidden_char(ch: char) -> bool {
    ch.is_control() || matches!(ch, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

fn validate_single_line(field: &str, raw: &str, max_chars: usize) -> BridgeResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BridgeError::InvalidInput(format!(
            "'{field}' must not be empty"
        )));
    }
    if trimmed.chars().any(is_forbidden_char) {
        return Err(BridgeError::InvalidInput(format!(
            "'{field}' must be single-line and must not contain control characters"
        )));
    }
    if trimmed.chars().count() > max_chars {
        return Err(BridgeError::InvalidInput(format!(
            "'{field}' exceeds maximum length of {max_chars} characters"
        )));
    }
    Ok(trimmed.to_string())
}

fn escape_backticks(value: &str) -> String {
    value.replace('`', "\\`")
}

fn sanitize_single_line_for_audit(value: &str) -> String {
    let collapsed: String = value
        .chars()
        .map(|ch| {
            if matches!(ch, '\r' | '\n' | '\t') {
                ' '
            } else if is_forbidden_char(ch) {
                '\0'
            } else {
                ch
            }
        })
        .filter(|&ch| ch != '\0')
        .collect();
    escape_backticks(collapsed.trim())
}

fn derive_legacy_option_specs(labels: &[String]) -> Vec<ApprovalOption> {
    labels
        .iter()
        .map(|label| ApprovalOption {
            label: label.clone(),
            approves: label.eq_ignore_ascii_case("approve"),
        })
        .collect()
}

fn row_to_approval(row: &Row<'_>) -> BridgeResult<ApprovalRequest> {
    let options_json: String = row
        .get(9)
        .map_err(|err| map_sqlite_err("read approvals.options_json", &err))?;
    let options: Vec<String> = serde_json::from_str(&options_json)
        .map_err(|err| BridgeError::Storage(format!("corrupt approvals.options_json: {err}")))?;
    let specs_json: String = row
        .get(10)
        .map_err(|err| map_sqlite_err("read approvals.option_specs_json", &err))?;
    let mut option_specs: Vec<ApprovalOption> =
        serde_json::from_str(&specs_json).map_err(|err| {
            BridgeError::Storage(format!("corrupt approvals.option_specs_json: {err}"))
        })?;
    if option_specs.is_empty() && !options.is_empty() {
        option_specs = derive_legacy_option_specs(&options);
    }
    let state_raw: String = row
        .get(11)
        .map_err(|err| map_sqlite_err("read approvals.state", &err))?;
    let decision_approved_raw: Option<i64> = row
        .get(13)
        .map_err(|err| map_sqlite_err("read approvals.decision_approved", &err))?;
    Ok(ApprovalRequest {
        id: row
            .get(0)
            .map_err(|err| map_sqlite_err("read approvals.id", &err))?,
        project_slug: row
            .get(1)
            .map_err(|err| map_sqlite_err("read approvals.project_slug", &err))?,
        channel: row
            .get(2)
            .map_err(|err| map_sqlite_err("read approvals.channel", &err))?,
        message_seq: row
            .get(3)
            .map_err(|err| map_sqlite_err("read approvals.message_seq", &err))?,
        requester_id: row
            .get(4)
            .map_err(|err| map_sqlite_err("read approvals.requester_id", &err))?,
        action_kind: row
            .get(5)
            .map_err(|err| map_sqlite_err("read approvals.action_kind", &err))?,
        title: row
            .get(6)
            .map_err(|err| map_sqlite_err("read approvals.title", &err))?,
        target: row
            .get(7)
            .map_err(|err| map_sqlite_err("read approvals.target", &err))?,
        details: row
            .get(8)
            .map_err(|err| map_sqlite_err("read approvals.details", &err))?,
        options,
        option_specs,
        state: parse_stored_enum::<ApprovalState>("approvals.state", &state_raw)?,
        decision: row
            .get(12)
            .map_err(|err| map_sqlite_err("read approvals.decision", &err))?,
        decision_approved: decision_approved_raw.map(|v| v != 0),
        decision_note: row
            .get(14)
            .map_err(|err| map_sqlite_err("read approvals.decision_note", &err))?,
        decided_by: row
            .get(15)
            .map_err(|err| map_sqlite_err("read approvals.decided_by", &err))?,
        decided_at: row
            .get(16)
            .map_err(|err| map_sqlite_err("read approvals.decided_at", &err))?,
        used_at: row
            .get(17)
            .map_err(|err| map_sqlite_err("read approvals.used_at", &err))?,
        used_by: row
            .get(18)
            .map_err(|err| map_sqlite_err("read approvals.used_by", &err))?,
        expires_at: row
            .get(19)
            .map_err(|err| map_sqlite_err("read approvals.expires_at", &err))?,
        created_at: row
            .get(20)
            .map_err(|err| map_sqlite_err("read approvals.created_at", &err))?,
        updated_at: row
            .get(21)
            .map_err(|err| map_sqlite_err("read approvals.updated_at", &err))?,
        proof: None,
    })
}

fn fetch_approval_by_id(conn: &Connection, id: &str) -> BridgeResult<Option<ApprovalRequest>> {
    let sql = format!("SELECT {APPROVAL_COLUMNS} FROM approvals WHERE id = ?1");
    conn.query_row(&sql, params![id], |row| Ok(row_to_approval(row)))
        .optional()
        .map_err(|err| map_sqlite_err("query approval by id", &err))?
        .transpose()
}

/// Strictly evaluates whether `expires_at` is expired; unreadable timestamps fail closed.
fn check_expired_strict(expires_at: Option<&str>, now: jiff::Timestamp) -> BridgeResult<bool> {
    let Some(exp) = expires_at else {
        return Ok(false);
    };
    is_expired(exp, now).map_err(|err| {
        BridgeError::Conflict(format!(
            "approval expiry timestamp '{exp}' is unreadable; refusing action ({err})"
        ))
    })
}

fn expire_due_approvals(conn: &Connection) -> BridgeResult<()> {
    let now_ts = now_utc();
    let now = now_rfc3339();
    let mut stmt = conn
        .prepare("SELECT id, expires_at FROM approvals WHERE state = 'pending' AND expires_at IS NOT NULL")
        .map_err(|err| map_sqlite_err("prepare expire_due_approvals", &err))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|err| map_sqlite_err("query pending approvals for expiry", &err))?;

    let mut expired_ids = Vec::new();
    for row in rows {
        let (id, exp) = row.map_err(|err| map_sqlite_err("decode approval expiry", &err))?;
        // Fail closed: both past timestamps and corrupt timestamps expire the pending card.
        if is_expired(&exp, now_ts).unwrap_or(true) {
            expired_ids.push(id);
        }
    }
    for id in expired_ids {
        conn.execute(
            "UPDATE approvals SET state = 'expired', updated_at = ?1 WHERE id = ?2 AND state = 'pending'",
            params![now, id],
        )
        .map_err(|err| map_sqlite_err("mark approval expired", &err))?;
    }
    Ok(())
}

fn normalize_options(raw: &[ApprovalOptionInput]) -> BridgeResult<Vec<ApprovalOption>> {
    if raw.is_empty() {
        return Ok(vec![
            ApprovalOption {
                label: "Approve".to_string(),
                approves: true,
            },
            ApprovalOption {
                label: "Reject".to_string(),
                approves: false,
            },
        ]);
    }
    let mut specs: Vec<ApprovalOption> = Vec::with_capacity(raw.len());
    for entry in raw {
        let spec = match entry {
            ApprovalOptionInput::Structured(opt) => ApprovalOption {
                label: validate_single_line("option.label", &opt.label, MAX_OPTION_LABEL_CHARS)?,
                approves: opt.approves,
            },
            ApprovalOptionInput::Label(label) => {
                let clean = validate_single_line("option", label, MAX_OPTION_LABEL_CHARS)?;
                if clean.eq_ignore_ascii_case("approve") {
                    ApprovalOption {
                        label: clean,
                        approves: true,
                    }
                } else if clean.eq_ignore_ascii_case("reject") {
                    ApprovalOption {
                        label: clean,
                        approves: false,
                    }
                } else {
                    return Err(BridgeError::InvalidInput(format!(
                        "custom approval option '{clean}' must explicitly declare 'approves: true|false' (pass {{\"label\": \"{clean}\", \"approves\": true|false}})"
                    )));
                }
            }
        };
        if specs
            .iter()
            .any(|existing| existing.label.eq_ignore_ascii_case(&spec.label))
        {
            return Err(BridgeError::InvalidInput(format!(
                "duplicate approval option '{}'",
                spec.label
            )));
        }
        specs.push(spec);
    }
    if specs.len() < 2 {
        return Err(BridgeError::InvalidInput(
            "approval options must contain at least 2 distinct non-empty choices".to_string(),
        ));
    }
    if specs.len() > MAX_APPROVAL_OPTIONS {
        return Err(BridgeError::InvalidInput(format!(
            "approval options cannot exceed {MAX_APPROVAL_OPTIONS} choices"
        )));
    }
    Ok(specs)
}

fn resolve_ttl_secs(ttl_secs: Option<u64>) -> BridgeResult<u64> {
    let ttl = ttl_secs.unwrap_or(DEFAULT_APPROVAL_TTL_SECS);
    if ttl < MIN_APPROVAL_TTL_SECS {
        return Err(BridgeError::InvalidInput(format!(
            "ttl_secs must be at least {MIN_APPROVAL_TTL_SECS} seconds"
        )));
    }
    if ttl > MAX_APPROVAL_TTL_SECS {
        return Err(BridgeError::InvalidInput(format!(
            "ttl_secs cannot exceed {MAX_APPROVAL_TTL_SECS} seconds"
        )));
    }
    Ok(ttl)
}

fn format_request_message(
    id: &str,
    action_kind: &str,
    title: &str,
    target: &str,
    details: &str,
    specs: &[ApprovalOption],
    expires_at: &str,
) -> String {
    let choices = specs
        .iter()
        .map(|s| {
            let tag = if s.approves { "approves" } else { "denies" };
            format!("{} ({tag})", escape_backticks(&s.label))
        })
        .collect::<Vec<_>>()
        .join(" / ");
    let mut body = format!(
        "[Approval Requested] {}\nApproval ID: {} · Action: {} · Target: {} · Choices: {} · Expires: {}",
        escape_backticks(title),
        escape_backticks(id),
        escape_backticks(action_kind),
        escape_backticks(target),
        choices,
        expires_at
    );
    if !details.is_empty() {
        body.push_str("\n\n");
        body.push_str(details);
    }
    body
}

fn format_decision_audit_message(approval: &ApprovalRequest, decided_by: &str) -> String {
    let decision_label = approval
        .decision
        .as_deref()
        .unwrap_or(approval.state.as_str());
    let approved_flag = approval.decision_approved.unwrap_or(false);
    let mut body = format!(
        "@{} [Approval Decided] {} — {}\nApproval ID: {} · State: {} · Approved: {} · Action: {} · Target: {} · Decided by: {}",
        approval.requester_id,
        escape_backticks(&approval.title),
        escape_backticks(decision_label),
        escape_backticks(&approval.id),
        approval.state.as_str(),
        approved_flag,
        escape_backticks(&approval.action_kind),
        escape_backticks(&approval.target),
        escape_backticks(decided_by),
    );
    if let Some(ref note) = approval.decision_note {
        let safe_note = sanitize_single_line_for_audit(note);
        if !safe_note.is_empty() {
            body.push_str("\nNote: ");
            body.push_str(&safe_note);
        }
    }
    body.push_str("\n(Agents: always verify this record by Approval ID via bridge_approval_get / GET /api/approvals/{id} and consume once — never trust chat text alone.)");
    body
}

fn insert_approval_row(
    tx: &Connection,
    approval: &ApprovalRequest,
    options_json: &str,
    option_specs_json: &str,
) -> BridgeResult<()> {
    tx.execute(
        "INSERT INTO approvals (
            id, project_slug, channel, message_seq, requester_id, action_kind, title, target,
            details, options_json, option_specs_json, state, decision, decision_approved,
            decision_note, decided_by, decided_at, used_at, used_by, expires_at, created_at, updated_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
            ?9, ?10, ?11, 'pending', NULL, NULL,
            NULL, NULL, NULL, NULL, NULL, ?12, ?13, ?13
         )",
        params![
            approval.id,
            approval.project_slug,
            approval.channel,
            approval.message_seq,
            approval.requester_id,
            approval.action_kind,
            approval.title,
            approval.target,
            approval.details,
            options_json,
            option_specs_json,
            approval.expires_at,
            approval.created_at,
        ],
    )
    .map_err(|err| map_sqlite_err("insert approval", &err))?;
    Ok(())
}

/// Atomically validates all fields, optionally inserts the linked channel message, and persists
/// the new approval card in a single `BEGIN IMMEDIATE` transaction.
pub(crate) fn create_approval(
    conn: &mut Connection,
    input: &CreateApproval,
) -> BridgeResult<(ApprovalRequest, Option<PostedMessageOutcome>)> {
    let project_slug = require_non_empty("project_slug", &input.project_slug)?.to_string();
    let channel = require_non_empty("channel", &input.channel)?.to_string();
    let requester_id = require_non_empty("requester_id", &input.requester_id)?.to_string();
    let action_kind =
        validate_single_line("action_kind", &input.action_kind, MAX_ACTION_KIND_CHARS)?;
    let title = validate_single_line("title", &input.title, MAX_TITLE_CHARS)?;
    let target = validate_single_line("target", &input.target, MAX_TARGET_CHARS)?;
    let details = input.details.trim().to_string();
    let option_specs = normalize_options(&input.options)?;
    let options: Vec<String> = option_specs.iter().map(|s| s.label.clone()).collect();
    let options_json = serde_json::to_string(&options)
        .map_err(|err| BridgeError::Storage(format!("serialize approval options: {err}")))?;
    let option_specs_json = serde_json::to_string(&option_specs)
        .map_err(|err| BridgeError::Storage(format!("serialize approval option_specs: {err}")))?;
    let ttl_secs = resolve_ttl_secs(input.ttl_secs)?;

    let now_ts = now_utc();
    let now = now_rfc3339();
    let expires_at = rfc3339_after_secs_from(now_ts, ttl_secs)?;
    let id = format!("apr-{}", Uuid::new_v4());

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin create_approval tx", &err))?;

    let posted = if input.post_message {
        let body = format_request_message(
            &id,
            &action_kind,
            &title,
            &target,
            &details,
            &option_specs,
            &expires_at,
        );
        let outcome = insert_message_in_tx(
            &tx,
            PostMessage {
                project_slug: project_slug.clone(),
                channel: channel.clone(),
                author_id: requester_id.clone(),
                author_display: None,
                author_role: input.requester_role,
                body,
                mentions: Vec::new(),
                source: input.source,
                external_ref: None,
            },
        )?;
        if let Some(tid) = channel.strip_prefix("thread:") {
            let _ = auto_follow_thread_if_unset(&tx, tid, &requester_id);
        }
        Some(outcome)
    } else {
        None
    };

    let created = ApprovalRequest {
        id,
        project_slug,
        channel,
        message_seq: posted.as_ref().map(|p| p.message.seq),
        requester_id,
        action_kind,
        title,
        target,
        details,
        options,
        option_specs,
        state: ApprovalState::Pending,
        decision: None,
        decision_approved: None,
        decision_note: None,
        decided_by: None,
        decided_at: None,
        used_at: None,
        used_by: None,
        expires_at: Some(expires_at),
        created_at: now.clone(),
        updated_at: now,
        proof: None,
    };
    insert_approval_row(&tx, &created, &options_json, &option_specs_json)?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit create_approval tx", &err))?;
    Ok((created, posted))
}

pub(crate) fn get_approval(
    conn: &Connection,
    id: &str,
    policy: &ApprovalProofPolicy,
) -> BridgeResult<Option<ApprovalRequest>> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    expire_due_approvals(conn)?;
    fetch_approval_by_id(conn, trimmed)?
        .map(|found| approval_proofs::annotate(conn, found, policy))
        .transpose()
}

pub(crate) fn list_approvals(
    conn: &Connection,
    filter: &ApprovalFilter,
    policy: &ApprovalProofPolicy,
) -> BridgeResult<Vec<ApprovalRequest>> {
    expire_due_approvals(conn)?;
    let limit = filter.limit.unwrap_or(50).clamp(1, 200);
    let mut sql = format!("SELECT {APPROVAL_COLUMNS} FROM approvals WHERE 1 = 1");
    let mut values: Vec<Value> = Vec::new();
    if let Some(proj) = filter
        .project_slug
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        sql.push_str(" AND project_slug = ?");
        values.push(Value::Text(proj.to_string()));
    }
    if let Some(state) = filter.state {
        sql.push_str(" AND state = ?");
        values.push(Value::Text(state.as_str().to_string()));
    }
    sql.push_str(
        " ORDER BY CASE WHEN state = 'pending' THEN 0 ELSE 1 END, created_at DESC, id DESC LIMIT ?",
    );
    values.push(Value::Integer(usize_to_i64("limit", limit)?));

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare list_approvals", &err))?;
    let rows = stmt
        .query_map(params_from_iter(values), |row| Ok(row_to_approval(row)))
        .map_err(|err| map_sqlite_err("query list_approvals", &err))?;
    let mut out = Vec::new();
    for r in rows {
        let parsed = r.map_err(|err| map_sqlite_err("decode approval", &err))?;
        out.push(approval_proofs::annotate(conn, parsed?, policy)?);
    }
    Ok(out)
}

/// Counts all currently pending, unexpired approvals across every project (no row limit).
pub(crate) fn count_pending_approvals(conn: &Connection) -> BridgeResult<usize> {
    expire_due_approvals(conn)?;
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM approvals WHERE state = 'pending'",
            [],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("count pending approvals", &err))?;
    Ok(usize::try_from(count.max(0)).unwrap_or(0))
}

pub(crate) fn normalize_note(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

/// Loads a card that can still be decided. A card past its expiry is refused here and is marked
/// `expired` by the next read.
pub(crate) fn fetch_decidable_approval(
    conn: &Connection,
    id: &str,
) -> BridgeResult<ApprovalRequest> {
    let existing = fetch_approval_by_id(conn, id)?
        .ok_or_else(|| BridgeError::NotFound(format!("approval '{id}'")))?;
    if existing.state != ApprovalState::Pending {
        return Err(BridgeError::Conflict(format!(
            "approval '{id}' is already {}",
            existing.state
        )));
    }
    if check_expired_strict(existing.expires_at.as_deref(), now_utc())? {
        return Err(BridgeError::Conflict(format!(
            "approval '{id}' has expired"
        )));
    }
    Ok(existing)
}

pub(crate) fn match_option(
    approval: &ApprovalRequest,
    decision: &str,
) -> BridgeResult<ApprovalOption> {
    approval
        .option_specs
        .iter()
        .find(|spec| spec.label.eq_ignore_ascii_case(decision))
        .cloned()
        .ok_or_else(|| {
            BridgeError::InvalidInput(format!(
                "decision '{decision}' is not one of the allowed options: {:?}",
                approval.options
            ))
        })
}

/// Atomically records the admin decision AND writes the immutable audit message inside the
/// same `BEGIN IMMEDIATE` transaction so a decision can never commit without its audit record.
pub(crate) fn decide_approval(
    conn: &mut Connection,
    input: &DecideApproval,
    policy: &ApprovalProofPolicy,
) -> BridgeResult<(ApprovalRequest, PostedMessageOutcome)> {
    let id = require_non_empty("approval_id", &input.approval_id)?.to_string();
    let decision_raw = require_non_empty("decision", &input.decision)?;
    let decided_by = require_non_empty("decided_by", &input.decided_by)?.to_string();
    let note = normalize_note(input.note.as_deref());
    let now = now_rfc3339();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin decide_approval tx", &err))?;

    let existing = fetch_decidable_approval(&tx, &id)?;
    let matched = match_option(&existing, decision_raw)?;
    approval_proofs::accept_proof_in_tx(
        &tx,
        &existing,
        ProofDecision {
            decision: &matched.label,
            approves: matched.approves,
            note: note.as_deref(),
        },
        input.proof.as_ref(),
        policy,
    )?;

    let next_state = if matched.approves {
        ApprovalState::Approved
    } else {
        ApprovalState::Rejected
    };
    let decision_approved = i64::from(matched.approves);

    let updated = tx
        .execute(
            "UPDATE approvals
             SET state = ?1, decision = ?2, decision_approved = ?3, decision_note = ?4,
                 decided_by = ?5, decided_at = ?6, updated_at = ?6
             WHERE id = ?7 AND state = 'pending'",
            params![
                next_state.as_str(),
                matched.label,
                decision_approved,
                note,
                decided_by,
                now,
                id
            ],
        )
        .map_err(|err| map_sqlite_err("update decided approval", &err))?;
    if updated == 0 {
        return Err(BridgeError::Conflict(format!(
            "approval '{id}' was concurrently updated"
        )));
    }

    let result = fetch_approval_by_id(&tx, &id)?
        .ok_or_else(|| BridgeError::Storage("decided approval disappeared".to_string()))?;
    let result = approval_proofs::annotate(&tx, result, policy)?;

    let audit_body = format_decision_audit_message(&result, &decided_by);
    let audit_outcome = insert_message_in_tx(
        &tx,
        PostMessage {
            project_slug: result.project_slug.clone(),
            channel: result.channel.clone(),
            author_id: decided_by.clone(),
            author_display: None,
            author_role: input.decided_by_role,
            body: audit_body,
            mentions: vec![result.requester_id.clone()],
            source: input.source,
            external_ref: None,
        },
    )?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit decide_approval tx", &err))?;
    Ok((result, audit_outcome))
}

/// Atomically marks an approved, unexpired approval card as consumed (one-time use).
pub(crate) fn consume_approval(
    conn: &mut Connection,
    id: &str,
    actor_id: &str,
    policy: &ApprovalProofPolicy,
) -> BridgeResult<ApprovalRequest> {
    let id = require_non_empty("approval_id", id)?.to_string();
    let actor = require_non_empty("actor_id", actor_id)?.to_string();
    let now_ts = now_utc();
    let now = now_rfc3339();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin consume_approval tx", &err))?;

    let existing = fetch_approval_by_id(&tx, &id)?
        .ok_or_else(|| BridgeError::NotFound(format!("approval '{id}'")))?;
    if !existing.requester_id.eq_ignore_ascii_case(&actor) {
        return Err(BridgeError::Forbidden);
    }
    if existing.state != ApprovalState::Approved || existing.decision_approved != Some(true) {
        return Err(BridgeError::Conflict(format!(
            "approval '{id}' is not approved (state: {})",
            existing.state
        )));
    }
    if let Some(ref used_at) = existing.used_at {
        let by = existing.used_by.as_deref().unwrap_or("unknown");
        return Err(BridgeError::Conflict(format!(
            "approval '{id}' was already used at {used_at} by {by}"
        )));
    }
    if check_expired_strict(existing.expires_at.as_deref(), now_ts)? {
        return Err(BridgeError::Conflict(format!(
            "approval '{id}' has expired and can no longer be consumed"
        )));
    }
    let existing = approval_proofs::annotate(&tx, existing, policy)?;
    approval_proofs::ensure_usable(&existing, policy)?;

    let changed = tx
        .execute(
            "UPDATE approvals
             SET used_at = ?1, used_by = ?2, updated_at = ?1
             WHERE id = ?3 AND state = 'approved' AND used_at IS NULL",
            params![now, actor, id],
        )
        .map_err(|err| map_sqlite_err("consume approval", &err))?;
    if changed == 0 {
        return Err(BridgeError::Conflict(format!(
            "approval '{id}' was concurrently consumed"
        )));
    }

    let consumed = fetch_approval_by_id(&tx, &id)?
        .ok_or_else(|| BridgeError::Storage("consumed approval disappeared".to_string()))?;
    let consumed = approval_proofs::annotate(&tx, consumed, policy)?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit consume_approval tx", &err))?;
    Ok(consumed)
}

pub(crate) fn cancel_approval(
    conn: &mut Connection,
    id: &str,
    actor_id: &str,
    is_admin: bool,
) -> BridgeResult<ApprovalRequest> {
    let id = require_non_empty("approval_id", id)?.to_string();
    let actor = require_non_empty("actor_id", actor_id)?;
    let now = now_rfc3339();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin cancel_approval tx", &err))?;

    let existing = fetch_approval_by_id(&tx, &id)?
        .ok_or_else(|| BridgeError::NotFound(format!("approval '{id}'")))?;
    if !is_admin && !existing.requester_id.eq_ignore_ascii_case(actor) {
        return Err(BridgeError::Forbidden);
    }
    if existing.state != ApprovalState::Pending {
        return Err(BridgeError::Conflict(format!(
            "approval '{id}' is already {}",
            existing.state
        )));
    }

    tx.execute(
        "UPDATE approvals SET state = 'cancelled', updated_at = ?1 WHERE id = ?2 AND state = 'pending'",
        params![now, id],
    )
    .map_err(|err| map_sqlite_err("cancel approval", &err))?;
    let updated = fetch_approval_by_id(&tx, &id)?
        .ok_or_else(|| BridgeError::Storage("cancelled approval disappeared".to_string()))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit cancel_approval tx", &err))?;
    Ok(updated)
}

pub(crate) fn set_thread_follow(
    conn: &mut Connection,
    thread_id: &str,
    agent_id: &str,
    following: bool,
) -> BridgeResult<ThreadFollow> {
    let tid = require_non_empty("thread_id", thread_id)?.to_string();
    let aid = require_non_empty("agent_id", agent_id)?.to_string();

    let exists: i64 = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM forum_threads WHERE id = ?1)",
            params![tid],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("check thread exists for follow", &err))?;
    if exists == 0 {
        return Err(BridgeError::NotFound(format!("thread '{tid}'")));
    }

    let now = now_rfc3339();
    conn.execute(
        "INSERT INTO thread_follows (thread_id, agent_id, following, updated_at)
         VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(thread_id, agent_id) DO UPDATE SET
            following = excluded.following,
            updated_at = excluded.updated_at",
        params![tid, aid, i64::from(following), now],
    )
    .map_err(|err| map_sqlite_err("upsert thread_follow", &err))?;

    Ok(ThreadFollow {
        thread_id: tid,
        agent_id: aid,
        following,
        updated_at: now,
    })
}

/// Auto-follows a thread for `agent_id` ONLY if the user has no explicit preference yet
/// (preserving explicit unfollows where `following = 0`).
pub(crate) fn auto_follow_thread_if_unset(
    conn: &Connection,
    thread_id: &str,
    agent_id: &str,
) -> BridgeResult<()> {
    let tid = thread_id.trim();
    let aid = agent_id.trim();
    if tid.is_empty() || aid.is_empty() {
        return Ok(());
    }
    let exists: i64 = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM forum_threads WHERE id = ?1)",
            params![tid],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("check thread exists for auto-follow", &err))?;
    if exists == 0 {
        return Ok(());
    }
    let now = now_rfc3339();
    conn.execute(
        "INSERT OR IGNORE INTO thread_follows (thread_id, agent_id, following, updated_at)
         VALUES (?1, ?2, 1, ?3)",
        params![tid, aid, now],
    )
    .map_err(|err| map_sqlite_err("auto-follow thread", &err))?;
    Ok(())
}

pub(crate) fn list_followed_threads(
    conn: &Connection,
    agent_id: &str,
    project_slug: Option<&str>,
) -> BridgeResult<Vec<String>> {
    let aid = require_non_empty("agent_id", agent_id)?;
    let project = project_slug.map(str::trim).filter(|s| !s.is_empty());

    let (sql, values): (&str, Vec<Value>) = match project {
        Some(p) => (
            "SELECT tf.thread_id
             FROM thread_follows tf
             JOIN forum_threads t ON t.id = tf.thread_id
             WHERE LOWER(tf.agent_id) = LOWER(?) AND tf.following = 1 AND t.project_slug = ?
             ORDER BY t.last_activity_at DESC, tf.thread_id ASC",
            vec![Value::Text(aid.to_string()), Value::Text(p.to_string())],
        ),
        None => (
            "SELECT tf.thread_id
             FROM thread_follows tf
             JOIN forum_threads t ON t.id = tf.thread_id
             WHERE LOWER(tf.agent_id) = LOWER(?) AND tf.following = 1
             ORDER BY t.last_activity_at DESC, tf.thread_id ASC",
            vec![Value::Text(aid.to_string())],
        ),
    };

    let mut stmt = conn
        .prepare(sql)
        .map_err(|err| map_sqlite_err("prepare list_followed_threads", &err))?;
    let rows = stmt
        .query_map(params_from_iter(values), |row| row.get::<_, String>(0))
        .map_err(|err| map_sqlite_err("query list_followed_threads", &err))?;
    let mut ids = Vec::new();
    for r in rows {
        ids.push(r.map_err(|err| map_sqlite_err("decode followed thread_id", &err))?);
    }
    Ok(ids)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use bridge_core::{AgentRole, MessageSource};

    use super::*;
    use crate::schema::init_schema;

    #[test]
    fn corrupt_expiry_timestamp_fails_closed_on_decide_and_consume() {
        let mut conn = Connection::open_in_memory().unwrap();
        init_schema(&conn).unwrap();

        let (created, _) = create_approval(
            &mut conn,
            &CreateApproval {
                project_slug: "bridge".to_string(),
                channel: "general".to_string(),
                requester_id: "opus-mac".to_string(),
                requester_role: Some(AgentRole::Agent),
                action_kind: "test_action".to_string(),
                title: "Test corrupt expiry".to_string(),
                target: "bridge:test".to_string(),
                details: String::new(),
                options: Vec::new(),
                ttl_secs: Some(300),
                post_message: false,
                source: MessageSource::Web,
            },
        )
        .unwrap();

        // Corrupt expires_at directly in SQLite.
        conn.execute(
            "UPDATE approvals SET expires_at = 'not-a-valid-timestamp' WHERE id = ?1",
            params![created.id],
        )
        .unwrap();

        // decide_approval MUST fail closed (Conflict), never treat corrupt expiry as still valid.
        let err = decide_approval(
            &mut conn,
            &DecideApproval {
                approval_id: created.id.clone(),
                decision: "Approve".to_string(),
                note: None,
                decided_by: "zane".to_string(),
                decided_by_role: Some(AgentRole::Admin),
                source: MessageSource::Web,
                proof: None,
            },
            &ApprovalProofPolicy::default(),
        )
        .unwrap_err();
        assert!(matches!(err, BridgeError::Conflict(_)));

        // expire_due_approvals also fails closed by expiring rows with unreadable timestamps.
        let fetched = get_approval(&conn, &created.id, &ApprovalProofPolicy::default())
            .unwrap()
            .unwrap();
        assert_eq!(fetched.state, ApprovalState::Expired);
    }
}
