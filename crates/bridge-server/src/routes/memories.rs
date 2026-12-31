//! REST handlers for the Bridge Project Memory System (`schema: bridge-memory/v1`).
//!
//! - `GET /api/projects/{slug}/memories` — list effective project memories (Hub SQLite + pinned
//!   default-branch `.bridge/memory/` with admin overrides), counts, pinned budget, and embedding
//!   status.
//! - `POST /api/projects/{slug}/memories` — create a project memory (Contributor+; `pinned`
//!   governed by admin role / `require_pin_approval`).
//! - `PATCH /api/memories/{id}` — update a Hub memory (author for own non-pinned; Hub admin for
//!   any memory, `approve_pin`, `pinned`, or `repo:<slug>:<mem_slug>` recall/priority overrides).
//! - `DELETE /api/memories/{id}` — hard-delete a Hub memory (Hub admin only; refuses `repo:` IDs).
//! - `GET /api/projects/{slug}/memories/settings` — read per-project memory settings (Viewer+).
//! - `PATCH /api/projects/{slug}/memories/settings` — update per-project memory settings (Hub
//!   admin only; triggers disk mirror sync or vector cache invalidation on relevant toggles).
//! - `POST /api/projects/{slug}/memories/recall` — run hybrid RRF turn recall (Viewer+ read-only;
//!   `record_telemetry` requires Contributor+ write access).
//! - `POST /api/projects/{slug}/memories/reindex` — invalidate caches and re-embed stale memories
//!   (Hub admin only).
//! - `GET /api/projects/{slug}/memories/export` — export portable Open-Knowledge Markdown files
//!   (Viewer+; excludes `Hidden` for non-admin callers).
//! - `POST /api/projects/{slug}/memories/import` — import portable Open-Knowledge Markdown files
//!   (Hub admin only).
//! - `GET /api/runs/{id}/memories` — inspect memories injected into a dispatch run (Viewer+ on
//!   non-subagent runs; Hub admin only on subagent runs).

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

use axum::Json;
use axum::Router;
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use bridge_core::{
    AgentRole, BridgeError, CreateProjectMemory, DEFAULT_MEMORY_KIND, DEFAULT_MEMORY_PRIORITY,
    MAX_MEMORY_LINKS, MAX_MEMORY_PRIORITY, MAX_MEMORY_SLUG_CHARS, MemberRole, MemoryConfidence,
    MemoryEmbeddingStatus, MemoryExportFile, MemoryFilter, MemoryLink, MemoryLinkRel,
    MemoryRecallLogEntry, MemoryRecallMode, MemoryRecallResponse, MemoryScope, MemorySource,
    ProjectMemoriesResponse, ProjectMemory, ProjectMemorySettings, ProjectSkill,
    SUBAGENT_CHANNEL_PREFIX, SkillEvalCase, SkillMode, UpdateProjectMemory,
    UpdateProjectMemorySettings, UpsertRepoMemoryOverride, apply_memory_settings_patch,
    build_skill_from_playbook, count_memory_concepts, count_memory_modes,
    estimate_memory_pinned_chars, estimate_tokens, evaluate_pinned_budget, slugify_memory_title,
    validate_memory_spec,
};
use bridge_mcp::McpCaller;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::warn;

use crate::auth::require_write;
use crate::error::{ApiError, ApiResult};
use crate::memory::{
    MAX_REPO_MEMORY_FILES, PINNED_BUDGET_APPROVAL_ID_META_KEY, PINNED_BUDGET_BLOCKED_META_KEY,
    PinnedBudgetAction, REQUESTED_RECALL_META_KEY, RecallRequest, ResolvePinnedBudgetResponse,
    auto_cancel_pinned_budget_approvals, clear_pinned_staging_meta, evaluate_project_pinned_budget,
    export_project_memories, import_project_memories_with_budget, mark_pinned_budget_staged_meta,
    resolve_pinned_budget_overflow, stage_memory_for_budget_decision, sync_project_mirror,
};
use crate::routes::{clean_opt, extract_caller};
use crate::state::AppState;

const PINNED_SECTION_HEADER: &str = "[PINNED MEMORIES]\nAlways follow these project rules:\n\n";
const REPO_ID_PREFIX: &str = "repo:";

/// Mounts all Project Memory REST routes.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/projects/{slug}/memories",
            get(list_project_memories).post(create_project_memory),
        )
        .route(
            "/api/memories/{id}",
            patch(update_project_memory).delete(delete_project_memory),
        )
        .route(
            "/api/projects/{slug}/memories/settings",
            get(get_memory_settings).patch(update_memory_settings),
        )
        .route(
            "/api/projects/{slug}/memories/pinned-budget/resolve",
            post(resolve_pinned_budget),
        )
        .route(
            "/api/projects/{slug}/memories/recall",
            post(recall_project_memories),
        )
        .route(
            "/api/projects/{slug}/memories/reindex",
            post(reindex_project_memories),
        )
        .route("/api/projects/{slug}/memories/export", get(export_memories))
        .route(
            "/api/projects/{slug}/memories/import",
            post(import_memories),
        )
        .route(
            "/api/projects/{slug}/memories/{memory_id}/promote-to-skill",
            post(promote_memory_to_skill),
        )
        .route("/api/runs/{id}/memories", get(list_run_memories))
}

const fn is_hub_owner_admin(caller: &McpCaller) -> bool {
    matches!(caller.role, AgentRole::Admin) && caller.member.is_none() && caller.held_to.is_none()
}

fn require_hub_owner_admin(caller: &McpCaller) -> ApiResult<()> {
    if is_hub_owner_admin(caller) {
        Ok(())
    } else {
        Err(ApiError(BridgeError::Forbidden))
    }
}

async fn require_project_exists(state: &AppState, slug: &str) -> ApiResult<String> {
    let clean_slug = slug.trim().to_ascii_lowercase();
    if clean_slug.is_empty() {
        return Err(ApiError::bad_request("project slug must not be empty"));
    }
    if state.store.get_project(&clean_slug).await?.is_none() {
        return Err(ApiError::not_found(format!("project '{clean_slug}'")));
    }
    Ok(clean_slug)
}

fn default_kind() -> String {
    DEFAULT_MEMORY_KIND.to_string()
}

const fn default_priority() -> u8 {
    DEFAULT_MEMORY_PRIORITY
}

/// Computes the exact character length of all active (non-`NeedsReview`) pinned memories as they
/// would be rendered into `[PINNED MEMORIES]` without truncation, so Settings budget overflow
/// alerts match `format_memory_prompt_section` exactly.
fn compute_total_pinned_chars(memories: &[ProjectMemory]) -> usize {
    let active: Vec<&ProjectMemory> = memories
        .iter()
        .filter(|m| {
            m.recall == MemoryRecallMode::Pinned && m.confidence != MemoryConfidence::NeedsReview
        })
        .collect();
    if active.is_empty() {
        return 0;
    }
    let mut total = PINNED_SECTION_HEADER.chars().count();
    for (idx, memory) in active.iter().enumerate() {
        if idx > 0 {
            total += 1; // blank-line separator between blocks
        }
        let header = format!(
            "### {} [{} · slug:{}]\n",
            memory.title.trim(),
            memory.kind.trim(),
            memory.slug.trim()
        );
        total += header.chars().count();
        total += memory.body.trim().chars().count();
        total += 1; // trailing newline
    }
    total
}

