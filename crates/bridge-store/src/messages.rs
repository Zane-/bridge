//! Ordered channel message persistence, mention extraction, deduplication, and thread reply sync.

use std::collections::{BTreeMap, BTreeSet};

use bridge_core::{
    AC_OPEN_ON_MERGE_EXTERNAL_REF_PREFIX, AUTOCLOSE_EXTERNAL_REF_PREFIX,
    AUTOPILOT_EXTERNAL_REF_PREFIX, AUTOPILOT_HEALTH_EXTERNAL_REF_PREFIX,
    AUTOPILOT_WORK_EXTERNAL_REF_PREFIX, AgentRole, BridgeError, BridgeResult,
    DAILY_REPORT_EXTERNAL_REF_PREFIX, DEFAULT_MESSAGE_LIMIT, ForumThread,
    GOAL_AUTO_RESUME_EXTERNAL_REF_PREFIX, GOAL_CHECKIN_EXTERNAL_REF_PREFIX,
    GOAL_MEETING_COMMIT_EXTERNAL_REF_PREFIX, GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX,
    GOAL_MEETING_NOTE_EXTERNAL_REF_PREFIX, GOAL_MEETING_RECAP_EXTERNAL_REF_PREFIX,
    GOAL_PLAN_EXTERNAL_REF_PREFIX, GOAL_STEP_CHECK_EXTERNAL_REF_PREFIX,
    GOAL_STEP_FEEDBACK_EXTERNAL_REF_PREFIX, GOAL_UNBLOCK_HUDDLE_EXTERNAL_REF_PREFIX,
    HEALTH_ALERT_EXTERNAL_REF_PREFIX, MAX_MESSAGE_LIMIT, Message, MessageRead, MessageReadEvent,
    MessageSource, ORCH_STEER_EXTERNAL_REF_PREFIX, Origin, PostMessage,
    RESTART_DROP_EXTERNAL_REF_PREFIX, ReadMessagesFilter, SUBAGENT_READ_EXTERNAL_REF_PREFIX,
    SUBAGENT_WORK_EXTERNAL_REF_PREFIX, SYSTEM_AUTHOR_ID, WAKEUP_EXTERNAL_REF_PREFIX,
    WORK_QUEUE_EXTERNAL_REF_PREFIX, extract_mentions, now_rfc3339, resolve_mentions_against_agents,
};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params, params_from_iter};

use crate::helpers::{
    decode_json, encode_json, map_sqlite_err, parse_stored_enum, require_non_empty, usize_to_i64,
};
use crate::threads::fetch_thread_by_id;

const THREAD_CHANNEL_PREFIX: &str = "thread:";

const MESSAGE_COLUMNS: &str = "
    seq, project_slug, channel, author_id, author_display,
    author_role, body, mentions_json, source, external_ref, created_at, pinned, quiet
";

/// Result of [`post_message`], including whether a new row was inserted and any updated thread.
#[derive(Debug)]
pub(crate) struct PostedMessageOutcome {
    pub(crate) message: Message,
    pub(crate) is_new: bool,
    pub(crate) updated_thread: Option<ForumThread>,
}

