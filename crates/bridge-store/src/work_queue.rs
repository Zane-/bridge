//! Work queue storage: the shift, and the tasks handed out in it.
//!
//! A handout claims the task and posts the message that starts the agent's turn in one transaction,
//! so nobody else can take the task in between.

use bridge_core::{
    AgentRole, BridgeError, BridgeResult, CloseHandout, HandOutTask, HandoutState, ItemKind,
    ItemStatus, MessageSource, PostMessage, SYSTEM_AUTHOR_ID, WORK_QUEUE_EXTERNAL_REF_PREFIX,
    WorkItem, WorkQueueHandout, WorkQueueShift, format_timestamp, is_expired, now_utc,
    rfc3339_after_secs_from,
};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use uuid::Uuid;

use crate::delegation::has_members;
use crate::dispatch::get_dispatch_control;
use crate::helpers::{map_sqlite_err, parse_stored_enum, require_non_empty};
use crate::items::fetch_item_by_id;
use crate::messages::{PostedMessageOutcome, insert_message_in_tx};
use crate::wakeups::{all_blockers_resolved, defang_mentions, resolves_blockers};

/// A task whose turn never happened is offered again this many times in a shift.
const MAX_RETURNS: i64 = 2;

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

pub(crate) fn get_shift(conn: &Connection) -> BridgeResult<Option<WorkQueueShift>> {
    conn.query_row(
        "SELECT shift_id, stop_at, started_at, started_by FROM work_queue_shift WHERE id = 1",
        [],
        |row| {
            Ok(WorkQueueShift {
                id: row.get(0)?,
                stop_at: row.get(1)?,
                started_at: row.get(2)?,
                started_by: row.get(3)?,
            })
        },
    )
    .optional()
    .map_err(|err| map_sqlite_err("query work_queue_shift", &err))
}

pub(crate) fn start_shift(
    conn: &mut Connection,
    stop_at: &str,
    started_by: &str,
) -> BridgeResult<WorkQueueShift> {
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
    let shift = match get_shift(&tx)?.filter(|shift| shift.is_active(&now)) {
        Some(running) => WorkQueueShift { stop_at, ..running },
        None => WorkQueueShift {
            id: Uuid::new_v4().to_string(),
            stop_at,
            started_at: now,
            started_by: actor,
        },
    };
    tx.execute(
        "INSERT OR REPLACE INTO work_queue_shift (id, shift_id, stop_at, started_at, started_by)
         VALUES (1, ?1, ?2, ?3, ?4)",
        params![shift.id, shift.stop_at, shift.started_at, shift.started_by],
    )
    .map_err(|err| map_sqlite_err("save work_queue_shift", &err))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit start_work_queue_shift tx", &err))?;
    Ok(shift)
}

pub(crate) fn stop_shift(conn: &Connection) -> BridgeResult<()> {
    conn.execute("DELETE FROM work_queue_shift", [])
        .map_err(|err| map_sqlite_err("delete work_queue_shift", &err))?;
    Ok(())
}

pub(crate) fn list_handouts(
    conn: &Connection,
    shift_id: Option<&str>,
) -> BridgeResult<Vec<WorkQueueHandout>> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {HANDOUT_COLUMNS} FROM work_queue_handouts
             WHERE shift_id = ?1 OR state = 'open'
             ORDER BY created_at ASC, rowid ASC"
        ))
        .map_err(|err| map_sqlite_err("prepare list_work_queue_handouts", &err))?;
    let rows: Vec<(WorkQueueHandout, String)> = stmt
        .query_map(params![shift_id], row_to_handout)
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("list work_queue_handouts", &err))?;
    rows.into_iter()
        .map(|(mut handout, state)| {
            handout.state = parse_stored_enum("work_queue_handouts.state", &state)?;
            Ok(handout)
        })
        .collect()
}

