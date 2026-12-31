//! The floor of a voice call: who has a hand up, who was called on and what the router is asked.
//! The hub owns all of it. The rules are in `docs/voice-protocol.md`.

use serde::{Deserialize, Serialize};

use crate::voice::ParticipantKind;

/// Final lines from people after a draft's starting point that make its raised hand stale.
pub const STALE_AFTER_LINES: i64 = 4;
/// Age at which a raised hand is stale whatever was said since.
pub const STALE_AFTER_SECS: i64 = 90;
/// How long the router leaves an agent alone after it spoke or was dismissed.
pub const FLOOR_COOLDOWN_SECS: i64 = 20;
/// Most drafts the router may ask for in one call.
pub const MAX_UNPROMPTED_DRAFTS: i64 = 20;
/// Silence that counts as a pause, after which the router may be asked.
pub const ROUTE_PAUSE_MS: i64 = 2_000;
/// Fewest new words worth asking the router about.
pub const ROUTE_MIN_WORDS: usize = 8;
/// Shortest time between two router calls in one call.
pub const ROUTE_MIN_INTERVAL_SECS: i64 = 10;
/// How long the router's answer is waited for.
pub const ROUTE_ANSWER_SECS: i64 = 30;
/// Most transcript lines one router call is given.
pub const ROUTE_MAX_LINES: usize = 40;
/// How long a request for a draft or an answer waits for the agent's runner.
pub const HAND_REQUEST_SECS: i64 = 180;
/// Age at which a speech the worker never settled stops holding the floor.
pub const SPEECH_STUCK_SECS: i64 = 180;
/// A prepared answer should start within this long of its agent being called on.
pub const LATENCY_TARGET_MS: i64 = 2_000;
/// Longest preview of a raised hand, in characters.
pub const MAX_HAND_PREVIEW_CHARS: usize = 120;
/// Longest router vendor label, in characters.
pub const MAX_ROUTER_LABEL_CHARS: usize = 120;
/// Most names one agent answers to.
pub const MAX_SPOKEN_NAMES: usize = 6;

/// Where an agent's hand is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandState {
    /// Asked whether it has something to say.
    Drafting,
    /// It has a draft, and stays silent until called on.
    Raised,
    /// Called on. It speaks as soon as it has a reply and the floor is free.
    Called,
}

impl HandState {
    /// The stored and serialized name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Drafting => "drafting",
            Self::Raised => "raised",
            Self::Called => "called",
        }
    }

    /// Parses a stored name.
    #[must_use]
    pub fn from_stored(raw: &str) -> Option<Self> {
        match raw {
            "drafting" => Some(Self::Drafting),
            "raised" => Some(Self::Raised),
            "called" => Some(Self::Called),
            _ => None,
        }
    }
}

/// What put an agent's hand up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandReason {
    /// A person addressed it by name.
    Addressed,
    /// A person called on it with a tap.
    CalledOn,
    /// The router picked it, unprompted by anyone.
    Router,
    /// A person asked it to change one of its proposals.
    Feedback,
}

impl HandReason {
    /// The stored and serialized name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Addressed => "addressed",
            Self::CalledOn => "called_on",
            Self::Router => "router",
            Self::Feedback => "feedback",
        }
    }

    /// Parses a stored name.
    #[must_use]
    pub fn from_stored(raw: &str) -> Option<Self> {
        match raw {
            "addressed" => Some(Self::Addressed),
            "called_on" => Some(Self::CalledOn),
            "router" => Some(Self::Router),
            "feedback" => Some(Self::Feedback),
            _ => None,
        }
    }
}

/// One agent's hand in a running call. The draft itself is never sent to clients.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallHand {
    /// Agent whose hand it is.
    pub agent_id: String,
    /// Where it is.
    pub state: HandState,
    /// What put it up.
    pub reason: HandReason,
    /// Changes each time the agent is asked for something new.
    pub request_id: String,
    /// One line on what the agent would say.
    pub preview: Option<String>,
    /// Whether a reply is waiting on the hub.
    pub ready: bool,
    /// Whether the conversation has moved past the draft.
    pub stale: bool,
    /// RFC 3339 time the current request was made.
    pub requested_at: String,
    /// RFC 3339 time the hand went up.
    pub raised_at: Option<String>,
    /// RFC 3339 time it was called on.
    pub called_at: Option<String>,
}

/// An agent's runner answering a request for a draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandReply {
    /// The request being answered.
    pub request_id: String,
    /// One line on what it would say.
    pub preview: String,
    /// What it would say. `None` when it has nothing to add.
    pub text: Option<String>,
}

/// One transcript line, as the router is given it. Secrets are already masked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteLine {
    /// Who spoke, from their sign-in.
    pub speaker: String,
    /// Person or agent.
    pub kind: ParticipantKind,
    /// The words.
    pub text: String,
}

/// An agent the router may pick.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteAgent {
    /// Agent ID.
    pub agent_id: String,
    /// What people call it.
    pub names: Vec<String>,
}

/// What the hub asks the voice worker's router.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteAsk {
    /// ID the answer names.
    pub route_id: String,
    /// Call ID.
    pub call_id: String,
    /// Owning project.
    pub project_slug: String,
    /// What was said lately, oldest first.
    pub lines: Vec<RouteLine>,
    /// Agents that may be picked.
    pub agents: Vec<RouteAgent>,
    /// Agents with a hand up, which may be withdrawn.
    pub raised_hands: Vec<String>,
}

/// The router's answer. The hub applies every limit again before acting on it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteDecision {
    /// Agents that should draft something.
    #[serde(default)]
    pub wake: Vec<String>,
    /// Agents whose hand the conversation has moved past.
    #[serde(default)]
    pub withdraw: Vec<String>,
}

/// How long prepared answers took to start, from being called on to audio playing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallLatency {
    /// The target, in milliseconds.
    pub target_ms: i64,
    /// Prepared answers that started playing.
    pub prepared_starts: i64,
    /// The latest one.
    pub last_ms: i64,
    /// The slowest one.
    pub max_ms: i64,
    /// How many missed the target.
    pub over_target: i64,
}