fn row_to_message(row: &Row<'_>) -> BridgeResult<Message> {
    let author_role_raw: Option<String> = row
        .get(5)
        .map_err(|err| map_sqlite_err("read messages.author_role", &err))?;
    let author_role = author_role_raw
        .as_deref()
        .map(|raw| parse_stored_enum::<AgentRole>("messages.author_role", raw))
        .transpose()?;
    let mentions_raw: String = row
        .get(7)
        .map_err(|err| map_sqlite_err("read messages.mentions_json", &err))?;
    let source_raw: String = row
        .get(8)
        .map_err(|err| map_sqlite_err("read messages.source", &err))?;

    Ok(Message {
        seq: row
            .get(0)
            .map_err(|err| map_sqlite_err("read messages.seq", &err))?,
        project_slug: row
            .get(1)
            .map_err(|err| map_sqlite_err("read messages.project_slug", &err))?,
        channel: row
            .get(2)
            .map_err(|err| map_sqlite_err("read messages.channel", &err))?,
        author_id: row
            .get(3)
            .map_err(|err| map_sqlite_err("read messages.author_id", &err))?,
        author_display: row
            .get(4)
            .map_err(|err| map_sqlite_err("read messages.author_display", &err))?,
        author_role,
        body: row
            .get(6)
            .map_err(|err| map_sqlite_err("read messages.body", &err))?,
        mentions: decode_json("messages.mentions", &mentions_raw)?,
        source: parse_stored_enum::<MessageSource>("messages.source", &source_raw)?,
        external_ref: row
            .get(9)
            .map_err(|err| map_sqlite_err("read messages.external_ref", &err))?,
        pinned: row
            .get::<_, i64>(11)
            .map_err(|err| map_sqlite_err("read messages.pinned", &err))?
            != 0,
        quiet: row
            .get::<_, i64>(12)
            .map_err(|err| map_sqlite_err("read messages.quiet", &err))?
            != 0,
        reads: Vec::new(),
        not_started: Vec::new(),
        created_at: row
            .get(10)
            .map_err(|err| map_sqlite_err("read messages.created_at", &err))?,
    })
}

const MAX_ACK_BATCH: usize = 200;

/// Populates what is stored beside `messages`: who read each one and which agents it has not
/// started.
fn attach_details(conn: &Connection, messages: &mut [Message]) -> BridgeResult<()> {
    attach_reads(conn, messages)?;
    crate::not_started::attach(conn, messages)
}

/// Populates `reads` on every message in `messages` in a single batched SQL query.
fn attach_reads(conn: &Connection, messages: &mut [Message]) -> BridgeResult<()> {
    if messages.is_empty() {
        return Ok(());
    }
    let seqs: Vec<i64> = messages.iter().map(|m| m.seq).collect();
    let placeholders = std::iter::repeat_n("?", seqs.len())
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT message_seq, reader_id, read_at FROM message_reads
         WHERE message_seq IN ({placeholders})
         ORDER BY message_seq ASC, read_at ASC, reader_id ASC"
    );
    let values: Vec<Value> = seqs.into_iter().map(Value::Integer).collect();
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare attach_reads", &err))?;
    let rows = stmt
        .query_map(params_from_iter(values), |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(|err| map_sqlite_err("query attach_reads", &err))?;

    let mut grouped: BTreeMap<i64, Vec<MessageRead>> = BTreeMap::new();
    for row in rows {
        let (seq, reader_id, read_at) =
            row.map_err(|err| map_sqlite_err("decode message_reads row", &err))?;
        grouped
            .entry(seq)
            .or_default()
            .push(MessageRead { reader_id, read_at });
    }

    for msg in messages {
        if let Some(reads) = grouped.remove(&msg.seq) {
            msg.reads = reads;
        }
    }
    Ok(())
}

