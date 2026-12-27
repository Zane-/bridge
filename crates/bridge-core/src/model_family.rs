//! Shared model-family (vendor) classification used by the auto-merge cross-model gate,
//! review summaries, telemetry, and autopilot reviewer selection.
//!
//! Classification looks only at a **model identifier** (never at an agent handle), so an agent
//! cannot change its family by picking a name. When an admin binds a model to an API token
//! (see [`normalize_token_model`]), the hub records that model for the caller's reviews, items,
//! and presence instead of trusting the self-reported value.

use crate::{BridgeError, BridgeResult};

/// Maximum length of a token-bound model identifier.
pub const MAX_TOKEN_MODEL_CHARS: usize = 64;

/// Known model vendor families.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModelFamily {
    /// Anthropic Claude models (and the `tuppence` alias).
    Anthropic,
    /// Google Gemini / Gemma models (and the `antigravity` alias).
    Google,
    /// `OpenAI` GPT / Codex / o-series models.
    OpenAi,
}

impl ModelFamily {
    /// Stable lowercase vendor key (`anthropic`, `google`, `openai`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::Google => "google",
            Self::OpenAi => "openai",
        }
    }
}

const ANTHROPIC_MARKERS: &[&str] = &[
    "claude",
    "anthropic",
    "opus",
    "sonnet",
    "haiku",
    "fable",
    "tuppence",
];
const GOOGLE_MARKERS: &[&str] = &["gemini", "gemma", "google", "antigravity"];
const OPENAI_MARKERS: &[&str] = &["gpt", "codex", "openai"];
const OPENAI_PREFIXES: &[&str] = &["o1", "o3", "o4"];

/// Classifies a model identifier into a known [`ModelFamily`], or `None` when unrecognized.
#[must_use]
pub fn known_model_family(model: &str) -> Option<ModelFamily> {
    let model = model.trim().to_ascii_lowercase();
    if model.is_empty() {
        return None;
    }
    if ANTHROPIC_MARKERS.iter().any(|k| model.contains(k)) {
        Some(ModelFamily::Anthropic)
    } else if GOOGLE_MARKERS.iter().any(|k| model.contains(k)) {
        Some(ModelFamily::Google)
    } else if OPENAI_MARKERS.iter().any(|k| model.contains(k))
        || OPENAI_PREFIXES.iter().any(|p| model.starts_with(p))
    {
        Some(ModelFamily::OpenAi)
    } else {
        None
    }
}

/// Returns a comparable family key for `model`: the vendor key for known families, the
/// normalized model string itself for unknown models, and `None` for missing/blank models.
///
/// Two models are "the same family" exactly when their keys are equal.
#[must_use]
pub fn model_family(model: Option<&str>) -> Option<String> {
    let trimmed = model.map(str::trim).filter(|m| !m.is_empty())?;
    Some(known_model_family(trimmed).map_or_else(
        || trimmed.to_ascii_lowercase(),
        |family| family.as_str().to_string(),
    ))
}

/// Validates and normalizes an admin-supplied model to bind to an API token.
///
/// Blank input means "no bound model". Otherwise the model must be 1..=64 characters of
/// `[A-Za-z0-9._:/-]` and is stored trimmed (case preserved for display).
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] for over-long or malformed identifiers.
pub fn normalize_token_model(raw: Option<&str>) -> BridgeResult<Option<String>> {
    let Some(model) = raw.map(str::trim).filter(|m| !m.is_empty()) else {
        return Ok(None);
    };
    if model.chars().count() > MAX_TOKEN_MODEL_CHARS
        || !model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':' | b'/'))
    {
        return Err(BridgeError::InvalidInput(format!(
            "model must be 1..={MAX_TOKEN_MODEL_CHARS} characters of [A-Za-z0-9._:/-]"
        )));
    }
    Ok(Some(model.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_known_vendors_and_aliases() {
        for m in [
            "claude-opus-5-5",
            "Claude Sonnet 5.5",
            "claude-haiku-5-5",
            "claude-fable-5-2",
            "tuppence",
        ] {
            assert_eq!(known_model_family(m), Some(ModelFamily::Anthropic), "{m}");
        }
        for m in ["gemini-neon-high", "gemini-3-pro", "gemma-2", "antigravity"] {
            assert_eq!(known_model_family(m), Some(ModelFamily::Google), "{m}");
        }
        for m in ["gpt-5", "codex-mini", "o3-pro", "o4-mini"] {
            assert_eq!(known_model_family(m), Some(ModelFamily::OpenAi), "{m}");
        }
        assert_eq!(known_model_family("llama-4"), None);
        assert_eq!(known_model_family("  "), None);
    }

    #[test]
    fn family_key_matches_vendor_or_falls_back_to_model() {
        assert_eq!(
            model_family(Some("claude-opus-5-5")).as_deref(),
            Some("anthropic")
        );
        assert_eq!(model_family(Some("tuppence")), model_family(Some("opus")));
        assert_eq!(
            model_family(Some("antigravity")),
            model_family(Some("gemini-neon-high"))
        );
        assert_eq!(model_family(Some(" Llama-4 ")).as_deref(), Some("llama-4"));
        assert_eq!(model_family(Some("")), None);
        assert_eq!(model_family(None), None);
    }

    #[test]
    fn token_model_validation() {
        assert_eq!(normalize_token_model(None).ok(), Some(None));
        assert_eq!(normalize_token_model(Some("  ")).ok(), Some(None));
        assert_eq!(
            normalize_token_model(Some(" claude-opus-5-5 ")).ok(),
            Some(Some("claude-opus-5-5".to_string()))
        );
        assert_eq!(
            normalize_token_model(Some("google/gemini-3-pro:high")).ok(),
            Some(Some("google/gemini-3-pro:high".to_string()))
        );
        assert!(normalize_token_model(Some("claude opus")).is_err());
        assert!(normalize_token_model(Some(&"x".repeat(65))).is_err());
    }
}
