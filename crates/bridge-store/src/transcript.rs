//! A call's transcript, and the lines agents were asked to speak.

use bridge_core::{
    BridgeError, BridgeResult, Call, CallLine, Caption, MAX_CALL_LINE_CHARS,
    MAX_UTTERANCE_ID_CHARS, ParticipantKind, Speech, SpeechState, TRANSCRIPT_GRACE_SECS, now_utc,
    redact_secrets,
};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use uuid::Uuid;

use crate::calls::require_call;
use crate::helpers::{map_sqlite_err, require_non_empty};

const LINE_COLUMNS: &str = "l.call_id, c.project_slug, l.utterance_id, l.agent_id, l.kind, \
                            l.text, l.interrupted, l.started_at_ms";

fn row_to_line(row: &Row<'_>) -> rusqlite::Result<CallLine> {
    let kind: String = row.get(4)?;
    Ok(CallLine {
        call_id: row.get(0)?,
        project_slug: row.get(1)?,
        utterance_id: row.get(2)?,
        handle: row.get(3)?,
        kind: if kind == ParticipantKind::Agent.as_str() {
            ParticipantKind::Agent
        } else {
            ParticipantKind::Human
        },
        text: row.get(5)?,
        is_final: true,
        interrupted: row.get(6)?,
        started_at_ms: row.get(7)?,
    })
}

/// A call's stored lines, in the order they were begun.
pub(crate) fn list_lines(
    conn: &Connection,
    call_id: &str,
    limit: u32,
    offset: u32,
) -> BridgeResult<Vec<CallLine>> {
    conn.prepare(&format!(
        "SELECT {LINE_COLUMNS} FROM call_lines l JOIN calls c ON c.id = l.call_id \
         WHERE l.call_id = ?1 ORDER BY l.started_at_ms, l.rowid LIMIT ?2 OFFSET ?3"
    ))
    .and_then(|mut stmt| {
        stmt.query_map(params![call_id, limit, offset], row_to_line)
            .and_then(Iterator::collect)
    })
    .map_err(|err| map_sqlite_err("list call lines", &err))
}

fn insert_line(conn: &Connection, line: &CallLine) -> BridgeResult<()> {
    conn.execute(
        "INSERT INTO call_lines \
         (call_id, utterance_id, agent_id, kind, text, interrupted, started_at_ms) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            line.call_id,
            line.utterance_id,
            line.handle,
            line.kind.as_str(),
            line.text,
            line.interrupted,
            line.started_at_ms
        ],
    )
    .map_err(|err| map_sqlite_err("store call line", &err))?;
    Ok(())
}

/// Whether the call ended so recently that the worker may still be finishing someone's line.
fn just_ended(call: &Call) -> bool {
    call.ended_at
        .as_deref()
        .and_then(|at| at.parse::<jiff::Timestamp>().ok())
        .is_some_and(|at| now_utc().as_second() - at.as_second() <= TRANSCRIPT_GRACE_SECS)
}

/// Checks a person's caption and stores it if it is final. Returns the line to broadcast, or
/// `None` for a revision of a line that is already finished, or of a call that has ended.
pub(crate) fn add_caption(
    conn: &mut Connection,
    caption: &Caption,
) -> BridgeResult<Option<CallLine>> {
    let utterance_id = require_non_empty("utterance_id", &caption.utterance_id)?;
    if utterance_id.chars().count() > MAX_UTTERANCE_ID_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "utterance_id exceeds {MAX_UTTERANCE_ID_CHARS} characters"
        )));
    }
    if caption.text.chars().count() > MAX_CALL_LINE_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "a transcript line exceeds {MAX_CALL_LINE_CHARS} characters"
        )));
    }
    if caption.started_at_ms < 0 {
        return Err(BridgeError::InvalidInput(
            "started_at_ms must not be negative".to_string(),
        ));
    }
    // A partial never writes, so it doesn't wait for the write lock.
    let behavior = if caption.is_final {
        TransactionBehavior::Immediate
    } else {
        TransactionBehavior::Deferred
    };
    let tx = conn
        .transaction_with_behavior(behavior)
        .map_err(|err| map_sqlite_err("begin caption", &err))?;
    let call = require_call(&tx, &caption.call_id)?;
    // The speaker is whoever joined under this handle, spelled as they joined.
    let speaker = call
        .participants
        .iter()
        .find(|p| {
            p.kind == ParticipantKind::Human && p.handle.eq_ignore_ascii_case(&caption.handle)
        })
        .ok_or_else(|| {
            BridgeError::InvalidInput(format!("'{}' has not joined this call", caption.handle))
        })?;
    if !call.is_active() {
        if !caption.is_final {
            return Ok(None);
        }
        if !just_ended(&call) {
            return Err(BridgeError::Conflict("this call has ended".to_string()));
        }
    }
    let finished: bool = tx
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM call_lines WHERE call_id = ?1 AND utterance_id = ?2)",
            params![call.id, utterance_id],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("check call line", &err))?;
    if finished {
        return Ok(None);
    }
    let line = CallLine {
        call_id: call.id.clone(),
        project_slug: call.project_slug.clone(),
        utterance_id: utterance_id.to_string(),
        handle: speaker.handle.clone(),
        kind: ParticipantKind::Human,
        // Speech is never something a person typed, so it is always masked.
        text: redact_secrets(caption.text.trim()),
        is_final: caption.is_final,
        interrupted: false,
        started_at_ms: caption.started_at_ms,
    };
    // An empty final line only clears the caption that was being revised.
    if line.is_final && !line.text.is_empty() {
        insert_line(&tx, &line)?;
        tx.commit()
            .map_err(|err| map_sqlite_err("commit caption", &err))?;
    }
    Ok(Some(line))
}

