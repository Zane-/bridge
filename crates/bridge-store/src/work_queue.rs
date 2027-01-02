//! Work queue storage: the shift, and the tasks handed out in it.
//!
//! A handout claims the task and posts the message that starts the agent's turn in one transaction,
//! so nobody else can take the task in between.

use std::collections::BTreeSet;

use bridge_core::{
    AC_OPEN_ON_MERGE_EXTERNAL_REF_PREFIX, AgentRole, BridgeError, BridgeResult, CloseHandout,
    GOAL_AUTO_DRIVE_SHIFT_PREFIX, GoalStatus, HandOutTask, HandoutState, ItemKind, ItemStatus,
    MAX_AUTO_DRIVE_FINISHED_ATTEMPTS, MAX_WORK_QUEUE_RETURNS, MILESTONE_AUTO_DRIVE_SHIFT_PREFIX,
    MessageSource, MilestoneStatus, Origin, PostMessage, PrState, SYSTEM_AUTHOR_ID,
    WORK_QUEUE_EXTERNAL_REF_PREFIX, WorkItem, WorkQueueAgentOptIn, WorkQueueHandout,
    WorkQueueShift, ac_open_on_merge_children_external_ref, format_timestamp,
    goal_auto_drive_shift_id, has_unchecked_acceptance_criteria, is_expired,
    milestone_auto_drive_shift_id, now_rfc3339, now_utc, parse_timestamp, rfc3339_after_secs_from,
};
use jiff::SignedDuration;
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use uuid::Uuid;

use crate::delegation::{can_contribute, has_members, may_work};
use crate::dispatch::get_dispatch_control;
use crate::helpers::{
    bool_to_i64, i64_to_bool, map_sqlite_err, parse_stored_enum, require_non_empty,
};
use crate::items::fetch_item_by_id;
use crate::messages::{PostedMessageOutcome, insert_message_in_tx};
use crate::origin::{encode as encode_origin, member_of};
use crate::wakeups::{all_blockers_resolved, defang_mentions, resolves_blockers};

const HANDOUT_COLUMNS: &str = "
    id, shift_id, item_id, agent_id, project_slug, message_seq, state, note, created_at, closed_at
";

/// Everything a handout changed, for the caller to broadcast.
pub(crate) struct HandOutOutcome {
    pub(crate) handout: WorkQueueHandout,
    pub(crate) item: WorkItem,
    pub(crate) message: PostedMessageOutcome,
}

fn row_to_handout(row: &Row<'_>) -> rusqlite::Result<(WorkQueueHandout, String)> {
    let state: String = row.get(6)?;
    Ok((
        WorkQueueHandout {
            id: row.get(0)?,
            shift_id: row.get(1)?,
            item_id: row.get(2)?,
            agent_id: row.get(3)?,
            project_slug: row.get(4)?,
            message_seq: row.get(5)?,
            state: HandoutState::Open,
            note: row.get(7)?,
            created_at: row.get(8)?,
            closed_at: row.get(9)?,
        },
        state,
    ))
}

fn normalize_project_slug(project_slug: &str) -> BridgeResult<String> {
    Ok(require_non_empty("project_slug", project_slug)?.to_ascii_lowercase())
}

pub(crate) fn get_shift(
    conn: &Connection,
    project_slug: &str,
) -> BridgeResult<Option<WorkQueueShift>> {
    let project_slug = normalize_project_slug(project_slug)?;
    conn.query_row(
        "SELECT project_slug, shift_id, stop_at, started_at, started_by
         FROM work_queue_project_shifts
         WHERE LOWER(project_slug) = LOWER(?1)",
        params![project_slug],
        |row| {
            Ok(WorkQueueShift {
                project_slug: row.get(0)?,
                id: row.get(1)?,
                stop_at: row.get(2)?,
                started_at: row.get(3)?,
                started_by: row.get(4)?,
            })
        },
    )
    .optional()
    .map_err(|err| map_sqlite_err("query work_queue_project_shifts", &err))
}

pub(crate) fn list_shifts(conn: &Connection) -> BridgeResult<Vec<WorkQueueShift>> {
    let mut stmt = conn
        .prepare(
            "SELECT project_slug, shift_id, stop_at, started_at, started_by
             FROM work_queue_project_shifts
             ORDER BY LOWER(project_slug) ASC",
        )
        .map_err(|err| map_sqlite_err("prepare list_work_queue_shifts", &err))?;
    let rows = stmt
        .query_map([], |row| {
            Ok(WorkQueueShift {
                project_slug: row.get(0)?,
                id: row.get(1)?,
                stop_at: row.get(2)?,
                started_at: row.get(3)?,
                started_by: row.get(4)?,
            })
        })
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("list work_queue_project_shifts", &err))?;
    Ok(rows)
}

pub(crate) fn start_shift(
    conn: &mut Connection,
    project_slug: &str,
    stop_at: &str,
    started_by: &str,
) -> BridgeResult<WorkQueueShift> {
    let project_slug = normalize_project_slug(project_slug)?;
    let stop_at = require_non_empty("stop_at", stop_at)?.to_string();
    let actor = require_non_empty("started_by", started_by)?.to_string();
    let now = format_timestamp(now_utc());
    if stop_at <= now {
        return Err(BridgeError::InvalidInput(
            "stop_at must be in the future".to_string(),
        ));
    }
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin start_work_queue_shift tx", &err))?;
    let shift = match get_shift(&tx, &project_slug)?.filter(|shift| shift.is_active(&now)) {
        Some(running) => WorkQueueShift { stop_at, ..running },
        None => WorkQueueShift {
            project_slug: project_slug.clone(),
            id: Uuid::new_v4().to_string(),
            stop_at,
            started_at: now,
            started_by: actor,
        },
    };
    tx.execute(
        "INSERT INTO work_queue_project_shifts
             (project_slug, shift_id, stop_at, started_at, started_by)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(project_slug) DO UPDATE SET
             shift_id = excluded.shift_id,
             stop_at = excluded.stop_at,
             started_at = excluded.started_at,
             started_by = excluded.started_by",
        params![
            shift.project_slug,
            shift.id,
            shift.stop_at,
            shift.started_at,
            shift.started_by
        ],
    )
    .map_err(|err| map_sqlite_err("save work_queue_project_shifts", &err))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit start_work_queue_shift tx", &err))?;
    Ok(shift)
}

