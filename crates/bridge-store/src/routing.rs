//! The second stage of drafting: at a pause, the voice worker's router is asked which agents, if
//! any, should draft something. The hub checks every limit before asking and again on the answer.

use bridge_core::{
    BridgeError, BridgeResult, Call, CallAgentState, CallParticipant, FLOOR_COOLDOWN_SECS,
    HandState, MAX_UNPROMPTED_DRAFTS, ParticipantKind, ROUTE_ANSWER_SECS, ROUTE_MAX_LINES,
    ROUTE_MIN_INTERVAL_SECS, ROUTE_MIN_WORDS, ROUTE_PAUSE_MS, RouteAgent, RouteAsk, RouteDecision,
    RouteLine, SpeechCommand, format_timestamp, now_rfc3339, now_utc,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::calls::{require_active_call, require_call};
use crate::dispatch::get_dispatch_control;
use crate::floor::{self, ago};
use crate::helpers::map_sqlite_err;

/// Where a call's router stands.
#[derive(Debug, Default)]
struct Routing {
    routed_seq: i64,
    heard_at: Option<String>,
    asked_at: Option<String>,
    route_id: Option<String>,
    offered: Vec<String>,
    unprompted: i64,
}

fn read(conn: &Connection, call_id: &str) -> BridgeResult<Routing> {
    conn.query_row(
        "SELECT routed_seq, heard_at, asked_at, route_id, offered, unprompted \
         FROM call_routing WHERE call_id = ?1",
        params![call_id],
        |row| {
            let offered: Option<String> = row.get(4)?;
            Ok(Routing {
                routed_seq: row.get(0)?,
                heard_at: row.get(1)?,
                asked_at: row.get(2)?,
                route_id: row.get(3)?,
                offered: offered
                    .and_then(|raw| serde_json::from_str(&raw).ok())
                    .unwrap_or_default(),
                unprompted: row.get(5)?,
            })
        },
    )
    .optional()
    .map(Option::unwrap_or_default)
    .map_err(|err| map_sqlite_err("read call routing", &err))
}

fn ensure_row(conn: &Connection, call_id: &str) -> BridgeResult<()> {
    conn.execute(
        "INSERT OR IGNORE INTO call_routing (call_id) VALUES (?1)",
        params![call_id],
    )
    .map_err(|err| map_sqlite_err("ensure call routing", &err))?;
    Ok(())
}

/// Notes that a person is talking, so that the router waits for them to pause.
pub(crate) fn heard_now(conn: &Connection, call_id: &str) -> BridgeResult<()> {
    ensure_row(conn, call_id)?;
    conn.execute(
        "UPDATE call_routing SET heard_at = ?2 WHERE call_id = ?1",
        params![call_id, now_rfc3339()],
    )
    .map_err(|err| map_sqlite_err("note who is talking", &err))?;
    Ok(())
}

/// Marks everything said so far as dealt with: a line that addressed an agent needs no router.
pub(crate) fn handled(conn: &Connection, call_id: &str) -> BridgeResult<()> {
    ensure_row(conn, call_id)?;
    conn.execute(
        "UPDATE call_routing SET routed_seq = ?2 WHERE call_id = ?1",
        params![call_id, floor::latest_seq(conn, call_id)?],
    )
    .map_err(|err| map_sqlite_err("mark lines routed", &err))?;
    Ok(())
}

/// Whether the router may pick this agent now.
fn eligible(conn: &Connection, call: &Call, agent: &CallParticipant) -> BridgeResult<bool> {
    if agent.kind != ParticipantKind::Agent
        || agent.left_at.is_some()
        || agent.state.is_some_and(|s| s != CallAgentState::Active)
        || !floor::has_replies_left(agent)
        || floor::hand(conn, &call.id, &agent.handle)?.is_some()
        || floor::speaking(conn, &call.id)?
            .is_some_and(|speaker| speaker.eq_ignore_ascii_case(&agent.handle))
    {
        return Ok(false);
    }
    let cooling: bool = conn
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM call_participants \
             WHERE call_id = ?1 AND kind = 'agent' AND agent_id = ?2 AND cooled_at > ?3)",
            params![call.id, agent.handle, ago(FLOOR_COOLDOWN_SECS)],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("check agent cooldown", &err))?;
    Ok(!cooling)
}

/// The last lines up to `latest`, oldest first.
fn window(conn: &Connection, call_id: &str, latest: i64) -> BridgeResult<Vec<RouteLine>> {
    let mut stmt = conn
        .prepare(
            "SELECT agent_id, kind, text FROM call_lines \
             WHERE call_id = ?1 AND seq <= ?2 ORDER BY seq DESC LIMIT ?3",
        )
        .map_err(|err| map_sqlite_err("prepare router lines", &err))?;
    let mut lines: Vec<RouteLine> = stmt
        .query_map(
            params![
                call_id,
                latest,
                i64::try_from(ROUTE_MAX_LINES).unwrap_or(40)
            ],
            |row| {
                let kind: String = row.get(1)?;
                Ok(RouteLine {
                    speaker: row.get(0)?,
                    kind: if kind == ParticipantKind::Agent.as_str() {
                        ParticipantKind::Agent
                    } else {
                        ParticipantKind::Human
                    },
                    text: row.get(2)?,
                })
            },
        )
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("read router lines", &err))?;
    lines.reverse();
    Ok(lines)
}

