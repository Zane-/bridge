//! What started a dispatched turn, worked out from the message that triggered it.

use serde::{Deserialize, Serialize};

use crate::autopilot::{
    AUTOPILOT_EXTERNAL_REF_PREFIX, AUTOPILOT_HEALTH_EXTERNAL_REF_PREFIX,
    AUTOPILOT_WORK_EXTERNAL_REF_PREFIX,
};
use crate::goal_checkin::GOAL_CHECKIN_EXTERNAL_REF_PREFIX;
use crate::runs::UsdCost;
use crate::store::WAKEUP_EXTERNAL_REF_PREFIX;
use crate::types::{AgentRole, MessageSource};
use crate::work_queue::WORK_QUEUE_EXTERNAL_REF_PREFIX;

/// Why an agent was woken for a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnReason {
    /// A person wrote to the agent, answered its request or ran an autopilot by hand.
    Person,
    /// Another agent mentioned it.
    Agent,
    /// A pull request opened or got a new commit.
    PrUpdated,
    /// A review asked for changes.
    ChangesRequested,
    /// The agent's pull request started to conflict with its base branch.
    Conflicts,
    /// A verification run failed.
    VerificationFailed,
    /// Every required verification passed.
    VerificationPassed,
    /// A task that was blocking the agent's own finished.
    Unblocked,
    /// The work queue handed out a task.
    WorkQueue,
    /// A goal check-in round.
    GoalCheckin,
    /// An autopilot that runs on a schedule, such as a health check.
    Schedule,
    /// Any other message Bridge wrote, or one whose record is gone.
    OtherHub,
}

/// What is on record about the message behind a turn.
#[derive(Debug, Clone, Copy)]
pub struct TurnTrigger<'a> {
    /// Transport the message arrived by.
    pub source: MessageSource,
    /// Role of its author.
    pub author_role: Option<AgentRole>,
    /// Whether the author is the handle a member signs in with, rather than one of their agents.
    pub by_member: bool,
    /// The message's `external_ref`, trusted only on messages Bridge wrote.
    pub external_ref: Option<&'a str>,
}

impl TurnReason {
    /// Classifies the message that started a turn.
    #[must_use]
    pub fn of(trigger: &TurnTrigger<'_>) -> Self {
        if trigger.source != MessageSource::System {
            // As in the dispatcher, a member is only taken for a person when they post in the app.
            let person = match trigger.source {
                MessageSource::Dispatched => false,
                MessageSource::Web if trigger.by_member => true,
                _ => trigger.author_role == Some(AgentRole::Admin),
            };
            return if person { Self::Person } else { Self::Agent };
        }
        let reference = trigger.external_ref.unwrap_or_default().trim_start();
        // `wakeup:conflicts:<item id>:…`, or `wakeup:<dependent id>:<blocker id>`.
        if let Some(rest) = reference.strip_prefix(WAKEUP_EXTERNAL_REF_PREFIX) {
            return if rest.starts_with("conflicts:") {
                Self::Conflicts
            } else {
                Self::Unblocked
            };
        }
        if reference.starts_with(WORK_QUEUE_EXTERNAL_REF_PREFIX) {
            return Self::WorkQueue;
        }
        if reference.starts_with(GOAL_CHECKIN_EXTERNAL_REF_PREFIX) {
            return Self::GoalCheckin;
        }
        // An autopilot reference is `<prefix><rule id>:<event>:<details>`.
        let event = [
            AUTOPILOT_EXTERNAL_REF_PREFIX,
            AUTOPILOT_WORK_EXTERNAL_REF_PREFIX,
            AUTOPILOT_HEALTH_EXTERNAL_REF_PREFIX,
        ]
        .iter()
        .find_map(|prefix| reference.strip_prefix(prefix))
        .and_then(|rest| rest.split(':').nth(1));
        match event {
            Some("manual") => Self::Person,
            Some("pr") => Self::PrUpdated,
            Some("creq") => Self::ChangesRequested,
            Some("vfail") => Self::VerificationFailed,
            Some("vpass") => Self::VerificationPassed,
            Some("sched") => Self::Schedule,
            _ => Self::OtherHub,
        }
    }
}

/// How many turns one reason started, and what they cost.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnReasonStats {
    /// Why the turns started.
    pub reason: TurnReason,
    /// Turns it started.
    pub runs: i64,
    /// Summed cost of the turns that reported one.
    pub cost_usd: UsdCost,
    /// How many turns `cost_usd` covers; the others did not report a cost.
    pub cost_reported_runs: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hub(external_ref: &str) -> TurnReason {
        TurnReason::of(&TurnTrigger {
            source: MessageSource::System,
            author_role: Some(AgentRole::Agent),
            by_member: false,
            external_ref: Some(external_ref),
        })
    }

    #[test]
    fn hub_messages_are_told_apart_by_reference() {
        for (reference, expected) in [
            ("autopilot:rule-1:pr:item-1:abc", TurnReason::PrUpdated),
            ("autopilot-work:rule-1:creq:r", TurnReason::ChangesRequested),
            (
                "autopilot-work:rule-1:vfail:v",
                TurnReason::VerificationFailed,
            ),
            (
                "autopilot:rule-1:vpass:bridge:abc",
                TurnReason::VerificationPassed,
            ),
            ("autopilot-health:rule-1:sched:9", TurnReason::Schedule),
            ("autopilot-work:rule-1:manual:sam:9", TurnReason::Person),
            ("wakeup:item-2:item-1", TurnReason::Unblocked),
            ("wakeup:conflicts:item-1:7:abc", TurnReason::Conflicts),
            ("work-queue:h", TurnReason::WorkQueue),
            ("goal-checkin:g:round-2", TurnReason::GoalCheckin),
            ("autopilot:rule-1:something-new:x", TurnReason::OtherHub),
            ("", TurnReason::OtherHub),
        ] {
            assert_eq!(hub(reference), expected, "{reference}");
        }
    }

    #[test]
    fn a_reference_on_someone_elses_message_is_ignored() {
        let by = |source, author_role, by_member| {
            TurnReason::of(&TurnTrigger {
                source,
                author_role: Some(author_role),
                by_member,
                external_ref: Some("wakeup:a:b"),
            })
        };
        let (web, mcp) = (MessageSource::Web, MessageSource::Mcp);
        assert_eq!(by(mcp, AgentRole::Agent, false), TurnReason::Agent);
        assert_eq!(by(web, AgentRole::Agent, true), TurnReason::Person);
        assert_eq!(by(mcp, AgentRole::Agent, true), TurnReason::Agent);
        assert_eq!(by(mcp, AgentRole::Admin, false), TurnReason::Person);
        // A session the dispatcher started is an agent whatever its token's role.
        assert_eq!(
            by(MessageSource::Dispatched, AgentRole::Admin, false),
            TurnReason::Agent
        );
    }
}