pub(crate) fn stop_shift(conn: &Connection, project_slug: &str) -> BridgeResult<()> {
    let project_slug = normalize_project_slug(project_slug)?;
    conn.execute(
        "DELETE FROM work_queue_project_shifts WHERE LOWER(project_slug) = LOWER(?1)",
        params![project_slug],
    )
    .map_err(|err| map_sqlite_err("delete work_queue_project_shifts", &err))?;
    Ok(())
}

pub(crate) fn list_agent_opt_ins(
    conn: &Connection,
    project_slug: &str,
) -> BridgeResult<Vec<WorkQueueAgentOptIn>> {
    let project_slug = normalize_project_slug(project_slug)?;
    let mut stmt = conn
        .prepare(
            "SELECT project_slug, agent_id, opted_in, opted_in_by, opted_in_member_id, updated_at
             FROM work_queue_project_agents
             WHERE LOWER(project_slug) = LOWER(?1)
             ORDER BY LOWER(agent_id) ASC",
        )
        .map_err(|err| map_sqlite_err("prepare list_work_queue_agent_opt_ins", &err))?;
    let rows = stmt
        .query_map(params![project_slug], |row| {
            Ok(WorkQueueAgentOptIn {
                project_slug: row.get(0)?,
                agent_id: row.get(1)?,
                opted_in: i64_to_bool(row.get::<_, i64>(2)?),
                opted_in_by: row.get(3)?,
                opted_in_member_id: row.get(4)?,
                updated_at: row.get(5)?,
            })
        })
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("list work_queue_project_agents", &err))?;
    Ok(rows)
}

/// Whether `agent_id` is currently opted in to receive work queue tasks for `project_slug`.
///
/// On a hub with members, agents must be explicitly opted in per project by their own human
/// counterpart. On a solo hub with no members, agents without a saved preference for this project
/// default to opted in so single-owner workflows keep working, while explicit per-project opt-outs
/// are honored.
pub(crate) fn is_agent_opted_in(
    conn: &Connection,
    project_slug: &str,
    agent_id: &str,
) -> BridgeResult<bool> {
    let project_slug = normalize_project_slug(project_slug)?;
    let row: Option<(i64, Option<String>)> = conn
        .query_row(
            "SELECT opted_in, opted_in_member_id FROM work_queue_project_agents
             WHERE LOWER(project_slug) = LOWER(?1) AND LOWER(agent_id) = LOWER(?2)",
            params![project_slug, agent_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|err| map_sqlite_err("query work_queue_project_agents opt-in", &err))?;
    let owner = member_of(conn, agent_id)?;
    match row {
        Some((opted_in, opted_in_member_id)) => {
            Ok(i64_to_bool(opted_in) && opted_in_member_id == owner)
        }
        None => Ok(!has_members(conn)?),
    }
}

/// Returns `true` when `handle` is any member's human sign-in token handle.
fn is_member_sign_in_handle(conn: &Connection, handle: &str) -> BridgeResult<bool> {
    let lower = handle.to_ascii_lowercase();
    Ok(crate::members::sign_in_handles(conn)?
        .iter()
        .any(|h| h == &lower))
}

/// Sets whether `agent_id` is opted in to the work queue for `project_slug`. Enforces that
/// `actor_member_id` matches the agent's human counterpart (`None` for hub-owner agents,
/// `Some(member_id)` for member agents) and that members can contribute to `project_slug`.
pub(crate) fn set_agent_opt_in(
    conn: &mut Connection,
    project_slug: &str,
    agent_id: &str,
    opted_in: bool,
    actor_id: &str,
    actor_member_id: Option<&str>,
) -> BridgeResult<WorkQueueAgentOptIn> {
    let project_slug = normalize_project_slug(project_slug)?;
    let agent_id = require_non_empty("agent_id", agent_id)?
        .trim()
        .to_ascii_lowercase();
    let actor_id = require_non_empty("actor_id", actor_id)?.trim().to_string();
    if agent_id.eq_ignore_ascii_case(&actor_id) {
        return Err(BridgeError::InvalidInput(
            "cannot opt a human account into the agent work queue".to_string(),
        ));
    }

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin set_work_queue_agent_opt_in tx", &err))?;

    if is_member_sign_in_handle(&tx, &agent_id)? {
        return Err(BridgeError::InvalidInput(
            "cannot opt a human member handle into the agent work queue".to_string(),
        ));
    }

    let agent_owner = member_of(&tx, &agent_id)?;
    if agent_owner.as_deref() != actor_member_id {
        return Err(BridgeError::Forbidden);
    }
    if let Some(member_id) = actor_member_id {
        if !can_contribute(&tx, member_id, &project_slug)? {
            return Err(BridgeError::Forbidden);
        }
        let has_active_token: bool = tx
            .query_row(
                "SELECT EXISTS(
                     SELECT 1 FROM api_tokens
                     WHERE LOWER(agent_id) = LOWER(?1)
                       AND member_id = ?2
                       AND revoked_at IS NULL
                 )",
                params![agent_id, member_id],
                |r| r.get(0),
            )
            .map_err(|err| map_sqlite_err("check member agent token", &err))?;
        if !has_active_token {
            return Err(BridgeError::NotFound(format!("agent '{agent_id}'")));
        }
    }

    let now = now_rfc3339();
    tx.execute(
        "INSERT INTO work_queue_project_agents
             (project_slug, agent_id, opted_in, opted_in_by, opted_in_member_id, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(project_slug, agent_id) DO UPDATE SET
             opted_in = excluded.opted_in,
             opted_in_by = excluded.opted_in_by,
             opted_in_member_id = excluded.opted_in_member_id,
             updated_at = excluded.updated_at",
        params![
            project_slug,
            agent_id,
            bool_to_i64(opted_in),
            actor_id,
            actor_member_id,
            now
        ],
    )
    .map_err(|err| map_sqlite_err("save work_queue_project_agents opt-in", &err))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit set_work_queue_agent_opt_in tx", &err))?;

    Ok(WorkQueueAgentOptIn {
        project_slug,
        agent_id,
        opted_in,
        opted_in_by: actor_id,
        opted_in_member_id: actor_member_id.map(ToString::to_string),
        updated_at: now,
    })
}

pub(crate) fn list_handouts(
    conn: &Connection,
    project_slug: Option<&str>,
    shift_id: Option<&str>,
) -> BridgeResult<Vec<WorkQueueHandout>> {
    let clean_project = project_slug
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {HANDOUT_COLUMNS} FROM work_queue_handouts
             WHERE (?1 IS NULL OR LOWER(project_slug) = LOWER(?1))
               AND (shift_id = ?2 OR state = 'open')
             ORDER BY created_at ASC, rowid ASC"
        ))
        .map_err(|err| map_sqlite_err("prepare list_work_queue_handouts", &err))?;
    let rows: Vec<(WorkQueueHandout, String)> = stmt
        .query_map(params![clean_project, shift_id], row_to_handout)
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("list work_queue_handouts", &err))?;
    rows.into_iter()
        .map(|(mut handout, state)| {
            handout.state = parse_stored_enum("work_queue_handouts.state", &state)?;
            Ok(handout)
        })
        .collect()
}

