//! Screenshots shared in a call, and the summary an agent writes once it ends.

use bridge_core::{
    BridgeError, BridgeResult, Call, CallLine, CallProposal, CallSummary, MAX_CALL_LINE_CHARS,
    MAX_CALL_SCREENSHOTS, MAX_CALL_SUMMARY_CHARS, MAX_OPEN_PROPOSALS,
    MAX_PROPOSAL_DESCRIPTION_CHARS, MAX_PROPOSAL_SCREENSHOTS, MAX_SUMMARY_PROPOSALS,
    NewCallSummary, NewProposal, ParticipantKind, SCREENSHOT_LINE, SUMMARY_CLAIM_SECS,
    SUMMARY_WINDOW_SECS, SpeechCommand, SummaryProposal, now_rfc3339, now_utc, redact_secrets,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use tokio::sync::broadcast;

use crate::calls::{ensure_usage_row, require_active_call, require_call};
use crate::helpers::{map_sqlite_err, require_non_empty};
use crate::transcript::{insert_line, millis_into};
use crate::{floor, proposals};

/// The summary of a call, once written.
pub(crate) fn load_summary(conn: &Connection, call_id: &str) -> BridgeResult<Option<CallSummary>> {
    conn.query_row(
        "SELECT text, claimed_by, created_at FROM call_summaries \
         WHERE call_id = ?1 AND text IS NOT NULL",
        params![call_id],
        |row| {
            Ok(CallSummary {
                text: row.get(0)?,
                author: row.get(1)?,
                created_at: row.get(2)?,
            })
        },
    )
    .optional()
    .map_err(|err| map_sqlite_err("read call summary", &err))
}

/// Seconds since a stored RFC 3339 time.
fn age_secs(rfc3339: &str) -> BridgeResult<i64> {
    let then: jiff::Timestamp = rfc3339
        .parse()
        .map_err(|err| BridgeError::Storage(format!("stored call time '{rfc3339}': {err}")))?;
    Ok(now_utc().duration_since(then).as_secs())
}

/// The line already sharing `attachment_id` for this person.
fn shared_line(
    conn: &Connection,
    call: &Call,
    speaker: &str,
    attachment_id: &str,
) -> BridgeResult<Option<CallLine>> {
    conn.query_row(
        "SELECT seq, utterance_id, text, started_at_ms FROM call_lines \
         WHERE call_id = ?1 AND kind = 'human' AND agent_id = ?2 AND attachment_id = ?3",
        params![call.id, speaker, attachment_id],
        |row| {
            Ok(CallLine {
                seq: row.get(0)?,
                call_id: call.id.clone(),
                project_slug: call.project_slug.clone(),
                utterance_id: row.get(1)?,
                speaker: speaker.to_string(),
                kind: ParticipantKind::Human,
                text: row.get(2)?,
                started_at_ms: row.get(3)?,
                is_final: true,
                interrupted: false,
                attachment_id: Some(attachment_id.to_string()),
            })
        },
    )
    .optional()
    .map_err(|err| map_sqlite_err("read call screenshot", &err))
}

/// Adds a screenshot to the transcript of a running call. The attachment has to be an image of the
/// call's own project, so sharing never widens who can open a file.
///
/// A caption is said to the room: one that names an agent gets it a turn, as a spoken line would.
/// The call is returned when that moved the floor.
pub(crate) fn share_screenshot(
    conn: &mut Connection,
    captions: &broadcast::Sender<CallLine>,
    commands: &broadcast::Sender<SpeechCommand>,
    call_id: &str,
    handle: &str,
    attachment_id: &str,
    caption: &str,
) -> BridgeResult<(CallLine, Option<Call>)> {
    let attachment_id = require_non_empty("attachment_id", attachment_id)?;
    let caption = caption.trim();
    if caption.chars().count() > MAX_CALL_LINE_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "caption exceeds {MAX_CALL_LINE_CHARS} characters"
        )));
    }
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin screenshot", &err))?;
    let call = require_active_call(&tx, call_id)?;
    let speaker = call
        .participants
        .iter()
        .find(|p| {
            p.kind == ParticipantKind::Human
                && p.left_at.is_none()
                && p.handle.eq_ignore_ascii_case(handle)
        })
        .map(|p| p.handle.clone())
        .ok_or_else(|| BridgeError::Conflict("join the call before sharing in it".to_string()))?;
    let is_image: bool = tx
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM attachments \
             WHERE id = ?1 AND LOWER(project_slug) = LOWER(?2) AND archived_at IS NULL \
               AND content_type IN ('image/png', 'image/jpeg', 'image/gif', 'image/webp'))",
            params![attachment_id, call.project_slug],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("check screenshot attachment", &err))?;
    if !is_image {
        return Err(BridgeError::InvalidInput(
            "a screenshot is a PNG, JPEG, GIF or WebP image uploaded to the call's project"
                .to_string(),
        ));
    }
    if let Some(line) = shared_line(&tx, &call, &speaker, attachment_id)? {
        return Ok((line, None));
    }
    let shared: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM call_lines WHERE call_id = ?1 AND attachment_id IS NOT NULL",
            params![call.id],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("count call screenshots", &err))?;
    if usize::try_from(shared).unwrap_or(usize::MAX) >= MAX_CALL_SCREENSHOTS {
        return Err(BridgeError::Conflict(format!(
            "this call already has {MAX_CALL_SCREENSHOTS} screenshots"
        )));
    }
    let started_at_ms = millis_into(&call)?;
    let mut line = CallLine {
        seq: None,
        call_id: call.id,
        project_slug: call.project_slug,
        utterance_id: format!("screenshot:{attachment_id}"),
        speaker,
        kind: ParticipantKind::Human,
        text: if caption.is_empty() {
            SCREENSHOT_LINE.to_string()
        } else {
            redact_secrets(caption)
        },
        started_at_ms,
        is_final: true,
        interrupted: false,
        attachment_id: Some(attachment_id.to_string()),
    };
    line.seq = Some(insert_line(&tx, &line)?);
    let mut floor_call = None;
    let mut speech = None;
    if !caption.is_empty() {
        let call = require_call(&tx, &line.call_id)?;
        if floor::heard(&tx, &call, &line.text)? {
            speech = floor::release(&tx, &call)?;
            floor_call = Some(require_call(&tx, &call.id)?);
        }
    }
    tx.commit()
        .map_err(|err| map_sqlite_err("commit screenshot", &err))?;
    // Nobody listening is fine: the transcript is saved either way.
    let _ = captions.send(line.clone());
    floor::send(commands, speech);
    Ok((line, floor_call))
}

