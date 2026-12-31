//! `bridge-skill/v2` activation, trigger, and eval schema (100% backwards-compatible with v1).
//!
//! v1 skills (no `activation:` block) default to [`SkillActivationMode::Always`], which preserves
//! the exact legacy behavior: they are injected into every matching [`SkillMode`] turn.
//! v2 `triggered` skills fire only through the dedicated skill trigger engine (deterministic
//! `paths` / `keywords` / `error_patterns` triggers or a high-precision skill-only cosine match
//! over the short intent text), and `manual` skills never fire automatically.

use std::collections::BTreeSet;
use std::fmt;
use std::fmt::Write as _;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::yaml::{self, YamlNode};
use super::{MAX_SKILL_BODY_CHARS, ProjectSkill, SkillMode, ValidatedSkillSpec};
use crate::error::{BridgeError, BridgeResult};
use crate::masking::redact_secrets;

/// Schema identifier written into v2 `SKILL.md` frontmatter.
pub const SKILL_SCHEMA_V2: &str = "bridge-skill/v2";
/// Legacy schema identifier (implied when `schema:` is absent).
pub const SKILL_SCHEMA_V1: &str = "bridge-skill/v1";
/// Reserved internal project scope under which Hub-global skills are stored.
pub const HUB_GLOBAL_SKILL_SCOPE: &str = "__hub__";
/// Default skill-only cosine threshold in basis points (`0.62`): precision-first, no false fires.
pub const DEFAULT_SKILL_MIN_SIMILARITY_BPS: u16 = 6_200;
/// Lowest accepted `min_similarity` in basis points (`0.25`).
pub const MIN_SKILL_MIN_SIMILARITY_BPS: u16 = 2_500;
/// Highest accepted `min_similarity` in basis points (`0.95`).
pub const MAX_SKILL_MIN_SIMILARITY_BPS: u16 = 9_500;
/// Default activation priority (higher wins when the per-turn cap is reached).
pub const DEFAULT_SKILL_PRIORITY: u8 = 50;
/// Maximum activation priority.
pub const MAX_SKILL_PRIORITY: u8 = 100;
/// Maximum number of `triggered` skills injected into a single turn.
pub const MAX_TRIGGERED_SKILLS_PER_TURN: usize = 3;
/// Maximum entries per deterministic trigger list (`paths`, `keywords`, `error_patterns`).
pub const MAX_SKILL_TRIGGER_PATTERNS: usize = 24;
/// Maximum `semantic_phrases` per skill.
pub const MAX_SKILL_SEMANTIC_PHRASES: usize = 16;
/// Maximum total eval cases (`should_fire` + `must_not_fire`) per skill.
pub const MAX_SKILL_EVAL_CASES: usize = 32;
/// Maximum length of a single trigger entry (Unicode scalar values).
pub const MAX_SKILL_TRIGGER_CHARS: usize = 200;
/// Maximum length of a single eval case query (Unicode scalar values).
pub const MAX_SKILL_EVAL_QUERY_CHARS: usize = 1_000;

/// How a skill is activated for a turn.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum SkillActivationMode {
    /// Injected into every turn whose [`SkillMode`] matches (exact v1 behavior).
    #[default]
    Always,
    /// Injected only when a deterministic trigger or the skill-only cosine gate fires.
    Triggered,
    /// Never injected automatically; only on explicit request.
    Manual,
}

impl SkillActivationMode {
    /// All activation modes in canonical order.
    pub const ALL: [Self; 3] = [Self::Always, Self::Triggered, Self::Manual];

    /// Canonical `snake_case` identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::Triggered => "triggered",
            Self::Manual => "manual",
        }
    }
}

impl fmt::Display for SkillActivationMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SkillActivationMode {
    type Err = BridgeError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "always" => Ok(Self::Always),
            "triggered" | "trigger" => Ok(Self::Triggered),
            "manual" => Ok(Self::Manual),
            other => Err(BridgeError::InvalidInput(format!(
                "unknown skill activation mode '{other}' (expected always, triggered, or manual)"
            ))),
        }
    }
}

