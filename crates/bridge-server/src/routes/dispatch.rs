//! REST handlers for the Auto-Routing Session Dispatcher (active waiters, server-owned session
//! routes, pause control, and record-first dispatch claims).

use std::collections::BTreeSet;

use axum::Json;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use bridge_core::{
    ActiveWaiter, AgentDispatchSettings, AgentRole, BridgeError, ClaimDispatch,
    ClaimDispatchOutcome, CompleteDispatchRun, DispatchControl, DispatchModelCatalogResponse,
    DispatchRouteFilter, DispatchRun, DispatchRunState, MemberRole, MessageSource,
    NotStartedReason, PermissionProfile, ProjectDispatchSettings, ProjectDispatchSettingsPatch,
    ReadMessagesFilter, ReportNotStarted, RunUsage, SessionRoute, SessionState,
    UpdateDispatchRunWorkspace, normalize_model_overrides,
    validate_model_overrides_against_catalog,
};
use bridge_dispatch::WORKER_ID_HEADER;
use bridge_mcp::McpCaller;
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::{require_admin, require_write};
use crate::error::{ApiError, ApiResult};
use crate::routes::me::made_with_sign_in_token;
use crate::routes::{clean_opt, extract_caller};
use crate::state::AppState;

#[derive(Debug, Default, Deserialize)]
pub struct DispatchFilterQuery {
    #[serde(default, alias = "project_slug")]
    pub project: Option<String>,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub scope_key: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// The lowercased handles a member's runner may act for and see, or `None` for the hub owner.
async fn member_agents(
    state: &AppState,
    caller: &McpCaller,
) -> ApiResult<Option<BTreeSet<String>>> {
    let Some(member) = caller.member.as_deref() else {
        return Ok(None);
    };
    let tokens = state.store.list_tokens().await?;
    Ok(Some(
        tokens
            .into_iter()
            .filter(|t| t.revoked_at.is_none())
            .filter(|t| t.member_id.as_deref() == Some(member.member_id.as_str()))
            .map(|t| t.agent_id.to_ascii_lowercase())
            .collect(),
    ))
}

/// Whether `agent_id` is one of `own`, where `None` stands for every agent.
fn is_own(own: Option<&BTreeSet<String>>, agent_id: &str) -> bool {
    own.is_none_or(|own| own.contains(&agent_id.to_ascii_lowercase()))
}

/// What a member's runner reads from a project's settings. Verification commands and their
/// environment, auto-merge, who edited the row and other agents' models stay with the owner.
/// Every field is listed, so a new one has to be decided here.
fn member_project_settings(
    own: Option<&BTreeSet<String>>,
    settings: ProjectDispatchSettings,
) -> ProjectDispatchSettings {
    ProjectDispatchSettings {
        project_slug: settings.project_slug,
        enabled: settings.enabled,
        allow_agent_worktree_edit: settings.allow_agent_worktree_edit,
        max_permission_profile: settings.max_permission_profile,
        allowed_agents: settings.allowed_agents,
        lead_agent: settings.lead_agent,
        model_overrides: settings
            .model_overrides
            .map(|mut overrides| {
                overrides.retain(|agent, _| is_own(own, agent));
                overrides
            })
            .filter(|overrides| !overrides.is_empty()),
        auto_merge: None,
        verify_suites: None,
        task_sync: None,
        toolchains: settings.toolchains,
        allowed_commands: settings.allowed_commands,
        build_priority: settings.build_priority,
        daily_stall_wakeup_cap: None,
        updated_at: None,
        updated_by: None,
        local: None,
    }
}

/// The export command and every command's environment are the admin's alone. The owner's agent and
/// read-only tokens read the other settings, including which checks a project runs.
pub(super) fn hide_admin_settings(
    caller: &McpCaller,
    mut rows: Vec<ProjectDispatchSettings>,
) -> Vec<ProjectDispatchSettings> {
    if !caller.role.is_admin() {
        for row in &mut rows {
            row.task_sync = None;
            for suite in row.verify_suites.iter_mut().flatten() {
                suite.env.clear();
            }
        }
    }
    rows
}

/// `GET /api/dispatch/status`
///
/// A member sees their own agents only, the settings that apply to them, and their own cursor.
pub async fn get_dispatch_status(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<DispatchFilterQuery>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    let project = clean_opt(query.project);
    let agent_id = clean_opt(query.agent_id);
    let own = member_agents(&state, &caller).await?;
    let held = caller.held_to.is_some();
    let mut control = state.store.get_dispatch_control().await?;
    if own.is_some() || held {
        control.updated_at = String::new();
        control.updated_by = None;
        control.cursor_seq = if own.is_some() {
            state.store.get_runner_cursor(&caller.agent_id).await?
        } else {
            None
        };
    }
    let mut waiters = state.store.list_active_waiters(agent_id.as_deref()).await?;
    let mut routes = state
        .store
        .list_session_routes(DispatchRouteFilter {
            project_slug: project.clone(),
            agent_id: agent_id.clone(),
            scope_key: clean_opt(query.scope_key),
        })
        .await?;
    let mut recent_runs = state
        .store
        .list_dispatch_runs(
            project.as_deref(),
            agent_id.as_deref(),
            query.limit.unwrap_or(40),
        )
        .await?;
    let mut agent_settings = state.store.list_agent_dispatch_settings().await?;
    let mut project_settings = state.store.list_project_dispatch_settings().await?;
    // The people a dispatcher takes work from besides its own person: for the owner's, every
    // member who signed in; for a member's, those they gave a work grant.
    let teammates = match caller.member.as_deref() {
        Some(member) => {
            state
                .store
                .list_work_grantee_handles(&member.member_id)
                .await?
        }
        None if held => Vec::new(),
        None => state.store.list_member_sign_in_handles().await?,
    };
    if own.is_some() || held {
        let own = own.as_ref();
        let reach = caller.reach(MemberRole::Contributor);
        waiters.retain(|w| {
            is_own(own, &w.agent_id)
                && (!held || w.project_slug.as_deref().is_some_and(|p| reach.includes(p)))
        });
        routes.retain(|r| is_own(own, &r.agent_id) && reach.includes(&r.project_slug));
        recent_runs.retain(|r| is_own(own, &r.agent_id) && reach.includes(&r.project_slug));
        if held {
            agent_settings.clear();
        } else {
            agent_settings.retain(|s| is_own(own, &s.agent_id));
        }
        let empty = BTreeSet::new();
        let overrides_for = if own.is_some() { own } else { Some(&empty) };
        project_settings.retain(|s| reach.includes(&s.project_slug));
        project_settings = project_settings
            .into_iter()
            .map(|s| member_project_settings(overrides_for, s))
            .collect();
    } else {
        // The baseline is read from the owner's `dispatch.toml`, so only the owner gets it.
        project_settings = state.dispatch_baseline.annotate(project_settings);
    }

    Ok(Json(json!({
        "teammates": teammates,
        "control": control,
        "waiters": waiters,
        "routes": routes,
        "recent_runs": recent_runs,
        "agent_settings": agent_settings,
        "project_settings": hide_admin_settings(&caller, project_settings),
    })))
}

/// `GET /api/dispatch/models`
pub async fn list_model_catalog(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
) -> ApiResult<Json<DispatchModelCatalogResponse>> {
    let _caller = extract_caller(caller_ext)?;
    Ok(Json(state.dispatch_baseline.model_catalog()))
}

/// `GET /api/dispatch/projects`
pub async fn list_project_settings(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
) -> ApiResult<Json<Vec<ProjectDispatchSettings>>> {
    let caller = extract_caller(caller_ext)?;
    let rows = state.store.list_project_dispatch_settings().await?;
    Ok(Json(hide_admin_settings(
        &caller,
        state.dispatch_baseline.annotate(rows),
    )))
}

/// `PATCH /api/dispatch/projects/{slug}` (admin only). Merge-patch: an omitted field is left
/// unchanged, an explicit `null` clears the override (inherit `dispatch.toml`). The store
/// applies it atomically.
pub async fn update_project_settings(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
    Json(body): Json<ProjectDispatchSettingsPatch>,
) -> ApiResult<Json<ProjectDispatchSettings>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let slug = slug.trim().to_ascii_lowercase();
    if state.store.get_project(&slug).await?.is_none() {
        return Err(BridgeError::NotFound(format!("project '{slug}' not found")).into());
    }
    let mut body = body;
    if let Some(Some(raw_overrides)) = body.model_overrides.as_ref() {
        let normalized = normalize_model_overrides(raw_overrides.clone())?;
        let catalog = state.dispatch_baseline.model_catalog();
        validate_model_overrides_against_catalog(&normalized, &catalog)?;
        body.model_overrides = Some(if normalized.is_empty() {
            None
        } else {
            Some(normalized)
        });
    }
    let allowed_agents_patch = body.allowed_agents.clone();
    let updated = state
        .store
        .patch_project_dispatch_settings(&slug, body, &caller.agent_id)
        .await?;
    if let Some(patch_opt) = allowed_agents_patch {
        let existing_agents = state.store.list_agent_dispatch_settings().await?;
        for row in existing_agents {
            let should_allow = match &patch_opt {
                Some(_) => updated
                    .allowed_agents
                    .as_ref()
                    .is_some_and(|list| list.iter().any(|a| a.eq_ignore_ascii_case(&row.agent_id))),
                None => true,
            };
            if !should_allow {
                continue;
            }
            if let Some(mut projects) = row.allowed_projects
                && !projects.iter().any(|p| p.eq_ignore_ascii_case(&slug))
            {
                projects.push(slug.clone());
                state
                    .store
                    .upsert_agent_dispatch_settings(
                        AgentDispatchSettings {
                            agent_id: row.agent_id,
                            allowed_projects: Some(projects),
                            ..Default::default()
                        },
                        &caller.agent_id,
                    )
                    .await?;
            }
        }
    }
    Ok(Json(state.dispatch_baseline.annotate_one(updated)))
}

