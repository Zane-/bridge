//! What became of a [`ReviewFinding`](super::ReviewFinding) after its review was submitted.
//!
//! A submitted finding never changes. Its progress is kept beside it as a [`FindingUpdate`], so
//! marking one fixed can't alter what the reviewer wrote.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use super::ReviewRecord;
use crate::error::BridgeError;

/// Longest note accepted with a [`FindingUpdate`], in characters.
pub const MAX_FINDING_NOTE_CHARS: usize = 2_000;

/// Whether a finding still needs attention.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingState {
    /// Nobody has dealt with it yet. Every finding starts here.
    #[default]
    Open,
    /// The defect was fixed.
    Fixed,
    /// It will not be fixed; the note says why.
    Dismissed,
}

impl FindingState {
    /// Canonical lowercase string identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Fixed => "fixed",
            Self::Dismissed => "dismissed",
        }
    }
}

impl fmt::Display for FindingState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for FindingState {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "open" => Ok(Self::Open),
            "fixed" => Ok(Self::Fixed),
            "dismissed" => Ok(Self::Dismissed),
            other => Err(BridgeError::InvalidInput(format!(
                "unknown finding state: '{other}'"
            ))),
        }
    }
}

/// The latest state somebody gave one finding of a [`ReviewRecord`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindingUpdate {
    /// Zero-based position in [`ReviewRecord::findings`].
    pub index: usize,
    /// Current state.
    pub state: FindingState,
    /// Why, or what fixed it. Always set when dismissed.
    #[serde(default)]
    pub note: Option<String>,
    /// Handle that made the change.
    pub updated_by: String,
    /// RFC 3339 UTC timestamp of the change.
    pub updated_at: String,
}

impl ReviewRecord {
    /// State of the finding at `index`. One that nobody has updated is open.
    #[must_use]
    pub fn finding_state(&self, index: usize) -> FindingState {
        self.finding_updates
            .iter()
            .find(|update| update.index == index)
            .map_or(FindingState::Open, |update| update.state)
    }

    /// Number of this review's findings that are still open.
    #[must_use]
    pub fn open_findings(&self) -> usize {
        (0..self.findings.len())
            .filter(|&index| self.finding_state(index) == FindingState::Open)
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_round_trip_through_their_stored_names() {
        for state in [
            FindingState::Open,
            FindingState::Fixed,
            FindingState::Dismissed,
        ] {
            assert_eq!(state.as_str().parse::<FindingState>().unwrap(), state);
            assert_eq!(
                serde_json::to_string(&state).unwrap(),
                format!("\"{}\"", state.as_str())
            );
        }
        assert!("resolved".parse::<FindingState>().is_err());
    }
}
