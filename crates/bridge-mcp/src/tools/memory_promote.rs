//! MCP handler for `bridge_skill_promote_from_playbook` (promoting a playbook memory into a
//! `bridge-skill/v2` `SKILL.md` scaffold or admin-managed triggered project skill).

use bridge_core::{
    BridgeError, BridgeResult, MAX_MEMORY_LINKS, MemberRole, MemoryConfidence, MemoryLink,
    MemoryLinkRel, MemoryRecallMode, MemorySource, ProjectMemory, ProjectSkill, PromotedSkillDraft,
    SkillEvalCase, SkillMode, UpdateProjectMemory, build_skill_from_playbook,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::state::{McpCaller, McpState};
use crate::tools::memory_helpers::{
    MemoryWriteContext, can_mutate_hub_memory, clean_opt, find_effective_memory_in_project,
    is_memory_author, resolve_project, resolve_write_context, union_links,
};
use crate::tools::parse_args;

const PROMOTED_SKILL_PATH_META_KEY: &str = "promoted_skill_path";
const PROMOTED_SKILL_ID_META_KEY: &str = "promoted_skill_id";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PromoteSkillFromPlaybookArgs {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
    #[serde(default, alias = "id")]
    memory_id: Option<String>,
    #[serde(default)]
    slug: Option<String>,
    #[serde(default)]
    skill_name: Option<String>,
    #[serde(default)]
    modes: Option<Vec<SkillMode>>,
    #[serde(default)]
    extra_must_not_fire: Vec<String>,
    #[serde(default)]
    create_admin_skill: bool,
}

fn validate_source_memory_access(
    project_slug: &str,
    memory: &ProjectMemory,
    caller: &McpCaller,
    ctx: MemoryWriteContext,
    target_label: &str,
) -> BridgeResult<()> {
    if memory.project_slug != project_slug {
        return Err(BridgeError::NotFound(format!(
            "project memory '{target_label}'"
        )));
    }
    if !ctx.is_hub_admin {
        if !memory.scope.matches(Some(&caller.agent_id), None) {
            return Err(BridgeError::Forbidden);
        }
        if memory.recall == MemoryRecallMode::Hidden && !is_memory_author(memory, caller) {
            return Err(BridgeError::Forbidden);
        }
    }
    if memory.confidence == MemoryConfidence::NeedsReview {
        return Err(BridgeError::InvalidInput(
            "cannot promote a memory awaiting review (confidence='needs_review'); approve or confirm it first"
                .to_string(),
        ));
    }
    Ok(())
}

async fn create_promoted_admin_skill(
    state: &McpState,
    caller: &McpCaller,
    project_slug: &str,
    draft: &PromotedSkillDraft,
) -> BridgeResult<ProjectSkill> {
    let mut create_input = draft.create_input.clone();
    create_input.project_slug = project_slug.to_string();
    let actor = caller.agent_id.trim();
    if !actor.is_empty() {
        create_input.created_by = actor.to_string();
    }
    match state.store.create_project_skill(create_input).await {
        Ok(skill) => {
            state.hooks.on_skill_mutated(Some(project_slug)).await;
            Ok(skill)
        }
        Err(BridgeError::Conflict(msg)) => Err(BridgeError::Conflict(format!(
            "{msg}; pass 'skill_name' to promote under a distinct name"
        ))),
        Err(err) => Err(err),
    }
}

async fn annotate_promoted_memory(
    state: &McpState,
    project_slug: &str,
    memory: &ProjectMemory,
    suggested_repo_path: &str,
    created_skill: Option<&ProjectSkill>,
) -> BridgeResult<ProjectMemory> {
    let mut next_meta = memory.meta.clone();
    next_meta.insert(
        PROMOTED_SKILL_PATH_META_KEY.to_string(),
        Value::String(suggested_repo_path.to_string()),
    );
    if let Some(skill) = created_skill {
        next_meta.insert(
            PROMOTED_SKILL_ID_META_KEY.to_string(),
            Value::String(skill.id.clone()),
        );
    }

    let evidence_link = MemoryLink {
        rel: MemoryLinkRel::Evidence,
        target: suggested_repo_path.to_string(),
    };
    let merged_links = union_links(&memory.links, &[evidence_link]);
    let links_patch = (merged_links.len() <= MAX_MEMORY_LINKS).then_some(merged_links);

    let updated = state
        .store
        .update_memory(
            &memory.id,
            UpdateProjectMemory {
                links: links_patch,
                meta: Some(next_meta),
                ..Default::default()
            },
        )
        .await?;
    state
        .hooks
        .on_memory_mutated(project_slug, &updated.id, false)
        .await;
    Ok(updated)
}

pub(crate) async fn handle_skill_promote_from_playbook(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: PromoteSkillFromPlaybookArgs = parse_args(raw)?;
    let project_slug =
        resolve_project(state, caller, args.project, MemberRole::Contributor).await?;
    let ctx = resolve_write_context(state, caller, &project_slug).await?;

    if args.create_admin_skill && !ctx.is_hub_admin {
        return Err(BridgeError::Forbidden);
    }

    let memory_id = clean_opt(args.memory_id.as_deref());
    let slug = clean_opt(args.slug.as_deref());
    if memory_id.is_none() && slug.is_none() {
        return Err(BridgeError::InvalidInput(
            "provide either 'memory_id' or 'slug'".to_string(),
        ));
    }

    let target_label = memory_id
        .as_deref()
        .or(slug.as_deref())
        .unwrap_or("unknown");
    let memory = find_effective_memory_in_project(
        state,
        &project_slug,
        memory_id.as_deref(),
        slug.as_deref(),
    )
    .await?
    .ok_or_else(|| BridgeError::NotFound(format!("project memory '{target_label}'")))?;

    validate_source_memory_access(&project_slug, &memory, caller, ctx, target_label)?;

    let skill_name = clean_opt(args.skill_name.as_deref());
    let modes = args.modes.filter(|m| !m.is_empty());
    let extra_cases: Vec<SkillEvalCase> = args
        .extra_must_not_fire
        .iter()
        .map(|q| q.trim())
        .filter(|q| !q.is_empty())
        .map(|q| SkillEvalCase {
            query: q.to_string(),
            touched_paths: Vec::new(),
            mode: None,
        })
        .collect();

    let draft = build_skill_from_playbook(&memory, skill_name.as_deref(), modes, &extra_cases)?;

    let created_skill = if args.create_admin_skill {
        Some(create_promoted_admin_skill(state, caller, &project_slug, &draft).await?)
    } else {
        None
    };

    let settings = state.store.get_memory_settings(&project_slug).await?;
    let can_annotate = memory.source != MemorySource::Repo
        && (args.create_admin_skill
            || can_mutate_hub_memory(&memory, caller, ctx, settings.require_pin_approval));

    let final_memory = if can_annotate {
        annotate_promoted_memory(
            state,
            &project_slug,
            &memory,
            &draft.suggested_repo_path,
            created_skill.as_ref(),
        )
        .await?
    } else {
        memory
    };

    let mode = if args.create_admin_skill {
        "create_admin_skill"
    } else {
        "scaffold"
    };

    Ok(json!({
        "mode": mode,
        "markdown": draft.markdown,
        "suggested_repo_path": draft.suggested_repo_path,
        "eval_count": draft.eval_count,
        "skill": created_skill,
        "memory": final_memory,
    }))
}
