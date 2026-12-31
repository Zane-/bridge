//! Project skills (`SKILL.md` playbooks) injected into dispatched turns and autopilots.
//!
//! Skills come strictly from trusted sources:
//! 1. `.bridge/skills/**/SKILL.md` on the project's default branch (never from a PR's commit or
//!    working tree), and
//! 2. Admin-managed skills stored in the Hub database (`Settings -> Projects -> Skills`).
//!
//! 3. Hub-global default skills managed by a Bridge admin (stored under the reserved
//!    [`HUB_GLOBAL_SKILL_SCOPE`]), which projects can opt out of with per-project overrides.
//!
//! Each skill declares YAML frontmatter (`name`, `description`, `modes`, optional `enabled`) and a
//! Markdown playbook body. The dispatcher selects enabled skills matching the turn's [`SkillMode`]
//! (`build`, `review`, `plan`, `health_check`) within a strict character budget.
//!
//! `schema: bridge-skill/v2` frontmatter adds `activation`, `triggers`, and `evals` blocks (see
//! [`SkillActivationConfig`], [`SkillTriggers`], [`SkillEvals`]). Skills without an `activation`
//! block keep the exact v1 behavior ([`SkillActivationMode::Always`]); `triggered` skills are never
//! injected unconditionally and flow strictly through the skill trigger engine.

mod engine;
mod eval;
mod promote;
mod registry;
mod v2;
mod yaml;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

pub use engine::{
    ProjectSkillOverride, SkillEmbeddingRecord, SkillTriggerMatch, SkillTriggerTestRequest,
    SkillTriggerTestResponse, UpsertProjectSkillOverride, apply_project_skill_overrides,
    format_triggered_skills_prompt_section,
};
pub use eval::{
    ProjectSkillEvalReport, ProjectSkillEvalRequest, SkillEvalCaseResult, SkillEvalResult,
    compute_skill_eval_metrics,
};
pub use promote::{PromotedSkillDraft, build_skill_from_playbook};
pub use registry::{
    CreateExternalSkillRegistry, ExternalSkillRegistry, MAX_REGISTRIES_PER_SCOPE,
    MAX_REGISTRY_NAME_CHARS, MAX_REGISTRY_SUBDIR_CHARS, MAX_REGISTRY_URL_CHARS,
    MAX_SKILLS_PER_REGISTRY, SkillRegistrySource, SkillRegistrySyncOutcome,
    UpdateExternalSkillRegistry, is_local_file_repo_url, validate_registry_commit_sha,
    validate_registry_name, validate_registry_repo_url, validate_registry_subdir,
};
pub use v2::{
    DEFAULT_SKILL_MIN_SIMILARITY_BPS, DEFAULT_SKILL_PRIORITY, HUB_GLOBAL_SKILL_SCOPE,
    MAX_SKILL_EVAL_CASES, MAX_SKILL_EVAL_QUERY_CHARS, MAX_SKILL_MIN_SIMILARITY_BPS,
    MAX_SKILL_PRIORITY, MAX_SKILL_SEMANTIC_PHRASES, MAX_SKILL_TRIGGER_CHARS,
    MAX_SKILL_TRIGGER_PATTERNS, MAX_TRIGGERED_SKILLS_PER_TURN, MIN_SKILL_MIN_SIMILARITY_BPS,
    SKILL_SCHEMA_V1, SKILL_SCHEMA_V2, SkillActivationConfig, SkillActivationMode, SkillEvalCase,
    SkillEvals, SkillTriggers, compute_skill_intent_hash, format_skill_intent_text,
    render_skill_markdown, validate_skill_activation, validate_skill_evals,
    validate_skill_triggers,
};

use crate::error::{BridgeError, BridgeResult};
use crate::masking::redact_secrets;
use yaml::YamlNode;

/// Maximum length of a skill name (Unicode scalar values).
pub const MAX_SKILL_NAME_CHARS: usize = 80;
/// Maximum length of a skill description (Unicode scalar values).
pub const MAX_SKILL_DESCRIPTION_CHARS: usize = 240;
/// Maximum length of a single skill's Markdown body (Unicode scalar values).
pub const MAX_SKILL_BODY_CHARS: usize = 8_000;
/// Maximum number of skills stored or loaded per project.
pub const MAX_SKILLS_PER_PROJECT: usize = 40;
/// Default character budget for the `[PROJECT SKILLS]` section injected into a turn prompt.
pub const DEFAULT_SKILLS_PROMPT_CHAR_BUDGET: usize = 6_000;
/// Hard upper bound on a caller-supplied prompt character budget.
pub const MAX_SKILLS_PROMPT_CHAR_BUDGET: usize = 16_000;

/// Dispatched turn mode used to select matching project skills.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillMode {
    /// Implementation turn (`worktree_edit`).
    Build,
    /// Code / PR review turn (`#reviews`, review handoffs, or `[mode: review]`).
    Review,
    /// Planning / discussion / read-only turn (`[mode: plan]`, `[mode: discuss]`, read-only).
    Plan,
    /// Automated or manual project health check turn.
    HealthCheck,
}

impl SkillMode {
    /// All supported skill modes in canonical display order.
    pub const ALL: [Self; 4] = [Self::Build, Self::Review, Self::Plan, Self::HealthCheck];

    /// Canonical `snake_case` identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Build => "build",
            Self::Review => "review",
            Self::Plan => "plan",
            Self::HealthCheck => "health_check",
        }
    }

    /// Parses a single mode token (case-insensitive, allowing `-` or `_` for `health_check`).
    #[must_use]
    pub fn parse_token(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "build" => Some(Self::Build),
            "review" => Some(Self::Review),
            "plan" => Some(Self::Plan),
            "health_check" | "health-check" | "healthcheck" => Some(Self::HealthCheck),
            _ => None,
        }
    }
}

