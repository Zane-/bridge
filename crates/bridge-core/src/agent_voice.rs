//! Which voice each agent speaks with in a call (`docs/voice-protocol.md`).
//!
//! The voices belong to the voice worker's speech engine, so the worker says which there are. The
//! hub keeps the owner's choices and gives every other agent one of its own.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use crate::{BridgeError, BridgeResult};

/// Most voices a worker may offer, and most agents it may map to one.
pub const MAX_VOICES: usize = 200;

/// Longest voice ID.
pub const MAX_VOICE_ID_CHARS: usize = 64;

/// What the voice worker says it can speak with.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceCatalog {
    /// Voices suited to the worker's language, most preferred first.
    #[serde(default)]
    pub voices: Vec<String>,
    /// Voices the worker's own settings give to agents, by agent ID.
    #[serde(default)]
    pub agent_voices: BTreeMap<String, String>,
}

impl VoiceCatalog {
    /// Checks the sizes and spelling of what a worker sent.
    ///
    /// # Errors
    /// Returns what is wrong with it.
    pub fn validate(&self) -> BridgeResult<()> {
        if self.voices.len() > MAX_VOICES || self.agent_voices.len() > MAX_VOICES {
            return Err(BridgeError::InvalidInput(format!(
                "a voice catalog holds at most {MAX_VOICES} voices"
            )));
        }
        self.voices
            .iter()
            .chain(self.agent_voices.values())
            .try_for_each(|voice| validate_voice_id(voice))
    }

    fn offers(&self, voice_id: &str) -> bool {
        self.voices.iter().any(|voice| voice == voice_id)
    }

    fn mapped(&self, agent_id: &str) -> Option<&str> {
        self.agent_voices
            .iter()
            .find(|(agent, _)| agent.eq_ignore_ascii_case(agent_id))
            .map(|(_, voice)| voice.as_str())
            .filter(|voice| self.offers(voice))
    }
}

/// Checks that a voice ID is one a speech engine could use.
///
/// # Errors
/// Returns why it is not.
pub fn validate_voice_id(voice_id: &str) -> BridgeResult<()> {
    let fits = !voice_id.is_empty() && voice_id.len() <= MAX_VOICE_ID_CHARS;
    if fits
        && voice_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-.".contains(&byte))
    {
        Ok(())
    } else {
        Err(BridgeError::InvalidInput(format!(
            "a voice ID is 1 to {MAX_VOICE_ID_CHARS} letters, digits, '_', '-' or '.'"
        )))
    }
}

/// A voice kept for an agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredVoice {
    /// Agent.
    pub agent_id: String,
    /// Voice.
    pub voice_id: String,
    /// Whether the hub owner picked it, rather than the hub.
    pub chosen: bool,
}

/// Why an agent has the voice it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceSource {
    /// The hub owner picked it.
    Chosen,
    /// The voice worker's own settings name it.
    Worker,
    /// The hub gave the agent one no other agent had.
    Assigned,
    /// No worker has said which voices there are.
    Unknown,
}

/// The voice an agent speaks with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentVoice {
    /// Agent.
    pub agent_id: String,
    /// Voice, or `None` to leave it to the worker.
    pub voice_id: Option<String>,
    /// Where it came from.
    pub source: VoiceSource,
    /// The owner's choice, when the worker no longer offers it.
    pub unavailable: Option<String>,
}

