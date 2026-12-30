//! Voice calls and who is in them.

use bridge_core::{
    BridgeError, BridgeResult, Call, CallParticipant, MAX_CALL_TITLE_CHARS, ParticipantKind,
    now_rfc3339,
};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use uuid::Uuid;

use crate::helpers::{map_sqlite_err, require_non_empty};

const CALL_COLUMNS: &str = "id, project_slug, title, started_by, started_at, ended_at, ended_by";

fn row_to_call(row: &Row<'_>) -> rusqlite::Result<Call> {
    Ok(Call {
        id: row.get(0)?,
        project_slug: row.get(1)?,
        title: row.get(2)?,
        started_by: row.get(3)?,
        started_at: row.get(4)?,
        ended_at: row.get(5)?,
        ended_by: row.get(6)?,
        participants: Vec::new(),
        health: None,
    })
}

fn participants(conn: &Connection, call_id: &str) -> BridgeResult<Vec<CallParticipant>> {
    let mut stmt = conn
        .prepare(
            "SELECT agent_id, kind, joined_at, left_at FROM call_participants \
             WHERE call_id = ?1 ORDER BY joined_at, agent_id",
        )
        .map_err(|err| map_sqlite_err("prepare call participants", &err))?;
    stmt.query_map(params![call_id], |row| {
        let kind: String = row.get(1)?;
        Ok(CallParticipant {
            handle: row.get(0)?,
            kind: if kind == ParticipantKind::Agent.as_str() {
                ParticipantKind::Agent
            } else {
                ParticipantKind::Human
            },
            joined_at: row.get(2)?,
            left_at: row.get(3)?,
        })
    })
    .and_then(Iterator::collect)
    .map_err(|err| map_sqlite_err("read call participants", &err))
}

pub(crate) fn get_call(conn: &Connection, id: &str) -> BridgeResult<Option<Call>> {
    let call = conn
        .query_row(
            &format!("SELECT {CALL_COLUMNS} FROM calls WHERE id = ?1"),
            params![id],
            row_to_call,
        )
        .optional()
        .map_err(|err| map_sqlite_err("read call", &err))?;
    call.map(|mut call| {
        call.participants = participants(conn, &call.id)?;
        Ok(call)
    })
    .transpose()
}

pub(crate) fn require_call(conn: &Connection, id: &str) -> BridgeResult<Call> {
    get_call(conn, id)?.ok_or_else(|| BridgeError::NotFound(format!("call '{id}'")))
}

pub(crate) fn require_active_call(conn: &Connection, id: &str) -> BridgeResult<Call> {
    let call = require_call(conn, id)?;
    if call.is_active() {
        Ok(call)
    } else {
        Err(BridgeError::Conflict("this call has ended".to_string()))
    }
}

/// Calls newest first, for one project or for all of them.
pub(crate) fn list_calls(
    conn: &Connection,
    project_slug: Option<&str>,
    active_only: bool,
    limit: u32,
) -> BridgeResult<Vec<Call>> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {CALL_COLUMNS} FROM calls \
             WHERE (?1 IS NULL OR project_slug = ?1) AND (?2 = 0 OR ended_at IS NULL) \
             ORDER BY started_at DESC, id LIMIT ?3"
        ))
        .map_err(|err| map_sqlite_err("prepare call list", &err))?;
    let mut calls: Vec<Call> = stmt
        .query_map(params![project_slug, active_only, limit], row_to_call)
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("list calls", &err))?;
    for call in &mut calls {
        call.participants = participants(conn, &call.id)?;
    }
    Ok(calls)
}

