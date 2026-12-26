//! Persistent SQLite operations for first-class approval/decision cards and forum thread follows.

use bridge_core::{
    ApprovalFilter, ApprovalRequest, ApprovalState, BridgeError, BridgeResult, CreateApproval,
    DecideApproval, ThreadFollow, is_expired, now_rfc3339, now_utc, rfc3339_after_secs_from,
};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params, params_from_iter};
use uuid::Uuid;

use crate::helpers::{map_sqlite_err, parse_stored_enum, require_non_empty, usize_to_i64};

const APPROVAL_COLUMNS: &str = "
    id, project_slug, channel, message_seq, requester_id, action_kind, title, target,
    details, options_json, state, decision, decision_note, decided_by, decided_at,
    expires_at, created_at, updated_at
";

const MAX_APPROVAL_OPTIONS: usize = 6;

fn row_to_approval(row: &Row<'_>) -> BridgeResult<ApprovalRequest> {
    let options_json: String = row
        .get(9)
        .map_err(|err| map_sqlite_err("read approvals.options_json", &err))?;
    let options: Vec<String> = serde_json::from_str(&options_json)
        .map_err(|err| BridgeError::Storage(format!("corrupt approvals.options_json: {err}")))?;
    let state_raw: String = row
        .get(10)
        .map_err(|err| map_sqlite_err("read approvals.state", &err))?;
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
        state: parse_stored_enum::<ApprovalState>("approvals.state", &state_raw)?,
        decision: row
            .get(11)
            .map_err(|err| map_sqlite_err("read approvals.decision", &err))?,
        decision_note: row
            .get(12)
            .map_err(|err| map_sqlite_err("read approvals.decision_note", &err))?,
        decided_by: row
            .get(13)
            .map_err(|err| map_sqlite_err("read approvals.decided_by", &err))?,
        decided_at: row
            .get(14)
            .map_err(|err| map_sqlite_err("read approvals.decided_at", &err))?,
        expires_at: row
            .get(15)
            .map_err(|err| map_sqlite_err("read approvals.expires_at", &err))?,
        created_at: row
            .get(16)
            .map_err(|err| map_sqlite_err("read approvals.created_at", &err))?,
        updated_at: row
            .get(17)
            .map_err(|err| map_sqlite_err("read approvals.updated_at", &err))?,
    })
}

fn fetch_approval_by_id(conn: &Connection, id: &str) -> BridgeResult<Option<ApprovalRequest>> {
    let sql = format!("SELECT {APPROVAL_COLUMNS} FROM approvals WHERE id = ?1");
    conn.query_row(&sql, params![id], |row| Ok(row_to_approval(row)))
        .optional()
        .map_err(|err| map_sqlite_err("query approval by id", &err))?
        .transpose()
}

fn expire_due_approvals(conn: &Connection) -> BridgeResult<()> {
    let now = now_rfc3339();
    conn.execute(
        "UPDATE approvals
         SET state = 'expired', updated_at = ?1
         WHERE state = 'pending' AND expires_at IS NOT NULL AND expires_at <= ?1",
        params![now],
    )
    .map_err(|err| map_sqlite_err("expire due approvals", &err))?;
    Ok(())
}

fn normalize_options(raw: &[String]) -> BridgeResult<Vec<String>> {
    if raw.is_empty() {
        return Ok(vec!["Approve".to_string(), "Reject".to_string()]);
    }
    let mut cleaned = Vec::new();
    for opt in raw {
        let trimmed = opt.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !cleaned
            .iter()
            .any(|existing: &String| existing.eq_ignore_ascii_case(trimmed))
        {
            cleaned.push(trimmed.chars().take(80).collect());
        }
    }
    if cleaned.len() < 2 {
        return Err(BridgeError::InvalidInput(
            "approval options must contain at least 2 distinct non-empty choices".to_string(),
        ));
    }
    if cleaned.len() > MAX_APPROVAL_OPTIONS {
        return Err(BridgeError::InvalidInput(format!(
            "approval options cannot exceed {MAX_APPROVAL_OPTIONS} choices"
        )));
    }
    Ok(cleaned)
}