impl fmt::Display for SkillMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Trusted origin of a [`ProjectSkill`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillSource {
    /// Loaded read-only from `.bridge/skills/` on the project's default branch.
    Repo,
    /// Managed by a Bridge admin in Settings and persisted in SQLite.
    Admin,
    /// Hub-global default skill managed by a Bridge admin, shared by every project unless a
    /// project opts out with a [`ProjectSkillOverride`].
    HubGlobal,
    /// Loaded read-only from an admin-configured pinned external git skill registry.
    ExternalRegistry,
}

impl SkillSource {
    /// Canonical `snake_case` identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Repo => "repo",
            Self::Admin => "admin",
            Self::HubGlobal => "hub_global",
            Self::ExternalRegistry => "external_registry",
        }
    }

    /// Deduplication precedence (lower wins): project admin > repo > Hub-global > external registry.
    #[must_use]
    pub const fn precedence(self) -> u8 {
        match self {
            Self::Admin => 0,
            Self::Repo => 1,
            Self::HubGlobal => 2,
            Self::ExternalRegistry => 3,
        }
    }
}

impl fmt::Display for SkillSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A trusted project skill playbook (from the default branch or admin Settings).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSkill {
    /// Unique identifier: UUID for admin skills, or `"repo:<path>"` for default-branch skills.
    pub id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Human-readable skill name (e.g. `"rust-conventions"`).
    pub name: String,
    /// One-line description of when and why this skill applies.
    #[serde(default)]
    pub description: String,
    /// Turn modes this skill applies to. An empty list matches all modes.
    #[serde(default)]
    pub modes: Vec<SkillMode>,
    /// Markdown playbook body injected into matching turns.
    pub body: String,
    /// Whether this skill is active.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Trusted origin (`repo` or `admin`).
    pub source: SkillSource,
    /// Relative path inside the default branch when `source == SkillSource::Repo`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Admin actor who created the skill (admin skills only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    /// Creation timestamp (admin skills only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    /// Last modification timestamp (admin skills only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    /// v2 activation settings (defaults to `always`, the v1 behavior).
    #[serde(default)]
    pub activation: SkillActivationConfig,
    /// v2 deterministic and semantic triggers.
    #[serde(default)]
    pub triggers: SkillTriggers,
    /// v2 activation eval matrix.
    #[serde(default)]
    pub evals: SkillEvals,
    /// [`compute_skill_intent_hash`] of the intent fields (empty on legacy payloads; see
    /// [`ProjectSkill::effective_intent_hash`]).
    #[serde(default)]
    pub intent_hash: String,
    /// Whether a per-project override disabled this (Hub-global or repo) skill.
    #[serde(default)]
    pub overridden_disabled: bool,
}

impl Default for ProjectSkill {
    fn default() -> Self {
        Self {
            id: String::new(),
            project_slug: String::new(),
            name: String::new(),
            description: String::new(),
            modes: Vec::new(),
            body: String::new(),
            enabled: true,
            source: SkillSource::Admin,
            path: None,
            created_by: None,
            created_at: None,
            updated_at: None,
            activation: SkillActivationConfig::default(),
            triggers: SkillTriggers::default(),
            evals: SkillEvals::default(),
            intent_hash: String::new(),
            overridden_disabled: false,
        }
    }
}

impl ProjectSkill {
    /// Short intent text embedded for skill-only cosine matching (never the body).
    #[must_use]
    pub fn intent_text(&self) -> String {
        format_skill_intent_text(
            &self.name,
            &self.description,
            &self.triggers.semantic_phrases,
        )
    }

    /// [`Self::intent_hash`] when present, else computed from the intent fields.
    #[must_use]
    pub fn effective_intent_hash(&self) -> String {
        if self.intent_hash.trim().is_empty() {
            compute_skill_intent_hash(
                &self.name,
                &self.description,
                &self.triggers.semantic_phrases,
            )
        } else {
            self.intent_hash.clone()
        }
    }
}

/// Response returned by `GET /api/projects/{slug}/skills`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSkillsResponse {
    /// Project slug.
    pub project_slug: String,
    /// Project's configured default branch.
    pub default_branch: String,
    /// Trusted git ref read for repo skills (e.g. `"origin/main"` or `"main"`), when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_ref: Option<String>,
    /// Commit SHA of `repo_ref`, when repo skills were inspected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_commit_sha: Option<String>,
    /// Non-fatal diagnostic if the local checkout could not be inspected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_error: Option<String>,
    /// Per-file non-fatal warnings for skipped, malformed, or duplicate repo skills.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Combined trusted skills (admin skills + default-branch repo skills).
    #[serde(default)]
    pub skills: Vec<ProjectSkill>,
}

/// Input payload for creating an admin-managed [`ProjectSkill`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateProjectSkill {
    /// Project slug (populated from URL path on REST calls).
    #[serde(default)]
    pub project_slug: String,
    /// Skill name (unique case-insensitively among admin skills in the project).
    pub name: String,
    /// Optional short description.
    #[serde(default)]
    pub description: String,
    /// Target modes; empty means all modes.
    #[serde(default)]
    pub modes: Vec<SkillMode>,
    /// Markdown playbook instructions.
    pub body: String,
    /// Whether the skill starts enabled (defaults to `true`).
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Admin actor handle (populated from authenticated caller on REST calls).
    #[serde(default)]
    pub created_by: String,
    /// v2 activation settings (defaults to `always`).
    #[serde(default)]
    pub activation: SkillActivationConfig,
    /// v2 triggers.
    #[serde(default)]
    pub triggers: SkillTriggers,
    /// v2 eval matrix.
    #[serde(default)]
    pub evals: SkillEvals,
}

/// Patch payload for updating an admin-managed [`ProjectSkill`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateProjectSkill {
    /// Updated skill name.
    #[serde(default)]
    pub name: Option<String>,
    /// Updated short description.
    #[serde(default)]
    pub description: Option<String>,
    /// Updated mode filter (empty vec = all modes).
    #[serde(default)]
    pub modes: Option<Vec<SkillMode>>,
    /// Updated Markdown body.
    #[serde(default)]
    pub body: Option<String>,
    /// Updated enabled flag.
    #[serde(default)]
    pub enabled: Option<bool>,
    /// Updated v2 activation settings.
    #[serde(default)]
    pub activation: Option<SkillActivationConfig>,
    /// Updated v2 triggers (replaces the whole trigger set).
    #[serde(default)]
    pub triggers: Option<SkillTriggers>,
    /// Updated v2 eval matrix (replaces the whole matrix).
    #[serde(default)]
    pub evals: Option<SkillEvals>,
}

