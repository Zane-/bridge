//! Why a message that names an agent has not started it.

use std::fmt;
use std::str::FromStr;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::error::BridgeError;
use crate::store::{GOAL_BUDGET_CLAIM_REASON, MEMBER_LIMIT_CLAIM_REASON, WORK_BUSY_CLAIM_REASON};

/// What keeps an agent from starting on a message.
///
/// To add one: a variant here, a report where the dispatcher holds or drops the turn, and its
/// wording in the app's `not-started.ts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotStartedReason {
    /// The dispatcher is paused for everyone.
    Paused,
    /// The agent is still on an earlier message in the same conversation.
    ScopeBusy,
    /// The agent is already running as many turns at once as it may.
    AtCapacity,
    /// The agent has used all of today's turns.
    DailyCap,
    /// The provider refuses the agent's turns until a usage limit resets.
    UsageLimit,
    /// A goal behind the conversation has used all of today's turns.
    GoalBudget,
    /// Everyone who asked has used their own turns for today.
    MemberLimit,
    /// Another turn is editing the same pull request or item.
    WorkBusy,
    /// Auto-routing is off for the project.
    ProjectOff,
    /// Auto-routing is off for the agent.
    AgentOff,
    /// The agent may not work on the project.
    NotAllowed,
    /// The message came from somewhere that can't start agents, such as Discord or GitHub.
    UntrustedSource,
    /// The hub could not vouch for the author, or they may not start agents.
    UntrustedAuthor,
    /// Agents have answered each other here as often as they may without a person.
    BounceCap,
    /// The agent was listening in a session of its own, which gets the message instead.
    Listening,
}

impl NotStartedReason {
    const ALL: [Self; 15] = [
        Self::Paused,
        Self::ScopeBusy,
        Self::AtCapacity,
        Self::DailyCap,
        Self::UsageLimit,
        Self::GoalBudget,
        Self::MemberLimit,
        Self::WorkBusy,
        Self::ProjectOff,
        Self::AgentOff,
        Self::NotAllowed,
        Self::UntrustedSource,
        Self::UntrustedAuthor,
        Self::BounceCap,
        Self::Listening,
    ];

    /// Canonical string identifier, the same as on the wire.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Paused => "paused",
            Self::ScopeBusy => "scope_busy",
            Self::AtCapacity => "at_capacity",
            Self::DailyCap => "daily_cap",
            Self::UsageLimit => "usage_limit",
            Self::GoalBudget => GOAL_BUDGET_CLAIM_REASON,
            Self::MemberLimit => MEMBER_LIMIT_CLAIM_REASON,
            Self::WorkBusy => WORK_BUSY_CLAIM_REASON,
            Self::ProjectOff => "project_off",
            Self::AgentOff => "agent_off",
            Self::NotAllowed => "not_allowed",
            Self::UntrustedSource => "untrusted_source",
            Self::UntrustedAuthor => "untrusted_author",
            Self::BounceCap => "bounce_cap",
            Self::Listening => "listening",
        }
    }

    /// Whether the dispatcher is holding the message and starts the agent once it can.
    #[must_use]
    pub const fn is_waiting(self) -> bool {
        match self {
            Self::Paused
            | Self::ScopeBusy
            | Self::AtCapacity
            | Self::DailyCap
            | Self::UsageLimit
            | Self::GoalBudget
            | Self::MemberLimit
            | Self::WorkBusy => true,
            Self::ProjectOff
            | Self::AgentOff
            | Self::NotAllowed
            | Self::UntrustedSource
            | Self::UntrustedAuthor
            | Self::BounceCap
            | Self::Listening => false,
        }
    }
}

impl fmt::Display for NotStartedReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for NotStartedReason {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|reason| reason.as_str() == s)
            .ok_or_else(|| BridgeError::InvalidInput(format!("unknown not-started reason: '{s}'")))
    }
}

/// An agent that a message names but has not started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotStarted {
    /// Lowercase handle of the agent.
    pub agent_id: String,
    /// What keeps it from starting. A string, so that a reader older than the hub can still show
    /// the rest.
    pub reason: String,
    /// Whether it starts by itself later.
    pub waiting: bool,
    /// RFC 3339 UTC time when the reason ends, if it is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    /// RFC 3339 UTC time since when this has been the reason.
    pub since: String,
}

/// What a dispatcher says about messages it has not started an agent on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportNotStarted {
    /// The agent, as its runs name it.
    pub agent_id: String,
    /// Project of the messages. Any in another project are ignored.
    pub project_slug: String,
    /// The messages, by sequence number.
    pub seqs: Vec<i64>,
    /// `None` when nothing keeps the agent from the messages any more.
    pub reason: Option<NotStartedReason>,
    /// When the reason ends, if that is known.
    pub until: Option<Timestamp>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stored_name_is_the_wire_name() {
        for reason in NotStartedReason::ALL {
            assert_eq!(
                serde_json::to_value(reason).unwrap(),
                serde_json::json!(reason.as_str())
            );
            assert_eq!(reason.as_str().parse::<NotStartedReason>().unwrap(), reason);
        }
        assert!("nonsense".parse::<NotStartedReason>().is_err());
    }
}