pub(crate) fn create_approval(
    conn: &mut Connection,
    input: &CreateApproval,
) -> BridgeResult<ApprovalRequest> {
    let project_slug = require_non_empty("project_slug", &input.project_slug)?.to_string();
    let channel = require_non_empty("channel", &input.channel)?.to_string();
    let requester_id = require_non_empty("requester_id", &input.requester_id)?.to_string();
    let action_kind = require_non_empty("action_kind", &input.action_kind)?.to_string();
    let title = require_non_empty("title", &input.title)?.to_string();
    let target = require_non_empty("target", &input.target)?.to_string();
    let details = input.details.trim().to_string();
    let options = normalize_options(&input.options)?;
    let options_json = serde_json::to_string(&options)
        .map_err(|err| BridgeError::Storage(format!("serialize approval options: {err}")))?;

    let now_ts = now_utc();
    let now = now_rfc3339();
    let expires_at = input
        .ttl_secs
        .filter(|&ttl| ttl > 0)
        .map(|ttl| rfc3339_after_secs_from(now_ts, ttl.min(30 * 86_400)))
        .transpose()?;

    let id = format!("apr-{}", Uuid::new_v4());
    conn.execute(
        "INSERT INTO approvals (
            id, project_slug, channel, message_seq, requester_id, action_kind, title, target,
            details, options_json, state, decision, decision_note, decided_by, decided_at,
            expires_at, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'pending', NULL, NULL, NULL, NULL, ?11, ?12, ?12)",
        params![
            id,
            project_slug,
            channel,
            input.message_seq,
            requester_id,
            action_kind,
            title,
            target,
            details,
            options_json,
            expires_at,
            now,
        ],
    )
    .map_err(|err| map_sqlite_err("insert approval", &err))?;

    Ok(ApprovalRequest {
        id,
        project_slug,
        channel,
        message_seq: input.message_seq,
        requester_id,
        action_kind,
        title,
        target,
        details,
        options,
        state: ApprovalState::Pending,
        decision: None,
        decision_note: None,
        decided_by: None,
        decided_at: None,
        expires_at,
        created_at: now.clone(),
        updated_at: now,
    })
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
        out.push(parsed?);
    }
    Ok(out)
}

pub(crate) fn decide_approval(
    conn: &mut Connection,
    input: &DecideApproval,
) -> BridgeResult<ApprovalRequest> {
    let id = require_non_empty("approval_id", &input.approval_id)?.to_string();
    let decision_raw = require_non_empty("decision", &input.decision)?;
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
    if let Some(ref exp) = existing.expires_at
        && is_expired(exp, now_ts).unwrap_or(false)
    {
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

    let canonical = existing
        .options
        .iter()
        .find(|opt| opt.eq_ignore_ascii_case(decision_raw))
        .cloned()
        .ok_or_else(|| {
            BridgeError::InvalidInput(format!(
                "decision '{}' is not one of the allowed options: {:?}",
                decision_raw, existing.options
            ))
        })?;

    let next_state = if canonical.eq_ignore_ascii_case("approve") {
        ApprovalState::Approved
    } else if canonical.eq_ignore_ascii_case("reject") {
        ApprovalState::Rejected
    } else {
        ApprovalState::Decided
    };

    let updated = tx
        .execute(
            "UPDATE approvals
             SET state = ?1, decision = ?2, decision_note = ?3, decided_by = ?4,
                 decided_at = ?5, updated_at = ?5
             WHERE id = ?6 AND state = 'pending'",
            params![next_state.as_str(), canonical, note, decided_by, now, id],
        )
        .map_err(|err| map_sqlite_err("update decided approval", &err))?;
    if updated == 0 {
        return Err(BridgeError::Conflict(format!(
            "approval '{id}' was concurrently updated"
        )));
    }

    let result = fetch_approval_by_id(&tx, &id)?
        .ok_or_else(|| BridgeError::Storage("decided approval disappeared".to_string()))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit decide_approval tx", &err))?;
    Ok(result)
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
