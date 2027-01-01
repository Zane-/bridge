//! Voice calls and who is in them.

use bridge_core::{
    AgentCallUsage, BridgeError, BridgeResult, Call, CallAgentState, CallParticipant, CallUsage,
    LATE_LINE_SECS, MAX_CALL_AGENT_REPLIES, MAX_CALL_STATE_DETAIL_CHARS, MAX_CALL_TITLE_CHARS,
    MAX_WORKER_USAGE_AUDIO_MS, ParticipantKind, UsdCost, WorkerCallUsage, WorkerUsageKind,
    now_rfc3339, now_utc, redact_secrets,
};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use uuid::Uuid;

use crate::call_wrapup;
use crate::floor;
use crate::helpers::{map_sqlite_err, require_non_empty};

/// The eighth column is what the owner chose, in Settings or else in this call, undone by a member
/// having been in the call. The last says whether Settings chose it.
const CALL_COLUMNS: &str = "id, project_slug, title, started_by, started_at, ended_at, ended_by, \
    CASE (SELECT agent_actions FROM voice_settings WHERE id = 1) \
        WHEN 'always' THEN 1 WHEN 'never' THEN 0 ELSE agents_can_act != 0 END \
    AND NOT EXISTS (SELECT 1 FROM call_participants p \
        JOIN api_tokens t ON LOWER(t.agent_id) = LOWER(p.agent_id) \
        WHERE p.call_id = calls.id AND p.kind = 'human' AND t.member_id IS NOT NULL), \
    COALESCE((SELECT agent_actions FROM voice_settings WHERE id = 1), 'per_call') != 'per_call'";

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
        agents_can_act: row.get(7)?,
        actions_fixed: row.get(8)?,
        health: None,
        usage: None,
        hands: Vec::new(),
        speaking: None,
        router: None,
        latency: None,
        summary: None,
    })
}

fn load_usage(conn: &Connection, call_id: &str) -> BridgeResult<Option<CallUsage>> {
    conn.query_row(
        "SELECT stt_audio_ms, tts_characters, router_input_tokens, router_output_tokens, \
                agent_turns, stt_cost_micro_usd, tts_cost_micro_usd, router_cost_micro_usd, \
                agent_cost_micro_usd \
         FROM call_usage WHERE call_id = ?1",
        params![call_id],
        |row| {
            Ok(CallUsage {
                stt_audio_ms: row.get(0)?,
                tts_characters: row.get(1)?,
                router_input_tokens: row.get(2)?,
                router_output_tokens: row.get(3)?,
                agent_turns: row.get(4)?,
                stt_cost_usd: UsdCost(row.get(5)?),
                tts_cost_usd: UsdCost(row.get(6)?),
                router_cost_usd: UsdCost(row.get(7)?),
                agent_cost_usd: UsdCost(row.get(8)?),
                total_cost_usd: UsdCost(0),
            }
            .with_total())
        },
    )
    .optional()
    .map_err(|err| map_sqlite_err("read call usage", &err))
}

