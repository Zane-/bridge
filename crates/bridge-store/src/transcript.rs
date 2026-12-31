//! What is said in a call: captions while it is being said, and the saved transcript.
//!
//! Every function here runs with the database connection held, and sends its captions before
//! letting go of it, so captions go out in the order they are saved.

use bridge_core::{
    BridgeError, BridgeResult, Call, CallLine, HeardLine, LATE_LINE_SECS, MAX_CALL_LINE_CHARS,
    MAX_UTTERANCE_ID_CHARS, ParticipantKind, Speech, SpeechCommand, SpeechReport, SpeechState,
    now_rfc3339, now_utc, redact_secrets,
};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::calls::{require_active_call, require_call};
use crate::helpers::{map_sqlite_err, require_non_empty};

const LINE_COLUMNS: &str =
    "seq, call_id, agent_id, kind, utterance_id, text, started_at_ms, interrupted, attachment_id";

/// A speech the worker has not started.
const QUEUED: &str = "queued";
/// A speech being played.
const SPEAKING: &str = "speaking";
/// A speech the worker is finished with.
const DONE: &str = "done";

fn row_to_line(row: &Row<'_>, project_slug: &str) -> rusqlite::Result<CallLine> {
    let kind: String = row.get(3)?;
    Ok(CallLine {
        seq: row.get(0)?,
        call_id: row.get(1)?,
        project_slug: project_slug.to_string(),
        speaker: row.get(2)?,
        kind: if kind == ParticipantKind::Agent.as_str() {
            ParticipantKind::Agent
        } else {
            ParticipantKind::Human
        },
        utterance_id: row.get(4)?,
        text: row.get(5)?,
        started_at_ms: row.get(6)?,
        is_final: true,
        interrupted: row.get(7)?,
        attachment_id: row.get(8)?,
    })
}

/// The handle as the call records it, for someone who is or was in it as `kind`.
fn participant<'a>(call: &'a Call, handle: &str, kind: ParticipantKind) -> Option<&'a str> {
    call.participants
        .iter()
        .find(|p| p.kind == kind && p.handle.eq_ignore_ascii_case(handle))
        .map(|p| p.handle.as_str())
}

fn since(rfc3339: &str) -> BridgeResult<jiff::SignedDuration> {
    let then: jiff::Timestamp = rfc3339
        .parse()
        .map_err(|err| BridgeError::Storage(format!("stored call time '{rfc3339}': {err}")))?;
    Ok(now_utc().duration_since(then))
}

pub(crate) fn millis_into(call: &Call) -> BridgeResult<i64> {
    Ok(i64::try_from(since(&call.started_at)?.as_millis())
        .unwrap_or(i64::MAX)
        .max(0))
}

fn check_length(what: &str, value: &str, most: usize) -> BridgeResult<()> {
    if value.chars().count() > most {
        return Err(BridgeError::InvalidInput(format!(
            "{what} exceeds {most} characters"
        )));
    }
    Ok(())
}

/// Saves a finished line and returns its place in the transcript.
pub(crate) fn insert_line(conn: &Connection, line: &CallLine) -> BridgeResult<i64> {
    conn.execute(
        "INSERT INTO call_lines \
         (call_id, agent_id, kind, utterance_id, text, started_at_ms, interrupted, created_at, \
          attachment_id) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            line.call_id,
            line.speaker,
            line.kind.as_str(),
            line.utterance_id,
            line.text,
            line.started_at_ms,
            line.interrupted,
            now_rfc3339(),
            line.attachment_id,
        ],
    )
    .map_err(|err| map_sqlite_err("insert transcript line", &err))?;
    Ok(conn.last_insert_rowid())
}

fn send<T>(events: &broadcast::Sender<T>, event: T) {
    // Nobody listening is fine: the transcript is saved either way.
    let _ = events.send(event);
}

