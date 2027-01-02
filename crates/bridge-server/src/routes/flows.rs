//! REST and Webhook handlers for Bridge Flows (`/api/flows/*`).
//!
//! Every route registered in [`routes`] has a matching RBAC rule in `crate::access::ROUTE_ACCESS`.

use std::collections::BTreeMap;

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Extension, Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use bridge_core::{
    AgentRole, BlockCategory, BlockKind, BlockLayer, BridgeError, CreateFlowDraftInput,
    CreateFlowFixProposalInput, CreateFlowFixtureInput, CreateThread, CrystallizeReadiness,
    DEFAULT_CRYSTALLIZE_MIN_SAMPLES, DiagnosticSeverity, DraftActorKind, DraftBlockPromoteTarget,
    FLOW_DRAFT_EDIT_EXTERNAL_REF_PREFIX, FLOW_SCHEMA_V1, FlowConcurrencyConfig, FlowDraftStatus,
    FlowFixProposalStatus, FlowLimitsConfig, FlowListFilter, FlowPack, FlowPackImportResult,
    FlowRegistry, FlowRunFilter, FlowRunState, FlowSource, FlowSpec, FlowTriggerSpec, MemberRole,
    MessageSource, PostMessage, SYSTEM_AUTHOR_ID, THREAD_CATEGORY_FLOWS, THREAD_TAG_FLOW_DRAFT,
    UpdateFlowFixProposalInput, UpdateFlowRunInput, UpsertFlowBlockInput, UpsertFlowInput,
    apply_flow_patch, diff_flow_runs, export_flow_pack, find_step, format_canvas_edit_note,
    format_fix_proposal_marker, now_rfc3339, parse_block_markdown, parse_flow_yaml,
    render_block_markdown, render_flow_yaml, thread_channel, validate_flow_pack,
    validate_flow_spec,
};
use bridge_mcp::{McpCaller, normalize_flow_patch_ops};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::auth::require_admin;
use crate::error::{ApiError, ApiResult};
use crate::flows::{
    CrystallizeBlockOptions, DebugRunRequest, DryRunDraftOptions, RunOptions, debug_failed_run,
    handle_webhook,
};
use crate::routes::{clean_opt, extract_caller};
use crate::state::AppState;

/// Mounts all `/api/flows/*` routes.
pub fn routes() -> Router<AppState> {
    Router::new()
        // Flows CRUD, toggle, clone & execute
        .route("/api/flows", get(list_flows).post(upsert_flow))
        // Blocks catalog, testing & crystallization (static prefix before `{id}`)
        .route("/api/flows/blocks", get(list_blocks).post(upsert_block))
        .route("/api/flows/blocks/test", post(test_block))
        .route("/api/flows/blocks/{id}", delete(delete_block))
        .route(
            "/api/flows/blocks/{id}/crystallize-info",
            get(get_block_crystallize_info),
        )
        .route(
            "/api/flows/blocks/{id}/crystallize",
            post(crystallize_block),
        )
        .route(
            "/api/flows/blocks/{id}/uncrystallize",
            post(uncrystallize_block),
        )
        // Conversational Drafts
        .route("/api/flows/drafts", get(list_drafts).post(create_draft))
        .route("/api/flows/drafts/{draft_id}", get(get_draft))
        .route("/api/flows/drafts/{draft_id}/patch", post(patch_draft))
        .route("/api/flows/drafts/{draft_id}/dry-run", post(dry_run_draft))
        .route(
            "/api/flows/drafts/{draft_id}/last-event",
            get(get_draft_last_event),
        )
        .route(
            "/api/flows/drafts/{draft_id}/test-fixtures",
            post(run_draft_fixtures),
        )
        .route("/api/flows/drafts/{draft_id}/publish", post(publish_draft))
        .route("/api/flows/drafts/{draft_id}/discard", post(discard_draft))
        // Execution history, Run Diff, Replay Stepper, Approval resume, Cancel, Debug & Proposals
        .route("/api/flows/runs", get(list_runs))
        .route("/api/flows/runs/diff", get(diff_runs))
        .route("/api/flows/runs/{run_id}", get(get_run))
        .route("/api/flows/runs/{run_id}/replay", post(replay_run))
        .route("/api/flows/runs/{run_id}/approve", post(approve_run))
        .route("/api/flows/runs/{run_id}/cancel", post(cancel_run))
        .route("/api/flows/runs/{run_id}/debug", post(debug_run))
        .route("/api/flows/runs/{run_id}/proposals", post(create_proposal))
        // Fix Proposals
        .route("/api/flows/proposals/{id}", get(get_proposal))
        .route("/api/flows/proposals/{id}/dry-run", post(dry_run_proposal))
        .route("/api/flows/proposals/{id}/apply", post(apply_proposal))
        // Pinned Fixtures & Shareable Flow Packs (static prefixes before `{id}`)
        .route(
            "/api/flows/fixtures/{fixture_id}",
            delete(delete_flow_fixture),
        )
        .route("/api/flows/packs/import", post(import_flow_pack))
        // Webhooks
        .route(
            "/api/flows/webhooks/{project}/{hook_id}",
            post(receive_webhook),
        )
        // Parameterized Flow routes
        .route(
            "/api/flows/{id}",
            get(get_flow).put(update_flow).delete(delete_flow),
        )
        .route("/api/flows/{id}/toggle", post(toggle_flow))
        .route("/api/flows/{id}/clone", post(clone_flow))
        .route("/api/flows/{id}/run", post(run_flow))
        .route("/api/flows/{id}/last-event", get(get_flow_last_event))
        .route(
            "/api/flows/{id}/fixtures",
            get(list_flow_fixtures).post(create_flow_fixture),
        )
        .route("/api/flows/{id}/test-fixtures", post(run_flow_fixtures))
        .route("/api/flows/{id}/pack", get(export_flow_pack_route))
}

fn require_hub_owner(caller: &McpCaller) -> ApiResult<()> {
    if caller.member.is_some() {
        return Err(BridgeError::Forbidden.into());
    }
    Ok(())
}

async fn resolve_project_slug(state: &AppState, explicit: Option<String>) -> ApiResult<String> {
    if let Some(slug) = clean_opt(explicit) {
        return Ok(slug.to_ascii_lowercase());
    }
    let projects = state.store.list_projects().await?;
    if let Some(first) = projects.first() {
        return Ok(first.slug.clone());
    }
    Err(ApiError::bad_request("project_slug is required"))
}

async fn resolve_project_slug_for_caller(
    state: &AppState,
    caller: &McpCaller,
    role: MemberRole,
    explicit: Option<String>,
) -> ApiResult<Option<String>> {
    if let Some(slug) = clean_opt(explicit) {
        return Ok(Some(slug.to_ascii_lowercase()));
    }
    let reach = caller.reach(role);
    let projects = state.store.list_projects().await?;
    Ok(projects
        .into_iter()
        .find(|p| reach.includes(&p.slug))
        .map(|p| p.slug))
}

// ---------------------------------------------------------------------------
// Flows CRUD + Toggle + Clone + Run
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
struct ListFlowsQuery {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
    #[serde(default)]
    filter: Option<String>,
}

