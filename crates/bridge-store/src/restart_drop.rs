//! Tells people about a turn a restart cut off that will not run again by itself.

use bridge_core::{
    AgentRole, BridgeResult, MessageSource, PostMessage, RESTART_DROP_EXTERNAL_REF_PREFIX,
    SUBAGENT_CHANNEL_PREFIX, SYSTEM_AUTHOR_ID,
};
use rusqlite::{Connection, params};

use crate::helpers::map_sqlite_err;

/// The note for `run_id`'s reply channel. The caller has established that a restart cut the run off
/// and that its message may not be claimed again.
///
/// A subagent's turn gets none: its parent already sees the task as failed.
pub(crate) fn notice(conn: &Connection, run_id: &str) -> BridgeResult<Option<PostMessage>> {
    let (agent_id, project_slug, channel, trigger_seq, restarted) = conn
        .query_row(
            "SELECT agent_id, project_slug, reply_channel, trigger_seq, requeue_count > 0
             FROM dispatch_runs WHERE id = ?1",
            params![run_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, bool>(4)?,
                ))
            },
        )
        .map_err(|err| map_sqlite_err("read a dropped turn", &err))?;
    if channel.starts_with(SUBAGENT_CHANNEL_PREFIX) {
        return Ok(None);
    }
    let why = if restarted {
        "it had already been started a second time"
    } else {
        "it had already posted, so running it again could repeat its work"
    };
    Ok(Some(PostMessage {
        project_slug,
        channel,
        author_id: SYSTEM_AUTHOR_ID.to_string(),
        author_display: Some("Bridge".to_string()),
        author_role: Some(AgentRole::Agent),
        // No `@`: naming the agent that way would start it.
        body: format!(
            "[Turn cut off] A restart cut off {agent_id}'s turn on message #{trigger_seq}, and it \
             will not start again by itself: {why}. If the work is unfinished, mention \
             {agent_id} here to resume it."
        ),
        mentions: Vec::new(),
        source: MessageSource::System,
        external_ref: Some(format!("{RESTART_DROP_EXTERNAL_REF_PREFIX}{run_id}")),
    }))
}
