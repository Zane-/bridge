//! MCP tool handlers for the Bridge Project Memory System.

use std::collections::BTreeMap;

use bridge_core::{
    BridgeError, BridgeResult, CreateProjectMemory, DEFAULT_MEMORY_KIND, DEFAULT_MEMORY_PRIORITY,
    MemberRole, MemoryConfidence, MemoryFilter, MemoryLink, MemoryRecallHit, MemoryRecallMode,
    MemoryScope, MemorySource, PermissionProfile, ProjectMemory, SkillMode, UpdateProjectMemory,
    ValidatedMemorySpec, render_memory_markdown, slugify_memory_title, validate_memory_spec,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::state::{McpCaller, McpState};
use crate::tools::memory_helpers::{
    MemoryWriteContext, REQUESTED_RECALL_META_KEY, SupersedesCheck, apply_pin_governance,
    can_mutate_hub_memory, check_supersedes_links, clean_opt, ensure_supersedes_link,
    find_effective_memory_in_project, find_hub_memory_in_project, find_similar_memories,
    handle_repo_memory_override, is_hub_owner_admin, list_effective_or_store,
    memory_matches_facets, notify_memory_mutations, resolve_auto_unique_slug, resolve_project,
    resolve_write_context, union_links, union_strings,
};
pub(crate) use crate::tools::memory_schemas::memory_tool_definitions;
use crate::tools::{parse_args, require_non_empty};

const DEFAULT_SEARCH_LIMIT: usize = 8;
pub(super) const MAX_SEARCH_LIMIT: usize = 25;
const STAGED_PIN_NOTE: &str =
    "Staged as hidden (needs_review) for admin approval in Project Settings -> Memory.";
const DUPLICATE_HINT: &str = "Pass merge=true to update/merge, supersedes_id=<id> to replace, or create with a distinct focus.";
const REPO_CONTENT_EDIT_ERR: &str = "cannot edit content of a repository-managed memory; edit the file under .bridge/memory/ on the default branch instead";
const REPO_HARD_DELETE_ERR: &str = "cannot hard-delete a repository-managed memory; remove the file under .bridge/memory/ in git or soft-hide with hard_delete=false";

// ---------------------------------------------------------------------------
// 1. bridge_memory_remember
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RememberMemoryArgs {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
    title: String,
    body: String,
    #[serde(default, alias = "recall")]
    recall_mode: Option<MemoryRecallMode>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    concepts: Vec<String>,
    #[serde(default)]
    triggers: Vec<String>,
    #[serde(default)]
    scope_agents: Vec<String>,
    #[serde(default)]
    scope_modes: Vec<SkillMode>,
    #[serde(default)]
    priority: Option<u8>,
    #[serde(default)]
    slug: Option<String>,
    #[serde(default)]
    links: Vec<MemoryLink>,
    #[serde(default)]
    supersedes_id: Option<String>,
    #[serde(default)]
    merge: bool,
    #[serde(default, alias = "merge_target_id")]
    target_id: Option<String>,
    #[serde(default)]
    meta: BTreeMap<String, Value>,
}

struct MergeTargetParams<'a> {
    project_slug: &'a str,
    caller: &'a McpCaller,
    target: ProjectMemory,
    args: RememberMemoryArgs,
    links: Vec<MemoryLink>,
    ctx: MemoryWriteContext,
    require_pin_approval: bool,
}