async fn list_flows(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<ListFlowsQuery>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    let filter = query
        .filter
        .as_deref()
        .map_or(Ok(FlowListFilter::All), str::parse)?;
    let Some(slug) =
        resolve_project_slug_for_caller(&state, &caller, MemberRole::Viewer, query.project).await?
    else {
        return Ok(Json(json!({
            "project_slug": Value::Null,
            "filter": filter.as_str(),
            "flows": [],
            "drafts": [],
            "counts": {
                "all": 0,
                "user": 0,
                "builtin": 0,
                "needs_you": 0,
            }
        })));
    };
    if !caller.reach(MemberRole::Viewer).includes(&slug) {
        return Err(BridgeError::Forbidden.into());
    }
    let all_flows = state.store.list_flows(&slug, FlowListFilter::All).await?;
    let user_count = all_flows
        .iter()
        .filter(|f| f.source == FlowSource::User)
        .count();
    let builtin_count = all_flows
        .iter()
        .filter(|f| matches!(f.source, FlowSource::Builtin | FlowSource::LegacyAutopilot))
        .count();
    let flows: Vec<_> = match filter {
        FlowListFilter::All => all_flows,
        FlowListFilter::User => all_flows
            .into_iter()
            .filter(|f| f.source == FlowSource::User)
            .collect(),
        FlowListFilter::Builtin => all_flows
            .into_iter()
            .filter(|f| matches!(f.source, FlowSource::Builtin | FlowSource::LegacyAutopilot))
            .collect(),
    };
    let drafts = state.store.list_active_flow_drafts(&slug).await?;
    let needs_you = state.store.count_needs_you_flows(Some(&slug)).await?;
    Ok(Json(json!({
        "project_slug": slug,
        "filter": filter.as_str(),
        "flows": flows,
        "drafts": drafts,
        "counts": {
            "all": user_count + builtin_count,
            "user": user_count,
            "builtin": builtin_count,
            "needs_you": needs_you.total,
        }
    })))
}

#[derive(Debug, Default, Deserialize)]
struct ProjectOnlyQuery {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
}

async fn get_flow(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<ProjectOnlyQuery>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    let slug = resolve_project_slug_for_caller(&state, &caller, MemberRole::Viewer, query.project)
        .await?
        .ok_or_else(|| ApiError::bad_request("project_slug is required"))?;
    if !caller.reach(MemberRole::Viewer).includes(&slug) {
        return Err(BridgeError::Forbidden.into());
    }
    let flow = state
        .store
        .get_flow(&slug, id.trim())
        .await?
        .ok_or_else(|| ApiError::not_found(format!("flow '{}'", id.trim())))?;
    Ok(Json(json!({ "flow": flow })))
}

#[derive(Debug, Default, Deserialize)]
struct UpsertFlowBody {
    #[serde(default, alias = "project")]
    project_slug: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    spec: Option<FlowSpec>,
    #[serde(default)]
    spec_yaml: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
}

async fn upsert_flow(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<UpsertFlowBody>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let slug = resolve_project_slug(&state, body.project_slug.clone()).await?;
    if state.store.get_project(&slug).await?.is_none() {
        return Err(BridgeError::NotFound(format!("project '{slug}'")).into());
    }
    let explicit_id = body.id.clone();
    let flow = save_flow_from_body(
        &state,
        &slug,
        explicit_id.as_deref(),
        body,
        &caller.agent_id,
    )
    .await?;
    Ok((StatusCode::CREATED, Json(json!({ "flow": flow }))))
}

async fn update_flow(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<UpsertFlowBody>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let slug = resolve_project_slug(&state, body.project_slug.clone()).await?;
    if state.store.get_project(&slug).await?.is_none() {
        return Err(BridgeError::NotFound(format!("project '{slug}'")).into());
    }
    let flow = save_flow_from_body(&state, &slug, Some(id.trim()), body, &caller.agent_id).await?;
    Ok(Json(json!({ "flow": flow })))
}

async fn save_flow_from_body(
    state: &AppState,
    slug: &str,
    path_id: Option<&str>,
    body: UpsertFlowBody,
    actor_id: &str,
) -> ApiResult<bridge_core::FlowRecord> {
    let mut spec = match (body.spec, body.spec_yaml.as_deref()) {
        (Some(spec), _) => spec,
        (None, Some(yaml)) => parse_flow_yaml(yaml)?,
        (None, None) => {
            if let Some(id) = path_id
                && let Some(existing) = state.store.get_flow(slug, id).await?
            {
                existing.spec
            } else {
                return Err(ApiError::bad_request(
                    "either 'spec' or 'spec_yaml' is required",
                ));
            }
        }
    };

    if let Some(id) = path_id
        .or(body.id.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        spec.id = id.to_string();
    } else if spec.id.trim().is_empty() {
        spec.id = format!("flow-{}", &Uuid::new_v4().simple().to_string()[..8]);
    }
    if let Some(name) = body
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        spec.name = name.to_string();
    }
    if let Some(desc) = body.description.as_deref() {
        spec.description = desc.trim().to_string();
    }
    if let Some(enabled) = body.enabled {
        spec.enabled = enabled;
    }
    spec.project_slug = Some(slug.to_string());
    let spec_yaml = body.spec_yaml.unwrap_or(render_flow_yaml(&spec)?);
    let flow = state
        .store
        .upsert_flow(UpsertFlowInput {
            id: Some(spec.id.clone()),
            project_slug: slug.to_string(),
            name: Some(spec.name.clone()),
            description: Some(spec.description.clone()),
            spec_yaml: Some(spec_yaml),
            spec,
            source: FlowSource::User,
            builtin_id: None,
            enabled: body.enabled,
            created_by: actor_id.to_string(),
        })
        .await?;
    Ok(flow)
}

async fn delete_flow(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<ProjectOnlyQuery>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let slug = resolve_project_slug(&state, query.project).await?;
    let deleted = state.store.delete_flow(&slug, id.trim()).await?;
    Ok(Json(json!({
        "deleted": deleted,
        "id": id.trim(),
        "project_slug": slug,
    })))
}

#[derive(Debug, Default, Deserialize)]
struct ToggleFlowBody {
    #[serde(default, alias = "project")]
    project_slug: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
}

async fn toggle_flow(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<ProjectOnlyQuery>,
    body: Option<Json<ToggleFlowBody>>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let body = body.map_or_default(|Json(b)| b);
    let slug = resolve_project_slug(&state, body.project_slug.or(query.project)).await?;
    let enabled = if let Some(v) = body.enabled {
        v
    } else {
        let current = state
            .store
            .get_flow(&slug, id.trim())
            .await?
            .ok_or_else(|| ApiError::not_found(format!("flow '{}'", id.trim())))?;
        !current.enabled
    };
    let flow = state
        .store
        .set_flow_enabled(&slug, id.trim(), enabled)
        .await?;
    Ok(Json(json!({ "flow": flow })))
}

#[derive(Debug, Default, Deserialize)]
struct CloneFlowBody {
    #[serde(default, alias = "project")]
    project_slug: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    new_id: Option<String>,
}

async fn clone_flow(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(id): AxumPath<String>,
    body: Option<Json<CloneFlowBody>>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let body = body.map_or_default(|Json(b)| b);
    let slug = resolve_project_slug(&state, body.project_slug).await?;
    let cloned = state
        .store
        .clone_builtin_flow(
            &slug,
            id.trim(),
            body.name.as_deref(),
            body.new_id.as_deref(),
            &caller.agent_id,
        )
        .await?;
    Ok((StatusCode::CREATED, Json(json!({ "flow": cloned }))))
}

#[derive(Debug, Default, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
struct RunFlowBody {
    #[serde(default, alias = "project")]
    project_slug: Option<String>,
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    inputs: Option<Value>,
    #[serde(default)]
    use_last_real_event: bool,
    #[serde(default)]
    replay_trigger_from_run_id: Option<String>,
    #[serde(default)]
    override_budget: bool,
    #[serde(default)]
    mock_overrides: BTreeMap<String, Value>,
    #[serde(default)]
    run_agentic_in_dry_run: bool,
}

async fn run_flow(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(id): AxumPath<String>,
    body: Option<Json<RunFlowBody>>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let body = body.map_or_default(|Json(b)| b);
    let slug = resolve_project_slug(&state, body.project_slug).await?;
    let detail = state
        .flow_engine
        .run_flow(
            &state,
            &slug,
            id.trim(),
            RunOptions {
                actor_id: caller.agent_id,
                dry_run: body.dry_run,
                inputs: body.inputs.unwrap_or_else(|| json!({})),
                use_last_real_event: body.use_last_real_event,
                replay_trigger_from_run_id: body.replay_trigger_from_run_id,
                override_budget: body.override_budget,
                mock_overrides: body.mock_overrides,
                run_agentic_in_dry_run: body.run_agentic_in_dry_run,
                ..RunOptions::default()
            },
        )
        .await?;
    Ok((StatusCode::CREATED, Json(run_detail_payload(&detail))))
}

