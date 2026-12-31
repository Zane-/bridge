//! The floor of a call: hands, who was called on and whose reply is being spoken. One reply is with
//! the voice worker at a time, and an agent's only goes there once it has been called on.
//!
//! Every public function runs in one transaction and sends the worker's commands before letting go
//! of the connection, so they go out in the order they were decided.

use bridge_core::{
    Address, BridgeError, BridgeResult, Call, CallHand, CallLatency, CallParticipant,
    HAND_REQUEST_SECS, HandReason, HandReply, HandState, LATENCY_TARGET_MS, MAX_CALL_LINE_CHARS,
    MAX_HAND_PREVIEW_CHARS, MAX_SPOKEN_NAMES, ParticipantKind, SPEECH_STUCK_SECS,
    STALE_AFTER_LINES, STALE_AFTER_SECS, Speech, SpeechCommand, SpeechState, address,
    format_timestamp, now_rfc3339, now_utc, parse_timestamp, redact_secrets, spoken_names,
};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use tokio::sync::broadcast;
use tracing::{info, warn};
use uuid::Uuid;

use crate::calls::{require_active_call, require_call};
use crate::helpers::{map_sqlite_err, require_non_empty};
use crate::routing;

/// What a request asks the agent's runner for.
const WANTS_DRAFT: &str = "draft";
const WANTS_ANSWER: &str = "answer";

/// A hand as stored, with what clients are not sent.
#[derive(Debug, Clone)]
pub(crate) struct Hand {
    pub(crate) agent_id: String,
    pub(crate) state: HandState,
    pub(crate) reason: HandReason,
    wants: String,
    request_id: String,
    preview: Option<String>,
    draft: Option<String>,
    /// Set with a reply handed in while someone else held the floor.
    speech_id: Option<String>,
    /// The last transcript line the draft could have seen.
    based_on_seq: i64,
    stale: bool,
    /// Whether the draft was ready before its agent was called on.
    prepared: bool,
    requested_at: String,
    raised_at: Option<String>,
    called_at: Option<String>,
}

impl Hand {
    fn public(self) -> CallHand {
        CallHand {
            ready: self.draft.is_some(),
            agent_id: self.agent_id,
            state: self.state,
            reason: self.reason,
            request_id: self.request_id,
            preview: self.preview,
            stale: self.stale,
            requested_at: self.requested_at,
            raised_at: self.raised_at,
            called_at: self.called_at,
        }
    }
}

const HAND_COLUMNS: &str = "agent_id, state, reason, wants, request_id, preview, draft, speech_id, \
                            based_on_seq, stale, prepared, requested_at, raised_at, called_at";

fn row_to_hand(row: &Row<'_>) -> rusqlite::Result<Hand> {
    let state: String = row.get(1)?;
    let reason: String = row.get(2)?;
    Ok(Hand {
        agent_id: row.get(0)?,
        state: HandState::from_stored(&state).unwrap_or(HandState::Raised),
        reason: HandReason::from_stored(&reason).unwrap_or(HandReason::Router),
        wants: row.get(3)?,
        request_id: row.get(4)?,
        preview: row.get(5)?,
        draft: row.get(6)?,
        speech_id: row.get(7)?,
        based_on_seq: row.get(8)?,
        stale: row.get(9)?,
        prepared: row.get(10)?,
        requested_at: row.get(11)?,
        raised_at: row.get(12)?,
        called_at: row.get(13)?,
    })
}

/// A call's hands in the order they went up.
pub(crate) fn hands(conn: &Connection, call_id: &str) -> BridgeResult<Vec<Hand>> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {HAND_COLUMNS} FROM call_hands WHERE call_id = ?1 \
             ORDER BY COALESCE(raised_at, called_at, requested_at), rowid"
        ))
        .map_err(|err| map_sqlite_err("prepare call hands", &err))?;
    stmt.query_map(params![call_id], row_to_hand)
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("read call hands", &err))
}

pub(crate) fn hand(conn: &Connection, call_id: &str, agent_id: &str) -> BridgeResult<Option<Hand>> {
    conn.query_row(
        &format!("SELECT {HAND_COLUMNS} FROM call_hands WHERE call_id = ?1 AND agent_id = ?2"),
        params![call_id, agent_id],
        row_to_hand,
    )
    .optional()
    .map_err(|err| map_sqlite_err("read call hand", &err))
}

