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
    MemoryWriteContext, SupersedesCheck, apply_pin_governance, can_mutate_hub_memory,
    cancel_pending_pinned_budget_approvals, check_pinned_budget_for_existing_update,
    check_pinned_budget_for_write, check_supersedes_links, clean_opt, clear_staging_meta,
    ensure_supersedes_link, extract_pinned_budget_staging_info, finalize_staged_budget_decision,
    find_effective_memory_in_project, find_hub_memory_in_project, find_similar_memories,
    handle_repo_memory_override, is_hub_owner_admin, list_effective_or_store,
    mark_pinned_budget_staged_meta, maybe_cancel_resolved_pinned_budget_approvals,
    memory_matches_facets, merge_memory_scope, notify_memory_mutations, resolve_auto_unique_slug,
    resolve_project, resolve_write_context, union_links, union_strings,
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
    spec: ValidatedMemorySpec,
    links: Vec<MemoryLink>,
    ctx: MemoryWriteContext,
    require_pin_approval: bool,
    pinned_char_budget: usize,
}

fn validate_merge_target(
    project_slug: &str,
    caller: &McpCaller,
    target: &ProjectMemory,
    ctx: MemoryWriteContext,
    require_pin_approval: bool,
) -> BridgeResult<()> {
    if target.source == MemorySource::Repo {
        return Err(BridgeError::InvalidInput(REPO_CONTENT_EDIT_ERR.to_string()));
    }
    if target.project_slug != project_slug {
        return Err(BridgeError::NotFound(format!(
            "project memory '{}'",
            target.id
        )));
    }
    if !can_mutate_hub_memory(target, caller, ctx, require_pin_approval) {
        return Err(BridgeError::Forbidden);
    }
    Ok(())
}

fn build_merge_patch(
    target: &ProjectMemory,
    args: RememberMemoryArgs,
    recall: MemoryRecallMode,
    confidence: MemoryConfidence,
    links: Vec<MemoryLink>,
    meta: BTreeMap<String, Value>,
) -> UpdateProjectMemory {
    UpdateProjectMemory {
        slug: clean_opt(args.slug.as_deref()),
        title: Some(args.title),
        body: Some(args.body),
        recall: Some(recall),
        kind: clean_opt(args.kind.as_deref()),
        concepts: Some(union_strings(&target.concepts, &args.concepts)),
        triggers: Some(union_strings(&target.triggers, &args.triggers)),
        scope: Some(merge_memory_scope(
            &target.scope,
            args.scope_agents,
            args.scope_modes,
        )),
        priority: args.priority,
        confidence: Some(confidence),
        links: Some(links),
        meta: Some(meta),
        ..Default::default()
    }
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
        spec,
        links,
        ctx,
        require_pin_approval,
        pinned_char_budget,
    } = params;

    validate_merge_target(project_slug, caller, &target, ctx, require_pin_approval)?;

    let requested_recall = args.recall_mode.unwrap_or(target.recall);
    let mut merged_meta = target.meta.clone();
    merged_meta.extend(args.meta.clone());
    let (mut effective_recall, mut effective_confidence, staged, mut final_meta) =
        apply_pin_governance(requested_recall, ctx, require_pin_approval, merged_meta)?;

    let merged_links = union_links(&target.links, &links);
    let mut demoted_ids = if effective_recall == MemoryRecallMode::Hidden {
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

    let budget_overflow = if !staged && effective_recall == MemoryRecallMode::Pinned {
        check_pinned_budget_for_existing_update(
            state,
            &target,
            &spec.title,
            &spec.body,
            &demoted_ids,
            pinned_char_budget,
        )
        .await?
    } else {
        None
    };
    if budget_overflow.is_some() {
        effective_recall = MemoryRecallMode::Hidden;
        effective_confidence = MemoryConfidence::NeedsReview;
        mark_pinned_budget_staged_meta(&mut final_meta);
        demoted_ids.clear();
    }

    let patch = build_merge_patch(
        &target,
        args,
        effective_recall,
        effective_confidence,
        merged_links,
        final_meta,
    );
    let updated = state.store.update_memory(&target.id, patch).await?;
    if let Some(check) = budget_overflow {
        return finalize_staged_budget_decision(
            state,
            project_slug,
            &caller.agent_id,
            updated,
            &check,
            Some(&target.id),
        )
        .await;
    }

    maybe_cancel_resolved_pinned_budget_approvals(
        state,
        project_slug,
        &target.meta,
        &updated,
        "Resolved via bridge_memory_remember (merge)",
    )
    .await;
    notify_memory_mutations(state, project_slug, &updated.id, &demoted_ids).await;
    let status = if staged {
        "staged_for_pin_approval"
    } else {
        "merged"
    };
    let mut out = json!({ "status": status, "merged_into": target.id, "memory": updated });
    if staged && let Some(obj) = out.as_object_mut() {
        obj.insert(
            "note".to_string(),
            Value::String(STAGED_PIN_NOTE.to_string()),
        );
    }
    Ok(out)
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
    pinned_char_budget: usize,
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
        pinned_char_budget,
        demoted_ids,
    } = params;

    let requested_recall = args.recall_mode.unwrap_or(MemoryRecallMode::Ambient);
    let (mut effective_recall, mut effective_confidence, staged, mut final_meta) =
        apply_pin_governance(requested_recall, ctx, require_pin_approval, args.meta)?;

    let budget_overflow = if !staged && effective_recall == MemoryRecallMode::Pinned {
        check_pinned_budget_for_write(
            state,
            project_slug,
            None,
            &spec.title,
            &spec.body,
            &demoted_ids,
            pinned_char_budget,
        )
        .await?
    } else {
        None
    };
    if budget_overflow.is_some() {
        effective_recall = MemoryRecallMode::Hidden;
        effective_confidence = MemoryConfidence::NeedsReview;
        mark_pinned_budget_staged_meta(&mut final_meta);
    }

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
    if let Some(check) = budget_overflow {
        return finalize_staged_budget_decision(
            state,
            project_slug,
            caller_agent_id,
            saved,
            &check,
            None,
        )
        .await;
    }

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
                spec,
                links,
                ctx,
                require_pin_approval,
                pinned_char_budget: settings.pinned_char_budget,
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
                pinned_char_budget: settings.pinned_char_budget,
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
            clear_staging_meta(&mut m);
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