/// Activation settings for a skill (`activation:` frontmatter block).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillActivationConfig {
    /// Activation mode (defaults to [`SkillActivationMode::Always`]).
    pub mode: SkillActivationMode,
    /// Skill-only cosine threshold in basis points (`6200` = `0.62`).
    pub min_similarity_bps: u16,
    /// Priority used to rank triggered skills against the per-turn cap (`0..=100`).
    pub priority: u8,
    /// Optional cap on injected body characters (`<= MAX_SKILL_BODY_CHARS`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_inject_chars: Option<usize>,
}

impl Default for SkillActivationConfig {
    fn default() -> Self {
        Self {
            mode: SkillActivationMode::Always,
            min_similarity_bps: DEFAULT_SKILL_MIN_SIMILARITY_BPS,
            priority: DEFAULT_SKILL_PRIORITY,
            max_inject_chars: None,
        }
    }
}

impl SkillActivationConfig {
    /// The similarity threshold as a fraction (`0.62`).
    #[must_use]
    pub fn min_similarity(&self) -> f64 {
        f64::from(self.min_similarity_bps) / 10_000.0
    }
}

/// Deterministic and semantic triggers (`triggers:` frontmatter block).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillTriggers {
    /// Glob patterns over touched paths (e.g. `"ios/**"`, `"**/*.pbxproj"`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// Case-insensitive keywords matched against the turn text.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub keywords: Vec<String>,
    /// Regular expressions matched against error output in the turn text.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub error_patterns: Vec<String>,
    /// Short intent phrases embedded (with name + description) for skill-only cosine matching.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub semantic_phrases: Vec<String>,
}

impl SkillTriggers {
    /// Whether no trigger of any kind is declared.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
            && self.keywords.is_empty()
            && self.error_patterns.is_empty()
            && self.semantic_phrases.is_empty()
    }
}

/// A single activation eval case.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillEvalCase {
    /// Turn text to evaluate.
    pub query: String,
    /// Paths touched by the simulated turn.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub touched_paths: Vec<String>,
    /// Simulated turn mode, when relevant.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<SkillMode>,
}

/// Activation eval matrix (`evals:` frontmatter block).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillEvals {
    /// Cases on which the skill must fire.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub should_fire: Vec<SkillEvalCase>,
    /// Cases on which the skill must stay silent.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub must_not_fire: Vec<SkillEvalCase>,
}

impl SkillEvals {
    /// Whether no eval case is declared.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.should_fire.is_empty() && self.must_not_fire.is_empty()
    }
}

/// Builds the short intent text embedded for skill-only cosine matching.
///
/// Strictly intent fields only (`name`, `description`, `semantic_phrases`), never body text, so
/// editing playbook prose never requires re-embedding.
#[must_use]
pub fn format_skill_intent_text(
    name: &str,
    description: &str,
    semantic_phrases: &[String],
) -> String {
    let mut parts: Vec<&str> = Vec::with_capacity(semantic_phrases.len() + 2);
    for part in [name, description]
        .into_iter()
        .chain(semantic_phrases.iter().map(String::as_str))
    {
        let trimmed = part.trim();
        if !trimmed.is_empty() {
            parts.push(trimmed);
        }
    }
    parts.join("\n")
}

/// Stable SHA-256 hex digest of [`format_skill_intent_text`] (re-embed only when this changes).
#[must_use]
pub fn compute_skill_intent_hash(
    name: &str,
    description: &str,
    semantic_phrases: &[String],
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"bridge-skill-intent/v1\n");
    hasher.update(format_skill_intent_text(name, description, semantic_phrases).as_bytes());
    hex::encode(hasher.finalize())
}

fn normalize_entries(
    field: &str,
    values: &[String],
    max_items: usize,
    case_insensitive: bool,
) -> BridgeResult<Vec<String>> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for value in values {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.chars().count() > MAX_SKILL_TRIGGER_CHARS {
            return Err(BridgeError::InvalidInput(format!(
                "skill {field} entries must be at most {MAX_SKILL_TRIGGER_CHARS} characters"
            )));
        }
        if trimmed.chars().any(char::is_control) {
            return Err(BridgeError::InvalidInput(format!(
                "skill {field} entries must not contain control characters"
            )));
        }
        let key = if case_insensitive {
            trimmed.to_lowercase()
        } else {
            trimmed.to_string()
        };
        if seen.insert(key) {
            out.push(trimmed.to_string());
        }
    }
    if out.len() > max_items {
        return Err(BridgeError::InvalidInput(format!(
            "skill {field} may have at most {max_items} entries"
        )));
    }
    Ok(out)
}