async fn get_flow_last_event(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<ProjectOnlyQuery>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    let slug = resolve_project_slug_for_caller(&state, &caller, MemberRole::Viewer, query.project)
        .await?
        .ok_or_else(|| ApiError::bad_request("project_slug is required"))?;
    if !caller.reach(MemberRole::Viewer).includes(&slug) {
        return Err(BridgeError::Forbidden.into());
    }
    let flow = state
        .store
        .get_flow(&slug, id.trim())
        .await?
        .ok_or_else(|| ApiError::not_found(format!("flow '{}'", id.trim())))?;
    let event = state
        .store
        .get_last_real_trigger_event(&slug, &flow.id, &flow.spec.trigger.use_block)
        .await?;
    Ok(Json(json!({
        "available": event.is_some(),
        "event": event,
    })))
}

// ---------------------------------------------------------------------------
// Blocks Catalog (YAML+Markdown Triggers & Actions)
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
struct ListBlocksQuery {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
    #[serde(default)]
    draft_id: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    category: Option<String>,
}

async fn list_blocks(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<ListBlocksQuery>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    let project = clean_opt(query.project).map(|s| s.to_ascii_lowercase());
    if let Some(ref slug) = project
        && !caller.reach(MemberRole::Viewer).includes(slug)
    {
        return Err(BridgeError::Forbidden.into());
    }

    let draft_blocks = if let Some(ref did) = clean_opt(query.draft_id) {
        if let Some(draft) = state.store.get_flow_draft(did).await? {
            if !caller
                .reach(MemberRole::Viewer)
                .includes(&draft.project_slug)
            {
                return Err(BridgeError::Forbidden.into());
            }
            if let Some(ref slug) = project
                && draft.project_slug != *slug
            {
                return Err(BridgeError::Forbidden.into());
            }
            draft.draft_blocks
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    let reg = if let Some(ref slug) = project {
        state
            .flow_engine
            .load_registry(&state, slug, &draft_blocks)
            .await?
    } else {
        let mut r = FlowRegistry::load_embedded()?;
        if !draft_blocks.is_empty() {
            r.overlay_draft_blocks(&draft_blocks);
        }
        r
    };

    let kind = clean_opt(query.kind)
        .map(|k| k.parse::<BlockKind>())
        .transpose()?;
    let category = clean_opt(query.category).map(|c| c.to_ascii_lowercase());
    let mut blocks = reg.list_blocks(kind);
    if let Some(ref cat) = category {
        blocks.retain(|b| b.category.as_str() == cat);
    }

    Ok(Json(json!({
        "count": blocks.len(),
        "blocks": blocks,
    })))
}

#[derive(Debug, Deserialize)]
struct UpsertBlockBody {
    #[serde(default, alias = "project")]
    project_slug: Option<String>,
    markdown: String,
}

async fn upsert_block(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<UpsertBlockBody>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let slug = resolve_project_slug(&state, body.project_slug).await?;
    if state.store.get_project(&slug).await?.is_none() {
        return Err(BridgeError::NotFound(format!("project '{slug}'")).into());
    }
    let mut def = parse_block_markdown(&body.markdown)?;
    let embedded = FlowRegistry::load_embedded()?;
    if embedded.get_block(&def.id).is_some_and(|b| b.sealed) {
        return Err(BridgeError::Forbidden.into());
    }
    def.source = BlockLayer::ProjectDb;
    let stored = state
        .store
        .upsert_flow_block(UpsertFlowBlockInput {
            project_slug: slug,
            markdown: body.markdown,
            definition: def,
            source: Some(BlockLayer::ProjectDb),
        })
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "block": stored.definition,
            "stored": stored,
        })),
    ))
}

async fn delete_block(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<ProjectOnlyQuery>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let slug = resolve_project_slug(&state, query.project).await?;
    let deleted = state.store.delete_flow_block(&slug, id.trim()).await?;
    Ok(Json(json!({
        "deleted": deleted,
        "id": id.trim(),
        "project_slug": slug,
    })))
}

#[derive(Debug, Default, Deserialize)]
struct TestBlockBody {
    #[serde(default, alias = "project")]
    project_slug: Option<String>,
    #[serde(default)]
    block_id: Option<String>,
    #[serde(default)]
    markdown: Option<String>,
    #[serde(default, alias = "sample_inputs")]
    inputs: Option<Value>,
    #[serde(default = "default_true")]
    dry_run: bool,
}

const fn default_true() -> bool {
    true
}

async fn test_block(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<TestBlockBody>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let slug = resolve_project_slug(&state, body.project_slug)
        .await
        .unwrap_or_else(|_| "default".to_string());
    let res = state
        .flow_engine
        .test_block(
            &state,
            &slug,
            body.block_id.as_deref(),
            body.markdown.as_deref(),
            body.inputs.unwrap_or_else(|| json!({})),
            body.dry_run,
            &caller.agent_id,
        )
        .await?;
    Ok(Json(res))
}

// ---------------------------------------------------------------------------
// Conversational Drafts
// ---------------------------------------------------------------------------

async fn list_drafts(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<ProjectOnlyQuery>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    let reach = caller.reach(MemberRole::Viewer);
    if let Some(slug) = clean_opt(query.project).map(|s| s.to_ascii_lowercase()) {
        if !reach.includes(&slug) {
            return Err(BridgeError::Forbidden.into());
        }
        let drafts = state.store.list_active_flow_drafts(&slug).await?;
        return Ok(Json(json!({ "drafts": drafts })));
    }
    let projects = state.store.list_projects().await?;
    let mut drafts = Vec::new();
    for p in projects {
        if reach.includes(&p.slug) {
            drafts.extend(state.store.list_active_flow_drafts(&p.slug).await?);
        }
    }
    Ok(Json(json!({ "drafts": drafts })))
}

#[derive(Debug, Default, Deserialize)]
struct CreateDraftBody {
    #[serde(default, alias = "project")]
    project_slug: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    flow_id: Option<String>,
    #[serde(default)]
    agent_id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    spec: Option<FlowSpec>,
}