/// The messages numbered `seqs`, oldest first.
pub(crate) fn fetch_messages(conn: &Connection, seqs: &[i64]) -> BridgeResult<Vec<Message>> {
    if seqs.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = vec!["?"; seqs.len()].join(", ");
    let sql = format!(
        "SELECT {MESSAGE_COLUMNS} FROM messages WHERE seq IN ({placeholders}) ORDER BY seq ASC"
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare fetch messages", &err))?;
    let rows = stmt
        .query_map(params_from_iter(seqs), |row| Ok(row_to_message(row)))
        .map_err(|err| map_sqlite_err("query fetch messages", &err))?;
    let mut messages = Vec::with_capacity(seqs.len());
    for row in rows {
        messages.push(row.map_err(|err| map_sqlite_err("decode message", &err))??);
    }
    attach_details(conn, &mut messages)?;
    Ok(messages)
}

pub(crate) fn fetch_message_by_external_ref(
    conn: &Connection,
    external_ref: &str,
) -> BridgeResult<Option<Message>> {
    let sql = format!("SELECT {MESSAGE_COLUMNS} FROM messages WHERE external_ref = ?1");
    let mut msg = conn
        .query_row(&sql, params![external_ref], |row| Ok(row_to_message(row)))
        .optional()
        .map_err(|err| map_sqlite_err("query message by external_ref", &err))?
        .transpose()?;
    if let Some(ref mut m) = msg {
        attach_details(conn, std::slice::from_mut(m))?;
    }
    Ok(msg)
}

/// Handles mentioned in any of `texts` (each parsed on its own) plus the `explicit` ones.
fn merge_mentions(texts: &[&str], explicit: &[String]) -> Vec<String> {
    let mut handles: BTreeSet<String> = texts
        .iter()
        .flat_map(|text| extract_mentions(text))
        .collect();
    for mention in explicit {
        let normalized = mention.trim().trim_start_matches('@').to_ascii_lowercase();
        if !normalized.is_empty() {
            handles.insert(normalized);
        }
    }
    handles.into_iter().collect()
}

fn validate_thread_reply_target(
    conn: &Connection,
    project_slug: &str,
    channel: &str,
) -> BridgeResult<Option<String>> {
    let Some(raw_id) = channel.strip_prefix(THREAD_CHANNEL_PREFIX) else {
        return Ok(None);
    };
    let tid = require_non_empty("thread_id", raw_id)?.to_string();
    let thread = fetch_thread_by_id(conn, &tid)?
        .ok_or_else(|| BridgeError::NotFound(format!("forum thread '{tid}'")))?;
    if thread.project_slug != project_slug {
        return Err(BridgeError::InvalidInput(format!(
            "forum thread '{tid}' belongs to project '{}', not '{project_slug}'",
            thread.project_slug
        )));
    }
    if thread.locked {
        return Err(BridgeError::Forbidden);
    }
    Ok(Some(tid))
}

/// Resolves `session_run_id` to its canonical `dispatch_runs.id` only when the run exists and
/// belongs to `author_id` on a non-external, non-system message.
fn verified_dispatch_run_id(
    tx: &Connection,
    author_id: &str,
    source: MessageSource,
    session_run_id: Option<&str>,
) -> BridgeResult<Option<String>> {
    if matches!(
        source,
        MessageSource::System | MessageSource::Discord | MessageSource::GitHub
    ) {
        return Ok(None);
    }
    let Some(run_id) = session_run_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    tx.query_row(
        "SELECT id FROM dispatch_runs
         WHERE id = ?1 AND LOWER(agent_id) = LOWER(?2)",
        params![run_id, author_id],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .map_err(|err| map_sqlite_err("verify message dispatch_run_id", &err))
}

/// Inserts a message inside an already-open write transaction, deduplicating by `external_ref`
/// and updating `forum_threads` when targeting `thread:<id>`.
pub(crate) fn insert_message_in_tx(
    tx: &Connection,
    input: PostMessage,
) -> BridgeResult<PostedMessageOutcome> {
    insert_session_message_in_tx(tx, input, None)
}

/// [`insert_message_in_tx`] for a dispatched session that named the run it is serving.
pub(crate) fn insert_session_message_in_tx(
    tx: &Connection,
    input: PostMessage,
    session_run_id: Option<&str>,
) -> BridgeResult<PostedMessageOutcome> {
    let raw_mentions = merge_mentions(&[&input.body], &input.mentions);
    insert_in_tx(tx, input, &raw_mentions, session_run_id, None, false)
}

/// Who a posted message mentions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mentions {
    /// Everyone named in its body or `mentions`.
    Named,
    /// Nobody, so it starts no agent.
    Nobody,
}

/// [`insert_message_in_tx`] for a body that quotes text its author did not write. Mentions come
/// from `input.mentions` and `authored_texts` only, never from the body, so quoted text can't
/// start agents with the author's authority.
pub(crate) fn insert_quoting_message_in_tx(
    tx: &Connection,
    input: PostMessage,
    authored_texts: &[&str],
) -> BridgeResult<PostedMessageOutcome> {
    let raw_mentions = merge_mentions(authored_texts, &input.mentions);
    insert_in_tx(tx, input, &raw_mentions, None, None, false)
}

/// [`insert_message_in_tx`] for a hub message that an action by `actor` caused.
pub(crate) fn insert_caused_message_in_tx(
    tx: &Connection,
    input: PostMessage,
    actor: Option<&Origin>,
) -> BridgeResult<PostedMessageOutcome> {
    let raw_mentions = merge_mentions(&[&input.body], &input.mentions);
    insert_in_tx(tx, input, &raw_mentions, None, actor, false)
}

#[allow(clippy::too_many_lines)]
fn insert_in_tx(
    tx: &Connection,
    input: PostMessage,
    raw_mentions: &[String],
    session_run_id: Option<&str>,
    actor: Option<&Origin>,
    quiet: bool,
) -> BridgeResult<PostedMessageOutcome> {
    let project_slug = require_non_empty("project_slug", &input.project_slug)?.to_string();
    let channel = require_non_empty("channel", &input.channel)?.to_string();
    let author_id = require_non_empty("author_id", &input.author_id)?.to_string();
    let external_ref = input
        .external_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let agents = crate::projects::list_agents(tx)?;
    let mentions = resolve_mentions_against_agents(raw_mentions, &agents);
    let mentions_json = encode_json("messages.mentions", &mentions)?;

    if let Some(ref ext_ref) = external_ref
        && let Some(existing) = fetch_message_by_external_ref(tx, ext_ref)?
    {
        if existing.source == input.source {
            return Ok(PostedMessageOutcome {
                message: existing,
                is_new: false,
                updated_thread: None,
            });
        }
        return Err(BridgeError::InvalidInput(format!(
            "external_ref '{ext_ref}' already exists for source '{}'",
            existing.source
        )));
    }

    let thread_id = validate_thread_reply_target(tx, &project_slug, &channel)?;

    let origin = if input.source == MessageSource::System {
        let base =
            crate::origin::for_hub_message(tx, &project_slug, &author_id, external_ref.as_deref())?;
        crate::origin::caused_by(base, actor.cloned())
    } else {
        crate::origin::for_new_message(tx, &author_id, input.source, session_run_id)?
    };
    let origin_json = crate::origin::encode(origin.as_ref())?;
    let dispatch_run_id = verified_dispatch_run_id(tx, &author_id, input.source, session_run_id)?;

    let created_at = now_rfc3339();
    tx.execute(
        "INSERT INTO messages (
            project_slug, channel, author_id, author_display, author_role, body,
            mentions_json, source, external_ref, created_at, origin_json, quiet, dispatch_run_id
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            project_slug,
            channel,
            author_id,
            input.author_display,
            input.author_role.map(AgentRole::as_str),
            input.body,
            mentions_json,
            input.source.as_str(),
            external_ref,
            created_at,
            origin_json,
            i64::from(quiet),
            dispatch_run_id,
        ],
    )
    .map_err(|err| map_sqlite_err("insert message", &err))?;

    let seq = tx.last_insert_rowid();

    let is_synthetic_non_reply = external_ref.as_deref().is_some_and(|r| {
        r.starts_with(bridge_core::THREAD_OP_EXTERNAL_REF_PREFIX)
            || r.starts_with(bridge_core::SENDTO_EXTERNAL_REF_PREFIX)
    });
    let updated_thread = if let Some(ref tid) = thread_id {
        if is_synthetic_non_reply {
            tx.execute(
                "UPDATE forum_threads SET last_activity_at = ?1 WHERE id = ?2",
                params![created_at, tid],
            )
            .map_err(|err| map_sqlite_err("update forum thread last_activity_at", &err))?;
        } else {
            tx.execute(
                "UPDATE forum_threads
                 SET reply_count = reply_count + 1, last_activity_at = ?1
                 WHERE id = ?2",
                params![created_at, tid],
            )
            .map_err(|err| map_sqlite_err("update forum thread reply_count", &err))?;
        }
        fetch_thread_by_id(tx, tid)?
    } else {
        None
    };

    let message = Message {
        seq,
        project_slug,
        channel,
        author_id,
        author_display: input.author_display,
        author_role: input.author_role,
        body: input.body,
        mentions,
        source: input.source,
        external_ref,
        pinned: false,
        quiet,
        reads: Vec::new(),
        not_started: Vec::new(),
        created_at,
    };

    Ok(PostedMessageOutcome {
        message,
        is_new: true,
        updated_thread,
    })
}

