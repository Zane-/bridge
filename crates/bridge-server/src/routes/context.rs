//! REST handlers for the generic Context Lifecycle Hook Engine.
//!
//! - `POST /api/projects/{slug}/context/pre-turn` — run pre-turn context hooks (`Viewer+`
//!   read-only; `record_telemetry` with `run_id` requires `Contributor+` write access).
//! - `POST /api/projects/{slug}/context/post-turn` — dispatch post-turn context hooks
//!   (`Contributor+`; derives `trusted_origin` strictly server-side; async by default, `?sync=true`
//!   for synchronous execution).
//! - `POST /api/projects/{slug}/context/session-event` — fan out session lifecycle events
//!   (`Contributor+`; `shutdown` requires Hub owner/admin).
//! - `GET /api/runs/{id}/context-trace` — inspect persisted per-hook traces for a run (`Viewer+`
//!   on non-subagent runs; Hub owner/admin only on `subagent:` runs).
//! - `GET /api/projects/{slug}/hooks/settings` — list registered hooks & effective settings
//!   (`Viewer+`).
//! - `PATCH /api/projects/{slug}/hooks/settings/{hook_id}` — update per-project hook overrides
//!   (Hub owner/admin only).

use std::sync::Arc;

use axum::extract::{Extension, Path, Query, State};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use bridge_core::{
    AgentRole, BridgeError, DispatchRunState, MemberRole, MessageSource, Origin, PermissionProfile,
    PostTurnContext, PostTurnHookResponse, PreTurnContext, PreTurnHookResponse,
    ProjectHookDescriptor, ProjectHooksSettingsResponse, RunContextTraceResponse,
    SUBAGENT_CHANNEL_PREFIX, SessionLifecycleEvent, SessionLifecycleKind, UpdateProjectHookSetting,
};
use bridge_mcp::McpCaller;
use serde::{Deserialize, Serialize};

use crate::auth::require_write;
use crate::error::{ApiError, ApiResult};
use crate::routes::{clean_opt, extract_caller};
use crate::state::AppState;

/// Mounts all Context Lifecycle Hook REST routes.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/projects/{slug}/context/pre-turn",
            post(run_pre_turn_hooks),
        )
        .route(
            "/api/projects/{slug}/context/post-turn",
            post(run_post_turn_hooks),
        )
        .route(
            "/api/projects/{slug}/context/session-event",
            post(post_session_event),
        )
        .route("/api/runs/{id}/context-trace", get(list_run_context_trace))
        .route(
            "/api/projects/{slug}/hooks/settings",
            get(list_project_hook_settings),
        )
        .route(
            "/api/projects/{slug}/hooks/settings/{hook_id}",
            patch(update_project_hook_setting),
        )
}

