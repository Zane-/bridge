//! Voice calls. The protocol between hub, voice worker and app is in `docs/voice-protocol.md`.

use serde::{Deserialize, Serialize};

use crate::call_wrapup::CallSummary;
use crate::floor::{CallHand, CallLatency, HandReason, HandState, RouteAsk};
use crate::runs::UsdCost;

/// The tools a voice call session may always call. All of them read, and each either names a
/// project or filters what it returns to the caller's. A tool added later stays closed to calls
/// until it is listed here or in [`CALL_ACTION_TOOLS`].
///
/// Left out on purpose: `bridge_who` (the roster spans every project), `bridge_wait` (the hub feeds
/// a call session its turns) and `bridge_pr_checks` (CI logs, fetched with the hub's GitHub login).
pub const CALL_SESSION_TOOLS: &[&str] = &[
    "bridge_project_get",
    "bridge_item_list",
    "bridge_item_get",
    "bridge_review_queue",
    "bridge_read",
    "bridge_handoff",
    "bridge_attachment_read",
    "bridge_file_list",
    "bridge_thread_list",
    "bridge_thread_get",
    "bridge_approval_get",
    "bridge_approval_list",
    "bridge_milestone_list",
    "bridge_verification_list",
    "bridge_goal_list",
    "bridge_goal_get",
    "bridge_memory_search",
    "bridge_memory_get",
    "bridge_memory_index",
];

/// The tools that change the hub, which a call session may use only while the hub owner has let the
/// call's agents act and a person is waiting for this one's answer ([`Call::agent_may_act`]). None
/// of them merges, deploys or approves.
pub const CALL_ACTION_TOOLS: &[&str] = &[
    "bridge_post",
    "bridge_thread_create",
    "bridge_item_create",
    "bridge_item_update",
];

/// Most replies one agent gives during one stay in a call.
pub const MAX_CALL_AGENT_REPLIES: u32 = 40;

/// Longest short explanation stored for a paused or limited agent in a call.
pub const MAX_CALL_STATE_DETAIL_CHARS: usize = 200;

/// Longest single STT usage report accepted from the voice worker (24 hours).
pub const MAX_WORKER_USAGE_AUDIO_MS: i64 = 86_400_000;

/// Longest call title, in characters.
pub const MAX_CALL_TITLE_CHARS: usize = 200;

/// Longest transcript line or spoken reply, in characters.
pub const MAX_CALL_LINE_CHARS: usize = 4_000;

/// Longest utterance ID, in characters.
pub const MAX_UTTERANCE_ID_CHARS: usize = 128;

/// How long after a call ends the last words of its speakers are still taken.
pub const LATE_LINE_SECS: i64 = 30;

/// Longest proposal title, in characters.
pub const MAX_PROPOSAL_TITLE_CHARS: usize = 200;

/// Longest proposal description, in characters.
pub const MAX_PROPOSAL_DESCRIPTION_CHARS: usize = 8_000;

/// Longest feedback on a proposal, in characters.
pub const MAX_PROPOSAL_FEEDBACK_CHARS: usize = 2_000;

/// Most undecided proposals one call holds, so an agent cannot flood it.
pub const MAX_OPEN_PROPOSALS: usize = 50;

/// What a proposal would file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalKind {
    /// A task.
    Task,
    /// A bug.
    Bug,
}

impl ProposalKind {
    /// The stored and serialized name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Bug => "bug",
        }
    }
}

/// Where a proposal stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalState {
    /// Waiting for a person to decide.
    Proposed,
    /// A person asked its agent for changes. It can still be decided.
    Revising,
    /// Filed as a work item.
    Approved,
    /// Turned down.
    Denied,
}

impl ProposalState {
    /// The stored and serialized name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Proposed => "proposed",
            Self::Revising => "revising",
            Self::Approved => "approved",
            Self::Denied => "denied",
        }
    }

    /// Whether a person has yet to decide.
    #[must_use]
    pub const fn is_open(self) -> bool {
        matches!(self, Self::Proposed | Self::Revising)
    }
}

