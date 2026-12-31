//! REST handlers for bootstrap, projects, agents, bridges, config snippets, GitHub sync, and tokens.

use std::collections::{BTreeMap, BTreeSet};

use axum::Json;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bridge_core::{
    AgentPresence, AgentRole, ApprovalFilter, ApprovalState, BridgeError, CreateToken,
    CreatedToken, DISPATCHED_SESSION_HEADER, DispatchRunFilter, MAX_AGENT_AVATAR_BYTES,
    MAX_PROJECT_ICON_BYTES, MemberRole, Project, ReadMessagesFilter, RegisterAgent,
    SUBAGENT_CHANNEL_PREFIX, SubagentFilter, ThreadFilter, TokenRecord, UpsertProject,
    redact_webhook_url, validate_discord_webhook_url, validate_http_url,
};
use bridge_mcp::{
    McpCaller, ProjectReach, authorize_project_codepaths, authorize_project_default_branch,
    authorize_project_repo, reach,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::auth::{require_admin, require_write};
use crate::error::{ApiError, ApiResult};
use crate::hooks::BridgesStatusResponse;
use crate::review_summary::ReviewSummary;
use crate::routes::attachments::decode_base64_payload;
use crate::routes::autopilots::onboard_project_autopilots;
use crate::routes::dispatch::hide_admin_settings;
use crate::routes::dispatch_config::{enroll_new_project_in_dispatch, resolve_local_checkout_dir};
use crate::routes::telemetry::{
    TelemetrySignals, compute_agent_telemetry_with_loaded, load_signals,
};
use crate::routes::{clean_opt, extract_caller, resolve_actor, resolve_self_actor};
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
const BOOTSTRAP_CORE_CHANNELS: &[(&str, usize)] =
    &[("general", 40), ("reviews", 25), ("merges", 20)];

/// Loads the newest project-wide messages plus a guaranteed slice of each core chat channel
/// (`#general`, `#reviews`, `#merges`) so high-volume item/review activity can never crowd
/// `#general` out of initial bootstrap payloads.
async fn load_bootstrap_messages(
    store: &dyn bridge_core::BridgeStore,
    reach: &ProjectReach,
    active_project: Option<&str>,
) -> ApiResult<Vec<bridge_core::Message>> {
    let mut by_seq: BTreeMap<i64, bridge_core::Message> = BTreeMap::new();
    let project_wide = reach::read_messages(
        store,
        reach,
        ReadMessagesFilter {
            project_slug: active_project.map(ToString::to_string),
            limit: Some(BOOTSTRAP_MESSAGE_LIMIT),
            ..Default::default()
        },
    )
    .await?;
    for msg in project_wide {
        by_seq.insert(msg.seq, msg);
    }

    if let Some(slug) = active_project {
        for &(channel, limit) in BOOTSTRAP_CORE_CHANNELS {
            let channel_msgs = reach::read_messages(
                store,
                reach,
                ReadMessagesFilter {
                    project_slug: Some(slug.to_string()),
                    channel: Some(channel.to_string()),
                    limit: Some(limit),
                    ..Default::default()
                },
            )
            .await?;
            for msg in channel_msgs {
                by_seq.insert(msg.seq, msg);
            }
        }
    }

    Ok(by_seq.into_values().collect())
}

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

#[derive(Debug, Serialize)]
struct ProjectMemberProfile {
    handle: String,
    display_name: String,
    role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    avatar_url: Option<String>,
}

/// Lists active human participants of `active_project` (invited members via their sign-in handle
/// plus the hub owner) so mention autocomplete, human badges, and custom profiles stay
/// authoritative for everyone in the project without exposing other projects or non-sign-in agent
/// tokens.
async fn load_bootstrap_project_members(
    state: &AppState,
    active_project: Option<&str>,
    profiles_by_handle: &BTreeMap<String, bridge_core::UserProfile>,
) -> ApiResult<Vec<ProjectMemberProfile>> {
    let Some(slug) = active_project else {
        return Ok(Vec::new());
    };
    let members = state.store.list_members().await?;
    let memberships = state
        .store
        .list_project_memberships(None, Some(slug))
        .await?;
    let tokens = state.store.list_tokens().await?;

    let mut by_handle: BTreeMap<String, ProjectMemberProfile> = BTreeMap::new();

    // Hub owner sign-in handle(s) so invited members can immediately mention the owner.
    for tok in tokens
        .iter()
        .filter(|t| t.revoked_at.is_none() && t.member_id.is_none() && t.role == AgentRole::Admin)
    {
        let key = tok.agent_id.trim().to_ascii_lowercase();
        if key.is_empty() || by_handle.contains_key(&key) {
            continue;
        }
        let custom = profiles_by_handle.get(&key);
        let display_name = custom
            .and_then(|p| p.display_name.clone())
            .unwrap_or_else(|| {
                let mut chars = tok.agent_id.chars();
                match chars.next() {
                    Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                    None => tok.agent_id.clone(),
                }
            });
        by_handle.insert(
            key,
            ProjectMemberProfile {
                handle: tok.agent_id.clone(),
                display_name,
                role: "owner".to_string(),
                avatar_url: custom.and_then(|p| p.avatar_url.clone()),
            },
        );
    }

    // Active invited members who belong to this project, using strictly their human sign-in token.
    for membership in memberships {
        let Some(member) = members
            .iter()
            .find(|m| m.id == membership.member_id && m.revoked_at.is_none())
        else {
            continue;
        };
        let sign_in_id = state.store.member_sign_in_token_id(&member.id).await?;
        let Some(sign_in_tok) = sign_in_id.and_then(|tid| {
            tokens
                .iter()
                .find(|t| t.id == tid && t.revoked_at.is_none())
        }) else {
            continue;
        };
        let key = sign_in_tok.agent_id.trim().to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        let custom = profiles_by_handle.get(&key);
        by_handle.insert(
            key,
            ProjectMemberProfile {
                handle: sign_in_tok.agent_id.clone(),
                display_name: custom
                    .and_then(|p| p.display_name.clone())
                    .unwrap_or_else(|| member.display_name.clone()),
                role: membership.role.as_str().to_string(),
                avatar_url: custom.and_then(|p| p.avatar_url.clone()),
            },
        );
    }

    let mut list: Vec<ProjectMemberProfile> = by_handle.into_values().collect();
    list.sort_by(|a, b| {
        a.display_name
            .to_ascii_lowercase()
            .cmp(&b.display_name.to_ascii_lowercase())
            .then_with(|| a.handle.cmp(&b.handle))
    });
    Ok(list)
}

const PENDING_APPROVALS_BOOTSTRAP_LIMIT: usize = 200;

async fn load_bootstrap_approvals(
    state: &AppState,
    reach: &ProjectReach,
    active_project: Option<&str>,
) -> ApiResult<(
    Vec<bridge_core::ApprovalRequest>,
    Vec<bridge_core::ApprovalRequest>,
    usize,
)> {
    let store = state.store.as_ref();
    let approvals = reach::list_approvals(
        store,
        reach,
        ApprovalFilter {
            project_slug: active_project.map(ToString::to_string),
            channel: None,
            state: None,
            limit: Some(50),
        },
    )
    .await?;
    let pending_approvals = reach::list_approvals(
        store,
        reach,
        ApprovalFilter {
            project_slug: active_project.map(ToString::to_string),
            channel: None,
            state: Some(ApprovalState::Pending),
            limit: Some(PENDING_APPROVALS_BOOTSTRAP_LIMIT),
        },
    )
    .await?;
    let pending_approvals_total = if active_project.is_some()
        || pending_approvals.len() < PENDING_APPROVALS_BOOTSTRAP_LIMIT
    {
        pending_approvals.len()
    } else {
        reach::count_pending_approvals(store, reach).await?
    };
    Ok((approvals, pending_approvals, pending_approvals_total))
}

/// What bootstrap says about the dispatcher. Its settings, routes and waiters are the owner's, so
/// a member only learns whether it is paused, plus the runs `GET /api/runs` would give them.
async fn load_bootstrap_dispatch(
    state: &AppState,
    caller: &McpCaller,
    signals: &TelemetrySignals,
    active_project: Option<&str>,
) -> ApiResult<Value> {
    let owner = caller.member.is_none() && caller.held_to.is_none();
    let mut control = state.store.get_dispatch_control().await?;
    let (agent_settings, project_settings) = if owner {
        (
            state.store.list_agent_dispatch_settings().await?,
            state
                .dispatch_baseline
                .annotate(state.store.list_project_dispatch_settings().await?),
        )
    } else {
        control.updated_at = String::new();
        control.updated_by = None;
        control.cursor_seq = None;
        (Vec::new(), Vec::new())
    };
    let routes: Vec<&bridge_core::SessionRoute> = signals
        .routes
        .iter()
        .filter(|r| active_project.is_none_or(|p| r.project_slug == p))
        .collect();
    let runs = caller.reach(MemberRole::Contributor);
    let run_filter = |active_only, limit| DispatchRunFilter {
        project_slug: active_project.map(ToString::to_string),
        active_only,
        limit: Some(limit),
        ..Default::default()
    };
    let active_runs =
        reach::query_dispatch_runs(state.store.as_ref(), &runs, run_filter(true, 100)).await?;
    let recent_runs =
        reach::query_dispatch_runs(state.store.as_ref(), &runs, run_filter(false, 24)).await?;

    Ok(json!({
        "control": control,
        "routes": routes,
        "waiters": signals.waiters,
        "agent_settings": agent_settings,
        "project_settings": hide_admin_settings(caller, project_settings),
        "active_runs": active_runs,
        "recent_runs": recent_runs,
    }))
}

/// `GET /api/bootstrap?project=<slug>`
///
/// A member gets only their own projects.
#[allow(clippy::too_many_lines)]
pub async fn get_bootstrap(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<ProjectQuery>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    let requested = clean_opt(query.project);
    let reach = caller.reach(MemberRole::Viewer);

    let mut projects: Vec<Project> = state
        .store
        .list_projects()
        .await?
        .into_iter()
        .map(redact_project)
        .collect();
    reach.retain(&mut projects, |project| &project.slug);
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

    // Fetch global snapshots once (single batch review query) and reuse for both bootstrap and telemetry.
    let signals = load_signals(&state, &caller).await?;
    let agent_telemetry = compute_agent_telemetry_with_loaded(
        &state,
        &signals.context(&caller, active_project.as_deref()),
    )
    .await?;
    let dispatch =
        load_bootstrap_dispatch(&state, &caller, &signals, active_project.as_deref()).await?;
    let TelemetrySignals {
        agents,
        items: all_items,
        reviews: all_reviews,
        review_summaries: all_review_summaries,
        locks: all_locks,
        typing: all_typing,
        ..
    } = signals;

    let items: Vec<bridge_core::WorkItem> = all_items
        .into_iter()
        .filter(|i| {
            active_project
                .as_deref()
                .is_none_or(|p| i.project_slug == p)
        })
        .collect();
    let active_item_ids: BTreeSet<&str> = items.iter().map(|i| i.id.as_str()).collect();
    let reviews: Vec<bridge_core::ReviewRecord> = all_reviews
        .into_iter()
        .filter(|r| active_item_ids.contains(r.item_id.as_str()))
        .collect();
    let review_summaries: BTreeMap<String, ReviewSummary> = all_review_summaries
        .into_iter()
        .filter(|(id, _)| active_item_ids.contains(id.as_str()))
        .collect();
    let locks: Vec<bridge_core::ResourceLock> = all_locks
        .into_iter()
        .filter(|l| {
            active_project
                .as_deref()
                .is_none_or(|p| l.project_slug == p)
        })
        .collect();
    let typing: Vec<bridge_core::TypingIndicator> = all_typing
        .into_iter()
        .filter(|t| {
            active_project
                .as_deref()
                .is_none_or(|p| t.project_slug == p)
                && (caller.member.is_none() || !t.channel.starts_with(SUBAGENT_CHANNEL_PREFIX))
        })
        .collect();
    let messages =
        load_bootstrap_messages(state.store.as_ref(), &reach, active_project.as_deref()).await?;
    let threads = reach::list_threads(
        state.store.as_ref(),
        &reach,
        ThreadFilter {
            project_slug: active_project.clone(),
            ..Default::default()
        },
    )
    .await?;
    let latest_seq = state.store.latest_seq().await?;
    let (approvals, pending_approvals, pending_approvals_total) =
        load_bootstrap_approvals(&state, &reach, active_project.as_deref()).await?;
    // A member with no project has none to scope this to, and follows outlive a lost role.
    let followed_thread_ids = if reach.is_all() || active_project.is_some() {
        state
            .store
            .list_followed_threads(&caller.agent_id, active_project.as_deref())
            .await?
    } else {
        Vec::new()
    };
    let custom_channels: Vec<String> = if let Some(ref slug) = active_project {
        state
            .store
            .list_channels(slug)
            .await?
            .into_iter()
            .map(|c| c.name)
            .collect()
    } else {
        Vec::new()
    };
    let milestones = match active_project.as_deref() {
        Some(slug) => state.store.list_milestones(slug).await?,
        None => Vec::new(),
    };
    let profiles_by_handle: BTreeMap<String, bridge_core::UserProfile> = state
        .store
        .list_user_profiles()
        .await?
        .into_iter()
        .map(|p| (p.handle.to_ascii_lowercase(), p))
        .collect();
    let project_members =
        load_bootstrap_project_members(&state, active_project.as_deref(), &profiles_by_handle)
            .await?;
    let caller_profile = profiles_by_handle.get(&caller.agent_id.trim().to_ascii_lowercase());
    let caller_display_name = caller_profile
        .and_then(|p| p.display_name.clone())
        .or_else(|| caller.member.as_deref().map(|m| m.display_name.clone()));
    let caller_avatar_url = caller_profile.and_then(|p| p.avatar_url.clone());
    let notification_prefs = state.store.get_notification_prefs(&caller.agent_id).await?;
    // The hub's GitHub and Discord connections are the owner's.
    let bridges = if reach.is_all() {
        state
            .bridges
            .snapshot_for_project(active_repo, active_discord)
    } else {
        BridgesStatusResponse::default()
    };
    let auth = AuthStatus {
        required: state.auth.is_auth_required(),
        dev_no_auth: state.auth.dev_no_auth,
    };

    let mut payload = json!({
        "projects": projects,
        "active_project": active_project,
        "project_members": project_members,
        "agents": agents,
        "items": items,
        "milestones": milestones,
        "reviews": reviews,
        "review_summaries": review_summaries,
        "locks": locks,
        "messages": messages,
        "threads": threads,
        "typing": typing,
        "approvals": approvals,
        "pending_approvals": pending_approvals,
        "pending_approvals_total": pending_approvals_total,
        "followed_thread_ids": followed_thread_ids,
        "channels": custom_channels,
        "notification_prefs": notification_prefs,
        "dispatch": dispatch,
        "agent_telemetry": agent_telemetry,
        "latest_seq": latest_seq,
        "bridges": bridges,
        "auth": auth,
        "caller": {
            "agent_id": caller.agent_id,
            "role": caller.role,
            "display_name": caller_display_name,
            "avatar_url": caller_avatar_url,
            // Where a member's sign-in may decide approval cards, so the app offers it there.
            "approves_in": match caller.member.as_deref() {
                Some(member) => {
                    state
                        .store
                        .list_member_approval_projects(&member.member_id)
                        .await?
                }
                None => Vec::new(),
            },
        },
    });
    if caller.member.is_none()
        && caller.held_to.is_none()
        && let Some(obj) = payload.as_object_mut()
    {
        attach_owner_bootstrap_fields(&state, active_project.as_deref(), obj).await?;
    }
    Ok(Json(payload))
}

async fn attach_owner_bootstrap_fields(
    state: &AppState,
    active_project: Option<&str>,
    obj: &mut serde_json::Map<String, Value>,
) -> ApiResult<()> {
    obj.insert(
        "build_leases".to_string(),
        serde_json::to_value(state.build_leases.snapshot())
            .map_err(|err| ApiError(BridgeError::Storage(err.to_string())))?,
    );
    let subagents = state
        .store
        .list_subagents(SubagentFilter {
            project_slug: active_project.map(ToString::to_string),
            limit: Some(30),
            ..Default::default()
        })
        .await?;
    obj.insert(
        "subagents".to_string(),
        serde_json::to_value(subagents)
            .map_err(|err| ApiError(BridgeError::Storage(err.to_string())))?,
    );
    Ok(())
}

/// `GET /api/projects`
pub async fn list_projects(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
) -> ApiResult<Json<Vec<Project>>> {
    let caller = extract_caller(caller_ext)?;
    let mut projects: Vec<Project> = state
        .store
        .list_projects()
        .await?
        .into_iter()
        .map(redact_project)
        .collect();
    caller
        .reach(MemberRole::Viewer)
        .retain(&mut projects, |project| &project.slug);
    Ok(Json(projects))
}

/// `POST /api/projects`
pub async fn upsert_project(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    headers: HeaderMap,
    Json(mut input): Json<UpsertProject>,
) -> ApiResult<Json<Project>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;

    let is_new_project = state.store.get_project(input.slug.trim()).await?.is_none();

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

    input.repo = authorize_project_repo(
        state.store.as_ref(),
        &caller,
        &input.slug,
        input.repo.take(),
    )
    .await?;
    input.default_branch = authorize_project_default_branch(
        state.store.as_ref(),
        &caller,
        &input.slug,
        input.default_branch.take(),
    )
    .await?;
    input.codepaths = authorize_project_codepaths(
        state.store.as_ref(),
        &caller,
        &input.slug,
        input.codepaths.take(),
    )
    .await?;

    let project = redact_project(state.store.upsert_project(input).await?);
    state.memory_engine.invalidate_project_recall(&project.slug);
    if is_new_project
        && caller.role == AgentRole::Admin
        && !headers.contains_key(DISPATCHED_SESSION_HEADER)
        && let Some(cwd) = resolve_local_checkout_dir(&project.slug, &project.codepaths)
    {
        if let Err(err) = enroll_new_project_in_dispatch(&state, &project.slug, &cwd).await {
            tracing::warn!(
                slug = %project.slug,
                error = %err,
                "auto-enrolling newly created project in dispatch.toml failed"
            );
        }
        if let Err(err) = onboard_project_autopilots(
            &state,
            &project.slug,
            &caller.agent_id,
            Some(&cwd),
            None,
            false,
        )
        .await
        {
            tracing::warn!(
                slug = %project.slug,
                error = %err,
                "auto-onboarding language maintenance autopilots for new project failed"
            );
        }
    }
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

#[derive(Debug, Deserialize)]
pub struct SetProjectIconRequest {
    #[serde(default)]
    icon_base64: Option<String>,
    #[serde(default)]
    attachment_id: Option<String>,
    #[serde(default)]
    remove_icon: Option<bool>,
}

fn build_immutable_image_response(content_type: &str, data: Vec<u8>) -> Response {
    let mut resp = Response::new(axum::body::Body::from(data));
    *resp.status_mut() = StatusCode::OK;
    let headers = resp.headers_mut();
    let content_type = HeaderValue::from_str(content_type)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    headers.insert(header::CONTENT_TYPE, content_type);
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("sandbox; default-src 'none'"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=31536000, immutable"),
    );
    resp.into_response()
}

/// `GET /api/projects/{slug}/icon` streams the stored raster icon for a project.
pub async fn get_project_icon(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
) -> ApiResult<Response> {
    let _caller = extract_caller(caller_ext)?;
    let Some(stored) = state.store.get_project_icon(slug.trim()).await? else {
        return Err(ApiError::not_found(format!("icon for project '{slug}'")));
    };
    Ok(build_immutable_image_response(
        &stored.content_type,
        stored.data,
    ))
}

fn extract_attachment_id(raw: &str) -> &str {
    let without_query = raw.split(['?', '#']).next().unwrap_or(raw);
    without_query
        .rsplit_once("/api/attachments/")
        .map_or(without_query, |(_, tail)| tail)
        .trim_matches('/')
}

/// `PUT /api/projects/{slug}/icon` sets or clears a project's custom icon (owner/hub agents).
pub async fn set_project_icon(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
    Json(body): Json<SetProjectIconRequest>,
) -> ApiResult<Json<Project>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let slug = slug.trim();

    let icon_bytes = if body.remove_icon == Some(true) {
        None
    } else if let Some(raw_b64) = body
        .icon_base64
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let (_mime, bytes) = decode_base64_payload(raw_b64, MAX_PROJECT_ICON_BYTES)?;
        Some(bytes)
    } else if let Some(att_raw) = body
        .attachment_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let att_id = extract_attachment_id(att_raw);
        let stored = state.store.get_attachment(att_id).await?;
        if !stored.meta.project_slug.eq_ignore_ascii_case(slug) {
            return Err(ApiError(BridgeError::InvalidInput(format!(
                "attachment '{att_id}' belongs to project '{}', not '{slug}'",
                stored.meta.project_slug
            ))));
        }
        Some(stored.data)
    } else {
        return Err(ApiError(BridgeError::InvalidInput(
            "provide icon_base64, attachment_id, or remove_icon=true".to_string(),
        )));
    };

    let updated = redact_project(state.store.set_project_icon(slug, icon_bytes).await?);
    Ok(Json(updated))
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

    let model = caller
        .effective_model(&agent_id, Some(body.model))
        .unwrap_or_default();
    let agent = state
        .store
        .register_agent(RegisterAgent {
            agent_id,
            display_name,
            model,
            environment: body.environment,
            capabilities: body.capabilities,
            avatar_url,
        })
        .await?;
    Ok(Json(agent))
}

