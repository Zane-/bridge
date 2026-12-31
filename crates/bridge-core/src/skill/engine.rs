//! Skill trigger engine wire DTOs (embeddings, per-project overrides, trigger test results) and
//! the `[TRIGGERED SKILLS]` prompt formatter.
//!
//! The matcher itself lives in the server (`SkillTriggerHook`); these types give the store, the
//! server, and the UI one shared, serializable contract.

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use super::v2::SkillActivationMode;
use super::{MAX_SKILLS_PROMPT_CHAR_BUDGET, ProjectSkill, SkillMode, SkillSource};

/// A persisted skill-only intent embedding (isolated from memory embeddings).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillEmbeddingRecord {
    /// Skill identifier (admin/hub UUID or `"repo:<path>"`).
    pub skill_id: String,
    /// Project scope of the vector cache (or [`super::HUB_GLOBAL_SKILL_SCOPE`]).
    pub project_slug: String,
    /// Embedding provider (e.g. `"ollama"`).
    pub provider: String,
    /// Embedding model (e.g. `"nomic-embed-text"`).
    pub model: String,
    /// Vector dimensionality.
    pub dims: usize,
    /// [`super::compute_skill_intent_hash`] of the embedded intent text.
    pub intent_hash: String,
    /// Little-endian `f32` vector bytes (`dims * 4` bytes).
    #[serde(default)]
    pub vector_bytes: Vec<u8>,
    /// Last update timestamp (RFC 3339; assigned by the store when empty).
    #[serde(default)]
    pub updated_at: String,
}

/// A per-project enable/disable override for a Hub-global or repo skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSkillOverride {
    /// Project the override applies to.
    pub project_slug: String,
    /// Overridden skill identifier.
    pub skill_id: String,
    /// Whether the skill is enabled for this project (project precedence over Hub globals).
    pub enabled: bool,
    /// Actor who last changed the override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_by: Option<String>,
    /// Last update timestamp (RFC 3339).
    pub updated_at: String,
}

/// Input for creating or replacing a [`ProjectSkillOverride`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpsertProjectSkillOverride {
    /// Project the override applies to (populated from the URL path on REST calls).
    #[serde(default)]
    pub project_slug: String,
    /// Overridden skill identifier.
    pub skill_id: String,
    /// Whether the skill is enabled for this project.
    pub enabled: bool,
    /// Actor making the change.
    #[serde(default)]
    pub updated_by: Option<String>,
}

/// One skill selected by the trigger engine, with its explanation trace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillTriggerMatch {
    /// Skill identifier.
    pub skill_id: String,
    /// Skill name.
    pub name: String,
    /// Skill description.
    #[serde(default)]
    pub description: String,
    /// Trusted origin.
    pub source: SkillSource,
    /// Activation mode that admitted the skill.
    pub activation_mode: SkillActivationMode,
    /// Activation priority.
    pub priority: u8,
    /// Combined ranking score.
    pub score: f64,
    /// Skill-only cosine similarity, when an embedding was compared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cosine_score: Option<f64>,
    /// Trigger globs that matched touched paths.
    #[serde(default)]
    pub matched_paths: Vec<String>,
    /// Keywords found in the turn text.
    #[serde(default)]
    pub matched_keywords: Vec<String>,
    /// Error patterns found in the turn text.
    #[serde(default)]
    pub matched_errors: Vec<String>,
    /// Human-readable trace (e.g. `"matched path ios/** + cosine=0.74"`).
    #[serde(default)]
    pub reason: String,
    /// Estimated injected characters.
    #[serde(default)]
    pub estimated_chars: usize,
}

/// Request body for `POST /api/projects/{slug}/skills/test-triggers`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillTriggerTestRequest {
    /// Simulated turn text.
    pub query: String,
    /// Simulated turn mode.
    pub mode: Option<SkillMode>,
    /// Simulated touched paths.
    pub touched_paths: Vec<String>,
    /// Optional cap override (bounded by [`MAX_TRIGGERED_SKILLS_PER_TURN`] server-side).
    pub max_triggered: Option<usize>,
    /// Whether `always` skills are included in the response alongside triggered ones.
    pub include_always: bool,
}

/// Response for `POST /api/projects/{slug}/skills/test-triggers`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillTriggerTestResponse {
    /// Project slug.
    pub project_slug: String,
    /// Skills that would be active for the simulated turn, in injection order.
    pub active_skills: Vec<SkillTriggerMatch>,
    /// Number of skills evaluated.
    pub evaluated_count: usize,
    /// Number of `triggered` skills that fired.
    pub triggered_count: usize,
    /// Number of `always` skills included.
    pub always_count: usize,
    /// Embedding mode used (e.g. `"cosine"`, `"deterministic_only"`).
    pub embedding_mode: String,
    /// Rendered prompt section that would be injected.
    pub prompt_section: String,
}