/// A task or bug put forward in a call, filed only if a person approves it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallProposal {
    /// Proposal ID.
    pub id: String,
    /// Call it was proposed in.
    pub call_id: String,
    /// Owning project.
    pub project_slug: String,
    /// Task or bug.
    pub kind: ProposalKind,
    /// Title, with credentials masked.
    pub title: String,
    /// Description, with credentials masked.
    pub description: String,
    /// Screenshots from the call that go with it, by attachment ID.
    #[serde(default)]
    pub screenshots: Vec<String>,
    /// Handle of the person or agent who proposed it.
    pub proposed_by: String,
    /// Person or agent. Only an agent's proposal takes feedback.
    pub proposed_by_kind: ParticipantKind,
    /// Goes up with every change. A change names the version it was made against.
    pub version: i64,
    /// Where it stands.
    pub state: ProposalState,
    /// What a person asked its agent to change, until it is revised.
    pub feedback: Option<String>,
    /// Who asked.
    pub feedback_by: Option<String>,
    /// The work item filed on approval.
    pub item_id: Option<String>,
    /// Who approved or denied it.
    pub decided_by: Option<String>,
    /// RFC 3339 time it was proposed.
    pub created_at: String,
    /// RFC 3339 time of the latest change.
    pub updated_at: String,
}

/// A proposal to add to a running call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewProposal {
    /// Task or bug.
    pub kind: ProposalKind,
    /// Title.
    pub title: String,
    /// Description.
    pub description: String,
    /// Screenshots from the call that go with it, by attachment ID.
    pub screenshots: Vec<String>,
    /// Who proposes it, from their sign-in.
    pub proposed_by: String,
    /// Person or agent.
    pub proposed_by_kind: ParticipantKind,
}

/// A change to an undecided proposal. Every one names the version it was made against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProposalChange {
    /// A person rewrites it. `None` leaves a field as it is.
    Edit {
        /// Task or bug.
        kind: Option<ProposalKind>,
        /// New title.
        title: Option<String>,
        /// New description.
        description: Option<String>,
        /// The screenshots that go with it, replacing the ones it has.
        screenshots: Option<Vec<String>>,
    },
    /// A person asks the agent that proposed it for changes.
    Feedback {
        /// What to change.
        feedback: String,
    },
    /// The proposing agent posts a new version.
    Revise {
        /// The agent, from its sign-in.
        agent_id: String,
        /// Task or bug.
        kind: Option<ProposalKind>,
        /// New title.
        title: Option<String>,
        /// New description.
        description: Option<String>,
    },
    /// A person approves it, which files a backlog item.
    Approve,
    /// A person turns it down.
    Deny,
}

/// One line of a call's transcript, as stored and as sent live in a `caption`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallLine {
    /// Position in the saved transcript. A caption that is not final has none.
    pub seq: Option<i64>,
    /// Call ID.
    pub call_id: String,
    /// Owning project.
    pub project_slug: String,
    /// Same for every caption of one utterance.
    pub utterance_id: String,
    /// Handle of the person or agent speaking, taken from their room identity.
    pub speaker: String,
    /// Person or agent.
    pub kind: ParticipantKind,
    /// The words, with credentials masked.
    pub text: String,
    /// When the utterance began, in milliseconds since the call started.
    pub started_at_ms: i64,
    /// Whether these are the last words of the utterance.
    #[serde(rename = "final")]
    pub is_final: bool,
    /// Whether an agent was cut off; `text` is then only what was played.
    pub interrupted: bool,
    /// Attachment ID of the screenshot this line shares.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment_id: Option<String>,
}