async fn execute_merge_remember(
    state: &McpState,
    params: MergeTargetParams<'_>,
) -> BridgeResult<Value> {
    let MergeTargetParams {
        project_slug,
        caller,
        target,
        args,
        links,
        ctx,
        require_pin_approval,
    } = params;

    if target.source == MemorySource::Repo {
        return Err(BridgeError::InvalidInput(REPO_CONTENT_EDIT_ERR.to_string()));
    }
    if target.project_slug != project_slug {
        return Err(BridgeError::NotFound(format!(
            "project memory '{}'",
            target.id
        )));
    }
    if !can_mutate_hub_memory(&target, caller, ctx, require_pin_approval) {
        return Err(BridgeError::Forbidden);
    }

    let requested_recall = args.recall_mode.unwrap_or(target.recall);
    let mut merged_meta = target.meta.clone();
    merged_meta.extend(args.meta);
    let (effective_recall, effective_confidence, staged, final_meta) =
        apply_pin_governance(requested_recall, ctx, require_pin_approval, merged_meta)?;

    let merged_links = union_links(&target.links, &links);
    let demoted_ids = if effective_recall == MemoryRecallMode::Hidden {
        Vec::new()
    } else {
        check_supersedes_links(
            state,
            &SupersedesCheck {
                project_slug,
                links: &merged_links,
                caller,
                ctx,
                require_pin_approval,
                source_id: Some(&target.id),
            },
        )
        .await?
    };

    let merged_scope = MemoryScope {
        agents: if args.scope_agents.is_empty() {
            target.scope.agents.clone()
        } else {
            args.scope_agents
        },
        modes: if args.scope_modes.is_empty() {
            target.scope.modes.clone()
        } else {
            args.scope_modes
        },
    };

    let patch = UpdateProjectMemory {
        slug: clean_opt(args.slug.as_deref()),
        title: Some(args.title),
        body: Some(args.body),
        recall: Some(effective_recall),
        kind: clean_opt(args.kind.as_deref()),
        concepts: Some(union_strings(&target.concepts, &args.concepts)),
        triggers: Some(union_strings(&target.triggers, &args.triggers)),
        scope: Some(merged_scope),
        priority: args.priority,
        confidence: Some(effective_confidence),
        links: Some(merged_links),
        meta: Some(final_meta),
        ..Default::default()
    };

    let updated = state.store.update_memory(&target.id, patch).await?;
    notify_memory_mutations(state, project_slug, &updated.id, &demoted_ids).await;

    if staged {
        Ok(json!({
            "status": "staged_for_pin_approval",
            "merged_into": target.id,
            "memory": updated,
            "note": STAGED_PIN_NOTE,
        }))
    } else {
        Ok(json!({
            "status": "merged",
            "merged_into": target.id,
            "memory": updated,
        }))
    }
}

struct CreateRememberParams<'a> {
    project_slug: &'a str,
    caller_agent_id: &'a str,
    args: RememberMemoryArgs,
    spec: ValidatedMemorySpec,
    kind: String,
    priority: u8,
    scope: MemoryScope,
    links: Vec<MemoryLink>,
    ctx: MemoryWriteContext,
    require_pin_approval: bool,
    demoted_ids: Vec<String>,
}

async fn execute_create_remember(
    state: &McpState,
    params: CreateRememberParams<'_>,
) -> BridgeResult<Value> {
    let CreateRememberParams {
        project_slug,
        caller_agent_id,
        args,
        spec,
        kind,
        priority,
        scope,
        links,
        ctx,
        require_pin_approval,
        demoted_ids,
    } = params;

    let requested_recall = args.recall_mode.unwrap_or(MemoryRecallMode::Ambient);
    let (effective_recall, effective_confidence, staged, final_meta) =
        apply_pin_governance(requested_recall, ctx, require_pin_approval, args.meta)?;

    let slug = if let Some(explicit) = clean_opt(args.slug.as_deref()) {
        Some(explicit)
    } else {
        let base = slugify_memory_title(&spec.title);
        Some(resolve_auto_unique_slug(state, project_slug, &base).await?)
    };

    let input = CreateProjectMemory {
        project_slug: project_slug.to_string(),
        slug,
        title: args.title,
        body: args.body,
        recall: effective_recall,
        kind,
        concepts: args.concepts,
        triggers: args.triggers,
        scope,
        priority,
        source: ctx.source,
        repo_path: None,
        author_id: caller_agent_id.to_string(),
        confidence: effective_confidence,
        links,
        meta: final_meta,
    };

    let saved = state.store.create_memory(input).await?;
    let active_demotions = if effective_recall == MemoryRecallMode::Hidden {
        &[]
    } else {
        demoted_ids.as_slice()
    };
    notify_memory_mutations(state, project_slug, &saved.id, active_demotions).await;

    if staged {
        Ok(json!({
            "status": "staged_for_pin_approval",
            "memory": saved,
            "note": STAGED_PIN_NOTE,
        }))
    } else {
        Ok(json!({
            "status": "created",
            "memory": saved,
        }))
    }
}

enum DedupOutcome {
    ProceedCreate,
    DuplicateDetected(Vec<MemoryRecallHit>),
    MergeInto(Box<ProjectMemory>),
}