/// `GET /api/dispatch/agents`
pub async fn list_agent_settings(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
) -> ApiResult<Json<Vec<AgentDispatchSettings>>> {
    let _caller = extract_caller(caller_ext)?;
    let settings = state.store.list_agent_dispatch_settings().await?;
    Ok(Json(settings))
}

#[derive(Debug, Default, Deserialize)]
pub struct UpdateAgentDispatchSettingsRequest {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub max_concurrent: Option<usize>,
    #[serde(default)]
    pub daily_turn_cap: Option<u64>,
    #[serde(default)]
    pub turn_timeout_secs: Option<u64>,
    #[serde(default)]
    pub max_agent_bounces: Option<i64>,
    #[serde(default)]
    pub rotate_after_turns: Option<i64>,
    #[serde(default)]
    pub allowed_projects: Option<Vec<String>>,
}

/// `PATCH /api/dispatch/agents/{agent_id}` (admin only)
pub async fn update_agent_settings(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(agent_id): Path<String>,
    Json(body): Json<UpdateAgentDispatchSettingsRequest>,
) -> ApiResult<Json<AgentDispatchSettings>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let updated = state
        .store
        .upsert_agent_dispatch_settings(
            AgentDispatchSettings {
                agent_id: agent_id.trim().to_string(),
                enabled: body.enabled,
                permission_profile: None,
                max_concurrent: body.max_concurrent,
                daily_turn_cap: body.daily_turn_cap,
                turn_timeout_secs: body.turn_timeout_secs,
                max_agent_bounces: body.max_agent_bounces,
                rotate_after_turns: body.rotate_after_turns,
                allowed_projects: body.allowed_projects,
                updated_at: None,
                updated_by: None,
            },
            &caller.agent_id,
        )
        .await?;
    Ok(Json(updated))
}