/// Returns `true` when `item` is a non-PR task kept open after its children resolved
/// (`ac-open-on-merge:<id>:children`) or after a referenced PR merged
/// (`ac-open-on-merge:<id>:pr:<n>` for any `pr_task_refs` entry) while acceptance criteria remain
/// unchecked, so auto-drive must leave it for human verification rather than reclaiming or
/// re-handing it out.
fn is_kept_open_for_acs(conn: &Connection, item: &WorkItem) -> BridgeResult<bool> {
    if item.kind == ItemKind::Pr || !has_unchecked_acceptance_criteria(item) {
        return Ok(false);
    }
    if item.pr_state == Some(PrState::Merged) {
        return Ok(true);
    }
    let children_marker = ac_open_on_merge_children_external_ref(&item.id);
    conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM messages
             WHERE source = 'system' AND external_ref = ?1
         ) OR EXISTS(
             SELECT 1 FROM pr_task_refs r
             JOIN messages m
               ON m.source = 'system'
              AND m.external_ref = ?2 || r.item_id || ':pr:' || r.pr_number
             WHERE r.item_id = ?3
               AND LOWER(r.project_slug) = LOWER(?4)
         )",
        params![
            children_marker,
            AC_OPEN_ON_MERGE_EXTERNAL_REF_PREFIX,
            item.id,
            item.project_slug
        ],
        |row| row.get(0),
    )
    .map_err(|err| map_sqlite_err("check ac-open-on-merge marker", &err))
}

/// Whether the task is one an agent can be handed right now.
fn is_free_to_take(conn: &Connection, item: &WorkItem) -> BridgeResult<bool> {
    if item.archived_at.is_some()
        || item.needs_human
        || item.status != ItemStatus::Ready
        || item.pr_number.is_some()
        || !matches!(item.kind, ItemKind::Task | ItemKind::Bug)
    {
        return Ok(false);
    }
    if is_kept_open_for_acs(conn, item)? {
        return Ok(false);
    }
    let has_open_handout: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM work_queue_handouts WHERE item_id = ?1 AND state = 'open')",
            params![item.id],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("check open work_queue_handout", &err))?;
    if has_open_handout {
        return Ok(false);
    }
    if item.assignee_id.is_some() {
        match item.lease_expires_at.as_deref() {
            Some(expires_at) if is_expired(expires_at, now_utc())? => {}
            _ => return Ok(false),
        }
    }
    // A mirrored item's status is only worth acting on while something keeps it current.
    if item.external_readonly && !is_synced_project(conn, &item.project_slug)? {
        return Ok(false);
    }
    if !all_blockers_resolved(conn, item)? {
        return Ok(false);
    }
    // A task split into subtasks is worked on through them.
    let mut stmt = conn
        .prepare("SELECT status FROM work_items WHERE parent_id = ?1")
        .map_err(|err| map_sqlite_err("prepare subtask statuses", &err))?;
    let statuses: Vec<String> = stmt
        .query_map(params![item.id], |row| row.get(0))
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("list subtask statuses", &err))?;
    for status in statuses {
        if !resolves_blockers(parse_stored_enum("work_items.status", &status)?) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether the project's tasks are synced from its task files.
fn is_synced_project(conn: &Connection, project_slug: &str) -> BridgeResult<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM dispatch_project_settings
                       WHERE project_slug = ?1 AND task_sync_json IS NOT NULL)",
        params![project_slug],
        |row| row.get(0),
    )
    .map_err(|err| map_sqlite_err("check task sync setting", &err))
}

/// Returns `base_now`, or `max(closed_at) + 1ms` when a closed handout for `item_id` was recorded
/// at or after `base_now`, so explicit resets or reclamations to `ready` are deterministically
/// newer than prior closed handouts even within the same millisecond.
pub(crate) fn bump_past_closed_handouts(
    conn: &Connection,
    item_id: &str,
    base_now: String,
) -> BridgeResult<String> {
    let max_closed: Option<String> = conn
        .query_row(
            "SELECT MAX(closed_at) FROM work_queue_handouts
             WHERE item_id = ?1 AND closed_at IS NOT NULL",
            params![item_id],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("query max handout closed_at", &err))?;
    let Some(max_closed) = max_closed else {
        return Ok(base_now);
    };
    if base_now.as_str() > max_closed.as_str() {
        return Ok(base_now);
    }
    let bumped = parse_timestamp(&max_closed)?
        .checked_add(SignedDuration::from_millis(1))
        .map_err(|err| BridgeError::InvalidInput(format!("timestamp overflow: {err}")))?;
    Ok(format_timestamp(bumped))
}

