//! Telling the hub why an agent has not started on a message.

use bridge_core::{Message, NotStartedReason};
use jiff::Timestamp;
use tracing::debug;

use super::{AgentRuntimeHandle, PendingTrigger};
use crate::router::{message_names_agent, message_targets_agent};

/// Records why `trigger` has not started, or with `None` that the agent has it already. The hub
/// clears the reason itself when the turn is claimed.
pub(super) async fn note_trigger(
    agent: &AgentRuntimeHandle,
    trigger: &PendingTrigger,
    reason: Option<NotStartedReason>,
) {
    note_trigger_until(agent, trigger, reason, None).await;
}

/// [`note_trigger`] for a reason that is known to end at `until`.
pub(super) async fn note_trigger_until(
    agent: &AgentRuntimeHandle,
    trigger: &PendingTrigger,
    reason: Option<NotStartedReason>,
    until: Option<Timestamp>,
) {
    let mut seqs = trigger.coalesced_seqs.clone();
    seqs.push(trigger.message.seq);
    note(agent, &trigger.message.project_slug, &seqs, reason, until).await;
}

/// Records why `msg` does not start `agent`, if someone named it. `@all` explains nothing about
/// one agent in particular, but the message may have been waiting to start it until now.
pub(super) async fn note_dropped(
    agent: &AgentRuntimeHandle,
    msg: &Message,
    reason: NotStartedReason,
) {
    let author = msg.author_id.trim();
    if message_targets_agent(msg, &agent.config)
        && !author.eq_ignore_ascii_case(agent.config.agent_id.trim())
    {
        let named = message_names_agent(msg, &agent.config);
        note(
            agent,
            &msg.project_slug,
            &[msg.seq],
            named.then_some(reason),
            None,
        )
        .await;
    }
}

/// Best effort: no turn depends on its explanation, and an older hub doesn't take one.
pub(super) async fn note(
    agent: &AgentRuntimeHandle,
    project_slug: &str,
    seqs: &[i64],
    reason: Option<NotStartedReason>,
    until: Option<Timestamp>,
) {
    let agent_id = agent.config.agent_id.trim();
    if let Err(err) = agent
        .client
        .report_not_started(agent_id, project_slug, seqs, reason, until)
        .await
    {
        debug!(agent = %agent_id, ?seqs, ?reason, error = %err, "failed to record why an agent has not started");
    }
}