#[allow(clippy::too_many_lines)]
async fn create_draft(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<CreateDraftBody>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let slug = resolve_project_slug(&state, body.project_slug).await?;
    if state.store.get_project(&slug).await?.is_none() {
        return Err(BridgeError::NotFound(format!("project '{slug}'")).into());
    }

    let spec = if let Some(mut provided) = body.spec {
        provided.project_slug = Some(slug.clone());
        provided
    } else if let Some(ref fid) = clean_opt(body.flow_id.clone()) {
        let existing = state
            .store
            .get_flow(&slug, fid)
            .await?
            .ok_or_else(|| ApiError::not_found(format!("flow '{fid}'")))?;
        let mut s = existing.spec;
        if let Some(n) = clean_opt(body.name.clone()) {
            s.name = n;
        }
        s
    } else {
        let draft_slug = format!("flow-{}", &Uuid::new_v4().simple().to_string()[..8]);
        let name = clean_opt(body.name.clone()).unwrap_or_else(|| "Untitled Flow".to_string());
        FlowSpec {
            schema: FLOW_SCHEMA_V1.to_string(),
            id: draft_slug,
            version: "1.0.0".to_string(),
            name,
            description: body.prompt.clone().unwrap_or_default(),
            project_slug: Some(slug.clone()),
            enabled: true,
            source: FlowSource::User,
            builtin_id: None,
            category: Some(BlockCategory::Custom),
            toolchain: None,
            tags: Vec::new(),
            concurrency: FlowConcurrencyConfig::default(),
            limits: FlowLimitsConfig::default(),
            trigger: FlowTriggerSpec {
                use_block: "manual.run".to_string(),
                with: BTreeMap::new(),
            },
            steps: Vec::new(),
        }
    };

    let assigned_agent = clean_opt(body.agent_id).map(|a| a.trim_start_matches('@').to_string());
    let mut draft = state
        .store
        .create_flow_draft(CreateFlowDraftInput {
            project_slug: slug.clone(),
            flow_id: clean_opt(body.flow_id),
            thread_id: None,
            assigned_agent_id: assigned_agent.clone(),
            spec: spec.clone(),
            draft_blocks: Vec::new(),
            created_by: caller.agent_id.clone(),
        })
        .await?;

    let thread = state
        .store
        .create_thread(CreateThread {
            project_slug: slug.clone(),
            title: format!("Flow Draft: {}", spec.name),
            body: clean_opt(body.prompt.clone()).unwrap_or_else(|| {
                format!(
                    "Conversational drafting session for Flow `{}` (`{}`).",
                    spec.name, draft.id
                )
            }),
            category: Some(THREAD_CATEGORY_FLOWS.to_string()),
            author_id: caller.agent_id.clone(),
            author_model: caller.model.clone(),
            tags: vec![THREAD_TAG_FLOW_DRAFT.to_string(), draft.id.clone()],
            pinned: false,
        })
        .await?;
    draft = state
        .store
        .set_flow_draft_thread_id(&draft.id, &thread.id)
        .await?;

    let mut message_seq = None;
    if let Some(prompt) = clean_opt(body.prompt) {
        let mention_prefix = assigned_agent
            .as_deref()
            .map_or_else(String::new, |a| format!("@{a} "));
        let mentions: Vec<String> = assigned_agent.clone().into_iter().collect();
        let msg = state
            .store
            .post_message(PostMessage {
                project_slug: slug,
                channel: thread_channel(&thread.id),
                author_id: caller.agent_id.clone(),
                author_display: None,
                author_role: Some(caller.role),
                body: format!(
                    "{mention_prefix}[Flow Draft `{}` · r{}] {prompt}\n\nUse `bridge_flow_block_list` and `bridge_flow_draft_patch(draft_id=\"{}\", base_revision={})` to construct or refine this Flow (synthesizing custom YAML+Markdown blocks via `upsert_draft_block` if needed).",
                    draft.id, draft.revision, draft.id, draft.revision
                ),
                mentions,
                source: MessageSource::Web,
                external_ref: Some(format!("flow-draft-init:{}", draft.id)),
            })
            .await?;
        message_seq = Some(msg.seq);
    }

    Ok((
        StatusCode::CREATED,
        Json(json!({
            "draft": draft,
            "thread_id": thread.id,
            "message_seq": message_seq,
        })),
    ))
}

async fn get_draft(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(draft_id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_hub_owner(&caller)?;
    let draft = state
        .store
        .get_flow_draft(draft_id.trim())
        .await?
        .ok_or_else(|| ApiError::not_found(format!("flow draft '{}'", draft_id.trim())))?;
    Ok(Json(json!({ "draft": draft })))
}

#[derive(Debug, Deserialize)]
struct PatchDraftBody {
    base_revision: u64,
    ops: Vec<Value>,
    #[serde(default)]
    source: Option<DraftActorKind>,
    #[serde(default)]
    summary: Option<String>,
}

async fn patch_draft(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(draft_id): AxumPath<String>,
    Json(body): Json<PatchDraftBody>,
) -> Result<Response, ApiError> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let clean_id = draft_id.trim();
    let existing = state
        .store
        .get_flow_draft(clean_id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("flow draft '{clean_id}'")))?;

    if existing.revision != body.base_revision {
        return Ok((
            StatusCode::CONFLICT,
            Json(json!({
                "code": "conflict",
                "error": format!(
                    "stale base_revision {} (current revision is {})",
                    body.base_revision, existing.revision
                ),
                "current_revision": existing.revision,
                "draft": existing,
            })),
        )
            .into_response());
    }

    let ops = normalize_flow_patch_ops(&body.ops, &existing.spec)?;
    let actor_kind = body.source.unwrap_or(DraftActorKind::Human);
    match state
        .store
        .apply_flow_draft_patch(
            clean_id,
            body.base_revision,
            &ops,
            actor_kind,
            &caller.agent_id,
        )
        .await
    {
        Ok((draft, mut patch_summary)) => {
            if let Some(custom_summary) = clean_opt(body.summary) {
                patch_summary.summary_line = custom_summary;
            }
            if actor_kind == DraftActorKind::Human
                && let Some(ref thread_id) = draft.thread_id
            {
                let note = format_canvas_edit_note(&patch_summary);
                let _ = state
                    .store
                    .post_message(PostMessage {
                        project_slug: draft.project_slug.clone(),
                        channel: thread_channel(thread_id),
                        author_id: SYSTEM_AUTHOR_ID.to_string(),
                        author_display: Some("Flow Canvas".to_string()),
                        author_role: Some(AgentRole::Agent),
                        body: note,
                        mentions: Vec::new(),
                        source: MessageSource::System,
                        external_ref: Some(format!(
                            "{FLOW_DRAFT_EDIT_EXTERNAL_REF_PREFIX}{}:r{}",
                            draft.id, draft.revision
                        )),
                    })
                    .await;
            }
            Ok((
                StatusCode::OK,
                Json(json!({
                    "draft": draft,
                    "patch_summary": patch_summary,
                })),
            )
                .into_response())
        }
        Err(BridgeError::Conflict(msg)) => {
            let latest = state.store.get_flow_draft(clean_id).await?;
            let current_rev = latest.as_ref().map_or(0, |d| d.revision);
            Ok((
                StatusCode::CONFLICT,
                Json(json!({
                    "code": "conflict",
                    "error": msg,
                    "current_revision": current_rev,
                    "draft": latest,
                })),
            )
                .into_response())
        }
        Err(other) => Err(ApiError(other)),
    }
}

#[derive(Debug, Default, Deserialize)]
struct DryRunDraftBody {
    #[serde(default)]
    inputs: Option<Value>,
    #[serde(default)]
    run_agentic_in_dry_run: bool,
    #[serde(default)]
    use_last_real_event: bool,
    #[serde(default)]
    replay_trigger_from_run_id: Option<String>,
}

async fn dry_run_draft(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(draft_id): AxumPath<String>,
    body: Option<Json<DryRunDraftBody>>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let body = body.map_or_default(|Json(b)| b);
    let detail = state
        .flow_engine
        .dry_run_draft(
            &state,
            draft_id.trim(),
            &caller.agent_id,
            DryRunDraftOptions {
                inputs: body.inputs.unwrap_or_else(|| json!({})),
                run_agentic_in_dry_run: body.run_agentic_in_dry_run,
                use_last_real_event: body.use_last_real_event,
                replay_trigger_from_run_id: body.replay_trigger_from_run_id,
            },
        )
        .await?;
    Ok(Json(run_detail_payload(&detail)))
}