struct DedupCheckParams<'a> {
    project_slug: &'a str,
    caller: &'a McpCaller,
    ctx: MemoryWriteContext,
    require_pin_approval: bool,
    spec: &'a ValidatedMemorySpec,
    merge: bool,
    explicit_target_id: Option<&'a str>,
    has_supersedes: bool,
}

async fn resolve_merge_or_duplicate(
    state: &McpState,
    params: &DedupCheckParams<'_>,
) -> BridgeResult<DedupOutcome> {
    if params.merge
        && let Some(tid) = params.explicit_target_id
    {
        let target =
            find_effective_memory_in_project(state, params.project_slug, Some(tid), Some(tid))
                .await?
                .ok_or_else(|| {
                    BridgeError::NotFound(format!(
                        "merge target memory '{tid}' in project '{}'",
                        params.project_slug
                    ))
                })?;
        return Ok(DedupOutcome::MergeInto(Box::new(target)));
    }

    if !params.merge && params.has_supersedes {
        return Ok(DedupOutcome::ProceedCreate);
    }

    let mut similar = find_similar_memories(
        state,
        params.project_slug,
        &params.spec.slug,
        &params.spec.title,
        &params.spec.body,
        &params.spec.concepts,
        None,
    )
    .await?;
    if !params.ctx.is_hub_admin {
        similar.retain(|hit| {
            hit.memory
                .scope
                .matches(Some(&params.caller.agent_id), None)
        });
    }

    if !params.merge && !similar.is_empty() {
        return Ok(DedupOutcome::DuplicateDetected(similar));
    }

    if params.merge
        && let Some(top) = similar.into_iter().find(|hit| {
            can_mutate_hub_memory(
                &hit.memory,
                params.caller,
                params.ctx,
                params.require_pin_approval,
            )
        })
    {
        return Ok(DedupOutcome::MergeInto(Box::new(top.memory)));
    }

    Ok(DedupOutcome::ProceedCreate)
}

async fn resolve_supersedes_link(
    state: &McpState,
    project_slug: &str,
    supersedes_ref: Option<&str>,
    links: &mut Vec<MemoryLink>,
) -> BridgeResult<()> {
    if let Some(sup_ref) = supersedes_ref {
        let superseded = find_hub_memory_in_project(state, project_slug, sup_ref)
            .await?
            .ok_or_else(|| {
                BridgeError::NotFound(format!(
                    "superseded memory '{sup_ref}' in project '{project_slug}'"
                ))
            })?;
        ensure_supersedes_link(links, &superseded.id);
    }
    Ok(())
}

pub(crate) async fn handle_memory_remember(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: RememberMemoryArgs = parse_args(raw)?;
    let project_slug =
        resolve_project(state, caller, args.project.clone(), MemberRole::Contributor).await?;
    let ctx = resolve_write_context(state, caller, &project_slug).await?;

    let explicit_target_id = clean_opt(args.target_id.as_deref());
    if explicit_target_id.is_some() && !args.merge {
        return Err(BridgeError::InvalidInput(
            "'target_id' may only be provided when 'merge' is true".to_string(),
        ));
    }

    let kind = clean_opt(args.kind.as_deref()).unwrap_or_else(|| DEFAULT_MEMORY_KIND.to_string());
    let priority = args.priority.unwrap_or(DEFAULT_MEMORY_PRIORITY);
    let scope = MemoryScope {
        agents: args.scope_agents.clone(),
        modes: args.scope_modes.clone(),
    };
    let mut links = args.links.clone();
    let supersedes_ref = clean_opt(args.supersedes_id.as_deref());
    resolve_supersedes_link(state, &project_slug, supersedes_ref.as_deref(), &mut links).await?;

    let spec = validate_memory_spec(
        clean_opt(args.slug.as_deref()).as_deref(),
        &args.title,
        &args.body,
        &kind,
        &args.concepts,
        &args.triggers,
        &scope,
        priority,
        &links,
        &args.meta,
    )?;

    let settings = state.store.get_memory_settings(&project_slug).await?;
    let require_pin_approval = settings.require_pin_approval;
    let demoted_ids = check_supersedes_links(
        state,
        &SupersedesCheck {
            project_slug: &project_slug,
            links: &spec.links,
            caller,
            ctx,
            require_pin_approval,
            source_id: None,
        },
    )
    .await?;

    let dedup = DedupCheckParams {
        project_slug: &project_slug,
        caller,
        ctx,
        require_pin_approval,
        spec: &spec,
        merge: args.merge,
        explicit_target_id: explicit_target_id.as_deref(),
        has_supersedes: supersedes_ref.is_some(),
    };
    match resolve_merge_or_duplicate(state, &dedup).await? {
        DedupOutcome::DuplicateDetected(similar) => Ok(json!({
            "status": "duplicate_detected",
            "similar_existing": similar,
            "hint": DUPLICATE_HINT,
        })),
        DedupOutcome::MergeInto(target) => {
            let params = MergeTargetParams {
                project_slug: &project_slug,
                caller,
                target: *target,
                args,
                links,
                ctx,
                require_pin_approval,
            };
            execute_merge_remember(state, params).await
        }
        DedupOutcome::ProceedCreate => {
            let params = CreateRememberParams {
                project_slug: &project_slug,
                caller_agent_id: &caller.agent_id,
                args,
                spec,
                kind,
                priority,
                scope,
                links,
                ctx,
                require_pin_approval,
                demoted_ids,
            };
            execute_create_remember(state, params).await
        }
    }
}