/// Records what an agent in a running call is about to say.
pub(crate) fn create_speech(
    conn: &mut Connection,
    call_id: &str,
    agent_id: &str,
    text: &str,
) -> BridgeResult<Speech> {
    let text = redact_secrets(require_non_empty("text", text)?);
    if text.chars().count() > MAX_CALL_LINE_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "a spoken line exceeds {MAX_CALL_LINE_CHARS} characters"
        )));
    }
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin speech", &err))?;
    let call = require_call(&tx, call_id)?;
    let agent = call
        .participants
        .iter()
        .find(|p| {
            p.kind == ParticipantKind::Agent
                && p.left_at.is_none()
                && p.handle.eq_ignore_ascii_case(agent_id)
        })
        .ok_or_else(|| BridgeError::Conflict(format!("agent '{agent_id}' is not in this call")))?;
    let speech = Speech {
        id: Uuid::new_v4().to_string(),
        call_id: call.id.clone(),
        agent_id: agent.handle.clone(),
        text,
        state: SpeechState::Pending,
        played_chars: None,
    };
    tx.execute(
        "INSERT INTO call_speech (id, call_id, agent_id, text, state) \
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            speech.id,
            speech.call_id,
            speech.agent_id,
            speech.text,
            speech.state.as_str()
        ],
    )
    .map_err(|err| map_sqlite_err("store speech", &err))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit speech", &err))?;
    Ok(speech)
}

fn get_speech(
    conn: &Connection,
    call_id: &str,
    speech_id: &str,
) -> BridgeResult<Option<(Speech, Option<i64>)>> {
    conn.query_row(
        "SELECT id, call_id, agent_id, text, state, played_chars, started_at_ms \
         FROM call_speech WHERE id = ?1 AND call_id = ?2",
        params![speech_id, call_id],
        |row| {
            let state: String = row.get(4)?;
            let speech = Speech {
                id: row.get(0)?,
                call_id: row.get(1)?,
                agent_id: row.get(2)?,
                text: row.get(3)?,
                state: SpeechState::from_name(&state).unwrap_or(SpeechState::Failed),
                played_chars: row.get(5)?,
            };
            Ok((speech, row.get(6)?))
        },
    )
    .optional()
    .map_err(|err| map_sqlite_err("read speech", &err))
}

/// Applies the worker's report. Returns the speech, and the transcript line if this report added
/// one.
pub(crate) fn report_speech(
    conn: &mut Connection,
    call_id: &str,
    speech_id: &str,
    state: SpeechState,
    played_chars: Option<u32>,
) -> BridgeResult<(Speech, Option<CallLine>)> {
    if state == SpeechState::Pending {
        return Err(BridgeError::InvalidInput(
            "state must be started, finished, interrupted or failed".to_string(),
        ));
    }
    if state == SpeechState::Interrupted && played_chars.is_none() {
        return Err(BridgeError::InvalidInput(
            "played_chars is required for an interrupted line".to_string(),
        ));
    }
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin speech report", &err))?;
    let call = require_call(&tx, call_id)?;
    let (mut speech, started_at_ms) = get_speech(&tx, call_id, speech_id)?
        .ok_or_else(|| BridgeError::NotFound(format!("speech '{speech_id}'")))?;
    if speech.state.is_over() {
        return Ok((speech, None));
    }
    let now_ms = now_utc().as_millisecond();
    let started_at_ms = started_at_ms.unwrap_or(now_ms);
    speech.state = state;
    speech.played_chars = match state {
        SpeechState::Interrupted | SpeechState::Failed => played_chars,
        _ => None,
    };
    // What the transcript gets: how much was played, and whether that was short of all of it.
    let heard = match state {
        SpeechState::Finished => Some((speech.text.clone(), false)),
        SpeechState::Interrupted | SpeechState::Failed => speech
            .played_chars
            .filter(|played| state == SpeechState::Interrupted || *played > 0)
            .map(|played| {
                let played = usize::try_from(played).unwrap_or(usize::MAX);
                (speech.text.chars().take(played).collect(), true)
            }),
        SpeechState::Pending | SpeechState::Started => None,
    };
    tx.execute(
        "UPDATE call_speech SET state = ?2, played_chars = ?3, started_at_ms = ?4 WHERE id = ?1",
        params![
            speech.id,
            speech.state.as_str(),
            speech.played_chars,
            started_at_ms
        ],
    )
    .map_err(|err| map_sqlite_err("update speech", &err))?;
    let line = heard.map(|(text, interrupted)| CallLine {
        call_id: call.id.clone(),
        project_slug: call.project_slug.clone(),
        utterance_id: speech.id.clone(),
        handle: speech.agent_id.clone(),
        kind: ParticipantKind::Agent,
        text,
        is_final: true,
        interrupted,
        started_at_ms,
    });
    if let Some(line) = &line {
        insert_line(&tx, line)?;
    }
    tx.commit()
        .map_err(|err| map_sqlite_err("commit speech report", &err))?;
    Ok((speech, line))
}
