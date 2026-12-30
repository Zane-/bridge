//! Voice calls. The protocol between hub, voice worker and app is in `docs/voice-protocol.md`.

use serde::{Deserialize, Serialize};

/// Longest call title, in characters.
pub const MAX_CALL_TITLE_CHARS: usize = 200;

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