/// What a posting session is serving, which decides whom its message comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Serving {
    /// A dispatched run, when the session names one.
    Run(Option<String>),
    /// A voice call whose actions are on.
    Call,
}

/// Appends a message, deduplicating by `external_ref` and updating `forum_threads` for `thread:<id>`.
pub(crate) fn post_message(
    conn: &mut Connection,
    input: PostMessage,
    serving: &Serving,
    mentions: Mentions,
) -> BridgeResult<PostedMessageOutcome> {
    // `wakeup:`, `autoclose:`, `goal-checkin:` and `work-queue:` refs are reserved for
    // hub-generated messages (inserted in-transaction by internal store helpers); `autopilot:` /
    // `autopilot-work:` /
    // `autopilot-health:` are reserved strictly for hub-authored `MessageSource::System` autopilot
    // posts so no external/agent caller can spoof worktree-edit wakeup or health-check
    // classification. `daily-report:` is reserved the same way so nobody can block a day's report.
    if let Some(raw_ref) = input.external_ref.as_deref() {
        let trimmed = raw_ref.trim_start();
        if trimmed.starts_with(WAKEUP_EXTERNAL_REF_PREFIX) {
            return Err(BridgeError::InvalidInput(format!(
                "external_ref prefix '{WAKEUP_EXTERNAL_REF_PREFIX}' is reserved for Bridge wakeups"
            )));
        }
        if trimmed.starts_with(AUTOCLOSE_EXTERNAL_REF_PREFIX) {
            return Err(BridgeError::InvalidInput(format!(
                "external_ref prefix '{AUTOCLOSE_EXTERNAL_REF_PREFIX}' is reserved for Bridge auto-completion audits"
            )));
        }
        if trimmed.starts_with(GOAL_CHECKIN_EXTERNAL_REF_PREFIX) {
            return Err(BridgeError::InvalidInput(format!(
                "external_ref prefix '{GOAL_CHECKIN_EXTERNAL_REF_PREFIX}' is reserved for Bridge goal check-ins"
            )));
        }
        if trimmed.starts_with(WORK_QUEUE_EXTERNAL_REF_PREFIX) {
            return Err(BridgeError::InvalidInput(format!(
                "external_ref prefix '{WORK_QUEUE_EXTERNAL_REF_PREFIX}' is reserved for the Bridge work queue"
            )));
        }
        let is_hub_system_author = input.source == MessageSource::System
            && input
                .author_id
                .trim()
                .eq_ignore_ascii_case(SYSTEM_AUTHOR_ID);
        if !is_hub_system_author {
            for prefix in [
                AUTOPILOT_EXTERNAL_REF_PREFIX,
                AUTOPILOT_WORK_EXTERNAL_REF_PREFIX,
                AUTOPILOT_HEALTH_EXTERNAL_REF_PREFIX,
                DAILY_REPORT_EXTERNAL_REF_PREFIX,
                HEALTH_ALERT_EXTERNAL_REF_PREFIX,
                SUBAGENT_WORK_EXTERNAL_REF_PREFIX,
                SUBAGENT_READ_EXTERNAL_REF_PREFIX,
                ORCH_STEER_EXTERNAL_REF_PREFIX,
                AC_OPEN_ON_MERGE_EXTERNAL_REF_PREFIX,
                RESTART_DROP_EXTERNAL_REF_PREFIX,
                GOAL_PLAN_EXTERNAL_REF_PREFIX,
                GOAL_MEETING_DISCUSS_EXTERNAL_REF_PREFIX,
                GOAL_MEETING_COMMIT_EXTERNAL_REF_PREFIX,
                GOAL_MEETING_RECAP_EXTERNAL_REF_PREFIX,
                GOAL_MEETING_NOTE_EXTERNAL_REF_PREFIX,
                GOAL_AUTO_RESUME_EXTERNAL_REF_PREFIX,
                GOAL_STEP_FEEDBACK_EXTERNAL_REF_PREFIX,
                GOAL_STEP_CHECK_EXTERNAL_REF_PREFIX,
                GOAL_UNBLOCK_HUDDLE_EXTERNAL_REF_PREFIX,
            ] {
                if trimmed.starts_with(prefix) {
                    return Err(BridgeError::InvalidInput(format!(
                        "external_ref prefix '{prefix}' is reserved for messages Bridge posts"
                    )));
                }
            }
        }
    }
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin post_message tx", &err))?;
    let session_run_id = match serving {
        Serving::Run(run_id) => run_id.as_deref(),
        Serving::Call => None,
    };
    let author_id = input.author_id.clone();
    let outcome = match mentions {
        Mentions::Named => insert_session_message_in_tx(&tx, input, session_run_id)?,
        Mentions::Nobody => insert_in_tx(&tx, input, &[], session_run_id, None, true)?,
    };
    // With no run to name, the insert took the origin of whatever runs the agent is on.
    if *serving == Serving::Call && outcome.is_new {
        let origin = crate::origin::of_call(&tx, author_id.trim())?;
        tx.execute(
            "UPDATE messages SET origin_json = ?1 WHERE seq = ?2",
            params![crate::origin::encode(origin.as_ref())?, outcome.message.seq],
        )
        .map_err(|err| map_sqlite_err("record call message origin", &err))?;
    }
    tx.commit()
        .map_err(|err| map_sqlite_err("commit post_message tx", &err))?;
    Ok(outcome)
}