/// Validated, normalized skill specification ready for persistence or display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedSkillSpec {
    /// Trimmed skill name.
    pub name: String,
    /// Trimmed description.
    pub description: String,
    /// Deduplicated, canonically ordered modes (empty = all modes).
    pub modes: Vec<SkillMode>,
    /// Trimmed Markdown body.
    pub body: String,
    /// Enabled flag.
    pub enabled: bool,
    /// Validated v2 activation settings.
    pub activation: SkillActivationConfig,
    /// Validated, normalized v2 triggers.
    pub triggers: SkillTriggers,
    /// Validated v2 eval matrix.
    pub evals: SkillEvals,
    /// [`compute_skill_intent_hash`] of `name`, `description`, and `triggers.semantic_phrases`.
    pub intent_hash: String,
}

/// Result of selecting skills for a turn mode within a character budget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedSkills {
    /// Mode used for filtering.
    pub mode: SkillMode,
    /// Names of skills actually included in [`Self::prompt_section`], in injection order.
    pub active_names: Vec<String>,
    /// Names of included skills whose body had to be truncated to fit the character budget.
    pub truncated_names: Vec<String>,
    /// Number of matching enabled skills skipped because the character budget was exhausted.
    pub dropped_count: usize,
    /// Rendered `[PROJECT SKILLS]` prompt block (empty when no skills matched or budget was 0).
    pub prompt_section: String,
}

const fn default_true() -> bool {
    true
}

/// Validates and normalizes skill fields.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `name` or `body` is empty, contains disallowed
/// control characters, or exceeds configured length bounds.
pub fn validate_skill_spec(
    name: &str,
    description: &str,
    modes: &[SkillMode],
    body: &str,
    enabled: bool,
) -> BridgeResult<ValidatedSkillSpec> {
    let clean_name = name.trim();
    if clean_name.is_empty() {
        return Err(BridgeError::InvalidInput(
            "skill name must not be empty".to_string(),
        ));
    }
    if clean_name.chars().count() > MAX_SKILL_NAME_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "skill name must be at most {MAX_SKILL_NAME_CHARS} characters"
        )));
    }
    if clean_name.chars().any(char::is_control) {
        return Err(BridgeError::InvalidInput(
            "skill name must not contain control characters".to_string(),
        ));
    }

    let clean_desc = description.trim();
    if clean_desc.chars().count() > MAX_SKILL_DESCRIPTION_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "skill description must be at most {MAX_SKILL_DESCRIPTION_CHARS} characters"
        )));
    }

    let clean_body = body.trim();
    if clean_body.is_empty() {
        return Err(BridgeError::InvalidInput(
            "skill body must not be empty".to_string(),
        ));
    }
    if clean_body.chars().count() > MAX_SKILL_BODY_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "skill body must be at most {MAX_SKILL_BODY_CHARS} characters"
        )));
    }

    let dedup_modes: BTreeSet<SkillMode> = modes.iter().copied().collect();
    let ordered_modes: Vec<SkillMode> = SkillMode::ALL
        .into_iter()
        .filter(|m| dedup_modes.contains(m))
        .collect();

    Ok(ValidatedSkillSpec {
        name: clean_name.to_string(),
        description: clean_desc.to_string(),
        modes: ordered_modes,
        body: clean_body.to_string(),
        enabled,
        activation: SkillActivationConfig::default(),
        triggers: SkillTriggers::default(),
        evals: SkillEvals::default(),
        intent_hash: compute_skill_intent_hash(clean_name, clean_desc, &[]),
    })
}

fn unquote_yaml_scalar(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed
    }
}

fn parse_mode_tokens(raw: &str, out: &mut Vec<SkillMode>) -> BridgeResult<()> {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    for part in inner.split(',') {
        let token = unquote_yaml_scalar(part).trim();
        if token.is_empty() {
            continue;
        }
        if token.eq_ignore_ascii_case("all") || token == "*" {
            out.extend_from_slice(&SkillMode::ALL);
            continue;
        }
        let mode = SkillMode::parse_token(token).ok_or_else(|| {
            BridgeError::InvalidInput(format!(
                "unknown skill mode '{token}' (expected build, review, plan, health_check, or all)"
            ))
        })?;
        out.push(mode);
    }
    Ok(())
}

fn parse_modes_node(node: &YamlNode, out: &mut Vec<SkillMode>) -> BridgeResult<()> {
    match node {
        YamlNode::Scalar(raw) => parse_mode_tokens(raw, out),
        YamlNode::List(items) => {
            for item in items {
                let raw = item.as_scalar().ok_or_else(|| {
                    BridgeError::InvalidInput("skill modes must be scalar values".to_string())
                })?;
                parse_mode_tokens(raw, out)?;
            }
            Ok(())
        }
        YamlNode::Map(_) => Err(BridgeError::InvalidInput(
            "skill modes must be a list".to_string(),
        )),
    }
}

fn parse_enabled_node(node: &YamlNode) -> BridgeResult<bool> {
    let raw = node.as_scalar().unwrap_or_default();
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "1" => Ok(true),
        "false" | "no" | "0" => Ok(false),
        other => Err(BridgeError::InvalidInput(format!(
            "invalid skill enabled value '{other}'"
        ))),
    }
}

fn derive_name_from_path(path: &str) -> Option<String> {
    let normalized = path.trim().replace('\\', "/");
    let parts: Vec<&str> = normalized.split('/').filter(|s| !s.is_empty()).collect();
    let last = *parts.last()?;
    if last.eq_ignore_ascii_case("skill.md") {
        parts
            .len()
            .checked_sub(2)
            .and_then(|idx| parts.get(idx))
            .map(|s| (*s).to_string())
    } else {
        Some(
            last.strip_suffix(".md")
                .or_else(|| last.strip_suffix(".MD"))
                .unwrap_or(last)
                .to_string(),
        )
    }
}

