//! `SQLite` persistence and automatic dispatch-lifecycle synchronization for cross-model subagents.

use bridge_core::{
    BridgeError, BridgeResult, CreateSubagentTask, DispatchRun, DispatchRunState,
    MAX_SUBAGENT_DEPTH, MAX_SUBAGENT_PROMPT_CHARS, MAX_SUBAGENT_RESULT_SUMMARY_CHARS,
    MAX_SUBAGENT_ROLE_CHARS, RunEventData, SteerMode, SubagentFilter, SubagentStatus, SubagentTask,
    SubagentWorktreeMode, UpdateSubagentTask, now_rfc3339, subagent_channel,
    subagent_id_from_channel,
};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params, params_from_iter};
use uuid::Uuid;

use crate::helpers::{
    decode_json, is_unique_violation, map_sqlite_err, parse_stored_enum, require_non_empty,
    usize_to_i64,
};

const DEFAULT_SUBAGENT_LIST_LIMIT: usize = 50;
const MAX_SUBAGENT_LIST_LIMIT: usize = 200;

const SUBAGENT_COLUMNS: &str = "
    id, project_slug, parent_run_id, parent_agent_id, parent_item_id, target_agent_id,
    role, prompt, worktree_mode, model_override, effort, depth, channel, branch,
    child_run_id, status, result_summary, error, created_at, updated_at, finished_at
";

fn row_to_subagent(row: &Row<'_>) -> BridgeResult<SubagentTask> {
    let col =
        |name: &str, err: &rusqlite::Error| map_sqlite_err(&format!("read subagents.{name}"), err);
    let mode_raw: String = row.get(8).map_err(|e| col("worktree_mode", &e))?;
    let depth_raw: i64 = row.get(11).map_err(|e| col("depth", &e))?;
    let status_raw: String = row.get(15).map_err(|e| col("status", &e))?;
    let depth = u32::try_from(depth_raw).map_err(|_| {
        BridgeError::Storage(format!("invalid stored subagents.depth value: {depth_raw}"))
    })?;

    Ok(SubagentTask {
        id: row.get(0).map_err(|e| col("id", &e))?,
        project_slug: row.get(1).map_err(|e| col("project_slug", &e))?,
        parent_run_id: row.get(2).map_err(|e| col("parent_run_id", &e))?,
        parent_agent_id: row.get(3).map_err(|e| col("parent_agent_id", &e))?,
        parent_item_id: row.get(4).map_err(|e| col("parent_item_id", &e))?,
        target_agent_id: row.get(5).map_err(|e| col("target_agent_id", &e))?,
        role: row.get(6).map_err(|e| col("role", &e))?,
        prompt: row.get(7).map_err(|e| col("prompt", &e))?,
        worktree_mode: parse_stored_enum::<SubagentWorktreeMode>(
            "subagents.worktree_mode",
            &mode_raw,
        )?,
        model_override: row.get(9).map_err(|e| col("model_override", &e))?,
        effort: row.get(10).map_err(|e| col("effort", &e))?,
        depth,
        channel: row.get(12).map_err(|e| col("channel", &e))?,
        branch: row.get(13).map_err(|e| col("branch", &e))?,
        child_run_id: row.get(14).map_err(|e| col("child_run_id", &e))?,
        status: parse_stored_enum::<SubagentStatus>("subagents.status", &status_raw)?,
        result_summary: row.get(16).map_err(|e| col("result_summary", &e))?,
        error: row.get(17).map_err(|e| col("error", &e))?,
        created_at: row.get(18).map_err(|e| col("created_at", &e))?,
        updated_at: row.get(19).map_err(|e| col("updated_at", &e))?,
        finished_at: row.get(20).map_err(|e| col("finished_at", &e))?,
    })
}

fn clean_opt(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn truncate_summary(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut chars = trimmed.chars();
    let head: String = chars
        .by_ref()
        .take(MAX_SUBAGENT_RESULT_SUMMARY_CHARS)
        .collect();
    if chars.next().is_some() {
        let mut out: String = head
            .chars()
            .take(MAX_SUBAGENT_RESULT_SUMMARY_CHARS.saturating_sub(1))
            .collect();
        out.push('…');
        Some(out)
    } else {
        Some(head)
    }
}

fn resolve_subagent_id(raw: Option<&str>) -> BridgeResult<String> {
    if let Some(explicit) = raw {
        let trimmed = require_non_empty("id", explicit)?;
        if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(BridgeError::InvalidInput(
                "subagent id must not contain whitespace or control characters".to_string(),
            ));
        }
        Ok(trimmed.to_string())
    } else {
        let hex: String = Uuid::new_v4()
            .simple()
            .to_string()
            .chars()
            .take(8)
            .collect();
        Ok(format!("sub-{hex}"))
    }
}

pub(crate) fn get_subagent(conn: &Connection, id: &str) -> BridgeResult<Option<SubagentTask>> {
    let id = id.trim();
    if id.is_empty() {
        return Ok(None);
    }
    let sql = format!("SELECT {SUBAGENT_COLUMNS} FROM subagents WHERE id = ?1");
    conn.query_row(&sql, params![id], |row| Ok(row_to_subagent(row)))
        .optional()
        .map_err(|err| map_sqlite_err("query subagent by id", &err))?
        .transpose()
}

pub(crate) fn get_subagent_by_channel(
    conn: &Connection,
    channel: &str,
) -> BridgeResult<Option<SubagentTask>> {
    let channel = channel.trim();
    if channel.is_empty() {
        return Ok(None);
    }
    let sql = format!("SELECT {SUBAGENT_COLUMNS} FROM subagents WHERE channel = ?1");
    conn.query_row(&sql, params![channel], |row| Ok(row_to_subagent(row)))
        .optional()
        .map_err(|err| map_sqlite_err("query subagent by channel", &err))?
        .transpose()
}

pub(crate) fn create_subagent(
    conn: &mut Connection,
    input: &CreateSubagentTask,
) -> BridgeResult<SubagentTask> {
    if input.depth > MAX_SUBAGENT_DEPTH {
        return Err(BridgeError::InvalidInput(format!(
            "subagent depth {} exceeds maximum allowed depth {MAX_SUBAGENT_DEPTH}",
            input.depth
        )));
    }
    let id = resolve_subagent_id(input.id.as_deref())?;
    let project_slug = require_non_empty("project_slug", &input.project_slug)?.to_string();
    let parent_agent_id = require_non_empty("parent_agent_id", &input.parent_agent_id)?.to_string();
    let target_agent_id = require_non_empty("target_agent_id", &input.target_agent_id)?.to_string();
    let prompt = require_non_empty("prompt", &input.prompt)?.to_string();
    if prompt.chars().count() > MAX_SUBAGENT_PROMPT_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "prompt must be at most {MAX_SUBAGENT_PROMPT_CHARS} characters"
        )));
    }
    let role = clean_opt(input.role.as_deref());
    if let Some(ref role_str) = role
        && role_str.chars().count() > MAX_SUBAGENT_ROLE_CHARS
    {
        return Err(BridgeError::InvalidInput(format!(
            "role must be at most {MAX_SUBAGENT_ROLE_CHARS} characters"
        )));
    }
    let parent_run_id = clean_opt(input.parent_run_id.as_deref());
    let parent_item_id = clean_opt(input.parent_item_id.as_deref());
    let model_override = clean_opt(input.model_override.as_deref());
    let effort = clean_opt(input.effort.as_deref());
    let channel = subagent_channel(&id);
    let now = now_rfc3339();

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin create_subagent tx", &err))?;
    tx.execute(
        "INSERT INTO subagents (
            id, project_slug, parent_run_id, parent_agent_id, parent_item_id, target_agent_id,
            role, prompt, worktree_mode, model_override, effort, depth, channel, branch,
            child_run_id, status, result_summary, error, created_at, updated_at, finished_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, NULL,
            NULL, ?14, NULL, NULL, ?15, ?15, NULL
         )",
        params![
            id,
            project_slug,
            parent_run_id,
            parent_agent_id,
            parent_item_id,
            target_agent_id,
            role,
            prompt,
            input.worktree_mode.as_str(),
            model_override,
            effort,
            i64::from(input.depth),
            channel,
            SubagentStatus::Queued.as_str(),
            now,
        ],
    )
    .map_err(|err| {
        if is_unique_violation(&err) {
            BridgeError::Conflict(format!("subagent '{id}' already exists"))
        } else {
            map_sqlite_err("insert subagent", &err)
        }
    })?;

    let created = get_subagent(&tx, &id)?
        .ok_or_else(|| BridgeError::Storage("inserted subagent disappeared".to_string()))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit create_subagent tx", &err))?;
    Ok(created)
}