/// The voice of each of `agents`, in order: the owner's choice, else the worker's setting, else the
/// one it was given before, else the voice fewest others have.
///
/// An [`VoiceSource::Assigned`] voice has to be stored, so that it stays the same next time.
#[must_use]
pub fn assign_voices(
    catalog: &VoiceCatalog,
    stored: &[StoredVoice],
    agents: &[String],
) -> Vec<AgentVoice> {
    let kept: HashMap<String, &StoredVoice> = stored
        .iter()
        .map(|voice| (voice.agent_id.to_ascii_lowercase(), voice))
        .collect();
    // Who already sounds like what, so a new voice differs from all of them.
    let mut taken: HashMap<&str, usize> = HashMap::new();
    for (agent, voice) in &kept {
        let in_use = if voice.chosen && catalog.offers(&voice.voice_id) {
            Some(voice.voice_id.as_str())
        } else {
            catalog
                .mapped(agent)
                .or_else(|| (!voice.chosen).then_some(voice.voice_id.as_str()))
        };
        if let Some(voice_id) = in_use {
            *taken.entry(voice_id).or_default() += 1;
        }
    }
    for (agent, voice_id) in &catalog.agent_voices {
        if !kept.contains_key(&agent.to_ascii_lowercase()) {
            *taken.entry(voice_id.as_str()).or_default() += 1;
        }
    }

    agents
        .iter()
        .map(|agent| {
            let before = kept.get(&agent.to_ascii_lowercase()).copied();
            let chosen = before.filter(|voice| voice.chosen);
            let answer =
                |voice_id: Option<&str>, source, unavailable: Option<&StoredVoice>| AgentVoice {
                    agent_id: agent.clone(),
                    voice_id: voice_id.map(str::to_string),
                    source,
                    unavailable: unavailable.map(|voice| voice.voice_id.clone()),
                };
            if catalog.voices.is_empty() {
                return match chosen {
                    Some(voice) => answer(Some(&voice.voice_id), VoiceSource::Chosen, None),
                    None => answer(None, VoiceSource::Unknown, None),
                };
            }
            if let Some(voice) = chosen.filter(|voice| catalog.offers(&voice.voice_id)) {
                return answer(Some(&voice.voice_id), VoiceSource::Chosen, None);
            }
            if let Some(voice_id) = catalog.mapped(agent) {
                return answer(Some(voice_id), VoiceSource::Worker, chosen);
            }
            if let Some(voice) =
                before.filter(|voice| !voice.chosen && catalog.offers(&voice.voice_id))
            {
                return answer(Some(&voice.voice_id), VoiceSource::Assigned, None);
            }
            // The first of the least used, so agents share a voice only when none is left.
            let next = catalog
                .voices
                .iter()
                .min_by_key(|voice| taken.get(voice.as_str()).copied().unwrap_or(0));
            if let Some(voice_id) = next {
                *taken.entry(voice_id.as_str()).or_default() += 1;
            }
            answer(next.map(String::as_str), VoiceSource::Assigned, chosen)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog(voices: &[&str]) -> VoiceCatalog {
        VoiceCatalog {
            voices: voices.iter().map(|v| (*v).to_string()).collect(),
            agent_voices: BTreeMap::new(),
        }
    }

    fn stored(agent: &str, voice: &str, chosen: bool) -> StoredVoice {
        StoredVoice {
            agent_id: agent.to_string(),
            voice_id: voice.to_string(),
            chosen,
        }
    }

    fn voices(catalog: &VoiceCatalog, kept: &[StoredVoice], agents: &[&str]) -> Vec<String> {
        let agents: Vec<String> = agents.iter().map(|a| (*a).to_string()).collect();
        assign_voices(catalog, kept, &agents)
            .into_iter()
            .map(|voice| voice.voice_id.unwrap_or_default())
            .collect()
    }

    #[test]
    fn agents_get_different_voices_until_none_is_left() {
        let got = voices(&catalog(&["a", "b"]), &[], &["one", "two", "three"]);
        assert_eq!(got, ["a", "b", "a"]);
    }

    #[test]
    fn a_voice_already_held_is_kept_and_not_given_out_again() {
        let kept = [stored("Two", "a", false), stored("owner-pick", "b", true)];
        let got = voices(&catalog(&["a", "b", "c"]), &kept, &["one", "two"]);
        assert_eq!(got, ["c", "a"]);
    }

    #[test]
    fn the_owners_choice_beats_the_workers_setting_which_beats_a_stored_voice() {
        let mut offered = catalog(&["a", "b", "c"]);
        offered
            .agent_voices
            .insert("One".to_string(), "b".to_string());
        offered
            .agent_voices
            .insert("two".to_string(), "c".to_string());
        let kept = [stored("one", "a", true), stored("two", "a", false)];
        assert_eq!(voices(&offered, &kept, &["one", "two"]), ["a", "c"]);
        // A new agent avoids all three.
        assert_eq!(voices(&offered, &kept, &["three"]), ["b"]);
    }

    #[test]
    fn a_choice_the_worker_no_longer_offers_is_reported_not_used() {
        let kept = [stored("one", "gone", true)];
        let got = assign_voices(&catalog(&["a"]), &kept, &["one".to_string()]);
        assert_eq!(got[0].voice_id.as_deref(), Some("a"));
        assert_eq!(got[0].unavailable.as_deref(), Some("gone"));
    }

    #[test]
    fn with_no_catalog_only_a_choice_is_sent() {
        let kept = [stored("one", "a", true), stored("two", "b", false)];
        let got = voices(&VoiceCatalog::default(), &kept, &["one", "two"]);
        assert_eq!(got, ["a", ""]);
    }

    #[test]
    fn a_catalog_with_odd_or_too_many_voices_is_refused() {
        assert!(catalog(&["af_heart", "en-US.1"]).validate().is_ok());
        for bad in ["", "a b", "../etc", "a/b"] {
            assert!(catalog(&[bad]).validate().is_err(), "{bad:?}");
        }
        let many: Vec<String> = (0..=MAX_VOICES).map(|n| format!("v{n}")).collect();
        let many = VoiceCatalog {
            voices: many,
            agent_voices: BTreeMap::new(),
        };
        assert!(many.validate().is_err());
    }
}