/// Whether the shift has already offered this task as often as it may.
fn already_offered(conn: &Connection, shift_id: &str, item: &WorkItem) -> BridgeResult<bool> {
    let (open_count, returned_count, finished_count, latest_finished_closed_at): (
        i64,
        i64,
        i64,
        Option<String>,
    ) = conn
        .query_row(
            "SELECT
                 COUNT(*) FILTER (WHERE state = 'open'),
                 COUNT(*) FILTER (WHERE state = 'returned'),
                 COUNT(*) FILTER (WHERE state = 'finished'),
                 MAX(CASE WHEN state = 'finished' THEN closed_at END)
             FROM work_queue_handouts WHERE shift_id = ?1 AND item_id = ?2",
            params![shift_id, item.id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .map_err(|err| map_sqlite_err("count work_queue_handouts", &err))?;
    if open_count > 0 || returned_count > MAX_WORK_QUEUE_RETURNS {
        return Ok(true);
    }
    if finished_count == 0 {
        return Ok(false);
    }
    if !shift_id.starts_with(MILESTONE_AUTO_DRIVE_SHIFT_PREFIX)
        && !shift_id.starts_with(GOAL_AUTO_DRIVE_SHIFT_PREFIX)
    {
        return Ok(true);
    }
    if finished_count >= MAX_AUTO_DRIVE_FINISHED_ATTEMPTS {
        return Ok(true);
    }
    Ok(latest_finished_closed_at
        .as_deref()
        .is_none_or(|closed_at| item.updated_at.as_str() <= closed_at))
}

/// SQL predicate matching a `work_items` row referenced by at least one `pr_task_refs` entry
/// whose PR is not known to be finished (`merged`/`closed`, archived, or recorded merged via
/// `ac-open-on-merge:<id>:pr:<pr_number>`). Excludes the item's own `pr_number` column.
///
/// Expects `?2` to be bound to [`AC_OPEN_ON_MERGE_EXTERNAL_REF_PREFIX`].
const HAS_OPEN_PR_TASK_REF_SQL: &str = "EXISTS (
    SELECT 1 FROM pr_task_refs r
    WHERE r.item_id = work_items.id
      AND LOWER(r.project_slug) = LOWER(work_items.project_slug)
      AND r.pr_number != COALESCE(work_items.pr_number, -1)
      AND (
          (
              NOT EXISTS (
                  SELECT 1 FROM work_items pr
                  WHERE LOWER(pr.project_slug) = LOWER(r.project_slug)
                    AND pr.pr_number = r.pr_number
              )
              AND NOT EXISTS (
                  SELECT 1 FROM work_items pr2
                  WHERE LOWER(pr2.project_slug) = LOWER(r.project_slug)
                    AND EXISTS (
                        SELECT 1 FROM messages m
                        WHERE m.source = 'system'
                          AND m.external_ref = ?2 || pr2.id || ':pr:' || r.pr_number
                    )
              )
          )
          OR EXISTS (
              SELECT 1 FROM work_items pr
              WHERE LOWER(pr.project_slug) = LOWER(r.project_slug)
                AND pr.pr_number = r.pr_number
                AND pr.archived_at IS NULL
                AND pr.status NOT IN ('merged', 'closed')
                AND COALESCE(pr.pr_state, 'open') NOT IN ('merged', 'closed')
                AND NOT EXISTS (
                    SELECT 1 FROM messages m
                    WHERE m.source = 'system'
                      AND m.external_ref = ?2 || pr.id || ':pr:' || pr.pr_number
                )
          )
      )
)";

/// Lists IDs of open items in `project_slug` referenced by an open or unknown `pr_task_refs` entry.
pub(crate) fn list_items_with_open_pr_refs(
    conn: &Connection,
    project_slug: &str,
) -> BridgeResult<BTreeSet<String>> {
    let project_slug = normalize_project_slug(project_slug)?;
    let sql = format!(
        "SELECT id
         FROM work_items
         WHERE LOWER(project_slug) = LOWER(?1)
           AND archived_at IS NULL
           AND status NOT IN ('merged', 'closed')
           AND {HAS_OPEN_PR_TASK_REF_SQL}"
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare list_items_with_open_pr_refs", &err))?;
    let ids = stmt
        .query_map(
            params![project_slug, AC_OPEN_ON_MERGE_EXTERNAL_REF_PREFIX],
            |row| row.get(0),
        )
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("query list_items_with_open_pr_refs", &err))?;
    Ok(ids)
}

/// Lists IDs of open non-PR items in `project_slug` that have an `ac-open-on-merge:<id>:pr:<n>`
/// marker for any PR number in `pr_task_refs`.
pub(crate) fn list_items_with_ac_open_on_merge_pr_ref(
    conn: &Connection,
    project_slug: &str,
) -> BridgeResult<BTreeSet<String>> {
    let project_slug = normalize_project_slug(project_slug)?;
    let mut stmt = conn
        .prepare(
            "SELECT id
             FROM work_items
             WHERE LOWER(project_slug) = LOWER(?1)
               AND archived_at IS NULL
               AND kind != 'pr'
               AND status NOT IN ('merged', 'closed')
               AND EXISTS (
                   SELECT 1 FROM pr_task_refs r
                   JOIN messages m
                     ON m.source = 'system'
                    AND m.external_ref = ?2 || work_items.id || ':pr:' || r.pr_number
                   WHERE r.item_id = work_items.id
                     AND LOWER(r.project_slug) = LOWER(work_items.project_slug)
               )",
        )
        .map_err(|err| map_sqlite_err("prepare list_items_with_ac_open_on_merge_pr_ref", &err))?;
    let ids = stmt
        .query_map(
            params![project_slug, AC_OPEN_ON_MERGE_EXTERNAL_REF_PREFIX],
            |row| row.get(0),
        )
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("query list_items_with_ac_open_on_merge_pr_ref", &err))?;
    Ok(ids)
}