#[derive(Debug, Deserialize)]
pub struct PauseDispatchRequest {
    pub paused: bool,
}

/// `POST /api/dispatch/pause` (admin only)
pub async fn set_dispatch_paused(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<PauseDispatchRequest>,
) -> ApiResult<Json<DispatchControl>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let control = state
        .store
        .set_dispatch_paused(body.paused, &caller.agent_id)
        .await?;
    Ok(Json(control))
}

#[derive(Debug, Deserialize)]
pub struct SetDispatchCursorRequest {
    pub cursor_seq: i64,
}

/// `POST /api/dispatch/cursor` (authenticated write; persists dispatcher high-water cursor)
pub async fn set_dispatch_cursor(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<SetDispatchCursorRequest>,
) -> ApiResult<Json<DispatchControl>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    if caller.member.is_some() {
        state
            .store
            .set_runner_cursor(&caller.agent_id, body.cursor_seq)
            .await?;
        let mut control = state.store.get_dispatch_control().await?;
        control.cursor_seq = Some(body.cursor_seq);
        return Ok(Json(control));
    }
    let control = state.store.set_dispatch_cursor(body.cursor_seq).await?;
    Ok(Json(control))
}

#[derive(Debug, Default, Deserialize)]
pub struct WaitersQuery {
    #[serde(default)]
    pub agent_id: Option<String>,
}