fn memory_matches_query_filter(memory: &ProjectMemory, filter: &MemoryFilter) -> bool {
    if filter.exclude_hidden && memory.recall == MemoryRecallMode::Hidden {
        return false;
    }
    if let Some(recall) = filter.recall
        && memory.recall != recall
    {
        return false;
    }
    if !filter.recall_modes.is_empty() && !filter.recall_modes.contains(&memory.recall) {
        return false;
    }
    if let Some(ref kind) = filter.kind
        && !memory.kind.eq_ignore_ascii_case(kind.trim())
    {
        return false;
    }
    if let Some(ref concept) = filter.concept {
        let needle = concept.trim();
        if !memory
            .concepts
            .iter()
            .any(|c| c.eq_ignore_ascii_case(needle))
        {
            return false;
        }
    }
    if let Some(source) = filter.source
        && memory.source != source
    {
        return false;
    }
    if let Some(confidence) = filter.confidence
        && memory.confidence != confidence
    {
        return false;
    }
    if !memory
        .scope
        .matches(filter.agent_id.as_deref(), filter.mode)
    {
        return false;
    }
    if let Some(ref q) = filter.query {
        let needle = q.trim().to_ascii_lowercase();
        if !needle.is_empty() {
            let in_title = memory.title.to_ascii_lowercase().contains(&needle);
            let in_body = memory.body.to_ascii_lowercase().contains(&needle);
            let in_slug = memory.slug.to_ascii_lowercase().contains(&needle);
            let in_kind = memory.kind.to_ascii_lowercase().contains(&needle);
            let in_concepts = memory
                .concepts
                .iter()
                .any(|c| c.to_ascii_lowercase().contains(&needle));
            let in_triggers = memory
                .triggers
                .iter()
                .any(|t| t.to_ascii_lowercase().contains(&needle));
            if !(in_title || in_body || in_slug || in_kind || in_concepts || in_triggers) {
                return false;
            }
        }
    }
    true
}

async fn resolve_auto_unique_slug(
    state: &AppState,
    project_slug: &str,
    base_slug: &str,
) -> ApiResult<String> {
    if state
        .store
        .get_memory_by_slug(project_slug, base_slug)
        .await?
        .is_none()
    {
        return Ok(base_slug.to_string());
    }
    for n in 2..=1000_u32 {
        let suffix = format!("-{n}");
        let max_prefix = MAX_MEMORY_SLUG_CHARS.saturating_sub(suffix.len());
        let prefix = base_slug
            .get(..base_slug.len().min(max_prefix))
            .unwrap_or(base_slug)
            .trim_end_matches('-');
        let candidate = if prefix.is_empty() {
            format!("memory{suffix}")
        } else {
            format!("{prefix}{suffix}")
        };
        if state
            .store
            .get_memory_by_slug(project_slug, &candidate)
            .await?
            .is_none()
        {
            return Ok(candidate);
        }
    }
    Ok(base_slug.to_string())
}

async fn check_supersedes_links(
    state: &AppState,
    project_slug: &str,
    links: &[MemoryLink],
    caller: &McpCaller,
    is_admin: bool,
    source_id: Option<&str>,
) -> ApiResult<Vec<String>> {
    let mut demoted_ids = BTreeSet::new();
    for link in links {
        if link.rel != MemoryLinkRel::Supersedes {
            continue;
        }
        let target_ref = link.target.trim();
        if target_ref.is_empty() {
            continue;
        }
        let found = if let Some(mem) = state.store.get_memory(target_ref).await?
            && mem.project_slug.eq_ignore_ascii_case(project_slug)
        {
            Some(mem)
        } else {
            state
                .store
                .get_memory_by_slug(project_slug, target_ref)
                .await?
        };
        if let Some(mem) = found {
            if source_id.is_some_and(|sid| mem.id == sid) {
                continue;
            }
            if !is_admin {
                if mem.recall == MemoryRecallMode::Pinned {
                    return Err(ApiError(BridgeError::Forbidden));
                }
                if caller.member.is_some()
                    && !mem
                        .author_id
                        .trim()
                        .eq_ignore_ascii_case(caller.agent_id.trim())
                {
                    return Err(ApiError(BridgeError::Forbidden));
                }
            }
            if mem.recall != MemoryRecallMode::Hidden {
                demoted_ids.insert(mem.id);
            }
        }
    }
    Ok(demoted_ids.into_iter().collect())
}

// ---------------------------------------------------------------------------
// 1. GET /api/projects/{slug}/memories
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
struct ListMemoriesQuery {
    #[serde(default, alias = "recall")]
    recall_mode: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    concept: Option<String>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    confidence: Option<String>,
    #[serde(default, alias = "agent_id")]
    agent: Option<String>,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default, alias = "query")]
    q: Option<String>,
    #[serde(default)]
    include_hidden: Option<bool>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Serialize)]
struct ProjectMemoriesListResponse {
    #[serde(flatten)]
    response: ProjectMemoriesResponse,
    pinned_char_count: usize,
    pinned_budget_overflow: bool,
    concepts: Vec<String>,
}

/// `GET /api/projects/{slug}/memories`
async fn list_project_memories(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
    Query(query): Query<ListMemoriesQuery>,
) -> ApiResult<Json<ProjectMemoriesListResponse>> {
    let caller = extract_caller(caller_ext)?;
    let clean_slug = require_project_exists(&state, &slug).await?;
    if !caller.reach(MemberRole::Viewer).includes(&clean_slug) {
        return Err(ApiError(BridgeError::Forbidden));
    }

    let is_admin = is_hub_owner_admin(&caller);
    if !is_admin && query.include_hidden == Some(true) {
        return Err(ApiError(BridgeError::Forbidden));
    }
    // Admins viewing Project Settings need to see Hidden and staged NeedsReview memories by default.
    let exclude_hidden = if is_admin {
        query.include_hidden == Some(false)
    } else {
        true
    };

    let recall = clean_opt(query.recall_mode)
        .map(|raw| MemoryRecallMode::from_str(&raw))
        .transpose()?;
    let source = clean_opt(query.source)
        .map(|raw| MemorySource::from_str(&raw))
        .transpose()?;
    let confidence = clean_opt(query.confidence)
        .map(|raw| MemoryConfidence::from_str(&raw))
        .transpose()?;
    let mode = clean_opt(query.mode)
        .map(|raw| {
            SkillMode::parse_token(&raw).ok_or_else(|| {
                BridgeError::InvalidInput(format!(
                    "invalid skill mode '{raw}' (expected build, review, plan, or health_check)"
                ))
            })
        })
        .transpose()?;

    let settings = state.store.get_memory_settings(&clean_slug).await?;
    // Refreshing runs `git fetch` with the hub owner's credentials; skip for invited members and
    // held turns.
    let refresh_repo = caller.member.is_none() && caller.held_to.is_none();
    let base_filter = MemoryFilter {
        project_slug: Some(clean_slug.clone()),
        exclude_hidden,
        ..MemoryFilter::default()
    };
    let effective = state
        .memory_engine
        .load_effective_memories(&clean_slug, &base_filter, refresh_repo)
        .await?;

    let counts = count_memory_modes(&effective.memories);
    let pinned_chars_used = compute_total_pinned_chars(&effective.memories);
    let pinned_budget_overflow = pinned_chars_used > settings.pinned_char_budget;
    let concepts: Vec<String> = count_memory_concepts(&effective.memories)
        .into_keys()
        .collect();

    let query_filter = MemoryFilter {
        project_slug: Some(clean_slug.clone()),
        recall,
        recall_modes: Vec::new(),
        exclude_hidden,
        kind: clean_opt(query.kind),
        concept: clean_opt(query.concept),
        source,
        confidence,
        agent_id: clean_opt(query.agent),
        mode,
        query: clean_opt(query.q),
        limit: query.limit,
    };
    let mut memories: Vec<ProjectMemory> = effective
        .memories
        .into_iter()
        .filter(|m| memory_matches_query_filter(m, &query_filter))
        .collect();
    if let Some(limit) = query_filter.limit {
        memories.truncate(limit);
    }

    let embedding_status = state.memory_engine.embedding_status(&clean_slug).await?;
    let pinned_token_count = estimate_tokens(pinned_chars_used);
    let pinned_token_budget = settings.pinned_token_budget();
    let response = ProjectMemoriesResponse {
        project_slug: clean_slug,
        settings,
        counts,
        pinned_chars_used,
        pinned_token_count,
        pinned_token_budget,
        embedding_status,
        repo_ref: effective.repo_ref,
        repo_commit_sha: effective.repo_commit_sha,
        repo_error: effective.repo_error,
        warnings: effective.warnings,
        memories,
    };

    Ok(Json(ProjectMemoriesListResponse {
        response,
        pinned_char_count: pinned_chars_used,
        pinned_budget_overflow,
        concepts,
    }))
}