/// Moves stale unassigned `in_progress` tasks/bugs (no assignee, no PR, no open handout, no open
/// or unknown linked PR refs, no open subtasks, and no active dispatch run) back to `ready` so the
/// queue can pick them up again.
pub(crate) fn reclaim_unassigned_in_progress_tasks(
    conn: &mut Connection,
    project_slug: &str,
    milestone_ids: Option<&BTreeSet<String>>,
    active_scopes: &BTreeSet<String>,
) -> BridgeResult<Vec<WorkItem>> {
    let project_slug = normalize_project_slug(project_slug)?;
    let base_now = now_rfc3339();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin reclaim_unassigned_in_progress tx", &err))?;

    let candidates: Vec<(String, Option<String>)> = {
        let sql = format!(
            "SELECT id, milestone_id
             FROM work_items
             WHERE LOWER(project_slug) = LOWER(?1)
               AND status = 'in_progress'
               AND (assignee_id IS NULL OR TRIM(assignee_id) = '')
               AND archived_at IS NULL
               AND needs_human = 0
               AND external_readonly = 0
               AND pr_number IS NULL
               AND kind IN ('task', 'bug')
               AND NOT EXISTS (
                   SELECT 1 FROM work_queue_handouts
                   WHERE item_id = work_items.id AND state = 'open'
               )
               AND NOT {HAS_OPEN_PR_TASK_REF_SQL}
               AND NOT EXISTS (
                   SELECT 1 FROM work_items sub
                   WHERE sub.parent_id = work_items.id
                     AND sub.status NOT IN ('merged', 'closed')
               )
               AND NOT EXISTS (
                   SELECT 1 FROM dispatch_runs dr
                   WHERE LOWER(dr.project_slug) = LOWER(work_items.project_slug)
                     AND dr.scope_key = 'item:' || work_items.id
                     AND dr.state IN ('queued', 'claimed', 'running')
               )
             ORDER BY updated_at ASC, id ASC"
        );
        let mut stmt = tx
            .prepare(&sql)
            .map_err(|err| map_sqlite_err("prepare reclaim_unassigned_in_progress", &err))?;
        stmt.query_map(
            params![project_slug, AC_OPEN_ON_MERGE_EXTERNAL_REF_PREFIX],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("query reclaim_unassigned_in_progress", &err))?
    };

    let mut reclaimed = Vec::new();
    for (item_id, milestone_id) in candidates {
        if let Some(allowed) = milestone_ids
            && !milestone_id
                .as_deref()
                .is_some_and(|mid| allowed.contains(mid))
        {
            continue;
        }
        if active_scopes.contains(&format!("item:{item_id}")) {
            continue;
        }
        if let Some(existing) = fetch_item_by_id(&tx, &item_id)?
            && is_kept_open_for_acs(&tx, &existing)?
        {
            continue;
        }
        let next_updated_at = bump_past_closed_handouts(&tx, &item_id, base_now.clone())?;
        let changed = tx
            .execute(
                "UPDATE work_items
                 SET status = 'ready',
                     assignee_id = NULL,
                     claimed_at = NULL,
                     lease_expires_at = NULL,
                     lease_note = NULL,
                     claim_scope = NULL,
                     claim_session = NULL,
                     updated_at = ?1
                 WHERE id = ?2
                   AND status = 'in_progress'
                   AND (assignee_id IS NULL OR TRIM(assignee_id) = '')",
                params![next_updated_at, item_id],
            )
            .map_err(|err| map_sqlite_err("reclaim unassigned in_progress work item", &err))?;
        if changed > 0
            && let Some(updated) = fetch_item_by_id(&tx, &item_id)?
        {
            reclaimed.push(updated);
        }
    }

    tx.commit()
        .map_err(|err| map_sqlite_err("commit reclaim_unassigned_in_progress tx", &err))?;
    Ok(reclaimed)
}

fn handout_body(agent: &str, item: &WorkItem, stop_at: &str) -> String {
    let synced = if item.external_readonly {
        "\nThis task is synced from the repository's task files, so change its status there, in \
         your pull request."
    } else {
        ""
    };
    format!(
        "@{agent} [Work queue] {title}\nItem: {id} · Priority: {priority} · Shift ends: {stop_at}\n\
         This task is claimed for you; check it still is before you start. Do the work on your own \
         branch, open a pull request and report here. If you cannot do it, release the claim and \
         say why.{synced}",
        title = defang_mentions(&item.title),
        id = item.id,
        priority = item.priority.as_str(),
    )
}

fn milestone_handout_body(agent: &str, item: &WorkItem, milestone_title: &str) -> String {
    let synced = if item.external_readonly {
        "\nThis task is synced from the repository's task files, so change its status there, in \
         your pull request."
    } else {
        ""
    };
    let clean_milestone = defang_mentions(&milestone_title.replace(['\r', '\n'], " "));
    format!(
        "@{agent} [Milestone Auto-Drive] {title}\nItem: {id} · Priority: {priority} · Milestone: {clean_milestone}\n\
         This task is claimed for you under milestone autonomous drive; check it still is before \
         you start. Do the work on your own branch, open a pull request and report here. If you \
         cannot do it, release the claim and say why.{synced}",
        title = defang_mentions(&item.title),
        id = item.id,
        priority = item.priority.as_str(),
    )
}