/// Starts a call, or returns the project's running one. The flag says whether it is new.
pub(crate) fn start_call(
    conn: &mut Connection,
    project_slug: &str,
    title: &str,
    started_by: &str,
) -> BridgeResult<(Call, bool)> {
    let started_by = require_non_empty("started_by", started_by)?;
    let title = title.trim();
    if title.chars().count() > MAX_CALL_TITLE_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "call title exceeds {MAX_CALL_TITLE_CHARS} characters"
        )));
    }
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin call start", &err))?;
    let known: bool = tx
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM projects WHERE slug = ?1)",
            params![project_slug],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("check call project", &err))?;
    if !known {
        return Err(BridgeError::NotFound(format!("project '{project_slug}'")));
    }
    if let Some(call) = list_calls(&tx, Some(project_slug), true, 1)?.pop() {
        return Ok((call, false));
    }
    let id = Uuid::new_v4().to_string();
    tx.execute(
        "INSERT INTO calls (id, project_slug, title, started_by, started_at) \
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![id, project_slug, title, started_by, now_rfc3339()],
    )
    .map_err(|err| map_sqlite_err("insert call", &err))?;
    let call = require_call(&tx, &id)?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit call start", &err))?;
    Ok((call, true))
}

/// Puts someone in a running call, again if they had left.
pub(crate) fn join_call(
    conn: &mut Connection,
    id: &str,
    handle: &str,
    kind: ParticipantKind,
) -> BridgeResult<Call> {
    let handle = require_non_empty("handle", handle)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin call join", &err))?;
    require_active_call(&tx, id)?;
    tx.execute(
        "INSERT INTO call_participants (call_id, agent_id, kind, joined_at) \
         VALUES (?1, ?2, ?3, ?4) \
         ON CONFLICT (call_id, kind, agent_id) \
         DO UPDATE SET joined_at = excluded.joined_at, left_at = NULL",
        params![id, handle, kind.as_str(), now_rfc3339()],
    )
    .map_err(|err| map_sqlite_err("join call", &err))?;
    let call = require_call(&tx, id)?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit call join", &err))?;
    Ok(call)
}

fn finish(conn: &Connection, id: &str, ended_by: &str, now: &str) -> BridgeResult<()> {
    conn.execute(
        "UPDATE call_participants SET left_at = ?2 WHERE call_id = ?1 AND left_at IS NULL",
        params![id, now],
    )
    .map_err(|err| map_sqlite_err("empty ended call", &err))?;
    conn.execute(
        "UPDATE calls SET ended_at = ?2, ended_by = ?3 WHERE id = ?1 AND ended_at IS NULL",
        params![id, now, ended_by],
    )
    .map_err(|err| map_sqlite_err("end call", &err))?;
    Ok(())
}

/// Takes someone out of a call. The call ends when its last person leaves. Leaving a call one is
/// not in, or one that has ended, changes nothing and returns `false`.
pub(crate) fn leave_call(
    conn: &mut Connection,
    id: &str,
    handle: &str,
    kind: ParticipantKind,
) -> BridgeResult<(Call, bool)> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin call leave", &err))?;
    let call = require_call(&tx, id)?;
    if !call.is_active() || !call.has_present(handle, kind) {
        return Ok((call, false));
    }
    let now = now_rfc3339();
    tx.execute(
        "UPDATE call_participants SET left_at = ?4 \
         WHERE call_id = ?1 AND agent_id = ?2 AND kind = ?3",
        params![id, handle, kind.as_str(), now],
    )
    .map_err(|err| map_sqlite_err("leave call", &err))?;
    if kind == ParticipantKind::Human {
        let people: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM call_participants \
                 WHERE call_id = ?1 AND kind = 'human' AND left_at IS NULL",
                params![id],
                |row| row.get(0),
            )
            .map_err(|err| map_sqlite_err("count people in call", &err))?;
        if people == 0 {
            finish(&tx, id, handle, &now)?;
        }
    }
    let call = require_call(&tx, id)?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit call leave", &err))?;
    Ok((call, true))
}

/// Ends a running call. Ending an ended call changes nothing and returns `false`.
pub(crate) fn end_call(
    conn: &mut Connection,
    id: &str,
    ended_by: &str,
) -> BridgeResult<(Call, bool)> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin call end", &err))?;
    let call = require_call(&tx, id)?;
    if !call.is_active() {
        return Ok((call, false));
    }
    finish(&tx, id, ended_by, &now_rfc3339())?;
    let call = require_call(&tx, id)?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit call end", &err))?;
    Ok((call, true))
}