// ---------------------------------------------------------------------------
// 2. POST /api/projects/{slug}/memories
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct CreateMemoryRequest {
    #[serde(default)]
    slug: Option<String>,
    title: String,
    body: String,
    #[serde(default, alias = "recall_mode")]
    recall: MemoryRecallMode,
    #[serde(default = "default_kind")]
    kind: String,
    #[serde(default)]
    concepts: Vec<String>,
    #[serde(default)]
    triggers: Vec<String>,
    #[serde(default)]
    scope: MemoryScope,
    #[serde(default = "default_priority")]
    priority: u8,
    #[serde(default)]
    confidence: Option<MemoryConfidence>,
    #[serde(default)]
    links: Vec<MemoryLink>,
    #[serde(default)]
    meta: BTreeMap<String, Value>,
}

fn resolve_create_governance(
    caller: &McpCaller,
    is_admin: bool,
    requested_recall: MemoryRecallMode,
    requested_confidence: Option<MemoryConfidence>,
    require_pin_approval: bool,
    meta: &mut BTreeMap<String, Value>,
) -> ApiResult<(MemoryRecallMode, MemoryConfidence, MemorySource)> {
    if is_admin {
        if requested_recall != MemoryRecallMode::Pinned {
            meta.remove(REQUESTED_RECALL_META_KEY);
        }
        return Ok((
            requested_recall,
            requested_confidence.unwrap_or(MemoryConfidence::Confirmed),
            MemorySource::Human,
        ));
    }
    if caller.member.is_some() {
        if requested_recall == MemoryRecallMode::Pinned {
            return Err(ApiError(BridgeError::Forbidden));
        }
        let source = if caller.model.is_some() {
            MemorySource::Agent
        } else {
            MemorySource::Human
        };
        return Ok((requested_recall, MemoryConfidence::Confirmed, source));
    }
    if requested_recall == MemoryRecallMode::Pinned {
        if require_pin_approval {
            meta.insert(
                REQUESTED_RECALL_META_KEY.to_string(),
                Value::String("pinned".to_string()),
            );
            return Ok((
                MemoryRecallMode::Hidden,
                MemoryConfidence::NeedsReview,
                MemorySource::Agent,
            ));
        }
        return Ok((
            MemoryRecallMode::Pinned,
            MemoryConfidence::Inferred,
            MemorySource::Agent,
        ));
    }
    Ok((
        requested_recall,
        MemoryConfidence::Inferred,
        MemorySource::Agent,
    ))
}

/// `POST /api/projects/{slug}/memories`
async fn create_project_memory(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
    Json(body): Json<CreateMemoryRequest>,
) -> ApiResult<Response> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let clean_slug = require_project_exists(&state, &slug).await?;
    if !caller.reach(MemberRole::Contributor).includes(&clean_slug) {
        return Err(ApiError(BridgeError::Forbidden));
    }

    let is_admin = is_hub_owner_admin(&caller);
    let settings = state.store.get_memory_settings(&clean_slug).await?;

    let mut meta = body.meta;
    let (mut effective_recall, mut effective_confidence, effective_source) =
        resolve_create_governance(
            &caller,
            is_admin,
            body.recall,
            body.confidence,
            settings.require_pin_approval,
            &mut meta,
        )?;

    let kind = clean_opt(Some(body.kind)).unwrap_or_else(default_kind);
    let explicit_slug = clean_opt(body.slug);
    let spec = validate_memory_spec(
        explicit_slug.as_deref(),
        &body.title,
        &body.body,
        &kind,
        &body.concepts,
        &body.triggers,
        &body.scope,
        body.priority,
        &body.links,
        &meta,
    )?;

    let overflow_check = if effective_recall == MemoryRecallMode::Pinned
        && effective_confidence != MemoryConfidence::NeedsReview
    {
        let (_, check) =
            evaluate_project_pinned_budget(&state, &clean_slug, None, &spec.title, &spec.body)
                .await?;
        if check.exceeds_budget {
            effective_recall = MemoryRecallMode::Hidden;
            effective_confidence = MemoryConfidence::NeedsReview;
            mark_pinned_budget_staged_meta(&mut meta);
            Some(check)
        } else {
            None
        }
    } else {
        None
    };

    let demoted_ids = if effective_recall == MemoryRecallMode::Hidden {
        Vec::new()
    } else {
        check_supersedes_links(&state, &clean_slug, &spec.links, &caller, is_admin, None).await?
    };

    let final_slug = if explicit_slug.is_some() {
        explicit_slug
    } else {
        let base = slugify_memory_title(&spec.title);
        Some(resolve_auto_unique_slug(&state, &clean_slug, &base).await?)
    };

    let requester_id = caller.agent_id;
    let input = CreateProjectMemory {
        project_slug: clean_slug.clone(),
        slug: final_slug,
        title: body.title,
        body: body.body,
        recall: effective_recall,
        kind,
        concepts: body.concepts,
        triggers: body.triggers,
        scope: body.scope,
        priority: body.priority,
        source: effective_source,
        repo_path: None,
        author_id: requester_id.clone(),
        confidence: effective_confidence,
        links: body.links,
        meta,
    };

    let saved = state.store.create_memory(input).await?;
    if let Some(check) = overflow_check {
        let decision =
            stage_memory_for_budget_decision(&state, &clean_slug, &requester_id, saved, check)
                .await?;
        return Ok((StatusCode::CONFLICT, Json(decision.to_json())).into_response());
    }

    state
        .memory_engine
        .on_memory_mutated(&clean_slug, &saved.id, false)
        .await;
    for demoted_id in demoted_ids {
        state
            .memory_engine
            .on_memory_mutated(&clean_slug, &demoted_id, false)
            .await;
    }

    Ok((StatusCode::CREATED, Json(saved)).into_response())
}