fn goal_handout_body(
    agent: &str,
    item: &WorkItem,
    goal_id: &str,
    goal_title: &str,
    steering_focus: Option<&str>,
) -> String {
    let synced = if item.external_readonly {
        "\nThis task is synced from the repository's task files, so change its status there, in \
         your pull request."
    } else {
        ""
    };
    let clean_goal = defang_mentions(&goal_title.replace(['\r', '\n'], " "));
    let focus_block = steering_focus
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_default(|focus| format!("**Current Goal Focus:** {}\n\n", defang_mentions(focus)));
    format!(
        "{focus_block}@{agent} [Goal Auto-Drive] {title}\nItem: {id} · Priority: {priority} · Goal: {clean_goal} ({goal_id})\n\
         This task is claimed for you under goal autonomous drive; check it still is before \
         you start. Do the work on your own branch, open a pull request and report here. If you \
         cannot do it, release the claim and say why.{synced}",
        title = defang_mentions(&item.title),
        id = item.id,
        priority = item.priority.as_str(),
    )
}

enum HandoutSource {
    Shift {
        shift_id: String,
        stop_at: String,
    },
    MilestoneAutoDrive {
        shift_id: String,
        milestone_title: String,
    },
    GoalAutoDrive {
        shift_id: String,
        goal_id: String,
        goal_title: String,
        steering_focus: Option<String>,
    },
}

impl HandoutSource {
    fn shift_id(&self) -> &str {
        match self {
            Self::Shift { shift_id, .. }
            | Self::MilestoneAutoDrive { shift_id, .. }
            | Self::GoalAutoDrive { shift_id, .. } => shift_id,
        }
    }

    const fn lease_note(&self) -> &'static str {
        match self {
            Self::Shift { .. } => "Handed out by the work queue",
            Self::MilestoneAutoDrive { .. } => "Handed out by milestone auto-drive",
            Self::GoalAutoDrive { .. } => "Handed out by goal auto-drive",
        }
    }

    fn body(&self, agent: &str, item: &WorkItem) -> String {
        match self {
            Self::Shift { stop_at, .. } => handout_body(agent, item, stop_at),
            Self::MilestoneAutoDrive {
                milestone_title, ..
            } => milestone_handout_body(agent, item, milestone_title),
            Self::GoalAutoDrive {
                goal_id,
                goal_title,
                steering_focus,
                ..
            } => goal_handout_body(agent, item, goal_id, goal_title, steering_focus.as_deref()),
        }
    }
}

fn resolve_milestone_handout_source(
    tx: &Connection,
    input: &HandOutTask,
    item: &WorkItem,
) -> BridgeResult<Option<HandoutSource>> {
    let Some(milestone_id) = item
        .milestone_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    let expected_shift_id = milestone_auto_drive_shift_id(milestone_id);
    let requested_shift = input.shift_id.trim();
    if !requested_shift.is_empty() && requested_shift != expected_shift_id {
        return Ok(None);
    }
    let row: Option<(String, String, i64)> = tx
        .query_row(
            "SELECT title, status, auto_drive
             FROM milestones
             WHERE id = ?1 AND LOWER(project_slug) = LOWER(?2)",
            params![milestone_id, item.project_slug],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|err| map_sqlite_err("query auto_drive milestone for handout", &err))?;
    let Some((milestone_title, status_raw, auto_drive_raw)) = row else {
        return Ok(None);
    };
    let status = parse_stored_enum::<MilestoneStatus>("milestones.status", &status_raw)?;
    if status != MilestoneStatus::Active || auto_drive_raw == 0 {
        return Ok(None);
    }
    Ok(Some(HandoutSource::MilestoneAutoDrive {
        shift_id: expected_shift_id,
        milestone_title,
    }))
}

fn item_belongs_to_goal(tx: &Connection, goal_id: &str, item: &WorkItem) -> BridgeResult<bool> {
    let parent_id = item
        .parent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let milestone_id = item
        .milestone_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    tx.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM goal_links l
             WHERE l.goal_id = ?1
               AND (
                   (l.target_kind = 'item' AND (trim(l.target_id) = ?2 OR (?3 IS NOT NULL AND trim(l.target_id) = ?3)))
                   OR (l.target_kind = 'milestone' AND (
                       (?4 IS NOT NULL AND trim(l.target_id) = ?4)
                       OR (?3 IS NOT NULL AND EXISTS (
                           SELECT 1 FROM work_items p
                           WHERE p.id = ?3
                             AND LOWER(p.project_slug) = LOWER(?5)
                             AND trim(COALESCE(p.milestone_id, '')) = trim(l.target_id)
                       ))
                   ))
               )
         )",
        params![goal_id, item.id, parent_id, milestone_id, item.project_slug],
        |row| row.get(0),
    )
    .map_err(|err| map_sqlite_err("verify item belongs to auto_drive goal", &err))
}