fn participants(conn: &Connection, call_id: &str) -> BridgeResult<Vec<CallParticipant>> {
    let mut stmt = conn
        .prepare(
            "SELECT agent_id, kind, joined_at, left_at, state, state_detail, \
                    replies_used, reply_budget \
             FROM call_participants WHERE call_id = ?1 ORDER BY joined_at, agent_id",
        )
        .map_err(|err| map_sqlite_err("prepare call participants", &err))?;
    stmt.query_map(params![call_id], |row| {
        let kind: String = row.get(1)?;
        let state_raw: Option<String> = row.get(4)?;
        let replies_used: Option<i64> = row.get(6)?;
        let reply_budget: Option<i64> = row.get(7)?;
        Ok(CallParticipant {
            handle: row.get(0)?,
            kind: if kind == ParticipantKind::Agent.as_str() {
                ParticipantKind::Agent
            } else {
                ParticipantKind::Human
            },
            joined_at: row.get(2)?,
            left_at: row.get(3)?,
            state: state_raw.as_deref().and_then(CallAgentState::from_stored),
            state_detail: row.get(5)?,
            replies_used: replies_used.and_then(|v| u32::try_from(v).ok()),
            reply_budget: reply_budget.and_then(|v| u32::try_from(v).ok()),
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
        call.usage = load_usage(conn, &call.id)?;
        floor::annotate(conn, &mut call)?;
        call.summary = call_wrapup::load_summary(conn, &call.id)?;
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
        call.usage = load_usage(conn, &call.id)?;
        floor::annotate(conn, call)?;
        call.summary = call_wrapup::load_summary(conn, &call.id)?;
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

/// Lets a running call's agents change the hub, or stops them.
pub(crate) fn set_agents_can_act(
    conn: &mut Connection,
    id: &str,
    enabled: bool,
) -> BridgeResult<Call> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin call actions", &err))?;
    if require_active_call(&tx, id)?.actions_fixed {
        return Err(BridgeError::Conflict(
            "Settings decides this for every call: change it in Settings, Voice Calls".to_string(),
        ));
    }
    tx.execute(
        "UPDATE calls SET agents_can_act = ?2 WHERE id = ?1",
        params![id, enabled],
    )
    .map_err(|err| map_sqlite_err("set call actions", &err))?;
    let call = require_call(&tx, id)?;
    // Returning here drops the transaction, which undoes the change.
    if enabled && !call.agents_can_act {
        return Err(BridgeError::Conflict(
            "agents only read in a call a member has been in".to_string(),
        ));
    }
    tx.commit()
        .map_err(|err| map_sqlite_err("commit call actions", &err))?;
    Ok(call)
}

/// Puts someone in a running call, again if they had left. Re-inviting an agent who is already
/// present preserves its current stay's reply budget and state.
pub(crate) fn join_call(
    conn: &mut Connection,
    id: &str,
    handle: &str,
    kind: ParticipantKind,
) -> BridgeResult<Call> {
    let handle = require_non_empty("handle", handle)?;
    let (state, replies_used, reply_budget) = if kind == ParticipantKind::Agent {
        (
            Some(CallAgentState::Active.as_str()),
            Some(0_i64),
            Some(i64::from(MAX_CALL_AGENT_REPLIES)),
        )
    } else {
        (None, None, None)
    };
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin call join", &err))?;
    let before = require_active_call(&tx, id)?;
    // Someone coming back starts with no hand and no cooldown.
    let returning = kind == ParticipantKind::Agent && !before.has_present(handle, kind);
    if returning {
        floor::drop_hand(&tx, id, handle)?;
    }
    tx.execute(
        "INSERT INTO call_participants \
         (call_id, agent_id, kind, joined_at, state, replies_used, reply_budget) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
         ON CONFLICT (call_id, kind, agent_id) \
         DO UPDATE SET \
             joined_at = CASE WHEN call_participants.left_at IS NULL \
                 THEN call_participants.joined_at ELSE excluded.joined_at END, \
             state = CASE WHEN call_participants.left_at IS NULL \
                 THEN call_participants.state ELSE excluded.state END, \
             state_detail = CASE WHEN call_participants.left_at IS NULL \
                 THEN call_participants.state_detail ELSE NULL END, \
             replies_used = CASE WHEN call_participants.left_at IS NULL \
                 THEN call_participants.replies_used ELSE excluded.replies_used END, \
             reply_budget = CASE WHEN call_participants.left_at IS NULL \
                 THEN call_participants.reply_budget ELSE excluded.reply_budget END, \
             cooled_at = CASE WHEN call_participants.left_at IS NULL \
                 THEN call_participants.cooled_at ELSE NULL END, \
             left_at = NULL",
        params![
            id,
            handle,
            kind.as_str(),
            now_rfc3339(),
            state,
            replies_used,
            reply_budget
        ],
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
    conn.execute("DELETE FROM call_hands WHERE call_id = ?1", params![id])
        .map_err(|err| map_sqlite_err("lower the hands of an ended call", &err))?;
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
    if kind == ParticipantKind::Agent {
        floor::drop_hand(&tx, id, handle)?;
    }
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

pub(crate) fn ensure_usage_row(conn: &Connection, call_id: &str) -> BridgeResult<()> {
    conn.execute(
        "INSERT OR IGNORE INTO call_usage (call_id) VALUES (?1)",
        params![call_id],
    )
    .map_err(|err| map_sqlite_err("ensure call usage row", &err))?;
    Ok(())
}

fn require_within_late_window(since: &str, err: BridgeError) -> BridgeResult<()> {
    let ts: jiff::Timestamp = since.parse().map_err(|parse_err| {
        BridgeError::Storage(format!("stored call time '{since}': {parse_err}"))
    })?;
    if now_utc().duration_since(ts).as_secs() > LATE_LINE_SECS {
        return Err(err);
    }
    Ok(())
}

/// Adds STT, TTS, or router usage reported by the voice worker. Late usage reports are accepted
/// briefly after a call ends so trailing vendor usage isn't lost.
pub(crate) fn record_worker_usage(
    conn: &mut Connection,
    call_id: &str,
    usage: &WorkerCallUsage,
) -> BridgeResult<(Call, bool)> {
    if usage.audio_ms < 0 || usage.audio_ms > MAX_WORKER_USAGE_AUDIO_MS {
        return Err(BridgeError::InvalidInput(format!(
            "audio_seconds must be between 0 and {}",
            MAX_WORKER_USAGE_AUDIO_MS / 1000
        )));
    }
    if usage.characters < 0
        || usage.input_tokens < 0
        || usage.output_tokens < 0
        || usage.cost_usd.0 < 0
    {
        return Err(BridgeError::InvalidInput(
            "usage quantities and cost must not be negative".to_string(),
        ));
    }
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin worker usage", &err))?;
    let call = require_call(&tx, call_id)?;
    if let Some(ended_at) = call.ended_at.as_deref() {
        require_within_late_window(
            ended_at,
            BridgeError::Conflict("this call has ended".to_string()),
        )?;
    }
    let (audio_ms, chars, in_tok, out_tok, stt_cost, tts_cost, router_cost) = match usage.kind {
        WorkerUsageKind::Stt => (usage.audio_ms, 0, 0, 0, usage.cost_usd.0, 0, 0),
        WorkerUsageKind::Tts => (0, usage.characters, 0, 0, 0, usage.cost_usd.0, 0),
        WorkerUsageKind::Router => (
            0,
            0,
            usage.input_tokens,
            usage.output_tokens,
            0,
            0,
            usage.cost_usd.0,
        ),
    };
    let changed = audio_ms > 0
        || chars > 0
        || in_tok > 0
        || out_tok > 0
        || stt_cost > 0
        || tts_cost > 0
        || router_cost > 0;
    if !changed {
        return Ok((call, false));
    }
    ensure_usage_row(&tx, &call.id)?;
    tx.execute(
        "UPDATE call_usage SET \
             stt_audio_ms = stt_audio_ms + ?2, \
             tts_characters = tts_characters + ?3, \
             router_input_tokens = router_input_tokens + ?4, \
             router_output_tokens = router_output_tokens + ?5, \
             stt_cost_micro_usd = stt_cost_micro_usd + ?6, \
             tts_cost_micro_usd = tts_cost_micro_usd + ?7, \
             router_cost_micro_usd = router_cost_micro_usd + ?8 \
         WHERE call_id = ?1",
        params![
            call.id,
            audio_ms,
            chars,
            in_tok,
            out_tok,
            stt_cost,
            tts_cost,
            router_cost,
        ],
    )
    .map_err(|err| map_sqlite_err("update call worker usage", &err))?;
    let call = require_call(&tx, &call.id)?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit worker usage", &err))?;
    Ok((call, true))
}

/// Records an invited agent's CLI session running-cost delta and stay reply count.
/// Safe to retry: both the per-session cost total and the stay's `replies_used` are monotonic.
pub(crate) fn record_agent_usage(
    conn: &mut Connection,
    call_id: &str,
    agent_id: &str,
    usage: &AgentCallUsage,
) -> BridgeResult<(Call, bool)> {
    let session_id = require_non_empty("session_id", &usage.session_id)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin agent usage", &err))?;
    let call = require_call(&tx, call_id)?;
    if let Some(ended_at) = call.ended_at.as_deref() {
        require_within_late_window(
            ended_at,
            BridgeError::Conflict("this call has ended".to_string()),
        )?;
    }
    let participant = call
        .participants
        .iter()
        .find(|p| p.kind == ParticipantKind::Agent && p.handle.eq_ignore_ascii_case(agent_id))
        .ok_or(BridgeError::Forbidden)?;
    if let Some(left_at) = participant.left_at.as_deref() {
        require_within_late_window(left_at, BridgeError::Forbidden)?;
    }
    let handle = participant.handle.clone();
    let prev_replies = participant.replies_used.unwrap_or(0);
    let prev_budget = participant.reply_budget;

    let mut cost_delta = 0_i64;
    if let Some(reported) = usage.session_cost_usd {
        let prev_cost: i64 = tx
            .query_row(
                "SELECT cost_micro_usd FROM call_agent_sessions \
                 WHERE call_id = ?1 AND agent_id = ?2 AND session_id = ?3",
                params![call.id, handle, session_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(|err| map_sqlite_err("read call agent session cost", &err))?
            .unwrap_or(0);
        if reported.0 > prev_cost {
            cost_delta = reported.0 - prev_cost;
            tx.execute(
                "INSERT INTO call_agent_sessions (call_id, agent_id, session_id, cost_micro_usd) \
                 VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT (call_id, agent_id, session_id) \
                 DO UPDATE SET cost_micro_usd = excluded.cost_micro_usd",
                params![call.id, handle, session_id, reported.0],
            )
            .map_err(|err| map_sqlite_err("upsert call agent session cost", &err))?;
        }
    }

    let next_replies = usage.replies_used.max(prev_replies);
    let turn_delta = i64::from(next_replies - prev_replies);
    // Runners may tighten their stay's reply budget, never raise the hub's ceiling.
    let next_budget = if usage.reply_budget > 0 {
        Some(prev_budget.map_or(usage.reply_budget, |prev| prev.min(usage.reply_budget)))
    } else {
        prev_budget
    };
    let budget_changed = next_budget != prev_budget;
    let changed = cost_delta > 0 || turn_delta > 0 || budget_changed;
    if !changed {
        return Ok((call, false));
    }
    if turn_delta > 0 || budget_changed {
        tx.execute(
            "UPDATE call_participants SET replies_used = ?3, reply_budget = ?4 \
             WHERE call_id = ?1 AND kind = 'agent' AND agent_id = ?2",
            params![
                call.id,
                handle,
                i64::from(next_replies),
                next_budget.map(i64::from),
            ],
        )
        .map_err(|err| map_sqlite_err("update call agent reply count", &err))?;
        // A runner stops once its budget is spent, so nothing else would answer these.
        crate::floor::drop_spent(&tx, &call.id)?;
    }
    if cost_delta > 0 || turn_delta > 0 {
        ensure_usage_row(&tx, &call.id)?;
        tx.execute(
            "UPDATE call_usage SET \
                 agent_turns = agent_turns + ?2, \
                 agent_cost_micro_usd = agent_cost_micro_usd + ?3 \
             WHERE call_id = ?1",
            params![call.id, turn_delta, cost_delta],
        )
        .map_err(|err| map_sqlite_err("update call agent usage", &err))?;
    }
    let call = require_call(&tx, &call.id)?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit agent usage", &err))?;
    Ok((call, true))
}

/// Sets an invited agent's live availability state in a running call.
pub(crate) fn set_agent_state(
    conn: &mut Connection,
    call_id: &str,
    agent_id: &str,
    state: CallAgentState,
    detail: Option<&str>,
) -> BridgeResult<(Call, bool)> {
    let detail = detail.map(str::trim).filter(|d| !d.is_empty()).map(|d| {
        let masked = redact_secrets(d);
        masked
            .chars()
            .take(MAX_CALL_STATE_DETAIL_CHARS)
            .collect::<String>()
    });
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin call agent state", &err))?;
    let call = require_active_call(&tx, call_id)?;
    let participant = call
        .participants
        .iter()
        .find(|p| {
            p.kind == ParticipantKind::Agent
                && p.left_at.is_none()
                && p.handle.eq_ignore_ascii_case(agent_id)
        })
        .ok_or(BridgeError::Forbidden)?;
    let handle = participant.handle.clone();
    let detail = if state == CallAgentState::Active {
        None
    } else {
        detail
    };
    if participant.state == Some(state) && participant.state_detail == detail {
        return Ok((call, false));
    }
    tx.execute(
        "UPDATE call_participants SET state = ?3, state_detail = ?4 \
         WHERE call_id = ?1 AND kind = 'agent' AND agent_id = ?2",
        params![call.id, handle, state.as_str(), detail],
    )
    .map_err(|err| map_sqlite_err("update call agent state", &err))?;
    let call = require_call(&tx, &call.id)?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit call agent state", &err))?;
    Ok((call, true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::init_schema;

    #[test]
    fn late_agent_usage_is_accepted_within_grace_period_and_rejected_after() -> BridgeResult<()> {
        let mut conn = Connection::open_in_memory()
            .map_err(|err| map_sqlite_err("open in-memory db", &err))?;
        init_schema(&conn)?;
        conn.execute(
            "INSERT INTO projects (id, slug, name, created_at) \
             VALUES ('p1', 'alpha', 'Alpha', '2026-01-01T00:00:00Z')",
            [],
        )
        .map_err(|err| map_sqlite_err("insert project", &err))?;
        let (call, _) = start_call(&mut conn, "alpha", "test", "owner")?;
        let call = join_call(&mut conn, &call.id, "builder-mac", ParticipantKind::Agent)?;
        let _ = leave_call(&mut conn, &call.id, "builder-mac", ParticipantKind::Agent)?;
        let _ = end_call(&mut conn, &call.id, "owner")?;

        // Immediately after leave/end: accepted within LATE_LINE_SECS.
        let usage = AgentCallUsage {
            session_id: "s1".to_string(),
            session_cost_usd: Some(UsdCost::from_usd(0.02)),
            replies_used: 1,
            reply_budget: 40,
        };
        let (updated, changed) = record_agent_usage(&mut conn, &call.id, "builder-mac", &usage)?;
        assert!(changed);
        assert_eq!(
            updated.usage.as_ref().map(|u| u.agent_cost_usd.0),
            Some(20_000)
        );

        // Backdate left_at beyond LATE_LINE_SECS while keeping ended_at fresh: Forbidden.
        let old = (now_utc() - jiff::SignedDuration::from_secs(LATE_LINE_SECS + 5)).to_string();
        conn.execute(
            "UPDATE call_participants SET left_at = ?2 WHERE call_id = ?1 AND agent_id = 'builder-mac'",
            params![call.id, old],
        )
        .map_err(|err| map_sqlite_err("backdate left_at", &err))?;
        let err = record_agent_usage(&mut conn, &call.id, "builder-mac", &usage);
        assert!(matches!(err, Err(BridgeError::Forbidden)), "{err:?}");

        // Backdate ended_at beyond LATE_LINE_SECS: Conflict.
        conn.execute(
            "UPDATE calls SET ended_at = ?2 WHERE id = ?1",
            params![call.id, old],
        )
        .map_err(|err| map_sqlite_err("backdate ended_at", &err))?;
        let err = record_agent_usage(&mut conn, &call.id, "builder-mac", &usage);
        assert!(matches!(err, Err(BridgeError::Conflict(_))), "{err:?}");
        Ok(())
    }
}
