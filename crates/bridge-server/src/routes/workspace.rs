//! REST handlers for bootstrap, projects, agents, bridges, config snippets, GitHub sync, and tokens.

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use bridge_core::{
    AgentPresence, AgentRole, ApprovalFilter, BridgeError, CreateToken, CreatedToken,
    DispatchRouteFilter, ItemFilter, Project, ReadMessagesFilter, RegisterAgent, ThreadFilter,
    TokenRecord, UpsertProject, redact_webhook_url, validate_discord_webhook_url,
    validate_http_url,
};
use bridge_mcp::McpCaller;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::auth::{require_admin, require_write};
use crate::error::{ApiError, ApiResult};
use crate::hooks::BridgesStatusResponse;
use crate::review_summary::{ReviewSummary, compute_review_summary};
use crate::routes::telemetry::load_agent_telemetry;
use crate::routes::{clean_opt, extract_caller, resolve_actor};
use crate::snippets::{ConfigSnippetsResponse, build_config_snippets};
use crate::state::AppState;

fn redact_project(mut project: Project) -> Project {
    project.discord_webhook_url = project
        .discord_webhook_url
        .as_deref()
        .map(redact_webhook_url);
    project
}

const BOOTSTRAP_MESSAGE_LIMIT: usize = 60;

#[derive(Debug, Default, Deserialize)]
pub struct ProjectQuery {
    #[serde(default, alias = "project_slug")]
    pub project: Option<String>,
}

#[derive(Debug, Serialize)]
struct AuthStatus {
    required: bool,
    dev_no_auth: bool,
}

async fn load_bootstrap_dispatch(
    state: &AppState,
    active_project: Option<&str>,
) -> ApiResult<Value> {
    let control = state.store.get_dispatch_control().await?;
    let routes = state
        .store
        .list_session_routes(DispatchRouteFilter {
            project_slug: active_project.map(ToString::to_string),
            ..Default::default()
        })
        .await?;
    let waiters = state.store.list_active_waiters(None).await?;
    Ok(json!({
        "control": control,
        "routes": routes,
        "waiters": waiters,
    }))
}

async fn load_bootstrap_reviews(
    state: &AppState,
    items: &[bridge_core::WorkItem],
) -> ApiResult<(
    Vec<bridge_core::ReviewRecord>,
    BTreeMap<String, ReviewSummary>,
)> {
    let mut reviews = Vec::new();
    let mut review_summaries: BTreeMap<String, ReviewSummary> = BTreeMap::new();
    for item in items {
        let item_reviews = state.store.list_reviews(&item.id).await?;
        review_summaries.insert(item.id.clone(), compute_review_summary(item, &item_reviews));
        reviews.extend(item_reviews);
    }
    Ok((reviews, review_summaries))
}

