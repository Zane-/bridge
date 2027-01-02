//! Persistent SQLite operations for first-class approval/decision cards and forum thread follows.

use bridge_core::{
    ApprovalFilter, ApprovalKind, ApprovalOption, ApprovalOptionInput, ApprovalRequest,
    ApprovalState, BridgeError, BridgeResult, CreateApproval, DEFAULT_APPROVAL_TTL_SECS,
    DecideApproval, MAX_APPROVAL_TTL_SECS, MAX_DECISION_OPTIONS, MAX_DECISION_OTHER_CHARS,
    MIN_APPROVAL_TTL_SECS, PostMessage, ThreadFollow, is_expired, now_rfc3339, now_utc,
    rfc3339_after_secs_from,
};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params, params_from_iter};
use uuid::Uuid;

use crate::helpers::{map_sqlite_err, parse_stored_enum, require_non_empty, usize_to_i64};
use crate::messages::{
    PostedMessageOutcome, insert_quoting_message_in_tx, insert_session_message_in_tx,
};

const APPROVAL_COLUMNS: &str = "
    id, project_slug, channel, message_seq, requester_id, action_kind, title, target,
    details, options_json, option_specs_json, state, decision, decision_approved,
    decision_note, decided_by, decided_at, used_at, used_by, expires_at, created_at, updated_at,
    kind, multi_select, min_selections, max_selections, allow_other, selected_options_json,
    decision_text
";

const MAX_APPROVAL_OPTIONS: usize = 6;
const MAX_OPTION_LABEL_CHARS: usize = 80;
const MAX_OPTION_DESCRIPTION_CHARS: usize = 500;
const MAX_ACTION_KIND_CHARS: usize = 80;
const MAX_TITLE_CHARS: usize = 200;
const MAX_TARGET_CHARS: usize = 400;
/// Reserved label for the free-form answer on decision cards with `allow_other`.
const OTHER_LABEL: &str = "Other";
/// Default `action_kind` for decision cards that don't name one.
const DEFAULT_DECISION_ACTION_KIND: &str = "decision";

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
            description: None,
            recommended: false,
        })
        .collect()
}

/// Validates a multi-line free-text field (option descriptions, "Other" answers): newlines and
/// tabs are allowed, other control / bidi-override characters are not.
fn validate_multiline(field: &str, raw: &str, max_chars: usize) -> BridgeResult<Option<String>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed
        .chars()
        .any(|ch| !matches!(ch, '\n' | '\r' | '\t') && is_forbidden_char(ch))
    {
        return Err(BridgeError::InvalidInput(format!(
            "'{field}' must not contain control characters"
        )));
    }
    if trimmed.chars().count() > max_chars {
        return Err(BridgeError::InvalidInput(format!(
            "'{field}' exceeds maximum length of {max_chars} characters"
        )));
    }
    Ok(Some(trimmed.to_string()))
}

fn read_bool(row: &Row<'_>, idx: usize, column: &str) -> BridgeResult<bool> {
    let raw: i64 = row
        .get(idx)
        .map_err(|err| map_sqlite_err(&format!("read approvals.{column}"), &err))?;
    Ok(raw != 0)
}

fn read_u32(row: &Row<'_>, idx: usize, column: &str) -> BridgeResult<u32> {
    let raw: i64 = row
        .get(idx)
        .map_err(|err| map_sqlite_err(&format!("read approvals.{column}"), &err))?;
    u32::try_from(raw)
        .map_err(|_| BridgeError::Storage(format!("corrupt approvals.{column}: {raw}")))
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
    let kind_raw: String = row
        .get(22)
        .map_err(|err| map_sqlite_err("read approvals.kind", &err))?;
    let selected_json: String = row
        .get(27)
        .map_err(|err| map_sqlite_err("read approvals.selected_options_json", &err))?;
    let selected_options: Vec<String> = serde_json::from_str(&selected_json).map_err(|err| {
        BridgeError::Storage(format!("corrupt approvals.selected_options_json: {err}"))
    })?;
    Ok(ApprovalRequest {
        kind: parse_stored_enum::<ApprovalKind>("approvals.kind", &kind_raw)?,
        multi_select: read_bool(row, 23, "multi_select")?,
        min_selections: read_u32(row, 24, "min_selections")?,
        max_selections: read_u32(row, 25, "max_selections")?,
        allow_other: read_bool(row, 26, "allow_other")?,
        selected_options,
        decision_text: row
            .get(28)
            .map_err(|err| map_sqlite_err("read approvals.decision_text", &err))?,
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
    })
}

