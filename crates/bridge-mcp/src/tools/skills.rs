//! MCP handlers for admin-managed project and Hub-global skills (`bridge_skill_*`).
//!
//! Reads are open to anyone who can see the project. Writes follow the REST skill routes (same
//! store validation, same skill-engine notification) but are gated by
//! [`require_owner_config_authority`], because a skill is injected into future agent turns.

use bridge_core::{
    BridgeError, BridgeResult, CreateProjectSkill, HUB_GLOBAL_SKILL_SCOPE,
    MAX_SKILL_MIN_SIMILARITY_BPS, MIN_SKILL_MIN_SIMILARITY_BPS, ProjectSkill,
    SkillActivationConfig, SkillActivationMode, SkillEvals, SkillMode, SkillSource, SkillTriggers,
    UpdateProjectSkill, ValidatedSkillSpec, parse_skill_markdown, render_skill_markdown,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::state::{McpCaller, McpState};
use crate::tools::config_authority::{
    infer_project, owner_config_authority, project_required, require_existing_project,
    require_owner_config_authority, require_readable_project,
};
use crate::tools::{parse_args, require_non_empty};

/// Where a skill write lands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriteScope {
    Project,
    HubGlobal,
}

fn parse_write_scope(raw: Option<&str>) -> BridgeResult<WriteScope> {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None | Some("" | "project") => Ok(WriteScope::Project),
        Some("hub_global" | "global" | "hub") => Ok(WriteScope::HubGlobal),
        Some(other) => Err(BridgeError::InvalidInput(format!(
            "invalid skill scope '{other}' (expected 'project' or 'hub_global')"
        ))),
    }
}

/// Mutation scope for a stored skill: `None` for Hub-global skills, else the owning project.
fn mutation_scope(skill: &ProjectSkill) -> Option<String> {
    (skill.source != SkillSource::HubGlobal && skill.project_slug != HUB_GLOBAL_SKILL_SCOPE)
        .then(|| skill.project_slug.clone())
}

/// Activation settings as an agent may send them: `min_similarity` as a decimal or
/// `min_similarity_bps` as basis points.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillActivationArgs {
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    min_similarity: Option<f64>,
    #[serde(default)]
    min_similarity_bps: Option<u16>,
    #[serde(default)]
    priority: Option<u8>,
    #[serde(default)]
    max_inject_chars: Option<usize>,
}

fn similarity_to_bps(value: f64) -> BridgeResult<u16> {
    let min = f64::from(MIN_SKILL_MIN_SIMILARITY_BPS) / 10_000.0;
    let max = f64::from(MAX_SKILL_MIN_SIMILARITY_BPS) / 10_000.0;
    if !value.is_finite() || value < min || value > max {
        return Err(BridgeError::InvalidInput(format!(
            "skill activation min_similarity must be between {min} and {max}"
        )));
    }
    format!("{:.0}", value * 10_000.0)
        .parse::<u16>()
        .map_err(|err| BridgeError::InvalidInput(format!("invalid min_similarity: {err}")))
}

impl SkillActivationArgs {
    /// Applies these settings over `base` (field-by-field; unset fields keep `base`).
    fn apply(self, base: &SkillActivationConfig) -> BridgeResult<SkillActivationConfig> {
        let mut next = base.clone();
        if let Some(mode) = self.mode.as_deref() {
            next.mode = mode.parse::<SkillActivationMode>()?;
        }
        match (self.min_similarity, self.min_similarity_bps) {
            (Some(_), Some(_)) => {
                return Err(BridgeError::InvalidInput(
                    "provide either 'min_similarity' or 'min_similarity_bps', not both".to_string(),
                ));
            }
            (Some(fraction), None) => next.min_similarity_bps = similarity_to_bps(fraction)?,
            (None, Some(bps)) => next.min_similarity_bps = bps,
            (None, None) => {}
        }
        if let Some(priority) = self.priority {
            next.priority = priority;
        }
        if let Some(max) = self.max_inject_chars {
            next.max_inject_chars = Some(max);
        }
        Ok(next)
    }
}

/// Structured skill fields shared by create and update.
#[derive(Debug, Default)]
struct SkillFields {
    name: Option<String>,
    description: Option<String>,
    modes: Option<Vec<SkillMode>>,
    body: Option<String>,
    activation: Option<SkillActivationArgs>,
    triggers: Option<SkillTriggers>,
    evals: Option<SkillEvals>,
}