/// Validates and normalizes activation settings.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] when a field is out of bounds.
pub fn validate_skill_activation(
    activation: &SkillActivationConfig,
) -> BridgeResult<SkillActivationConfig> {
    if !(MIN_SKILL_MIN_SIMILARITY_BPS..=MAX_SKILL_MIN_SIMILARITY_BPS)
        .contains(&activation.min_similarity_bps)
    {
        return Err(BridgeError::InvalidInput(format!(
            "skill activation min_similarity_bps must be between {MIN_SKILL_MIN_SIMILARITY_BPS} \
             and {MAX_SKILL_MIN_SIMILARITY_BPS}"
        )));
    }
    if activation.priority > MAX_SKILL_PRIORITY {
        return Err(BridgeError::InvalidInput(format!(
            "skill activation priority must be at most {MAX_SKILL_PRIORITY}"
        )));
    }
    if let Some(max) = activation.max_inject_chars
        && (max == 0 || max > MAX_SKILL_BODY_CHARS)
    {
        return Err(BridgeError::InvalidInput(format!(
            "skill activation max_inject_chars must be between 1 and {MAX_SKILL_BODY_CHARS}"
        )));
    }
    Ok(activation.clone())
}

/// Validates and normalizes trigger lists (trimmed, deduplicated, bounded).
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] when a list or entry exceeds its bound.
pub fn validate_skill_triggers(triggers: &SkillTriggers) -> BridgeResult<SkillTriggers> {
    Ok(SkillTriggers {
        paths: normalize_entries("paths", &triggers.paths, MAX_SKILL_TRIGGER_PATTERNS, false)?,
        keywords: normalize_entries(
            "keywords",
            &triggers.keywords,
            MAX_SKILL_TRIGGER_PATTERNS,
            true,
        )?,
        error_patterns: normalize_entries(
            "error_patterns",
            &triggers.error_patterns,
            MAX_SKILL_TRIGGER_PATTERNS,
            false,
        )?,
        semantic_phrases: normalize_entries(
            "semantic_phrases",
            &triggers.semantic_phrases,
            MAX_SKILL_SEMANTIC_PHRASES,
            true,
        )?,
    })
}

fn validate_eval_cases(field: &str, cases: &[SkillEvalCase]) -> BridgeResult<Vec<SkillEvalCase>> {
    let mut out = Vec::with_capacity(cases.len());
    for case in cases {
        let query = case.query.trim();
        if query.is_empty() {
            return Err(BridgeError::InvalidInput(format!(
                "skill evals.{field} cases must have a non-empty query"
            )));
        }
        if query.chars().count() > MAX_SKILL_EVAL_QUERY_CHARS {
            return Err(BridgeError::InvalidInput(format!(
                "skill evals.{field} queries must be at most {MAX_SKILL_EVAL_QUERY_CHARS} characters"
            )));
        }
        out.push(SkillEvalCase {
            query: query.to_string(),
            touched_paths: normalize_entries(
                "evals touched_paths",
                &case.touched_paths,
                MAX_SKILL_TRIGGER_PATTERNS,
                false,
            )?,
            mode: case.mode,
        });
    }
    Ok(out)
}

/// Validates eval cases (non-empty bounded queries, at most [`MAX_SKILL_EVAL_CASES`] total).
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] when a case is malformed or the matrix is too large.
pub fn validate_skill_evals(evals: &SkillEvals) -> BridgeResult<SkillEvals> {
    if evals.should_fire.len() + evals.must_not_fire.len() > MAX_SKILL_EVAL_CASES {
        return Err(BridgeError::InvalidInput(format!(
            "skill evals may have at most {MAX_SKILL_EVAL_CASES} cases in total"
        )));
    }
    Ok(SkillEvals {
        should_fire: validate_eval_cases("should_fire", &evals.should_fire)?,
        must_not_fire: validate_eval_cases("must_not_fire", &evals.must_not_fire)?,
    })
}