/// Splits optional `---` frontmatter from the body. Returns `(frontmatter, body)`.
fn split_frontmatter(content: &str) -> BridgeResult<(Option<&str>, &str)> {
    let Some(after_open) = content
        .strip_prefix("---\n")
        .or_else(|| content.strip_prefix("--- \n"))
    else {
        return Ok((None, content));
    };
    let mut offset = 0_usize;
    for line in after_open.split_inclusive('\n') {
        let trimmed_line = line.trim();
        if trimmed_line == "---" || trimmed_line == "..." {
            return Ok((
                Some(&after_open[..offset]),
                &after_open[offset + line.len()..],
            ));
        }
        offset += line.len();
    }
    Err(BridgeError::InvalidInput(
        "unterminated YAML frontmatter (missing closing '---')".to_string(),
    ))
}

/// Parses a `SKILL.md` file with YAML frontmatter and a Markdown body.
///
/// v1 keys: `name`, `description`, `modes`, optional `enabled`. `schema: bridge-skill/v2` files
/// may also declare nested `activation` (`mode`, `min_similarity` decimal or `min_similarity_bps`
/// integer, `priority`, `max_inject_chars`), `triggers` (`paths`, `keywords`, `error_patterns`,
/// `semantic_phrases`), and `evals` (`should_fire`, `must_not_fire`). Files without v2 blocks parse
/// exactly as before, with `activation.mode = always` and empty triggers/evals. Secrets in the
/// name, description, body, triggers, and evals are redacted.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] on malformed frontmatter, unknown schema, modes, or
/// activation modes, invalid `enabled` flags, or fields failing validation.
pub fn parse_skill_markdown(raw: &str, path: Option<&str>) -> BridgeResult<ValidatedSkillSpec> {
    let normalized = raw.replace("\r\n", "\n");
    let content = normalized.strip_prefix('\u{feff}').unwrap_or(&normalized);
    let (frontmatter, body_slice) = split_frontmatter(content)?;

    let mut name: Option<String> = None;
    let mut description = String::new();
    let mut modes: Vec<SkillMode> = Vec::new();
    let mut enabled = true;
    let mut activation = SkillActivationConfig::default();
    let mut triggers = SkillTriggers::default();
    let mut evals = SkillEvals::default();

    if let Some(frontmatter) = frontmatter {
        let doc = yaml::parse_document(frontmatter);
        for (key, value) in doc.as_map().unwrap_or_default() {
            match key.as_str() {
                "schema" => {
                    let schema = value.as_scalar().unwrap_or_default().trim();
                    if !schema.is_empty() && schema != SKILL_SCHEMA_V1 && schema != SKILL_SCHEMA_V2
                    {
                        return Err(BridgeError::InvalidInput(format!(
                            "unsupported skill schema '{schema}' (expected {SKILL_SCHEMA_V1} or \
                             {SKILL_SCHEMA_V2})"
                        )));
                    }
                }
                "name" => {
                    let parsed = value.as_scalar().unwrap_or_default().trim();
                    if !parsed.is_empty() {
                        name = Some(parsed.to_string());
                    }
                }
                "description" => {
                    value
                        .as_scalar()
                        .unwrap_or_default()
                        .trim()
                        .clone_into(&mut description);
                }
                "modes" | "mode" => parse_modes_node(value, &mut modes)?,
                "enabled" => enabled = parse_enabled_node(value)?,
                "activation" => activation = v2::parse_activation_node(value)?,
                "triggers" => triggers = v2::parse_triggers_node(value),
                "evals" => evals = v2::parse_evals_node(value)?,
                _ => {}
            }
        }
    }

    let resolved_name = name
        .or_else(|| path.and_then(derive_name_from_path))
        .unwrap_or_default();

    validate_skill_spec(
        &redact_secrets(&resolved_name),
        &redact_secrets(&description),
        &modes,
        &redact_secrets(body_slice),
        enabled,
    )?
    .with_v2(&activation, &triggers, &evals)
}

fn render_skill_block(skill: &ProjectSkill) -> String {
    let mut out = String::new();
    let source_label = match (&skill.source, &skill.path) {
        (SkillSource::Repo, Some(p)) => format!("repo: {p}"),
        (SkillSource::Repo, None) => "repo".to_string(),
        (SkillSource::Admin, _) => "admin".to_string(),
        (SkillSource::HubGlobal, _) => "hub".to_string(),
        (SkillSource::ExternalRegistry, Some(p)) => format!("registry: {p}"),
        (SkillSource::ExternalRegistry, None) => "registry".to_string(),
    };
    let _ = writeln!(out, "### {} [{}]", skill.name.trim(), source_label);
    if !skill.description.trim().is_empty() {
        let _ = writeln!(out, "_{}_", skill.description.trim());
    }
    out.push_str(skill.body.trim());
    out.push('\n');
    out
}

fn truncate_to_char_budget(text: &str, max_chars: usize) -> String {
    const SUFFIX: &str = "\n...[skill truncated to fit budget]";
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let suffix_len = SUFFIX.chars().count();
    if max_chars <= suffix_len {
        return text.chars().take(max_chars).collect();
    }
    let prefix: String = text.chars().take(max_chars - suffix_len).collect();
    format!("{prefix}{SUFFIX}")
}