fn put_hand(conn: &Connection, call_id: &str, hand: &Hand) -> BridgeResult<()> {
    conn.execute(
        &format!(
            "INSERT OR REPLACE INTO call_hands (call_id, {HAND_COLUMNS}) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)"
        ),
        params![
            call_id,
            hand.agent_id,
            hand.state.as_str(),
            hand.reason.as_str(),
            hand.wants,
            hand.request_id,
            hand.preview,
            hand.draft,
            hand.speech_id,
            hand.based_on_seq,
            hand.stale,
            hand.prepared,
            hand.requested_at,
            hand.raised_at,
            hand.called_at,
        ],
    )
    .map_err(|err| map_sqlite_err("save call hand", &err))?;
    Ok(())
}

/// Takes an agent's hand down, if it has one.
pub(crate) fn drop_hand(conn: &Connection, call_id: &str, agent_id: &str) -> BridgeResult<bool> {
    conn.execute(
        "DELETE FROM call_hands WHERE call_id = ?1 AND agent_id = ?2",
        params![call_id, agent_id],
    )
    .map(|rows| rows > 0)
    .map_err(|err| map_sqlite_err("drop call hand", &err))
}

/// Takes down hands still waiting on an agent that has no reply left to give them. A reply already
/// written stays.
pub(crate) fn drop_spent(conn: &Connection, call_id: &str) -> BridgeResult<()> {
    conn.execute(
        "DELETE FROM call_hands WHERE call_id = ?1 AND draft IS NULL AND agent_id IN \
         (SELECT agent_id FROM call_participants WHERE call_id = ?1 AND kind = 'agent' \
          AND reply_budget > 0 AND replies_used >= reply_budget)",
        params![call_id],
    )
    .map_err(|err| map_sqlite_err("drop hands of spent agents", &err))?;
    Ok(())
}

/// Starts an agent's cooldown, during which the router leaves it alone.
fn cool(conn: &Connection, call_id: &str, agent_id: &str) -> BridgeResult<()> {
    conn.execute(
        "UPDATE call_participants SET cooled_at = ?3 \
         WHERE call_id = ?1 AND kind = 'agent' AND agent_id = ?2",
        params![call_id, agent_id, now_rfc3339()],
    )
    .map_err(|err| map_sqlite_err("start agent cooldown", &err))?;
    Ok(())
}

pub(crate) fn ago(secs: i64) -> String {
    let now = now_utc();
    format_timestamp(
        now.checked_sub(jiff::SignedDuration::from_secs(secs))
            .unwrap_or(now),
    )
}

pub(crate) fn latest_seq(conn: &Connection, call_id: &str) -> BridgeResult<i64> {
    conn.query_row(
        "SELECT COALESCE(MAX(seq), 0) FROM call_lines WHERE call_id = ?1",
        params![call_id],
        |row| row.get(0),
    )
    .map_err(|err| map_sqlite_err("read latest transcript line", &err))
}

/// Whether enough has been said since `seq` to have moved past a draft made then.
fn moved_past(conn: &Connection, call_id: &str, seq: i64) -> BridgeResult<bool> {
    let since: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM call_lines WHERE call_id = ?1 AND kind = 'human' AND seq > ?2",
            params![call_id, seq],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("count lines since a draft", &err))?;
    Ok(since >= STALE_AFTER_LINES)
}

/// The agent whose reply is with the voice worker. One it never settled stops counting in the end.
pub(crate) fn speaking(conn: &Connection, call_id: &str) -> BridgeResult<Option<String>> {
    conn.query_row(
        "SELECT agent_id FROM call_speeches \
         WHERE call_id = ?1 AND state <> 'done' AND created_at > ?2 ORDER BY rowid LIMIT 1",
        params![call_id, ago(SPEECH_STUCK_SECS)],
        |row| row.get(0),
    )
    .optional()
    .map_err(|err| map_sqlite_err("read who is speaking", &err))
}

