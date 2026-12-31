//! Project skills (`SKILL.md` playbooks) injected into dispatched turns and autopilots.
//!
//! Skills come strictly from trusted sources:
//! 1. `.bridge/skills/**/SKILL.md` on the project's default branch (never from a PR's commit or
//!    working tree), and
//! 2. Admin-managed skills stored in the Hub database (`Settings -> Projects -> Skills`).
//!
//! Each skill declares YAML frontmatter (`name`, `description`, `modes`, optional `enabled`) and a
//! Markdown playbook body. The dispatcher selects enabled skills matching the turn's [`SkillMode`]
//! (`build`, `review`, `plan`, `health_check`) within a strict character budget.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use crate::error::{BridgeError, BridgeResult};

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
}

impl SkillSource {
    /// Canonical `snake_case` identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Repo => "repo",
            Self::Admin => "admin",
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

/// Parses a `SKILL.md` file with YAML frontmatter (`name`, `description`, `modes`, optional
/// `enabled`) and Markdown body.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] on malformed frontmatter, unknown modes, invalid
/// `enabled` flags, or fields failing [`validate_skill_spec`].
pub fn parse_skill_markdown(raw: &str, path: Option<&str>) -> BridgeResult<ValidatedSkillSpec> {
    let normalized = raw.replace("\r\n", "\n");
    let content = normalized.strip_prefix('\u{feff}').unwrap_or(&normalized);

    let mut name: Option<String> = None;
    let mut description = String::new();
    let mut modes: Vec<SkillMode> = Vec::new();
    let mut enabled = true;

    let body_slice: &str = if let Some(after_open) = content
        .strip_prefix("---\n")
        .or_else(|| content.strip_prefix("--- \n"))
    {
        let mut frontmatter_end = None;
        let mut offset = 0_usize;
        for line in after_open.split_inclusive('\n') {
            let trimmed_line = line.trim();
            if trimmed_line == "---" || trimmed_line == "..." {
                frontmatter_end = Some((offset, offset + line.len()));
                break;
            }
            offset += line.len();
        }
        let Some((fm_end, body_start)) = frontmatter_end else {
            return Err(BridgeError::InvalidInput(
                "unterminated YAML frontmatter (missing closing '---')".to_string(),
            ));
        };
        let frontmatter = &after_open[..fm_end];
        let mut in_modes_list = false;
        for raw_line in frontmatter.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if in_modes_list {
                if let Some(item) = line.strip_prefix('-') {
                    parse_mode_tokens(item, &mut modes)?;
                    continue;
                }
                in_modes_list = false;
            }
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let key = key.trim().to_ascii_lowercase();
            let val = value.trim();
            match key.as_str() {
                "name" => {
                    let parsed = unquote_yaml_scalar(val).trim();
                    if !parsed.is_empty() {
                        name = Some(parsed.to_string());
                    }
                }
                "description" => {
                    description = unquote_yaml_scalar(val).trim().to_string();
                }
                "modes" | "mode" => {
                    if val.is_empty() {
                        in_modes_list = true;
                    } else {
                        parse_mode_tokens(val, &mut modes)?;
                    }
                }
                "enabled" => match unquote_yaml_scalar(val).to_ascii_lowercase().as_str() {
                    "true" | "yes" | "1" => enabled = true,
                    "false" | "no" | "0" => enabled = false,
                    other => {
                        return Err(BridgeError::InvalidInput(format!(
                            "invalid skill enabled value '{other}'"
                        )));
                    }
                },
                _ => {}
            }
        }
        &after_open[body_start..]
    } else {
        content
    };

    let resolved_name = name
        .or_else(|| path.and_then(derive_name_from_path))
        .unwrap_or_default();

    validate_skill_spec(&resolved_name, &description, &modes, body_slice, enabled)
}

fn render_skill_block(skill: &ProjectSkill) -> String {
    let mut out = String::new();
    let source_label = match (&skill.source, &skill.path) {
        (SkillSource::Repo, Some(p)) => format!("repo: {p}"),
        (SkillSource::Repo, None) => "repo".to_string(),
        (SkillSource::Admin, _) => "admin".to_string(),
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

/// Selects enabled skills matching `mode`, deduplicating by lowercase name (`Admin` overrides
/// `Repo`), and renders a `[PROJECT SKILLS]` prompt block strictly within `char_budget` Unicode
/// scalar values.
#[must_use]
pub fn select_skills_for_mode(
    skills: &[ProjectSkill],
    mode: SkillMode,
    char_budget: usize,
) -> SelectedSkills {
    let budget = char_budget.min(MAX_SKILLS_PROMPT_CHAR_BUDGET);

    // Deduplicate by lowercase skill name; admin-defined skills take precedence over repo skills
    // so admins can override or disable a repo skill cleanly from Settings.
    let mut by_name: BTreeMap<String, &ProjectSkill> = BTreeMap::new();
    for skill in skills {
        let key = skill.name.trim().to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        match by_name.get(&key) {
            Some(existing)
                if existing.source == SkillSource::Admin && skill.source == SkillSource::Repo => {}
            _ => {
                by_name.insert(key, skill);
            }
        }
    }

    let mut matching: Vec<&ProjectSkill> = by_name
        .into_values()
        .filter(|s| s.enabled && (s.modes.is_empty() || s.modes.contains(&mode)))
        .collect();

    // Prioritize admin-curated skills first, then alphabetical by lowercase name.
    matching.sort_by(|a, b| {
        let rank = |s: &ProjectSkill| match s.source {
            SkillSource::Admin => 0_u8,
            SkillSource::Repo => 1_u8,
        };
        rank(a)
            .cmp(&rank(b))
            .then_with(|| {
                a.name
                    .trim()
                    .to_ascii_lowercase()
                    .cmp(&b.name.trim().to_ascii_lowercase())
            })
            .then_with(|| a.id.cmp(&b.id))
    });

    if matching.is_empty() || budget == 0 {
        return SelectedSkills {
            mode,
            active_names: Vec::new(),
            truncated_names: Vec::new(),
            dropped_count: matching.len(),
            prompt_section: String::new(),
        };
    }

    let header = format!(
        "[PROJECT SKILLS (mode: {})]\nFollow these project-specific playbooks for this turn:\n\n",
        mode.as_str()
    );
    let header_chars = header.chars().count();
    if header_chars >= budget {
        return SelectedSkills {
            mode,
            active_names: Vec::new(),
            truncated_names: Vec::new(),
            dropped_count: matching.len(),
            prompt_section: String::new(),
        };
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

    SelectedSkills {
        mode,
        active_names,
        truncated_names,
        dropped_count,
        prompt_section,
    }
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
        }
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