/// Updates the `pinned` flag for an existing message `seq` and returns the updated record.
pub(crate) fn set_message_pinned(
    conn: &mut Connection,
    seq: i64,
    pinned: bool,
) -> BridgeResult<Message> {
    if seq <= 0 {
        return Err(BridgeError::InvalidInput(
            "message seq must be positive".to_string(),
        ));
    }

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin set_message_pinned tx", &err))?;

    let updated_rows = tx
        .execute(
            "UPDATE messages SET pinned = ?1 WHERE seq = ?2",
            params![i64::from(pinned), seq],
        )
        .map_err(|err| map_sqlite_err("update messages.pinned", &err))?;

    if updated_rows == 0 {
        return Err(BridgeError::NotFound(format!("message {seq}")));
    }

    let sql = format!("SELECT {MESSAGE_COLUMNS} FROM messages WHERE seq = ?1");
    let mut message = tx
        .query_row(&sql, params![seq], |row| Ok(row_to_message(row)))
        .map_err(|err| map_sqlite_err("read updated message", &err))??;
    attach_details(&tx, std::slice::from_mut(&mut message))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit set_message_pinned tx", &err))?;

    Ok(message)
}

/// Merges additional `@mentions` onto an existing message `seq` (resolving aliases against known
/// agents while preserving `"all"` and valid handles), returning the updated message and the
/// deduplicated resolved target handles.
pub(crate) fn add_message_mentions(
    conn: &mut Connection,
    seq: i64,
    targets: &[String],
) -> BridgeResult<(Message, Vec<String>)> {
    if seq <= 0 {
        return Err(BridgeError::InvalidInput(
            "message seq must be positive".to_string(),
        ));
    }

    let mut normalized_inputs: Vec<String> = Vec::new();
    let mut seen_inputs: BTreeSet<String> = BTreeSet::new();
    for raw in targets {
        let handle = raw.trim().trim_start_matches('@').to_ascii_lowercase();
        if handle.is_empty()
            || handle.len() > 64
            || !handle
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(BridgeError::InvalidInput(format!(
                "invalid target handle '{raw}'"
            )));
        }
        if seen_inputs.insert(handle.clone()) {
            normalized_inputs.push(handle);
        }
    }
    if normalized_inputs.is_empty() {
        return Err(BridgeError::InvalidInput(
            "targets must include at least one agent handle".to_string(),
        ));
    }
    if normalized_inputs.len() > 20 {
        return Err(BridgeError::InvalidInput(
            "targets must not exceed 20 handles".to_string(),
        ));
    }

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin add_message_mentions tx", &err))?;

    let sql = format!("SELECT {MESSAGE_COLUMNS} FROM messages WHERE seq = ?1");
    let existing = tx
        .query_row(&sql, params![seq], |row| Ok(row_to_message(row)))
        .optional()
        .map_err(|err| map_sqlite_err("read message for add_message_mentions", &err))?
        .transpose()?
        .ok_or_else(|| BridgeError::NotFound(format!("message {seq}")))?;

    // Reject locked forum threads before mutating mentions or posting a wakeup.
    let _ = validate_thread_reply_target(&tx, &existing.project_slug, &existing.channel)?;

    let agents = crate::projects::list_agents(&tx)?;
    let resolved_targets = resolve_mentions_against_agents(&normalized_inputs, &agents);

    let mut merged: Vec<String> = existing.mentions.clone();
    let mut existing_lower: BTreeSet<String> =
        merged.iter().map(|m| m.to_ascii_lowercase()).collect();
    for target in &resolved_targets {
        if existing_lower.insert(target.to_ascii_lowercase()) {
            merged.push(target.clone());
        }
    }

    let mentions_json = encode_json("messages.mentions", &merged)?;
    tx.execute(
        "UPDATE messages SET mentions_json = ?1 WHERE seq = ?2",
        params![mentions_json, seq],
    )
    .map_err(|err| map_sqlite_err("update messages.mentions_json", &err))?;

    let mut updated = tx
        .query_row(&sql, params![seq], |row| Ok(row_to_message(row)))
        .map_err(|err| map_sqlite_err("read updated message mentions", &err))??;
    attach_details(&tx, std::slice::from_mut(&mut updated))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit add_message_mentions tx", &err))?;

    Ok((updated, resolved_targets))
}