pub(crate) fn fetch_approval_by_id(
    conn: &Connection,
    id: &str,
) -> BridgeResult<Option<ApprovalRequest>> {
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

fn plain_option(label: String, approves: bool) -> ApprovalOption {
    ApprovalOption {
        label,
        approves,
        description: None,
        recommended: false,
    }
}

/// Converts one requester-supplied option into its stored form for the given card kind.
fn option_from_input(
    entry: &ApprovalOptionInput,
    kind: ApprovalKind,
) -> BridgeResult<ApprovalOption> {
    match (entry, kind) {
        (ApprovalOptionInput::Label(label), ApprovalKind::Approval) => {
            let clean = validate_single_line("option", label, MAX_OPTION_LABEL_CHARS)?;
            if clean.eq_ignore_ascii_case("approve") {
                Ok(plain_option(clean, true))
            } else if clean.eq_ignore_ascii_case("reject") {
                Ok(plain_option(clean, false))
            } else {
                Err(BridgeError::InvalidInput(format!(
                    "custom approval option '{clean}' must explicitly declare 'approves: true|false' (pass {{\"label\": \"{clean}\", \"approves\": true|false}}), or use kind='decision' for an open question"
                )))
            }
        }
        (ApprovalOptionInput::Label(label), ApprovalKind::Decision) => Ok(plain_option(
            validate_single_line("option", label, MAX_OPTION_LABEL_CHARS)?,
            false,
        )),
        (ApprovalOptionInput::Structured(opt), _) => {
            let label = validate_single_line("option.label", &opt.label, MAX_OPTION_LABEL_CHARS)?;
            let approves = match (kind, opt.approves) {
                (ApprovalKind::Approval, Some(approves)) => approves,
                (ApprovalKind::Approval, None) => {
                    return Err(BridgeError::InvalidInput(format!(
                        "custom approval option '{label}' must explicitly declare 'approves: true|false'"
                    )));
                }
                (ApprovalKind::Decision, Some(true)) => {
                    return Err(BridgeError::InvalidInput(format!(
                        "decision option '{label}' must not declare 'approves: true' (decision cards don't approve actions; use kind='approval')"
                    )));
                }
                (ApprovalKind::Decision, _) => false,
            };
            let description = opt
                .description
                .as_deref()
                .map(|d| validate_multiline("option.description", d, MAX_OPTION_DESCRIPTION_CHARS))
                .transpose()?
                .flatten();
            if opt.recommended && description.is_none() {
                return Err(BridgeError::InvalidInput(format!(
                    "recommended option '{label}' must include a 'description' explaining why"
                )));
            }
            Ok(ApprovalOption {
                label,
                approves,
                description,
                recommended: opt.recommended,
            })
        }
    }
}

fn normalize_options(
    raw: &[ApprovalOptionInput],
    kind: ApprovalKind,
    multi_select: bool,
    allow_other: bool,
) -> BridgeResult<Vec<ApprovalOption>> {
    if raw.is_empty() {
        return match kind {
            ApprovalKind::Approval => Ok(vec![
                plain_option("Approve".to_string(), true),
                plain_option("Reject".to_string(), false),
            ]),
            ApprovalKind::Decision => Err(BridgeError::InvalidInput(
                "decision cards require 'options' to choose from".to_string(),
            )),
        };
    }
    let mut specs: Vec<ApprovalOption> = Vec::with_capacity(raw.len());
    for entry in raw {
        let spec = option_from_input(entry, kind)?;
        if allow_other && spec.label.eq_ignore_ascii_case(OTHER_LABEL) {
            return Err(BridgeError::InvalidInput(format!(
                "'{OTHER_LABEL}' is reserved for the free-text answer when allow_other is true; rename that option"
            )));
        }
        if specs
            .iter()
            .any(|existing| existing.label.eq_ignore_ascii_case(&spec.label))
        {
            return Err(BridgeError::InvalidInput(format!(
                "duplicate {kind} option '{}'",
                spec.label
            )));
        }
        specs.push(spec);
    }
    let (min_options, max_options) = match kind {
        ApprovalKind::Approval => (2, MAX_APPROVAL_OPTIONS),
        // A single option plus "Other…" is still a real choice.
        ApprovalKind::Decision => (if allow_other { 1 } else { 2 }, MAX_DECISION_OPTIONS),
    };
    if specs.len() < min_options {
        return Err(BridgeError::InvalidInput(format!(
            "{kind} options must contain at least {min_options} distinct non-empty choices"
        )));
    }
    if specs.len() > max_options {
        return Err(BridgeError::InvalidInput(format!(
            "{kind} options cannot exceed {max_options} choices"
        )));
    }
    if !multi_select && specs.iter().filter(|s| s.recommended).count() > 1 {
        return Err(BridgeError::InvalidInput(
            "at most one option may be recommended unless multi_select is true".to_string(),
        ));
    }
    Ok(specs)
}

/// Resolves the stored `(min_selections, max_selections)` for a new card.
fn resolve_selection_limits(
    input: &CreateApproval,
    option_count: usize,
) -> BridgeResult<(u32, u32)> {
    match input.kind {
        ApprovalKind::Approval => {
            if input.multi_select
                || input.allow_other
                || input.min_selections.is_some()
                || input.max_selections.is_some()
            {
                return Err(BridgeError::InvalidInput(
                    "multi_select, allow_other, min_selections and max_selections are only valid on kind='decision' cards"
                        .to_string(),
                ));
            }
            Ok((1, 1))
        }
        ApprovalKind::Decision if !input.multi_select => {
            if input.min_selections.is_some_and(|n| n != 1)
                || input.max_selections.is_some_and(|n| n != 1)
            {
                return Err(BridgeError::InvalidInput(
                    "single-choice decisions always take exactly 1 selection; set multi_select=true to change min/max_selections"
                        .to_string(),
                ));
            }
            Ok((1, 1))
        }
        ApprovalKind::Decision => {
            let choices = u32::try_from(option_count)
                .unwrap_or(u32::MAX)
                .saturating_add(u32::from(input.allow_other));
            let min = input.min_selections.unwrap_or(1);
            let max = input.max_selections.unwrap_or(choices);
            if min < 1 || min > max || max > choices {
                return Err(BridgeError::InvalidInput(format!(
                    "invalid selection limits: need 1 <= min_selections ({min}) <= max_selections ({max}) <= available choices ({choices})"
                )));
            }
            Ok((min, max))
        }
    }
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

fn format_approval_request_message(approval: &ApprovalRequest) -> String {
    let choices = approval
        .option_specs
        .iter()
        .map(|s| {
            let tag = if s.approves { "approves" } else { "denies" };
            let rec = if s.recommended { ", recommended" } else { "" };
            format!("{} ({tag}{rec})", escape_backticks(&s.label))
        })
        .collect::<Vec<_>>()
        .join(" / ");
    format!(
        "[Approval Requested] {}\nApproval ID: {} · Action: {} · Target: {} · Choices: {} · Expires: {}",
        escape_backticks(&approval.title),
        escape_backticks(&approval.id),
        escape_backticks(&approval.action_kind),
        escape_backticks(&approval.target),
        choices,
        approval.expires_at.as_deref().unwrap_or("never"),
    )
}

/// Human-readable pick rule such as `one`, `exactly 2`, or `1–3`.
fn pick_rule(approval: &ApprovalRequest) -> String {
    let (min, max) = (approval.min_selections, approval.max_selections);
    if !approval.multi_select || max == 1 {
        "one".to_string()
    } else if min == max {
        format!("exactly {min}")
    } else {
        format!("{min}–{max}")
    }
}

fn format_decision_request_message(approval: &ApprovalRequest) -> String {
    let mut body = format!(
        "[Decision Needed] {}\nDecision ID: {} · Pick: {} · Expires: {}",
        escape_backticks(&approval.title),
        escape_backticks(&approval.id),
        pick_rule(approval),
        approval.expires_at.as_deref().unwrap_or("never"),
    );
    for spec in &approval.option_specs {
        body.push_str("\n- **");
        body.push_str(&escape_backticks(&spec.label));
        body.push_str("**");
        if spec.recommended {
            body.push_str(" (recommended)");
        }
        if let Some(desc) = spec.description.as_deref() {
            let safe = sanitize_single_line_for_audit(desc);
            if !safe.is_empty() {
                body.push_str(": ");
                body.push_str(&safe);
            }
        }
    }
    if approval.allow_other {
        body.push_str("\n- **");
        body.push_str(OTHER_LABEL);
        body.push_str("…** (free-text answer)");
    }
    body
}

fn format_request_message(approval: &ApprovalRequest) -> String {
    let mut body = match approval.kind {
        ApprovalKind::Approval => format_approval_request_message(approval),
        ApprovalKind::Decision => format_decision_request_message(approval),
    };
    if !approval.details.is_empty() {
        body.push_str("\n\n");
        body.push_str(&approval.details);
    }
    body
}

fn push_note(body: &mut String, approval: &ApprovalRequest) {
    if let Some(ref note) = approval.decision_note {
        let safe_note = sanitize_single_line_for_audit(note);
        if !safe_note.is_empty() {
            body.push_str("\nNote: ");
            body.push_str(&safe_note);
        }
    }
}

fn format_decision_audit_message(approval: &ApprovalRequest, decided_by: &str) -> String {
    let decision_label = approval
        .decision
        .as_deref()
        .unwrap_or(approval.state.as_str());
    if approval.kind == ApprovalKind::Decision {
        let picks = if approval.selected_options.is_empty() {
            "none".to_string()
        } else {
            approval
                .selected_options
                .iter()
                .map(|s| escape_backticks(s))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut body = format!(
            "@{} [Decision Made] {} — {}\nDecision ID: {} · State: {} · Picks: {} · Decided by: {}",
            approval.requester_id,
            escape_backticks(&approval.title),
            escape_backticks(decision_label),
            escape_backticks(&approval.id),
            approval.state.as_str(),
            picks,
            escape_backticks(decided_by),
        );
        if let Some(ref text) = approval.decision_text {
            let safe = sanitize_single_line_for_audit(text);
            if !safe.is_empty() {
                body.push_str("\nOther: ");
                body.push_str(&safe);
            }
        }
        push_note(&mut body, approval);
        body.push_str("\n(Agents: read the canonical answer by Decision ID via bridge_approval_get / GET /api/approvals/{id} — selected_options + decision_text. Decision cards are never consumed.)");
        return body;
    }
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
    push_note(&mut body, approval);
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
            decision_note, decided_by, decided_at, used_at, used_by, expires_at, created_at, updated_at,
            kind, multi_select, min_selections, max_selections, allow_other, selected_options_json,
            decision_text
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
            ?9, ?10, ?11, 'pending', NULL, NULL,
            NULL, NULL, NULL, NULL, NULL, ?12, ?13, ?13,
            ?14, ?15, ?16, ?17, ?18, '[]',
            NULL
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
            approval.kind.as_str(),
            i64::from(approval.multi_select),
            i64::from(approval.min_selections),
            i64::from(approval.max_selections),
            i64::from(approval.allow_other),
        ],
    )
    .map_err(|err| map_sqlite_err("insert approval", &err))?;
    Ok(())
}

/// Atomically validates all fields, optionally inserts the linked channel message, and persists
/// the new approval/decision card inside an existing `BEGIN IMMEDIATE` transaction.
pub(crate) fn create_approval_in_tx(
    tx: &Connection,
    input: &CreateApproval,
) -> BridgeResult<(ApprovalRequest, Option<PostedMessageOutcome>)> {
    let kind = input.kind;
    let project_slug = require_non_empty("project_slug", &input.project_slug)?.to_string();
    let channel = require_non_empty("channel", &input.channel)?.to_string();
    let requester_id = require_non_empty("requester_id", &input.requester_id)?.to_string();
    // Decision cards are open questions: don't force agents to invent an action or target.
    let action_kind_raw = match (kind, input.action_kind.trim().is_empty()) {
        (ApprovalKind::Decision, true) => DEFAULT_DECISION_ACTION_KIND,
        _ => input.action_kind.as_str(),
    };
    let target_raw = match (kind, input.target.trim().is_empty()) {
        (ApprovalKind::Decision, true) => channel.as_str(),
        _ => input.target.as_str(),
    };
    let action_kind = validate_single_line("action_kind", action_kind_raw, MAX_ACTION_KIND_CHARS)?;
    let title = validate_single_line("title", &input.title, MAX_TITLE_CHARS)?;
    let target = validate_single_line("target", target_raw, MAX_TARGET_CHARS)?;
    let details = input.details.trim().to_string();
    let option_specs =
        normalize_options(&input.options, kind, input.multi_select, input.allow_other)?;
    let (min_selections, max_selections) = resolve_selection_limits(input, option_specs.len())?;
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

    let mut created = ApprovalRequest {
        id,
        project_slug,
        channel,
        message_seq: None,
        requester_id,
        kind,
        action_kind,
        title,
        target,
        details,
        options,
        option_specs,
        multi_select: kind == ApprovalKind::Decision && input.multi_select,
        min_selections,
        max_selections,
        allow_other: kind == ApprovalKind::Decision && input.allow_other,
        state: ApprovalState::Pending,
        decision: None,
        selected_options: Vec::new(),
        decision_text: None,
        decision_approved: None,
        decision_note: None,
        decided_by: None,
        decided_at: None,
        used_at: None,
        used_by: None,
        expires_at: Some(expires_at),
        created_at: now.clone(),
        updated_at: now,
    };

    let posted = if input.post_message {
        let outcome = insert_session_message_in_tx(
            tx,
            PostMessage {
                project_slug: created.project_slug.clone(),
                channel: created.channel.clone(),
                author_id: created.requester_id.clone(),
                author_display: None,
                author_role: input.requester_role,
                body: format_request_message(&created),
                mentions: Vec::new(),
                source: input.source,
                external_ref: None,
            },
            input.session_run_id.as_deref(),
        )?;
        if let Some(tid) = created.channel.strip_prefix("thread:") {
            let _ = auto_follow_thread_if_unset(tx, tid, &created.requester_id);
        }
        created.message_seq = Some(outcome.message.seq);
        Some(outcome)
    } else {
        None
    };

    insert_approval_row(tx, &created, &options_json, &option_specs_json)?;
    Ok((created, posted))
}

/// Atomically validates all fields, optionally inserts the linked channel message, and persists
/// the new approval/decision card in a single `BEGIN IMMEDIATE` transaction.
pub(crate) fn create_approval(
    conn: &mut Connection,
    input: &CreateApproval,
) -> BridgeResult<(ApprovalRequest, Option<PostedMessageOutcome>)> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin create_approval tx", &err))?;
    let outcome = create_approval_in_tx(&tx, input)?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit create_approval tx", &err))?;
    Ok(outcome)
}