/// Applies per-project overrides without mutating each skill's canonical
/// [`ProjectSkill::enabled`] flag: `enabled = false` sets [`ProjectSkill::overridden_disabled`]
/// to `true` so the skill is excluded for this project while preserving its hub-wide or repo
/// default; `enabled = true` clears [`ProjectSkill::overridden_disabled`]. Overrides match by
/// skill id.
pub fn apply_project_skill_overrides(
    skills: &mut [ProjectSkill],
    overrides: &[ProjectSkillOverride],
) {
    for skill in skills.iter_mut() {
        if let Some(found) = overrides.iter().rev().find(|o| o.skill_id == skill.id) {
            skill.overridden_disabled = !found.enabled;
        }
    }
}

fn source_label(skill: &ProjectSkill) -> String {
    match (&skill.source, &skill.path) {
        (SkillSource::Repo, Some(p)) => format!("repo: {p}"),
        (SkillSource::Repo, None) => "repo".to_string(),
        (SkillSource::Admin, _) => "admin".to_string(),
        (SkillSource::HubGlobal, _) => "hub".to_string(),
        (SkillSource::ExternalRegistry, Some(p)) => format!("registry: {p}"),
        (SkillSource::ExternalRegistry, None) => "registry".to_string(),
    }
}

fn single_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn take_chars(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

fn truncate_with_suffix(text: &str, max_chars: usize) -> String {
    const SUFFIX: &str = "\n...[skill truncated to fit budget]";
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let suffix_len = SUFFIX.chars().count();
    if max_chars <= suffix_len {
        return take_chars(text, max_chars);
    }
    format!("{}{SUFFIX}", take_chars(text, max_chars - suffix_len))
}

fn render_triggered_block(skill: &ProjectSkill, matched: &SkillTriggerMatch) -> String {
    let mut out = String::new();
    let reason = single_line(&matched.reason);
    let _ = write!(
        out,
        "### {} [{}]",
        single_line(&skill.name),
        source_label(skill)
    );
    if reason.is_empty() {
        out.push('\n');
    } else {
        let _ = writeln!(out, " (trigger: {})", take_chars(&reason, 240));
    }
    if !skill.description.trim().is_empty() {
        let _ = writeln!(out, "_{}_", single_line(&skill.description));
    }
    let body = skill.body.trim();
    match skill.activation.max_inject_chars {
        Some(max) if body.chars().count() > max => out.push_str(&truncate_with_suffix(body, max)),
        _ => out.push_str(body),
    }
    out.push('\n');
    out
}

/// Renders the `[TRIGGERED SKILLS]` prompt section strictly within `char_budget` Unicode scalar
/// values (capped at [`MAX_SKILLS_PROMPT_CHAR_BUDGET`]), annotating each skill with its trigger
/// reason. Callers pass their already-ranked and capped slice (e.g. up to
/// `MAX_TRIGGERED_SKILLS_PER_TURN` in live hooks or the requested `max_triggered` in the trigger
/// tester). Blocks that do not fit are truncated on a char boundary when enough room remains, else
/// dropped. Returns an empty string when nothing fits.
#[must_use]
pub fn format_triggered_skills_prompt_section(
    skills: &[(&ProjectSkill, &SkillTriggerMatch)],
    char_budget: usize,
) -> String {
    const MIN_TRUNCATED_BLOCK_CHARS: usize = 96;
    let budget = char_budget.min(MAX_SKILLS_PROMPT_CHAR_BUDGET);
    let header = "[TRIGGERED SKILLS]\nThese specialized playbooks were activated by this turn's \
                  context; follow them where relevant:\n\n";
    let header_chars = header.chars().count();
    if budget <= header_chars {
        return String::new();
    }
    let mut out = header.to_string();
    let mut used = header_chars;
    let mut included = 0_usize;
    for (skill, matched) in skills.iter().filter(|(skill, _)| {
        skill.enabled && !skill.overridden_disabled && !skill.body.trim().is_empty()
    }) {
        let block = render_triggered_block(skill, matched);
        let sep = if included == 0 { "" } else { "\n" };
        let needed = sep.len() + block.chars().count();
        if used + needed <= budget {
            out.push_str(sep);
            out.push_str(&block);
            used += needed;
            included += 1;
            continue;
        }
        let remaining = budget.saturating_sub(used + sep.len());
        if remaining >= MIN_TRUNCATED_BLOCK_CHARS {
            out.push_str(sep);
            out.push_str(&truncate_with_suffix(&block, remaining));
            included += 1;
        }
        break;
    }
    if included == 0 { String::new() } else { out }
}