/// Records idempotent read receipts for `reader_id` on `seqs` (skipping unknown or self-authored
/// messages and preserving the first read timestamp). Returns only messages whose receipts changed.
pub(crate) fn ack_messages(
    conn: &mut Connection,
    reader_id: &str,
    seqs: &[i64],
) -> BridgeResult<Vec<Message>> {
    let reader = require_non_empty("reader_id", reader_id)?.to_string();
    let unique_seqs: Vec<i64> = seqs
        .iter()
        .copied()
        .filter(|seq| *seq > 0)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .take(MAX_ACK_BATCH)
        .collect();
    if unique_seqs.is_empty() {
        return Ok(Vec::new());
    }

    let read_at = now_rfc3339();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin ack_messages tx", &err))?;

    let mut changed_seqs = Vec::new();
    for seq in unique_seqs {
        let author: Option<String> = tx
            .query_row(
                "SELECT author_id FROM messages WHERE seq = ?1",
                params![seq],
                |row| row.get(0),
            )
            .optional()
            .map_err(|err| map_sqlite_err("lookup message author for ack", &err))?;

        let Some(author_id) = author else {
            continue;
        };
        if author_id.eq_ignore_ascii_case(&reader) {
            continue;
        }

        let inserted = tx
            .execute(
                "INSERT OR IGNORE INTO message_reads (message_seq, reader_id, read_at)
                 VALUES (?1, ?2, ?3)",
                params![seq, reader, read_at],
            )
            .map_err(|err| map_sqlite_err("insert message_read", &err))?;
        if inserted > 0 {
            changed_seqs.push(seq);
        }
    }

    let updated = fetch_messages(&tx, &changed_seqs)?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit ack_messages tx", &err))?;

    Ok(updated)
}

