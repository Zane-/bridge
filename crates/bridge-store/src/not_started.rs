//! Why agents have not started on the messages that name them (see
//! [`bridge_core::NotStartedReason`]).

use std::collections::{BTreeMap, BTreeSet};

use bridge_core::{
    BridgeResult, ClaimDispatch, Message, NotStarted, NotStartedReason, ReportNotStarted,
    SENDTO_EXTERNAL_REF_PREFIX, format_timestamp, now_rfc3339,
};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params, params_from_iter};

use crate::helpers::{decode_json, map_sqlite_err, require_non_empty};
use crate::messages::fetch_messages;

/// Records or clears why `input.agent_id` has not started on some messages. Returns the messages
/// that now read differently.
pub(crate) fn report(
    conn: &mut Connection,
    input: &ReportNotStarted,
) -> BridgeResult<Vec<Message>> {
    let agent_id = require_non_empty("agent_id", &input.agent_id)?;
    let project = require_non_empty("project_slug", &input.project_slug)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin report not started tx", &err))?;
    let mut changed = BTreeSet::new();
    for seq in input.seqs.iter().copied().collect::<BTreeSet<i64>>() {
        let Some(shown_on) = shown_on(&tx, project, seq)? else {
            continue;
        };
        let rows = match input.reason {
            None => delete(&tx, agent_id, seq)?,
            // A report can be overtaken by the claim that starts the agent.
            Some(_) if has_run(&tx, agent_id, seq)? => 0,
            Some(reason) => tx
                .execute(
                    "INSERT INTO messages_not_started (message_seq, agent_id, shown_on, reason, until, since)
                     VALUES (?1, LOWER(?2), ?3, ?4, ?5, ?6)
                     ON CONFLICT (message_seq, agent_id) DO UPDATE
                     SET reason = excluded.reason, until = excluded.until, since = excluded.since
                     WHERE reason != excluded.reason OR until IS NOT excluded.until",
                    params![seq, agent_id, shown_on, reason.as_str(), input.until.map(format_timestamp), now_rfc3339()],
                )
                .map_err(|err| map_sqlite_err("record not started", &err))?,
        };
        if rows > 0 {
            changed.insert(shown_on);
        }
    }
    let messages = fetch_messages(&tx, &changed.into_iter().collect::<Vec<_>>())?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit report not started tx", &err))?;
    Ok(messages)
}

/// Clears the reasons on every message that `claim` covers: those it names, and those already on
/// record for its run, which the dispatcher doesn't name when it takes up a turn that was cut off.
pub(crate) fn clear_batch(
    conn: &mut Connection,
    claim: ClaimDispatch,
) -> BridgeResult<Vec<Message>> {
    let recorded: Option<Option<String>> = conn
        .query_row(
            "SELECT coalesced_seqs_json FROM dispatch_runs
             WHERE agent_id = ?1 AND trigger_seq = ?2 AND trigger_seq > 0",
            params![claim.agent_id.trim(), claim.trigger_seq],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| map_sqlite_err("find a claimed batch", &err))?;
    let mut seqs: Vec<i64> = match recorded.flatten() {
        Some(raw) => decode_json("dispatch_runs.coalesced_seqs", &raw)?,
        None => Vec::new(),
    };
    seqs.extend(claim.coalesced_seqs);
    seqs.push(claim.trigger_seq);
    report(
        conn,
        &ReportNotStarted {
            agent_id: claim.agent_id,
            project_slug: claim.project_slug,
            seqs,
            reason: None,
            until: None,
        },
    )
}

/// The message people see `seq` as, if it is in `project`. Sending a message on to an agent posts
/// a hidden copy, `sendto:<seq>:…`, and that copy is what the agent starts on.
fn shown_on(conn: &Connection, project: &str, seq: i64) -> BridgeResult<Option<i64>> {
    let found: Option<Option<String>> = conn
        .query_row(
            "SELECT external_ref FROM messages WHERE seq = ?1 AND project_slug = ?2",
            params![seq, project],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| map_sqlite_err("find message not started on", &err))?;
    Ok(found.map(|external_ref| {
        external_ref
            .as_deref()
            .and_then(|r| r.strip_prefix(SENDTO_EXTERNAL_REF_PREFIX))
            .and_then(|r| r.split(':').next())
            .and_then(|original| original.parse().ok())
            .unwrap_or(seq)
    }))
}