// ---------------------------------------------------------------------------
// 2. bridge_memory_search
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchMemoryArgs {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
    #[serde(default)]
    query: String,
    #[serde(default)]
    concepts: Vec<String>,
    #[serde(default)]
    kinds: Vec<String>,
    #[serde(default)]
    recall_modes: Vec<MemoryRecallMode>,
    #[serde(default)]
    include_hidden: bool,
    #[serde(default)]
    compact: bool,
    #[serde(default)]
    mode: Option<SkillMode>,
    #[serde(default)]
    limit: Option<usize>,
}

struct SearchQuerySpec<'a> {
    project_slug: &'a str,
    query: &'a str,
    concepts: &'a [String],
    kinds: &'a [String],
    recall_modes: &'a [MemoryRecallMode],
    agent_scope: Option<&'a str>,
    mode: Option<SkillMode>,
    limit: usize,
}

async fn execute_memory_search(
    state: &McpState,
    spec: &SearchQuerySpec<'_>,
) -> BridgeResult<(Vec<MemoryRecallHit>, &'static str)> {
    if let Some(mut hook_hits) = state
        .hooks
        .search_project_memories(
            spec.project_slug,
            spec.query,
            spec.concepts,
            spec.kinds,
            spec.recall_modes,
            spec.agent_scope,
            spec.mode,
            spec.limit,
            None,
        )
        .await?
    {
        hook_hits.retain(|hit| {
            hit.memory.project_slug == spec.project_slug
                && spec.recall_modes.contains(&hit.memory.recall)
                && hit.memory.scope.matches(spec.agent_scope, spec.mode)
                && memory_matches_facets(&hit.memory, spec.concepts, spec.kinds)
        });
        hook_hits.truncate(spec.limit);
        return Ok((hook_hits, "hybrid"));
    }

    if !spec.query.is_empty() {
        let candidate_limit = spec.limit.saturating_mul(4).clamp(25, 100);
        let fts_rows = state
            .store
            .search_memories_fts(
                spec.project_slug,
                spec.query,
                spec.recall_modes,
                spec.agent_scope,
                spec.mode,
                candidate_limit,
            )
            .await?;
        let out = fts_rows
            .into_iter()
            .filter(|(mem, _)| {
                mem.project_slug == spec.project_slug
                    && spec.recall_modes.contains(&mem.recall)
                    && mem.scope.matches(spec.agent_scope, spec.mode)
                    && memory_matches_facets(mem, spec.concepts, spec.kinds)
            })
            .take(spec.limit)
            .map(|(memory, score)| MemoryRecallHit {
                memory,
                score,
                vector_score: None,
                lexical_score: Some(score),
                trigger_boost: 0.0,
                reason: format!("fts5 bm25={score:.2}"),
            })
            .collect();
        return Ok((out, "lexical_fallback"));
    }

    let filter = MemoryFilter {
        project_slug: Some(spec.project_slug.to_string()),
        recall_modes: spec.recall_modes.to_vec(),
        exclude_hidden: !spec.recall_modes.contains(&MemoryRecallMode::Hidden),
        agent_id: spec.agent_scope.map(str::to_string),
        mode: spec.mode,
        ..Default::default()
    };
    let memories = list_effective_or_store(state, spec.project_slug, &filter).await?;
    let out = memories
        .into_iter()
        .filter(|mem| {
            mem.project_slug == spec.project_slug
                && spec.recall_modes.contains(&mem.recall)
                && mem.scope.matches(spec.agent_scope, spec.mode)
                && memory_matches_facets(mem, spec.concepts, spec.kinds)
        })
        .take(spec.limit)
        .map(|memory| MemoryRecallHit {
            memory,
            score: 1.0,
            vector_score: None,
            lexical_score: None,
            trigger_boost: 0.0,
            reason: "filter match".to_string(),
        })
        .collect();
    Ok((out, "lexical_fallback"))
}

