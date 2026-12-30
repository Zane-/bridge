//! Voice calls. The protocol between hub, voice worker and app is in `docs/voice-protocol.md`.

use serde::{Deserialize, Serialize};

/// Longest call title, in characters.
pub const MAX_CALL_TITLE_CHARS: usize = 200;

/// Longest transcript line, in characters.
pub const MAX_CALL_LINE_CHARS: usize = 4_000;

/// Longest utterance ID a voice worker may use.
pub const MAX_UTTERANCE_ID_CHARS: usize = 100;

/// How long after a call ends a person's last finished line is still accepted.
pub const TRANSCRIPT_GRACE_SECS: i64 = 30;

/// One line of a call's transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallLine {
    /// The call.
    pub call_id: String,
    /// The call's project.
    pub project_slug: String,
    /// Stays the same while a line is revised.
    pub utterance_id: String,
    /// Who spoke: a person's handle or an agent ID.
    pub handle: String,
    /// Person or agent.
    pub kind: ParticipantKind,
    /// What was said, with recognized credentials masked.
    pub text: String,
    /// Whether the line is finished. Only finished lines are stored.
    #[serde(rename = "final")]
    pub is_final: bool,
    /// An agent was cut off here; the rest of its line was never played.
    pub interrupted: bool,
    /// When the speech began, in milliseconds since the Unix epoch.
    pub started_at_ms: i64,
}

/// A person's speech as the voice worker heard it, finished or not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caption {
    /// The call.
    pub call_id: String,
    /// The person's handle.
    pub handle: String,
    /// Stays the same while the line is revised.
    pub utterance_id: String,
    /// The words so far.
    pub text: String,
    /// Whether these are the last words of the line.
    pub is_final: bool,
    /// When the speech began, in milliseconds since the Unix epoch.
    pub started_at_ms: i64,
}

/// Where an agent's spoken line has got to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeechState {
    /// The hub has the text and no report yet.
    Pending,
    /// The worker is playing it.
    Started,
    /// All of it was played.
    Finished,
    /// It was cut off.
    Interrupted,
    /// It could not be played, or only partly.
    Failed,
}

impl SpeechState {
    /// The stored and serialized name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Started => "started",
            Self::Finished => "finished",
            Self::Interrupted => "interrupted",
            Self::Failed => "failed",
        }
    }

    /// The state stored under `name`.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        [
            Self::Pending,
            Self::Started,
            Self::Finished,
            Self::Interrupted,
            Self::Failed,
        ]
        .into_iter()
        .find(|state| state.as_str() == name)
    }

    /// Whether nothing more will be reported.
    #[must_use]
    pub const fn is_over(self) -> bool {
        matches!(self, Self::Finished | Self::Interrupted | Self::Failed)
    }
}

/// A line the hub asked the voice worker to speak for an agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Speech {
    /// Speech ID, also the utterance ID of its transcript line.
    pub id: String,
    /// The call.
    pub call_id: String,
    /// The agent speaking.
    pub agent_id: String,
    /// The text to speak, with recognized credentials masked.
    pub text: String,
    /// Where it has got to.
    pub state: SpeechState,
    /// How many characters were played, once it was cut off.
    pub played_chars: Option<u32>,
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
