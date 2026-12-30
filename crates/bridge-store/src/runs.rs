//! Run events: per-run event log, run queries, cancel requests, reply linking, and per-agent
//! aggregates for live streaming and replay.

use std::collections::BTreeMap;

use bridge_core::{
    AgentActivity, AgentRunStats, BridgeError, BridgeResult, DispatchRun, DispatchRunFilter,
    DispatchRunState, EVENTS_TRUNCATED_REASON, MAX_RUN_EVENT_BATCH, MAX_RUN_EVENTS, Message,
    RunEvent, RunEventData, RunEventInput, RunUsage, SessionCost, SteerMode, SuccessRate,
    TurnReason, TurnReasonStats, TurnTrigger, UsdCost, now_rfc3339, parse_timestamp,
};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params, params_from_iter};

use crate::dispatch::{RUN_COLUMNS, fetch_run_by_id, row_to_run};
use crate::helpers::{
    decode_json, encode_json, map_sqlite_err, parse_stored_enum, require_non_empty, usize_to_i64,
};

const ACTIVE_STATES_SQL: &str = "('queued', 'claimed', 'running')";
const DEFAULT_RUN_LIMIT: usize = 50;
const MAX_RUN_LIMIT: usize = 200;
const MAX_EVENT_PAGE: usize = 1000;

/// Milliseconds between two RFC 3339 timestamps (`None` when either fails to parse).
pub(crate) fn duration_ms(started_at: &str, finished_at: &str) -> Option<i64> {
    let start = parse_timestamp(started_at).ok()?;
    let end = parse_timestamp(finished_at).ok()?;
    Some((end.as_millisecond() - start.as_millisecond()).max(0))
}

fn normalize_ts(ts: Option<&str>, fallback: &str) -> String {
    ts.map(str::trim)
        .filter(|t| parse_timestamp(t).is_ok())
        .map_or_else(|| fallback.to_string(), ToString::to_string)
}

/// Appends sanitized events inside an open transaction.
///
/// * `internal == false` (dispatcher ingest): finished runs are rejected with `Conflict`, and the
///   only lifecycle change accepted is `claimed → running`; terminal states must come through
///   `complete_dispatch_run`.
/// * `internal == true` (completion / steer bookkeeping): events are recorded without state checks.
///
/// `usage` events overwrite the run's running totals. Past [`MAX_RUN_EVENTS`] a single
/// `events_truncated` marker is stored and later events are dropped.
pub(crate) fn append_events_tx(
    conn: &Connection,
    run_id: &str,
    inputs: Vec<RunEventInput>,
    internal: bool,
) -> BridgeResult<Vec<RunEvent>> {
    let run = fetch_run_by_id(conn, run_id)?
        .ok_or_else(|| BridgeError::NotFound(format!("dispatch run '{run_id}'")))?;
    if !internal && run.state.is_terminal() {
        return Err(BridgeError::Conflict(format!(
            "dispatch run '{run_id}' already finished ({})",
            run.state
        )));
    }

    let now = now_rfc3339();
    let mut state = run.state;
    let mut next_seq: i64 = conn
        .query_row(
            "SELECT COALESCE(MAX(seq), 0) FROM dispatch_run_events WHERE run_id = ?1",
            params![run_id],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("read max run event seq", &err))?;
    let mut truncated = next_seq >= MAX_RUN_EVENTS;
    let mut stored = Vec::new();

    for input in inputs {
        let Some(data) = input.data.sanitized() else {
            continue;
        };
        if !internal && let RunEventData::State { state: next, .. } = &data {
            if *next != DispatchRunState::Running {
                return Err(BridgeError::InvalidInput(format!(
                    "run events may only move a run to 'running' (got '{next}'); finish runs via complete"
                )));
            }
            if state == DispatchRunState::Running {
                continue;
            }
        }
        // Usage belongs on the run even when its event no longer fits in the log.
        let data = match data {
            RunEventData::Usage(usage) => {
                RunEventData::Usage(record_usage(conn, run_id, &run.runtime, usage)?)
            }
            other => other,
        };
        if truncated {
            continue;
        }
        let data = if next_seq + 1 >= MAX_RUN_EVENTS {
            truncated = true;
            RunEventData::State {
                state,
                reason: Some(EVENTS_TRUNCATED_REASON.to_string()),
            }
        } else {
            data
        };
        next_seq += 1;
        let event = RunEvent {
            run_id: run_id.to_string(),
            seq: next_seq,
            ts: normalize_ts(input.ts.as_deref(), &now),
            data,
        };
        conn.execute(
            "INSERT INTO dispatch_run_events (run_id, seq, ts, kind, data_json)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                event.run_id,
                event.seq,
                event.ts,
                event.data.kind(),
                encode_json("dispatch_run_events.data", &event.data)?,
            ],
        )
        .map_err(|err| map_sqlite_err("insert dispatch_run_event", &err))?;

        if apply_event_effects(conn, run_id, &event.data, internal)? {
            state = DispatchRunState::Running;
        }
        stored.push(event);
    }

    if !stored.is_empty() {
        conn.execute(
            "UPDATE dispatch_runs SET event_count = ?1, last_event_at = ?2 WHERE id = ?3",
            params![next_seq, now, run_id],
        )
        .map_err(|err| map_sqlite_err("update dispatch_run event_count", &err))?;
    }
    Ok(stored)
}

