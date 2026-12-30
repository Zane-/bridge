//! Voice calls. The protocol between hub, voice worker and app is in `docs/voice-protocol.md`.

use serde::{Deserialize, Serialize};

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

/// What the hub tells the voice worker to do with an agent's speech. Each is sent once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpeechCommand {
    /// Say this.
    Speak(Speech),
    /// Stop saying it, or do not start.
    Stop {
        /// Speech ID.
        speech_id: String,
    },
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
    /// What is working, while the call is running. It is not stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<CallHealth>,
}

impl Call {
    /// Whether the call is still running.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.ended_at.is_none()
    }

    /// Whether `handle` is in the call now as `kind`.
    #[must_use]
    pub fn has_present(&self, handle: &str, kind: ParticipantKind) -> bool {
        self.participants
            .iter()
            .any(|p| p.kind == kind && p.left_at.is_none() && p.handle.eq_ignore_ascii_case(handle))
    }
}