fn serialize_search_hits(hits: Vec<MemoryRecallHit>, compact: bool) -> BridgeResult<Vec<Value>> {
    if compact {
        return Ok(hits
            .iter()
            .map(|hit| {
                json!({
                    "id": hit.memory.id,
                    "slug": hit.memory.slug,
                    "title": hit.memory.title,
                    "kind": hit.memory.kind,
                    "recall": hit.memory.recall,
                    "recall_mode": hit.memory.recall,
                    "concepts": hit.memory.concepts,
                    "priority": hit.memory.priority,
                    "source": hit.memory.source,
                    "confidence": hit.memory.confidence,
                    "scope": hit.memory.scope,
                    "score": hit.score,
                    "reason": hit.reason,
                })
            })
            .collect());
    }
    hits.into_iter()
        .map(|hit| serde_json::to_value(hit).map_err(|err| BridgeError::Storage(err.to_string())))
        .collect()
}

pub(crate) async fn handle_memory_search(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: SearchMemoryArgs = parse_args(raw)?;
    let project_slug = resolve_project(state, caller, args.project, MemberRole::Viewer).await?;
    let is_admin = is_hub_owner_admin(caller);

    if (args.include_hidden || args.recall_modes.contains(&MemoryRecallMode::Hidden)) && !is_admin {
        return Err(BridgeError::Forbidden);
    }

    let mut recall_modes = if args.recall_modes.is_empty() {
        vec![
            MemoryRecallMode::Pinned,
            MemoryRecallMode::Ambient,
            MemoryRecallMode::Indexed,
        ]
    } else {
        args.recall_modes
    };
    if args.include_hidden && is_admin && !recall_modes.contains(&MemoryRecallMode::Hidden) {
        recall_modes.push(MemoryRecallMode::Hidden);
    }

    let concepts: Vec<String> = args
        .concepts
        .into_iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let kinds: Vec<String> = args
        .kinds
        .into_iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    let spec = SearchQuerySpec {
        project_slug: &project_slug,
        query: args.query.trim(),
        concepts: &concepts,
        kinds: &kinds,
        recall_modes: &recall_modes,
        agent_scope: (!is_admin).then_some(caller.agent_id.as_str()),
        mode: args.mode,
        limit: args
            .limit
            .unwrap_or(DEFAULT_SEARCH_LIMIT)
            .clamp(1, MAX_SEARCH_LIMIT),
    };
    let (hits, retrieval_mode) = execute_memory_search(state, &spec).await?;
    let serialized_hits = serialize_search_hits(hits, args.compact)?;

    Ok(json!({
        "project_slug": project_slug,
        "retrieval_mode": retrieval_mode,
        "count": serialized_hits.len(),
        "hits": serialized_hits,
    }))
}

// ---------------------------------------------------------------------------
// 3. bridge_memory_get
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct GetMemoryArgs {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
    #[serde(default, alias = "memory_id")]
    id: Option<String>,
    #[serde(default)]
    slug: Option<String>,
    #[serde(default)]
    format: Option<String>,
}