/// How fast the call's prepared answers started, when any has.
pub(crate) fn latency(conn: &Connection, call_id: &str) -> BridgeResult<Option<CallLatency>> {
    let mut stmt = conn
        .prepare(
            "SELECT start_latency_ms FROM call_speeches \
             WHERE call_id = ?1 AND start_latency_ms IS NOT NULL ORDER BY rowid",
        )
        .map_err(|err| map_sqlite_err("prepare call latency", &err))?;
    let measured: Vec<i64> = stmt
        .query_map(params![call_id], |row| row.get(0))
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("read call latency", &err))?;
    Ok(measured.last().map(|&last_ms| CallLatency {
        target_ms: LATENCY_TARGET_MS,
        prepared_starts: i64::try_from(measured.len()).unwrap_or(i64::MAX),
        last_ms,
        max_ms: measured.iter().copied().max().unwrap_or(0),
        over_target: i64::try_from(
            measured
                .iter()
                .filter(|&&ms| ms > LATENCY_TARGET_MS)
                .count(),
        )
        .unwrap_or(i64::MAX),
    }))
}

/// Fills in what a call shows of its floor.
pub(crate) fn annotate(conn: &Connection, call: &mut Call) -> BridgeResult<()> {
    if call.is_active() {
        call.hands = hands(conn, &call.id)?
            .into_iter()
            .map(Hand::public)
            .collect();
        call.speaking = speaking(conn, &call.id)?;
    }
    call.latency = latency(conn, &call.id)?;
    Ok(())
}

/// An agent in the call now.
pub(crate) fn present_agent<'a>(call: &'a Call, agent_id: &str) -> Option<&'a CallParticipant> {
    call.participants.iter().find(|p| {
        p.kind == ParticipantKind::Agent
            && p.left_at.is_none()
            && p.handle.eq_ignore_ascii_case(agent_id)
    })
}

/// Whether an agent has a reply left in its budget for this stay.
pub(crate) fn has_replies_left(agent: &CallParticipant) -> bool {
    match (agent.replies_used, agent.reply_budget) {
        (Some(used), Some(budget)) if budget > 0 => used < budget,
        _ => true,
    }
}