/// Cancels any pending hub-created (`requester_id = 'bridge'`) goal decision cards linked to
/// `goal_checkins` for `goal_id`, optionally excluding `exclude_approval_id`.
pub(crate) fn cancel_pending_goal_decision_cards_in_tx(
    tx: &Connection,
    goal_id: &str,
    exclude_approval_id: Option<&str>,
    now: &str,
) -> BridgeResult<Vec<ApprovalRequest>> {
    let mut stmt = tx
        .prepare(
            "SELECT DISTINCT a.id
             FROM approvals a
             JOIN goal_checkins c ON c.decision_id = a.id
             WHERE c.goal_id = ?1
               AND a.state = 'pending'
               AND a.kind = 'decision'
               AND a.requester_id = ?2",
        )
        .map_err(|err| map_sqlite_err("prepare cancel pending goal decision cards", &err))?;
    let rows = stmt
        .query_map(params![goal_id, bridge_core::SYSTEM_AUTHOR_ID], |row| {
            row.get::<_, String>(0)
        })
        .map_err(|err| map_sqlite_err("query pending goal decision cards", &err))?;
    let mut ids = Vec::new();
    for row in rows {
        let id = row.map_err(|err| map_sqlite_err("read pending goal decision id", &err))?;
        if exclude_approval_id != Some(id.as_str()) {
            ids.push(id);
        }
    }
    let mut cancelled = Vec::with_capacity(ids.len());
    for id in ids {
        let changed = tx
            .execute(
                "UPDATE approvals
                 SET state = 'cancelled', updated_at = ?1
                 WHERE id = ?2 AND state = 'pending'",
                params![now, id],
            )
            .map_err(|err| map_sqlite_err("cancel stale goal decision card", &err))?;
        if changed > 0
            && let Some(updated) = fetch_approval_by_id(tx, &id)?
        {
            cancelled.push(updated);
        }
    }
    Ok(cancelled)
}

pub(crate) fn get_approval(conn: &Connection, id: &str) -> BridgeResult<Option<ApprovalRequest>> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    expire_due_approvals(conn)?;
    fetch_approval_by_id(conn, trimmed)
}

pub(crate) fn list_approvals(
    conn: &Connection,
    filter: &ApprovalFilter,
) -> BridgeResult<Vec<ApprovalRequest>> {
    list_approvals_with_kind(conn, filter, None)
}