/// `GET /api/bootstrap?project=<slug>`
pub async fn get_bootstrap(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<ProjectQuery>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    let requested = clean_opt(query.project);

    let projects: Vec<Project> = state
        .store
        .list_projects()
        .await?
        .into_iter()
        .map(redact_project)
        .collect();
    let active_project_obj = requested
        .as_deref()
        .and_then(|slug| projects.iter().find(|p| p.slug == slug))
        .or_else(|| projects.first())
        .cloned();
    let active_project = active_project_obj.as_ref().map(|p| p.slug.clone());
    let active_repo = active_project_obj.as_ref().and_then(|p| p.repo.as_deref());
    let active_discord = active_project_obj
        .as_ref()
        .and_then(|p| p.discord_channel_id.as_deref());

    let agents = state.store.list_agents().await?;
    let items = state
        .store
        .list_items(ItemFilter {
            project_slug: active_project.clone(),
            ..Default::default()
        })
        .await?;

    let (reviews, review_summaries) = load_bootstrap_reviews(&state, &items).await?;

    let locks = state.store.list_locks(active_project.as_deref()).await?;
    let messages = state
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: active_project.clone(),
            limit: Some(BOOTSTRAP_MESSAGE_LIMIT),
            ..Default::default()
        })
        .await?;
    let threads = state
        .store
        .list_threads(ThreadFilter {
            project_slug: active_project.clone(),
            ..Default::default()
        })
        .await?;
    let latest_seq = state.store.latest_seq().await?;
    let typing = state
        .store
        .list_typing(active_project.as_deref(), None)
        .await?;
    let dispatch = load_bootstrap_dispatch(&state, active_project.as_deref()).await?;
    let agent_telemetry = load_agent_telemetry(&state).await?;
    let approvals = state
        .store
        .list_approvals(ApprovalFilter {
            project_slug: active_project.clone(),
            state: None,
            limit: Some(50),
        })
        .await?;
    let pending_approvals_total = state.store.count_pending_approvals().await?;
    let followed_thread_ids = state
        .store
        .list_followed_threads(&caller.agent_id, active_project.as_deref())
        .await?;
    let bridges = state
        .bridges
        .snapshot_for_project(active_repo, active_discord);
    let auth = AuthStatus {
        required: state.auth.is_auth_required(),
        dev_no_auth: state.auth.dev_no_auth,
    };

    Ok(Json(json!({
        "projects": projects,
        "active_project": active_project,
        "agents": agents,
        "items": items,
        "reviews": reviews,
        "review_summaries": review_summaries,
        "locks": locks,
        "messages": messages,
        "threads": threads,
        "typing": typing,
        "approvals": approvals,
        "pending_approvals_total": pending_approvals_total,
        "followed_thread_ids": followed_thread_ids,
        "dispatch": dispatch,
        "agent_telemetry": agent_telemetry,
        "latest_seq": latest_seq,
        "bridges": bridges,
        "auth": auth,
        "caller": {
            "agent_id": caller.agent_id,
            "role": caller.role,
        },
    })))
}

/// `GET /api/projects`
pub async fn list_projects(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
) -> ApiResult<Json<Vec<Project>>> {
    let _caller = extract_caller(caller_ext)?;
    let projects = state
        .store
        .list_projects()
        .await?
        .into_iter()
        .map(redact_project)
        .collect();
    Ok(Json(projects))
}

/// `POST /api/projects`
pub async fn upsert_project(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(mut input): Json<UpsertProject>,
) -> ApiResult<Json<Project>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;

    if let Some(raw_webhook) = input.discord_webhook_url.take() {
        let trimmed = raw_webhook.trim();
        if caller.role != AgentRole::Admin {
            if !trimmed.is_empty() {
                return Err(ApiError(BridgeError::Forbidden));
            }
            let existing_has_webhook = state
                .store
                .get_project(input.slug.trim())
                .await?
                .and_then(|p| p.discord_webhook_url)
                .is_some();
            if existing_has_webhook {
                return Err(ApiError(BridgeError::Forbidden));
            }
        } else if trimmed.is_empty() {
            input.discord_webhook_url = Some(String::new());
        } else {
            input.discord_webhook_url = Some(validate_discord_webhook_url(
                "discord_webhook_url",
                trimmed,
            )?);
        }
    }

    let project = redact_project(state.store.upsert_project(input).await?);
    Ok(Json(project))
}

/// `GET /api/projects/{slug}`
pub async fn get_project(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
) -> ApiResult<Json<Project>> {
    let _caller = extract_caller(caller_ext)?;
    let project = state
        .store
        .get_project(slug.trim())
        .await?
        .map(redact_project)
        .ok_or_else(|| ApiError::not_found(format!("project '{slug}'")))?;
    Ok(Json(project))
}

/// `GET /api/agents`
pub async fn list_agents(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
) -> ApiResult<Json<Vec<AgentPresence>>> {
    let _caller = extract_caller(caller_ext)?;
    let agents = state.store.list_agents().await?;
    Ok(Json(agents))
}