/// What people call an agent: from its handle, its registration and what its runner said.
pub(crate) fn names_of(
    conn: &Connection,
    call_id: &str,
    agent_id: &str,
) -> BridgeResult<Vec<String>> {
    let registered: Option<String> = conn
        .query_row(
            "SELECT display_name FROM agents WHERE agent_id = ?1 COLLATE NOCASE",
            params![agent_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| map_sqlite_err("read agent name", &err))?;
    let told: Option<String> = conn
        .query_row(
            "SELECT spoken_names FROM call_participants \
             WHERE call_id = ?1 AND kind = 'agent' AND agent_id = ?2",
            params![call_id, agent_id],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()
        .map_err(|err| map_sqlite_err("read spoken names", &err))?
        .flatten();
    let mut names = spoken_names(agent_id, registered.as_deref());
    for name in told
        .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
        .unwrap_or_default()
    {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    Ok(names)
}

/// Stores what an agent's runner says people call it, beyond its handle.
pub(crate) fn set_spoken_names(
    conn: &Connection,
    call_id: &str,
    agent_id: &str,
    names: &[String],
) -> BridgeResult<()> {
    let names: Vec<String> = names
        .iter()
        .filter_map(|name| spoken_names(name, None).into_iter().next())
        .take(MAX_SPOKEN_NAMES)
        .collect();
    conn.execute(
        "UPDATE call_participants SET spoken_names = ?3 \
         WHERE call_id = ?1 AND kind = 'agent' AND agent_id = ?2",
        params![call_id, agent_id, serde_json::json!(names).to_string()],
    )
    .map_err(|err| map_sqlite_err("save spoken names", &err))?;
    Ok(())
}

/// A new request of an agent's runner, replacing whatever hand it had.
fn request(
    conn: &Connection,
    call_id: &str,
    agent_id: &str,
    state: HandState,
    reason: HandReason,
) -> BridgeResult<()> {
    let now = now_rfc3339();
    let called = state == HandState::Called;
    put_hand(
        conn,
        call_id,
        &Hand {
            agent_id: agent_id.to_string(),
            state,
            reason,
            wants: if called { WANTS_ANSWER } else { WANTS_DRAFT }.to_string(),
            request_id: Uuid::new_v4().to_string(),
            preview: None,
            draft: None,
            speech_id: None,
            based_on_seq: latest_seq(conn, call_id)?,
            stale: false,
            prepared: false,
            requested_at: now.clone(),
            raised_at: None,
            called_at: called.then_some(now),
        },
    )
}

/// Asks the router's pick for a draft.
pub(crate) fn request_draft(conn: &Connection, call_id: &str, agent_id: &str) -> BridgeResult<()> {
    request(
        conn,
        call_id,
        agent_id,
        HandState::Drafting,
        HandReason::Router,
    )
}

/// Calls on an agent without putting anything new to it: a fresh draft is what it will say.
fn call_on_agent(
    conn: &Connection,
    call_id: &str,
    agent: &CallParticipant,
    reason: HandReason,
) -> BridgeResult<bool> {
    match hand(conn, call_id, &agent.handle)? {
        Some(hand) if hand.state == HandState::Called => Ok(false),
        // A draft being written still answers: the runner hands it in as before.
        Some(mut hand) if hand.state == HandState::Drafting || !hand.stale => {
            hand.prepared = hand.draft.is_some();
            hand.state = HandState::Called;
            hand.reason = reason;
            hand.called_at = Some(now_rfc3339());
            put_hand(conn, call_id, &hand)?;
            Ok(true)
        }
        // No hand, or one the conversation has moved past: it is asked afresh.
        _ if has_replies_left(agent) => {
            request(conn, call_id, &agent.handle, HandState::Called, reason)?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Speaks the reply of whoever has waited longest, when nobody is speaking.
pub(crate) fn release(conn: &Connection, call: &Call) -> BridgeResult<Option<Speech>> {
    if !call.is_active() || speaking(conn, &call.id)?.is_some() {
        return Ok(None);
    }
    let Some(next) = hands(conn, &call.id)?
        .into_iter()
        .filter(|h| h.state == HandState::Called && h.draft.is_some())
        .min_by(|a, b| a.called_at.cmp(&b.called_at))
    else {
        return Ok(None);
    };
    let speech = Speech {
        speech_id: next.speech_id.unwrap_or_else(|| Uuid::new_v4().to_string()),
        call_id: call.id.clone(),
        project_slug: call.project_slug.clone(),
        agent_id: next.agent_id.clone(),
        text: next.draft.unwrap_or_default(),
    };
    conn.execute(
        "INSERT INTO call_speeches \
         (id, call_id, agent_id, text, state, created_at, preview, based_on_seq, prepared_call_at) \
         VALUES (?1, ?2, ?3, ?4, 'queued', ?5, ?6, ?7, ?8)",
        params![
            speech.speech_id,
            speech.call_id,
            speech.agent_id,
            speech.text,
            now_rfc3339(),
            next.preview,
            next.based_on_seq,
            next.called_at.filter(|_| next.prepared),
        ],
    )
    .map_err(|err| map_sqlite_err("insert speech", &err))?;
    drop_hand(conn, &call.id, &next.agent_id)?;
    Ok(Some(speech))
}

pub(crate) fn send(events: &broadcast::Sender<SpeechCommand>, speech: Option<Speech>) {
    if let Some(speech) = speech {
        // Nobody listening is fine: the floor frees itself in the end.
        let _ = events.send(SpeechCommand::Speak(speech));
    }
}

/// Runs a change to a call's floor, then speaks whatever it let through. Returns the call and
/// whether anything on its floor changed.
fn change(
    conn: &mut Connection,
    events: &broadcast::Sender<SpeechCommand>,
    call_id: &str,
    apply: impl FnOnce(&Connection, &Call) -> BridgeResult<bool>,
) -> BridgeResult<(Call, bool)> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin floor change", &err))?;
    let call = require_active_call(&tx, call_id)?;
    let changed = apply(&tx, &call)?;
    let speech = release(&tx, &call)?;
    let changed = changed || speech.is_some();
    let call = require_call(&tx, &call.id)?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit floor change", &err))?;
    send(events, speech);
    Ok((call, changed))
}

fn require_present<'a>(call: &'a Call, agent_id: &str) -> BridgeResult<&'a CallParticipant> {
    present_agent(call, agent_id)
        .ok_or_else(|| BridgeError::NotFound(format!("agent '{agent_id}' in this call")))
}

/// A person calls on an agent with a tap.
pub(crate) fn call_on(
    conn: &mut Connection,
    events: &broadcast::Sender<SpeechCommand>,
    call_id: &str,
    agent_id: &str,
) -> BridgeResult<(Call, bool)> {
    change(conn, events, call_id, |tx, call| {
        let agent = require_present(call, agent_id)?;
        // With no reply left, only a hand that needs no new turn can be called on.
        if !has_replies_left(agent)
            && !hand(tx, &call.id, &agent.handle)?
                .is_some_and(|h| h.state != HandState::Raised || !h.stale)
        {
            return Err(BridgeError::Conflict(format!(
                "agent '{}' has reached its reply budget for this call",
                agent.handle
            )));
        }
        call_on_agent(tx, &call.id, agent, HandReason::CalledOn)
    })
}

/// A person dismisses an agent's hand. One that is still writing is told to stop.
pub(crate) fn dismiss(
    conn: &mut Connection,
    events: &broadcast::Sender<SpeechCommand>,
    call_id: &str,
    agent_id: &str,
) -> BridgeResult<(Call, bool)> {
    change(conn, events, call_id, |tx, call| {
        let agent = require_present(call, agent_id)?;
        let dropped = drop_hand(tx, &call.id, &agent.handle)?;
        if dropped {
            cool(tx, &call.id, &agent.handle)?;
        }
        Ok(dropped)
    })
}

/// Puts replies that are waiting their turn back up as raised hands.
fn hold_queue(conn: &Connection, call_id: &str) -> BridgeResult<bool> {
    let mut changed = false;
    for mut hand in hands(conn, call_id)? {
        if hand.state == HandState::Called && hand.draft.is_some() {
            hand.state = HandState::Raised;
            hand.called_at = None;
            hand.raised_at.get_or_insert_with(now_rfc3339);
            put_hand(conn, call_id, &hand)?;
            changed = true;
        }
    }
    Ok(changed)
}

/// A person tells the agents to be quiet: whoever is speaking is stopped, and nobody waiting
/// starts. With nobody speaking, whoever is writing a reply is told to stop.
pub(crate) fn interrupt(
    conn: &mut Connection,
    events: &broadcast::Sender<SpeechCommand>,
    call_id: &str,
) -> BridgeResult<(Call, bool)> {
    let mut stop = Vec::new();
    let result = change(conn, events, call_id, |tx, call| {
        let mut changed = hold_queue(tx, &call.id)?;
        let mut stmt = tx
            .prepare("SELECT id FROM call_speeches WHERE call_id = ?1 AND state <> 'done'")
            .map_err(|err| map_sqlite_err("prepare unfinished speech", &err))?;
        stop = stmt
            .query_map(params![call.id], |row| row.get::<_, String>(0))
            .and_then(Iterator::collect)
            .map_err(|err| map_sqlite_err("read unfinished speech", &err))?;
        // A speech the worker never settled is still told to stop, but doesn't count as speaking.
        if speaking(tx, &call.id)?.is_none() {
            for hand in hands(tx, &call.id)? {
                if hand.state == HandState::Called && hand.draft.is_none() {
                    changed |= drop_hand(tx, &call.id, &hand.agent_id)?;
                }
            }
        }
        Ok(changed)
    })?;
    for speech_id in stop {
        let _ = events.send(SpeechCommand::Stop { speech_id });
    }
    Ok(result)
}

/// An agent's runner hands in the reply it was called on for. It is spoken when the floor is free.
pub(crate) fn say(
    conn: &mut Connection,
    events: &broadcast::Sender<SpeechCommand>,
    call_id: &str,
    agent_id: &str,
    text: &str,
    request_id: Option<&str>,
) -> BridgeResult<Speech> {
    let text = require_non_empty("text", text)?;
    if text.chars().count() > MAX_CALL_LINE_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "text exceeds {MAX_CALL_LINE_CHARS} characters"
        )));
    }
    let mut speech = None;
    change(conn, events, call_id, |tx, call| {
        let Some(agent) = present_agent(call, agent_id) else {
            return Err(BridgeError::InvalidInput(format!(
                "agent '{agent_id}' is not in this call"
            )));
        };
        if !has_replies_left(agent) {
            return Err(BridgeError::Conflict(format!(
                "agent '{agent_id}' has reached its reply budget for this call"
            )));
        }
        let waiting = hand(tx, &call.id, &agent.handle)?.filter(|h| {
            h.state == HandState::Called
                && h.draft.is_none()
                && request_id.is_none_or(|id| id == h.request_id)
        });
        let Some(mut waiting) = waiting else {
            return Err(BridgeError::Conflict(format!(
                "agent '{agent_id}' has not been called on"
            )));
        };
        // Masked before the worker sees it, so the vendor never gets a credential and
        // `played_chars` counts into the same text the transcript keeps.
        let said = Speech {
            speech_id: Uuid::new_v4().to_string(),
            call_id: call.id.clone(),
            project_slug: call.project_slug.clone(),
            agent_id: agent.handle.clone(),
            text: redact_secrets(text),
        };
        waiting.draft = Some(said.text.clone());
        waiting.speech_id = Some(said.speech_id.clone());
        put_hand(tx, &call.id, &waiting)?;
        speech = Some(said);
        Ok(true)
    })?;
    speech.ok_or_else(|| BridgeError::Storage("speech was not queued".to_string()))
}