/// Takes what the worker heard a person say. Returns the caption sent, or `None` when the post was
/// for an utterance that is already over.
pub(crate) fn heard_line(
    conn: &mut Connection,
    events: &broadcast::Sender<CallLine>,
    call_id: &str,
    heard: &HeardLine,
) -> BridgeResult<Option<CallLine>> {
    let utterance_id = require_non_empty("utterance_id", &heard.utterance_id)?.to_string();
    check_length("utterance_id", &utterance_id, MAX_UTTERANCE_ID_CHARS)?;
    check_length("text", &heard.text, MAX_CALL_LINE_CHARS)?;
    if heard.started_at_ms < 0 {
        return Err(BridgeError::InvalidInput(
            "started_at_ms must not be negative".to_string(),
        ));
    }
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin transcript line", &err))?;
    let call = require_call(&tx, call_id)?;
    if let Some(ended_at) = call.ended_at.as_deref()
        && (!heard.is_final || since(ended_at)?.as_secs() > LATE_LINE_SECS)
    {
        return Err(BridgeError::Conflict("this call has ended".to_string()));
    }
    let speaker = participant(&call, &heard.speaker, ParticipantKind::Human)
        .ok_or_else(|| {
            BridgeError::InvalidInput(format!("'{}' has not been in this call", heard.speaker))
        })?
        .to_string();
    let over: bool = tx
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM call_lines \
             WHERE call_id = ?1 AND kind = 'human' AND agent_id = ?2 AND utterance_id = ?3)",
            params![call.id, speaker, utterance_id],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("check transcript line", &err))?;
    if over {
        return Ok(None);
    }
    let mut line = CallLine {
        seq: None,
        call_id: call.id,
        project_slug: call.project_slug,
        utterance_id,
        speaker,
        kind: ParticipantKind::Human,
        text: redact_secrets(heard.text.trim()),
        started_at_ms: heard.started_at_ms,
        is_final: heard.is_final,
        interrupted: false,
        attachment_id: None,
    };
    // An utterance that came to nothing still sends its last caption, which clears the others.
    if line.is_final && !line.text.is_empty() {
        line.seq = Some(insert_line(&tx, &line)?);
    }
    tx.commit()
        .map_err(|err| map_sqlite_err("commit transcript line", &err))?;
    send(events, line.clone());
    Ok(Some(line))
}

/// Hands an agent's reply to the worker to speak.
pub(crate) fn request_speech(
    conn: &mut Connection,
    events: &broadcast::Sender<SpeechCommand>,
    call_id: &str,
    agent_id: &str,
    text: &str,
) -> BridgeResult<Speech> {
    let text = require_non_empty("text", text)?;
    check_length("text", text, MAX_CALL_LINE_CHARS)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin speech", &err))?;
    let call = require_active_call(&tx, call_id)?;
    let Some(agent_part) = call.participants.iter().find(|p| {
        p.kind == ParticipantKind::Agent
            && p.left_at.is_none()
            && p.handle.eq_ignore_ascii_case(agent_id)
    }) else {
        return Err(BridgeError::InvalidInput(format!(
            "agent '{agent_id}' is not in this call"
        )));
    };
    if let (Some(used), Some(budget)) = (agent_part.replies_used, agent_part.reply_budget)
        && budget > 0
        && used >= budget
    {
        return Err(BridgeError::Conflict(format!(
            "agent '{agent_id}' has reached its reply budget ({used}/{budget}) for this call"
        )));
    }
    let agent = agent_part.handle.clone();
    let speech = Speech {
        speech_id: Uuid::new_v4().to_string(),
        call_id: call.id,
        project_slug: call.project_slug,
        agent_id: agent,
        // Masked before the worker sees it, so the vendor never gets a credential and
        // `played_chars` counts into the same text the transcript keeps.
        text: redact_secrets(text),
    };
    tx.execute(
        "INSERT INTO call_speeches (id, call_id, agent_id, text, state, created_at) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            speech.speech_id,
            speech.call_id,
            speech.agent_id,
            speech.text,
            QUEUED,
            now_rfc3339()
        ],
    )
    .map_err(|err| map_sqlite_err("insert speech", &err))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit speech", &err))?;
    send(events, SpeechCommand::Speak(speech.clone()));
    Ok(speech)
}