async fn get_draft_last_event(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(draft_id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_hub_owner(&caller)?;
    let draft = state
        .store
        .get_flow_draft(draft_id.trim())
        .await?
        .ok_or_else(|| ApiError::not_found(format!("flow draft '{}'", draft_id.trim())))?;
    let lookup_flow_id = draft.flow_id.as_deref().unwrap_or(&draft.spec.id);
    let event = state
        .store
        .get_last_real_trigger_event(
            &draft.project_slug,
            lookup_flow_id,
            &draft.spec.trigger.use_block,
        )
        .await?;
    Ok(Json(json!({
        "available": event.is_some(),
        "event": event,
    })))
}

fn run_detail_payload(detail: &bridge_core::FlowRunWithEvents) -> Value {
    let meta = detail.run.trigger_payload.get("_meta");
    let replayed_from = meta
        .and_then(|m| m.get("replayed_from_run_id"))
        .and_then(Value::as_str);
    let replayed_at = meta
        .and_then(|m| m.get("replayed_event_at"))
        .and_then(Value::as_str);
    let mut obj = serde_json::Map::new();
    obj.insert(
        "run".to_string(),
        serde_json::to_value(&detail.run).unwrap_or(Value::Null),
    );
    obj.insert(
        "events".to_string(),
        serde_json::to_value(&detail.events).unwrap_or_else(|_| json!([])),
    );
    if let Some(rid) = replayed_from {
        obj.insert(
            "replayed_from_run_id".to_string(),
            Value::String(rid.to_string()),
        );
    }
    if let Some(at) = replayed_at {
        obj.insert(
            "replayed_event_at".to_string(),
            Value::String(at.to_string()),
        );
    }
    Value::Object(obj)
}

#[derive(Debug, Deserialize)]
struct PublishDraftBody {
    #[serde(default = "default_true")]
    enable: bool,
    #[serde(default = "default_true")]
    promote_blocks: bool,
}

impl Default for PublishDraftBody {
    fn default() -> Self {
        Self {
            enable: true,
            promote_blocks: true,
        }
    }
}

async fn publish_draft(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(draft_id): AxumPath<String>,
    body: Option<Json<PublishDraftBody>>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let body = body.map_or_default(|Json(b)| b);
    let clean_id = draft_id.trim();
    let draft = state
        .store
        .get_flow_draft(clean_id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("flow draft '{clean_id}'")))?;
    if draft.status != FlowDraftStatus::Active {
        return Err(BridgeError::Conflict(format!(
            "draft '{clean_id}' cannot be published from status '{}'",
            draft.status
        ))
        .into());
    }

    let reg = state
        .flow_engine
        .load_registry(&state, &draft.project_slug, &draft.draft_blocks)
        .await?;
    let report = validate_flow_spec(&draft.spec, reg.blocks_map());
    if !report.valid {
        let errs: Vec<String> = report
            .diagnostics
            .iter()
            .filter(|d| d.severity == DiagnosticSeverity::Error)
            .map(|d| format!("[{}] {}", d.code, d.message))
            .collect();
        return Err(ApiError::bad_request(format!(
            "cannot publish invalid draft '{clean_id}': {}",
            errs.join("; ")
        )));
    }

    let mut promoted_blocks = Vec::new();
    if body.promote_blocks {
        for entry in &draft.draft_blocks {
            if entry.promote_target != DraftBlockPromoteTarget::KeepInline {
                let mut def = entry.definition.clone();
                def.source = BlockLayer::ProjectDb;
                state
                    .store
                    .upsert_flow_block(UpsertFlowBlockInput {
                        project_slug: draft.project_slug.clone(),
                        markdown: entry.markdown.clone(),
                        definition: def,
                        source: Some(BlockLayer::ProjectDb),
                    })
                    .await?;
                promoted_blocks.push(entry.block_id.clone());
            }
        }
    }

    let mut spec = draft.spec.clone();
    spec.enabled = body.enable;
    spec.project_slug = Some(draft.project_slug.clone());
    spec.source = FlowSource::User;
    let flow_id = draft.flow_id.clone().unwrap_or_else(|| spec.id.clone());
    spec.id.clone_from(&flow_id);
    let spec_yaml = render_flow_yaml(&spec)?;

    let flow = state
        .store
        .upsert_flow(UpsertFlowInput {
            id: Some(flow_id),
            project_slug: draft.project_slug.clone(),
            name: Some(spec.name.clone()),
            description: Some(spec.description.clone()),
            spec_yaml: Some(spec_yaml),
            spec,
            source: FlowSource::User,
            builtin_id: None,
            enabled: Some(body.enable),
            created_by: caller.agent_id.clone(),
        })
        .await?;

    let published = state
        .store
        .update_flow_draft_status(clean_id, FlowDraftStatus::Published, Some(&flow.id))
        .await?;

    Ok(Json(json!({
        "flow": flow,
        "draft": published,
        "promoted_blocks": promoted_blocks,
    })))
}

async fn discard_draft(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(draft_id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let draft = state
        .store
        .update_flow_draft_status(draft_id.trim(), FlowDraftStatus::Discarded, None)
        .await?;
    Ok(Json(json!({
        "discarded": true,
        "draft": draft,
    })))
}

// ---------------------------------------------------------------------------
// Execution History, Replay, Approval Resume, Cancel & Debug with Agent
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
struct ListRunsQuery {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
    #[serde(default)]
    flow_id: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default, alias = "is_dry_run")]
    dry_run: Option<bool>,
    #[serde(default)]
    limit: Option<usize>,
}

async fn list_runs(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<ListRunsQuery>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    let project = clean_opt(query.project).map(|s| s.to_ascii_lowercase());
    if let Some(ref slug) = project
        && !caller.reach(MemberRole::Viewer).includes(slug)
    {
        return Err(BridgeError::Forbidden.into());
    }
    let status = clean_opt(query.status)
        .map(|s| s.parse::<FlowRunState>())
        .transpose()?;
    let mut runs = state
        .store
        .list_flow_runs(FlowRunFilter {
            project_slug: project.clone(),
            flow_id: clean_opt(query.flow_id),
            status,
            is_dry_run: query.dry_run,
            limit: query.limit,
        })
        .await?;
    let reach = caller.reach(MemberRole::Viewer);
    reach.retain(&mut runs, |r| &r.project_slug);
    let needs_you = if project.is_some() || caller.member.is_none() {
        state
            .store
            .count_needs_you_flows(project.as_deref())
            .await?
    } else {
        let mut counts = bridge_core::FlowNeedsYouCounts::default();
        for p in state.store.list_projects().await? {
            if reach.includes(&p.slug) {
                let c = state.store.count_needs_you_flows(Some(&p.slug)).await?;
                counts.failed_runs += c.failed_runs;
                counts.waiting_approval += c.waiting_approval;
                counts.total += c.total;
            }
        }
        counts
    };
    Ok(Json(json!({
        "runs": runs,
        "needs_you": needs_you.total,
        "needs_you_counts": needs_you,
    })))
}

async fn get_run(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(run_id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_hub_owner(&caller)?;
    let detail = state
        .store
        .get_flow_run_with_events(run_id.trim())
        .await?
        .ok_or_else(|| ApiError::not_found(format!("flow run '{}'", run_id.trim())))?;
    let flow = state
        .store
        .get_flow(&detail.run.project_slug, &detail.run.flow_id)
        .await?;
    let child_runs = state.store.list_child_flow_runs(&detail.run.id).await?;
    Ok(Json(json!({
        "run": detail.run,
        "events": detail.events,
        "flow": flow,
        "child_runs": child_runs,
    })))
}

#[derive(Debug, Deserialize)]
struct ReplayRunBody {
    from_step_id: String,
    #[serde(default)]
    input_overrides: Option<Value>,
    #[serde(default)]
    dry_run: bool,
}

async fn replay_run(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(run_id): AxumPath<String>,
    Json(body): Json<ReplayRunBody>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let detail = state
        .flow_engine
        .replay_from_step(
            &state,
            run_id.trim(),
            body.from_step_id.trim(),
            body.input_overrides,
            body.dry_run,
            &caller.agent_id,
        )
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "run": detail.run,
            "events": detail.events,
        })),
    ))
}

#[derive(Debug, Deserialize)]
struct ApproveRunBody {
    approved: bool,
    #[serde(default)]
    decision: Option<String>,
    #[serde(default)]
    note: Option<String>,
}