/// An agent's runner answers a request for a draft, or passes on a request.
pub(crate) fn submit(
    conn: &mut Connection,
    events: &broadcast::Sender<SpeechCommand>,
    call_id: &str,
    agent_id: &str,
    reply: &HandReply,
) -> BridgeResult<(Call, bool)> {
    let text = reply
        .text
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty());
    if text.is_some_and(|t| t.chars().count() > MAX_CALL_LINE_CHARS) {
        return Err(BridgeError::InvalidInput(format!(
            "text exceeds {MAX_CALL_LINE_CHARS} characters"
        )));
    }
    change(conn, events, call_id, |tx, call| {
        let agent = present_agent(call, agent_id).ok_or(BridgeError::Forbidden)?;
        let waiting = hand(tx, &call.id, &agent.handle)?
            .filter(|h| h.draft.is_none() && h.request_id == reply.request_id);
        let Some(mut waiting) = waiting else {
            return Err(BridgeError::Conflict(
                "that request is no longer open".to_string(),
            ));
        };
        let Some(text) = text else {
            // Called on while it was deciding whether to speak: now it is asked outright.
            if waiting.state == HandState::Called
                && waiting.wants == WANTS_DRAFT
                && has_replies_left(agent)
            {
                request(
                    tx,
                    &call.id,
                    &agent.handle,
                    HandState::Called,
                    waiting.reason,
                )?;
            } else {
                drop_hand(tx, &call.id, &agent.handle)?;
            }
            return Ok(true);
        };
        if !has_replies_left(agent) {
            return Err(BridgeError::Conflict(format!(
                "agent '{agent_id}' has reached its reply budget for this call"
            )));
        }
        let preview = redact_secrets(reply.preview.trim());
        waiting.preview = Some(
            preview
                .lines()
                .next()
                .unwrap_or_default()
                .chars()
                .take(MAX_HAND_PREVIEW_CHARS)
                .collect(),
        );
        waiting.draft = Some(redact_secrets(text));
        if waiting.state == HandState::Drafting {
            waiting.state = HandState::Raised;
            waiting.raised_at = Some(now_rfc3339());
            waiting.stale = moved_past(tx, &call.id, waiting.based_on_seq)?;
        }
        put_hand(tx, &call.id, &waiting)?;
        Ok(true)
    })
}