pub(crate) fn list_subagents(
    conn: &Connection,
    filter: &SubagentFilter,
) -> BridgeResult<Vec<SubagentTask>> {
    let limit = filter
        .limit
        .unwrap_or(DEFAULT_SUBAGENT_LIST_LIMIT)
        .clamp(1, MAX_SUBAGENT_LIST_LIMIT);
    let mut sql = format!("SELECT {SUBAGENT_COLUMNS} FROM subagents WHERE 1 = 1");
    let mut values: Vec<Value> = Vec::new();
    if let Some(project) = clean_opt(filter.project_slug.as_deref()) {
        sql.push_str(" AND project_slug = ?");
        values.push(Value::Text(project));
    }
    if let Some(parent_run) = clean_opt(filter.parent_run_id.as_deref()) {
        sql.push_str(" AND parent_run_id = ?");
        values.push(Value::Text(parent_run));
    }
    if let Some(parent_agent) = clean_opt(filter.parent_agent_id.as_deref()) {
        sql.push_str(" AND LOWER(parent_agent_id) = LOWER(?)");
        values.push(Value::Text(parent_agent));
    }
    if let Some(target_agent) = clean_opt(filter.target_agent_id.as_deref()) {
        sql.push_str(" AND LOWER(target_agent_id) = LOWER(?)");
        values.push(Value::Text(target_agent));
    }
    if filter.active_only {
        sql.push_str(" AND status IN ('queued', 'running')");
    }
    sql.push_str(" ORDER BY created_at DESC, id DESC LIMIT ?");
    values.push(Value::Integer(usize_to_i64("limit", limit)?));

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare list_subagents", &err))?;
    let rows = stmt
        .query_map(params_from_iter(values), |row| Ok(row_to_subagent(row)))
        .map_err(|err| map_sqlite_err("query list_subagents", &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("decode subagent row", &err))??);
    }
    Ok(out)
}

pub(crate) fn update_subagent(
    conn: &mut Connection,
    id: &str,
    patch: &UpdateSubagentTask,
) -> BridgeResult<SubagentTask> {
    let id = require_non_empty("id", id)?.to_string();
    let now = now_rfc3339();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin update_subagent tx", &err))?;

    let existing =
        get_subagent(&tx, &id)?.ok_or_else(|| BridgeError::NotFound(format!("subagent '{id}'")))?;
    let next_status = patch.status.unwrap_or(existing.status);
    let next_child_run_id = patch
        .child_run_id
        .as_ref()
        .map_or(existing.child_run_id, |next| clean_opt(next.as_deref()));
    let next_branch = patch
        .branch
        .as_ref()
        .map_or(existing.branch, |next| clean_opt(next.as_deref()));
    let next_summary = match &patch.result_summary {
        None => existing.result_summary,
        Some(next) => next.as_deref().and_then(truncate_summary),
    };
    let next_error = patch
        .error
        .as_ref()
        .map_or(existing.error, |next| clean_opt(next.as_deref()));
    let next_finished_at = if next_status.is_terminal() {
        existing.finished_at.or_else(|| Some(now.clone()))
    } else {
        None
    };

    tx.execute(
        "UPDATE subagents
         SET status = ?1, child_run_id = ?2, branch = ?3, result_summary = ?4,
             error = ?5, updated_at = ?6, finished_at = ?7
         WHERE id = ?8",
        params![
            next_status.as_str(),
            next_child_run_id,
            next_branch,
            next_summary,
            next_error,
            now,
            next_finished_at,
            id,
        ],
    )
    .map_err(|err| map_sqlite_err("update subagent", &err))?;

    let updated = get_subagent(&tx, &id)?
        .ok_or_else(|| BridgeError::Storage("updated subagent disappeared".to_string()))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit update_subagent tx", &err))?;
    Ok(updated)
}

pub(crate) fn count_active_subagents_for_parent(
    conn: &Connection,
    parent_run_id: Option<&str>,
    parent_agent_id: &str,
) -> BridgeResult<usize> {
    let count: i64 = if let Some(run_id) = clean_opt(parent_run_id) {
        conn.query_row(
            "SELECT COUNT(*) FROM subagents
             WHERE parent_run_id = ?1 AND status IN ('queued', 'running')",
            params![run_id],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("count active subagents by parent_run_id", &err))?
    } else {
        let agent = parent_agent_id.trim();
        if agent.is_empty() {
            return Ok(0);
        }
        conn.query_row(
            "SELECT COUNT(*) FROM subagents
             WHERE LOWER(parent_agent_id) = LOWER(?1) AND status IN ('queued', 'running')",
            params![agent],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("count active subagents by parent_agent_id", &err))?
    };
    Ok(usize::try_from(count.max(0)).unwrap_or(0))
}

/// Synchronizes a matching `subagents` row when a dispatch run is claimed for `subagent:<id>`.
pub(crate) fn sync_on_run_claimed(
    conn: &Connection,
    run: &DispatchRun,
    now: &str,
) -> BridgeResult<Option<SubagentTask>> {
    let Some(subagent_id) = subagent_id_from_channel(&run.scope_key) else {
        return Ok(None);
    };
    let Some(existing) = get_subagent(conn, subagent_id)? else {
        return Ok(None);
    };
    let next_branch = run.worktree_branch.clone().or(existing.branch);
    let (next_status, next_error, next_finished_at) =
        if existing.status == SubagentStatus::Cancelled {
            (
                SubagentStatus::Cancelled,
                existing.error,
                existing.finished_at,
            )
        } else {
            (SubagentStatus::Running, None, None)
        };

    conn.execute(
        "UPDATE subagents
         SET status = ?1, child_run_id = ?2, branch = ?3, error = ?4,
             updated_at = ?5, finished_at = ?6
         WHERE id = ?7",
        params![
            next_status.as_str(),
            run.id,
            next_branch,
            next_error,
            now,
            next_finished_at,
            existing.id,
        ],
    )
    .map_err(|err| map_sqlite_err("sync subagent on dispatch claim", &err))?;
    get_subagent(conn, &existing.id)
}

