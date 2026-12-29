//! Telling the hub why an agent has not started on a message.

use bridge_core::{Message, NotStartedReason};
use tracing::debug;

use super::{AgentRuntimeHandle, PendingTrigger};
use crate::router::message_names_agent;

/// Records why `trigger` has not started, or with `None` that the agent has it already. The hub
/// clears the reason itself when the turn is claimed.
pub(super) async fn note_trigger(
    agent: &AgentRuntimeHandle,
    trigger: &PendingTrigger,
    reason: Option<NotStartedReason>,
) {
    let mut seqs = trigger.coalesced_seqs.clone();
    seqs.push(trigger.message.seq);
    note(agent, &trigger.message.project_slug, &seqs, reason).await;
}

/// Records why `msg` does not start `agent`, if someone named it. `@all` explains nothing about
/// one agent in particular.
pub(super) async fn note_if_named(
    agent: &AgentRuntimeHandle,
    msg: &Message,
    reason: NotStartedReason,
) {
    let author = msg.author_id.trim();
    if message_names_agent(msg, &agent.config)
        && !author.eq_ignore_ascii_case(agent.config.agent_id.trim())
    {
        note(agent, &msg.project_slug, &[msg.seq], Some(reason)).await;
    }
}

/// Best effort: a turn never waits on its explanation, and an older hub doesn't take one.
pub(super) async fn note(
    agent: &AgentRuntimeHandle,
    project_slug: &str,
    seqs: &[i64],
    reason: Option<NotStartedReason>,
) {
    let agent_id = agent.config.agent_id.trim();
    if let Err(err) = agent
        .client
        .report_not_started(agent_id, project_slug, seqs, reason)
        .await
    {
        debug!(agent = %agent_id, ?seqs, ?reason, error = %err, "failed to record why an agent has not started");
    }
}