fn resolve_goal_handout_source(
    tx: &Connection,
    input: &HandOutTask,
    item: &WorkItem,
) -> BridgeResult<Option<HandoutSource>> {
    let requested_shift = input.shift_id.trim();
    let Some(goal_id) = requested_shift
        .strip_prefix(GOAL_AUTO_DRIVE_SHIFT_PREFIX)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    let expected_shift_id = goal_auto_drive_shift_id(goal_id);
    if requested_shift != expected_shift_id {
        return Ok(None);
    }
    let row: Option<(String, String, i64, i64, Option<String>)> = tx
        .query_row(
            "SELECT title, status, auto_drive, agent_edits, steering_focus
             FROM goals
             WHERE id = ?1 AND LOWER(project_slug) = LOWER(?2)",
            params![goal_id, item.project_slug],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()
        .map_err(|err| map_sqlite_err("query auto_drive goal for handout", &err))?;
    let Some((goal_title, status_raw, auto_drive_raw, agent_edits_raw, steering_focus)) = row
    else {
        return Ok(None);
    };
    let status = parse_stored_enum::<GoalStatus>("goals.status", &status_raw)?;
    if status != GoalStatus::Active || auto_drive_raw == 0 || agent_edits_raw == 0 {
        return Ok(None);
    }
    if !item_belongs_to_goal(tx, goal_id, item)? {
        return Ok(None);
    }
    let steering_focus = steering_focus
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    Ok(Some(HandoutSource::GoalAutoDrive {
        shift_id: expected_shift_id,
        goal_id: goal_id.to_string(),
        goal_title,
        steering_focus,
    }))
}

fn resolve_handout_source(
    tx: &Connection,
    input: &HandOutTask,
    item: &WorkItem,
    now_str: &str,
) -> BridgeResult<Option<HandoutSource>> {
    if let Some(shift) = get_shift(tx, &item.project_slug)?
        .filter(|s| s.id == input.shift_id && s.is_active(now_str))
    {
        return Ok(Some(HandoutSource::Shift {
            shift_id: shift.id,
            stop_at: shift.stop_at,
        }));
    }
    if input.allow_milestone_auto_drive
        && let Some(source) = resolve_milestone_handout_source(tx, input, item)?
    {
        return Ok(Some(source));
    }
    if input.allow_goal_auto_drive {
        return resolve_goal_handout_source(tx, input, item);
    }
    Ok(None)
}

/// Resolves the authorized origin for a handout on a hub with members, returning `Ok(None)` when
/// delegation or project membership refuses the handout.
fn resolve_member_handout_origin(
    tx: &Connection,
    agent: &str,
    item: &WorkItem,
) -> BridgeResult<Option<Origin>> {
    let agent_owner = member_of(tx, agent)?;
    if let Some(ref member_id) = agent_owner
        && !can_contribute(tx, member_id, &item.project_slug)?
    {
        return Ok(None);
    }
    let task_member = member_of(tx, &item.author_id)?;
    let origin = match (agent_owner.as_deref(), task_member.as_deref()) {
        (None, None) => Origin::owner(),
        (None, Some(member_id)) => Origin {
            member_ids: BTreeSet::from([member_id.to_string()]),
            and_owner: true,
            unrecorded: false,
        },
        (Some(owner_member), None) => Origin::member(owner_member),
        (Some(owner_member), Some(task_m)) if owner_member == task_m => {
            Origin::member(owner_member)
        }
        (Some(owner_member), Some(task_m)) => Origin {
            member_ids: BTreeSet::from([owner_member.to_string(), task_m.to_string()]),
            and_owner: false,
            unrecorded: false,
        },
    };
    if !may_work(tx, agent, &item.project_slug, Some(&origin))? {
        return Ok(None);
    }
    Ok(Some(origin))
}

fn claim_and_record_handout(
    tx: &rusqlite::Transaction<'_>,
    source: &HandoutSource,
    mut item: WorkItem,
    agent: String,
    now_str: String,
    lease_expires_at: String,
    explicit_origin: Option<&Origin>,
) -> BridgeResult<HandOutOutcome> {
    // A mirrored item's status is the task file's, as for a claim. The lease alone holds it, so
    // releasing it or letting it run out leaves the task free again.
    if !item.external_readonly {
        item.status = ItemStatus::InProgress;
    }
    item.assignee_id = Some(agent.clone());
    item.claimed_at = Some(now_str.clone());
    item.lease_expires_at = Some(lease_expires_at);
    item.lease_note = Some(source.lease_note().to_string());
    item.claim_scope = Some(format!("item:{}", item.id));
    item.updated_at.clone_from(&now_str);
    tx.execute(
        "UPDATE work_items
         SET status = ?1, assignee_id = ?2, claimed_at = ?3, lease_expires_at = ?4,
             lease_note = ?5, claim_scope = ?6, claim_session = NULL, updated_at = ?3
         WHERE id = ?7",
        params![
            item.status.as_str(),
            item.assignee_id,
            item.claimed_at,
            item.lease_expires_at,
            item.lease_note,
            item.claim_scope,
            item.id,
        ],
    )
    .map_err(|err| map_sqlite_err("claim handed out work item", &err))?;

    let id = Uuid::new_v4().to_string();
    let message = insert_message_in_tx(
        tx,
        PostMessage {
            project_slug: item.project_slug.clone(),
            channel: format!("item:{}", item.id),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge".to_string()),
            author_role: Some(AgentRole::Agent),
            body: source.body(&agent, &item),
            mentions: vec![agent.clone()],
            source: MessageSource::System,
            external_ref: Some(format!("{WORK_QUEUE_EXTERNAL_REF_PREFIX}{id}")),
        },
    )?;
    if let Some(origin) = explicit_origin {
        let origin_json = encode_origin(Some(origin))?;
        tx.execute(
            "UPDATE messages SET origin_json = ?1 WHERE seq = ?2",
            params![origin_json, message.message.seq],
        )
        .map_err(|err| map_sqlite_err("record work queue handout origin", &err))?;
    }
    let handout = WorkQueueHandout {
        id,
        shift_id: source.shift_id().to_string(),
        item_id: item.id.clone(),
        agent_id: agent,
        project_slug: item.project_slug.clone(),
        message_seq: message.message.seq,
        state: HandoutState::Open,
        note: None,
        created_at: now_str,
        closed_at: None,
    };
    tx.execute(
        "INSERT INTO work_queue_handouts
             (id, shift_id, item_id, agent_id, project_slug, message_seq, state, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            handout.id,
            handout.shift_id,
            handout.item_id,
            handout.agent_id,
            handout.project_slug,
            handout.message_seq,
            handout.state.as_str(),
            handout.created_at,
        ],
    )
    .map_err(|err| map_sqlite_err("insert work_queue_handout", &err))?;
    Ok(HandOutOutcome {
        handout,
        item,
        message,
    })
}

pub(crate) fn hand_out(
    conn: &mut Connection,
    input: &HandOutTask,
) -> BridgeResult<Option<HandOutOutcome>> {
    let agent = require_non_empty("agent_id", &input.agent_id)?.to_string();
    let now = now_utc();
    let now_str = format_timestamp(now);
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin hand_out_task tx", &err))?;

    // Checked again here: since planning, the owner may have stopped this project's shift,
    // disabled milestone auto-drive, paused dispatch, or the agent's human counterpart may have
    // opted it out of this project.
    let Some(item) = fetch_item_by_id(&tx, &input.item_id)? else {
        return Ok(None);
    };
    if item.needs_human {
        return Ok(None);
    }
    let Some(source) = resolve_handout_source(&tx, input, &item, &now_str)? else {
        return Ok(None);
    };
    if get_dispatch_control(&tx)?.paused || !is_agent_opted_in(&tx, &item.project_slug, &agent)? {
        return Ok(None);
    }
    if !is_free_to_take(&tx, &item)? || already_offered(&tx, source.shift_id(), &item)? {
        return Ok(None);
    }

    let explicit_origin = if has_members(&tx)? {
        let Some(origin) = resolve_member_handout_origin(&tx, &agent, &item)? else {
            return Ok(None);
        };
        Some(origin)
    } else {
        None
    };

    let lease_expires_at = rfc3339_after_secs_from(now, input.lease_secs)?;
    let outcome = claim_and_record_handout(
        &tx,
        &source,
        item,
        agent,
        now_str,
        lease_expires_at,
        explicit_origin.as_ref(),
    )?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit hand_out_task tx", &err))?;
    Ok(Some(outcome))
}

/// Ends an open handout, returning the task when its claim was released.
pub(crate) fn close_handout(
    conn: &mut Connection,
    input: &CloseHandout,
) -> BridgeResult<Option<WorkItem>> {
    let now_ts = now_utc();
    let now = format_timestamp(now_ts);
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin close_work_queue_handout tx", &err))?;
    let held: Option<(String, String, String)> = tx
        .query_row(
            "UPDATE work_queue_handouts SET state = ?1, note = ?2, closed_at = ?3
             WHERE id = ?4 AND state = 'open'
             RETURNING shift_id, item_id, agent_id",
            params![input.state.as_str(), input.note, now, input.id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(|err| map_sqlite_err("close work_queue_handout", &err))?;
    let mut released = None;
    if let Some((shift_id, item_id, agent_id)) = held {
        if input.release {
            // A task with a PR (its own, a subtask's, or an open/unknown ref that names it) has
            // work to keep; finished refs must not strand it claimed after a returned/failed turn.
            // On goal auto-drive shifts, bumping `updated_at` past `closed_at` for non-cancelled
            // failed/timed-out releases enables bounded smart cross-model retries without waiting
            // for manual intervention.
            let release_updated_at = if input.state == HandoutState::Finished
                && shift_id.starts_with(GOAL_AUTO_DRIVE_SHIFT_PREFIX)
                && input.note.as_deref() != Some("the turn was cancelled")
            {
                bump_past_closed_handouts(&tx, &item_id, now.clone())?
            } else {
                now.clone()
            };
            let sql = format!(
                "UPDATE work_items
                 SET status = CASE WHEN external_readonly = 1 THEN status ELSE 'ready' END,
                     assignee_id = NULL, claimed_at = NULL, lease_expires_at = NULL,
                     lease_note = NULL, claim_scope = NULL, claim_session = NULL, updated_at = ?1
                 WHERE id = ?3 AND assignee_id = ?4 COLLATE NOCASE
                   AND (status = 'in_progress' OR (external_readonly = 1 AND status = 'ready'))
                   AND pr_number IS NULL
                   AND NOT {HAS_OPEN_PR_TASK_REF_SQL}
                   AND NOT EXISTS (SELECT 1 FROM work_items WHERE parent_id = ?3
                                   AND status NOT IN ('merged', 'closed'))"
            );
            let changed = tx
                .execute(
                    &sql,
                    params![
                        release_updated_at,
                        AC_OPEN_ON_MERGE_EXTERNAL_REF_PREFIX,
                        item_id,
                        agent_id
                    ],
                )
                .map_err(|err| map_sqlite_err("release handed out work item", &err))?;
            if changed > 0 {
                released = fetch_item_by_id(&tx, &item_id)?;
            }
        } else if input.state == HandoutState::Finished
            && (shift_id.starts_with(MILESTONE_AUTO_DRIVE_SHIFT_PREFIX)
                || shift_id.starts_with(GOAL_AUTO_DRIVE_SHIFT_PREFIX))
            && let Some(item) = fetch_item_by_id(&tx, &item_id)?
            && item.status == ItemStatus::Ready
            && item.pr_number.is_none()
            && item.assignee_id.as_deref().is_none_or(|a| {
                a.trim().is_empty()
                    || item
                        .lease_expires_at
                        .as_deref()
                        .is_some_and(|exp| is_expired(exp, now_ts).unwrap_or(false))
            })
            && now.as_str() >= item.updated_at.as_str()
        {
            // When an agent cleanly released an auto-drive task back to Ready during its turn,
            // or an operator moved an unassigned task back to Ready before settle ran, keep
            // `closed_at` strictly before `item.updated_at` so auto-drive can pick it up again
            // (still bounded by `MAX_AUTO_DRIVE_FINISHED_ATTEMPTS`).
            let before_update = parse_timestamp(&item.updated_at)?
                .checked_sub(SignedDuration::from_millis(1))
                .map_err(|err| BridgeError::InvalidInput(format!("timestamp overflow: {err}")))?;
            tx.execute(
                "UPDATE work_queue_handouts SET closed_at = ?1 WHERE id = ?2",
                params![format_timestamp(before_update), input.id],
            )
            .map_err(|err| map_sqlite_err("adjust settled auto-drive closed_at", &err))?;
        }
    }
    tx.commit()
        .map_err(|err| map_sqlite_err("commit close_work_queue_handout tx", &err))?;
    Ok(released)
}