// ---------------------------------------------------------------------------
// 3. PATCH /api/memories/{id}
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
struct UpdateMemoryRequest {
    #[serde(default)]
    slug: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default, alias = "recall_mode")]
    recall: Option<MemoryRecallMode>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    concepts: Option<Vec<String>>,
    #[serde(default)]
    triggers: Option<Vec<String>>,
    #[serde(default)]
    scope: Option<MemoryScope>,
    #[serde(default)]
    priority: Option<u8>,
    #[serde(default)]
    confidence: Option<MemoryConfidence>,
    #[serde(default)]
    links: Option<Vec<MemoryLink>>,
    #[serde(default)]
    meta: Option<BTreeMap<String, Value>>,
    #[serde(default)]
    approve_pin: Option<bool>,
}

impl UpdateMemoryRequest {
    fn has_non_override_fields(&self) -> bool {
        self.slug.is_some()
            || self.title.is_some()
            || self.body.is_some()
            || self.kind.is_some()
            || self.concepts.is_some()
            || self.triggers.is_some()
            || self.scope.is_some()
            || self.confidence.is_some()
            || self.links.is_some()
            || self.meta.is_some()
            || self.approve_pin.is_some()
    }
}

async fn ensure_repo_pinned_override_within_budget(
    state: &AppState,
    project_slug: &str,
    effective_memories: &[ProjectMemory],
    target: &ProjectMemory,
    next_recall: Option<MemoryRecallMode>,
) -> ApiResult<()> {
    let was_active_pinned = target.recall == MemoryRecallMode::Pinned
        && target.confidence != MemoryConfidence::NeedsReview;
    if next_recall != Some(MemoryRecallMode::Pinned) || was_active_pinned {
        return Ok(());
    }
    let settings = state.store.get_memory_settings(project_slug).await?;
    let check = evaluate_pinned_budget(
        effective_memories,
        Some(&target.id),
        &target.title,
        &target.body,
        settings.pinned_char_budget,
    );
    if check.exceeds_budget {
        return Err(ApiError(BridgeError::Conflict(format!(
            "pinning repository memory '{}' would exceed the pinned memory budget (~{} / {} tokens); demote or compact existing pinned memories first",
            target.slug, check.projected_tokens, check.budget_tokens
        ))));
    }
    Ok(())
}

async fn patch_repo_memory_override(
    state: &AppState,
    caller: &McpCaller,
    clean_id: &str,
    body: UpdateMemoryRequest,
) -> ApiResult<Json<ProjectMemory>> {
    require_hub_owner_admin(caller)?;
    let Some(rest) = clean_id.strip_prefix(REPO_ID_PREFIX) else {
        return Err(ApiError::bad_request("invalid repository memory id"));
    };
    let Some((raw_project, raw_mem_slug)) = rest.split_once(':') else {
        return Err(ApiError::bad_request(
            "repository memory id must have format 'repo:<project_slug>:<memory_slug>'",
        ));
    };
    let project_slug = raw_project.trim().to_ascii_lowercase();
    if project_slug.is_empty() || raw_mem_slug.trim().is_empty() {
        return Err(ApiError::bad_request(
            "repository memory id must include non-empty project and memory slugs",
        ));
    }
    if body.has_non_override_fields() {
        return Err(ApiError::bad_request(
            "cannot edit content of a repository-managed memory; only recall mode and priority overrides are supported",
        ));
    }
    if body.recall.is_none() && body.priority.is_none() {
        return Err(ApiError::bad_request(
            "provide recall or priority to override a repository-managed memory",
        ));
    }
    if let Some(p) = body.priority
        && p > MAX_MEMORY_PRIORITY
    {
        return Err(ApiError::bad_request(format!(
            "memory priority must be between 0 and {MAX_MEMORY_PRIORITY}"
        )));
    }

    let effective = state
        .memory_engine
        .load_effective_memories(&project_slug, &MemoryFilter::default(), false)
        .await?;
    let mut target = effective
        .memories
        .iter()
        .find(|m| m.id == clean_id && m.source == MemorySource::Repo)
        .cloned()
        .ok_or_else(|| ApiError::not_found(format!("repository memory '{clean_id}'")))?;
    let repo_path = target
        .repo_path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| ApiError::bad_request("repository memory is missing repo_path"))?
        .to_string();

    // Preserve any existing override field not included in this partial patch.
    let existing_override = state
        .store
        .list_repo_memory_overrides(&project_slug)
        .await?
        .into_iter()
        .find(|ov| ov.repo_path.trim() == repo_path);
    let next_recall = body
        .recall
        .or_else(|| existing_override.as_ref().and_then(|ov| ov.recall_mode));
    let next_priority = body
        .priority
        .or_else(|| existing_override.as_ref().and_then(|ov| ov.priority));

    ensure_repo_pinned_override_within_budget(
        state,
        &project_slug,
        &effective.memories,
        &target,
        next_recall,
    )
    .await?;

    state
        .store
        .upsert_repo_memory_override(UpsertRepoMemoryOverride {
            project_slug: project_slug.clone(),
            repo_path,
            recall_mode: next_recall,
            priority: next_priority,
            updated_by: caller.agent_id.clone(),
        })
        .await?;

    state
        .memory_engine
        .on_memory_mutated(&project_slug, clean_id, false)
        .await;

    if let Some(recall) = next_recall {
        target.recall = recall;
    }
    if let Some(priority) = next_priority {
        target.priority = priority;
    }
    Ok(Json(target))
}

struct ResolvedUpdateGovernance {
    recall: Option<MemoryRecallMode>,
    confidence: Option<MemoryConfidence>,
    meta: Option<BTreeMap<String, Value>>,
}