impl ValidatedSkillSpec {
    /// Attaches validated v2 activation, triggers, and evals, recomputing [`Self::intent_hash`].
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] when any v2 field fails validation.
    pub fn with_v2(
        mut self,
        activation: &SkillActivationConfig,
        triggers: &SkillTriggers,
        evals: &SkillEvals,
    ) -> BridgeResult<Self> {
        self.activation = validate_skill_activation(activation)?;
        self.triggers = validate_skill_triggers(triggers)?;
        self.evals = validate_skill_evals(evals)?;
        self.intent_hash = compute_skill_intent_hash(
            &self.name,
            &self.description,
            &self.triggers.semantic_phrases,
        );
        Ok(self)
    }
}

// --- Frontmatter -> v2 fields -------------------------------------------------------------

/// Parses a decimal similarity (`0.62`, `.7`, `1`) into basis points without float casts.
fn parse_similarity_decimal(raw: &str) -> BridgeResult<u16> {
    let invalid = || {
        BridgeError::InvalidInput(format!(
            "invalid skill activation min_similarity '{raw}' (expected a decimal like 0.62)"
        ))
    };
    let trimmed = raw.trim();
    let (int_part, frac_part) = trimmed.split_once('.').unwrap_or((trimmed, ""));
    if frac_part.len() > 4
        || !int_part.chars().all(|c| c.is_ascii_digit())
        || !frac_part.chars().all(|c| c.is_ascii_digit())
        || (int_part.is_empty() && frac_part.is_empty())
    {
        return Err(invalid());
    }
    let int_value: u32 = if int_part.is_empty() {
        0
    } else {
        int_part.parse().map_err(|_| invalid())?
    };
    let frac_value: u32 = if frac_part.is_empty() {
        0
    } else {
        let padded = format!("{frac_part:0<4}");
        padded.parse().map_err(|_| invalid())?
    };
    let bps = int_value
        .checked_mul(10_000)
        .and_then(|v| v.checked_add(frac_value))
        .ok_or_else(invalid)?;
    u16::try_from(bps).map_err(|_| invalid())
}

fn parse_int<T: FromStr>(field: &str, raw: &str) -> BridgeResult<T> {
    raw.trim().parse().map_err(|_| {
        BridgeError::InvalidInput(format!("invalid skill {field} value '{}'", raw.trim()))
    })
}

fn scalar<'a>(field: &str, node: &'a YamlNode) -> BridgeResult<&'a str> {
    node.as_scalar()
        .ok_or_else(|| BridgeError::InvalidInput(format!("skill {field} must be a scalar value")))
}

pub(super) fn parse_activation_node(node: &YamlNode) -> BridgeResult<SkillActivationConfig> {
    let mut activation = SkillActivationConfig::default();
    if let Some(mode) = node.as_scalar() {
        if !mode.trim().is_empty() {
            activation.mode = mode.parse()?;
        }
        return Ok(activation);
    }
    let Some(entries) = node.as_map() else {
        return Err(BridgeError::InvalidInput(
            "skill activation must be a map".to_string(),
        ));
    };
    for (key, value) in entries {
        match key.as_str() {
            "mode" => activation.mode = scalar("activation.mode", value)?.parse()?,
            "min_similarity" => {
                activation.min_similarity_bps =
                    parse_similarity_decimal(scalar("activation.min_similarity", value)?)?;
            }
            "min_similarity_bps" => {
                activation.min_similarity_bps = parse_int(
                    "activation.min_similarity_bps",
                    scalar("activation.min_similarity_bps", value)?,
                )?;
            }
            "priority" => {
                activation.priority =
                    parse_int("activation.priority", scalar("activation.priority", value)?)?;
            }
            "max_inject_chars" => {
                let raw = scalar("activation.max_inject_chars", value)?.trim();
                activation.max_inject_chars = match raw {
                    "" | "~" | "null" | "none" => None,
                    other => Some(parse_int("activation.max_inject_chars", other)?),
                };
            }
            _ => {}
        }
    }
    Ok(activation)
}

