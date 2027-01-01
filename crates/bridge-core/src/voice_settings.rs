//! What the hub owner has set for voice calls: whether agents may act, what they are told, and
//! the model each one takes calls on.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::{BridgeError, BridgeResult};
use crate::model_catalog::ModelSelection;

/// Longest the owner's instructions for calls may be.
pub const MAX_CALL_INSTRUCTIONS_CHARS: usize = 4_000;

/// Whether agents in calls may change the hub, across every call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallActions {
    /// The owner turns actions on in each call. Off until then.
    #[default]
    PerCall,
    /// On in every call, except one a member has been in.
    Always,
    /// Off in every call.
    Never,
}

impl CallActions {
    /// The stored spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PerCall => "per_call",
            Self::Always => "always",
            Self::Never => "never",
        }
    }

    /// Reads the stored spelling. Anything unknown is the careful default.
    #[must_use]
    pub fn from_stored(value: &str) -> Self {
        match value {
            "always" => Self::Always,
            "never" => Self::Never,
            _ => Self::PerCall,
        }
    }
}

/// The hub's settings for voice calls.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceSettings {
    /// Whether agents may act in calls.
    pub agent_actions: CallActions,
    /// The owner's own words, told to every agent as it joins a call.
    pub instructions: String,
    /// The model an agent takes calls on, by agent handle. An agent not listed uses its usual one.
    pub models: BTreeMap<String, ModelSelection>,
}

/// A change to [`VoiceSettings`]. What is left out stays as it is.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceSettingsPatch {
    /// Whether agents may act in calls.
    #[serde(default)]
    pub agent_actions: Option<CallActions>,
    /// Replaces the instructions; empty clears them.
    #[serde(default)]
    pub instructions: Option<String>,
    /// Call models to set, or to clear with `null`.
    #[serde(default)]
    pub models: BTreeMap<String, Option<ModelSelection>>,
}

impl VoiceSettingsPatch {
    /// Trims the instructions.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] if they are too long.
    pub fn normalized(mut self) -> BridgeResult<Self> {
        if let Some(instructions) = &mut self.instructions {
            *instructions = instructions.trim().to_string();
            if instructions.chars().count() > MAX_CALL_INSTRUCTIONS_CHARS {
                return Err(BridgeError::InvalidInput(format!(
                    "call instructions exceed {MAX_CALL_INSTRUCTIONS_CHARS} characters"
                )));
            }
        }
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_actions_round_trip_and_unknown_ones_are_careful() {
        for actions in [
            CallActions::PerCall,
            CallActions::Always,
            CallActions::Never,
        ] {
            assert_eq!(CallActions::from_stored(actions.as_str()), actions);
        }
        assert_eq!(CallActions::from_stored("sometimes"), CallActions::PerCall);
    }

    #[test]
    fn instructions_are_trimmed_and_bounded() {
        let patch = |text: String| VoiceSettingsPatch {
            instructions: Some(text),
            ..VoiceSettingsPatch::default()
        };
        let kept = patch("  be brief \n".to_string()).normalized();
        assert_eq!(
            kept.ok().and_then(|p| p.instructions).as_deref(),
            Some("be brief")
        );
        let long = "x".repeat(MAX_CALL_INSTRUCTIONS_CHARS + 1);
        assert!(patch(long).normalized().is_err());
    }
}