fn resolve_update_governance(
    caller: &McpCaller,
    is_admin: bool,
    existing: &ProjectMemory,
    body: &UpdateMemoryRequest,
) -> ApiResult<ResolvedUpdateGovernance> {
    if !is_admin {
        if body.approve_pin.is_some()
            || existing.recall == MemoryRecallMode::Pinned
            || body.recall == Some(MemoryRecallMode::Pinned)
            || !existing
                .author_id
                .trim()
                .eq_ignore_ascii_case(caller.agent_id.trim())
        {
            return Err(ApiError(BridgeError::Forbidden));
        }
        if let Some(conf) = body.confidence
            && conf != existing.confidence
        {
            return Err(ApiError(BridgeError::Forbidden));
        }
    }

    let mut next_meta = body.meta.clone();
    let (recall, confidence) = match body.approve_pin {
        Some(true) => {
            let mut merged = next_meta.unwrap_or_else(|| existing.meta.clone());
            clear_pinned_staging_meta(&mut merged);
            next_meta = Some(merged);
            (
                Some(MemoryRecallMode::Pinned),
                Some(MemoryConfidence::Confirmed),
            )
        }
        Some(false) => {
            let mut merged = next_meta.unwrap_or_else(|| existing.meta.clone());
            clear_pinned_staging_meta(&mut merged);
            next_meta = Some(merged);
            (
                Some(body.recall.unwrap_or(MemoryRecallMode::Ambient)),
                Some(body.confidence.unwrap_or(MemoryConfidence::Confirmed)),
            )
        }
        None => {
            if is_admin
                && body.recall.is_some()
                && (existing.meta.contains_key(REQUESTED_RECALL_META_KEY)
                    || existing.meta.contains_key(PINNED_BUDGET_BLOCKED_META_KEY)
                    || existing
                        .meta
                        .contains_key(PINNED_BUDGET_APPROVAL_ID_META_KEY))
            {
                let mut merged = next_meta.unwrap_or_else(|| existing.meta.clone());
                clear_pinned_staging_meta(&mut merged);
                next_meta = Some(merged);
            }
            let next_confidence = if is_admin
                && body.recall.is_some()
                && existing.confidence == MemoryConfidence::NeedsReview
            {
                Some(body.confidence.unwrap_or(MemoryConfidence::Confirmed))
            } else {
                body.confidence
            };
            (body.recall, next_confidence)
        }
    };
    Ok(ResolvedUpdateGovernance {
        recall,
        confidence,
        meta: next_meta,
    })
}

struct UpdateBudgetStagingContext<'a> {
    existing: &'a ProjectMemory,
    requester_id: &'a str,
    existing_approval_id: Option<&'a str>,
    effective_recall: MemoryRecallMode,
    effective_confidence: MemoryConfidence,
}

async fn maybe_stage_update_for_pinned_budget(
    state: &AppState,
    ctx: &UpdateBudgetStagingContext<'_>,
    next_meta: Option<&BTreeMap<String, Value>>,
    body: &UpdateMemoryRequest,
) -> ApiResult<Option<Response>> {
    let next_title = body.title.as_deref().unwrap_or(&ctx.existing.title);
    let next_body = body.body.as_deref().unwrap_or(&ctx.existing.body);
    let was_active_pinned = ctx.existing.recall == MemoryRecallMode::Pinned
        && ctx.existing.confidence != MemoryConfidence::NeedsReview;
    let needs_budget_check = ctx.effective_recall == MemoryRecallMode::Pinned
        && ctx.effective_confidence != MemoryConfidence::NeedsReview
        && (!was_active_pinned
            || body.approve_pin == Some(true)
            || estimate_memory_pinned_chars(next_title, next_body)
                > estimate_memory_pinned_chars(&ctx.existing.title, &ctx.existing.body));
    if !needs_budget_check {
        return Ok(None);
    }

    let (_, check) = evaluate_project_pinned_budget(
        state,
        &ctx.existing.project_slug,
        Some(&ctx.existing.id),
        next_title,
        next_body,
    )
    .await?;
    if !check.exceeds_budget {
        return Ok(None);
    }

    let mut staged_meta = next_meta
        .cloned()
        .unwrap_or_else(|| ctx.existing.meta.clone());
    mark_pinned_budget_staged_meta(&mut staged_meta);
    if let Some(existing_apr) = ctx.existing_approval_id {
        staged_meta.insert(
            PINNED_BUDGET_APPROVAL_ID_META_KEY.to_string(),
            Value::String(existing_apr.to_string()),
        );
    }
    let staged = state
        .store
        .update_memory(
            &ctx.existing.id,
            UpdateProjectMemory {
                slug: clean_opt(body.slug.clone()),
                title: body.title.clone(),
                body: body.body.clone(),
                recall: Some(MemoryRecallMode::Hidden),
                kind: clean_opt(body.kind.clone()),
                concepts: body.concepts.clone(),
                triggers: body.triggers.clone(),
                scope: body.scope.clone(),
                priority: body.priority,
                source: None,
                repo_path: None,
                confidence: Some(MemoryConfidence::NeedsReview),
                links: body.links.clone(),
                meta: Some(staged_meta),
                approve_pin: None,
            },
        )
        .await?;
    let decision = stage_memory_for_budget_decision(
        state,
        &ctx.existing.project_slug,
        ctx.requester_id,
        staged,
        check,
    )
    .await?;
    Ok(Some(
        (StatusCode::CONFLICT, Json(decision.to_json())).into_response(),
    ))
}

async fn apply_memory_update_and_notify(
    state: &AppState,
    existing: &ProjectMemory,
    patch: UpdateProjectMemory,
    demoted_ids: Vec<String>,
    existing_approval_id: Option<&str>,
) -> ApiResult<ProjectMemory> {
    let updated = state.store.update_memory(&existing.id, patch).await?;
    state
        .memory_engine
        .on_memory_mutated(&existing.project_slug, &updated.id, false)
        .await;
    for demoted_id in demoted_ids {
        state
            .memory_engine
            .on_memory_mutated(&existing.project_slug, &demoted_id, false)
            .await;
    }
    if (existing_approval_id.is_some()
        || existing.meta.contains_key(PINNED_BUDGET_BLOCKED_META_KEY))
        && updated.confidence != MemoryConfidence::NeedsReview
    {
        auto_cancel_pinned_budget_approvals(
            state,
            &existing.project_slug,
            &updated.id,
            existing_approval_id,
            "Resolved directly via PATCH /api/memories/{id}",
        )
        .await;
    }
    Ok(updated)
}

/// `PATCH /api/memories/{id}`
async fn update_project_memory(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(body): Json<UpdateMemoryRequest>,
) -> ApiResult<Response> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;

    let clean_id = id.trim().to_string();
    if clean_id.is_empty() {
        return Err(ApiError::bad_request("memory id must not be empty"));
    }
    if clean_id.starts_with(REPO_ID_PREFIX) {
        return Ok(patch_repo_memory_override(&state, &caller, &clean_id, body)
            .await?
            .into_response());
    }

    let Some(existing) = state.store.get_memory(&clean_id).await? else {
        // Answer missing IDs like forbidden for invited members and held turns so IDs cannot be
        // probed across projects.
        if caller.member.is_some() || caller.held_to.is_some() {
            return Err(ApiError(BridgeError::Forbidden));
        }
        return Err(ApiError::not_found(format!("project memory '{clean_id}'")));
    };
    if !caller
        .reach(MemberRole::Contributor)
        .includes(&existing.project_slug)
    {
        return Err(ApiError(BridgeError::Forbidden));
    }

    let is_admin = is_hub_owner_admin(&caller);
    let existing_approval_id = existing
        .meta
        .get(PINNED_BUDGET_APPROVAL_ID_META_KEY)
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let ResolvedUpdateGovernance {
        recall,
        confidence,
        meta: next_meta,
    } = resolve_update_governance(&caller, is_admin, &existing, &body)?;
    let effective_recall = recall.unwrap_or(existing.recall);
    let effective_confidence = confidence.unwrap_or(existing.confidence);

    if let Some(staged_resp) = maybe_stage_update_for_pinned_budget(
        &state,
        &UpdateBudgetStagingContext {
            existing: &existing,
            requester_id: &caller.agent_id,
            existing_approval_id: existing_approval_id.as_deref(),
            effective_recall,
            effective_confidence,
        },
        next_meta.as_ref(),
        &body,
    )
    .await?
    {
        return Ok(staged_resp);
    }

    let effective_links = body.links.as_deref().unwrap_or(&existing.links);
    let demoted_ids = if effective_recall == MemoryRecallMode::Hidden {
        Vec::new()
    } else {
        check_supersedes_links(
            &state,
            &existing.project_slug,
            effective_links,
            &caller,
            is_admin,
            Some(&existing.id),
        )
        .await?
    };

    let patch = UpdateProjectMemory {
        slug: clean_opt(body.slug),
        title: body.title,
        body: body.body,
        recall,
        kind: clean_opt(body.kind),
        concepts: body.concepts,
        triggers: body.triggers,
        scope: body.scope,
        priority: body.priority,
        source: None,
        repo_path: None,
        confidence,
        links: body.links,
        meta: next_meta,
        approve_pin: body.approve_pin,
    };

    let updated = apply_memory_update_and_notify(
        &state,
        &existing,
        patch,
        demoted_ids,
        existing_approval_id.as_deref(),
    )
    .await?;
    Ok(Json(updated).into_response())
}