fn redact_all(values: &[String]) -> Vec<String> {
    values.iter().map(|v| redact_secrets(v)).collect()
}

pub(super) fn parse_triggers_node(node: &YamlNode) -> SkillTriggers {
    let mut triggers = SkillTriggers::default();
    for (key, value) in node.as_map().unwrap_or_default() {
        let list = redact_all(&value.string_list());
        match key.as_str() {
            "paths" | "path" | "globs" => triggers.paths = list,
            "keywords" | "keyword" => triggers.keywords = list,
            "error_patterns" | "errors" => triggers.error_patterns = list,
            "semantic_phrases" | "semantic" | "phrases" => triggers.semantic_phrases = list,
            _ => {}
        }
    }
    triggers
}

fn parse_eval_case(node: &YamlNode) -> BridgeResult<SkillEvalCase> {
    if let Some(query) = node.as_scalar() {
        return Ok(SkillEvalCase {
            query: redact_secrets(query),
            ..SkillEvalCase::default()
        });
    }
    let mut case = SkillEvalCase::default();
    for (key, value) in node.as_map().unwrap_or_default() {
        match key.as_str() {
            "query" | "prompt" => case.query = redact_secrets(scalar("evals query", value)?),
            "touched_paths" | "paths" => case.touched_paths = redact_all(&value.string_list()),
            "mode" => {
                let raw = scalar("evals mode", value)?;
                if !raw.trim().is_empty() {
                    case.mode = Some(SkillMode::parse_token(raw).ok_or_else(|| {
                        BridgeError::InvalidInput(format!("unknown skill eval mode '{raw}'"))
                    })?);
                }
            }
            _ => {}
        }
    }
    Ok(case)
}

fn parse_eval_list(node: &YamlNode) -> BridgeResult<Vec<SkillEvalCase>> {
    match node {
        YamlNode::List(items) => items.iter().map(parse_eval_case).collect(),
        YamlNode::Scalar(s) if s.trim().is_empty() => Ok(Vec::new()),
        other => Ok(vec![parse_eval_case(other)?]),
    }
}

pub(super) fn parse_evals_node(node: &YamlNode) -> BridgeResult<SkillEvals> {
    let mut evals = SkillEvals::default();
    for (key, value) in node.as_map().unwrap_or_default() {
        match key.as_str() {
            "should_fire" => evals.should_fire = parse_eval_list(value)?,
            "must_not_fire" | "should_not_fire" => evals.must_not_fire = parse_eval_list(value)?,
            _ => {}
        }
    }
    Ok(evals)
}

// --- v2 rendering -------------------------------------------------------------------------

fn format_bps(bps: u16) -> String {
    let int_part = bps / 10_000;
    let frac = format!("{:04}", bps % 10_000);
    let frac = frac.trim_end_matches('0');
    if frac.is_empty() {
        format!("{int_part}.0")
    } else {
        format!("{int_part}.{frac}")
    }
}

fn write_eval_cases(out: &mut String, key: &str, cases: &[SkillEvalCase]) {
    if cases.is_empty() {
        return;
    }
    let _ = writeln!(out, "  {key}:");
    for case in cases {
        let _ = writeln!(out, "    - query: {}", yaml::quote(&case.query));
        if !case.touched_paths.is_empty() {
            let _ = writeln!(
                out,
                "      touched_paths: {}",
                yaml::flow_list(&case.touched_paths)
            );
        }
        if let Some(mode) = case.mode {
            let _ = writeln!(out, "      mode: {mode}");
        }
    }
}