pub(crate) async fn handle_memory_get(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: GetMemoryArgs = parse_args(raw)?;
    let project_slug = resolve_project(state, caller, args.project, MemberRole::Viewer).await?;
    let id = clean_opt(args.id.as_deref());
    let slug = clean_opt(args.slug.as_deref());
    if id.is_none() && slug.is_none() {
        return Err(BridgeError::InvalidInput(
            "provide either 'id' or 'slug'".to_string(),
        ));
    }

    let format = clean_opt(args.format.as_deref())
        .map_or_else(|| "json".to_string(), |f| f.to_ascii_lowercase());
    if !matches!(format.as_str(), "json" | "markdown") {
        return Err(BridgeError::InvalidInput(format!(
            "invalid format '{format}' (expected 'json' or 'markdown')"
        )));
    }

    let memory =
        find_effective_memory_in_project(state, &project_slug, id.as_deref(), slug.as_deref())
            .await?
            .ok_or_else(|| {
                let target = id.as_deref().or(slug.as_deref()).unwrap_or("unknown");
                BridgeError::NotFound(format!("project memory '{target}'"))
            })?;

    if memory.project_slug != project_slug {
        return Err(BridgeError::NotFound("project memory".to_string()));
    }

    if !is_hub_owner_admin(caller) {
        if !memory.scope.matches(Some(&caller.agent_id), None) {
            return Err(BridgeError::Forbidden);
        }
        if memory.recall == MemoryRecallMode::Hidden {
            let can_write_session = caller.role.can_write()
                && caller.call.is_none()
                && (!caller.dispatched
                    || caller.dispatched_profile == Some(PermissionProfile::WorktreeEdit));
            let is_own_memory = memory
                .author_id
                .trim()
                .eq_ignore_ascii_case(caller.agent_id.trim());
            let is_viewer_member = caller
                .member
                .as_ref()
                .is_some_and(|m| !m.reach(MemberRole::Contributor).includes(&project_slug));
            if !can_write_session || is_viewer_member || !is_own_memory {
                return Err(BridgeError::Forbidden);
            }
        }
    }

    if format == "markdown" {
        let markdown = render_memory_markdown(&memory);
        Ok(json!({
            "project_slug": memory.project_slug,
            "id": memory.id,
            "slug": memory.slug,
            "format": "markdown",
            "markdown": markdown,
        }))
    } else {
        Ok(json!({
            "format": "json",
            "memory": memory,
        }))
    }
}

// ---------------------------------------------------------------------------
// 4. bridge_memory_index
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct IndexMemoryArgs {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default, alias = "recall")]
    recall_mode: Option<MemoryRecallMode>,
    #[serde(default)]
    include_hidden: bool,
}

pub(crate) async fn handle_memory_index(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: IndexMemoryArgs = parse_args(raw)?;
    let project_slug = resolve_project(state, caller, args.project, MemberRole::Viewer).await?;
    let is_admin = is_hub_owner_admin(caller);

    if (args.include_hidden || args.recall_mode == Some(MemoryRecallMode::Hidden)) && !is_admin {
        return Err(BridgeError::Forbidden);
    }

    let kind_filter = clean_opt(args.kind.as_deref()).map(|k| k.to_ascii_lowercase());
    let exclude_hidden = !args.include_hidden && args.recall_mode != Some(MemoryRecallMode::Hidden);
    let agent_scope = (!is_admin).then(|| caller.agent_id.clone());

    let filter = MemoryFilter {
        project_slug: Some(project_slug.clone()),
        recall: args.recall_mode,
        exclude_hidden,
        kind: kind_filter.clone(),
        agent_id: agent_scope.clone(),
        ..Default::default()
    };

    let mut memories = list_effective_or_store(state, &project_slug, &filter).await?;
    memories.retain(|mem| {
        mem.project_slug == project_slug
            && (!exclude_hidden || mem.recall != MemoryRecallMode::Hidden)
            && args.recall_mode.is_none_or(|r| mem.recall == r)
            && kind_filter
                .as_deref()
                .is_none_or(|k| mem.kind.eq_ignore_ascii_case(k))
            && mem.scope.matches(agent_scope.as_deref(), None)
    });

    let mut concept_counts: BTreeMap<String, usize> = BTreeMap::new();
    for mem in &memories {
        for concept in &mem.concepts {
            *concept_counts.entry(concept.clone()).or_insert(0) += 1;
        }
    }
    let concepts: Vec<String> = concept_counts.keys().cloned().collect();

    let entries: Vec<Value> = memories
        .iter()
        .map(|mem| {
            json!({
                "id": mem.id,
                "slug": mem.slug,
                "title": mem.title,
                "kind": mem.kind,
                "recall": mem.recall,
                "recall_mode": mem.recall,
                "concepts": mem.concepts,
                "priority": mem.priority,
                "source": mem.source,
                "confidence": mem.confidence,
                "scope": mem.scope,
                "updated_at": mem.updated_at,
            })
        })
        .collect();

    Ok(json!({
        "project_slug": project_slug,
        "concepts": concepts,
        "concept_counts": concept_counts,
        "total": entries.len(),
        "entries": entries,
    }))
}