/// Works out what one turn cost when the CLI reported its session's running total, and returns
/// the total separately so the next turn can subtract it.
///
/// The figure is the difference from the previous run on the same route. When that run recorded no
/// total (it failed, timed out, was lost, or predates totals) the difference could include spend
/// that isn't this turn's, so the cost stays unknown (`None`) instead.
fn split_turn_cost(
    conn: &Connection,
    run_id: &str,
    runtime: &str,
    mut usage: RunUsage,
) -> BridgeResult<(RunUsage, Option<SessionCost>)> {
    if runtime.eq_ignore_ascii_case("claude") && !usage.cost_is_per_turn {
        usage.cost_usd = None;
    }
    let Some(session) = usage.session_cost.take() else {
        return Ok((usage, None));
    };
    if usage.cost_usd.is_none() {
        let previous: Option<PreviousTotal> = conn
            .query_row(
                "SELECT prev.cost_session_id, prev.session_cost_micros, prev.finished_at,
                        cur.started_at
                 FROM dispatch_runs AS cur
                 JOIN dispatch_runs AS prev
                   ON prev.route_id = cur.route_id AND prev.rowid < cur.rowid
                 WHERE cur.id = ?1
                 ORDER BY prev.rowid DESC
                 LIMIT 1",
                params![run_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()
            .map_err(|err| map_sqlite_err("read previous session cost", &err))?;
        let before = match previous {
            // A retired run that finished late may have spent money while this one was running.
            Some((_, _, finished, started)) if !ended_before(finished.as_deref(), &started) => None,
            Some((Some(id), Some(before), ..)) if id == session.session_id => Some(before),
            // Dispatched sessions belong to one route, so with no earlier run, or an earlier run
            // on another session, this one began within this run (a retry resuming itself).
            None | Some((Some(_), ..)) => Some(0),
            Some((None, ..)) => None,
        };
        usage.cost_usd = before
            .map(|before| session.total_usd.0.saturating_sub(before))
            .filter(|spent| *spent > 0)
            .map(UsdCost);
        usage.cost_is_per_turn = usage.cost_usd.is_some();
    }
    Ok((usage, Some(session)))
}

/// The previous run's `cost_session_id`, `session_cost_micros` and `finished_at`, and this run's
/// `started_at`.
type PreviousTotal = (Option<String>, Option<i64>, Option<String>, String);

fn ended_before(finished_at: Option<&str>, started_at: &str) -> bool {
    let (Some(Ok(finished)), Ok(started)) = (
        finished_at.map(parse_timestamp),
        parse_timestamp(started_at),
    ) else {
        return false;
    };
    finished <= started
}

fn store_session_cost(conn: &Connection, run_id: &str, total: &SessionCost) -> BridgeResult<()> {
    conn.execute(
        "UPDATE dispatch_runs SET cost_session_id = ?1, session_cost_micros = ?2 WHERE id = ?3",
        params![total.session_id, total.total_usd.0, run_id],
    )
    .map_err(|err| map_sqlite_err("store session cost", &err))?;
    Ok(())
}

/// Writes a run's usage to its row and returns it as the event log should show it.
fn record_usage(
    conn: &Connection,
    run_id: &str,
    runtime: &str,
    usage: RunUsage,
) -> BridgeResult<RunUsage> {
    let (usage, session_cost) = split_turn_cost(conn, run_id, runtime, usage)?;
    if let Some(total) = session_cost {
        store_session_cost(conn, run_id, &total)?;
    }
    conn.execute(
        "UPDATE dispatch_runs
         SET input_tokens = COALESCE(?1, input_tokens),
             output_tokens = COALESCE(?2, output_tokens),
             cache_read_tokens = COALESCE(?3, cache_read_tokens),
             turn_cost_micros = COALESCE(?4, turn_cost_micros)
         WHERE id = ?5",
        params![
            usage.input_tokens,
            usage.output_tokens,
            usage.cache_read_tokens,
            usage.cost_usd.map(|c| c.0),
            run_id
        ],
    )
    .map_err(|err| map_sqlite_err("update dispatch_run usage", &err))?;
    Ok(usage)
}

/// Applies an event's side effects to the run row. Returns `true` when the run moved to
/// `running`.
fn apply_event_effects(
    conn: &Connection,
    run_id: &str,
    data: &RunEventData,
    internal: bool,
) -> BridgeResult<bool> {
    match data {
        RunEventData::State {
            state: DispatchRunState::Running,
            ..
        } if !internal => {
            conn.execute(
                "UPDATE dispatch_runs SET state = 'running' WHERE id = ?1 AND state = 'claimed'",
                params![run_id],
            )
            .map_err(|err| map_sqlite_err("mark dispatch_run running", &err))?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Records the final `usage` (when reported) and terminal `state` events for a completing run.
pub(crate) fn record_completion_events(
    conn: &Connection,
    run_id: &str,
    usage: Option<RunUsage>,
    state: DispatchRunState,
    reason: Option<String>,
) -> BridgeResult<Vec<RunEvent>> {
    let mut inputs = Vec::new();
    if let Some(usage) = usage {
        inputs.push(RunEventInput {
            ts: None,
            data: RunEventData::Usage(usage),
        });
    }
    inputs.push(RunEventInput {
        ts: None,
        data: RunEventData::State { state, reason },
    });
    append_events_tx(conn, run_id, inputs, true)
}

/// Notes on a run that was cut off that it is starting over, and why.
pub(crate) fn record_requeue_event(conn: &Connection, run_id: &str, why: &str) -> BridgeResult<()> {
    let event = RunEventInput {
        ts: None,
        data: RunEventData::State {
            state: DispatchRunState::Claimed,
            reason: Some(why.to_string()),
        },
    };
    append_events_tx(conn, run_id, vec![event], true).map(|_| ())
}

/// Dispatcher ingest: validates ownership and batch size, then appends atomically.
pub(crate) fn append_run_events(
    conn: &mut Connection,
    run_id: &str,
    inputs: Vec<RunEventInput>,
    expected_agent_id: Option<&str>,
    expected_worker_id: Option<&str>,
) -> BridgeResult<(DispatchRun, Vec<RunEvent>)> {
    let run_id = require_non_empty("run_id", run_id)?.to_string();
    if inputs.len() > MAX_RUN_EVENT_BATCH {
        return Err(BridgeError::InvalidInput(format!(
            "at most {MAX_RUN_EVENT_BATCH} events per batch"
        )));
    }
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin append_run_events tx", &err))?;
    let run = fetch_run_by_id(&tx, &run_id)?
        .ok_or_else(|| BridgeError::NotFound(format!("dispatch run '{run_id}'")))?;
    if let Some(expected) = expected_agent_id.map(str::trim).filter(|s| !s.is_empty())
        && !run.agent_id.eq_ignore_ascii_case(expected)
    {
        return Err(BridgeError::Forbidden);
    }
    crate::dispatch::require_worker(&run, expected_worker_id)?;
    let events = append_events_tx(&tx, &run_id, inputs, false)?;
    let run = fetch_run_by_id(&tx, &run_id)?
        .ok_or_else(|| BridgeError::Storage("dispatch_run disappeared".to_string()))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit append_run_events tx", &err))?;
    Ok((run, events))
}

pub(crate) fn record_run_steer(
    conn: &mut Connection,
    run_id: &str,
    author_id: &str,
    text: &str,
    mode: SteerMode,
) -> BridgeResult<(DispatchRun, Vec<RunEvent>)> {
    let run_id = require_non_empty("run_id", run_id)?.to_string();
    let author = require_non_empty("author_id", author_id)?.to_string();
    let text = require_non_empty("text", text)?.to_string();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin record_run_steer tx", &err))?;
    let events = append_events_tx(
        &tx,
        &run_id,
        vec![RunEventInput {
            ts: None,
            data: RunEventData::Steer {
                author_id: author,
                text,
                mode,
            },
        }],
        true,
    )?;
    let run = fetch_run_by_id(&tx, &run_id)?
        .ok_or_else(|| BridgeError::Storage("dispatch_run disappeared".to_string()))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit record_run_steer tx", &err))?;
    Ok((run, events))
}

pub(crate) fn list_run_events(
    conn: &Connection,
    run_id: &str,
    after_seq: i64,
    limit: usize,
) -> BridgeResult<(Vec<RunEvent>, bool)> {
    let page = limit.clamp(1, MAX_EVENT_PAGE);
    let mut stmt = conn
        .prepare(
            "SELECT run_id, seq, ts, data_json FROM dispatch_run_events
             WHERE run_id = ?1 AND seq > ?2 ORDER BY seq ASC LIMIT ?3",
        )
        .map_err(|err| map_sqlite_err("prepare list_run_events", &err))?;
    let rows = stmt
        .query_map(
            params![run_id, after_seq.max(0), usize_to_i64("limit", page + 1)?],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )
        .map_err(|err| map_sqlite_err("query list_run_events", &err))?;
    let mut out = Vec::new();
    for row in rows {
        let (run_id, seq, ts, data_json) =
            row.map_err(|err| map_sqlite_err("decode dispatch_run_event", &err))?;
        out.push(RunEvent {
            run_id,
            seq,
            ts,
            data: decode_json("dispatch_run_events.data", &data_json)?,
        });
    }
    let has_more = out.len() > page;
    out.truncate(page);
    Ok((out, has_more))
}

pub(crate) fn list_run_events_tail(
    conn: &Connection,
    run_id: &str,
    limit: usize,
) -> BridgeResult<(Vec<RunEvent>, bool)> {
    let page = limit.clamp(1, MAX_EVENT_PAGE);
    let mut stmt = conn
        .prepare(
            "SELECT run_id, seq, ts, data_json FROM dispatch_run_events
             WHERE run_id = ?1 ORDER BY seq DESC LIMIT ?2",
        )
        .map_err(|err| map_sqlite_err("prepare list_run_events_tail", &err))?;
    let rows = stmt
        .query_map(params![run_id, usize_to_i64("limit", page + 1)?], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .map_err(|err| map_sqlite_err("query list_run_events_tail", &err))?;
    let mut out = Vec::new();
    for row in rows {
        let (run_id, seq, ts, data_json) =
            row.map_err(|err| map_sqlite_err("decode dispatch_run_event", &err))?;
        out.push(RunEvent {
            run_id,
            seq,
            ts,
            data: decode_json("dispatch_run_events.data", &data_json)?,
        });
    }
    let has_earlier = out.len() > page;
    out.truncate(page);
    out.reverse();
    Ok((out, has_earlier))
}

pub(crate) fn query_dispatch_runs(
    conn: &Connection,
    filter: &DispatchRunFilter,
) -> BridgeResult<Vec<DispatchRun>> {
    let limit = filter
        .limit
        .unwrap_or(DEFAULT_RUN_LIMIT)
        .clamp(1, MAX_RUN_LIMIT);
    let mut sql = format!("SELECT {RUN_COLUMNS} FROM dispatch_runs WHERE 1 = 1");
    let mut values: Vec<Value> = Vec::new();
    let text = |s: &Option<String>| {
        s.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    };
    if let Some(project) = text(&filter.project_slug) {
        sql.push_str(" AND project_slug = ?");
        values.push(Value::Text(project));
    }
    if let Some(agent) = text(&filter.agent_id) {
        sql.push_str(" AND LOWER(agent_id) = LOWER(?)");
        values.push(Value::Text(agent));
    }
    if let Some(scope) = text(&filter.scope_key) {
        sql.push_str(" AND scope_key = ?");
        values.push(Value::Text(scope));
    }
    if let Some(state) = filter.state {
        sql.push_str(" AND state = ?");
        values.push(Value::Text(state.as_str().to_string()));
    }
    if filter.active_only {
        sql.push_str(" AND state IN ");
        sql.push_str(ACTIVE_STATES_SQL);
    }
    sql.push_str(" ORDER BY started_at DESC, id DESC LIMIT ?");
    values.push(Value::Integer(usize_to_i64("limit", limit)?));

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare query_dispatch_runs", &err))?;
    let rows = stmt
        .query_map(params_from_iter(values), |row| Ok(row_to_run(row)))
        .map_err(|err| map_sqlite_err("query query_dispatch_runs", &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("decode dispatch_run", &err))??);
    }
    Ok(out)
}

pub(crate) fn request_run_cancel(
    conn: &mut Connection,
    run_id: &str,
    requested_by: &str,
) -> BridgeResult<DispatchRun> {
    let run_id = require_non_empty("run_id", run_id)?.to_string();
    let actor = require_non_empty("requested_by", requested_by)?.to_string();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin request_run_cancel tx", &err))?;
    let run = fetch_run_by_id(&tx, &run_id)?
        .ok_or_else(|| BridgeError::NotFound(format!("dispatch run '{run_id}'")))?;
    if run.state.is_terminal() {
        return Err(BridgeError::Conflict(format!(
            "dispatch run '{run_id}' already finished ({})",
            run.state
        )));
    }
    if run.cancel_requested_at.is_none() {
        tx.execute(
            "UPDATE dispatch_runs SET cancel_requested_at = ?1, cancel_requested_by = ?2
             WHERE id = ?3",
            params![now_rfc3339(), actor, run_id],
        )
        .map_err(|err| map_sqlite_err("record run cancel request", &err))?;
    }
    let run = fetch_run_by_id(&tx, &run_id)?
        .ok_or_else(|| BridgeError::Storage("dispatch_run disappeared".to_string()))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit request_run_cancel tx", &err))?;
    Ok(run)
}

/// Links `message` to its author's newest unfinished run replying in the same channel, if that
/// run has no reply yet.
pub(crate) fn link_run_reply(
    conn: &Connection,
    message: &Message,
) -> BridgeResult<Option<DispatchRun>> {
    let sql = format!(
        "SELECT id FROM dispatch_runs
         WHERE LOWER(agent_id) = LOWER(?1) AND project_slug = ?2 AND reply_channel = ?3
           AND state IN {ACTIVE_STATES_SQL} AND reply_message_seq IS NULL
         ORDER BY started_at DESC LIMIT 1"
    );
    let run_id: Option<String> = conn
        .query_row(
            &sql,
            params![message.author_id, message.project_slug, message.channel],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| map_sqlite_err("find run for reply link", &err))?;
    let Some(run_id) = run_id else {
        return Ok(None);
    };
    conn.execute(
        "UPDATE dispatch_runs SET reply_message_seq = ?1
         WHERE id = ?2 AND reply_message_seq IS NULL",
        params![message.seq, run_id],
    )
    .map_err(|err| map_sqlite_err("link run reply", &err))?;
    fetch_run_by_id(conn, &run_id)
}

pub(crate) fn project_agent_activity(
    conn: &Connection,
    project_slug: &str,
    since_iso: &str,
    until_iso: &str,
) -> BridgeResult<Vec<AgentActivity>> {
    let mut stmt = conn
        .prepare(
            "SELECT agent_id, state, turn_cost_micros, error FROM dispatch_runs
             WHERE project_slug = ?1 AND started_at >= ?2 AND started_at < ?3
               AND state NOT IN ('queued', 'retired')
             ORDER BY started_at, rowid",
        )
        .map_err(|err| map_sqlite_err("prepare project_agent_activity", &err))?;
    let rows = stmt
        .query_map(params![project_slug, since_iso, until_iso], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<i64>>(2)?,
                row.get::<_, Option<String>>(3)?,
            ))
        })
        .map_err(|err| map_sqlite_err("query project_agent_activity", &err))?;

    let mut agents = BTreeMap::<String, AgentActivity>::new();
    for row in rows {
        let (agent_id, run_state, micros, error) =
            row.map_err(|err| map_sqlite_err("decode project_agent_activity row", &err))?;
        let activity = agents
            .entry(agent_id.clone())
            .or_insert_with(|| AgentActivity {
                agent_id,
                ..AgentActivity::default()
            });
        activity.turns += 1;
        if let Some(micros) = micros {
            activity.cost_usd.0 = activity.cost_usd.0.saturating_add(micros);
            activity.cost_reported_turns += 1;
        }
        if matches!(run_state.as_str(), "failed" | "timed_out") {
            activity.failed += 1;
            if error.is_some() {
                activity.last_error = error;
            }
        }
    }
    Ok(agents.into_values().collect())
}

/// The trigger columns of a run, with its message's reference when that still exists.
struct RawTrigger {
    source: String,
    author_role: Option<String>,
    author: String,
    external_ref: Option<String>,
}

impl RawTrigger {
    /// `member_handles` are the lowercase handles members sign in with, or did before removal.
    fn reason(&self, member_handles: &[String]) -> BridgeResult<TurnReason> {
        Ok(TurnReason::of(&TurnTrigger {
            source: parse_stored_enum("dispatch_runs.trigger_source", &self.source)?,
            author_role: self
                .author_role
                .as_deref()
                .map(|raw| parse_stored_enum("dispatch_runs.trigger_author_role", raw))
                .transpose()?,
            by_member: member_handles.contains(&self.author),
            external_ref: self.external_ref.as_deref(),
        }))
    }
}

pub(crate) fn agent_run_stats(
    conn: &Connection,
    agent_id: &str,
    since_iso: &str,
    days: u32,
) -> BridgeResult<AgentRunStats> {
    let agent = require_non_empty("agent_id", agent_id)?.to_string();
    let mut stmt = conn
        .prepare(
            "SELECT r.state, r.input_tokens, r.output_tokens, r.turn_cost_micros, r.duration_ms,
                    r.trigger_source, r.trigger_author_role, LOWER(r.trigger_author_id),
                    m.external_ref
             FROM dispatch_runs r
             LEFT JOIN messages m ON m.seq = r.trigger_seq AND m.project_slug = r.project_slug
             WHERE LOWER(r.agent_id) = LOWER(?1) AND r.started_at >= ?2 AND r.state != 'retired'",
        )
        .map_err(|err| map_sqlite_err("prepare agent_run_stats", &err))?;
    let rows = stmt
        .query_map(params![agent, since_iso], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<i64>>(1)?,
                row.get::<_, Option<i64>>(2)?,
                row.get::<_, Option<i64>>(3)?,
                row.get::<_, Option<i64>>(4)?,
                RawTrigger {
                    source: row.get(5)?,
                    author_role: row.get(6)?,
                    author: row.get(7)?,
                    external_ref: row.get(8)?,
                },
            ))
        })
        .map_err(|err| map_sqlite_err("query agent_run_stats", &err))?;
    let member_handles = crate::members::sign_in_handles_ever(conn)?;

    let mut stats = AgentRunStats {
        agent_id: agent,
        days,
        ..AgentRunStats::default()
    };
    let mut durations = Vec::new();
    let mut cost: i64 = 0;
    let mut by_reason = BTreeMap::<TurnReason, TurnReasonStats>::new();
    for row in rows {
        let (run_state, tokens_in, tokens_out, micros, duration, trigger) =
            row.map_err(|err| map_sqlite_err("decode agent_run_stats row", &err))?;
        let reason = trigger.reason(&member_handles)?;
        let started = by_reason.entry(reason).or_insert(TurnReasonStats {
            reason,
            runs: 0,
            cost_usd: UsdCost(0),
            cost_reported_runs: 0,
        });
        started.runs += 1;
        stats.runs += 1;
        match run_state.as_str() {
            "succeeded" => stats.succeeded += 1,
            "failed" => stats.failed += 1,
            "timed_out" => stats.timed_out += 1,
            "cancelled" => stats.cancelled += 1,
            _ => stats.active += 1,
        }
        stats.input_tokens = stats.input_tokens.saturating_add(tokens_in.unwrap_or(0));
        stats.output_tokens = stats.output_tokens.saturating_add(tokens_out.unwrap_or(0));
        if let Some(micros) = micros {
            cost = cost.saturating_add(micros);
            stats.cost_reported_runs += 1;
            started.cost_usd.0 = started.cost_usd.0.saturating_add(micros);
            started.cost_reported_runs += 1;
        }
        if let Some(d) = duration {
            durations.push(d);
        }
    }
    stats.cost_usd = UsdCost(cost);
    stats.success_rate = SuccessRate::from_counts(
        stats.succeeded,
        stats.succeeded + stats.failed + stats.timed_out,
    );
    durations.sort_unstable();
    stats.p50_duration_ms = durations.get(durations.len() / 2).copied();
    stats.by_reason = by_reason.into_values().collect();
    stats.by_reason.sort_by_key(|r| std::cmp::Reverse(r.runs));
    Ok(stats)
}

/// Run events older than this are pruned; run rows are kept.
pub(crate) const RUN_EVENT_RETENTION_DAYS: i64 = 14;

/// Deletes events older than [`RUN_EVENT_RETENTION_DAYS`] (run rows are kept). Returns rows
/// removed.
pub(crate) fn prune_run_events(conn: &Connection) -> BridgeResult<usize> {
    let cutoff = bridge_core::now_utc()
        .checked_sub(jiff::SignedDuration::from_hours(
            RUN_EVENT_RETENTION_DAYS * 24,
        ))
        .map_err(|err| BridgeError::Storage(format!("run event retention cutoff: {err}")))?;
    conn.execute(
        "DELETE FROM dispatch_run_events WHERE ts < ?1",
        params![bridge_core::format_timestamp(cutoff)],
    )
    .map_err(|err| map_sqlite_err("prune dispatch_run_events", &err))
}