/// What the voice worker heard a person say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeardLine {
    /// Person's handle, from the room identity.
    pub speaker: String,
    /// Same for every post of one utterance.
    pub utterance_id: String,
    /// The words so far.
    pub text: String,
    /// Whether the utterance is over.
    pub is_final: bool,
    /// When it began, in milliseconds since the call started.
    pub started_at_ms: i64,
}

/// Text for the voice worker to speak in an agent's voice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Speech {
    /// Speech ID.
    pub speech_id: String,
    /// Call ID.
    pub call_id: String,
    /// Owning project.
    pub project_slug: String,
    /// Agent speaking.
    pub agent_id: String,
    /// The words, with credentials masked.
    pub text: String,
}

/// What the voice worker says happened to a speech.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeechState {
    /// Audio began playing.
    Started,
    /// All of it was played.
    Finished,
    /// Playback was stopped partway.
    Interrupted,
    /// It could not be spoken.
    Failed,
}

/// The voice worker's report on a speech.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpeechReport {
    /// What happened.
    pub state: SpeechState,
    /// Unicode scalar values of the text that were played. Required for `Interrupted`.
    pub played_chars: Option<usize>,
}

/// What the hub asks of the voice worker: to speak, to stop, or to have its router look at what
/// was said. Each is sent once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpeechCommand {
    /// Say this.
    Speak(Speech),
    /// Stop saying it, or do not start.
    Stop {
        /// Speech ID.
        speech_id: String,
    },
    /// Ask the router which agents, if any, should draft something.
    Route(RouteAsk),
}

/// Whether something a call depends on is working.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceHealth {
    /// Working, or nothing has said otherwise.
    #[default]
    Ok,
    /// Not working.
    Down,
}

/// What the voice worker says of its speech vendors in one call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VendorStatus {
    /// Speech to text.
    pub stt: ServiceHealth,
    /// Text to speech.
    pub tts: ServiceHealth,
}

/// Which speech engines a voice worker says it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeechEngine {
    /// Models on the worker's own machine, which take no vendor key.
    Local,
    /// Stand-ins (`--fake-vendors`): nothing is really transcribed or spoken.
    StandIns,
}

/// What the connected voice worker says of speech, over all running calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpeechStatus {
    /// `None` when the worker does not say.
    pub engine: Option<SpeechEngine>,
    /// Down when it is down in any running call.
    pub stt: ServiceHealth,
    /// Down when it is down in any running call.
    pub tts: ServiceHealth,
}

/// What is working in a running call. All of it is down while no worker is connected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallHealth {
    /// The voice worker's connection to the hub.
    pub worker: ServiceHealth,
    /// Speech to text.
    pub stt: ServiceHealth,
    /// Text to speech.
    pub tts: ServiceHealth,
}

/// Who a call participant is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParticipantKind {
    /// A person who joined with their own sign-in.
    Human,
    /// An agent invited to the call. The voice worker speaks for it.
    Agent,
}

impl ParticipantKind {
    /// The stored and serialized name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Agent => "agent",
        }
    }
}

/// Availability of an invited agent in a call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallAgentState {
    /// Able to answer when addressed or revising a proposal.
    #[default]
    Active,
    /// Holding because dispatching is paused.
    Paused,
    /// Holding because the provider reported a usage limit.
    UsageLimit,
    /// Holding because the agent hit its daily turn cap.
    DailyCap,
    /// Stopped because the agent spent its reply budget for this stay in the call.
    TurnBudget,
}

impl CallAgentState {
    /// The stored and serialized name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::UsageLimit => "usage_limit",
            Self::DailyCap => "daily_cap",
            Self::TurnBudget => "turn_budget",
        }
    }

    /// Parses a stored state name.
    #[must_use]
    pub fn from_stored(raw: &str) -> Option<Self> {
        match raw {
            "active" => Some(Self::Active),
            "paused" => Some(Self::Paused),
            "usage_limit" => Some(Self::UsageLimit),
            "daily_cap" => Some(Self::DailyCap),
            "turn_budget" => Some(Self::TurnBudget),
            _ => None,
        }
    }
}