/// Lists incremental read-receipt events recorded at or after `since_read_at`.
pub(crate) fn list_message_reads_since(
    conn: &Connection,
    project_slug: Option<&str>,
    since_read_at: Option<&str>,
    limit: usize,
) -> BridgeResult<Vec<MessageReadEvent>> {
    let clamped = limit.clamp(1, MAX_MESSAGE_LIMIT);
    let mut sql = String::from(
        "SELECT r.message_seq, r.reader_id, r.read_at
         FROM message_reads r
         INNER JOIN messages m ON m.seq = r.message_seq
         WHERE 1 = 1",
    );
    let mut values: Vec<Value> = Vec::new();
    if let Some(project) = project_slug.map(str::trim).filter(|s| !s.is_empty()) {
        sql.push_str(" AND m.project_slug = ?");
        values.push(Value::Text(project.to_string()));
    }
    if let Some(since) = since_read_at.map(str::trim).filter(|s| !s.is_empty()) {
        sql.push_str(" AND r.read_at >= ?");
        values.push(Value::Text(since.to_string()));
    }
    sql.push_str(" ORDER BY r.read_at ASC, r.message_seq ASC LIMIT ?");
    values.push(Value::Integer(usize_to_i64("limit", clamped)?));

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare list_message_reads_since", &err))?;
    let rows = stmt
        .query_map(params_from_iter(values), |row| {
            Ok(MessageReadEvent {
                seq: row.get(0)?,
                reader_id: row.get(1)?,
                read_at: row.get(2)?,
            })
        })
        .map_err(|err| map_sqlite_err("query list_message_reads_since", &err))?;

    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("decode message_read_event", &err))?);
    }
    Ok(out)
}