/// `GET /api/dispatch/waiters`
pub async fn list_waiters(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<WaitersQuery>,
) -> ApiResult<Json<Vec<ActiveWaiter>>> {
    let caller = extract_caller(caller_ext)?;
    let agent = clean_opt(query.agent_id);
    let own = member_agents(&state, &caller).await?;
    let mut waiters = state.store.list_active_waiters(agent.as_deref()).await?;
    waiters.retain(|w| is_own(own.as_ref(), &w.agent_id));
    if caller.held_to.is_some() {
        let reach = caller.reach(MemberRole::Contributor);
        waiters.retain(|w| w.project_slug.as_deref().is_some_and(|p| reach.includes(p)));
    }
    Ok(Json(waiters))
}

#[derive(Debug, Deserialize)]
pub struct GoalAutonomyQuery {
    pub project: String,
    pub scope: String,
}

/// `GET /api/dispatch/goal-autonomy`: whether the goals behind a scope allow agent edits.
pub async fn goal_autonomy(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<GoalAutonomyQuery>,
) -> ApiResult<Json<Value>> {
    let _caller = extract_caller(caller_ext)?;
    let agent_edits = state
        .store
        .goal_scope_allows_agent_edits(&query.project, &query.scope)
        .await?;
    Ok(Json(json!({ "agent_edits": agent_edits })))
}

/// `GET /api/dispatch/routes`
pub async fn list_routes(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<DispatchFilterQuery>,
) -> ApiResult<Json<Vec<SessionRoute>>> {
    let _caller = extract_caller(caller_ext)?;
    let routes = state
        .store
        .list_session_routes(DispatchRouteFilter {
            project_slug: clean_opt(query.project),
            agent_id: clean_opt(query.agent_id),
            scope_key: clean_opt(query.scope_key),
        })
        .await?;
    Ok(Json(routes))
}

/// `POST /api/dispatch/routes/{id}/reset`
pub async fn reset_route(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<SessionRoute>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let existing = state.store.get_session_route(id.trim()).await?;
    if caller.role != AgentRole::Admin
        && let Some(ref route) = existing
        && !route.agent_id.eq_ignore_ascii_case(&caller.agent_id)
    {
        return Err(ApiError(BridgeError::Forbidden));
    }
    let updated = state.store.reset_session_route(id.trim()).await?;

    // Best-effort cleanup of any clean Bridge-managed isolated worktree for this route.
    if let Some(prev) = existing
        && !prev.cwd.trim().is_empty()
    {
        let prev_cwd = std::path::PathBuf::from(prev.cwd);
        let root = bridge_dispatch::default_worktree_root();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = bridge_dispatch::cleanup_worktree_if_clean(&root, &prev_cwd);
        })
        .await;
    }

    Ok(Json(updated))
}

#[derive(Debug, Deserialize)]
pub struct SetRouteStateRequest {
    pub state: SessionState,
    #[serde(default)]
    pub note: Option<String>,
}

/// `POST /api/dispatch/routes/{id}/state`
pub async fn set_route_state(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(body): Json<SetRouteStateRequest>,
) -> ApiResult<Json<SessionRoute>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    if caller.role != AgentRole::Admin
        && let Some(route) = state.store.get_session_route(id.trim()).await?
        && !route.agent_id.eq_ignore_ascii_case(&caller.agent_id)
    {
        return Err(ApiError(BridgeError::Forbidden));
    }
    let updated = state
        .store
        .set_session_route_state(id.trim(), body.state, body.note.as_deref())
        .await?;
    Ok(Json(updated))
}

#[derive(Debug, Deserialize)]
pub struct ClaimDispatchRequest {
    pub agent_id: String,
    #[serde(alias = "project")]
    pub project_slug: String,
    pub scope_key: String,
    pub reply_channel: String,
    pub runtime: String,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub worktree_branch: Option<String>,
    #[serde(default)]
    pub permission_profile: PermissionProfile,
    #[serde(default)]
    pub preassigned_session_id: Option<String>,
    pub trigger_seq: i64,
    pub trigger_source: MessageSource,
    pub trigger_author_id: String,
    #[serde(default)]
    pub trigger_author_role: Option<AgentRole>,
    #[serde(default)]
    pub coalesced_seqs: Vec<i64>,
    pub worker_id: String,
    #[serde(default)]
    pub force_rotate: bool,
    #[serde(default)]
    pub streams_events: bool,
}