/// Which voice worker service generated a usage record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerUsageKind {
    /// Speech-to-text transcription.
    Stt,
    /// Text-to-speech synthesis.
    Tts,
    /// Ambient call router call.
    Router,
}

/// Usage reported by the voice worker for a call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerCallUsage {
    /// Which service used resources.
    pub kind: WorkerUsageKind,
    /// Audio duration in milliseconds (for STT).
    pub audio_ms: i64,
    /// Synthesized characters (for TTS).
    pub characters: i64,
    /// Prompt tokens (for the router).
    pub input_tokens: i64,
    /// Completion tokens (for the router).
    pub output_tokens: i64,
    /// Vendor-reported cost, or zero when local/unspecified.
    pub cost_usd: UsdCost,
}

/// Turn and session cost reported by an invited agent's runner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCallUsage {
    /// CLI session ID whose running cost total `session_cost_usd` represents.
    pub session_id: String,
    /// Running cost total for `session_id`, when the CLI reports one.
    pub session_cost_usd: Option<UsdCost>,
    /// Monotonic count of replies this agent has given in its current stay.
    pub replies_used: u32,
    /// Reply budget enforced for this stay.
    pub reply_budget: u32,
}

/// Accumulated usage and cost across one call.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallUsage {
    /// Total transcribed human audio in milliseconds.
    pub stt_audio_ms: i64,
    /// Total synthesized agent speech characters.
    pub tts_characters: i64,
    /// Total router prompt tokens.
    pub router_input_tokens: i64,
    /// Total router completion tokens.
    pub router_output_tokens: i64,
    /// Total completed agent replies across the call.
    pub agent_turns: i64,
    /// Total STT cost in US dollars (API-equivalent estimate when reported).
    pub stt_cost_usd: UsdCost,
    /// Total TTS cost in US dollars.
    pub tts_cost_usd: UsdCost,
    /// Total router cost in US dollars.
    pub router_cost_usd: UsdCost,
    /// Total agent CLI turn cost in US dollars (deduped per CLI session).
    pub agent_cost_usd: UsdCost,
    /// Sum of `stt_cost_usd`, `tts_cost_usd`, `router_cost_usd`, and `agent_cost_usd`.
    pub total_cost_usd: UsdCost,
}

impl CallUsage {
    /// Recomputes `total_cost_usd` from the four cost buckets using saturating addition.
    #[must_use]
    pub fn with_total(mut self) -> Self {
        let total = self
            .stt_cost_usd
            .0
            .saturating_add(self.tts_cost_usd.0)
            .saturating_add(self.router_cost_usd.0)
            .saturating_add(self.agent_cost_usd.0);
        self.total_cost_usd = UsdCost(total);
        self
    }
}

/// One person or agent in a call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallParticipant {
    /// Person's handle or agent ID.
    pub handle: String,
    /// Person or agent.
    pub kind: ParticipantKind,
    /// RFC 3339 time of the latest join.
    pub joined_at: String,
    /// RFC 3339 time they left, unless still in the call.
    pub left_at: Option<String>,
    /// Current availability for an agent in a call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<CallAgentState>,
    /// Short explanation when `state` is not `Active`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_detail: Option<String>,
    /// Replies this agent has given during its current stay in the call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replies_used: Option<u32>,
    /// Maximum replies allowed for this stay in the call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_budget: Option<u32>,
}