const fn is_hub_owner_admin(caller: &McpCaller) -> bool {
    matches!(caller.role, AgentRole::Admin)
        && caller.member.is_none()
        && caller.held_to.is_none()
        && caller.call.is_none()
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

async fn authorize_run_scoped_write(
    state: &AppState,
    caller: &McpCaller,
    is_admin: bool,
    project_slug: &str,
    agent_id: Option<&str>,
    run_id: Option<&str>,
) -> ApiResult<()> {
    // A Hub-owner dispatcher using a shared Admin `hub_token` may be held to a single project for
    // a member-started turn (`caller.held_to.is_some()`). Permit it to report context hooks strictly
    // for that exact `dispatched_run_id` and its owning `run.agent_id` (never `subagent:` runs, and
    // `derive_post_turn_trusted_origin` still forces `trusted_origin = false`).
    let held_admin_for_same_run = matches!(caller.role, AgentRole::Admin)
        && caller.member.is_none()
        && caller.call.is_none()
        && caller.held_to.is_some()
        && caller.dispatched
        && run_id.is_some_and(|rid| {
            caller
                .dispatched_run_id
                .as_deref()
                .is_some_and(|dispatched_rid| dispatched_rid.trim() == rid)
        });

    if !is_admin
        && !held_admin_for_same_run
        && let Some(aid) = agent_id
        && !aid.eq_ignore_ascii_case(caller.agent_id.trim())
    {
        return Err(ApiError(BridgeError::Forbidden));
    }
    if let Some(rid) = run_id {
        match state.store.get_dispatch_run(rid).await? {
            Some(run) => {
                if !run.project_slug.eq_ignore_ascii_case(project_slug) {
                    return Err(ApiError(BridgeError::Forbidden));
                }
                if !is_admin {
                    if (caller.member.is_some() || caller.held_to.is_some())
                        && run.scope_key.trim().starts_with(SUBAGENT_CHANNEL_PREFIX)
                    {
                        return Err(ApiError(BridgeError::Forbidden));
                    }
                    if held_admin_for_same_run {
                        if let Some(aid) = agent_id
                            && !aid.eq_ignore_ascii_case(run.agent_id.trim())
                        {
                            return Err(ApiError(BridgeError::Forbidden));
                        }
                    } else if !run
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
    Ok(())
}

/// Strictly derives [`PostTurnContext::trusted_origin`] server-side, completely ignoring any
/// caller-supplied `trusted_origin` flag.
///
/// Mirrors `resolve_write_context` anti-poisoning boundaries:
/// - Invited members, held turns, voice-call tokens, and read-only tokens always fail closed
///   (`false`).
/// - Dispatched CLI sessions (or dispatcher post-turn notifications) are trusted ONLY when holding
///   an active (`Claimed | Running`) `WorktreeEdit` run on `project_slug` owned by `caller.agent_id`
///   (or dispatched via a Hub Owner Admin token) matching `body_run_id` (if set), with
///   `Origin::is_owner_only`, non-external `trigger_source`, and
///   `!dispatch_run_has_untrusted_trigger`.
/// - Non-dispatched Hub Owner Admins are trusted unless they attach a `run_id` belonging to an
///   untrusted, non-`WorktreeEdit`, or cross-project dispatch run.
async fn derive_post_turn_trusted_origin(
    state: &AppState,
    caller: &McpCaller,
    project_slug: &str,
    body_run_id: Option<&str>,
) -> ApiResult<bool> {
    if caller.call.is_some()
        || !caller.role.can_write()
        || caller.member.is_some()
        || caller.held_to.is_some()
    {
        return Ok(false);
    }

    if caller.dispatched {
        if caller.dispatched_profile != Some(PermissionProfile::WorktreeEdit) {
            return Ok(false);
        }
        let Some(ref dispatched_run_id) = caller.dispatched_run_id else {
            return Ok(false);
        };
        if let Some(body_rid) = body_run_id
            && body_rid != dispatched_run_id.trim()
        {
            return Ok(false);
        }
        let Some(run) = state.store.get_dispatch_run(dispatched_run_id).await? else {
            return Ok(false);
        };
        if !is_hub_owner_admin(caller)
            && !run
                .agent_id
                .trim()
                .eq_ignore_ascii_case(caller.agent_id.trim())
        {
            return Ok(false);
        }
        if !matches!(
            run.state,
            DispatchRunState::Claimed | DispatchRunState::Running
        ) {
            return Ok(false);
        }
        if run.permission_profile != PermissionProfile::WorktreeEdit
            || !run.project_slug.trim().eq_ignore_ascii_case(project_slug)
        {
            return Ok(false);
        }
        if matches!(
            run.trigger_source,
            MessageSource::Discord | MessageSource::GitHub
        ) || state
            .store
            .dispatch_run_has_untrusted_trigger(&run.id)
            .await?
        {
            return Ok(false);
        }
        return Ok(run.origin.as_ref().is_some_and(Origin::is_owner_only));
    }

    if !is_hub_owner_admin(caller) {
        return Ok(false);
    }

    if let Some(rid) = body_run_id
        && let Some(run) = state.store.get_dispatch_run(rid).await?
        && (!run.project_slug.trim().eq_ignore_ascii_case(project_slug)
            || run.permission_profile != PermissionProfile::WorktreeEdit
            || matches!(
                run.trigger_source,
                MessageSource::Discord | MessageSource::GitHub
            )
            || !run.origin.as_ref().is_some_and(Origin::is_owner_only)
            || state
                .store
                .dispatch_run_has_untrusted_trigger(&run.id)
                .await?)
    {
        return Ok(false);
    }

    Ok(true)
}

// ---------------------------------------------------------------------------
// 1. POST /api/projects/{slug}/context/pre-turn
// ---------------------------------------------------------------------------

/// `POST /api/projects/{slug}/context/pre-turn`
async fn run_pre_turn_hooks(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
    Json(body): Json<PreTurnContext>,
) -> ApiResult<Json<PreTurnHookResponse>> {
    let caller = extract_caller(caller_ext)?;
    let clean_slug = require_project_exists(&state, &slug).await?;
    if !caller.reach(MemberRole::Viewer).includes(&clean_slug) {
        return Err(ApiError(BridgeError::Forbidden));
    }

    let is_admin = is_hub_owner_admin(&caller);
    let agent_id = clean_opt(body.agent_id);
    let run_id = clean_opt(body.run_id);
    let effective_record_telemetry = body.record_telemetry && run_id.is_some();

    if effective_record_telemetry {
        require_write(&caller)?;
        if !caller.reach(MemberRole::Contributor).includes(&clean_slug) {
            return Err(ApiError(BridgeError::Forbidden));
        }
        authorize_run_scoped_write(
            &state,
            &caller,
            is_admin,
            &clean_slug,
            agent_id.as_deref(),
            run_id.as_deref(),
        )
        .await?;
    }

    let ctx = PreTurnContext {
        project_slug: clean_slug,
        run_id,
        session_id: clean_opt(body.session_id),
        agent_id,
        mode: body.mode,
        query: body.query,
        touched_paths: body.touched_paths,
        known_pinned_revision: clean_opt(body.known_pinned_revision),
        recently_injected_ids: body.recently_injected_ids,
        record_telemetry: effective_record_telemetry,
        total_char_budget: body.total_char_budget,
    };

    let response = state.context_hooks.run_pre_turn(&ctx).await?;
    Ok(Json(response))
}

// ---------------------------------------------------------------------------
// 2. POST /api/projects/{slug}/context/post-turn
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
struct PostTurnQuery {
    #[serde(default)]
    sync: bool,
}

/// `POST /api/projects/{slug}/context/post-turn`
async fn run_post_turn_hooks(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
    Query(query): Query<PostTurnQuery>,
    Json(body): Json<PostTurnContext>,
) -> ApiResult<Json<PostTurnHookResponse>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let clean_slug = require_project_exists(&state, &slug).await?;
    if !caller.reach(MemberRole::Contributor).includes(&clean_slug) {
        return Err(ApiError(BridgeError::Forbidden));
    }

    let is_admin = is_hub_owner_admin(&caller);
    let agent_id = clean_opt(body.agent_id);
    let run_id = clean_opt(body.run_id);
    authorize_run_scoped_write(
        &state,
        &caller,
        is_admin,
        &clean_slug,
        agent_id.as_deref(),
        run_id.as_deref(),
    )
    .await?;

    let trusted_origin =
        derive_post_turn_trusted_origin(&state, &caller, &clean_slug, run_id.as_deref()).await?;

    let ctx = PostTurnContext {
        project_slug: clean_slug.clone(),
        run_id,
        session_id: clean_opt(body.session_id),
        agent_id,
        mode: body.mode,
        trigger_summary: body.trigger_summary,
        response_summary: body.response_summary,
        touched_paths: body.touched_paths,
        success: body.success,
        trusted_origin,
    };

    if query.sync {
        let response = state.context_hooks.run_post_turn(&ctx).await?;
        Ok(Json(response))
    } else {
        Arc::clone(&state.context_hooks).spawn_post_turn(ctx);
        Ok(Json(PostTurnHookResponse {
            project_slug: clean_slug,
            accepted: true,
            reports: Vec::new(),
            traces: Vec::new(),
        }))
    }
}

// ---------------------------------------------------------------------------
// 3. POST /api/projects/{slug}/context/session-event
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
struct SessionEventResponse {
    project_slug: String,
    accepted: bool,
    dispatched_hooks: usize,
}

/// `POST /api/projects/{slug}/context/session-event`
async fn post_session_event(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
    Json(body): Json<SessionLifecycleEvent>,
) -> ApiResult<Json<SessionEventResponse>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    if body.kind == SessionLifecycleKind::Shutdown {
        require_hub_owner_admin(&caller)?;
    }
    let clean_slug = require_project_exists(&state, &slug).await?;
    if !caller.reach(MemberRole::Contributor).includes(&clean_slug) {
        return Err(ApiError(BridgeError::Forbidden));
    }

    let is_admin = is_hub_owner_admin(&caller);
    let agent_id = clean_opt(body.agent_id);
    let run_id = clean_opt(body.run_id);
    authorize_run_scoped_write(
        &state,
        &caller,
        is_admin,
        &clean_slug,
        agent_id.as_deref(),
        run_id.as_deref(),
    )
    .await?;

    let trusted_origin =
        derive_post_turn_trusted_origin(&state, &caller, &clean_slug, run_id.as_deref()).await?;

    let event = SessionLifecycleEvent {
        kind: body.kind,
        project_slug: clean_slug.clone(),
        session_id: clean_opt(body.session_id),
        agent_id,
        run_id,
        reason: clean_opt(body.reason),
        trusted_origin,
    };
    let dispatched_hooks = state.context_hooks.dispatch_session_event(&event).await?;
    Ok(Json(SessionEventResponse {
        project_slug: clean_slug,
        accepted: true,
        dispatched_hooks,
    }))
}

// ---------------------------------------------------------------------------
// 4. GET /api/runs/{id}/context-trace
// ---------------------------------------------------------------------------

/// `GET /api/runs/{id}/context-trace`
///
/// Subagent runs (`scope_key` starting with `subagent:`) are strictly restricted to the Hub
/// owner/admin; regular runs are readable by any authorized project viewer.
async fn list_run_context_trace(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<RunContextTraceResponse>> {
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

    let traces = state.store.list_run_hook_traces(&run.id).await?;
    Ok(Json(RunContextTraceResponse {
        run_id: run.id,
        project_slug: run.project_slug,
        traces,
    }))
}

// ---------------------------------------------------------------------------
// 5 & 6. GET/PATCH /api/projects/{slug}/hooks/settings
// ---------------------------------------------------------------------------

/// `GET /api/projects/{slug}/hooks/settings`
async fn list_project_hook_settings(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
) -> ApiResult<Json<ProjectHooksSettingsResponse>> {
    let caller = extract_caller(caller_ext)?;
    let clean_slug = require_project_exists(&state, &slug).await?;
    if !caller.reach(MemberRole::Viewer).includes(&clean_slug) {
        return Err(ApiError(BridgeError::Forbidden));
    }

    let response = state.context_hooks.list_project_hooks(&clean_slug).await?;
    Ok(Json(response))
}

/// `PATCH /api/projects/{slug}/hooks/settings/{hook_id}` (Hub owner/admin only).
async fn update_project_hook_setting(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path((slug, hook_id)): Path<(String, String)>,
    Json(patch): Json<UpdateProjectHookSetting>,
) -> ApiResult<Json<ProjectHookDescriptor>> {
    let caller = extract_caller(caller_ext)?;
    require_hub_owner_admin(&caller)?;
    let clean_slug = require_project_exists(&state, &slug).await?;

    let updated = state
        .context_hooks
        .update_project_hook_setting(&clean_slug, &hook_id, patch)
        .await?;
    Ok(Json(updated))
}