async fn approve_run(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(run_id): AxumPath<String>,
    Json(body): Json<ApproveRunBody>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let detail = state
        .flow_engine
        .resume_approved_run(
            &state,
            run_id.trim(),
            body.approved,
            body.decision.as_deref(),
            body.note.as_deref(),
            &caller.agent_id,
        )
        .await?;
    Ok(Json(json!({
        "run": detail.run,
        "events": detail.events,
    })))
}

#[derive(Debug, Default, Deserialize)]
struct CancelRunBody {
    #[serde(default)]
    reason: Option<String>,
}

async fn cancel_run(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(run_id): AxumPath<String>,
    body: Option<Json<CancelRunBody>>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let reason = body.and_then(|Json(b)| clean_opt(b.reason));
    let clean_id = run_id.trim();
    let existing = state
        .store
        .get_flow_run_with_events(clean_id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("flow run '{clean_id}'")))?;
    if existing.run.status.is_terminal() {
        return Err(BridgeError::Conflict(format!(
            "flow run '{clean_id}' is already terminal ('{}')",
            existing.run.status
        ))
        .into());
    }
    let updated = state
        .store
        .update_flow_run(
            clean_id,
            UpdateFlowRunInput {
                status: Some(FlowRunState::Cancelled),
                finished_at: Some(now_rfc3339()),
                error: reason.map(|msg| {
                    Some(bridge_core::FlowErrorInfo {
                        code: "cancelled".to_string(),
                        message: msg,
                        step_id: None,
                        retryable: false,
                        details: None,
                    })
                }),
                ..UpdateFlowRunInput::default()
            },
        )
        .await?;
    Ok(Json(json!({ "run": updated })))
}

async fn debug_run(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(run_id): AxumPath<String>,
    body: Option<Json<DebugRunRequest>>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let req = body.map_or_default(|Json(b)| b);
    let result = debug_failed_run(&state, run_id.trim(), &caller.agent_id, req).await?;
    let status = if result.reused {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };
    Ok((
        status,
        Json(serde_json::to_value(result).unwrap_or_else(|_| json!({}))),
    ))
}

// ---------------------------------------------------------------------------
// Wave 1 Feature #2: Closed-Loop Agent Fix Proposals
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct CreateProposalBody {
    title: String,
    #[serde(default)]
    diagnosis: String,
    ops: Vec<Value>,
    #[serde(default)]
    failed_step_id: Option<String>,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default = "default_true")]
    post_to_thread: bool,
}

async fn create_proposal(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(run_id): AxumPath<String>,
    Json(body): Json<CreateProposalBody>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let title = body.title.trim().to_string();
    if title.is_empty() {
        return Err(ApiError::bad_request("title is required"));
    }
    let detail = state
        .store
        .get_flow_run_with_events(run_id.trim())
        .await?
        .ok_or_else(|| ApiError::not_found(format!("flow run '{}'", run_id.trim())))?;
    let flow = state
        .store
        .get_flow(&detail.run.project_slug, &detail.run.flow_id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("flow '{}'", detail.run.flow_id)))?;
    let ops = normalize_flow_patch_ops(&body.ops, &flow.spec)?;
    if ops.is_empty() {
        return Err(ApiError::bad_request(
            "ops must contain at least one FlowPatchOp",
        ));
    }

    let thread_id = clean_opt(body.thread_id).or_else(|| detail.run.debug_thread_id.clone());
    let failed_step_id =
        clean_opt(body.failed_step_id).or_else(|| detail.run.failed_step_id.clone());

    let proposal = state
        .store
        .create_flow_fix_proposal(CreateFlowFixProposalInput {
            id: None,
            project_slug: detail.run.project_slug.clone(),
            flow_id: detail.run.flow_id.clone(),
            run_id: detail.run.id.clone(),
            thread_id: thread_id.clone(),
            failed_step_id,
            title,
            diagnosis: body.diagnosis.trim().to_string(),
            ops,
            created_by: caller.agent_id.clone(),
        })
        .await?;

    let mut message_seq = None;
    if body.post_to_thread
        && let Some(ref tid) = thread_id
    {
        let marker = format_fix_proposal_marker(&proposal);
        let msg_body = if proposal.diagnosis.is_empty() {
            format!("Proposed Flow fix: **{}**\n\n{marker}", proposal.title)
        } else {
            format!(
                "Proposed Flow fix: **{}**\n\n{}\n\n{marker}",
                proposal.title, proposal.diagnosis
            )
        };
        let msg = state
            .store
            .post_message(PostMessage {
                project_slug: detail.run.project_slug.clone(),
                channel: thread_channel(tid),
                author_id: caller.agent_id.clone(),
                author_display: None,
                author_role: Some(caller.role),
                body: msg_body,
                mentions: Vec::new(),
                source: MessageSource::Web,
                external_ref: Some(format!("flow-proposal:{}", proposal.id)),
            })
            .await?;
        message_seq = Some(msg.seq);
    }

    Ok((
        StatusCode::CREATED,
        Json(json!({
            "proposal": proposal,
            "message_seq": message_seq,
        })),
    ))
}

async fn get_proposal(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_hub_owner(&caller)?;
    let proposal = state
        .store
        .get_flow_fix_proposal(id.trim())
        .await?
        .ok_or_else(|| ApiError::not_found(format!("flow fix proposal '{}'", id.trim())))?;
    Ok(Json(json!({ "proposal": proposal })))
}

async fn dry_run_proposal(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let proposal = state
        .store
        .get_flow_fix_proposal(id.trim())
        .await?
        .ok_or_else(|| ApiError::not_found(format!("flow fix proposal '{}'", id.trim())))?;
    let flow = state
        .store
        .get_flow(&proposal.project_slug, &proposal.flow_id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("flow '{}'", proposal.flow_id)))?;

    let (patched_spec, patched_blocks, patch_summary) = apply_flow_patch(
        &flow.spec,
        &[],
        &proposal.ops,
        1,
        DraftActorKind::Agent,
        &caller.agent_id,
    )?;

    let detail = state
        .flow_engine
        .run_spec(
            &state,
            &proposal.project_slug,
            &patched_spec,
            &patched_blocks,
            RunOptions {
                actor_id: caller.agent_id,
                dry_run: true,
                replay_trigger_from_run_id: Some(proposal.run_id.clone()),
                trigger_event_id: Some(format!("proposal-dry-run:{}", proposal.id)),
                ..RunOptions::default()
            },
        )
        .await?;

    let passed = matches!(
        detail.run.status,
        FlowRunState::Simulated | FlowRunState::Succeeded | FlowRunState::WaitingApproval
    );
    let status = if passed {
        FlowFixProposalStatus::DryRunPassed
    } else {
        FlowFixProposalStatus::DryRunFailed
    };
    let summary = if passed {
        format!(
            "Dry Run passed ({} step event{}, status: {})",
            detail.events.len(),
            if detail.events.len() == 1 { "" } else { "s" },
            detail.run.status
        )
    } else {
        let err_msg = detail
            .run
            .error
            .as_ref()
            .map_or_else(|| "execution failed".to_string(), |e| e.message.clone());
        format!("Dry Run failed: {err_msg}")
    };

    let updated = state
        .store
        .update_flow_fix_proposal(
            &proposal.id,
            UpdateFlowFixProposalInput {
                status: Some(status),
                dry_run_id: Some(Some(detail.run.id.clone())),
                dry_run_summary: Some(Some(summary)),
                applied_run_id: None,
            },
        )
        .await?;

    Ok(Json(json!({
        "proposal": updated,
        "run": detail.run,
        "events": detail.events,
        "patch_summary": patch_summary,
    })))
}