/// Synchronizes `subagents.branch` when post-claim workspace provisioning records a branch.
pub(crate) fn sync_on_run_workspace_updated(
    conn: &Connection,
    run: &DispatchRun,
    now: &str,
) -> BridgeResult<Option<SubagentTask>> {
    let Some(subagent_id) = subagent_id_from_channel(&run.scope_key) else {
        return Ok(None);
    };
    let Some(branch) = clean_opt(run.worktree_branch.as_deref()) else {
        return Ok(None);
    };
    let Some(existing) = get_subagent(conn, subagent_id)? else {
        return Ok(None);
    };
    if existing
        .child_run_id
        .as_deref()
        .is_some_and(|cid| cid != run.id)
    {
        return Ok(None);
    }

    conn.execute(
        "UPDATE subagents SET branch = ?1, updated_at = ?2 WHERE id = ?3",
        params![branch, now, existing.id],
    )
    .map_err(|err| map_sqlite_err("sync subagent branch on workspace update", &err))?;
    get_subagent(conn, &existing.id)
}

fn latest_child_reply_body(conn: &Connection, run: &DispatchRun) -> BridgeResult<Option<String>> {
    conn.query_row(
        "SELECT body FROM messages
         WHERE project_slug = ?1
           AND channel = ?2
           AND LOWER(author_id) = LOWER(?3)
           AND TRIM(body) != ''
           AND COALESCE(external_ref, '') NOT GLOB 'subagent-work:*'
           AND COALESCE(external_ref, '') NOT GLOB 'subagent-read:*'
           AND (?4 <= 0 OR seq > ?4 OR LOWER(?5) != LOWER(?3))
         ORDER BY seq DESC
         LIMIT 1",
        params![
            run.project_slug,
            run.scope_key,
            run.agent_id,
            run.trigger_seq,
            run.trigger_author_id,
        ],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .map_err(|err| map_sqlite_err("query latest subagent reply message", &err))
}

fn has_interrupt_steer(conn: &Connection, run_id: &str) -> BridgeResult<bool> {
    let mut stmt = conn
        .prepare(
            "SELECT data_json FROM dispatch_run_events
             WHERE run_id = ?1 AND kind = 'steer'",
        )
        .map_err(|err| map_sqlite_err("prepare interrupt steer lookup", &err))?;
    let rows = stmt
        .query_map(params![run_id], |row| row.get::<_, String>(0))
        .map_err(|err| map_sqlite_err("query interrupt steer lookup", &err))?;
    for row in rows {
        let raw = row.map_err(|err| map_sqlite_err("read steer event json", &err))?;
        let data: RunEventData = decode_json("dispatch_run_events.data", &raw)?;
        if matches!(
            data,
            RunEventData::Steer {
                mode: SteerMode::Interrupt,
                ..
            }
        ) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Synchronizes a matching `subagents` row when its child dispatch run finishes.
pub(crate) fn sync_on_run_completed(
    conn: &Connection,
    run: &DispatchRun,
    now: &str,
) -> BridgeResult<Option<SubagentTask>> {
    let Some(subagent_id) = subagent_id_from_channel(&run.scope_key) else {
        return Ok(None);
    };
    let Some(existing) = get_subagent(conn, subagent_id)? else {
        return Ok(None);
    };
    if existing
        .child_run_id
        .as_deref()
        .is_some_and(|cid| cid != run.id)
    {
        return Ok(None);
    }

    let mapped_status = match run.state {
        DispatchRunState::Succeeded => SubagentStatus::Completed,
        DispatchRunState::Cancelled => SubagentStatus::Cancelled,
        DispatchRunState::Failed | DispatchRunState::TimedOut | DispatchRunState::Retired => {
            SubagentStatus::Failed
        }
        DispatchRunState::Queued | DispatchRunState::Claimed | DispatchRunState::Running => {
            return Ok(None);
        }
    };

    let (next_status, next_error, next_finished_at) =
        if existing.status == SubagentStatus::Cancelled {
            (
                SubagentStatus::Cancelled,
                existing.error.or_else(|| run.error.clone()),
                existing.finished_at.or_else(|| Some(now.to_string())),
            )
        } else if run.state == DispatchRunState::Cancelled && has_interrupt_steer(conn, &run.id)? {
            (SubagentStatus::Queued, None, None)
        } else {
            (mapped_status, run.error.clone(), Some(now.to_string()))
        };

    let summary_from_run = run.summary.as_deref().and_then(truncate_summary);
    let next_summary = match summary_from_run {
        Some(summary) => Some(summary),
        None => latest_child_reply_body(conn, run)?
            .as_deref()
            .and_then(truncate_summary)
            .or(existing.result_summary),
    };
    let next_branch = run.worktree_branch.clone().or(existing.branch);

    conn.execute(
        "UPDATE subagents
         SET status = ?1, child_run_id = ?2, branch = ?3, result_summary = ?4,
             error = ?5, updated_at = ?6, finished_at = ?7
         WHERE id = ?8",
        params![
            next_status.as_str(),
            run.id,
            next_branch,
            next_summary,
            next_error,
            now,
            next_finished_at,
            existing.id,
        ],
    )
    .map_err(|err| map_sqlite_err("sync subagent on dispatch completion", &err))?;
    get_subagent(conn, &existing.id)
}

/// Atomically cancels a non-terminal subagent and, if a non-terminal child dispatch run is linked,
/// records a cancel request on that run inside the same `IMMEDIATE` transaction.
pub(crate) fn cancel_subagent(
    conn: &mut Connection,
    id: &str,
    cancelled_by: &str,
    reason: Option<&str>,
) -> BridgeResult<(SubagentTask, Option<DispatchRun>, bool)> {
    let id = require_non_empty("id", id)?.to_string();
    let actor = require_non_empty("cancelled_by", cancelled_by)?.to_string();
    let now = now_rfc3339();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin cancel_subagent tx", &err))?;

    let existing =
        get_subagent(&tx, &id)?.ok_or_else(|| BridgeError::NotFound(format!("subagent '{id}'")))?;

    let mut subagent_changed = false;
    if !existing.status.is_terminal() {
        let cancel_error = clean_opt(reason)
            .or_else(|| existing.error.clone())
            .unwrap_or_else(|| format!("cancelled by {actor}"));
        tx.execute(
            "UPDATE subagents
             SET status = ?1, error = ?2, updated_at = ?3, finished_at = COALESCE(finished_at, ?3)
             WHERE id = ?4",
            params![
                SubagentStatus::Cancelled.as_str(),
                cancel_error,
                now,
                existing.id,
            ],
        )
        .map_err(|err| map_sqlite_err("cancel subagent", &err))?;
        subagent_changed = true;
    }

    let mut cancelled_run = None;
    let should_cancel_run = subagent_changed || existing.status == SubagentStatus::Cancelled;
    if should_cancel_run
        && let Some(ref run_id) = existing.child_run_id
        && let Some(run) = crate::dispatch::fetch_run_by_id(&tx, run_id)?
        && !run.state.is_terminal()
        && run.cancel_requested_at.is_none()
    {
        tx.execute(
            "UPDATE dispatch_runs SET cancel_requested_at = ?1, cancel_requested_by = ?2
             WHERE id = ?3",
            params![now, actor, run_id],
        )
        .map_err(|err| map_sqlite_err("cancel subagent child run", &err))?;
        cancelled_run = crate::dispatch::fetch_run_by_id(&tx, run_id)?;
    }

    let updated = get_subagent(&tx, &id)?
        .ok_or_else(|| BridgeError::Storage("cancelled subagent disappeared".to_string()))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit cancel_subagent tx", &err))?;
    Ok((updated, cancelled_run, subagent_changed))
}

/// Marks non-terminal subagents linked to retired runs as `failed` (on dispatcher recovery,
/// session route reset, or manual route state change).
pub(crate) fn sync_on_runs_retired(
    conn: &Connection,
    retired_runs: &[(String, String)],
    reason: &str,
    now: &str,
) -> BridgeResult<Vec<SubagentTask>> {
    let mut updated = Vec::new();
    for (run_id, scope_key) in retired_runs {
        let Some(subagent_id) = subagent_id_from_channel(scope_key) else {
            continue;
        };
        let Some(existing) = get_subagent(conn, subagent_id)? else {
            continue;
        };
        if existing.status.is_terminal()
            || existing
                .child_run_id
                .as_deref()
                .is_some_and(|cid| cid != run_id)
        {
            continue;
        }
        conn.execute(
            "UPDATE subagents
             SET status = ?1, error = ?2, updated_at = ?3, finished_at = ?3
             WHERE id = ?4",
            params![SubagentStatus::Failed.as_str(), reason, now, existing.id],
        )
        .map_err(|err| map_sqlite_err("sync subagent on retired run", &err))?;
        if let Some(sub) = get_subagent(conn, &existing.id)? {
            updated.push(sub);
        }
    }
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use bridge_core::{
        AgentRole, BridgeStore, ChatSearchQuery, ClaimDispatch, CompleteDispatchRun, HubEvent,
        MemberRole, MessageSource, ORCH_STEER_EXTERNAL_REF_PREFIX, Origin, PermissionProfile,
        PostMessage, RunEventInput, SYSTEM_AUTHOR_ID, SearchScope, SessionState,
        UpdateDispatchRunWorkspace, UpsertProject, subagent_external_ref,
    };

    use super::*;
    use crate::SqliteStore;

    fn sample_create(project: &str, target: &str) -> CreateSubagentTask {
        CreateSubagentTask {
            id: None,
            project_slug: project.to_string(),
            parent_run_id: Some("drun-parent-1".to_string()),
            parent_agent_id: "lead-alpha".to_string(),
            parent_item_id: Some("item-42".to_string()),
            target_agent_id: target.to_string(),
            role: Some("verifier".to_string()),
            prompt: "Verify the implementation and report findings.".to_string(),
            worktree_mode: SubagentWorktreeMode::Isolated,
            model_override: Some("model-pro".to_string()),
            effort: Some("high".to_string()),
            depth: 1,
        }
    }

    fn drain_subagent_events(
        rx: &mut tokio::sync::broadcast::Receiver<HubEvent>,
    ) -> Vec<SubagentTask> {
        let mut out = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let HubEvent::SubagentUpdated(sub) = event {
                out.push(sub);
            }
        }
        out
    }

    fn sample_claim(
        agent_id: &str,
        scope_key: &str,
        trigger_seq: i64,
        profile: PermissionProfile,
    ) -> ClaimDispatch {
        ClaimDispatch {
            agent_id: agent_id.to_string(),
            project_slug: "alpha".to_string(),
            scope_key: scope_key.to_string(),
            reply_channel: scope_key.to_string(),
            runtime: "mock".to_string(),
            cwd: "/tmp/repo".to_string(),
            worktree_branch: None,
            permission_profile: profile,
            preassigned_session_id: None,
            trigger_seq,
            trigger_source: MessageSource::Mcp,
            trigger_author_id: "lead-alpha".to_string(),
            trigger_author_role: Some(AgentRole::Agent),
            coalesced_seqs: Vec::new(),
            worker_id: "w-1".to_string(),
            force_rotate: false,
            streams_events: true,
        }
    }

    #[tokio::test]
    async fn subagent_validation_rejects_invalid_inputs() {
        let store = SqliteStore::open_in_memory().expect("open store");

        let mut too_deep = sample_create("alpha", "worker-1");
        too_deep.depth = MAX_SUBAGENT_DEPTH + 1;
        assert!(matches!(
            store.create_subagent(too_deep).await,
            Err(BridgeError::InvalidInput(_))
        ));

        let mut long_prompt = sample_create("alpha", "worker-1");
        long_prompt.prompt = "x".repeat(MAX_SUBAGENT_PROMPT_CHARS + 1);
        assert!(matches!(
            store.create_subagent(long_prompt).await,
            Err(BridgeError::InvalidInput(_))
        ));

        let mut long_role = sample_create("alpha", "worker-1");
        long_role.role = Some("r".repeat(MAX_SUBAGENT_ROLE_CHARS + 1));
        assert!(matches!(
            store.create_subagent(long_role).await,
            Err(BridgeError::InvalidInput(_))
        ));

        let mut bad_id = sample_create("alpha", "worker-1");
        bad_id.id = Some("sub with space".to_string());
        assert!(matches!(
            store.create_subagent(bad_id).await,
            Err(BridgeError::InvalidInput(_))
        ));

        let blank_target = sample_create("alpha", "   ");
        assert!(matches!(
            store.create_subagent(blank_target).await,
            Err(BridgeError::InvalidInput(_))
        ));

        assert!(matches!(
            store
                .update_subagent("sub-missing", UpdateSubagentTask::default())
                .await,
            Err(BridgeError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn subagent_crud_and_updates() {
        let store = SqliteStore::open_in_memory().expect("open store");
        let mut rx = store.subscribe();

        let first = store
            .create_subagent(sample_create("alpha", "worker-1"))
            .await
            .expect("create first");
        assert!(first.id.starts_with("sub-"));
        assert_eq!(first.id.len(), 12);
        assert_eq!(first.channel, format!("subagent:{}", first.id));
        assert_eq!(first.status, SubagentStatus::Queued);
        assert_eq!(
            store.get_subagent(&first.id).await.expect("get"),
            Some(first.clone())
        );
        assert_eq!(
            store
                .get_subagent_by_channel(&first.channel)
                .await
                .expect("get by channel"),
            Some(first.clone())
        );

        let mut dup_input = sample_create("beta", "worker-2");
        dup_input.id = Some("sub-explicit".to_string());
        dup_input.worktree_mode = SubagentWorktreeMode::ReadOnly;
        let explicit = store
            .create_subagent(dup_input.clone())
            .await
            .expect("create explicit");
        assert_eq!(explicit.worktree_mode, SubagentWorktreeMode::ReadOnly);
        assert!(matches!(
            store.create_subagent(dup_input).await,
            Err(BridgeError::Conflict(_))
        ));

        let updated = store
            .update_subagent(
                &first.id,
                UpdateSubagentTask {
                    status: Some(SubagentStatus::Completed),
                    branch: Some(Some("feat/sub-1".to_string())),
                    result_summary: Some(Some("All checks green".to_string())),
                    ..UpdateSubagentTask::default()
                },
            )
            .await
            .expect("update first");
        assert_eq!(updated.status, SubagentStatus::Completed);
        assert_eq!(updated.branch.as_deref(), Some("feat/sub-1"));
        assert!(updated.finished_at.is_some());

        let cleared = store
            .update_subagent(
                &first.id,
                UpdateSubagentTask {
                    branch: Some(None),
                    ..UpdateSubagentTask::default()
                },
            )
            .await
            .expect("clear branch");
        assert_eq!(cleared.branch, None);
        assert_eq!(cleared.result_summary.as_deref(), Some("All checks green"));

        let events = drain_subagent_events(&mut rx);
        assert_eq!(events.len(), 4);
    }

    #[tokio::test]
    async fn subagent_filtering_and_active_parent_counts() {
        let store = SqliteStore::open_in_memory().expect("open store");
        let first = store
            .create_subagent(sample_create("alpha", "worker-1"))
            .await
            .expect("create first");
        let mut second_input = sample_create("beta", "worker-2");
        second_input.parent_run_id = None;
        let second = store
            .create_subagent(second_input)
            .await
            .expect("create second");

        assert_eq!(
            store
                .count_active_subagents_for_parent(Some("drun-parent-1"), "lead-alpha")
                .await
                .expect("count by run"),
            1
        );
        assert_eq!(
            store
                .count_active_subagents_for_parent(Some("drun-other"), "lead-alpha")
                .await
                .expect("count by other run"),
            0
        );
        assert_eq!(
            store
                .count_active_subagents_for_parent(None, "LEAD-ALPHA")
                .await
                .expect("count by parent agent"),
            2
        );

        store
            .update_subagent(
                &first.id,
                UpdateSubagentTask {
                    status: Some(SubagentStatus::Completed),
                    ..UpdateSubagentTask::default()
                },
            )
            .await
            .expect("complete first");

        assert_eq!(
            store
                .count_active_subagents_for_parent(Some("drun-parent-1"), "lead-alpha")
                .await
                .expect("count after complete"),
            0
        );
        assert_eq!(
            store
                .count_active_subagents_for_parent(None, "lead-alpha")
                .await
                .expect("count agent after complete"),
            1
        );

        let active_only = store
            .list_subagents(SubagentFilter {
                active_only: true,
                ..SubagentFilter::default()
            })
            .await
            .expect("list active");
        assert_eq!(active_only.len(), 1);
        assert_eq!(active_only[0].id, second.id);

        let by_target = store
            .list_subagents(SubagentFilter {
                target_agent_id: Some("WORKER-1".to_string()),
                ..SubagentFilter::default()
            })
            .await
            .expect("list by target");
        assert_eq!(by_target.len(), 1);
        assert_eq!(by_target[0].id, first.id);
    }

    #[tokio::test]
    async fn dispatch_lifecycle_automatically_syncs_subagent_and_emits_events() {
        let store = SqliteStore::open_in_memory().expect("open store");
        let mut rx = store.subscribe();

        let sub = store
            .create_subagent(sample_create("alpha", "worker-1"))
            .await
            .expect("create subagent");
        let _ = drain_subagent_events(&mut rx);

        // 1. Claim dispatch run -> subagent moves to Running with child_run_id
        let claim = store
            .claim_dispatch(ClaimDispatch {
                agent_id: "worker-1".to_string(),
                project_slug: "alpha".to_string(),
                scope_key: sub.channel.clone(),
                reply_channel: sub.channel.clone(),
                runtime: "mock".to_string(),
                cwd: "/tmp/repo".to_string(),
                worktree_branch: None,
                permission_profile: PermissionProfile::WorktreeEdit,
                preassigned_session_id: None,
                trigger_seq: 10,
                trigger_source: MessageSource::Mcp,
                trigger_author_id: "lead-alpha".to_string(),
                trigger_author_role: Some(AgentRole::Agent),
                coalesced_seqs: Vec::new(),
                worker_id: "w-1".to_string(),
                force_rotate: false,
                streams_events: true,
            })
            .await
            .expect("claim dispatch");
        assert!(claim.claimed);
        let run = claim.run.expect("claimed run");

        let after_claim = store
            .get_subagent(&sub.id)
            .await
            .expect("get")
            .expect("exists");
        assert_eq!(after_claim.status, SubagentStatus::Running);
        assert_eq!(after_claim.child_run_id.as_deref(), Some(run.id.as_str()));
        assert_eq!(after_claim.branch, None);
        let claim_events = drain_subagent_events(&mut rx);
        assert_eq!(claim_events.len(), 1);
        assert_eq!(claim_events[0].status, SubagentStatus::Running);

        // 2. Post-claim workspace provisioning -> updates branch and emits SubagentUpdated
        store
            .update_dispatch_run_workspace(UpdateDispatchRunWorkspace {
                run_id: run.id.clone(),
                cwd: "/tmp/worktree-1".to_string(),
                worktree_branch: Some("bridge/sub-worker-1".to_string()),
                permission_profile: PermissionProfile::WorktreeEdit,
                session_id: None,
                clear_session_id: false,
                expected_agent_id: Some("worker-1".to_string()),
                expected_worker_id: Some("w-1".to_string()),
            })
            .await
            .expect("update workspace");

        let after_ws = store
            .get_subagent(&sub.id)
            .await
            .expect("get")
            .expect("exists");
        assert_eq!(after_ws.branch.as_deref(), Some("bridge/sub-worker-1"));
        let ws_events = drain_subagent_events(&mut rx);
        assert_eq!(ws_events.len(), 1);
        assert_eq!(ws_events[0].branch.as_deref(), Some("bridge/sub-worker-1"));

        // 3. Complete dispatch run with explicit summary & final branch -> Completed
        store
            .complete_dispatch_run(CompleteDispatchRun {
                run_id: run.id.clone(),
                run_state: DispatchRunState::Succeeded,
                session_state: SessionState::Done,
                session_id: Some("sess-1".to_string()),
                clear_session_id: false,
                last_dispatched_seq: Some(10),
                human_triggered: false,
                summary: Some("Implemented fix and verified tests.".to_string()),
                error: None,
                expected_agent_id: Some("worker-1".to_string()),
                expected_worker_id: Some("w-1".to_string()),
                worktree_branch: Some("bridge/sub-worker-1-final".to_string()),
                usage: None,
            })
            .await
            .expect("complete run");

        let after_done = store
            .get_subagent(&sub.id)
            .await
            .expect("get")
            .expect("exists");
        assert_eq!(after_done.status, SubagentStatus::Completed);
        assert_eq!(
            after_done.result_summary.as_deref(),
            Some("Implemented fix and verified tests.")
        );
        assert_eq!(
            after_done.branch.as_deref(),
            Some("bridge/sub-worker-1-final")
        );
        assert!(after_done.finished_at.is_some());
        let done_events = drain_subagent_events(&mut rx);
        assert_eq!(done_events.len(), 1);
        assert_eq!(done_events[0].status, SubagentStatus::Completed);
    }

    #[tokio::test]
    async fn complete_dispatch_run_falls_back_to_latest_child_reply_and_truncates() {
        let store = SqliteStore::open_in_memory().expect("open store");
        let sub = store
            .create_subagent(sample_create("alpha", "worker-1"))
            .await
            .expect("create subagent");

        // Parent trigger message with subagent-work external_ref (hub system author)
        let trigger = store
            .post_message(PostMessage {
                project_slug: "alpha".to_string(),
                channel: sub.channel.clone(),
                author_id: SYSTEM_AUTHOR_ID.to_string(),
                author_display: Some("Bridge".to_string()),
                author_role: Some(AgentRole::Agent),
                body: "Initial delegated task prompt".to_string(),
                mentions: vec!["worker-1".to_string()],
                source: MessageSource::System,
                external_ref: Some(subagent_external_ref(
                    &sub.id,
                    SubagentWorktreeMode::Isolated,
                )),
            })
            .await
            .expect("post trigger");

        let claim = store
            .claim_dispatch(ClaimDispatch {
                agent_id: "worker-1".to_string(),
                project_slug: "alpha".to_string(),
                scope_key: sub.channel.clone(),
                reply_channel: sub.channel.clone(),
                runtime: "mock".to_string(),
                cwd: "/tmp/repo".to_string(),
                worktree_branch: Some("bridge/sub-fallback".to_string()),
                permission_profile: PermissionProfile::WorktreeEdit,
                preassigned_session_id: None,
                trigger_seq: trigger.seq,
                trigger_source: MessageSource::System,
                trigger_author_id: SYSTEM_AUTHOR_ID.to_string(),
                trigger_author_role: Some(AgentRole::Agent),
                coalesced_seqs: Vec::new(),
                worker_id: "w-1".to_string(),
                force_rotate: false,
                streams_events: false,
            })
            .await
            .expect("claim");
        let run = claim.run.expect("run");

        // Child posts an overly long multi-byte UTF-8 reply (> 4000 chars)
        let long_reply = "✓".repeat(MAX_SUBAGENT_RESULT_SUMMARY_CHARS + 50);
        store
            .post_message(PostMessage {
                project_slug: "alpha".to_string(),
                channel: sub.channel.clone(),
                author_id: "worker-1".to_string(),
                author_display: None,
                author_role: Some(AgentRole::Agent),
                body: long_reply,
                mentions: Vec::new(),
                source: MessageSource::Dispatched,
                external_ref: None,
            })
            .await
            .expect("post child reply");

        store
            .complete_dispatch_run(CompleteDispatchRun {
                run_id: run.id,
                run_state: DispatchRunState::Succeeded,
                session_state: SessionState::Done,
                session_id: None,
                clear_session_id: false,
                last_dispatched_seq: None,
                human_triggered: false,
                summary: Some("   ".to_string()),
                error: None,
                expected_agent_id: None,
                expected_worker_id: None,
                worktree_branch: None,
                usage: None,
            })
            .await
            .expect("complete");

        let done = store
            .get_subagent(&sub.id)
            .await
            .expect("get")
            .expect("exists");
        assert_eq!(done.status, SubagentStatus::Completed);
        assert_eq!(done.branch.as_deref(), Some("bridge/sub-fallback"));
        let summary = done.result_summary.expect("captured fallback summary");
        assert_eq!(summary.chars().count(), MAX_SUBAGENT_RESULT_SUMMARY_CHARS);
        assert!(summary.ends_with('…'));
    }

    #[tokio::test]
    async fn complete_dispatch_run_maps_timeout_and_non_subagent_scopes_are_ignored() {
        let store = SqliteStore::open_in_memory().expect("open store");
        let mut rx = store.subscribe();

        let sub_fail = store
            .create_subagent(sample_create("alpha", "worker-1"))
            .await
            .expect("create fail subagent");
        let claim_fail = store
            .claim_dispatch(sample_claim(
                "worker-1",
                &sub_fail.channel,
                100,
                PermissionProfile::ReadReviewReply,
            ))
            .await
            .expect("claim fail");
        let fail_run = claim_fail.run.expect("run");

        store
            .complete_dispatch_run(CompleteDispatchRun {
                run_id: fail_run.id,
                run_state: DispatchRunState::TimedOut,
                session_state: SessionState::Failed,
                session_id: None,
                clear_session_id: false,
                last_dispatched_seq: None,
                human_triggered: false,
                summary: None,
                error: Some("turn exceeded 300s timeout".to_string()),
                expected_agent_id: None,
                expected_worker_id: None,
                worktree_branch: None,
                usage: None,
            })
            .await
            .expect("complete timeout");

        let failed = store
            .get_subagent(&sub_fail.id)
            .await
            .expect("get")
            .expect("exists");
        assert_eq!(failed.status, SubagentStatus::Failed);
        assert_eq!(failed.error.as_deref(), Some("turn exceeded 300s timeout"));
        assert!(failed.finished_at.is_some());

        // Non-subagent scope emits zero SubagentUpdated events
        let _ = drain_subagent_events(&mut rx);
        let non_sub = store
            .claim_dispatch(sample_claim(
                "worker-1",
                "thread:t-normal",
                102,
                PermissionProfile::ReadReviewReply,
            ))
            .await
            .expect("claim normal");
        assert!(non_sub.claimed);
        assert_eq!(drain_subagent_events(&mut rx), Vec::<SubagentTask>::new());
    }

    async fn post_system_msg(
        store: &SqliteStore,
        channel: &str,
        target: &str,
        body: &str,
        external_ref: String,
    ) -> i64 {
        store
            .post_message(PostMessage {
                project_slug: "alpha".to_string(),
                channel: channel.to_string(),
                author_id: SYSTEM_AUTHOR_ID.to_string(),
                author_display: Some("Bridge".to_string()),
                author_role: None,
                body: body.to_string(),
                mentions: vec![target.to_string()],
                source: MessageSource::System,
                external_ref: Some(external_ref),
            })
            .await
            .expect("post system msg")
            .seq
    }

    #[tokio::test]
    async fn subagent_and_steer_kickoffs_keep_owner_origin_with_members_and_shared_projects() {
        let store = SqliteStore::open_in_memory().expect("open store");
        store
            .upsert_project(UpsertProject {
                slug: "alpha".to_string(),
                name: "Alpha".to_string(),
                repo: Some("acme/alpha".to_string()),
                default_branch: Some("main".to_string()),
                goal: None,
                codepaths: None,
                conventions: None,
                discord_channel_id: None,
                discord_webhook_url: None,
            })
            .await
            .expect("upsert project");
        let member = store.create_member("Guest").await.expect("create member");
        store
            .set_project_membership(&member.id, "alpha", MemberRole::Viewer)
            .await
            .expect("add member to shared_projects");

        let sub = store
            .create_subagent(sample_create("alpha", "worker-1"))
            .await
            .expect("create subagent");

        // Non-system callers cannot spoof reserved orchestrator refs
        for ext_ref in [
            subagent_external_ref(&sub.id, SubagentWorktreeMode::Isolated),
            subagent_external_ref(&sub.id, SubagentWorktreeMode::ReadOnly),
            format!("{ORCH_STEER_EXTERNAL_REF_PREFIX}run-1:1"),
        ] {
            let spoof = store
                .post_message(PostMessage {
                    project_slug: "alpha".to_string(),
                    channel: sub.channel.clone(),
                    author_id: "worker-1".to_string(),
                    author_display: None,
                    author_role: Some(AgentRole::Agent),
                    body: "spoof".to_string(),
                    mentions: Vec::new(),
                    source: MessageSource::Mcp,
                    external_ref: Some(ext_ref),
                })
                .await;
            assert!(matches!(spoof, Err(BridgeError::InvalidInput(_))));
        }

        // Hub-system subagent-work kickoff stamps Origin::owner() even with members + shared_projects
        let kickoff_seq = post_system_msg(
            &store,
            &sub.channel,
            "worker-1",
            "@worker-1 isolated task",
            subagent_external_ref(&sub.id, SubagentWorktreeMode::Isolated),
        )
        .await;
        let claim = store
            .claim_dispatch(sample_claim(
                "worker-1",
                &sub.channel,
                kickoff_seq,
                PermissionProfile::WorktreeEdit,
            ))
            .await
            .expect("claim isolated subagent");
        assert!(claim.claimed, "expected claim, got {:?}", claim.reason);
        let run = claim.run.expect("run");
        assert_eq!(run.origin, Some(Origin::owner()));

        // Hub-system orch-steer message also stamps Origin::owner() on shared projects
        let steer_seq = post_system_msg(
            &store,
            "general",
            "worker-2",
            "@worker-2 [steer] focus on tests",
            format!("{ORCH_STEER_EXTERNAL_REF_PREFIX}{}:1", run.id),
        )
        .await;
        let steer_claim = store
            .claim_dispatch(sample_claim(
                "worker-2",
                "channel:general",
                steer_seq,
                PermissionProfile::WorktreeEdit,
            ))
            .await
            .expect("claim orch steer");
        assert!(
            steer_claim.claimed,
            "expected steer claim, got {:?}",
            steer_claim.reason
        );
        assert_eq!(steer_claim.run.expect("run").origin, Some(Origin::owner()));
    }

    #[tokio::test]
    async fn cancel_subagent_atomically_cancels_child_run_and_blocks_raced_claims() {
        let store = SqliteStore::open_in_memory().expect("open store");
        let mut rx = store.subscribe();

        let sub = store
            .create_subagent(sample_create("alpha", "worker-2"))
            .await
            .expect("create subagent");
        let claim = store
            .claim_dispatch(sample_claim(
                "worker-2",
                &sub.channel,
                101,
                PermissionProfile::ReadReviewReply,
            ))
            .await
            .expect("claim");
        let run = claim.run.expect("run");
        let _ = drain_subagent_events(&mut rx);

        let cancelled = store
            .cancel_subagent(&sub.id, "operator", Some("no longer needed"))
            .await
            .expect("cancel subagent");
        assert_eq!(cancelled.status, SubagentStatus::Cancelled);
        assert_eq!(cancelled.error.as_deref(), Some("no longer needed"));
        assert!(cancelled.finished_at.is_some());

        let updated_run = store
            .get_dispatch_run(&run.id)
            .await
            .expect("get run")
            .expect("run exists");
        assert!(updated_run.cancel_requested_at.is_some());
        assert_eq!(updated_run.cancel_requested_by.as_deref(), Some("operator"));

        let mut saw_run_updated = false;
        let mut saw_subagent_updated = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                HubEvent::RunUpdated(r) if r.id == run.id && r.cancel_requested_at.is_some() => {
                    saw_run_updated = true;
                }
                HubEvent::SubagentUpdated(s)
                    if s.id == sub.id && s.status == SubagentStatus::Cancelled =>
                {
                    saw_subagent_updated = true;
                }
                _ => {}
            }
        }
        assert!(saw_run_updated);
        assert!(saw_subagent_updated);

        // Cancelled while queued -> subsequent claim_dispatch is refused atomically
        let queued = store
            .create_subagent(sample_create("alpha", "worker-3"))
            .await
            .expect("create queued");
        store
            .cancel_subagent(&queued.id, "operator", None)
            .await
            .expect("cancel queued");
        let raced_claim = store
            .claim_dispatch(sample_claim(
                "worker-3",
                &queued.channel,
                102,
                PermissionProfile::ReadReviewReply,
            ))
            .await
            .expect("raced claim");
        assert!(!raced_claim.claimed);
        assert_eq!(raced_claim.reason.as_deref(), Some("subagent_cancelled"));
    }

    #[tokio::test]
    async fn interrupt_steer_cancelled_run_returns_subagent_to_queued() {
        let store = SqliteStore::open_in_memory().expect("open store");
        let sub = store
            .create_subagent(sample_create("alpha", "worker-2"))
            .await
            .expect("create subagent");
        let claim = store
            .claim_dispatch(sample_claim(
                "worker-2",
                &sub.channel,
                201,
                PermissionProfile::ReadReviewReply,
            ))
            .await
            .expect("claim");
        let run = claim.run.expect("run");

        // Plain request_run_cancel leaves subagent Running until completion
        store
            .request_run_cancel(&run.id, "lead-alpha")
            .await
            .expect("request cancel");
        let mid = store
            .get_subagent(&sub.id)
            .await
            .expect("get")
            .expect("exists");
        assert_eq!(mid.status, SubagentStatus::Running);

        // Recording an interrupt steer means Cancelled completion re-queues the subagent
        store
            .record_run_steer(
                &run.id,
                "lead-alpha",
                "pivot approach",
                SteerMode::Interrupt,
            )
            .await
            .expect("record interrupt steer");
        store
            .complete_dispatch_run(CompleteDispatchRun {
                run_id: run.id,
                run_state: DispatchRunState::Cancelled,
                session_state: SessionState::Idle,
                session_id: None,
                clear_session_id: false,
                last_dispatched_seq: None,
                human_triggered: false,
                summary: None,
                error: Some("interrupted for steer".to_string()),
                expected_agent_id: None,
                expected_worker_id: None,
                worktree_branch: None,
                usage: None,
            })
            .await
            .expect("complete cancelled");

        let requeued = store
            .get_subagent(&sub.id)
            .await
            .expect("get")
            .expect("exists");
        assert_eq!(requeued.status, SubagentStatus::Queued);
        assert_eq!(requeued.finished_at, None);
        assert_eq!(requeued.error, None);
    }

    #[tokio::test]
    async fn retire_stale_dispatch_runs_fails_orphaned_subagents_and_emits_event() {
        let store = SqliteStore::open_in_memory().expect("open store");
        let mut rx = store.subscribe();
        let sub = store
            .create_subagent(sample_create("alpha", "worker-1"))
            .await
            .expect("create subagent");
        let mut claim_req = sample_claim(
            "worker-1",
            &sub.channel,
            301,
            PermissionProfile::ReadReviewReply,
        );
        claim_req.worker_id = "w-crashed".to_string();
        let claim = store.claim_dispatch(claim_req).await.expect("claim");
        assert!(claim.claimed);
        let _ = drain_subagent_events(&mut rx);

        let retired = store
            .retire_stale_dispatch_runs(Some("w-fresh"), None)
            .await
            .expect("retire stale");
        assert_eq!(retired, 1);

        let after = store
            .get_subagent(&sub.id)
            .await
            .expect("get")
            .expect("exists");
        assert_eq!(after.status, SubagentStatus::Failed);
        assert_eq!(
            after.error.as_deref(),
            Some("retired on dispatcher recovery")
        );
        assert!(after.finished_at.is_some());
        let events = drain_subagent_events(&mut rx);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].status, SubagentStatus::Failed);
    }

    #[tokio::test]
    async fn reset_session_route_fails_running_subagent_and_emits_event() {
        let store = SqliteStore::open_in_memory().expect("open store");
        let mut rx = store.subscribe();
        let sub = store
            .create_subagent(sample_create("alpha", "worker-1"))
            .await
            .expect("create subagent");
        let claim = store
            .claim_dispatch(sample_claim(
                "worker-1",
                &sub.channel,
                302,
                PermissionProfile::WorktreeEdit,
            ))
            .await
            .expect("claim");
        assert!(claim.claimed);
        let route = claim.route.expect("route");
        let run = claim.run.expect("run");
        let _ = drain_subagent_events(&mut rx);

        let reset = store
            .reset_session_route(&route.id)
            .await
            .expect("reset route");
        assert_eq!(reset.state, SessionState::Idle);

        let after = store
            .get_subagent(&sub.id)
            .await
            .expect("get")
            .expect("exists");
        assert_eq!(after.status, SubagentStatus::Failed);
        assert_eq!(
            after.error.as_deref(),
            Some("abandoned on session route reset")
        );
        assert!(after.finished_at.is_some());

        let events = drain_subagent_events(&mut rx);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].id, sub.id);
        assert_eq!(events[0].status, SubagentStatus::Failed);

        // A late completion report from the abandoned worker must not revive the subagent.
        let _ = store
            .complete_dispatch_run(CompleteDispatchRun {
                run_id: run.id,
                run_state: DispatchRunState::Succeeded,
                session_state: SessionState::Idle,
                session_id: Some("sess-late".to_string()),
                clear_session_id: false,
                last_dispatched_seq: None,
                human_triggered: false,
                summary: Some("late finish".to_string()),
                error: None,
                expected_agent_id: None,
                expected_worker_id: None,
                worktree_branch: None,
                usage: None,
            })
            .await
            .expect("late completion");
        let after_late = store
            .get_subagent(&sub.id)
            .await
            .expect("get")
            .expect("exists");
        assert_eq!(after_late.status, SubagentStatus::Failed);
        assert_eq!(
            after_late.error.as_deref(),
            Some("abandoned on session route reset")
        );
    }

    #[tokio::test]
    async fn set_session_route_state_out_of_working_fails_running_subagent_and_emits_event() {
        let store = SqliteStore::open_in_memory().expect("open store");
        let mut rx = store.subscribe();
        let sub = store
            .create_subagent(sample_create("alpha", "worker-1"))
            .await
            .expect("create subagent");
        let claim = store
            .claim_dispatch(sample_claim(
                "worker-1",
                &sub.channel,
                303,
                PermissionProfile::WorktreeEdit,
            ))
            .await
            .expect("claim");
        assert!(claim.claimed);
        let route = claim.route.expect("route");
        let _ = drain_subagent_events(&mut rx);

        // Keeping the route in `working` leaves the running subagent untouched.
        store
            .set_session_route_state(&route.id, SessionState::Working, Some("still active"))
            .await
            .expect("keep working");
        let still_running = store
            .get_subagent(&sub.id)
            .await
            .expect("get")
            .expect("exists");
        assert_eq!(still_running.status, SubagentStatus::Running);
        assert_eq!(drain_subagent_events(&mut rx).len(), 0);

        // Moving the route out of `working` retires the run, fails the subagent, and emits an event.
        store
            .set_session_route_state(&route.id, SessionState::Idle, Some("manual clear"))
            .await
            .expect("set idle");
        let after = store
            .get_subagent(&sub.id)
            .await
            .expect("get")
            .expect("exists");
        assert_eq!(after.status, SubagentStatus::Failed);
        assert_eq!(
            after.error.as_deref(),
            Some("abandoned on session route state change")
        );
        assert!(after.finished_at.is_some());

        let events = drain_subagent_events(&mut rx);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].id, sub.id);
        assert_eq!(events[0].status, SubagentStatus::Failed);
    }

    #[tokio::test]
    async fn list_run_events_tail_returns_exact_ascending_tail_and_has_earlier() {
        let store = SqliteStore::open_in_memory().expect("open store");
        let claim = store
            .claim_dispatch(sample_claim(
                "worker-1",
                "thread:t-tail",
                401,
                PermissionProfile::ReadReviewReply,
            ))
            .await
            .expect("claim");
        let run = claim.run.expect("run");

        let inputs: Vec<RunEventInput> = (1..=12)
            .map(|i| RunEventInput {
                ts: None,
                data: RunEventData::Text {
                    text: format!("step {i}"),
                },
            })
            .collect();
        store
            .append_run_events(&run.id, inputs, None, None)
            .await
            .expect("append events");

        let (tail5, has_earlier5) = store
            .list_run_events_tail(&run.id, 5)
            .await
            .expect("tail 5");
        assert!(has_earlier5);
        let seqs5: Vec<i64> = tail5.iter().map(|e| e.seq).collect();
        assert_eq!(seqs5, vec![8, 9, 10, 11, 12]);

        let (tail12, has_earlier12) = store
            .list_run_events_tail(&run.id, 12)
            .await
            .expect("tail 12");
        assert!(!has_earlier12);
        assert_eq!(tail12.len(), 12);
        assert_eq!(tail12[0].seq, 1);
        assert_eq!(tail12[11].seq, 12);
    }

    #[tokio::test]
    async fn search_chat_excludes_subagent_channels_across_fts_fuzzy_and_seq() {
        let store = SqliteStore::open_in_memory().expect("open store");
        let secret_msg = store
            .post_message(PostMessage {
                project_slug: "alpha".to_string(),
                channel: "subagent:sub-9999aaaa".to_string(),
                author_id: "worker-1".to_string(),
                author_display: None,
                author_role: Some(AgentRole::Agent),
                body: "zqxjkv_private_subagent_payload".to_string(),
                mentions: Vec::new(),
                source: MessageSource::Dispatched,
                external_ref: None,
            })
            .await
            .expect("post subagent msg");
        let public_msg = store
            .post_message(PostMessage {
                project_slug: "alpha".to_string(),
                channel: "general".to_string(),
                author_id: "worker-alpha".to_string(),
                author_display: None,
                author_role: Some(AgentRole::Agent),
                body: "zqxjkv_public_general_payload".to_string(),
                mentions: Vec::new(),
                source: MessageSource::Mcp,
                external_ref: None,
            })
            .await
            .expect("post public msg");

        for q in [
            "zqxjkv_private_subagent_payload".to_string(),
            "private_subagent".to_string(),
            format!("#{}", secret_msg.seq),
        ] {
            let hits = store
                .search_chat(ChatSearchQuery {
                    query: q.clone(),
                    project_slug: Some("alpha".to_string()),
                    scope: SearchScope::All,
                    limit: 20,
                })
                .await
                .expect("search");
            assert_eq!(
                hits,
                Vec::new(),
                "expected subagent message hidden for query '{q}'"
            );
        }

        let public_hits = store
            .search_chat(ChatSearchQuery {
                query: "zqxjkv_public_general_payload".to_string(),
                project_slug: Some("alpha".to_string()),
                scope: SearchScope::All,
                limit: 20,
            })
            .await
            .expect("search public");
        assert_eq!(public_hits.len(), 1);
        assert_eq!(public_hits[0].seq, Some(public_msg.seq));
    }
}