fn select_always_skills(
    skills: &[ProjectSkill],
    mode: Option<SkillMode>,
    char_budget: usize,
) -> (Vec<String>, Vec<String>, usize, String) {
    let budget = char_budget.min(MAX_SKILLS_PROMPT_CHAR_BUDGET);

    // Deduplicate by lowercase skill name; higher-precedence sources win, and among equal
    // sources the later entry wins.
    let mut by_name: BTreeMap<String, &ProjectSkill> = BTreeMap::new();
    for skill in skills {
        let key = skill.name.trim().to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        match by_name.get(&key) {
            Some(existing) if existing.source.precedence() < skill.source.precedence() => {}
            _ => {
                by_name.insert(key, skill);
            }
        }
    }

    let mut matching: Vec<&ProjectSkill> = by_name
        .into_values()
        .filter(|s| {
            s.enabled
                && !s.overridden_disabled
                && s.activation.mode == SkillActivationMode::Always
                && mode.is_none_or(|m| s.modes.is_empty() || s.modes.contains(&m))
        })
        .collect();

    // Prioritize admin-curated skills first, then repo, then Hub-global, then alphabetical.
    matching.sort_by(|a, b| {
        a.source
            .precedence()
            .cmp(&b.source.precedence())
            .then_with(|| {
                a.name
                    .trim()
                    .to_ascii_lowercase()
                    .cmp(&b.name.trim().to_ascii_lowercase())
            })
            .then_with(|| a.id.cmp(&b.id))
    });

    if matching.is_empty() || budget == 0 {
        return (Vec::new(), Vec::new(), matching.len(), String::new());
    }

    let header = match mode {
        Some(m) => format!(
            "[PROJECT SKILLS (mode: {})]\nFollow these project-specific playbooks for this turn:\n\n",
            m.as_str()
        ),
        None => "[PROJECT SKILLS]\nFollow these project-specific playbooks for this turn:\n\n"
            .to_string(),
    };
    let header_chars = header.chars().count();
    if header_chars >= budget {
        return (Vec::new(), Vec::new(), matching.len(), String::new());
    }

    let mut out = header;
    let mut used = header_chars;
    let mut active_names = Vec::new();
    let mut truncated_names = Vec::new();
    let mut dropped_count = 0_usize;

    for skill in matching {
        let block = render_skill_block(skill);
        let sep = if active_names.is_empty() { "" } else { "\n" };
        let needed = sep.chars().count() + block.chars().count();

        if used + needed <= budget {
            out.push_str(sep);
            out.push_str(&block);
            used += needed;
            active_names.push(skill.name.trim().to_string());
        } else if active_names.is_empty() {
            let remaining = budget.saturating_sub(used);
            if remaining >= 48 {
                let truncated = truncate_to_char_budget(&block, remaining);
                used += truncated.chars().count();
                out.push_str(&truncated);
                let clean_name = skill.name.trim().to_string();
                active_names.push(clean_name.clone());
                truncated_names.push(clean_name);
            } else {
                dropped_count += 1;
            }
        } else {
            dropped_count += 1;
        }
    }

    let prompt_section = if active_names.is_empty() {
        String::new()
    } else {
        out
    };

    (active_names, truncated_names, dropped_count, prompt_section)
}

/// Selects enabled `always`-activated skills matching `mode`, deduplicating by lowercase name
/// (project `Admin` overrides `Repo`, which overrides `HubGlobal`), and renders a
/// `[PROJECT SKILLS]` prompt block strictly within `char_budget` Unicode scalar values.
///
/// `triggered` and `manual` skills are never injected here: `triggered` skills flow strictly
/// through the skill trigger engine (see [`format_triggered_skills_prompt_section`]). A
/// higher-precedence skill of any activation mode still shadows a same-named lower one, so an
/// admin can override or disable a repo or Hub-global skill cleanly from Settings.
#[must_use]
pub fn select_skills_for_mode(
    skills: &[ProjectSkill],
    mode: SkillMode,
    char_budget: usize,
) -> SelectedSkills {
    let (active_names, truncated_names, dropped_count, prompt_section) =
        select_always_skills(skills, Some(mode), char_budget);
    SelectedSkills {
        mode,
        active_names,
        truncated_names,
        dropped_count,
        prompt_section,
    }
}

/// Renders the `[PROJECT SKILLS]` section for `mode` (`always` skills only); see
/// [`select_skills_for_mode`].
#[must_use]
pub fn format_skills_prompt_section(
    skills: &[ProjectSkill],
    mode: SkillMode,
    char_budget: usize,
) -> String {
    select_skills_for_mode(skills, mode, char_budget).prompt_section
}