impl SkillFields {
    const fn is_empty(&self) -> bool {
        self.name.is_none()
            && self.description.is_none()
            && self.modes.is_none()
            && self.body.is_none()
            && self.activation.is_none()
            && self.triggers.is_none()
            && self.evals.is_none()
    }
}

fn markdown_conflict() -> BridgeError {
    BridgeError::InvalidInput(
        "pass either 'markdown' or structured skill fields (name, description, modes, body, \
         activation, triggers, evals), not both"
            .to_string(),
    )
}

fn parse_markdown_input(raw: &str) -> BridgeResult<ValidatedSkillSpec> {
    if raw.trim().is_empty() {
        return Err(BridgeError::InvalidInput(
            "'markdown' must not be empty".to_string(),
        ));
    }
    parse_skill_markdown(raw, None)
}

// ---------------------------------------------------------------------------
// bridge_skill_list
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillListArgs {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
    #[serde(default)]
    scope: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListScope {
    Project,
    Global,
    All,
}

pub(crate) async fn handle_skill_list(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: SkillListArgs = parse_args(raw)?;
    let requested = match args.scope.as_deref().map(|s| s.trim().to_ascii_lowercase()) {
        None => None,
        Some(s) if s.is_empty() => None,
        Some(s) => Some(match s.as_str() {
            "project" => ListScope::Project,
            "global" | "hub_global" | "hub" => ListScope::Global,
            "all" => ListScope::All,
            other => {
                return Err(BridgeError::InvalidInput(format!(
                    "invalid skill list scope '{other}' (expected 'project', 'global', or 'all')"
                )));
            }
        }),
    };
    let project = infer_project(state, caller, args.project.as_deref()).await?;
    let scope = match (requested, &project) {
        (Some(scope), _) => scope,
        (None, Some(_)) => ListScope::All,
        (None, None) => ListScope::Global,
    };
    let wants_project = matches!(scope, ListScope::Project | ListScope::All);
    if wants_project && project.is_none() {
        return Err(project_required());
    }
    if let Some(slug) = project.as_deref() {
        require_readable_project(state, caller, slug).await?;
    }

    let skills = match project.as_deref() {
        Some(slug) if wants_project => state.store.list_project_skills(Some(slug)).await?,
        _ => Vec::new(),
    };
    let global_skills = if matches!(scope, ListScope::Global | ListScope::All) {
        state.store.list_global_skills().await?
    } else {
        Vec::new()
    };
    Ok(json!({
        "project_slug": project,
        "count": skills.len() + global_skills.len(),
        "skills": skills,
        "global_skills": global_skills,
    }))
}

// ---------------------------------------------------------------------------
// bridge_skill_create
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillCreateArgs {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    markdown: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    modes: Option<Vec<SkillMode>>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    activation: Option<SkillActivationArgs>,
    #[serde(default)]
    triggers: Option<SkillTriggers>,
    #[serde(default)]
    evals: Option<SkillEvals>,
}

impl SkillCreateArgs {
    fn split(
        self,
    ) -> (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<bool>,
        SkillFields,
    ) {
        (
            self.project,
            self.scope,
            self.markdown,
            self.enabled,
            SkillFields {
                name: self.name,
                description: self.description,
                modes: self.modes,
                body: self.body,
                activation: self.activation,
                triggers: self.triggers,
                evals: self.evals,
            },
        )
    }
}

fn build_create_input(
    markdown: Option<&str>,
    fields: SkillFields,
    enabled: Option<bool>,
    project_slug: String,
    created_by: String,
) -> BridgeResult<CreateProjectSkill> {
    if let Some(raw) = markdown {
        if !fields.is_empty() {
            return Err(markdown_conflict());
        }
        let spec = parse_markdown_input(raw)?;
        return Ok(CreateProjectSkill {
            project_slug,
            name: spec.name,
            description: spec.description,
            modes: spec.modes,
            body: spec.body,
            enabled: enabled.unwrap_or(spec.enabled),
            created_by,
            activation: spec.activation,
            triggers: spec.triggers,
            evals: spec.evals,
        });
    }
    let name = require_non_empty("name", fields.name.as_deref().unwrap_or_default())?;
    let body = require_non_empty("body", fields.body.as_deref().unwrap_or_default())?;
    let activation = match fields.activation {
        Some(args) => args.apply(&SkillActivationConfig::default())?,
        None => SkillActivationConfig::default(),
    };
    Ok(CreateProjectSkill {
        project_slug,
        name,
        description: fields.description.unwrap_or_default(),
        modes: fields.modes.unwrap_or_default(),
        body,
        enabled: enabled.unwrap_or(true),
        created_by,
        activation,
        triggers: fields.triggers.unwrap_or_default(),
        evals: fields.evals.unwrap_or_default(),
    })
}

pub(crate) async fn handle_skill_create(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: SkillCreateArgs = parse_args(raw)?;
    let (project, scope, markdown, enabled, fields) = args.split();
    let scope = parse_write_scope(scope.as_deref())?;
    let target = match scope {
        WriteScope::HubGlobal => {
            if project.as_deref().is_some_and(|p| !p.trim().is_empty()) {
                return Err(BridgeError::InvalidInput(
                    "'project' must be omitted when scope is 'hub_global'".to_string(),
                ));
            }
            None
        }
        WriteScope::Project => Some(
            infer_project(state, caller, project.as_deref())
                .await?
                .ok_or_else(project_required)?,
        ),
    };
    require_owner_config_authority(state, caller, target.as_deref()).await?;
    if let Some(slug) = target.as_deref() {
        require_existing_project(state, slug).await?;
    }

    let created_by = require_non_empty("created_by", &caller.agent_id)?;
    let input = build_create_input(
        markdown.as_deref(),
        fields,
        enabled,
        target
            .clone()
            .unwrap_or_else(|| HUB_GLOBAL_SKILL_SCOPE.to_string()),
        created_by,
    )?;
    let skill = match target.as_deref() {
        Some(_) => state.store.create_project_skill(input).await?,
        None => state.store.create_global_skill(input).await?,
    };
    state.hooks.on_skill_mutated(target.as_deref()).await;
    Ok(json!({
        "markdown": render_skill_markdown(&skill),
        "skill": skill,
    }))
}

// ---------------------------------------------------------------------------
// bridge_skill_update / bridge_skill_delete
// ---------------------------------------------------------------------------

/// Validates a stored-skill ID, rejecting read-only repo and external-registry skills.
fn require_db_skill_id(raw: &str) -> BridgeResult<String> {
    let id = require_non_empty("id", raw)?;
    if id == HUB_GLOBAL_SKILL_SCOPE {
        return Err(BridgeError::NotFound(format!("project skill '{id}'")));
    }
    if let Some((prefix, _)) = id.split_once(':') {
        let origin = match prefix.to_ascii_lowercase().as_str() {
            "repo" => "the project's default branch (.bridge/skills/**/SKILL.md)",
            "ext" | "registry" => "a pinned external skill registry",
            _ => "outside the hub database",
        };
        return Err(BridgeError::InvalidInput(format!(
            "skill '{id}' is read-only: it is loaded from {origin}; edit it at its source instead"
        )));
    }
    Ok(id)
}

async fn load_db_skill(state: &McpState, id: &str) -> BridgeResult<ProjectSkill> {
    state
        .store
        .get_project_skill(id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("project skill '{id}'")))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillUpdateArgs {
    id: String,
    #[serde(default)]
    markdown: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    modes: Option<Vec<SkillMode>>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    activation: Option<SkillActivationArgs>,
    #[serde(default)]
    triggers: Option<SkillTriggers>,
    #[serde(default)]
    evals: Option<SkillEvals>,
}

impl SkillUpdateArgs {
    fn split(self) -> (String, Option<String>, Option<bool>, SkillFields) {
        (
            self.id,
            self.markdown,
            self.enabled,
            SkillFields {
                name: self.name,
                description: self.description,
                modes: self.modes,
                body: self.body,
                activation: self.activation,
                triggers: self.triggers,
                evals: self.evals,
            },
        )
    }
}

fn build_update_patch(
    existing: &ProjectSkill,
    markdown: Option<&str>,
    fields: SkillFields,
    enabled: Option<bool>,
) -> BridgeResult<UpdateProjectSkill> {
    if let Some(raw) = markdown {
        if !fields.is_empty() {
            return Err(markdown_conflict());
        }
        let spec = parse_markdown_input(raw)?;
        return Ok(UpdateProjectSkill {
            name: Some(spec.name),
            description: Some(spec.description),
            modes: Some(spec.modes),
            body: Some(spec.body),
            enabled: Some(enabled.unwrap_or(spec.enabled)),
            activation: Some(spec.activation),
            triggers: Some(spec.triggers),
            evals: Some(spec.evals),
        });
    }
    if fields.is_empty() && enabled.is_none() {
        return Err(BridgeError::InvalidInput(
            "nothing to update: pass 'markdown', 'enabled', or at least one skill field"
                .to_string(),
        ));
    }
    let activation = fields
        .activation
        .map(|args| args.apply(&existing.activation))
        .transpose()?;
    Ok(UpdateProjectSkill {
        name: fields.name,
        description: fields.description,
        modes: fields.modes,
        body: fields.body,
        enabled,
        activation,
        triggers: fields.triggers,
        evals: fields.evals,
    })
}

pub(crate) async fn handle_skill_update(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: SkillUpdateArgs = parse_args(raw)?;
    let (raw_id, markdown, enabled, fields) = args.split();
    let id = require_db_skill_id(&raw_id)?;
    let authority = owner_config_authority(state, caller).await?;
    let existing = load_db_skill(state, &id).await?;
    let scope = mutation_scope(&existing);
    authority.ensure_target(scope.as_deref())?;

    let patch = build_update_patch(&existing, markdown.as_deref(), fields, enabled)?;
    let skill = state.store.update_project_skill(&id, patch).await?;
    state.hooks.on_skill_mutated(scope.as_deref()).await;
    Ok(json!({
        "markdown": render_skill_markdown(&skill),
        "skill": skill,
    }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillDeleteArgs {
    id: String,
}

pub(crate) async fn handle_skill_delete(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: SkillDeleteArgs = parse_args(raw)?;
    let id = require_db_skill_id(&args.id)?;
    let authority = owner_config_authority(state, caller).await?;
    let existing = load_db_skill(state, &id).await?;
    let scope = mutation_scope(&existing);
    authority.ensure_target(scope.as_deref())?;

    let stored_scope = state.store.delete_project_skill(&id).await?;
    state.hooks.on_skill_mutated(scope.as_deref()).await;
    Ok(json!({
        "deleted": true,
        "id": id,
        "project_slug": stored_scope,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn similarity_decimal_converts_to_basis_points_within_bounds() {
        assert_eq!(similarity_to_bps(0.62).ok(), Some(6_200));
        assert_eq!(similarity_to_bps(0.25).ok(), Some(2_500));
        assert_eq!(similarity_to_bps(0.95).ok(), Some(9_500));
        assert!(similarity_to_bps(0.2).is_err());
        assert!(similarity_to_bps(0.96).is_err());
        assert!(similarity_to_bps(f64::NAN).is_err());
    }

    #[test]
    fn repo_and_external_skill_ids_are_read_only() {
        assert!(matches!(
            require_db_skill_id("repo:.bridge/skills/x/SKILL.md"),
            Err(BridgeError::InvalidInput(_))
        ));
        assert!(matches!(
            require_db_skill_id("ext:abc:x"),
            Err(BridgeError::InvalidInput(_))
        ));
        assert!(matches!(
            require_db_skill_id(HUB_GLOBAL_SKILL_SCOPE),
            Err(BridgeError::NotFound(_))
        ));
        assert!(matches!(
            require_db_skill_id("  "),
            Err(BridgeError::InvalidInput(_))
        ));
        assert_eq!(
            require_db_skill_id(" 0b5c-uuid ").ok().as_deref(),
            Some("0b5c-uuid")
        );
    }

    #[test]
    fn write_scope_accepts_aliases_and_rejects_unknown() {
        assert_eq!(parse_write_scope(None).ok(), Some(WriteScope::Project));
        assert_eq!(
            parse_write_scope(Some("Global")).ok(),
            Some(WriteScope::HubGlobal)
        );
        assert_eq!(
            parse_write_scope(Some("hub_global")).ok(),
            Some(WriteScope::HubGlobal)
        );
        assert!(parse_write_scope(Some("everywhere")).is_err());
    }
}