/// Renders a skill as clean `bridge-skill/v2` Markdown with YAML frontmatter that round-trips
/// through [`super::parse_skill_markdown`].
#[must_use]
pub fn render_skill_markdown(skill: &ProjectSkill) -> String {
    let mut out = String::from("---\n");
    let _ = writeln!(out, "schema: {SKILL_SCHEMA_V2}");
    let _ = writeln!(out, "name: {}", yaml::quote(skill.name.trim()));
    if !skill.description.trim().is_empty() {
        let _ = writeln!(
            out,
            "description: {}",
            yaml::quote(skill.description.trim())
        );
    }
    if !skill.modes.is_empty() {
        let modes: Vec<&str> = skill.modes.iter().map(|m| m.as_str()).collect();
        let _ = writeln!(out, "modes: [{}]", modes.join(", "));
    }
    let _ = writeln!(out, "enabled: {}", skill.enabled);
    let activation = &skill.activation;
    out.push_str("activation:\n");
    let _ = writeln!(out, "  mode: {}", activation.mode);
    let _ = writeln!(
        out,
        "  min_similarity: {}",
        format_bps(activation.min_similarity_bps)
    );
    let _ = writeln!(out, "  priority: {}", activation.priority);
    if let Some(max) = activation.max_inject_chars {
        let _ = writeln!(out, "  max_inject_chars: {max}");
    }
    let triggers = &skill.triggers;
    if !triggers.is_empty() {
        out.push_str("triggers:\n");
        yaml::write_string_list(&mut out, 2, "paths", &triggers.paths);
        yaml::write_string_list(&mut out, 2, "keywords", &triggers.keywords);
        yaml::write_string_list(&mut out, 2, "error_patterns", &triggers.error_patterns);
        yaml::write_string_list(&mut out, 2, "semantic_phrases", &triggers.semantic_phrases);
    }
    if !skill.evals.is_empty() {
        out.push_str("evals:\n");
        write_eval_cases(&mut out, "should_fire", &skill.evals.should_fire);
        write_eval_cases(&mut out, "must_not_fire", &skill.evals.must_not_fire);
    }
    out.push_str("---\n");
    out.push_str(skill.body.trim());
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn similarity_decimal_parsing_avoids_float_casts() {
        assert_eq!(parse_similarity_decimal("0.62").ok(), Some(6_200));
        assert_eq!(parse_similarity_decimal(".7").ok(), Some(7_000));
        assert_eq!(parse_similarity_decimal("0.6255").ok(), Some(6_255));
        assert_eq!(parse_similarity_decimal("1").ok(), Some(10_000));
        assert!(parse_similarity_decimal("0.62555").is_err());
        assert!(parse_similarity_decimal("-0.5").is_err());
        assert!(parse_similarity_decimal("abc").is_err());
        assert_eq!(format_bps(6_200), "0.62");
        assert_eq!(format_bps(6_255), "0.6255");
    }

    #[test]
    fn activation_mode_round_trips() {
        for mode in SkillActivationMode::ALL {
            assert_eq!(
                mode.as_str().parse::<SkillActivationMode>().ok(),
                Some(mode)
            );
            assert_eq!(mode.to_string(), mode.as_str());
        }
        assert!("sometimes".parse::<SkillActivationMode>().is_err());
        assert_eq!(SkillActivationMode::default(), SkillActivationMode::Always);
    }

    #[test]
    fn validation_bounds_and_normalization() {
        let bad = SkillActivationConfig {
            min_similarity_bps: 1_000,
            ..SkillActivationConfig::default()
        };
        assert!(validate_skill_activation(&bad).is_err());
        let bad_inject = SkillActivationConfig {
            max_inject_chars: Some(MAX_SKILL_BODY_CHARS + 1),
            ..SkillActivationConfig::default()
        };
        assert!(validate_skill_activation(&bad_inject).is_err());

        let triggers = validate_skill_triggers(&SkillTriggers {
            keywords: vec![" CodeSign ".into(), "codesign".into(), String::new()],
            ..SkillTriggers::default()
        })
        .expect("valid triggers");
        assert_eq!(triggers.keywords, vec!["CodeSign"]);

        let too_many = SkillTriggers {
            paths: (0..=MAX_SKILL_TRIGGER_PATTERNS)
                .map(|i| format!("p{i}/**"))
                .collect(),
            ..SkillTriggers::default()
        };
        assert!(validate_skill_triggers(&too_many).is_err());

        let empty_query = SkillEvals {
            should_fire: vec![SkillEvalCase::default()],
            ..SkillEvals::default()
        };
        assert!(validate_skill_evals(&empty_query).is_err());
    }
}
