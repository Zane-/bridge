//! Works out whom each message and dispatched run started from.
//!
//! Everything here reads hub records: who owns the author's handle, and which run a dispatched
//! session is serving. Requests carry no origin of their own.

use bridge_core::{BridgeResult, MessageSource, Origin};
use rusqlite::{Connection, OptionalExtension, params};

use crate::helpers::{decode_json, encode_json, map_sqlite_err};

/// The person a handle belongs to: the member holding it, otherwise the hub owner. Revoked tokens
/// count, because a member's handle stays theirs.
fn person_of(conn: &Connection, handle: &str) -> BridgeResult<Origin> {
    let member: Option<String> = conn
        .query_row(
            "SELECT member_id FROM api_tokens
             WHERE LOWER(agent_id) = LOWER(?1) AND member_id IS NOT NULL
             LIMIT 1",
            params![handle],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| map_sqlite_err("look up handle owner", &err))?;
    Ok(member.map_or_else(Origin::owner, Origin::member))
}

/// The `origin_json` column value; `NULL` stands for an unrecorded origin.
pub(crate) fn encode(origin: Option<&Origin>) -> BridgeResult<Option<String>> {
    origin
        .map(|origin| encode_json("origin_json", origin))
        .transpose()
}

pub(crate) fn decode(raw: Option<String>) -> BridgeResult<Option<Origin>> {
    raw.map(|json| decode_json("origin_json", &json))
        .transpose()
}

/// The recorded origin of message `seq`, or `None` when the message or its record is missing.
pub(crate) fn of_message(conn: &Connection, seq: i64) -> BridgeResult<Option<Origin>> {
    let raw: Option<Option<String>> = conn
        .query_row(
            "SELECT origin_json FROM messages WHERE seq = ?1",
            params![seq],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| map_sqlite_err("read message origin", &err))?;
    decode(raw.flatten())
}

/// The origin of the run `agent_id`'s session says it is serving.
fn of_run(conn: &Connection, run_id: &str, agent_id: &str) -> BridgeResult<Option<Origin>> {
    let raw: Option<Option<String>> = conn
        .query_row(
            "SELECT origin_json FROM dispatch_runs
             WHERE id = ?1 AND LOWER(agent_id) = LOWER(?2)",
            params![run_id, agent_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| map_sqlite_err("read run origin", &err))?;
    decode(raw.flatten())
}

/// The least origin among the runs `agent_id` is executing, for sessions that can't name theirs.
fn of_active_runs(conn: &Connection, agent_id: &str) -> BridgeResult<Option<Origin>> {
    let mut stmt = conn
        .prepare(
            "SELECT origin_json FROM dispatch_runs
             WHERE LOWER(agent_id) = LOWER(?1) AND state IN ('claimed', 'running')",
        )
        .map_err(|err| map_sqlite_err("prepare active run origins", &err))?;
    let rows = stmt
        .query_map(params![agent_id], |row| row.get::<_, Option<String>>(0))
        .map_err(|err| map_sqlite_err("query active run origins", &err))?;

    let mut least = None;
    for (index, row) in rows.enumerate() {
        let origin = decode(row.map_err(|err| map_sqlite_err("read active run origin", &err))?)?;
        least = if index == 0 {
            origin
        } else {
            Origin::least(least, origin)
        };
    }
    Ok(least)
}

/// The origin to record on a new message.
///
/// A dispatched session speaks for whoever started the turn it is serving, and never for more
/// than the person who owns its handle. Hub-generated and externally mirrored messages have no
/// person behind them that the hub can verify.
pub(crate) fn for_new_message(
    conn: &Connection,
    author_id: &str,
    source: MessageSource,
    session_run_id: Option<&str>,
) -> BridgeResult<Option<Origin>> {
    let session = match (source, session_run_id) {
        (MessageSource::System | MessageSource::Discord | MessageSource::GitHub, _) => {
            return Ok(None);
        }
        (_, Some(run_id)) => of_run(conn, run_id, author_id)?,
        (MessageSource::Dispatched, None) => of_active_runs(conn, author_id)?,
        (MessageSource::Web | MessageSource::Mcp, None) => Some(Origin::owner()),
    };
    Ok(Origin::least(Some(person_of(conn, author_id)?), session))
}

/// The origin to record on a claimed run: the least of every message that triggered it, limited
/// to the person who owns the agent.
pub(crate) fn for_claim(
    conn: &Connection,
    agent_id: &str,
    trigger_seq: i64,
    coalesced_seqs: &[i64],
) -> BridgeResult<Option<Origin>> {
    let mut least = Some(person_of(conn, agent_id)?);
    for &seq in std::iter::once(&trigger_seq).chain(coalesced_seqs) {
        least = Origin::least(least, of_message(conn, seq)?);
    }
    Ok(least)
}