#[derive(Debug, Default, Deserialize)]
pub struct RegisterAgentRequest {
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub environment: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub avatar_url: Option<String>,
}

/// `POST /api/agents`
pub async fn register_agent(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<RegisterAgentRequest>,
) -> ApiResult<Json<AgentPresence>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let agent_id = resolve_actor(body.agent_id, &caller)?;
    let display_name = clean_opt(body.display_name).unwrap_or_else(|| agent_id.clone());
    let avatar_url = match body.avatar_url {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Some(String::new())
            } else {
                Some(validate_http_url("avatar_url", trimmed)?)
            }
        }
        None => None,
    };

    let agent = state
        .store
        .register_agent(RegisterAgent {
            agent_id,
            display_name,
            model: body.model,
            environment: body.environment,
            capabilities: body.capabilities,
            avatar_url,
        })
        .await?;
    Ok(Json(agent))
}

/// `GET /api/bridges/status`
pub async fn get_bridges_status(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
) -> ApiResult<Json<BridgesStatusResponse>> {
    let _caller = extract_caller(caller_ext)?;
    let projects = state.store.list_projects().await?;
    let first_repo = projects.iter().find_map(|p| p.repo.as_deref());
    let first_discord = projects
        .iter()
        .find_map(|p| p.discord_channel_id.as_deref());
    Ok(Json(
        state
            .bridges
            .snapshot_for_project(first_repo, first_discord),
    ))
}

/// `GET /api/config-snippets?project=<slug>`
pub async fn get_config_snippets(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    headers: HeaderMap,
    Query(query): Query<ProjectQuery>,
) -> ApiResult<Json<ConfigSnippetsResponse>> {
    let _caller = extract_caller(caller_ext)?;
    let base_url = resolve_request_base_url(&headers, &state.hub_public_url);
    let project = clean_opt(query.project);
    Ok(Json(build_config_snippets(
        &base_url,
        project.as_deref(),
        None,
    )))
}

#[derive(Debug, Default, Deserialize)]
pub struct GitHubSyncRequest {
    #[serde(default, alias = "project")]
    pub project_slug: Option<String>,
    #[serde(default)]
    pub pr_numbers: Option<Vec<u64>>,
}

/// `POST /api/github/sync`
pub async fn post_github_sync(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    payload: Option<Json<GitHubSyncRequest>>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let req = payload.map_or_else(GitHubSyncRequest::default, |Json(v)| v);

    let project_slug = if let Some(slug) = clean_opt(req.project_slug) {
        slug
    } else {
        let projects = state.store.list_projects().await?;
        projects.into_iter().next().map(|p| p.slug).ok_or_else(|| {
            ApiError(BridgeError::InvalidInput(
                "project_slug is required when no projects exist".to_string(),
            ))
        })?
    };

    let report = state
        .hooks
        .sync_github(&project_slug, req.pr_numbers)
        .await?;
    Ok(Json(report))
}

/// `GET /api/tokens` (admin only)
pub async fn list_tokens(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
) -> ApiResult<Json<Vec<TokenRecord>>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let tokens = state.store.list_tokens().await?;
    Ok(Json(tokens))
}

/// `POST /api/tokens` (admin only)
pub async fn create_token(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(input): Json<CreateToken>,
) -> ApiResult<(StatusCode, Json<CreatedToken>)> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let created = state.store.create_token(input).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

/// `DELETE /api/tokens/{id}` (admin only)
pub async fn revoke_token(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<TokenRecord>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let revoked = state.store.revoke_token(id.trim()).await?;
    Ok(Json(revoked))
}

fn resolve_request_base_url(headers: &HeaderMap, fallback: &str) -> String {
    let Some(host) = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|h| !h.is_empty() && is_safe_host_header(h))
    else {
        return fallback.to_string();
    };

    let scheme = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|proto| matches!(*proto, "http" | "https"))
        .unwrap_or("http");

    format!("{scheme}://{host}")
}

fn is_safe_host_header(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 255
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'))
}