/// Tells the worker to stop whatever an agent has not finished saying in a call. Its reports on
/// those speeches are still taken.
pub(crate) fn stop_speeches(
    conn: &Connection,
    events: &broadcast::Sender<SpeechCommand>,
    call_id: &str,
    agent_id: &str,
) -> BridgeResult<()> {
    let mut stmt = conn
        .prepare(
            "SELECT id FROM call_speeches \
             WHERE call_id = ?1 AND agent_id = ?2 COLLATE NOCASE AND state <> ?3 \
             ORDER BY rowid",
        )
        .map_err(|err| map_sqlite_err("prepare unfinished speech", &err))?;
    let unfinished: Vec<String> = stmt
        .query_map(params![call_id, agent_id, DONE], |row| row.get(0))
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("read unfinished speech", &err))?;
    for speech_id in unfinished {
        send(events, SpeechCommand::Stop { speech_id });
    }
    Ok(())
}

/// Takes the worker's report on a speech. A finished or cut-off one joins the transcript with only
/// what was played. Returns the caption sent, or `None` when the report changed nothing.
pub(crate) fn report_speech(
    conn: &mut Connection,
    events: &broadcast::Sender<CallLine>,
    call_id: &str,
    speech_id: &str,
    report: SpeechReport,
) -> BridgeResult<Option<CallLine>> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin speech report", &err))?;
    let call = require_call(&tx, call_id)?;
    let (agent, text, state, started_at_ms): (String, String, String, Option<i64>) = tx
        .query_row(
            "SELECT agent_id, text, state, started_at_ms FROM call_speeches \
             WHERE id = ?1 AND call_id = ?2",
            params![speech_id, call.id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .map_err(|err| map_sqlite_err("read speech", &err))?
        .ok_or_else(|| BridgeError::NotFound(format!("speech '{speech_id}'")))?;
    if state == DONE || (report.state == SpeechState::Started && state == SPEAKING) {
        return Ok(None);
    }
    let played = match report.state {
        SpeechState::Started | SpeechState::Finished => None,
        SpeechState::Interrupted => Some(report.played_chars.ok_or_else(|| {
            BridgeError::InvalidInput(
                "played_chars is required for an interrupted speech".to_string(),
            )
        })?),
        SpeechState::Failed => Some(report.played_chars.unwrap_or(0)),
    };
    let length = text.chars().count();
    if played.is_some_and(|chars| chars > length) {
        return Err(BridgeError::InvalidInput(format!(
            "played_chars exceeds the {length} characters of the speech"
        )));
    }
    let started_at_ms = match started_at_ms {
        Some(at) => at,
        None => millis_into(&call)?,
    };
    let is_final = report.state != SpeechState::Started;
    let mut line = CallLine {
        seq: None,
        call_id: call.id,
        project_slug: call.project_slug,
        utterance_id: speech_id.to_string(),
        speaker: agent,
        kind: ParticipantKind::Agent,
        text: played.map_or_else(|| text.clone(), |chars| text.chars().take(chars).collect()),
        started_at_ms,
        is_final,
        interrupted: played.is_some(),
        attachment_id: None,
    };
    tx.execute(
        "UPDATE call_speeches SET state = ?2, started_at_ms = ?3 WHERE id = ?1",
        params![
            speech_id,
            if is_final { DONE } else { SPEAKING },
            started_at_ms
        ],
    )
    .map_err(|err| map_sqlite_err("update speech", &err))?;
    // Speech cut off or failed before a word was heard was never said.
    let never_said = line.interrupted && line.text.is_empty();
    if is_final && !never_said {
        line.seq = Some(insert_line(&tx, &line)?);
    }
    tx.commit()
        .map_err(|err| map_sqlite_err("commit speech report", &err))?;
    send(events, line.clone());
    Ok(Some(line))
}

/// A call's transcript in order, starting after the line `after`.
pub(crate) fn list_call_lines(
    conn: &Connection,
    call_id: &str,
    after: i64,
    limit: u32,
) -> BridgeResult<Vec<CallLine>> {
    let call = require_call(conn, call_id)?;
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {LINE_COLUMNS} FROM call_lines \
             WHERE call_id = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3"
        ))
        .map_err(|err| map_sqlite_err("prepare transcript", &err))?;
    stmt.query_map(params![call.id, after, limit], |row| {
        row_to_line(row, &call.project_slug)
    })
    .and_then(Iterator::collect)
    .map_err(|err| map_sqlite_err("read transcript", &err))
}