// ---------------------------------------------------------------------------
// 4. DELETE /api/memories/{id}
// ---------------------------------------------------------------------------

/// `DELETE /api/memories/{id}` (Hub owner/admin only; refuses repository-managed memories).
async fn delete_project_memory(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_hub_owner_admin(&caller)?;

    let clean_id = id.trim().to_string();
    if clean_id.is_empty() {
        return Err(ApiError::bad_request("memory id must not be empty"));
    }
    if clean_id.starts_with(REPO_ID_PREFIX) {
        return Err(ApiError::bad_request(
            "cannot delete a repository-managed memory; remove the file under .bridge/memory/ in git or set its recall mode to hidden",
        ));
    }

    let project_slug = state.store.delete_memory(&clean_id).await?;
    state
        .memory_engine
        .on_memory_mutated(&project_slug, &clean_id, true)
        .await;
    auto_cancel_pinned_budget_approvals(
        &state,
        &project_slug,
        &clean_id,
        None,
        "Staged memory was deleted",
    )
    .await;

    Ok(Json(json!({
        "deleted": true,
        "memory_id": clean_id,
        "project_slug": project_slug,
    })))
}

// ---------------------------------------------------------------------------
// 5 & 6. GET & PATCH /api/projects/{slug}/memories/settings
// ---------------------------------------------------------------------------

/// `GET /api/projects/{slug}/memories/settings`
async fn get_memory_settings(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
) -> ApiResult<Json<ProjectMemorySettings>> {
    let caller = extract_caller(caller_ext)?;
    let clean_slug = require_project_exists(&state, &slug).await?;
    if !caller.reach(MemberRole::Viewer).includes(&clean_slug) {
        return Err(ApiError(BridgeError::Forbidden));
    }
    let settings = state.store.get_memory_settings(&clean_slug).await?;
    Ok(Json(settings))
}

/// `PATCH /api/projects/{slug}/memories/settings` (Hub owner/admin only).
async fn update_memory_settings(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
    Json(patch): Json<UpdateProjectMemorySettings>,
) -> ApiResult<Json<ProjectMemorySettings>> {
    let caller = extract_caller(caller_ext)?;
    require_hub_owner_admin(&caller)?;
    let clean_slug = require_project_exists(&state, &slug).await?;

    let before = state.store.get_memory_settings(&clean_slug).await?;
    let _ = apply_memory_settings_patch(before.clone(), &patch)?;
    let saved = state
        .store
        .upsert_memory_settings(&clean_slug, patch)
        .await?;

    if saved.mirror_to_disk && !before.mirror_to_disk {
        match state
            .store
            .list_memories(MemoryFilter {
                project_slug: Some(clean_slug.clone()),
                ..MemoryFilter::default()
            })
            .await
        {
            Ok(memories) => {
                if let Err(err) =
                    sync_project_mirror(state.memory_engine.data_dir(), &clean_slug, &memories)
                {
                    warn!(
                        project = %clean_slug,
                        error = %err,
                        "failed to sync project memory disk mirror after enabling mirror_to_disk"
                    );
                }
            }
            Err(err) => {
                warn!(
                    project = %clean_slug,
                    error = %err,
                    "failed to list memories for disk mirror sync after enabling mirror_to_disk"
                );
            }
        }
    }

    if saved.embedding_provider != before.embedding_provider
        || saved.embedding_model != before.embedding_model
    {
        state
            .memory_engine
            .vector_cache()
            .invalidate_project(&clean_slug);
        state.memory_engine.notify_embedder();
    }

    Ok(Json(saved))
}

// ---------------------------------------------------------------------------
// 6b. POST /api/projects/{slug}/memories/pinned-budget/resolve
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct ResolvePinnedBudgetBody {
    memory_id: String,
    action: String,
    #[serde(default)]
    evict_memory_ids: Vec<String>,
}

/// `POST /api/projects/{slug}/memories/pinned-budget/resolve` (Hub owner/admin only).
async fn resolve_pinned_budget(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
    Json(body): Json<ResolvePinnedBudgetBody>,
) -> ApiResult<Json<ResolvePinnedBudgetResponse>> {
    let caller = extract_caller(caller_ext)?;
    require_hub_owner_admin(&caller)?;
    let clean_slug = require_project_exists(&state, &slug).await?;

    let action = PinnedBudgetAction::from_str(&body.action)?;
    let response = resolve_pinned_budget_overflow(
        &state,
        &clean_slug,
        &body.memory_id,
        action,
        &body.evict_memory_ids,
        true,
    )
    .await?;
    Ok(Json(response))
}

// ---------------------------------------------------------------------------
// 7. POST /api/projects/{slug}/memories/recall
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
struct RecallMemoriesBody {
    #[serde(default)]
    query: String,
    #[serde(default)]
    concepts: Vec<String>,
    #[serde(default)]
    kinds: Vec<String>,
    #[serde(default)]
    recall_modes: Option<Vec<MemoryRecallMode>>,
    #[serde(default)]
    agent_id: Option<String>,
    #[serde(default)]
    mode: Option<SkillMode>,
    #[serde(default)]
    touched_paths: Vec<String>,
    #[serde(default)]
    known_pinned_revision: Option<String>,
    #[serde(default)]
    recently_injected_ids: Vec<String>,
    #[serde(default)]
    run_id: Option<String>,
    #[serde(default, alias = "top_k_override")]
    top_k: Option<usize>,
    #[serde(default, alias = "min_similarity_override")]
    min_similarity: Option<f64>,
    #[serde(default)]
    record_telemetry: bool,
    #[serde(default)]
    include_hidden: bool,
}