/// Whether `seq` is part of a turn that ran or is running. A turn that a restart cut off may be
/// waiting to run again.
fn has_run(conn: &Connection, agent_id: &str, seq: i64) -> BridgeResult<bool> {
    conn.query_row(
        // A turn is filed under the newest message in its batch.
        "SELECT EXISTS(
             SELECT 1 FROM dispatch_runs r
             WHERE r.agent_id = ?1 AND r.trigger_seq > 0 AND r.trigger_seq >= ?2
               AND r.state != 'retired'
               AND (r.trigger_seq = ?2 OR EXISTS(
                   SELECT 1 FROM json_each(COALESCE(r.coalesced_seqs_json, '[]')) c
                   WHERE c.value = ?2))
         )",
        params![agent_id, seq],
        |row| row.get(0),
    )
    .map_err(|err| map_sqlite_err("check whether a message has a run", &err))
}

fn delete(conn: &Connection, agent_id: &str, seq: i64) -> BridgeResult<usize> {
    conn.execute(
        "DELETE FROM messages_not_started WHERE message_seq = ?1 AND agent_id = LOWER(?2)",
        params![seq, agent_id],
    )
    .map_err(|err| map_sqlite_err("clear not started", &err))
}

/// Messages that show why `agent_id` had not started on another one, sent on to it, among `acked`.
/// They stop showing it once it acknowledges that one.
pub(crate) fn shown_elsewhere(
    conn: &Connection,
    agent_id: &str,
    acked: &[i64],
) -> BridgeResult<Vec<Message>> {
    let mut stmt = conn
        .prepare(
            "SELECT shown_on FROM messages_not_started
             WHERE message_seq = ?1 AND agent_id = LOWER(?2) AND shown_on != message_seq",
        )
        .map_err(|err| map_sqlite_err("prepare find sent-on messages", &err))?;
    let mut found = BTreeSet::new();
    for seq in acked {
        let shown_on: Option<i64> = stmt
            .query_row(params![seq, agent_id], |row| row.get(0))
            .optional()
            .map_err(|err| map_sqlite_err("find sent-on message", &err))?;
        found.extend(shown_on);
    }
    fetch_messages(conn, &found.into_iter().collect::<Vec<_>>())
}

/// Populates `not_started` on every message in `messages`. An agent that has acknowledged a
/// message has it, so nothing needs explaining.
pub(crate) fn attach(conn: &Connection, messages: &mut [Message]) -> BridgeResult<()> {
    if messages.is_empty() {
        return Ok(());
    }
    let placeholders = vec!["?"; messages.len()].join(", ");
    let values = messages.iter().map(|m| Value::Integer(m.seq));
    let mut stmt = conn
        .prepare(&format!(
            "SELECT n.shown_on, n.agent_id, n.reason, n.until, n.since FROM messages_not_started n
             WHERE n.shown_on IN ({placeholders})
               AND NOT EXISTS(
                   SELECT 1 FROM message_reads r
                   WHERE r.message_seq = n.message_seq AND LOWER(r.reader_id) = n.agent_id)
             ORDER BY n.message_seq ASC"
        ))
        .map_err(|err| map_sqlite_err("prepare attach not started", &err))?;
    let rows = stmt
        .query_map(params_from_iter(values), |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
            ))
        })
        .map_err(|err| map_sqlite_err("query attach not started", &err))?;
    // By message, then agent. If a message was sent on to the same agent, the last time counts.
    let mut found: BTreeMap<i64, BTreeMap<String, NotStarted>> = BTreeMap::new();
    for row in rows {
        let (seq, agent_id, reason, until, since) =
            row.map_err(|err| map_sqlite_err("decode not started row", &err))?;
        // A newer hub may have written a reason this one doesn't know.
        let Ok(known) = reason.parse::<NotStartedReason>() else {
            continue;
        };
        found.entry(seq).or_default().insert(
            agent_id.clone(),
            NotStarted {
                agent_id,
                reason,
                waiting: known.is_waiting(),
                until,
                since,
            },
        );
    }
    for msg in messages {
        if let Some(agents) = found.remove(&msg.seq) {
            msg.not_started = agents.into_values().collect();
        }
    }
    Ok(())
}