/// A voice call in a project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Call {
    /// Call ID.
    pub id: String,
    /// Owning project.
    pub project_slug: String,
    /// Optional title; empty when none was given.
    pub title: String,
    /// Who started it.
    pub started_by: String,
    /// RFC 3339 start time.
    pub started_at: String,
    /// RFC 3339 end time, unless the call is still running.
    pub ended_at: Option<String>,
    /// Who ended it: the last person to leave, or whoever ended it.
    pub ended_by: Option<String>,
    /// Everyone who has been in the call.
    pub participants: Vec<CallParticipant>,
    /// Whether the hub owner has let this call's agents change the hub, not only read it. Never
    /// true once a member has been in the call.
    #[serde(default)]
    pub agents_can_act: bool,
    /// Whether Settings decides `agents_can_act` for every call, so it cannot be switched in one.
    #[serde(default)]
    pub actions_fixed: bool,
    /// What is working, while the call is running. It is not stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<CallHealth>,
    /// Accumulated usage and cost across STT, TTS, router, and agent turns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<CallUsage>,
    /// Agents' hands, in the order they went up.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hands: Vec<CallHand>,
    /// The agent whose reply is with the voice worker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaking: Option<String>,
    /// Vendor of the worker's router, which is sent the transcript. It is not stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub router: Option<String>,
    /// How fast prepared answers started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency: Option<CallLatency>,
    /// Written after the call ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<CallSummary>,
}

impl Call {
    /// Whether the call is still running.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.ended_at.is_none()
    }

    /// Whether `agent_id` may use [`CALL_ACTION_TOOLS`] right now: actions are on, and it is
    /// writing an answer a person asked it for. A draft nobody asked for changes nothing, and nor
    /// does revising a proposal.
    #[must_use]
    pub fn agent_may_act(&self, agent_id: &str) -> bool {
        self.agents_can_act
            && self.is_active()
            && self.hands.iter().any(|hand| {
                hand.agent_id.eq_ignore_ascii_case(agent_id)
                    && hand.state == HandState::Called
                    && hand.reason != HandReason::Feedback
                    && !hand.ready
            })
    }

    /// Whether `handle` is in the call now as `kind`.
    #[must_use]
    pub fn has_present(&self, handle: &str, kind: ParticipantKind) -> bool {
        self.participants
            .iter()
            .any(|p| p.kind == kind && p.left_at.is_none() && p.handle.eq_ignore_ascii_case(handle))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agent_may_act_only_while_writing_an_answer_someone_asked_for() {
        let hand = |state, reason, ready| CallHand {
            agent_id: "Builder".to_string(),
            state,
            reason,
            request_id: "r".to_string(),
            preview: None,
            ready,
            stale: false,
            requested_at: String::new(),
            raised_at: None,
            called_at: None,
        };
        let mut call = Call {
            id: "c".to_string(),
            project_slug: "alpha".to_string(),
            title: String::new(),
            started_by: "owner".to_string(),
            started_at: String::new(),
            ended_at: None,
            ended_by: None,
            participants: Vec::new(),
            agents_can_act: true,
            actions_fixed: false,
            health: None,
            usage: None,
            hands: Vec::new(),
            speaking: None,
            router: None,
            latency: None,
            summary: None,
        };
        assert!(!call.agent_may_act("builder"), "no hand");

        for (state, reason, ready, may) in [
            (HandState::Called, HandReason::Addressed, false, true),
            (HandState::Called, HandReason::CalledOn, false, true),
            (HandState::Called, HandReason::Router, false, true),
            (HandState::Drafting, HandReason::Router, false, false),
            (HandState::Raised, HandReason::Router, true, false),
            (HandState::Called, HandReason::Feedback, false, false),
            (HandState::Called, HandReason::CalledOn, true, false),
        ] {
            call.hands = vec![hand(state, reason, ready)];
            assert_eq!(
                call.agent_may_act("builder"),
                may,
                "{state:?} {reason:?} ready={ready}"
            );
        }

        call.hands = vec![hand(HandState::Called, HandReason::Addressed, false)];
        assert!(!call.agent_may_act("reviewer"), "someone else's hand");
        call.agents_can_act = false;
        assert!(!call.agent_may_act("builder"), "actions off");
        call.agents_can_act = true;
        call.ended_at = Some(String::new());
        assert!(!call.agent_may_act("builder"), "ended");
    }
}