/// `POST /api/projects/{slug}/memories/recall`
async fn recall_project_memories(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
    Json(body): Json<RecallMemoriesBody>,
) -> ApiResult<Json<MemoryRecallResponse>> {
    let caller = extract_caller(caller_ext)?;
    let clean_slug = require_project_exists(&state, &slug).await?;
    if !caller.reach(MemberRole::Viewer).includes(&clean_slug) {
        return Err(ApiError(BridgeError::Forbidden));
    }

    let is_admin = is_hub_owner_admin(&caller);
    if body.include_hidden && !is_admin {
        return Err(ApiError(BridgeError::Forbidden));
    }

    let agent_id = clean_opt(body.agent_id);
    let run_id = clean_opt(body.run_id);

    if body.record_telemetry {
        require_write(&caller)?;
        if !caller.reach(MemberRole::Contributor).includes(&clean_slug) {
            return Err(ApiError(BridgeError::Forbidden));
        }
        if !is_admin
            && let Some(ref aid) = agent_id
            && !aid.eq_ignore_ascii_case(caller.agent_id.trim())
        {
            return Err(ApiError(BridgeError::Forbidden));
        }
        if let Some(ref rid) = run_id {
            match state.store.get_dispatch_run(rid).await? {
                Some(run) => {
                    if !run.project_slug.eq_ignore_ascii_case(&clean_slug) {
                        return Err(ApiError(BridgeError::Forbidden));
                    }
                    if !is_admin {
                        if caller.member.is_some()
                            && run.scope_key.trim().starts_with(SUBAGENT_CHANNEL_PREFIX)
                        {
                            return Err(ApiError(BridgeError::Forbidden));
                        }
                        if !run
                            .agent_id
                            .trim()
                            .eq_ignore_ascii_case(caller.agent_id.trim())
                        {
                            return Err(ApiError(BridgeError::Forbidden));
                        }
                    }
                }
                None if !is_admin => return Err(ApiError(BridgeError::Forbidden)),
                None => {}
            }
        }
    }

    let request = RecallRequest {
        project_slug: clean_slug,
        query: body.query,
        concepts: body.concepts,
        kinds: body.kinds,
        recall_modes: body.recall_modes,
        agent_id,
        mode: body.mode,
        touched_paths: body.touched_paths,
        known_pinned_revision: clean_opt(body.known_pinned_revision),
        recently_injected_ids: body.recently_injected_ids,
        run_id,
        top_k_override: body.top_k,
        min_similarity_override: body.min_similarity,
        record_telemetry: body.record_telemetry,
        refresh_repo_origin: false,
        include_hidden: body.include_hidden && is_admin,
    };

    let response = state.memory_engine.recall(&request).await?;
    Ok(Json(response))
}

// ---------------------------------------------------------------------------
// 8. POST /api/projects/{slug}/memories/reindex
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
struct ReindexMemoriesResponse {
    project_slug: String,
    embedded: usize,
    failed: usize,
    embedding_status: MemoryEmbeddingStatus,
    status: MemoryEmbeddingStatus,
}

/// `POST /api/projects/{slug}/memories/reindex` (Hub owner/admin only).
async fn reindex_project_memories(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
) -> ApiResult<Json<ReindexMemoriesResponse>> {
    let caller = extract_caller(caller_ext)?;
    require_hub_owner_admin(&caller)?;
    let clean_slug = require_project_exists(&state, &slug).await?;

    let summary = state.memory_engine.reindex_project(&clean_slug).await?;
    Ok(Json(ReindexMemoriesResponse {
        project_slug: clean_slug,
        embedded: summary.embedded,
        failed: summary.failed,
        embedding_status: summary.status.clone(),
        status: summary.status,
    }))
}

// ---------------------------------------------------------------------------
// 9 & 10. GET /export & POST /import
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
struct ExportMemoriesQuery {
    #[serde(default)]
    include_hidden: Option<bool>,
}

#[derive(Debug, Serialize)]
struct ExportMemoriesResponse {
    project_slug: String,
    files: Vec<MemoryExportFile>,
}

/// `GET /api/projects/{slug}/memories/export`
async fn export_memories(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
    Query(query): Query<ExportMemoriesQuery>,
) -> ApiResult<Json<ExportMemoriesResponse>> {
    let caller = extract_caller(caller_ext)?;
    let clean_slug = require_project_exists(&state, &slug).await?;
    if !caller.reach(MemberRole::Viewer).includes(&clean_slug) {
        return Err(ApiError(BridgeError::Forbidden));
    }

    let is_admin = is_hub_owner_admin(&caller);
    if !is_admin && query.include_hidden == Some(true) {
        return Err(ApiError(BridgeError::Forbidden));
    }
    let include_hidden = is_admin && query.include_hidden.unwrap_or(false);
    let files = export_project_memories(state.store.as_ref(), &clean_slug, include_hidden).await?;

    Ok(Json(ExportMemoriesResponse {
        project_slug: clean_slug,
        files,
    }))
}

#[derive(Debug, Deserialize)]
struct ImportMemoriesRequest {
    files: Vec<MemoryExportFile>,
    #[serde(default, alias = "overwrite_existing")]
    overwrite: bool,
}

#[derive(Debug, Serialize)]
struct ImportMemoriesResponse {
    project_slug: String,
    imported: usize,
    created: usize,
    updated: usize,
    skipped: usize,
    staged: usize,
    skipped_slugs: Vec<String>,
    staged_approval_ids: Vec<String>,
    errors: Vec<String>,
    memories: Vec<ProjectMemory>,
}

/// `POST /api/projects/{slug}/memories/import` (Hub owner/admin only).
async fn import_memories(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
    Json(body): Json<ImportMemoriesRequest>,
) -> ApiResult<Json<ImportMemoriesResponse>> {
    let caller = extract_caller(caller_ext)?;
    require_hub_owner_admin(&caller)?;
    let clean_slug = require_project_exists(&state, &slug).await?;

    if body.files.is_empty() {
        return Err(ApiError::bad_request("files list must not be empty"));
    }
    if body.files.len() > MAX_REPO_MEMORY_FILES {
        return Err(ApiError::bad_request(format!(
            "cannot import more than {MAX_REPO_MEMORY_FILES} memory files at once"
        )));
    }

    let outcome = import_project_memories_with_budget(
        &state,
        &clean_slug,
        &body.files,
        &caller.agent_id,
        body.overwrite,
    )
    .await?;

    let created = outcome.created.len();
    let updated = outcome.updated.len();
    let skipped = outcome.skipped.len();
    let staged = outcome.staged_approval_ids.len();
    let mut memories = Vec::with_capacity(created + updated);
    memories.extend(outcome.created);
    memories.extend(outcome.updated);

    Ok(Json(ImportMemoriesResponse {
        project_slug: clean_slug,
        imported: created,
        created,
        updated,
        skipped,
        staged,
        skipped_slugs: outcome.skipped,
        staged_approval_ids: outcome.staged_approval_ids,
        errors: outcome.errors,
        memories,
    }))
}

// ---------------------------------------------------------------------------
// 11. GET /api/runs/{id}/memories
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
struct RunMemoriesResponse {
    run_id: String,
    project_slug: String,
    memories: Vec<MemoryRecallLogEntry>,
}