/// `wanted` without repeats, each one a screenshot shared in this call. A proposal so never
/// points at another project's file.
pub(crate) fn shared_screenshots(
    conn: &Connection,
    call_id: &str,
    wanted: &[String],
) -> BridgeResult<Vec<String>> {
    let mut kept: Vec<String> = Vec::new();
    for id in wanted.iter().map(|id| id.trim()) {
        if kept.iter().any(|seen| seen == id) {
            continue;
        }
        let shared: bool = conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM call_lines \
                 WHERE call_id = ?1 AND attachment_id = ?2)",
                params![call_id, id],
                |row| row.get(0),
            )
            .map_err(|err| map_sqlite_err("check call screenshot", &err))?;
        if !shared {
            return Err(BridgeError::InvalidInput(format!(
                "screenshot '{id}' was not shared in this call"
            )));
        }
        kept.push(id.to_string());
    }
    if kept.len() > MAX_PROPOSAL_SCREENSHOTS {
        return Err(BridgeError::InvalidInput(format!(
            "a proposal takes {MAX_PROPOSAL_SCREENSHOTS} screenshots at most"
        )));
    }
    Ok(kept)
}

/// Adds what a summary found missing from an ended call. One already proposed, whatever was
/// decided on it, is left out, as is anything past the open limit.
fn add_missed(
    conn: &Connection,
    call_id: &str,
    agent_id: &str,
    missed: &[SummaryProposal],
) -> BridgeResult<Vec<CallProposal>> {
    let known = proposals::list_proposals(conn, call_id)?;
    let mut titles: Vec<String> = known.iter().map(|p| p.title.to_lowercase()).collect();
    let mut open = known.iter().filter(|p| p.state.is_open()).count();
    let mut added = Vec::new();
    for proposal in missed.iter().take(MAX_SUMMARY_PROPOSALS) {
        // One bad entry from a model must not lose the summary with it.
        let (Ok(title), Ok(description)) = (
            proposals::title_text(&proposal.title),
            proposals::text(
                "description",
                &proposal.description,
                MAX_PROPOSAL_DESCRIPTION_CHARS,
            ),
        ) else {
            continue;
        };
        if open >= MAX_OPEN_PROPOSALS || titles.contains(&title.to_lowercase()) {
            continue;
        }
        let screenshots =
            shared_screenshots(conn, call_id, &proposal.screenshots).unwrap_or_default();
        titles.push(title.to_lowercase());
        open += 1;
        added.push(proposals::insert_proposal(
            conn,
            call_id,
            &NewProposal {
                kind: proposal.kind,
                title,
                description,
                screenshots,
                proposed_by: agent_id.to_string(),
                proposed_by_kind: ParticipantKind::Agent,
            },
        )?);
    }
    Ok(added)
}