/// Renders the `[PROJECT SKILLS]` section for an optional `mode` (`None` matches every mode and
/// emits a mode-agnostic `[PROJECT SKILLS]` header).
#[must_use]
pub fn format_always_skills_prompt_section(
    skills: &[ProjectSkill],
    mode: Option<SkillMode>,
    char_budget: usize,
) -> String {
    select_always_skills(skills, mode, char_budget).3
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_skill(
        name: &str,
        modes: Vec<SkillMode>,
        body: &str,
        source: SkillSource,
        enabled: bool,
    ) -> ProjectSkill {
        ProjectSkill {
            id: format!("{}:{name}", source.as_str()),
            project_slug: "bridge".to_string(),
            name: name.to_string(),
            description: format!("Desc for {name}"),
            modes,
            body: body.to_string(),
            enabled,
            source,
            path: (source == SkillSource::Repo).then(|| format!(".bridge/skills/{name}/SKILL.md")),
            created_by: (source == SkillSource::Admin).then(|| "zane".to_string()),
            created_at: None,
            updated_at: None,
            ..ProjectSkill::default()
        }
    }

    const V2_SKILL: &str = "\
---
schema: bridge-skill/v2
name: ios-release-signing-debug
description: Diagnose and fix iOS Release signing failures.
modes: [build]
enabled: true
activation:
  mode: triggered            # always | triggered | manual
  min_similarity: 0.7
  priority: 80
  max_inject_chars: 2000
triggers:
  paths:
    - \"ios/**\"
    - \"**/*.pbxproj\"
  keywords:
    - \"CodeSign\"
    - \"provisioning profile\"
  error_patterns:
    - \"errSecInternalComponent\"
    - \"No profiles for .* were found\"
  semantic_phrases:
    - \"iOS release build failing code signing on device\"
evals:
  should_fire:
    - query: \"xcodebuild archive failed with errSecInternalComponent\"
      touched_paths: [\"ios/App.xcodeproj/project.pbxproj\"]
      mode: build
    - query: \"My iPhone release install is failing provisioning checks\"
  must_not_fire:
    - query: \"Fix SQLite FTS5 query ranking\"
      touched_paths: [\"crates/store/src/memories.rs\"]
---
# Steps
Run the signing checklist.
";

    fn spec_to_skill(spec: ValidatedSkillSpec) -> ProjectSkill {
        ProjectSkill {
            id: "admin-1".to_string(),
            project_slug: "demo".to_string(),
            name: spec.name,
            description: spec.description,
            modes: spec.modes,
            body: spec.body,
            enabled: spec.enabled,
            activation: spec.activation,
            triggers: spec.triggers,
            evals: spec.evals,
            intent_hash: spec.intent_hash,
            ..ProjectSkill::default()
        }
    }

    #[test]
    fn v1_files_parse_with_always_activation_and_empty_v2_blocks() {
        let md = "---\nname: rust-conventions\ndescription: Lint rules\nmodes: [build]\n---\nBody";
        let parsed = parse_skill_markdown(md, None).expect("valid v1");
        assert_eq!(parsed.activation, SkillActivationConfig::default());
        assert_eq!(parsed.activation.mode, SkillActivationMode::Always);
        assert!(parsed.triggers.is_empty());
        assert!(parsed.evals.is_empty());
        assert_eq!(
            parsed.intent_hash,
            compute_skill_intent_hash("rust-conventions", "Lint rules", &[])
        );
        // No frontmatter at all: name derived from path, body kept.
        let bare = parse_skill_markdown("Just a body", Some(".bridge/skills/bare/SKILL.md"))
            .expect("bare body");
        assert_eq!(bare.name, "bare");
        assert_eq!(bare.activation.mode, SkillActivationMode::Always);
        // v1 legacy JSON (no v2 fields) deserializes with defaults.
        let legacy: ProjectSkill = serde_json::from_str(
            r#"{"id":"a","project_slug":"p","name":"n","body":"b","source":"admin"}"#,
        )
        .expect("legacy json");
        assert_eq!(legacy.activation.mode, SkillActivationMode::Always);
        assert!(legacy.enabled);
        assert!(!legacy.overridden_disabled);
        assert_eq!(
            legacy.effective_intent_hash(),
            compute_skill_intent_hash("n", "", &[])
        );
    }

    #[test]
    fn v2_frontmatter_parses_and_round_trips_through_render() {
        let parsed = parse_skill_markdown(V2_SKILL, None).expect("valid v2");
        assert_eq!(parsed.activation.mode, SkillActivationMode::Triggered);
        assert_eq!(parsed.activation.min_similarity_bps, 7_000);
        assert_eq!(parsed.activation.priority, 80);
        assert_eq!(parsed.activation.max_inject_chars, Some(2_000));
        assert_eq!(parsed.triggers.paths, vec!["ios/**", "**/*.pbxproj"]);
        assert_eq!(parsed.triggers.keywords.len(), 2);
        assert_eq!(
            parsed.triggers.error_patterns,
            vec!["errSecInternalComponent", "No profiles for .* were found"]
        );
        assert_eq!(parsed.evals.should_fire.len(), 2);
        assert_eq!(
            parsed.evals.should_fire[0].touched_paths,
            vec!["ios/App.xcodeproj/project.pbxproj"]
        );
        assert_eq!(parsed.evals.should_fire[0].mode, Some(SkillMode::Build));
        assert_eq!(parsed.evals.must_not_fire.len(), 1);
        assert_eq!(parsed.modes, vec![SkillMode::Build]);

        let skill = spec_to_skill(parsed.clone());
        let rendered = render_skill_markdown(&skill);
        assert!(rendered.starts_with("---\nschema: bridge-skill/v2\n"));
        let reparsed = parse_skill_markdown(&rendered, None).expect("rendered parses");
        assert_eq!(reparsed, parsed);

        // min_similarity_bps integer form and activation shorthand.
        let bps = "---\nname: x\nactivation:\n  mode: manual\n  min_similarity_bps: 6500\n---\nB";
        let parsed_bps = parse_skill_markdown(bps, None).expect("bps form");
        assert_eq!(parsed_bps.activation.mode, SkillActivationMode::Manual);
        assert_eq!(parsed_bps.activation.min_similarity_bps, 6_500);
        let short = parse_skill_markdown("---\nname: y\nactivation: triggered\n---\nB", None)
            .expect("shorthand");
        assert_eq!(short.activation.mode, SkillActivationMode::Triggered);
    }

    #[test]
    fn v2_rejects_bad_schema_activation_and_bounds() {
        for bad in [
            "---\nschema: other/v9\nname: x\n---\nB",
            "---\nname: x\nactivation:\n  mode: sometimes\n---\nB",
            "---\nname: x\nactivation:\n  min_similarity: 0.1\n---\nB",
            "---\nname: x\nactivation:\n  min_similarity: 0.99\n---\nB",
            "---\nname: x\nactivation:\n  priority: 101\n---\nB",
            "---\nname: x\nevals:\n  should_fire:\n    - mode: deploy\n      query: q\n---\nB",
        ] {
            assert!(
                parse_skill_markdown(bad, None).is_err(),
                "should reject: {bad}"
            );
        }
    }

    #[test]
    fn parse_redacts_secrets_in_all_text_fields() {
        let secret = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
        let md = format!(
            "---\nname: leaky\ndescription: token {secret}\ntriggers:\n  keywords: [\"{secret}\"]\n\
             evals:\n  should_fire:\n    - query: \"use {secret}\"\n---\nexport GITHUB_TOKEN={secret}\n"
        );
        let parsed = parse_skill_markdown(&md, None).expect("parses");
        assert!(!parsed.description.contains(secret));
        assert!(!parsed.body.contains(secret));
        assert!(parsed.triggers.keywords.iter().all(|k| !k.contains(secret)));
        assert!(!parsed.evals.should_fire[0].query.contains(secret));
    }

    #[test]
    fn intent_hash_ignores_body_but_tracks_intent_fields() {
        let a = parse_skill_markdown(V2_SKILL, None).expect("a");
        let b = parse_skill_markdown(
            &V2_SKILL.replace("Run the signing checklist.", "Other."),
            None,
        )
        .expect("b");
        assert_ne!(a.body, b.body);
        assert_eq!(a.intent_hash, b.intent_hash);
        let c =
            parse_skill_markdown(&V2_SKILL.replace("on device", "on simulator"), None).expect("c");
        assert_ne!(a.intent_hash, c.intent_hash);
        assert_eq!(a.intent_hash.len(), 64);
        let text = format_skill_intent_text("n", " d ", &["p1".to_string(), " ".to_string()]);
        assert_eq!(text, "n\nd\np1");
    }

    #[test]
    fn project_skills_section_only_injects_always_skills() {
        let mut triggered = mk_skill("trig", vec![], "TRIGGERED BODY", SkillSource::Admin, true);
        triggered.activation.mode = SkillActivationMode::Triggered;
        let mut manual = mk_skill("man", vec![], "MANUAL BODY", SkillSource::Repo, true);
        manual.activation.mode = SkillActivationMode::Manual;
        let always = mk_skill("alw", vec![], "ALWAYS BODY", SkillSource::Repo, true);
        let mut hub = mk_skill(
            "hub-default",
            vec![],
            "HUB BODY",
            SkillSource::HubGlobal,
            true,
        );
        hub.id = "hub-1".to_string();
        let skills = vec![triggered, manual, always, hub];
        let section = format_skills_prompt_section(&skills, SkillMode::Build, 4_000);
        assert!(section.contains("ALWAYS BODY"));
        assert!(section.contains("HUB BODY"));
        assert!(section.contains("[hub]"));
        assert!(!section.contains("TRIGGERED BODY"));
        assert!(!section.contains("MANUAL BODY"));
        let sel = select_skills_for_mode(&skills, SkillMode::Build, 4_000);
        assert_eq!(sel.active_names, vec!["alw", "hub-default"]);
    }

    #[test]
    fn hub_global_skill_is_shadowed_by_project_and_repo_skills() {
        let skills = vec![
            mk_skill(
                "shared",
                vec![],
                "HUB VERSION",
                SkillSource::HubGlobal,
                true,
            ),
            mk_skill("shared", vec![], "REPO VERSION", SkillSource::Repo, true),
        ];
        let sel = select_skills_for_mode(&skills, SkillMode::Plan, 4_000);
        assert!(sel.prompt_section.contains("REPO VERSION"));
        assert!(!sel.prompt_section.contains("HUB VERSION"));

        let mut hub = mk_skill("opt-out", vec![], "HUB", SkillSource::HubGlobal, true);
        hub.id = "hub-2".to_string();
        let mut list = vec![hub];
        apply_project_skill_overrides(
            &mut list,
            &[ProjectSkillOverride {
                project_slug: "demo".to_string(),
                skill_id: "hub-2".to_string(),
                enabled: false,
                updated_by: None,
                updated_at: String::new(),
            }],
        );
        assert!(list[0].enabled);
        assert!(list[0].overridden_disabled);
        assert_eq!(
            format_skills_prompt_section(&list, SkillMode::Plan, 4_000),
            ""
        );
        assert_eq!(format_always_skills_prompt_section(&list, None, 4_000), "");

        // Re-enabling via override restores eligibility while keeping canonical enabled=true.
        apply_project_skill_overrides(
            &mut list,
            &[ProjectSkillOverride {
                project_slug: "demo".to_string(),
                skill_id: "hub-2".to_string(),
                enabled: true,
                updated_by: None,
                updated_at: String::new(),
            }],
        );
        assert!(list[0].enabled);
        assert!(!list[0].overridden_disabled);
        let any_mode = format_always_skills_prompt_section(&list, None, 4_000);
        assert!(any_mode.starts_with("[PROJECT SKILLS]\n"));
        assert!(any_mode.contains("HUB"));
    }

    fn trigger_match(skill: &ProjectSkill, reason: &str) -> SkillTriggerMatch {
        SkillTriggerMatch {
            skill_id: skill.id.clone(),
            name: skill.name.clone(),
            description: skill.description.clone(),
            source: skill.source,
            activation_mode: SkillActivationMode::Triggered,
            priority: skill.activation.priority,
            score: 1.0,
            cosine_score: Some(0.74),
            matched_paths: vec!["ios/**".to_string()],
            matched_keywords: Vec::new(),
            matched_errors: Vec::new(),
            reason: reason.to_string(),
            estimated_chars: skill.body.chars().count(),
        }
    }

    #[test]
    fn triggered_section_is_budget_safe_and_annotated() {
        let skills: Vec<ProjectSkill> = (0..5)
            .map(|i| {
                let mut s = mk_skill(
                    &format!("skill-{i}"),
                    vec![],
                    &"é漢🚀".repeat(200),
                    SkillSource::Admin,
                    true,
                );
                s.activation.mode = SkillActivationMode::Triggered;
                s
            })
            .collect();
        let matches: Vec<SkillTriggerMatch> = skills
            .iter()
            .map(|s| trigger_match(s, "matched path ios/**\n+ cosine=0.74"))
            .collect();
        let pairs: Vec<(&ProjectSkill, &SkillTriggerMatch)> = skills.iter().zip(&matches).collect();

        let full = format_triggered_skills_prompt_section(&pairs, 16_000);
        assert!(full.starts_with("[TRIGGERED SKILLS]"));
        assert!(full.contains("(trigger: matched path ios/** + cosine=0.74)"));
        assert_eq!(full.matches("### skill-").count(), skills.len());

        // Skills with enabled=true but overridden_disabled=true are excluded from both formatters.
        let mut opted_out = skills[0].clone();
        opted_out.overridden_disabled = true;
        let opted_out_match = trigger_match(&opted_out, "kw");
        assert_eq!(
            format_triggered_skills_prompt_section(&[(&opted_out, &opted_out_match)], 16_000),
            ""
        );
        let mut always_opted_out =
            mk_skill("opted-out", vec![], "BODY", SkillSource::HubGlobal, true);
        always_opted_out.overridden_disabled = true;
        assert_eq!(
            select_skills_for_mode(&[always_opted_out], SkillMode::Build, 4_000).active_names,
            Vec::<String>::new()
        );

        for budget in [0, 10, 120, 200, 700, 1_500, 2_000] {
            let out = format_triggered_skills_prompt_section(&pairs, budget);
            assert!(out.chars().count() <= budget, "budget {budget} exceeded");
        }
        assert_eq!(format_triggered_skills_prompt_section(&pairs, 50), "");
        assert_eq!(format_triggered_skills_prompt_section(&[], 4_000), "");

        // max_inject_chars caps a single body.
        let mut capped = skills[0].clone();
        capped.activation.max_inject_chars = Some(100);
        let m = trigger_match(&capped, "kw");
        let out = format_triggered_skills_prompt_section(&[(&capped, &m)], 16_000);
        assert!(out.contains("[skill truncated to fit budget]"));
        assert!(out.chars().count() < 400);
    }

    #[test]
    fn parses_inline_and_multiline_frontmatter() {
        let md = "\
---
name: rust-conventions
description: \"Enforce zero clippy warnings and forbid unsafe\"
modes: [build, review]
---
Always run `cargo clippy --workspace --all-targets -- -D warnings`.
";
        let parsed = parse_skill_markdown(md, Some(".bridge/skills/rust-conventions/SKILL.md"))
            .expect("valid SKILL.md");
        assert_eq!(parsed.name, "rust-conventions");
        assert_eq!(
            parsed.description,
            "Enforce zero clippy warnings and forbid unsafe"
        );
        assert_eq!(parsed.modes, vec![SkillMode::Build, SkillMode::Review]);
        assert!(parsed.enabled);
        assert!(parsed.body.contains("cargo clippy"));

        let multiline = "\
---
name: nightly-audit
description: Health check checklist
modes:
  - health-check
  - plan
enabled: true
---
Check stale PRs and open approvals.
";
        let parsed2 = parse_skill_markdown(multiline, None).expect("valid multiline");
        assert_eq!(parsed2.modes, vec![SkillMode::Plan, SkillMode::HealthCheck]);
    }

    #[test]
    fn rejects_unknown_mode_and_unterminated_frontmatter() {
        let bad_mode = "---\nname: bad\nmodes: [deploy]\n---\nBody";
        assert!(parse_skill_markdown(bad_mode, None).is_err());

        let unterminated = "---\nname: oops\nBody without closing fence";
        assert!(parse_skill_markdown(unterminated, None).is_err());
    }

    #[test]
    fn mode_selection_filters_and_admin_overrides_repo() {
        let skills = vec![
            mk_skill(
                "rust-build",
                vec![SkillMode::Build],
                "Build instructions",
                SkillSource::Repo,
                true,
            ),
            mk_skill(
                "pr-review",
                vec![SkillMode::Review],
                "Repo review instructions",
                SkillSource::Repo,
                true,
            ),
            mk_skill(
                "pr-review",
                vec![SkillMode::Review],
                "Admin override review instructions",
                SkillSource::Admin,
                true,
            ),
            mk_skill(
                "always-on",
                vec![],
                "Applies to every mode",
                SkillSource::Repo,
                true,
            ),
            mk_skill(
                "health-audit",
                vec![SkillMode::HealthCheck],
                "Health check steps",
                SkillSource::Admin,
                true,
            ),
            mk_skill(
                "disabled-plan",
                vec![SkillMode::Plan],
                "Should not appear",
                SkillSource::Admin,
                false,
            ),
        ];

        let review = select_skills_for_mode(&skills, SkillMode::Review, 4_000);
        assert_eq!(review.active_names, vec!["pr-review", "always-on"]);
        assert_eq!(review.dropped_count, 0);
        assert!(
            review
                .prompt_section
                .contains("Admin override review instructions")
        );
        assert!(!review.prompt_section.contains("Repo review instructions"));
        assert!(!review.prompt_section.contains("Build instructions"));

        let plan = select_skills_for_mode(&skills, SkillMode::Plan, 4_000);
        assert_eq!(plan.active_names, vec!["always-on"]);

        let health = select_skills_for_mode(&skills, SkillMode::HealthCheck, 4_000);
        assert_eq!(health.active_names, vec!["health-audit", "always-on"]);
    }

    #[test]
    fn admin_disabled_override_suppresses_repo_skill() {
        let skills = vec![
            mk_skill(
                "noisy-skill",
                vec![SkillMode::Build],
                "Repo version",
                SkillSource::Repo,
                true,
            ),
            mk_skill(
                "noisy-skill",
                vec![SkillMode::Build],
                "Admin disabled it",
                SkillSource::Admin,
                false,
            ),
        ];
        let sel = select_skills_for_mode(&skills, SkillMode::Build, 4_000);
        assert_eq!(sel.active_names, Vec::<String>::new());
        assert_eq!(sel.prompt_section, "");
    }

    #[test]
    fn enforces_strict_character_budget() {
        let skills = vec![
            mk_skill(
                "alpha",
                vec![SkillMode::Build],
                &"A".repeat(120),
                SkillSource::Admin,
                true,
            ),
            mk_skill(
                "beta",
                vec![SkillMode::Build],
                &"B".repeat(120),
                SkillSource::Repo,
                true,
            ),
            mk_skill(
                "gamma",
                vec![SkillMode::Build],
                &"C".repeat(120),
                SkillSource::Repo,
                true,
            ),
        ];

        // Budget large enough for header + alpha, not beta or gamma.
        let sel = select_skills_for_mode(&skills, SkillMode::Build, 280);
        assert_eq!(sel.active_names, vec!["alpha"]);
        assert_eq!(sel.truncated_names, Vec::<String>::new());
        assert_eq!(sel.dropped_count, 2);
        assert!(sel.prompt_section.chars().count() <= 280);

        // Oversized first skill gets truncated and recorded in truncated_names.
        let clipped = select_skills_for_mode(&skills, SkillMode::Build, 180);
        assert_eq!(clipped.active_names, vec!["alpha"]);
        assert_eq!(clipped.truncated_names, vec!["alpha"]);
        assert_eq!(clipped.dropped_count, 2);
        assert!(clipped.prompt_section.chars().count() <= 180);

        // Zero budget drops everything cleanly.
        let zero = select_skills_for_mode(&skills, SkillMode::Build, 0);
        assert_eq!(zero.active_names, Vec::<String>::new());
        assert_eq!(zero.truncated_names, Vec::<String>::new());
        assert_eq!(zero.dropped_count, 3);
        assert_eq!(zero.prompt_section, "");
    }

    #[test]
    fn repo_create_autopilot_skill_parses_within_prompt_budget() {
        let raw = include_str!("../../../.bridge/skills/create-autopilot/SKILL.md");
        let parsed = parse_skill_markdown(raw, Some(".bridge/skills/create-autopilot/SKILL.md"))
            .expect("create-autopilot SKILL.md should parse cleanly");
        assert_eq!(parsed.name, "create-autopilot");
        assert!(parsed.enabled);
        assert_eq!(
            parsed.modes,
            vec![SkillMode::Build, SkillMode::Review, SkillMode::Plan]
        );
        assert!(
            parsed.body.chars().count() <= DEFAULT_SKILLS_PROMPT_CHAR_BUDGET,
            "skill body ({} chars) should fit inside default prompt budget ({})",
            parsed.body.chars().count(),
            DEFAULT_SKILLS_PROMPT_CHAR_BUDGET
        );
    }
}