// ---------------------------------------------------------------------------
// 5. bridge_memory_update
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateMemoryArgs {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
    #[serde(alias = "memory_id")]
    id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default, alias = "recall")]
    recall_mode: Option<MemoryRecallMode>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    concepts: Option<Vec<String>>,
    #[serde(default)]
    triggers: Option<Vec<String>>,
    #[serde(default)]
    scope_agents: Option<Vec<String>>,
    #[serde(default)]
    scope_modes: Option<Vec<SkillMode>>,
    #[serde(default)]
    priority: Option<u8>,
    #[serde(default)]
    slug: Option<String>,
    #[serde(default)]
    links: Option<Vec<MemoryLink>>,
    #[serde(default)]
    meta: Option<BTreeMap<String, Value>>,
}

impl UpdateMemoryArgs {
    const fn has_content_edits(&self) -> bool {
        self.title.is_some()
            || self.body.is_some()
            || self.kind.is_some()
            || self.concepts.is_some()
            || self.triggers.is_some()
            || self.scope_agents.is_some()
            || self.scope_modes.is_some()
            || self.slug.is_some()
            || self.links.is_some()
            || self.meta.is_some()
    }
}

fn build_memory_update_patch(
    existing: &ProjectMemory,
    args: UpdateMemoryArgs,
    ctx: MemoryWriteContext,
    require_pin_approval: bool,
) -> BridgeResult<(UpdateProjectMemory, bool)> {
    let mut staged = false;
    let mut next_recall = args.recall_mode;
    let mut next_confidence: Option<MemoryConfidence> = None;
    let mut next_meta = args.meta;

    if let Some(requested_recall) = args.recall_mode {
        if requested_recall == MemoryRecallMode::Pinned {
            let base_meta = next_meta.unwrap_or_else(|| existing.meta.clone());
            let (eff_recall, eff_conf, is_staged, eff_meta) =
                apply_pin_governance(requested_recall, ctx, require_pin_approval, base_meta)?;
            next_recall = Some(eff_recall);
            next_confidence = Some(eff_conf);
            next_meta = Some(eff_meta);
            staged = is_staged;
        } else if ctx.is_human_admin_turn && existing.confidence == MemoryConfidence::NeedsReview {
            next_confidence = Some(MemoryConfidence::Confirmed);
            let mut m = next_meta.unwrap_or_else(|| existing.meta.clone());
            m.remove(REQUESTED_RECALL_META_KEY);
            next_meta = Some(m);
        }
    }

    let scope = if args.scope_agents.is_some() || args.scope_modes.is_some() {
        Some(MemoryScope {
            agents: args
                .scope_agents
                .unwrap_or_else(|| existing.scope.agents.clone()),
            modes: args
                .scope_modes
                .unwrap_or_else(|| existing.scope.modes.clone()),
        })
    } else {
        None
    };

    let patch = UpdateProjectMemory {
        slug: args.slug,
        title: args.title,
        body: args.body,
        recall: next_recall,
        kind: args.kind,
        concepts: args.concepts,
        triggers: args.triggers,
        scope,
        priority: args.priority,
        confidence: next_confidence,
        links: args.links,
        meta: next_meta,
        ..Default::default()
    };
    Ok((patch, staged))
}