/// The agent as the call records it, if it was in the call when it ended.
fn there_at_the_end<'a>(call: &'a Call, agent_id: &str) -> Option<&'a str> {
    call.participants
        .iter()
        .find(|p| {
            p.kind == ParticipantKind::Agent
                && p.left_at == call.ended_at
                && p.handle.eq_ignore_ascii_case(agent_id)
        })
        .map(|p| p.handle.as_str())
}

/// Who holds the job of writing a summary, since when, and whether it is done.
fn claim_of(conn: &Connection, call_id: &str) -> BridgeResult<Option<(String, String, bool)>> {
    conn.query_row(
        "SELECT claimed_by, claimed_at, text IS NOT NULL FROM call_summaries WHERE call_id = ?1",
        params![call_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .optional()
    .map_err(|err| map_sqlite_err("read summary claim", &err))
}

fn written() -> BridgeError {
    BridgeError::Conflict("this call already has its summary".to_string())
}

/// Gives an agent that was in an ended call the job of summarizing it.
pub(crate) fn claim_summary(
    conn: &mut Connection,
    call_id: &str,
    agent_id: &str,
) -> BridgeResult<Call> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin summary claim", &err))?;
    let call = require_call(&tx, call_id)?;
    let Some(ended_at) = call.ended_at.as_deref() else {
        return Err(BridgeError::Conflict(
            "this call is still running".to_string(),
        ));
    };
    let agent = there_at_the_end(&call, agent_id).ok_or(BridgeError::Forbidden)?;
    if age_secs(ended_at)? > SUMMARY_WINDOW_SECS {
        return Err(BridgeError::Conflict(
            "this call ended too long ago to summarize".to_string(),
        ));
    }
    if let Some((holder, since, done)) = claim_of(&tx, &call.id)? {
        if done {
            return Err(written());
        }
        if !holder.eq_ignore_ascii_case(agent) && age_secs(&since)? < SUMMARY_CLAIM_SECS {
            return Err(BridgeError::Conflict(format!(
                "'{holder}' is writing this call's summary"
            )));
        }
    }
    tx.execute(
        "INSERT INTO call_summaries (call_id, claimed_by, claimed_at) VALUES (?1, ?2, ?3) \
         ON CONFLICT (call_id) DO UPDATE SET claimed_by = excluded.claimed_by, \
             claimed_at = excluded.claimed_at",
        params![call.id, agent, now_rfc3339()],
    )
    .map_err(|err| map_sqlite_err("claim call summary", &err))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit summary claim", &err))?;
    Ok(call)
}

/// Saves the claiming agent's summary with what it found missing, and counts the turn's cost.
pub(crate) fn save_summary(
    conn: &mut Connection,
    call_id: &str,
    agent_id: &str,
    summary: &NewCallSummary,
) -> BridgeResult<(Call, Vec<CallProposal>)> {
    let text = require_non_empty("text", &summary.text)?;
    let session_id = require_non_empty("session_id", &summary.session_id)?;
    // A long one is cut rather than refused: there is no second turn to shorten it.
    let text: String = redact_secrets(text)
        .chars()
        .take(MAX_CALL_SUMMARY_CHARS)
        .collect();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin call summary", &err))?;
    let call = require_call(&tx, call_id)?;
    let holder = match claim_of(&tx, &call.id)? {
        Some((_, _, true)) => return Err(written()),
        Some((holder, _, false)) if holder.eq_ignore_ascii_case(agent_id) => holder,
        _ => return Err(BridgeError::Forbidden),
    };
    tx.execute(
        "UPDATE call_summaries SET text = ?2, created_at = ?3 WHERE call_id = ?1",
        params![call.id, text, now_rfc3339()],
    )
    .map_err(|err| map_sqlite_err("save call summary", &err))?;
    let added = add_missed(&tx, &call.id, &holder, &summary.proposals)?;
    let cost = summary
        .session_cost_usd
        .map_or(0, |reported| reported.0.max(0));
    tx.execute(
        "INSERT OR IGNORE INTO call_agent_sessions (call_id, agent_id, session_id, cost_micro_usd) \
         VALUES (?1, ?2, ?3, ?4)",
        params![call.id, holder, session_id, cost],
    )
    .map_err(|err| map_sqlite_err("record summary session", &err))?;
    ensure_usage_row(&tx, &call.id)?;
    tx.execute(
        "UPDATE call_usage SET agent_turns = agent_turns + 1, \
             agent_cost_micro_usd = agent_cost_micro_usd + ?2 \
         WHERE call_id = ?1",
        params![call.id, cost],
    )
    .map_err(|err| map_sqlite_err("record summary cost", &err))?;
    let call = require_call(&tx, &call.id)?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit call summary", &err))?;
    Ok((call, added))
}