/// Reads messages matching `filter` in strictly ascending `seq` order.
///
/// When `filter.since` is `Some(seq)`, returns the oldest messages strictly after `seq`.
/// When `filter.since` is `None`, returns the most recent `limit` messages (optionally strictly
/// before `filter.before`) in ascending `seq` order.
pub(crate) fn read_messages(
    conn: &Connection,
    filter: &ReadMessagesFilter,
) -> BridgeResult<Vec<Message>> {
    let limit = filter
        .limit
        .unwrap_or(DEFAULT_MESSAGE_LIMIT)
        .min(MAX_MESSAGE_LIMIT);
    if limit == 0 {
        return Ok(Vec::new());
    }

    let mut sql = format!("SELECT {MESSAGE_COLUMNS} FROM messages WHERE 1 = 1");
    let mut values: Vec<Value> = Vec::new();

    if let Some(ref project_slug) = filter.project_slug {
        sql.push_str(" AND project_slug = ?");
        values.push(Value::Text(project_slug.clone()));
    }
    if let Some(ref channel) = filter.channel {
        sql.push_str(" AND channel = ?");
        values.push(Value::Text(channel.clone()));
    }
    if filter.exclude_subagent_channels {
        sql.push_str(" AND channel NOT LIKE 'subagent:%'");
    }
    if let Some(since) = filter.since {
        sql.push_str(" AND seq > ?");
        values.push(Value::Integer(since));
    }
    if let Some(before) = filter.before {
        sql.push_str(" AND seq < ?");
        values.push(Value::Integer(before));
    }
    if let Some(mention) = filter
        .mention
        .as_deref()
        .map(|handle| handle.trim().trim_start_matches('@').to_ascii_lowercase())
        .filter(|handle| !handle.is_empty())
    {
        sql.push_str(
            " AND EXISTS (SELECT 1 FROM json_each(mentions_json) WHERE value = ? OR value = 'all')",
        );
        values.push(Value::Text(mention));
    }

    let fetch_latest = filter.since.is_none();
    if fetch_latest {
        sql.push_str(" ORDER BY seq DESC LIMIT ?");
    } else {
        sql.push_str(" ORDER BY seq ASC LIMIT ?");
    }
    values.push(Value::Integer(usize_to_i64("limit", limit)?));

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare read_messages", &err))?;
    let rows = stmt
        .query_map(params_from_iter(values), |row| Ok(row_to_message(row)))
        .map_err(|err| map_sqlite_err("query read_messages", &err))?;

    let mut messages = Vec::new();
    for row in rows {
        let parsed = row.map_err(|err| map_sqlite_err("read message row", &err))?;
        messages.push(parsed?);
    }
    if fetch_latest {
        messages.reverse();
    }
    attach_details(conn, &mut messages)?;
    Ok(messages)
}

/// Returns the highest assigned message `seq`, or `0` if no messages exist.
pub(crate) fn latest_seq(conn: &Connection) -> BridgeResult<i64> {
    conn.query_row("SELECT COALESCE(MAX(seq), 0) FROM messages", [], |row| {
        row.get(0)
    })
    .map_err(|err| map_sqlite_err("query latest_seq", &err))
}

/// Returns `true` if a message with `(source, external_ref)` has already been stored.
pub(crate) fn message_exists_by_external_ref(
    conn: &Connection,
    source: MessageSource,
    external_ref: &str,
) -> BridgeResult<bool> {
    let exists: i64 = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE source = ?1 AND external_ref = ?2)",
            params![source.as_str(), external_ref.trim()],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("query message_exists_by_external_ref", &err))?;
    Ok(exists != 0)
}