/// A person asked an agent to change one of its proposals, which calls on it.
pub(crate) fn feedback_asked(conn: &Connection, call: &Call, agent_id: &str) -> BridgeResult<()> {
    if let Some(agent) = present_agent(call, agent_id)
        && has_replies_left(agent)
    {
        request(
            conn,
            &call.id,
            &agent.handle,
            HandState::Called,
            HandReason::Feedback,
        )?;
    }
    Ok(())
}

/// Acts on a finished line from a person: calling on whoever it addresses, and marking drafts it
/// has moved past. Returns whether a hand changed.
pub(crate) fn heard(conn: &Connection, call: &Call, text: &str) -> BridgeResult<bool> {
    let agents: Vec<&CallParticipant> = call
        .participants
        .iter()
        .filter(|p| p.kind == ParticipantKind::Agent && p.left_at.is_none())
        .collect();
    let mut names = Vec::with_capacity(agents.len());
    for agent in &agents {
        names.push(names_of(conn, &call.id, &agent.handle)?);
    }
    let everyone = names.concat();
    let mut changed = false;
    let mut addressed = false;
    for (agent, own) in agents.iter().zip(&names) {
        let how = address(text, own, &everyone);
        addressed |= how.is_some();
        changed |= match how {
            Some(Address::CallOn) => call_on_agent(conn, &call.id, agent, HandReason::Addressed)?,
            Some(Address::Question) if has_replies_left(agent) => {
                request(
                    conn,
                    &call.id,
                    &agent.handle,
                    HandState::Called,
                    HandReason::Addressed,
                )?;
                true
            }
            Some(Address::Stop) => {
                let dropped = drop_hand(conn, &call.id, &agent.handle)?;
                if dropped {
                    cool(conn, &call.id, &agent.handle)?;
                }
                dropped
            }
            _ => false,
        };
    }
    if addressed {
        routing::handled(conn, &call.id)?;
    }
    for mut hand in hands(conn, &call.id)? {
        if hand.state == HandState::Raised
            && !hand.stale
            && moved_past(conn, &call.id, hand.based_on_seq)?
        {
            hand.stale = true;
            put_hand(conn, &call.id, &hand)?;
            changed = true;
        }
    }
    Ok(changed)
}