fn validate_candidate_update(
    existing: &ProjectMemory,
    patch: &UpdateProjectMemory,
) -> BridgeResult<ValidatedMemorySpec> {
    validate_memory_spec(
        Some(patch.slug.as_deref().unwrap_or(&existing.slug)),
        patch.title.as_deref().unwrap_or(&existing.title),
        patch.body.as_deref().unwrap_or(&existing.body),
        patch.kind.as_deref().unwrap_or(&existing.kind),
        patch.concepts.as_deref().unwrap_or(&existing.concepts),
        patch.triggers.as_deref().unwrap_or(&existing.triggers),
        patch.scope.as_ref().unwrap_or(&existing.scope),
        patch.priority.unwrap_or(existing.priority),
        patch.links.as_deref().unwrap_or(&existing.links),
        patch.meta.as_ref().unwrap_or(&existing.meta),
    )
}

async fn resolve_update_demotions(
    state: &McpState,
    project_slug: &str,
    existing: &ProjectMemory,
    patch: &UpdateProjectMemory,
    caller: &McpCaller,
    ctx: MemoryWriteContext,
    require_pin_approval: bool,
) -> BridgeResult<Vec<String>> {
    let effective_recall = patch.recall.unwrap_or(existing.recall);
    let effective_links = patch.links.as_deref().unwrap_or(&existing.links);
    if effective_recall != MemoryRecallMode::Hidden {
        return check_supersedes_links(
            state,
            &SupersedesCheck {
                project_slug,
                links: effective_links,
                caller,
                ctx,
                require_pin_approval,
                source_id: Some(&existing.id),
            },
        )
        .await;
    }
    if let Some(ref incoming_links) = patch.links {
        let _ = check_supersedes_links(
            state,
            &SupersedesCheck {
                project_slug,
                links: incoming_links,
                caller,
                ctx,
                require_pin_approval,
                source_id: Some(&existing.id),
            },
        )
        .await?;
    }
    Ok(Vec::new())
}

fn stage_update_patch_for_budget_overflow(
    existing: &ProjectMemory,
    patch: &mut UpdateProjectMemory,
    demoted_ids: &mut Vec<String>,
) {
    patch.recall = Some(MemoryRecallMode::Hidden);
    patch.confidence = Some(MemoryConfidence::NeedsReview);
    let mut staged_meta = patch.meta.take().unwrap_or_else(|| existing.meta.clone());
    mark_pinned_budget_staged_meta(&mut staged_meta);
    patch.meta = Some(staged_meta);
    demoted_ids.clear();
}