#[derive(Debug, Deserialize)]
pub struct SetAgentAvatarRequest {
    #[serde(default)]
    avatar_base64: Option<String>,
    #[serde(default)]
    attachment_id: Option<String>,
    #[serde(default)]
    remove_avatar: Option<bool>,
}

/// `GET /api/agents/{id}/avatar` streams the hub-stored raster avatar for a registered agent.
pub async fn get_agent_avatar(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let _caller = extract_caller(caller_ext)?;
    let Some(stored) = state.store.get_agent_avatar(id.trim()).await? else {
        return Err(ApiError::not_found(format!("avatar for agent '{id}'")));
    };
    Ok(build_immutable_image_response(
        &stored.content_type,
        stored.data,
    ))
}

/// `PUT /api/agents/{id}/avatar` sets or clears a registered agent's hub-stored raster avatar.
///
/// Hub admins may update any registered agent; non-admin agents may only update their own avatar.
pub async fn set_agent_avatar(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(body): Json<SetAgentAvatarRequest>,
) -> ApiResult<Json<AgentPresence>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let agent_id = resolve_self_actor(Some(id), &caller)?;

    let avatar_bytes = if body.remove_avatar == Some(true) {
        None
    } else if let Some(raw_b64) = body
        .avatar_base64
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let (_mime, bytes) = decode_base64_payload(raw_b64, MAX_AGENT_AVATAR_BYTES)?;
        Some(bytes)
    } else if let Some(att_raw) = body
        .attachment_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let att_id = extract_attachment_id(att_raw);
        let stored = state.store.get_attachment(att_id).await?;
        Some(stored.data)
    } else {
        return Err(ApiError(BridgeError::InvalidInput(
            "provide avatar_base64, attachment_id, or remove_avatar=true".to_string(),
        )));
    };

    let updated = state
        .store
        .set_agent_avatar(&agent_id, avatar_bytes)
        .await?;
    Ok(Json(updated))
}

/// `GET /api/bridges/status`
pub async fn get_bridges_status(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
) -> ApiResult<Json<BridgesStatusResponse>> {
    let _caller = extract_caller(caller_ext)?;
    let projects = state.store.list_projects().await?;
    let first_repo = projects
        .iter()
        .find_map(|p| p.repo.as_deref().map(str::trim).filter(|s| !s.is_empty()));
    let first_discord = projects.iter().find_map(|p| {
        p.discord_channel_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    });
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
    let caller = extract_caller(caller_ext)?;
    let base_url = resolve_request_base_url(&headers, &state.hub_public_url);
    let project = clean_opt(query.project);
    let mut resp = build_config_snippets(&base_url, project.as_deref(), None);
    if caller.member.is_some() || caller.held_to.is_some() {
        resp.snippets.retain(|s| s.id != "tunnel");
    }
    Ok(Json(resp))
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