/// Whether the task is one an agent can be handed right now.
fn is_free_to_take(conn: &Connection, item: &WorkItem) -> BridgeResult<bool> {
    if item.status != ItemStatus::Ready
        || item.pr_number.is_some()
        || !matches!(item.kind, ItemKind::Task | ItemKind::Bug)
    {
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

/// Whether the shift has already offered this task as often as it may.
fn already_offered(conn: &Connection, shift_id: &str, item_id: &str) -> BridgeResult<bool> {
    conn.query_row(
        "SELECT COUNT(*) FILTER (WHERE state != 'returned') > 0
             OR COUNT(*) FILTER (WHERE state = 'returned') > ?3
         FROM work_queue_handouts WHERE shift_id = ?1 AND item_id = ?2",
        params![shift_id, item_id, MAX_RETURNS],
        |row| row.get(0),
    )
    .map_err(|err| map_sqlite_err("count work_queue_handouts", &err))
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

    // Checked again here: since planning, the owner may have stopped the shift or paused
    // dispatch, or a member may have joined.
    let Some(shift) = get_shift(&tx)?.filter(|s| s.id == input.shift_id && s.is_active(&now_str))
    else {
        return Ok(None);
    };
    if get_dispatch_control(&tx)?.paused || has_members(&tx)? {
        return Ok(None);
    }
    let Some(mut item) = fetch_item_by_id(&tx, &input.item_id)? else {
        return Ok(None);
    };
    if !is_free_to_take(&tx, &item)? || already_offered(&tx, &shift.id, &item.id)? {
        return Ok(None);
    }

    // A mirrored item's status is the task file's, as for a claim. The lease alone holds it, so
    // releasing it or letting it run out leaves the task free again.
    if !item.external_readonly {
        item.status = ItemStatus::InProgress;
    }
    item.assignee_id = Some(agent.clone());
    item.claimed_at = Some(now_str.clone());
    item.lease_expires_at = Some(rfc3339_after_secs_from(now, input.lease_secs)?);
    item.lease_note = Some("Handed out by the work queue".to_string());
    item.updated_at.clone_from(&now_str);
    tx.execute(
        "UPDATE work_items
         SET status = ?1, assignee_id = ?2, claimed_at = ?3, lease_expires_at = ?4,
             lease_note = ?5, updated_at = ?3
         WHERE id = ?6",
        params![
            item.status.as_str(),
            item.assignee_id,
            item.claimed_at,
            item.lease_expires_at,
            item.lease_note,
            item.id,
        ],
    )
    .map_err(|err| map_sqlite_err("claim handed out work item", &err))?;

    let id = Uuid::new_v4().to_string();
    let message = insert_message_in_tx(
        &tx,
        PostMessage {
            project_slug: item.project_slug.clone(),
            channel: format!("item:{}", item.id),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge".to_string()),
            author_role: Some(AgentRole::Agent),
            body: handout_body(&agent, &item, &shift.stop_at),
            mentions: vec![agent.clone()],
            source: MessageSource::System,
            external_ref: Some(format!("{WORK_QUEUE_EXTERNAL_REF_PREFIX}{id}")),
        },
    )?;
    let handout = WorkQueueHandout {
        id,
        shift_id: shift.id,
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
    tx.commit()
        .map_err(|err| map_sqlite_err("commit hand_out_task tx", &err))?;
    Ok(Some(HandOutOutcome {
        handout,
        item,
        message,
    }))
}

/// Ends an open handout, returning the task when its claim was released.
pub(crate) fn close_handout(
    conn: &mut Connection,
    input: &CloseHandout,
) -> BridgeResult<Option<WorkItem>> {
    let now = format_timestamp(now_utc());
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin close_work_queue_handout tx", &err))?;
    let held: Option<(String, String)> = tx
        .query_row(
            "UPDATE work_queue_handouts SET state = ?1, note = ?2, closed_at = ?3
             WHERE id = ?4 AND state = 'open'
             RETURNING item_id, agent_id",
            params![input.state.as_str(), input.note, now, input.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|err| map_sqlite_err("close work_queue_handout", &err))?;
    let mut released = None;
    if let Some((item_id, agent_id)) = held
        && input.release
    {
        // A task with a PR, its own or a subtask's or one that names it, has work to keep.
        let changed = tx
            .execute(
                "UPDATE work_items
                 SET status = CASE WHEN external_readonly = 1 THEN status ELSE 'ready' END,
                     assignee_id = NULL, claimed_at = NULL, lease_expires_at = NULL,
                     lease_note = NULL, updated_at = ?1
                 WHERE id = ?2 AND assignee_id = ?3 COLLATE NOCASE
                   AND (status = 'in_progress' OR (external_readonly = 1 AND status = 'ready'))
                   AND pr_number IS NULL
                   AND NOT EXISTS (SELECT 1 FROM pr_task_refs WHERE item_id = ?2)
                   AND NOT EXISTS (SELECT 1 FROM work_items WHERE parent_id = ?2
                                   AND status NOT IN ('merged', 'closed'))",
                params![now, item_id, agent_id],
            )
            .map_err(|err| map_sqlite_err("release handed out work item", &err))?;
        if changed > 0 {
            released = fetch_item_by_id(&tx, &item_id)?;
        }
    }
    tx.commit()
        .map_err(|err| map_sqlite_err("commit close_work_queue_handout tx", &err))?;
    Ok(released)
}