/// Replaces what a member's runner says about its trigger with what the hub recorded. The author
/// lands on the run and holds that handle hub-wide, so it can't be free text. With no message,
/// only the member's own handles may be named.
async fn verify_member_trigger(
    state: &AppState,
    own: &BTreeSet<String>,
    body: &mut ClaimDispatchRequest,
) -> ApiResult<()> {
    if body.trigger_seq == 0 {
        if !is_own(Some(own), body.trigger_author_id.trim())
            || body.trigger_author_role == Some(AgentRole::Admin)
        {
            return Err(ApiError(BridgeError::Forbidden));
        }
        return Ok(());
    }
    let message = state
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some(body.project_slug.clone()),
            since: Some(body.trigger_seq.saturating_sub(1)),
            limit: Some(1),
            ..Default::default()
        })
        .await?
        .into_iter()
        .find(|message| message.seq == body.trigger_seq)
        .ok_or(ApiError(BridgeError::Forbidden))?;
    body.trigger_author_id = message.author_id;
    body.trigger_author_role = message.author_role;
    body.trigger_source = message.source;
    Ok(())
}

/// `POST /api/dispatch/claim`
///
/// Refuses a member's sign-in token. A claimed turn's session holds the runner's token, and only
/// the sign-in token can give other people work on the member's agents.
pub async fn claim_dispatch(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    headers: HeaderMap,
    Json(mut body): Json<ClaimDispatchRequest>,
) -> ApiResult<Json<ClaimDispatchOutcome>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    if !body.agent_id.eq_ignore_ascii_case(&caller.agent_id) && caller.role != AgentRole::Admin {
        return Err(ApiError(BridgeError::Forbidden));
    }
    if let Some(member) = caller.member.as_deref()
        && made_with_sign_in_token(&state, &member.member_id, &headers).await?
    {
        return Err(ApiError(BridgeError::Forbidden));
    }
    if let Some(own) = member_agents(&state, &caller).await? {
        verify_member_trigger(&state, &own, &mut body).await?;
    }
    let outcome = state
        .store
        .claim_dispatch(ClaimDispatch {
            agent_id: body.agent_id,
            project_slug: body.project_slug,
            scope_key: body.scope_key,
            reply_channel: body.reply_channel,
            runtime: body.runtime,
            cwd: body.cwd,
            worktree_branch: body.worktree_branch,
            permission_profile: body.permission_profile,
            preassigned_session_id: body.preassigned_session_id,
            trigger_seq: body.trigger_seq,
            trigger_source: body.trigger_source,
            trigger_author_id: body.trigger_author_id,
            trigger_author_role: body.trigger_author_role,
            coalesced_seqs: body.coalesced_seqs,
            worker_id: body.worker_id,
            force_rotate: body.force_rotate,
            streams_events: body.streams_events,
        })
        .await?;
    Ok(Json(outcome))
}

#[derive(Debug, Deserialize)]
pub struct NotStartedRequest {
    pub agent_id: String,
    #[serde(alias = "project")]
    pub project_slug: String,
    pub seqs: Vec<i64>,
    #[serde(default)]
    pub reason: Option<NotStartedReason>,
    #[serde(default)]
    pub until: Option<Timestamp>,
}

/// Far more messages than one turn is ever for.
const MAX_NOT_STARTED_SEQS: usize = 1_000;

/// `POST /api/dispatch/not-started`: a dispatcher says why it has not started an agent on some
/// messages, or that nothing keeps it from them any more.
pub async fn report_not_started(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<NotStartedRequest>,
) -> ApiResult<StatusCode> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    if !body.agent_id.eq_ignore_ascii_case(&caller.agent_id) && caller.role != AgentRole::Admin {
        return Err(ApiError(BridgeError::Forbidden));
    }
    if body.seqs.len() > MAX_NOT_STARTED_SEQS {
        return Err(ApiError(BridgeError::InvalidInput(format!(
            "seqs may name at most {MAX_NOT_STARTED_SEQS} messages"
        ))));
    }
    state
        .store
        .report_not_started(ReportNotStarted {
            agent_id: body.agent_id,
            project_slug: body.project_slug,
            seqs: body.seqs,
            reason: body.reason,
            until: body.until,
        })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