pub(crate) fn list_approvals_with_kind(
    conn: &Connection,
    filter: &ApprovalFilter,
    kind: Option<ApprovalKind>,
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
    if let Some(channel) = filter
        .channel
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        sql.push_str(" AND channel = ?");
        values.push(Value::Text(channel.to_string()));
    }
    if let Some(state) = filter.state {
        sql.push_str(" AND state = ?");
        values.push(Value::Text(state.as_str().to_string()));
    }
    if let Some(kind) = kind {
        sql.push_str(" AND kind = ?");
        values.push(Value::Text(kind.as_str().to_string()));
    }
    sql.push_str(
        " ORDER BY CASE WHEN state = 'pending' THEN 0 ELSE 1 END, \
         COALESCE(NULLIF(decided_at, ''), NULLIF(updated_at, ''), created_at) DESC, \
         created_at DESC, id DESC LIMIT ?",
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
        out.push(parsed?);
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

/// Validated outcome of a decide call, ready to persist.
struct ResolvedDecision {
    state: ApprovalState,
    /// Human-readable summary stored in `decision` (approval: the label; decision: picks joined).
    summary: String,
    /// `Some(bool)` for approval cards, `None` for decision cards.
    approved: Option<bool>,
    /// Canonical picked labels in card order.
    selected: Vec<String>,
    other_text: Option<String>,
}

fn non_empty_trimmed(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn starts_with_ascii_ci(value: &str, prefix: &str) -> bool {
    value.len() >= prefix.len()
        && value.is_char_boundary(prefix.len())
        && value[..prefix.len()].eq_ignore_ascii_case(prefix)
}

fn resolve_tool_command_override_summary(
    matched: &ApprovalOption,
    raw_cmd: &str,
) -> BridgeResult<String> {
    if !matched.approves {
        return Err(BridgeError::InvalidInput(
            "'allowed_command' cannot be used when denying a tool_command card".to_string(),
        ));
    }
    let valid_cmd = bridge_core::validate_allowed_command(raw_cmd)?;
    if matched
        .label
        .eq_ignore_ascii_case(bridge_core::TOOL_APPROVAL_ALLOW_ONCE)
        || starts_with_ascii_ci(
            &matched.label,
            &format!("{}:", bridge_core::TOOL_APPROVAL_ALLOW_ONCE),
        )
    {
        Ok(format!(
            "{}: {valid_cmd}",
            bridge_core::TOOL_APPROVAL_ALLOW_ONCE
        ))
    } else if starts_with_ascii_ci(
        &matched.label,
        bridge_core::TOOL_APPROVAL_ALLOW_ALWAYS_PREFIX,
    ) {
        Ok(format!(
            "{}: {valid_cmd}",
            bridge_core::TOOL_APPROVAL_ALLOW_ALWAYS_PREFIX
        ))
    } else {
        Err(BridgeError::InvalidInput(format!(
            "option '{}' does not accept a custom 'allowed_command'",
            matched.label
        )))
    }
}

/// Approval cards: exactly one option, which approves or denies.
fn resolve_approval_choice(
    existing: &ApprovalRequest,
    input: &DecideApproval,
) -> BridgeResult<ResolvedDecision> {
    if non_empty_trimmed(input.other_text.as_deref()).is_some() {
        return Err(BridgeError::InvalidInput(
            "'other_text' is only valid on decision cards".to_string(),
        ));
    }
    let custom_command = non_empty_trimmed(input.allowed_command.as_deref());
    if custom_command.is_some()
        && existing.action_kind != bridge_core::TOOL_COMMAND_APPROVAL_ACTION_KIND
    {
        return Err(BridgeError::InvalidInput(
            "'allowed_command' is only valid on tool_command approval cards".to_string(),
        ));
    }
    let picks: Vec<&str> = input
        .selected_options
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    let raw = match (non_empty_trimmed(Some(&input.decision)), picks.as_slice()) {
        (Some(decision), []) => decision,
        (Some(decision), [only]) if decision.eq_ignore_ascii_case(only) => decision,
        (None, [only]) => only,
        (None, []) => {
            return Err(BridgeError::InvalidInput(
                "'decision' must not be empty".to_string(),
            ));
        }
        _ => {
            return Err(BridgeError::InvalidInput(
                "approval cards take exactly one choice".to_string(),
            ));
        }
    };
    let matched = existing
        .option_specs
        .iter()
        .find(|spec| spec.label.eq_ignore_ascii_case(raw))
        .or_else(|| {
            if custom_command.is_some()
                && raw.eq_ignore_ascii_case(bridge_core::TOOL_APPROVAL_ALLOW_ALWAYS_PREFIX)
            {
                existing.option_specs.iter().find(|spec| {
                    spec.approves
                        && starts_with_ascii_ci(
                            &spec.label,
                            bridge_core::TOOL_APPROVAL_ALLOW_ALWAYS_PREFIX,
                        )
                })
            } else {
                None
            }
        })
        .ok_or_else(|| {
            BridgeError::InvalidInput(format!(
                "decision '{raw}' is not one of the allowed options: {:?}",
                existing.options
            ))
        })?;
    let summary = match custom_command {
        Some(raw_cmd) => resolve_tool_command_override_summary(matched, raw_cmd)?,
        None => matched.label.clone(),
    };
    Ok(ResolvedDecision {
        state: if matched.approves {
            ApprovalState::Approved
        } else {
            ApprovalState::Rejected
        },
        summary: summary.clone(),
        approved: Some(matched.approves),
        selected: vec![summary],
        other_text: None,
    })
}

/// Decision cards: any picks within `min..=max` selections, optionally plus "Other" text
/// (which counts as one selection).
fn resolve_decision_picks(
    existing: &ApprovalRequest,
    input: &DecideApproval,
) -> BridgeResult<ResolvedDecision> {
    if non_empty_trimmed(input.allowed_command.as_deref()).is_some() {
        return Err(BridgeError::InvalidInput(
            "'allowed_command' is only valid on tool_command approval cards".to_string(),
        ));
    }
    let mut raw_picks: Vec<&str> = input
        .selected_options
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    // Back-compat: a plain `decision` label is a single pick — but only for legacy clients that
    // send nothing else. When `other_text` is present, `decision` is just a display summary
    // (e.g. "Other: foo") and must not be parsed as an option label.
    if raw_picks.is_empty()
        && non_empty_trimmed(input.other_text.as_deref()).is_none()
        && let Some(decision) = non_empty_trimmed(Some(&input.decision))
    {
        raw_picks.push(decision);
    }

    let other_text = non_empty_trimmed(input.other_text.as_deref())
        .map(|t| validate_multiline("other_text", t, MAX_DECISION_OTHER_CHARS))
        .transpose()?
        .flatten();
    if other_text.is_some() && !existing.allow_other {
        return Err(BridgeError::InvalidInput(
            "this decision card doesn't accept an 'Other' answer".to_string(),
        ));
    }

    let mut picked_other = false;
    let mut chosen: Vec<&str> = Vec::new();
    for raw in raw_picks {
        if existing.allow_other && raw.eq_ignore_ascii_case(OTHER_LABEL) {
            picked_other = true;
            continue;
        }
        let spec = existing
            .option_specs
            .iter()
            .find(|spec| spec.label.eq_ignore_ascii_case(raw))
            .ok_or_else(|| {
                BridgeError::InvalidInput(format!(
                    "'{raw}' is not one of the options: {:?}",
                    existing.options
                ))
            })?;
        if chosen.iter().any(|c| c.eq_ignore_ascii_case(&spec.label)) {
            return Err(BridgeError::InvalidInput(format!(
                "option '{}' was selected more than once",
                spec.label
            )));
        }
        chosen.push(spec.label.as_str());
    }
    if picked_other && other_text.is_none() {
        return Err(BridgeError::InvalidInput(format!(
            "selecting '{OTHER_LABEL}' requires non-empty 'other_text'"
        )));
    }

    // Canonical card order, independent of click order.
    let selected: Vec<String> = existing
        .option_specs
        .iter()
        .filter(|spec| chosen.contains(&spec.label.as_str()))
        .map(|spec| spec.label.clone())
        .collect();
    let count = selected.len() + usize::from(other_text.is_some());
    let min = usize::try_from(existing.min_selections).unwrap_or(1);
    let max = usize::try_from(existing.max_selections).unwrap_or(usize::MAX);
    if count == 0 {
        return Err(BridgeError::InvalidInput(
            "pick at least one option".to_string(),
        ));
    }
    if count < min || count > max {
        let rule = if max == 1 {
            "exactly one answer".to_string()
        } else if min == max {
            format!("exactly {min} answers")
        } else {
            format!("between {min} and {max} answers")
        };
        return Err(BridgeError::InvalidInput(format!(
            "this decision takes {rule} (got {count}; 'Other' counts as one)"
        )));
    }

    let mut parts = selected.clone();
    if other_text.is_some() {
        parts.push(OTHER_LABEL.to_string());
    }
    Ok(ResolvedDecision {
        state: ApprovalState::Decided,
        summary: parts.join(" + "),
        approved: None,
        selected,
        other_text,
    })
}

/// Refuses a member's decision that their role doesn't cover. The hub owner's handles pass.
fn check_member_decider(
    conn: &Connection,
    handle: &str,
    card: &ApprovalRequest,
) -> BridgeResult<()> {
    let Some(member) = crate::origin::member_of(conn, handle)? else {
        return Ok(());
    };
    if card.kind != ApprovalKind::Approval
        || card.action_kind == bridge_core::TOOL_COMMAND_APPROVAL_ACTION_KIND
    {
        return Err(BridgeError::Conflict(
            "only the hub owner can decide this card".to_string(),
        ));
    }
    if !crate::members::approval_projects(conn, &member)?.contains(&card.project_slug) {
        return Err(BridgeError::Conflict(format!(
            "'{handle}' can't decide cards on '{}': it takes the Admin role there and on every \
             project that shares its repository or checkout",
            card.project_slug
        )));
    }
    Ok(())
}

/// Atomically records the admin decision AND writes the immutable audit message inside the
/// same `BEGIN IMMEDIATE` transaction so a decision can never commit without its audit record.
pub(crate) fn decide_approval(
    conn: &mut Connection,
    input: &DecideApproval,
) -> BridgeResult<(ApprovalRequest, PostedMessageOutcome)> {
    let id = require_non_empty("approval_id", &input.approval_id)?.to_string();
    let decided_by = require_non_empty("decided_by", &input.decided_by)?.to_string();
    let note = input
        .note
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let now_ts = now_utc();
    let now = now_rfc3339();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin decide_approval tx", &err))?;

    let existing = fetch_approval_by_id(&tx, &id)?
        .ok_or_else(|| BridgeError::NotFound(format!("approval '{id}'")))?;

    if existing.state != ApprovalState::Pending {
        return Err(BridgeError::Conflict(format!(
            "approval '{id}' is already {}",
            existing.state
        )));
    }
    check_member_decider(&tx, &decided_by, &existing)?;
    if check_expired_strict(existing.expires_at.as_deref(), now_ts)? {
        tx.execute(
            "UPDATE approvals SET state = 'expired', updated_at = ?1 WHERE id = ?2",
            params![now, id],
        )
        .map_err(|err| map_sqlite_err("mark approval expired", &err))?;
        tx.commit()
            .map_err(|err| map_sqlite_err("commit expired approval tx", &err))?;
        return Err(BridgeError::Conflict(format!(
            "approval '{id}' has expired"
        )));
    }

    let resolved = match existing.kind {
        ApprovalKind::Approval => resolve_approval_choice(&existing, input)?,
        ApprovalKind::Decision => resolve_decision_picks(&existing, input)?,
    };
    let selected_json = serde_json::to_string(&resolved.selected).map_err(|err| {
        BridgeError::Storage(format!("serialize approval selected_options: {err}"))
    })?;

    let updated = tx
        .execute(
            "UPDATE approvals
             SET state = ?1, decision = ?2, decision_approved = ?3, decision_note = ?4,
                 decided_by = ?5, decided_at = ?6, updated_at = ?6,
                 selected_options_json = ?8, decision_text = ?9
             WHERE id = ?7 AND state = 'pending'",
            params![
                resolved.state.as_str(),
                resolved.summary,
                resolved.approved.map(i64::from),
                note,
                decided_by,
                now,
                id,
                selected_json,
                resolved.other_text,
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

    let audit_body = format_decision_audit_message(&result, &decided_by);
    // The body quotes the card's title, target and options, which the requester wrote. Only what
    // the decider typed may mention anyone, because this message carries the decider's authority.
    let typed: Vec<&str> = [&result.decision_text, &result.decision_note]
        .into_iter()
        .filter_map(|text| text.as_deref())
        .collect();
    let audit_outcome = insert_quoting_message_in_tx(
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
        &typed,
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
    if existing.kind == ApprovalKind::Decision {
        return Err(BridgeError::Conflict(format!(
            "'{id}' is a decision card; decision cards are never consumed — read selected_options / decision_text via bridge_approval_get"
        )));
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
    // A role taken back since the decision takes the approval with it.
    if let Some(decider) = existing.decided_by.as_deref() {
        check_member_decider(&tx, decider, &existing)?;
    }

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

pub(crate) fn auto_cancel_approval(
    conn: &mut Connection,
    id: &str,
    note: &str,
) -> BridgeResult<Option<ApprovalRequest>> {
    let id = require_non_empty("approval_id", id)?.to_string();
    let clean_note = note.trim();
    let note_opt = (!clean_note.is_empty()).then(|| clean_note.to_string());
    let now = now_rfc3339();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin auto_cancel_approval tx", &err))?;

    let Some(existing) = fetch_approval_by_id(&tx, &id)? else {
        tx.commit()
            .map_err(|err| map_sqlite_err("commit auto_cancel_approval missing tx", &err))?;
        return Ok(None);
    };
    if existing.state != ApprovalState::Pending {
        tx.commit()
            .map_err(|err| map_sqlite_err("commit auto_cancel_approval non-pending tx", &err))?;
        return Ok(None);
    }

    tx.execute(
        "UPDATE approvals
         SET state = 'cancelled',
             decided_by = 'bridge',
             decided_at = ?1,
             decision_note = COALESCE(?2, decision_note),
             updated_at = ?1
         WHERE id = ?3 AND state = 'pending'",
        params![now, note_opt, id],
    )
    .map_err(|err| map_sqlite_err("auto-cancel approval", &err))?;
    let updated = fetch_approval_by_id(&tx, &id)?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit auto_cancel_approval tx", &err))?;
    Ok(updated)
}

fn fetch_pending_approval_rows(
    tx: &Connection,
    project_slug: Option<&str>,
) -> BridgeResult<Vec<ApprovalRequest>> {
    let (sql, arg): (String, Option<String>) = match project_slug {
        Some(s) => (
            format!(
                "SELECT {APPROVAL_COLUMNS} FROM approvals
                 WHERE state = 'pending' AND project_slug = ?1"
            ),
            Some(s.to_string()),
        ),
        None => (
            format!(
                "SELECT {APPROVAL_COLUMNS} FROM approvals
                 WHERE state = 'pending'"
            ),
            None,
        ),
    };
    let mut stmt = tx
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare pending PR lifecycle approvals", &err))?;
    let mut out = Vec::new();
    if let Some(ref s) = arg {
        let rows = stmt
            .query_map(params![s], |row| Ok(row_to_approval(row)))
            .map_err(|err| map_sqlite_err("query pending PR lifecycle approvals", &err))?;
        for row in rows {
            out.push(row.map_err(|err| map_sqlite_err("read pending approval", &err))??);
        }
    } else {
        let rows = stmt
            .query_map([], |row| Ok(row_to_approval(row)))
            .map_err(|err| map_sqlite_err("query pending PR lifecycle approvals", &err))?;
        for row in rows {
            out.push(row.map_err(|err| map_sqlite_err("read pending approval", &err))??);
        }
    }
    Ok(out)
}

/// Inspects pending PR-merge approval cards and qualifying PR-close/merge decision cards
/// (optionally scoped to `project_slug`) inside an existing write transaction and auto-cancels
/// any whose target PR is already marked `merged` or `closed` (with no open item remaining for
/// that PR number).
pub(crate) fn reconcile_stale_merge_approvals_in_tx(
    tx: &Connection,
    project_slug: Option<&str>,
) -> BridgeResult<Vec<ApprovalRequest>> {
    let slug = project_slug.map(str::trim).filter(|s| !s.is_empty());
    let now = now_rfc3339();
    let pending = fetch_pending_approval_rows(tx, slug)?;
    let mut cancelled = Vec::new();
    for card in pending {
        let Some(pr_number) = bridge_core::reconcilable_pr_number(&card) else {
            continue;
        };
        let states: Vec<(String, Option<String>)> = {
            let mut stmt = tx
                .prepare(
                    "SELECT status, pr_state FROM work_items
                     WHERE project_slug = ?1 AND pr_number = ?2",
                )
                .map_err(|err| map_sqlite_err("prepare merge approval PR status lookup", &err))?;
            let rows = stmt
                .query_map(params![card.project_slug, pr_number.cast_signed()], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
                })
                .map_err(|err| map_sqlite_err("query merge approval PR status", &err))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row.map_err(|err| map_sqlite_err("read PR status", &err))?);
            }
            out
        };
        let is_terminal = |(status, pr_state): &(String, Option<String>)| {
            matches!(status.as_str(), "merged" | "closed")
                || matches!(pr_state.as_deref(), Some("merged" | "closed"))
        };
        if states.is_empty() || states.iter().any(|row| !is_terminal(row)) {
            continue;
        }
        let terminal = if states
            .iter()
            .any(|(status, pr_state)| status == "merged" || pr_state.as_deref() == Some("merged"))
        {
            "merged"
        } else {
            "closed"
        };
        let note = format!("Auto-closed: PR #{pr_number} is already {terminal} on GitHub.");
        tx.execute(
            "UPDATE approvals
             SET state = 'cancelled',
                 decided_by = 'bridge',
                 decided_at = ?1,
                 decision_note = ?2,
                 updated_at = ?1
             WHERE id = ?3 AND state = 'pending'",
            params![now, note, card.id],
        )
        .map_err(|err| map_sqlite_err("auto-cancel stale merge approval", &err))?;
        if let Some(updated) = fetch_approval_by_id(tx, &card.id)? {
            cancelled.push(updated);
        }
    }
    Ok(cancelled)
}

/// Inspects pending PR-merge approval cards and qualifying PR-close/merge decision cards
/// (optionally scoped to `project_slug`) and auto-cancels any whose target PR is already marked
/// `merged` or `closed` (with no open item remaining for that PR number).
pub(crate) fn reconcile_stale_merge_approvals(
    conn: &mut Connection,
    project_slug: Option<&str>,
) -> BridgeResult<Vec<ApprovalRequest>> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin reconcile_stale_merge_approvals tx", &err))?;
    let cancelled = reconcile_stale_merge_approvals_in_tx(&tx, project_slug)?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit reconcile_stale_merge_approvals tx", &err))?;
    Ok(cancelled)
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
                kind: ApprovalKind::Approval,
                action_kind: "test_action".to_string(),
                title: "Test corrupt expiry".to_string(),
                target: "bridge:test".to_string(),
                multi_select: false,
                min_selections: None,
                max_selections: None,
                allow_other: false,
                details: String::new(),
                options: Vec::new(),
                ttl_secs: Some(300),
                post_message: false,
                source: MessageSource::Web,
                session_run_id: None,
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
                selected_options: Vec::new(),
                other_text: None,
                allowed_command: None,
                note: None,
                decided_by: "zane".to_string(),
                decided_by_role: Some(AgentRole::Admin),
                source: MessageSource::Web,
            },
        )
        .unwrap_err();
        assert!(matches!(err, BridgeError::Conflict(_)));

        // expire_due_approvals also fails closed by expiring rows with unreadable timestamps.
        let fetched = get_approval(&conn, &created.id).unwrap().unwrap();
        assert_eq!(fetched.state, ApprovalState::Expired);
    }

    use bridge_core::ApprovalOptionSpec;

    fn db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        init_schema(&conn).unwrap();
        conn
    }

    fn opt(label: &str) -> ApprovalOptionInput {
        ApprovalOptionInput::Label(label.to_string())
    }

    fn rec(label: &str, why: &str) -> ApprovalOptionInput {
        ApprovalOptionInput::Structured(ApprovalOptionSpec {
            label: label.to_string(),
            approves: None,
            description: Some(why.to_string()),
            recommended: true,
        })
    }

    fn decision_input(options: Vec<ApprovalOptionInput>) -> CreateApproval {
        CreateApproval {
            project_slug: "bridge".to_string(),
            channel: "general".to_string(),
            requester_id: "opus-mac".to_string(),
            requester_role: Some(AgentRole::Agent),
            kind: ApprovalKind::Decision,
            action_kind: String::new(),
            title: "Which features ship in v1?".to_string(),
            target: String::new(),
            multi_select: false,
            min_selections: None,
            max_selections: None,
            allow_other: false,
            details: String::new(),
            options,
            ttl_secs: None,
            post_message: true,
            source: MessageSource::Mcp,
            session_run_id: None,
        }
    }

    fn decide(
        conn: &mut Connection,
        id: &str,
        picks: &[&str],
        other: Option<&str>,
    ) -> BridgeResult<(ApprovalRequest, PostedMessageOutcome)> {
        decide_approval(
            conn,
            &DecideApproval {
                approval_id: id.to_string(),
                decision: String::new(),
                selected_options: picks.iter().map(ToString::to_string).collect(),
                other_text: other.map(ToString::to_string),
                allowed_command: None,
                note: None,
                decided_by: "zane".to_string(),
                decided_by_role: Some(AgentRole::Admin),
                source: MessageSource::Web,
            },
        )
    }

    #[test]
    fn multi_select_decision_records_picks_and_other_in_card_order() {
        let mut conn = db();
        let mut input = decision_input(vec![
            opt("Streaming"),
            rec("Replay", "shares the event schema"),
            rec("Diff review", "biggest iPhone win"),
        ]);
        input.multi_select = true;
        input.allow_other = true;
        input.max_selections = Some(3);
        let (card, posted) = create_approval(&mut conn, &input).unwrap();
        assert_eq!(card.kind, ApprovalKind::Decision);
        assert_eq!(card.action_kind, "decision");
        assert_eq!(card.target, "general");
        assert_eq!((card.min_selections, card.max_selections), (1, 3));
        let body = posted.unwrap().message.body;
        assert!(body.starts_with("[Decision Needed]"), "{body}");
        assert!(body.contains("**Replay** (recommended): shares the event schema"));
        assert!(body.contains("**Other…**"));

        // Picks given out of order and in different case; Other counts as one selection.
        let (decided, audit) = decide(
            &mut conn,
            &card.id,
            &["diff review", "Streaming"],
            Some("plan board"),
        )
        .unwrap();
        assert_eq!(decided.state, ApprovalState::Decided);
        assert_eq!(decided.decision_approved, None);
        assert_eq!(decided.selected_options, vec!["Streaming", "Diff review"]);
        assert_eq!(decided.decision_text.as_deref(), Some("plan board"));
        assert_eq!(
            decided.decision.as_deref(),
            Some("Streaming + Diff review + Other")
        );
        assert!(audit.message.body.contains("[Decision Made]"));
        assert!(audit.message.body.contains("Other: plan board"));

        // Round-trips through SQLite.
        let fetched = get_approval(&conn, &card.id).unwrap().unwrap();
        assert_eq!(fetched.selected_options, decided.selected_options);
        assert!(fetched.multi_select && fetched.allow_other);

        // Decision cards are never consumed.
        let err = consume_approval(&mut conn, &card.id, "opus-mac").unwrap_err();
        assert!(matches!(err, BridgeError::Conflict(_)));
    }

    #[test]
    fn decision_selection_limits_and_other_rules_are_enforced() {
        let mut conn = db();
        let mut input = decision_input(vec![opt("A"), opt("B"), opt("C")]);
        input.multi_select = true;
        input.min_selections = Some(2);
        let (card, _) = create_approval(&mut conn, &input).unwrap();
        assert_eq!((card.min_selections, card.max_selections), (2, 3));

        let too_few = decide(&mut conn, &card.id, &["A"], None).unwrap_err();
        assert!(matches!(too_few, BridgeError::InvalidInput(_)));
        let dup = decide(&mut conn, &card.id, &["A", "a"], None).unwrap_err();
        assert!(matches!(dup, BridgeError::InvalidInput(_)));
        let unknown = decide(&mut conn, &card.id, &["A", "Z"], None).unwrap_err();
        assert!(matches!(unknown, BridgeError::InvalidInput(_)));
        let no_other = decide(&mut conn, &card.id, &["A"], Some("x")).unwrap_err();
        assert!(matches!(no_other, BridgeError::InvalidInput(_)));
        // Failed attempts leave the card pending.
        assert_eq!(
            get_approval(&conn, &card.id).unwrap().unwrap().state,
            ApprovalState::Pending
        );
        decide(&mut conn, &card.id, &["C", "A"], None).unwrap();
    }

    #[test]
    fn single_choice_decision_accepts_legacy_decision_field_and_other_alone() {
        let mut conn = db();
        let mut input = decision_input(vec![opt("Yes"), opt("No")]);
        input.allow_other = true;
        let (card, _) = create_approval(&mut conn, &input).unwrap();
        assert_eq!((card.min_selections, card.max_selections), (1, 1));
        // Two answers on a single-choice card is rejected.
        assert!(decide(&mut conn, &card.id, &["Yes"], Some("but later")).is_err());
        // "Other" pick without text is rejected.
        assert!(decide(&mut conn, &card.id, &["Other"], None).is_err());

        let (decided, _) = decide(&mut conn, &card.id, &["Other"], Some("Ask neon")).unwrap();
        assert_eq!(decided.selected_options, Vec::<String>::new());
        assert_eq!(decided.decision.as_deref(), Some("Other"));
        assert_eq!(decided.decision_text.as_deref(), Some("Ask neon"));

        // Legacy clients that only send `decision` still work for single picks.
        let (card2, _) =
            create_approval(&mut conn, &decision_input(vec![opt("Yes"), opt("No")])).unwrap();
        let (decided2, _) = decide_approval(
            &mut conn,
            &DecideApproval {
                approval_id: card2.id.clone(),
                decision: "no".to_string(),
                selected_options: Vec::new(),
                other_text: None,
                allowed_command: None,
                note: Some("not now".to_string()),
                decided_by: "zane".to_string(),
                decided_by_role: Some(AgentRole::Admin),
                source: MessageSource::Web,
            },
        )
        .unwrap();
        assert_eq!(decided2.selected_options, vec!["No"]);
        assert_eq!(decided2.state, ApprovalState::Decided);
    }

    #[test]
    fn create_rejects_invalid_decision_and_approval_shapes() {
        let mut conn = db();
        // Two recommendations on a single-choice decision.
        let two_rec = decision_input(vec![rec("A", "a"), rec("B", "b")]);
        assert!(create_approval(&mut conn, &two_rec).is_err());
        // Recommended without a description.
        let bare_rec = decision_input(vec![
            ApprovalOptionInput::Structured(ApprovalOptionSpec {
                label: "A".to_string(),
                approves: None,
                description: None,
                recommended: true,
            }),
            opt("B"),
        ]);
        assert!(create_approval(&mut conn, &bare_rec).is_err());
        // "Other" is reserved when allow_other is on.
        let mut reserved = decision_input(vec![opt("A"), opt("other")]);
        reserved.allow_other = true;
        assert!(create_approval(&mut conn, &reserved).is_err());
        // Decision options can't approve.
        let approving = decision_input(vec![
            ApprovalOptionInput::Structured(ApprovalOptionSpec {
                label: "Ship".to_string(),
                approves: Some(true),
                description: None,
                recommended: false,
            }),
            opt("Wait"),
        ]);
        assert!(create_approval(&mut conn, &approving).is_err());
        // max_selections larger than available choices.
        let mut too_many = decision_input(vec![opt("A"), opt("B")]);
        too_many.multi_select = true;
        too_many.max_selections = Some(3);
        assert!(create_approval(&mut conn, &too_many).is_err());
        // Decision-only flags on an approval card.
        let mut gate = decision_input(Vec::new());
        gate.kind = ApprovalKind::Approval;
        gate.action_kind = "deploy".to_string();
        gate.target = "hub".to_string();
        gate.multi_select = true;
        assert!(create_approval(&mut conn, &gate).is_err());
        // Approval cards still need an explicit target.
        gate.multi_select = false;
        gate.target = String::new();
        assert!(create_approval(&mut conn, &gate).is_err());
        // Structured approval option without `approves` is rejected.
        gate.target = "hub".to_string();
        gate.options = vec![
            ApprovalOptionInput::Structured(ApprovalOptionSpec {
                label: "Ship".to_string(),
                approves: None,
                description: None,
                recommended: false,
            }),
            opt("Reject"),
        ];
        assert!(create_approval(&mut conn, &gate).is_err());
    }

    #[test]
    fn other_only_answer_ignores_summary_in_decision_field() {
        let mut conn = db();
        let mut input = decision_input(vec![opt("A"), opt("B")]);
        input.allow_other = true;
        let (card, _) = create_approval(&mut conn, &input).unwrap();
        let (decided, _) = decide_approval(
            &mut conn,
            &DecideApproval {
                approval_id: card.id.clone(),
                decision: "Other: foo".to_string(),
                selected_options: Vec::new(),
                other_text: Some("foo".to_string()),
                allowed_command: None,
                note: None,
                decided_by: "zane".to_string(),
                decided_by_role: Some(AgentRole::Admin),
                source: MessageSource::Web,
            },
        )
        .unwrap();
        assert_eq!(decided.selected_options, Vec::<String>::new());
        assert_eq!(decided.decision_text.as_deref(), Some("foo"));
        assert_eq!(decided.decision.as_deref(), Some("Other"));
    }

    #[test]
    fn decide_input_accepts_decision_text_alias_for_other_text() {
        let parsed: DecideApproval = serde_json::from_value(serde_json::json!({
            "approval_id": "apr-x",
            "selected_options": ["A"],
            "decision_text": "something else",
            "decided_by": "zane",
        }))
        .unwrap();
        assert_eq!(parsed.other_text.as_deref(), Some("something else"));
        assert_eq!(parsed.decision, "");
    }

    #[test]
    fn approval_cards_keep_single_choice_semantics() {
        let mut conn = db();
        let mut gate = decision_input(Vec::new());
        gate.kind = ApprovalKind::Approval;
        gate.action_kind = "deploy".to_string();
        gate.target = "hub".to_string();
        let (card, posted) = create_approval(&mut conn, &gate).unwrap();
        assert!(
            posted
                .unwrap()
                .message
                .body
                .starts_with("[Approval Requested]")
        );
        assert!(decide(&mut conn, &card.id, &["Approve", "Reject"], None).is_err());
        assert!(decide(&mut conn, &card.id, &["Approve"], Some("x")).is_err());
        let (decided, audit) = decide(&mut conn, &card.id, &["approve"], None).unwrap();
        assert_eq!(decided.state, ApprovalState::Approved);
        assert_eq!(decided.decision_approved, Some(true));
        assert_eq!(decided.selected_options, vec!["Approve"]);
        assert!(audit.message.body.contains("[Approval Decided]"));
        let consumed = consume_approval(&mut conn, &card.id, "opus-mac").unwrap();
        assert!(consumed.used_at.is_some());
    }

    #[test]
    fn decision_answer_mentions_only_the_requester_not_names_in_card_text() {
        let mut conn = db();
        let mut input = decision_input(vec![opt("Yes @neon-mac"), opt("No")]);
        input.title = "Ship it @helium-mac".to_string();
        let (card, _) = create_approval(&mut conn, &input).unwrap();
        let (_, audit) = decide(&mut conn, &card.id, &["Yes @neon-mac"], None).unwrap();
        // The answer still quotes the card in full.
        assert!(audit.message.body.contains("Ship it @helium-mac"));
        assert!(audit.message.body.contains("Yes @neon-mac"));
        assert_eq!(audit.message.mentions, vec!["opus-mac"]);

        let stored: String = conn
            .query_row(
                "SELECT mentions_json FROM messages WHERE seq = ?1",
                params![audit.message.seq],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored, r#"["opus-mac"]"#);
    }

    #[test]
    fn approval_answer_mentions_only_the_requester_not_names_in_card_text() {
        let mut conn = db();
        let mut gate = decision_input(Vec::new());
        gate.kind = ApprovalKind::Approval;
        gate.title = "Deploy @helium-mac".to_string();
        gate.action_kind = "deploy @argon-mac".to_string();
        gate.target = "hub @all".to_string();
        gate.options = [("Ship @neon-mac", true), ("Stop", false)]
            .into_iter()
            .map(|(label, approves)| {
                ApprovalOptionInput::Structured(ApprovalOptionSpec {
                    label: label.to_string(),
                    approves: Some(approves),
                    description: None,
                    recommended: false,
                })
            })
            .collect();
        let (card, _) = create_approval(&mut conn, &gate).unwrap();
        let (_, audit) = decide(&mut conn, &card.id, &["Ship @neon-mac"], None).unwrap();
        assert!(audit.message.body.contains("hub @all"));
        assert_eq!(audit.message.mentions, vec!["opus-mac"]);
    }

    #[test]
    fn names_the_decider_typed_are_mentioned() {
        let mut conn = db();
        let mut input = decision_input(vec![opt("Yes"), opt("No")]);
        input.title = "Ship it @helium-mac".to_string();
        input.allow_other = true;
        let (card, _) = create_approval(&mut conn, &input).unwrap();
        let (_, audit) = decide_approval(
            &mut conn,
            &DecideApproval {
                approval_id: card.id,
                decision: String::new(),
                selected_options: Vec::new(),
                other_text: Some("ask @neon-mac first".to_string()),
                allowed_command: None,
                note: Some("cc @argon-mac".to_string()),
                decided_by: "zane".to_string(),
                decided_by_role: Some(AgentRole::Admin),
                source: MessageSource::Web,
            },
        )
        .unwrap();
        assert_eq!(
            audit.message.mentions,
            vec!["argon-mac", "neon-mac", "opus-mac"]
        );
    }

    fn insert_pr_item(conn: &mut Connection, pr_number: u64, status: bridge_core::ItemStatus) {
        crate::items::create_item(
            conn,
            bridge_core::CreateItem {
                project_slug: "bridge".to_string(),
                external_id: None,
                title: format!("PR #{pr_number}"),
                kind: bridge_core::ItemKind::Pr,
                status: Some(status),
                priority: bridge_core::Priority::P2,
                description: String::new(),
                author_id: "worker-bot".to_string(),
                author_model: None,
                pr_number: Some(pr_number),
                pr_url: None,
                branch: None,
                head_sha: None,
                checks_status: None,
                is_draft: false,
                is_fork: false,
                parent_id: None,
                blocked_by: Vec::new(),
                acceptance_criteria: Vec::new(),
                external_readonly: false,
                needs_human: false,
                milestone_id: None,
                from_github_sync: true,
                allow_checks_event: false,
            },
        )
        .unwrap();
    }

    #[test]
    fn reconcile_cancels_closed_or_merged_pr_decisions_and_preserves_unrelated_ones() {
        let mut conn = db();
        insert_pr_item(&mut conn, 108, bridge_core::ItemStatus::Closed);
        insert_pr_item(&mut conn, 221, bridge_core::ItemStatus::Merged);
        insert_pr_item(&mut conn, 222, bridge_core::ItemStatus::InReview);

        // 1. PR-close Decision targeting `owner/repo PR #108` -> auto-cancels (closed).
        let mut close_108 = decision_input(vec![opt("Closed on GitHub"), opt("Keep open")]);
        close_108.title = "Please close PR #108 on GitHub (replaced by merged #111)".to_string();
        close_108.target = "org/repo PR #108".to_string();
        let (close_108_card, _) = create_approval(&mut conn, &close_108).unwrap();

        // 2. PR-close Decision targeting `owner/repo#221` -> auto-cancels (merged).
        let mut close_221 = decision_input(vec![opt("Closed on GitHub"), opt("Keep open")]);
        close_221.title = "Close superseded PR #221 on GitHub (landed via PR #227)".to_string();
        close_221.target = "org/repo#221".to_string();
        let (close_221_card, _) = create_approval(&mut conn, &close_221).unwrap();

        // 3. PR-close Decision for still-open PR #222 -> stays pending.
        let mut close_open = decision_input(vec![opt("Closed on GitHub"), opt("Keep open")]);
        close_open.title = "Close superseded PR #222 on GitHub".to_string();
        close_open.target = "org/repo#222".to_string();
        let (close_open_card, _) = create_approval(&mut conn, &close_open).unwrap();

        // 4. Unrelated architecture Decision targeting closed PR #108 -> stays pending!
        let mut unrelated_pr_decision = decision_input(vec![opt("SQLite"), opt("Postgres")]);
        unrelated_pr_decision.title =
            "Architecture decision for PR #108: storage engine".to_string();
        unrelated_pr_decision.target = "org/repo PR #108".to_string();
        let (unrelated_pr_card, _) = create_approval(&mut conn, &unrelated_pr_decision).unwrap();

        // 5. Item-targeted Decision with close-PR title -> stays pending!
        let mut item_targeted = decision_input(vec![opt("Done"), opt("Keep")]);
        item_targeted.title = "Please close PR #108 on GitHub".to_string();
        item_targeted.target = "item:abc-123".to_string();
        let (item_targeted_card, _) = create_approval(&mut conn, &item_targeted).unwrap();

        // 6. Standard `merge_pr` Approval for merged PR #221 -> still auto-cancels!
        let mut merge_221 = decision_input(Vec::new());
        merge_221.kind = ApprovalKind::Approval;
        merge_221.action_kind = "merge_pr".to_string();
        merge_221.title = "Merge PR #221".to_string();
        merge_221.target = "org/repo#221".to_string();
        let (merge_221_card, _) = create_approval(&mut conn, &merge_221).unwrap();

        let cancelled = reconcile_stale_merge_approvals(&mut conn, Some("bridge")).unwrap();
        let cancelled_ids: std::collections::BTreeSet<&str> =
            cancelled.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(cancelled.len(), 3);
        assert!(cancelled_ids.contains(close_108_card.id.as_str()));
        assert!(cancelled_ids.contains(close_221_card.id.as_str()));
        assert!(cancelled_ids.contains(merge_221_card.id.as_str()));

        let after_108 = get_approval(&conn, &close_108_card.id).unwrap().unwrap();
        assert_eq!(after_108.state, ApprovalState::Cancelled);
        assert_eq!(after_108.decided_by.as_deref(), Some("bridge"));
        assert_eq!(
            after_108.decision_note.as_deref(),
            Some("Auto-closed: PR #108 is already closed on GitHub.")
        );

        let after_221 = get_approval(&conn, &close_221_card.id).unwrap().unwrap();
        assert_eq!(after_221.state, ApprovalState::Cancelled);
        assert_eq!(
            after_221.decision_note.as_deref(),
            Some("Auto-closed: PR #221 is already merged on GitHub.")
        );

        for kept_id in [
            &close_open_card.id,
            &unrelated_pr_card.id,
            &item_targeted_card.id,
        ] {
            let kept = get_approval(&conn, kept_id).unwrap().unwrap();
            assert_eq!(
                kept.state,
                ApprovalState::Pending,
                "card {kept_id} ({}) must remain pending",
                kept.title
            );
        }
    }

    #[test]
    fn list_approvals_orders_recent_activity_first_and_filters_by_kind() {
        let mut conn = db();
        let make_approval = |target: &str, title: &str| {
            let mut input = decision_input(Vec::new());
            input.kind = ApprovalKind::Approval;
            input.action_kind = "deploy".to_string();
            input.target = target.to_string();
            input.title = title.to_string();
            input
        };
        let bridge_filter = |state| ApprovalFilter {
            project_slug: Some("bridge".to_string()),
            channel: None,
            state,
            limit: Some(50),
        };

        // Older decision decided MOST recently, newer approval decided earlier, expired approval,
        // and a pending decision card.
        let (older_dec, _) =
            create_approval(&mut conn, &decision_input(vec![opt("A"), opt("B")])).unwrap();
        let (newer_apr, _) =
            create_approval(&mut conn, &make_approval("hub", "Deploy hub")).unwrap();
        let (pending_dec, _) =
            create_approval(&mut conn, &decision_input(vec![opt("X"), opt("Y")])).unwrap();
        let (expired_apr, _) =
            create_approval(&mut conn, &make_approval("hub:dev", "Expired deploy")).unwrap();

        decide(&mut conn, &newer_apr.id, &["Approve"], None).unwrap();
        decide(&mut conn, &older_dec.id, &["A"], None).unwrap();

        // Pin deterministic timestamps so `older_dec` has an older `created_at` but a newer
        // `decided_at`, and `expired_apr` has a mid-timeline `updated_at` with `decided_at = NULL`.
        for (sql, id) in [
            (
                "UPDATE approvals SET created_at = '2026-01-01T00:00:00.000Z', decided_at = '2026-01-03T12:00:00.000Z', updated_at = '2026-01-03T12:00:00.000Z' WHERE id = ?1",
                &older_dec.id,
            ),
            (
                "UPDATE approvals SET created_at = '2026-01-02T00:00:00.000Z', decided_at = '2026-01-02T01:00:00.000Z', updated_at = '2026-01-02T01:00:00.000Z' WHERE id = ?1",
                &newer_apr.id,
            ),
            (
                "UPDATE approvals SET created_at = '2026-01-01T06:00:00.000Z', updated_at = '2026-01-01T06:00:00.000Z' WHERE id = ?1",
                &pending_dec.id,
            ),
            (
                "UPDATE approvals SET state = 'expired', created_at = '2026-01-01T00:00:00.000Z', decided_at = NULL, updated_at = '2026-01-02T12:00:00.000Z' WHERE id = ?1",
                &expired_apr.id,
            ),
        ] {
            conn.execute(sql, params![id]).unwrap();
        }

        let all = list_approvals(&conn, &bridge_filter(None)).unwrap();
        let ids: Vec<&str> = all.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                pending_dec.id.as_str(),
                older_dec.id.as_str(),
                expired_apr.id.as_str(),
                newer_apr.id.as_str(),
            ],
            "pending card stays first, then resolved cards sort newest activity first"
        );

        let expired_only =
            list_approvals(&conn, &bridge_filter(Some(ApprovalState::Expired))).unwrap();
        assert_eq!(expired_only.len(), 1);
        assert_eq!(expired_only[0].id, expired_apr.id);

        let decisions_only =
            list_approvals_with_kind(&conn, &bridge_filter(None), Some(ApprovalKind::Decision))
                .unwrap();
        assert_eq!(decisions_only.len(), 2);
        assert!(
            decisions_only
                .iter()
                .all(|c| c.kind == ApprovalKind::Decision)
        );

        let approvals_only =
            list_approvals_with_kind(&conn, &bridge_filter(None), Some(ApprovalKind::Approval))
                .unwrap();
        assert_eq!(approvals_only.len(), 2);
        assert!(
            approvals_only
                .iter()
                .all(|c| c.kind == ApprovalKind::Approval)
        );
    }
}