pub(crate) async fn handle_memory_update(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: UpdateMemoryArgs = parse_args(raw)?;
    let project_slug =
        resolve_project(state, caller, args.project.clone(), MemberRole::Contributor).await?;
    let ctx = resolve_write_context(state, caller, &project_slug).await?;
    let id = require_non_empty("id", &args.id)?;

    let existing = find_effective_memory_in_project(state, &project_slug, Some(&id), None)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("project memory '{id}'")))?;
    if existing.project_slug != project_slug {
        return Err(BridgeError::NotFound(format!("project memory '{id}'")));
    }

    if existing.source == MemorySource::Repo {
        if args.has_content_edits() {
            return Err(BridgeError::InvalidInput(REPO_CONTENT_EDIT_ERR.to_string()));
        }
        if args.recall_mode.is_none() && args.priority.is_none() {
            return Err(BridgeError::InvalidInput(
                "provide 'recall_mode' or 'priority' to override a repository memory".to_string(),
            ));
        }
        return handle_repo_memory_override(
            state,
            caller,
            ctx,
            &project_slug,
            &existing,
            args.recall_mode,
            args.priority,
        )
        .await;
    }

    let settings = state.store.get_memory_settings(&project_slug).await?;
    if !can_mutate_hub_memory(&existing, caller, ctx, settings.require_pin_approval) {
        return Err(BridgeError::Forbidden);
    }

    let (patch, staged) =
        build_memory_update_patch(&existing, args, ctx, settings.require_pin_approval)?;
    let effective_recall = patch.recall.unwrap_or(existing.recall);
    let effective_links = patch.links.as_deref().unwrap_or(&existing.links);
    let demoted_ids = if effective_recall != MemoryRecallMode::Hidden {
        check_supersedes_links(
            state,
            &SupersedesCheck {
                project_slug: &project_slug,
                links: effective_links,
                caller,
                ctx,
                require_pin_approval: settings.require_pin_approval,
                source_id: Some(&existing.id),
            },
        )
        .await?
    } else if let Some(ref incoming_links) = patch.links {
        let _ = check_supersedes_links(
            state,
            &SupersedesCheck {
                project_slug: &project_slug,
                links: incoming_links,
                caller,
                ctx,
                require_pin_approval: settings.require_pin_approval,
                source_id: Some(&existing.id),
            },
        )
        .await?;
        Vec::new()
    } else {
        Vec::new()
    };

    let updated = state.store.update_memory(&existing.id, patch).await?;
    notify_memory_mutations(state, &project_slug, &updated.id, &demoted_ids).await;

    if staged {
        Ok(json!({
            "status": "staged_for_pin_approval",
            "memory": updated,
            "note": STAGED_PIN_NOTE,
        }))
    } else {
        Ok(json!({
            "status": "updated",
            "memory": updated,
        }))
    }
}

// ---------------------------------------------------------------------------
// 6. bridge_memory_forget
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ForgetMemoryArgs {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
    #[serde(alias = "memory_id")]
    id: String,
    #[serde(default, alias = "permanent")]
    hard_delete: bool,
}

pub(crate) async fn handle_memory_forget(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: ForgetMemoryArgs = parse_args(raw)?;
    let project_slug =
        resolve_project(state, caller, args.project, MemberRole::Contributor).await?;
    let ctx = resolve_write_context(state, caller, &project_slug).await?;
    let id = require_non_empty("id", &args.id)?;

    if args.hard_delete && !ctx.is_hub_admin {
        return Err(BridgeError::Forbidden);
    }

    let existing = find_effective_memory_in_project(state, &project_slug, Some(&id), None)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("project memory '{id}'")))?;
    if existing.project_slug != project_slug {
        return Err(BridgeError::NotFound(format!("project memory '{id}'")));
    }

    if existing.source == MemorySource::Repo {
        if args.hard_delete {
            return Err(BridgeError::InvalidInput(REPO_HARD_DELETE_ERR.to_string()));
        }
        let res = handle_repo_memory_override(
            state,
            caller,
            ctx,
            &project_slug,
            &existing,
            Some(MemoryRecallMode::Hidden),
            None,
        )
        .await?;
        return Ok(json!({
            "status": "hidden",
            "id": existing.id,
            "project_slug": project_slug,
            "hard_deleted": false,
            "override": res["override"],
        }));
    }

    if args.hard_delete {
        let _deleted_project = state.store.delete_memory(&existing.id).await?;
        state
            .hooks
            .on_memory_mutated(&project_slug, &existing.id, true)
            .await;
        return Ok(json!({
            "status": "deleted",
            "id": existing.id,
            "project_slug": project_slug,
            "hard_deleted": true,
        }));
    }

    let settings = state.store.get_memory_settings(&project_slug).await?;
    if !can_mutate_hub_memory(&existing, caller, ctx, settings.require_pin_approval) {
        return Err(BridgeError::Forbidden);
    }

    let updated = state
        .store
        .update_memory(
            &existing.id,
            UpdateProjectMemory {
                recall: Some(MemoryRecallMode::Hidden),
                ..Default::default()
            },
        )
        .await?;
    state
        .hooks
        .on_memory_mutated(&project_slug, &updated.id, false)
        .await;

    Ok(json!({
        "status": "hidden",
        "id": updated.id,
        "project_slug": project_slug,
        "hard_deleted": false,
        "memory": updated,
    }))
}