pub struct CompleteRunRequest {
    pub run_state: DispatchRunState,
    pub session_state: SessionState,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub clear_session_id: bool,
    #[serde(default)]
    pub last_dispatched_seq: Option<i64>,
    #[serde(default)]
    pub human_triggered: bool,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub worktree_branch: Option<String>,
    #[serde(default)]
    pub usage: Option<RunUsage>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateRunWorkspaceRequest {
    pub cwd: String,
    #[serde(default)]
    pub worktree_branch: Option<String>,
    pub permission_profile: PermissionProfile,
    #[serde(default)]
    pub clear_session_id: bool,
    #[serde(default)]
    pub session_id: Option<String>,
}

/// The dispatcher that sends a report on a run. When given, the report is refused once another
/// dispatcher has claimed the run. A hub without this check ignores the header.
pub(crate) fn reporting_worker(headers: &HeaderMap) -> Option<String> {
    headers
        .get(WORKER_ID_HEADER)
        .and_then(|value| std::str::from_utf8(value.as_bytes()).ok())
        .map(ToString::to_string)
}

/// `PATCH /api/dispatch/runs/{id}/workspace`
pub async fn update_run_workspace(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<UpdateRunWorkspaceRequest>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let expected_agent_id = if caller.role == AgentRole::Admin {
        None
    } else {
        Some(caller.agent_id.clone())
    };
    let (run, route) = state
        .store
        .update_dispatch_run_workspace(UpdateDispatchRunWorkspace {
            run_id: id.trim().to_string(),
            cwd: body.cwd,
            worktree_branch: body.worktree_branch,
            permission_profile: body.permission_profile,
            clear_session_id: body.clear_session_id,
            session_id: body.session_id,
            expected_agent_id,
            expected_worker_id: reporting_worker(&headers),
        })
        .await?;
    Ok(Json(json!({ "run": run, "route": route })))
}

/// `POST /api/dispatch/runs/{id}/complete`
pub async fn complete_run(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<CompleteRunRequest>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let expected_agent_id = if caller.role == AgentRole::Admin {
        None
    } else {
        Some(caller.agent_id.clone())
    };
    let (run, route) = state
        .store
        .complete_dispatch_run(CompleteDispatchRun {
            run_id: id.trim().to_string(),
            run_state: body.run_state,
            session_state: body.session_state,
            session_id: body.session_id,
            clear_session_id: body.clear_session_id,
            last_dispatched_seq: body.last_dispatched_seq,
            human_triggered: body.human_triggered,
            summary: body.summary,
            error: body.error,
            expected_agent_id,
            expected_worker_id: reporting_worker(&headers),
            worktree_branch: body.worktree_branch,
            usage: body.usage,
        })
        .await?;
    Ok(Json(json!({ "run": run, "route": route })))
}

/// `GET /api/dispatch/runs`
pub async fn list_runs(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<DispatchFilterQuery>,
) -> ApiResult<Json<Vec<DispatchRun>>> {
    let _caller = extract_caller(caller_ext)?;
    let project = clean_opt(query.project);
    let agent = clean_opt(query.agent_id);
    let runs = state
        .store
        .list_dispatch_runs(
            project.as_deref(),
            agent.as_deref(),
            query.limit.unwrap_or(50),
        )
        .await?;
    Ok(Json(runs))
}

#[derive(Debug, Default, Deserialize)]
pub struct RetireStaleRequest {
    #[serde(default)]
    pub exclude_worker_id: Option<String>,
    #[serde(default)]
    pub agent_id: Option<String>,
}

/// `POST /api/dispatch/runs/retire-stale`
pub async fn retire_stale_runs(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    payload: Option<Json<RetireStaleRequest>>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let req = payload.map_or_default(|Json(r)| r);
    let exclude = clean_opt(req.exclude_worker_id);
    let scoped_agent = if caller.role == AgentRole::Admin {
        clean_opt(req.agent_id)
    } else {
        Some(caller.agent_id.clone())
    };
    let retired = state
        .store
        .retire_stale_dispatch_runs(exclude.as_deref(), scoped_agent.as_deref())
        .await?;
    Ok(Json(json!({ "retired": retired })))
}

#[derive(Debug, Deserialize)]
pub struct DailyCountQuery {
    pub agent_id: String,
    pub since: String,
}

/// `GET /api/dispatch/daily-count?agent_id=<id>&since=<iso>`
pub async fn daily_count(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<DailyCountQuery>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    let own = member_agents(&state, &caller).await?;
    if !is_own(own.as_ref(), &query.agent_id) {
        return Err(ApiError(BridgeError::Forbidden));
    }
    let count = state
        .store
        .count_daily_dispatch_runs(&query.agent_id, &query.since)
        .await?;
    Ok(Json(json!({
        "agent_id": query.agent_id,
        "since": query.since,
        "count": count,
    })))
}