/// `GET /api/runs/{id}/memories`
///
/// Subagent runs (`scope_key` starting with `subagent:`) are strictly restricted to the Hub
/// owner/admin; regular runs are readable by any authorized project viewer.
async fn list_run_memories(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<RunMemoriesResponse>> {
    let caller = extract_caller(caller_ext)?;
    let clean_id = id.trim();
    if clean_id.is_empty() {
        return Err(ApiError::bad_request("run id must not be empty"));
    }

    let Some(run) = state.store.get_dispatch_run(clean_id).await? else {
        if caller.member.is_some() {
            return Err(ApiError(BridgeError::Forbidden));
        }
        return Err(ApiError::not_found(format!("dispatch run '{clean_id}'")));
    };

    if run.scope_key.trim().starts_with(SUBAGENT_CHANNEL_PREFIX) && !is_hub_owner_admin(&caller) {
        return Err(ApiError(BridgeError::Forbidden));
    }

    if !caller.reach(MemberRole::Viewer).includes(&run.project_slug) {
        return Err(ApiError(BridgeError::Forbidden));
    }

    let memories = state.store.list_run_memory_recalls(&run.id).await?;
    Ok(Json(RunMemoriesResponse {
        run_id: run.id,
        project_slug: run.project_slug,
        memories,
    }))
}

// ---------------------------------------------------------------------------
// 12. POST /api/projects/{slug}/memories/{memory_id}/promote-to-skill
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PromotePlaybookMode {
    #[default]
    Preview,
    CreateAdminSkill,
}

#[derive(Debug, Default, Deserialize)]
struct PromoteMemoryToSkillRequest {
    #[serde(default)]
    mode: PromotePlaybookMode,
    #[serde(default)]
    skill_name: Option<String>,
    #[serde(default)]
    modes: Option<Vec<SkillMode>>,
    #[serde(default)]
    extra_must_not_fire: Vec<SkillEvalCase>,
}

#[derive(Debug, Serialize)]
struct PromoteMemoryToSkillResponse {
    mode: PromotePlaybookMode,
    skill: Option<ProjectSkill>,
    markdown: String,
    suggested_repo_path: String,
    eval_count: usize,
    memory: Option<ProjectMemory>,
}

async fn annotate_promoted_memory(
    state: &AppState,
    clean_slug: &str,
    memory: &ProjectMemory,
    created_skill: &ProjectSkill,
    suggested_repo_path: &str,
) -> ApiResult<ProjectMemory> {
    let mut next_meta = memory.meta.clone();
    next_meta.insert(
        "promoted_skill_id".to_string(),
        Value::String(created_skill.id.clone()),
    );
    next_meta.insert(
        "promoted_skill_path".to_string(),
        Value::String(suggested_repo_path.to_string()),
    );
    next_meta.insert(
        "promoted_at".to_string(),
        Value::String(jiff::Timestamp::now().to_string()),
    );

    let mut next_links = memory.links.clone();
    let evidence_target = format!("skill:{}", created_skill.id);
    let already_linked = next_links.iter().any(|link| {
        link.rel == MemoryLinkRel::Evidence && link.target.eq_ignore_ascii_case(&evidence_target)
    });
    if !already_linked && next_links.len() < MAX_MEMORY_LINKS {
        next_links.push(MemoryLink {
            rel: MemoryLinkRel::Evidence,
            target: evidence_target,
        });
    }

    let updated = state
        .store
        .update_memory(
            &memory.id,
            UpdateProjectMemory {
                links: Some(next_links),
                meta: Some(next_meta),
                ..UpdateProjectMemory::default()
            },
        )
        .await?;
    state
        .memory_engine
        .on_memory_mutated(clean_slug, &updated.id, false)
        .await;
    Ok(updated)
}

/// `POST /api/projects/{slug}/memories/{memory_id}/promote-to-skill` (Hub owner/admin only).
///
/// Converts a non-hidden, confirmed/inferred memory (typically a `playbook`) into either a
/// preview `SKILL.md` v2 draft (`mode = "preview"`) or a live triggered admin skill
/// (`mode = "create_admin_skill"`), annotating the source memory with `meta.promoted_skill_id`,
/// `meta.promoted_skill_path`, `meta.promoted_at`, and an `evidence` link.
async fn promote_memory_to_skill(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path((slug, memory_id)): Path<(String, String)>,
    Json(body): Json<PromoteMemoryToSkillRequest>,
) -> ApiResult<(StatusCode, Json<PromoteMemoryToSkillResponse>)> {
    let caller = extract_caller(caller_ext)?;
    require_hub_owner_admin(&caller)?;
    let clean_slug = require_project_exists(&state, &slug).await?;
    let clean_id = memory_id.trim();
    if clean_id.is_empty() {
        return Err(ApiError::bad_request("memory_id must not be empty"));
    }

    let memory = if let Some(mem) = state.store.get_memory(clean_id).await? {
        mem
    } else {
        let filter = MemoryFilter {
            project_slug: Some(clean_slug.clone()),
            exclude_hidden: false,
            ..MemoryFilter::default()
        };
        let effective = state
            .memory_engine
            .load_effective_memories(&clean_slug, &filter, false)
            .await?;
        effective
            .memories
            .into_iter()
            .find(|m| m.id == clean_id)
            .ok_or_else(|| ApiError::not_found(format!("memory '{clean_id}'")))?
    };
    if !memory.project_slug.eq_ignore_ascii_case(&clean_slug) {
        return Err(ApiError::not_found(format!(
            "memory '{clean_id}' in project '{clean_slug}'"
        )));
    }
    if memory.recall == MemoryRecallMode::Hidden {
        return Err(ApiError::bad_request(
            "cannot promote a hidden memory into a skill",
        ));
    }
    if memory.confidence == MemoryConfidence::NeedsReview {
        return Err(ApiError::bad_request(
            "cannot promote a needs_review memory into a skill; review and confirm it first",
        ));
    }

    let skill_name_override = clean_opt(body.skill_name);
    let mut draft = build_skill_from_playbook(
        &memory,
        skill_name_override.as_deref(),
        body.modes,
        &body.extra_must_not_fire,
    )?;

    match body.mode {
        PromotePlaybookMode::Preview => Ok((
            StatusCode::OK,
            Json(PromoteMemoryToSkillResponse {
                mode: PromotePlaybookMode::Preview,
                skill: None,
                markdown: draft.markdown,
                suggested_repo_path: draft.suggested_repo_path,
                eval_count: draft.eval_count,
                memory: Some(memory),
            }),
        )),
        PromotePlaybookMode::CreateAdminSkill => {
            draft.create_input.project_slug.clone_from(&clean_slug);
            draft.create_input.created_by.clone_from(&caller.agent_id);
            let created_skill = state.store.create_project_skill(draft.create_input).await?;
            state.skill_engine.on_skill_mutated(Some(&clean_slug));
            let updated_memory = if memory.source == MemorySource::Repo {
                memory
            } else {
                annotate_promoted_memory(
                    &state,
                    &clean_slug,
                    &memory,
                    &created_skill,
                    &draft.suggested_repo_path,
                )
                .await?
            };

            Ok((
                StatusCode::CREATED,
                Json(PromoteMemoryToSkillResponse {
                    mode: PromotePlaybookMode::CreateAdminSkill,
                    skill: Some(created_skill),
                    markdown: draft.markdown,
                    suggested_repo_path: draft.suggested_repo_path,
                    eval_count: draft.eval_count,
                    memory: Some(updated_memory),
                }),
            ))
        }
    }
}