fn format_memory_update_response(updated: &ProjectMemory, staged: bool) -> Value {
    if staged {
        json!({
            "status": "staged_for_pin_approval",
            "memory": updated,
            "note": STAGED_PIN_NOTE,
        })
    } else {
        json!({
            "status": "updated",
            "memory": updated,
        })
    }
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

    let (mut patch, staged) =
        build_memory_update_patch(&existing, args, ctx, settings.require_pin_approval)?;
    let validated = validate_candidate_update(&existing, &patch)?;
    let mut demoted_ids = resolve_update_demotions(
        state,
        &project_slug,
        &existing,
        &patch,
        caller,
        ctx,
        settings.require_pin_approval,
    )
    .await?;

    let effective_recall = patch.recall.unwrap_or(existing.recall);
    let budget_overflow = if !staged && effective_recall == MemoryRecallMode::Pinned {
        check_pinned_budget_for_existing_update(
            state,
            &existing,
            &validated.title,
            &validated.body,
            &demoted_ids,
            settings.pinned_char_budget,
        )
        .await?
    } else {
        None
    };
    if budget_overflow.is_some() {
        stage_update_patch_for_budget_overflow(&existing, &mut patch, &mut demoted_ids);
    }

    let updated = state.store.update_memory(&existing.id, patch).await?;
    if let Some(check) = budget_overflow {
        return finalize_staged_budget_decision(
            state,
            &project_slug,
            &caller.agent_id,
            updated,
            &check,
            None,
        )
        .await;
    }

    maybe_cancel_resolved_pinned_budget_approvals(
        state,
        &project_slug,
        &existing.meta,
        &updated,
        "Resolved via bridge_memory_update",
    )
    .await;
    notify_memory_mutations(state, &project_slug, &updated.id, &demoted_ids).await;
    Ok(format_memory_update_response(&updated, staged))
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

async fn forget_hub_memory(
    state: &McpState,
    caller: &McpCaller,
    ctx: MemoryWriteContext,
    project_slug: &str,
    existing: &ProjectMemory,
    hard_delete: bool,
) -> BridgeResult<Value> {
    let (existing_approval_id, was_budget_blocked) =
        extract_pinned_budget_staging_info(&existing.meta);

    if hard_delete {
        let _deleted_project = state.store.delete_memory(&existing.id).await?;
        state
            .hooks
            .on_memory_mutated(project_slug, &existing.id, true)
            .await;
        cancel_pending_pinned_budget_approvals(
            state,
            project_slug,
            &existing.id,
            existing_approval_id.as_deref(),
            "Staged memory was deleted via bridge_memory_forget",
        )
        .await;
        return Ok(json!({
            "status": "deleted",
            "id": existing.id,
            "project_slug": project_slug,
            "hard_deleted": true,
        }));
    }

    let settings = state.store.get_memory_settings(project_slug).await?;
    if !can_mutate_hub_memory(existing, caller, ctx, settings.require_pin_approval) {
        return Err(BridgeError::Forbidden);
    }

    let next_meta = if existing_approval_id.is_some() || was_budget_blocked {
        let mut cleaned = existing.meta.clone();
        clear_staging_meta(&mut cleaned);
        Some(cleaned)
    } else {
        None
    };

    let updated = state
        .store
        .update_memory(
            &existing.id,
            UpdateProjectMemory {
                recall: Some(MemoryRecallMode::Hidden),
                meta: next_meta,
                ..Default::default()
            },
        )
        .await?;
    if existing_approval_id.is_some() || was_budget_blocked {
        cancel_pending_pinned_budget_approvals(
            state,
            project_slug,
            &updated.id,
            existing_approval_id.as_deref(),
            "Staged memory was hidden via bridge_memory_forget",
        )
        .await;
    }
    state
        .hooks
        .on_memory_mutated(project_slug, &updated.id, false)
        .await;

    Ok(json!({
        "status": "hidden",
        "id": updated.id,
        "project_slug": project_slug,
        "hard_deleted": false,
        "memory": updated,
    }))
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

    forget_hub_memory(
        state,
        caller,
        ctx,
        &project_slug,
        &existing,
        args.hard_delete,
    )
    .await
}