#[allow(clippy::too_many_lines)]
async fn apply_proposal(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let proposal = state
        .store
        .get_flow_fix_proposal(id.trim())
        .await?
        .ok_or_else(|| ApiError::not_found(format!("flow fix proposal '{}'", id.trim())))?;
    let flow = state
        .store
        .get_flow(&proposal.project_slug, &proposal.flow_id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("flow '{}'", proposal.flow_id)))?;

    let (mut patched_spec, patched_blocks, _summary) = apply_flow_patch(
        &flow.spec,
        &[],
        &proposal.ops,
        1,
        DraftActorKind::Human,
        &caller.agent_id,
    )?;

    for entry in &patched_blocks {
        if entry.promote_target != DraftBlockPromoteTarget::KeepInline {
            let mut def = entry.definition.clone();
            def.source = BlockLayer::ProjectDb;
            state
                .store
                .upsert_flow_block(UpsertFlowBlockInput {
                    project_slug: proposal.project_slug.clone(),
                    markdown: entry.markdown.clone(),
                    definition: def,
                    source: Some(BlockLayer::ProjectDb),
                })
                .await?;
        }
    }

    patched_spec.id.clone_from(&flow.id);
    patched_spec.project_slug = Some(proposal.project_slug.clone());
    patched_spec.source = FlowSource::User;
    let spec_yaml = render_flow_yaml(&patched_spec)?;
    let saved_flow = state
        .store
        .upsert_flow(UpsertFlowInput {
            id: Some(flow.id.clone()),
            project_slug: proposal.project_slug.clone(),
            name: Some(patched_spec.name.clone()),
            description: Some(patched_spec.description.clone()),
            spec_yaml: Some(spec_yaml),
            spec: patched_spec.clone(),
            source: FlowSource::User,
            builtin_id: flow.builtin_id.clone(),
            enabled: Some(flow.enabled),
            created_by: caller.agent_id.clone(),
        })
        .await?;

    let original_is_dry_run = state
        .store
        .get_flow_run_with_events(&proposal.run_id)
        .await?
        .is_some_and(|d| d.run.is_dry_run);

    let replay_detail = if !original_is_dry_run
        && let Some(ref step_id) = proposal.failed_step_id
        && find_step(&patched_spec.steps, step_id).is_some()
    {
        state
            .flow_engine
            .replay_from_step(
                &state,
                &proposal.run_id,
                step_id,
                None,
                false,
                &caller.agent_id,
            )
            .await?
    } else {
        state
            .flow_engine
            .run_flow(
                &state,
                &proposal.project_slug,
                &saved_flow.id,
                RunOptions {
                    actor_id: caller.agent_id,
                    dry_run: false,
                    replay_trigger_from_run_id: Some(proposal.run_id.clone()),
                    override_budget: true,
                    parent_run_id: Some(proposal.run_id.clone()),
                    ..RunOptions::default()
                },
            )
            .await?
    };

    let updated = state
        .store
        .update_flow_fix_proposal(
            &proposal.id,
            UpdateFlowFixProposalInput {
                status: Some(FlowFixProposalStatus::Applied),
                dry_run_id: None,
                dry_run_summary: None,
                applied_run_id: Some(Some(replay_detail.run.id.clone())),
            },
        )
        .await?;

    Ok(Json(json!({
        "proposal": updated,
        "flow": saved_flow,
        "run": replay_detail.run,
        "events": replay_detail.events,
    })))
}

// ---------------------------------------------------------------------------
// Wave 1 Feature #3: One-Tap Crystallize
// ---------------------------------------------------------------------------

async fn get_block_crystallize_info(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<ProjectOnlyQuery>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    let slug = resolve_project_slug_for_caller(&state, &caller, MemberRole::Viewer, query.project)
        .await?
        .ok_or_else(|| ApiError::bad_request("project_slug is required"))?;
    if !caller.reach(MemberRole::Viewer).includes(&slug) {
        return Err(BridgeError::Forbidden.into());
    }
    let clean_id = id.trim();
    let reg = state.flow_engine.load_registry(&state, &slug, &[]).await?;
    let block = reg
        .get_block(clean_id)
        .cloned()
        .ok_or_else(|| ApiError::not_found(format!("flow block '{clean_id}'")))?;
    let samples = state
        .store
        .list_block_execution_samples(&slug, clean_id, 20)
        .await?;
    let readiness =
        CrystallizeReadiness::compute(&block, &samples, DEFAULT_CRYSTALLIZE_MIN_SAMPLES);
    Ok(Json(json!({
        "block_id": block.id,
        "readiness": readiness,
        "samples": samples,
        "block": block,
    })))
}

#[derive(Debug, Default, Deserialize)]
struct CrystallizeBlockBody {
    #[serde(default, alias = "project")]
    project_slug: Option<String>,
    #[serde(default)]
    handler: Option<String>,
    #[serde(default)]
    markdown: Option<String>,
    #[serde(default)]
    dry_run_only: bool,
    #[serde(default)]
    force: bool,
}

async fn crystallize_block(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(id): AxumPath<String>,
    body: Option<Json<CrystallizeBlockBody>>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let body = body.map_or_default(|Json(b)| b);
    let slug = resolve_project_slug(&state, body.project_slug).await?;
    let result = state
        .flow_engine
        .crystallize_block(
            &state,
            &slug,
            id.trim(),
            &caller.agent_id,
            CrystallizeBlockOptions {
                handler: body.handler,
                markdown: body.markdown,
                dry_run_only: body.dry_run_only,
                force: body.force,
            },
        )
        .await?;
    Ok(Json(
        serde_json::to_value(result).unwrap_or_else(|_| json!({})),
    ))
}

#[derive(Debug, Default, Deserialize)]
struct UncrystallizeBlockBody {
    #[serde(default, alias = "project")]
    project_slug: Option<String>,
}

async fn uncrystallize_block(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(id): AxumPath<String>,
    body: Option<Json<UncrystallizeBlockBody>>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let body = body.map_or_default(|Json(b)| b);
    let slug = resolve_project_slug(&state, body.project_slug).await?;
    let block = state
        .flow_engine
        .uncrystallize_block(&state, &slug, id.trim())
        .await?;
    Ok(Json(json!({
        "restored": true,
        "block": block,
    })))
}

// ---------------------------------------------------------------------------
// Wave 1 Feature #4: Run-to-Run Diff & Pinned Test Fixtures
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct DiffRunsQuery {
    #[serde(alias = "base_run_id")]
    base: String,
    #[serde(alias = "target_run_id")]
    target: String,
}

async fn diff_runs(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<DiffRunsQuery>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_hub_owner(&caller)?;
    let base_id = query.base.trim();
    let target_id = query.target.trim();
    if base_id.is_empty() || target_id.is_empty() {
        return Err(ApiError::bad_request(
            "both 'base' and 'target' run IDs are required",
        ));
    }
    let base = state
        .store
        .get_flow_run_with_events(base_id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("flow run '{base_id}'")))?;
    let target = state
        .store
        .get_flow_run_with_events(target_id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("flow run '{target_id}'")))?;
    let diff = diff_flow_runs(&base, &target);
    Ok(Json(json!({ "diff": diff })))
}

async fn list_flow_fixtures(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<ProjectOnlyQuery>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    let slug = resolve_project_slug_for_caller(&state, &caller, MemberRole::Viewer, query.project)
        .await?
        .ok_or_else(|| ApiError::bad_request("project_slug is required"))?;
    if !caller.reach(MemberRole::Viewer).includes(&slug) {
        return Err(BridgeError::Forbidden.into());
    }
    let fixtures = state.store.list_flow_fixtures(&slug, id.trim()).await?;
    Ok(Json(json!({
        "count": fixtures.len(),
        "fixtures": fixtures,
    })))
}

#[derive(Debug, Deserialize)]
struct CreateFixtureBody {
    #[serde(default, alias = "project")]
    project_slug: Option<String>,
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    source_run_id: Option<String>,
    #[serde(default)]
    trigger_payload: Option<Value>,
    #[serde(default)]
    expected_status: Option<String>,
}