/// Words people have said since line `seq`.
fn words_since(conn: &Connection, call_id: &str, seq: i64) -> BridgeResult<usize> {
    let mut stmt = conn
        .prepare("SELECT text FROM call_lines WHERE call_id = ?1 AND kind = 'human' AND seq > ?2")
        .map_err(|err| map_sqlite_err("prepare new words", &err))?;
    let lines: Vec<String> = stmt
        .query_map(params![call_id, seq], |row| row.get(0))
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("read new words", &err))?;
    Ok(lines.iter().map(|l| l.split_whitespace().count()).sum())
}

/// Asks the router about what was said, when there is enough of it, people have paused and some
/// agent could be picked. Returns whether it asked.
pub(crate) fn ask(
    conn: &mut Connection,
    events: &broadcast::Sender<SpeechCommand>,
    call_id: &str,
) -> BridgeResult<bool> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin router question", &err))?;
    let call = require_call(&tx, call_id)?;
    if !call.is_active() || get_dispatch_control(&tx)?.paused {
        return Ok(false);
    }
    let routing = read(&tx, &call.id)?;
    let pause = now_utc()
        .checked_sub(jiff::SignedDuration::from_millis(ROUTE_PAUSE_MS))
        .map(format_timestamp)
        .unwrap_or_default();
    let waiting = routing.route_id.is_some()
        && routing
            .asked_at
            .as_deref()
            .is_some_and(|at| at > ago(ROUTE_ANSWER_SECS).as_str());
    if waiting
        || routing.unprompted >= MAX_UNPROMPTED_DRAFTS
        || routing
            .heard_at
            .as_deref()
            .is_none_or(|at| at > pause.as_str())
        || routing
            .asked_at
            .as_deref()
            .is_some_and(|at| at > ago(ROUTE_MIN_INTERVAL_SECS).as_str())
        || words_since(&tx, &call.id, routing.routed_seq)? < ROUTE_MIN_WORDS
    {
        return Ok(false);
    }
    let mut agents = Vec::new();
    for agent in &call.participants {
        if eligible(&tx, &call, agent)? {
            agents.push(RouteAgent {
                names: floor::names_of(&tx, &call.id, &agent.handle)?,
                agent_id: agent.handle.clone(),
            });
        }
    }
    if agents.is_empty() {
        return Ok(false);
    }
    let latest = floor::latest_seq(&tx, &call.id)?;
    let question = RouteAsk {
        route_id: Uuid::new_v4().to_string(),
        call_id: call.id.clone(),
        project_slug: call.project_slug.clone(),
        lines: window(&tx, &call.id, latest)?,
        raised_hands: floor::hands(&tx, &call.id)?
            .into_iter()
            .filter(|h| h.state == HandState::Raised)
            .map(|h| h.agent_id)
            .collect(),
        agents,
    };
    let offered: Vec<&str> = question
        .agents
        .iter()
        .map(|a| a.agent_id.as_str())
        .collect();
    tx.execute(
        "UPDATE call_routing SET routed_seq = ?2, asked_at = ?3, route_id = ?4, offered = ?5 \
         WHERE call_id = ?1",
        params![
            call.id,
            latest,
            now_rfc3339(),
            question.route_id,
            serde_json::json!(offered).to_string()
        ],
    )
    .map_err(|err| map_sqlite_err("save router question", &err))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit router question", &err))?;
    let _ = events.send(SpeechCommand::Route(question));
    Ok(true)
}

/// Takes the router's answer: asks the agents it picked for drafts and lowers the hands it
/// withdrew. Agents it was not offered are ignored, and every limit is applied again.
pub(crate) fn answer(
    conn: &mut Connection,
    call_id: &str,
    route_id: &str,
    decision: &RouteDecision,
) -> BridgeResult<(Call, bool)> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin router answer", &err))?;
    let call = require_active_call(&tx, call_id)?;
    let routing = read(&tx, &call.id)?;
    let open = routing.route_id.as_deref() == Some(route_id)
        && routing
            .asked_at
            .as_deref()
            .is_some_and(|at| at > ago(ROUTE_ANSWER_SECS).as_str());
    if !open {
        return Err(BridgeError::Conflict(
            "that router question is no longer open".to_string(),
        ));
    }
    let mut unprompted = routing.unprompted;
    let mut changed = false;
    let paused = get_dispatch_control(&tx)?.paused;
    for agent in &call.participants {
        let named = |list: &[String]| list.iter().any(|id| id.eq_ignore_ascii_case(&agent.handle));
        if !paused
            && unprompted < MAX_UNPROMPTED_DRAFTS
            && named(&decision.wake)
            && named(&routing.offered)
            && eligible(&tx, &call, agent)?
        {
            floor::request_draft(&tx, &call.id, &agent.handle)?;
            unprompted += 1;
            changed = true;
        } else if named(&decision.withdraw)
            && floor::hand(&tx, &call.id, &agent.handle)?
                .is_some_and(|h| h.state == HandState::Raised)
        {
            changed |= floor::drop_hand(&tx, &call.id, &agent.handle)?;
        }
    }
    tx.execute(
        "UPDATE call_routing SET route_id = NULL, offered = NULL, unprompted = ?2 \
         WHERE call_id = ?1",
        params![call.id, unprompted],
    )
    .map_err(|err| map_sqlite_err("close router question", &err))?;
    let call = require_call(&tx, &call.id)?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit router answer", &err))?;
    Ok((call, changed))
}