/// Follows a report on a speech: measuring how fast it started, and on its end starting the
/// agent's cooldown. A reply that was cut off keeps the others waiting, so that nobody talks over
/// whoever cut it off.
pub(crate) fn reported(
    conn: &Connection,
    call: &Call,
    speech_id: &str,
    state: SpeechState,
    played: Option<usize>,
) -> BridgeResult<()> {
    let (agent, text, preview, based_on_seq, called_at): (
        String,
        String,
        Option<String>,
        Option<i64>,
        Option<String>,
    ) = conn
        .query_row(
            "SELECT agent_id, text, preview, based_on_seq, prepared_call_at \
             FROM call_speeches WHERE id = ?1",
            params![speech_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .map_err(|err| map_sqlite_err("read speech", &err))?;
    if state == SpeechState::Started {
        if let Some(called_at) = called_at {
            let ms = i64::try_from(
                now_utc()
                    .duration_since(parse_timestamp(&called_at)?)
                    .as_millis(),
            )
            .unwrap_or(i64::MAX)
            .max(0);
            conn.execute(
                "UPDATE call_speeches SET start_latency_ms = ?2 WHERE id = ?1",
                params![speech_id, ms],
            )
            .map_err(|err| map_sqlite_err("save speech latency", &err))?;
            if ms > LATENCY_TARGET_MS {
                warn!(call = %call.id, %agent, ms, "a prepared answer started late");
            } else {
                info!(call = %call.id, %agent, ms, "a prepared answer started");
            }
        }
        return Ok(());
    }
    cool(conn, &call.id, &agent)?;
    if state == SpeechState::Finished {
        return Ok(());
    }
    hold_queue(conn, &call.id)?;
    // Not a word of it was heard, so the hand goes back up.
    if state == SpeechState::Interrupted
        && played == Some(0)
        && call.is_active()
        && present_agent(call, &agent).is_some()
        && hand(conn, &call.id, &agent)?.is_none()
    {
        let now = now_rfc3339();
        put_hand(
            conn,
            &call.id,
            &Hand {
                preview: preview
                    .or_else(|| Some(text.chars().take(MAX_HAND_PREVIEW_CHARS).collect())),
                agent_id: agent,
                state: HandState::Raised,
                reason: HandReason::CalledOn,
                wants: WANTS_ANSWER.to_string(),
                request_id: Uuid::new_v4().to_string(),
                draft: Some(text),
                speech_id: None,
                based_on_seq: based_on_seq.unwrap_or(0),
                stale: false,
                prepared: false,
                requested_at: now.clone(),
                raised_at: Some(now),
                called_at: None,
            },
        )?;
    }
    Ok(())
}

/// What time alone changes on a floor: drafts age, unanswered requests lapse, and a reply the
/// worker never settled gives up the floor. Returns whether something changed and what to speak.
pub(crate) fn age(conn: &Connection, call: &Call) -> BridgeResult<(bool, Option<Speech>)> {
    let aged = conn
        .execute(
            "UPDATE call_hands SET stale = 1 \
             WHERE call_id = ?1 AND state = 'raised' AND stale = 0 AND raised_at < ?2",
            params![call.id, ago(STALE_AFTER_SECS)],
        )
        .map_err(|err| map_sqlite_err("age call hands", &err))?;
    // Feedback waits for as long as its agent is held.
    let lapsed = conn
        .execute(
            "DELETE FROM call_hands WHERE call_id = ?1 AND state <> 'raised' \
             AND draft IS NULL AND reason <> 'feedback' AND requested_at < ?2",
            params![call.id, ago(HAND_REQUEST_SECS)],
        )
        .map_err(|err| map_sqlite_err("lapse call hands", &err))?;
    let speech = release(conn, call)?;
    Ok((aged + lapsed > 0 || speech.is_some(), speech))
}

#[cfg(test)]
#[path = "floor_tests.rs"]
mod tests;