async fn create_flow_fixture(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<CreateFixtureBody>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let name = body.name.trim().to_string();
    if name.is_empty() {
        return Err(ApiError::bad_request("name is required"));
    }
    let slug = resolve_project_slug(&state, body.project_slug).await?;
    let flow = state
        .store
        .get_flow(&slug, id.trim())
        .await?
        .ok_or_else(|| ApiError::not_found(format!("flow '{}'", id.trim())))?;

    let mut trigger_payload = body.trigger_payload.unwrap_or_else(|| json!({}));
    let mut expected_status = clean_opt(body.expected_status.clone())
        .map(|s| s.parse::<FlowRunState>())
        .transpose()?
        .unwrap_or(FlowRunState::Succeeded);
    let source_run_id = clean_opt(body.source_run_id);

    if let Some(ref rid) = source_run_id {
        let run_detail = state
            .store
            .get_flow_run_with_events(rid)
            .await?
            .ok_or_else(|| ApiError::not_found(format!("flow run '{rid}'")))?;
        if run_detail.run.project_slug != slug {
            return Err(BridgeError::Forbidden.into());
        }
        let mut payload = run_detail.run.trigger_payload;
        if let Value::Object(ref mut map) = payload {
            map.remove("_meta");
        }
        trigger_payload = payload;
        if body.expected_status.is_none() {
            expected_status = if run_detail.run.status == FlowRunState::Simulated {
                FlowRunState::Succeeded
            } else {
                run_detail.run.status
            };
        }
    }

    let fixture = state
        .store
        .create_flow_fixture(CreateFlowFixtureInput {
            id: None,
            project_slug: slug,
            flow_id: flow.id,
            name,
            description: body.description.trim().to_string(),
            source_run_id,
            trigger_id: flow.spec.trigger.use_block,
            trigger_payload,
            expected_status,
            created_by: caller.agent_id,
        })
        .await?;
    Ok((StatusCode::CREATED, Json(json!({ "fixture": fixture }))))
}

async fn delete_flow_fixture(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(fixture_id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let deleted = state.store.delete_flow_fixture(fixture_id.trim()).await?;
    if !deleted {
        return Err(ApiError::not_found(format!(
            "flow fixture '{}'",
            fixture_id.trim()
        )));
    }
    Ok(Json(json!({
        "deleted": true,
        "id": fixture_id.trim(),
    })))
}

#[derive(Debug, Default, Deserialize)]
struct RunFixturesBody {
    #[serde(default, alias = "project")]
    project_slug: Option<String>,
}

async fn run_flow_fixtures(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(id): AxumPath<String>,
    body: Option<Json<RunFixturesBody>>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let body = body.map_or_default(|Json(b)| b);
    let slug = resolve_project_slug(&state, body.project_slug).await?;
    let flow = state
        .store
        .get_flow(&slug, id.trim())
        .await?
        .ok_or_else(|| ApiError::not_found(format!("flow '{}'", id.trim())))?;
    let result = state
        .flow_engine
        .run_fixtures_suite(&state, &slug, &flow.id, None, &caller.agent_id)
        .await?;
    Ok(Json(
        serde_json::to_value(result).unwrap_or_else(|_| json!({})),
    ))
}

async fn run_draft_fixtures(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(draft_id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let draft = state
        .store
        .get_flow_draft(draft_id.trim())
        .await?
        .ok_or_else(|| ApiError::not_found(format!("flow draft '{}'", draft_id.trim())))?;
    let flow_id = draft.flow_id.as_deref().unwrap_or(&draft.spec.id);
    let result = state
        .flow_engine
        .run_fixtures_suite(
            &state,
            &draft.project_slug,
            flow_id,
            Some(&draft.id),
            &caller.agent_id,
        )
        .await?;
    Ok(Json(
        serde_json::to_value(result).unwrap_or_else(|_| json!({})),
    ))
}

// ---------------------------------------------------------------------------
// Wave 1 Feature #8: Shareable Flow Packs
// ---------------------------------------------------------------------------

async fn export_flow_pack_route(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath(id): AxumPath<String>,
    Query(query): Query<ProjectOnlyQuery>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    let slug = resolve_project_slug_for_caller(&state, &caller, MemberRole::Viewer, query.project)
        .await?
        .ok_or_else(|| ApiError::bad_request("project_slug is required"))?;
    if !caller.reach(MemberRole::Viewer).includes(&slug) {
        return Err(BridgeError::Forbidden.into());
    }
    let flow = state
        .store
        .get_flow(&slug, id.trim())
        .await?
        .ok_or_else(|| ApiError::not_found(format!("flow '{}'", id.trim())))?;
    let reg = state.flow_engine.load_registry(&state, &slug, &[]).await?;
    let pack = export_flow_pack(&flow.spec, Some(&flow.spec_yaml), &reg)?;
    Ok(Json(json!({ "pack": pack })))
}

#[derive(Debug, Deserialize)]
struct ImportFlowPackBody {
    #[serde(default, alias = "project")]
    project_slug: Option<String>,
    pack: FlowPack,
    #[serde(default, alias = "rename_id")]
    new_flow_id: Option<String>,
    #[serde(default, alias = "rename_name")]
    new_flow_name: Option<String>,
    #[serde(default)]
    enable: Option<bool>,
}

async fn import_flow_pack(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<ImportFlowPackBody>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let slug = resolve_project_slug(&state, body.project_slug).await?;
    if state.store.get_project(&slug).await?.is_none() {
        return Err(BridgeError::NotFound(format!("project '{slug}'")).into());
    }

    let reg = state.flow_engine.load_registry(&state, &slug, &[]).await?;
    let validated = validate_flow_pack(&body.pack, &reg)?;
    let mut imported_blocks = Vec::with_capacity(validated.blocks.len());
    for mut block in validated.blocks {
        block.source = BlockLayer::ProjectDb;
        let markdown = if block.markdown.trim().is_empty() {
            render_block_markdown(&block)?
        } else {
            block.markdown.clone()
        };
        let saved = state
            .store
            .upsert_flow_block(UpsertFlowBlockInput {
                project_slug: slug.clone(),
                markdown,
                definition: block,
                source: Some(BlockLayer::ProjectDb),
            })
            .await?;
        imported_blocks.push(saved.definition);
    }

    let mut spec = validated.spec;
    if let Some(new_id) = clean_opt(body.new_flow_id) {
        spec.id = new_id;
    }
    if let Some(new_name) = clean_opt(body.new_flow_name) {
        spec.name = new_name;
    }
    if let Some(enabled) = body.enable {
        spec.enabled = enabled;
    }
    spec.project_slug = Some(slug.clone());
    spec.source = FlowSource::User;
    let spec_yaml = render_flow_yaml(&spec)?;
    let flow = state
        .store
        .upsert_flow(UpsertFlowInput {
            id: Some(spec.id.clone()),
            project_slug: slug,
            name: Some(spec.name.clone()),
            description: Some(spec.description.clone()),
            spec_yaml: Some(spec_yaml),
            spec,
            source: FlowSource::User,
            builtin_id: None,
            enabled: body.enable,
            created_by: caller.agent_id,
        })
        .await?;

    let result = FlowPackImportResult {
        flow,
        imported_blocks,
        skipped_blocks: Vec::new(),
        warnings: validated.warnings,
    };
    Ok((
        StatusCode::CREATED,
        Json(serde_json::to_value(result).unwrap_or_else(|_| json!({}))),
    ))
}

// ---------------------------------------------------------------------------
// Inbound Webhooks
// ---------------------------------------------------------------------------

async fn receive_webhook(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    AxumPath((project, hook_id)): AxumPath<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let parsed: Value = if body.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&body)
            .map_err(|e| ApiError::bad_request(format!("invalid JSON webhook body: {e}")))?
    };
    let runs = handle_webhook(&state, &project, &hook_id, &headers, &body, parsed).await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({
            "accepted": true,
            "project_slug": project,
            "hook_id": hook_id,
            "triggered_runs": runs,
        })),
    ))
}
