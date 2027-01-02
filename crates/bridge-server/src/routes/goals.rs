//! REST handlers for project goals, links, evidence, check-ins, repeatable meetings,
//! qualitative step sign-offs, and structured experiments.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use axum::Json;
use axum::Router;
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, patch, post};
use bridge_core::{
    AddGoalLink, AgentRole, CreateGoal, CreateProjectMemory, DEFAULT_GOAL_CHECKINS_LIMIT,
    DEFAULT_GOAL_EVIDENCE_LIMIT, DEFAULT_GOAL_EXPERIMENTS_LIMIT,
    DEFAULT_GOAL_MEETING_DISCUSSION_ROUNDS, DEFAULT_GOAL_MEETING_MAX_TURNS,
    DEFAULT_GOAL_MEETINGS_LIMIT, DEFAULT_MEMORY_PRIORITY, Goal, GoalCheckin, GoalCheckinCadence,
    GoalCheckinStatus, GoalChecklistItem, GoalCrewMember, GoalDirection, GoalEvidence,
    GoalEvidenceSource, GoalExperiment, GoalExperimentStatus, GoalFilter, GoalKind, GoalLink,
    GoalLinkKind, GoalMeeting, GoalMeetingConfig, GoalMeetingPostMode, GoalMeetingScheduleKind,
    GoalStatus, GoalStepSubmission, GoalStepSubmissionStatus, MAX_MEMORY_BODY_CHARS,
    MAX_MEMORY_SLUG_CHARS, MAX_MEMORY_TITLE_CHARS, MemoryConfidence, MemoryLink, MemoryLinkRel,
    MemoryRecallMode, MemoryScope, MemorySource, RecordGoalEvidence, SubmitGoalStep, UpdateGoal,
    UpdateGoalAutonomy, UpsertGoalExperiment, UpsertGoalMeetingConfig, slugify_memory_title,
};
use bridge_mcp::{McpCaller, authorize_goal_create, authorize_goal_evidence};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use tracing::warn;

use crate::auth::{require_admin, require_write};
use crate::error::{ApiError, ApiResult};
use crate::goal_checkins::{trigger_goal_checkin_now, trigger_goal_checkin_on_activate};
use crate::goal_meetings::{
    StartGoalMeetingOptions, TriggerGoalPlanResult, cancel_goal_meeting_now,
    start_goal_meeting_now, trigger_goal_plan_now,
};
use crate::routes::extract_caller;
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/projects/{slug}/goals",
            get(list_goals).post(create_goal),
        )
        .route(
            "/api/goals/{id}",
            get(get_goal).patch(update_goal).delete(delete_goal),
        )
        .route("/api/goals/{id}/autonomy", patch(set_goal_autonomy))
        .route(
            "/api/goals/{id}/links",
            get(list_goal_links).post(add_goal_link),
        )
        .route(
            "/api/goals/{id}/links/{kind}/{target_id}",
            delete(remove_goal_link),
        )
        .route(
            "/api/goals/{id}/evidence",
            get(list_goal_evidence).post(record_goal_evidence),
        )
        .route("/api/goals/{id}/checkins", get(list_goal_checkins))
        .route("/api/goals/{id}/checkin", post(run_goal_checkin))
        .route(
            "/api/goals/{id}/meeting-configs",
            get(list_goal_meeting_configs).post(create_goal_meeting_config),
        )
        .route(
            "/api/goals/{id}/meeting-configs/{config_id}",
            patch(update_goal_meeting_config).delete(delete_goal_meeting_config),
        )
        .route("/api/goals/{id}/meetings", get(list_goal_meetings))
        .route("/api/goals/{id}/meetings/start", post(start_goal_meeting))
        .route(
            "/api/goals/{id}/meetings/{meeting_id}/cancel",
            post(cancel_goal_meeting),
        )
        .route("/api/goals/{id}/plan", post(trigger_goal_plan))
        .route(
            "/api/goals/{id}/step-submissions",
            get(list_goal_step_submissions).post(submit_goal_step),
        )
        .route(
            "/api/goals/{id}/experiments",
            get(list_goal_experiments).post(upsert_goal_experiment),
        )
}

#[derive(Debug, Deserialize)]
struct ListGoalsQuery {
    #[serde(default)]
    status: Option<GoalStatus>,
}

/// `GET /api/projects/{slug}/goals`
async fn list_goals(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
    Query(query): Query<ListGoalsQuery>,
) -> ApiResult<Json<Vec<Goal>>> {
    let _caller = extract_caller(caller_ext)?;
    let goals = state
        .store
        .list_goals(GoalFilter {
            project_slug: slug.trim().to_string(),
            status: query.status,
        })
        .await?;
    Ok(Json(goals))
}

/// `GET /api/goals/{id}`
async fn get_goal(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Goal>> {
    let _caller = extract_caller(caller_ext)?;
    let goal = state
        .store
        .get_goal(id.trim())
        .await?
        .ok_or_else(|| ApiError::not_found(format!("goal '{id}'")))?;
    Ok(Json(goal))
}

#[derive(Debug, Deserialize)]
struct CreateGoalRequest {
    title: String,
    #[serde(default)]
    statement: String,
    #[serde(default)]
    kind: GoalKind,
    #[serde(default)]
    status: Option<GoalStatus>,
    #[serde(default)]
    metric_name: Option<String>,
    #[serde(default)]
    metric_unit: Option<String>,
    #[serde(default)]
    direction: Option<GoalDirection>,
    #[serde(default)]
    verify_suite: Option<String>,
    #[serde(default)]
    baseline_value: Option<f64>,
    #[serde(default)]
    target_value: Option<f64>,
    #[serde(default)]
    checklist: Vec<GoalChecklistItem>,
    #[serde(default)]
    daily_turn_budget: Option<u32>,
    #[serde(default)]
    checkin_cadence: Option<GoalCheckinCadence>,
    #[serde(default)]
    stop_after_flat_checkins: Option<u32>,
    #[serde(default)]
    thread_id: Option<String>,
}

/// `POST /api/projects/{slug}/goals`
async fn create_goal(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
    Json(body): Json<CreateGoalRequest>,
) -> ApiResult<(StatusCode, Json<Goal>)> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let status = authorize_goal_create(
        caller.role.is_admin(),
        body.status,
        body.kind,
        &body.checklist,
    )?;
    let goal = state
        .store
        .create_goal(CreateGoal {
            project_slug: slug.trim().to_string(),
            title: body.title,
            statement: body.statement,
            kind: body.kind,
            status: Some(status),
            metric_name: body.metric_name,
            metric_unit: body.metric_unit,
            direction: body.direction,
            verify_suite: body.verify_suite,
            baseline_value: body.baseline_value,
            target_value: body.target_value,
            checklist: body.checklist,
            daily_turn_budget: body.daily_turn_budget,
            checkin_cadence: body.checkin_cadence,
            stop_after_flat_checkins: body.stop_after_flat_checkins,
            thread_id: body.thread_id,
            created_by: caller.agent_id.clone(),
        })
        .await?;
    Ok((StatusCode::CREATED, Json(goal)))
}

/// `PATCH /api/goals/{id}`
async fn update_goal(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(patch): Json<UpdateGoal>,
) -> ApiResult<Json<Goal>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let prev_status = state
        .store
        .get_goal(id.trim())
        .await?
        .map(|existing| existing.status);
    let goal = state
        .store
        .update_goal(id.trim(), patch, &caller.agent_id, caller.role.is_admin())
        .await?;
    if caller.role.is_admin()
        && prev_status == Some(GoalStatus::Draft)
        && goal.status == GoalStatus::Active
    {
        let kickoff_state = state.clone();
        let kickoff_goal = goal.clone();
        tokio::spawn(async move {
            trigger_goal_checkin_on_activate(&kickoff_state, &kickoff_goal).await;
        });
    }
    Ok(Json(goal))
}

/// `PATCH /api/goals/{id}/autonomy` (admin only). Deliberately not part of `UpdateGoal`, which
/// agents can reach over MCP.
async fn set_goal_autonomy(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(body): Json<UpdateGoalAutonomy>,
) -> ApiResult<Json<Goal>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let goal = state.store.set_goal_autonomy(id.trim(), body).await?;
    if goal.status == GoalStatus::Active && goal.autonomy.auto_drive {
        state.work_queue_wake.notify_one();
    }
    Ok(Json(goal))
}

/// `DELETE /api/goals/{id}` (admin only).
async fn delete_goal(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let project_slug = state.store.delete_goal(id.trim()).await?;
    Ok(Json(json!({
        "deleted": true,
        "goal_id": id.trim(),
        "project_slug": project_slug,
    })))
}

/// `GET /api/goals/{id}/links`
async fn list_goal_links(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<GoalLink>>> {
    let _caller = extract_caller(caller_ext)?;
    ensure_goal_exists(&state, id.trim()).await?;
    Ok(Json(state.store.list_goal_links(id.trim()).await?))
}

#[derive(Debug, Deserialize)]
struct AddGoalLinkRequest {
    target_kind: GoalLinkKind,
    target_id: String,
    #[serde(default)]
    checklist_item_id: Option<String>,
}

/// `POST /api/goals/{id}/links`
async fn add_goal_link(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(body): Json<AddGoalLinkRequest>,
) -> ApiResult<(StatusCode, Json<GoalLink>)> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let link = state
        .store
        .add_goal_link(AddGoalLink {
            goal_id: id.trim().to_string(),
            target_kind: body.target_kind,
            target_id: body.target_id,
            checklist_item_id: body.checklist_item_id,
            created_by: caller.agent_id.clone(),
        })
        .await?;
    Ok((StatusCode::CREATED, Json(link)))
}

/// `DELETE /api/goals/{id}/links/{kind}/{target_id}`
async fn remove_goal_link(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path((id, kind_raw, target_id)): Path<(String, String, String)>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let target_kind = kind_raw.parse::<GoalLinkKind>()?;
    let (_, removed) = state
        .store
        .remove_goal_link(id.trim(), target_kind, target_id.trim())
        .await?;
    Ok(Json(json!({
        "goal_id": id.trim(),
        "target_kind": target_kind,
        "target_id": target_id.trim(),
        "removed": removed,
    })))
}

#[derive(Debug, Deserialize)]
struct ListEvidenceQuery {
    #[serde(default)]
    source: Option<GoalEvidenceSource>,
    #[serde(default)]
    limit: Option<usize>,
}

/// `GET /api/goals/{id}/evidence`
async fn list_goal_evidence(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Query(query): Query<ListEvidenceQuery>,
) -> ApiResult<Json<Vec<GoalEvidence>>> {
    let _caller = extract_caller(caller_ext)?;
    ensure_goal_exists(&state, id.trim()).await?;
    let rows = state
        .store
        .list_goal_evidence(
            id.trim(),
            query.source,
            query.limit.unwrap_or(DEFAULT_GOAL_EVIDENCE_LIMIT),
        )
        .await?;
    Ok(Json(rows))
}

#[derive(Debug, Deserialize)]
struct RecordEvidenceRequest {
    source: GoalEvidenceSource,
    #[serde(default)]
    value: Option<f64>,
    #[serde(default)]
    verification_run_id: Option<String>,
    #[serde(default)]
    commit_sha: Option<String>,
    #[serde(default)]
    attachment_id: Option<String>,
    #[serde(default)]
    summary: String,
}

/// `POST /api/goals/{id}/evidence`
async fn record_goal_evidence(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(body): Json<RecordEvidenceRequest>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    authorize_goal_evidence(caller.role.is_admin(), body.source)?;
    let (evidence, goal) = state
        .store
        .record_goal_evidence(RecordGoalEvidence {
            goal_id: id.trim().to_string(),
            source: body.source,
            value: body.value,
            verification_run_id: body.verification_run_id,
            commit_sha: body.commit_sha,
            attachment_id: body.attachment_id,
            summary: body.summary,
            recorded_by: caller.agent_id.clone(),
        })
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "evidence": evidence, "goal": goal })),
    ))
}

#[derive(Debug, Deserialize)]
struct ListCheckinsQuery {
    #[serde(default)]
    limit: Option<usize>,
}

/// `GET /api/goals/{id}/checkins`
async fn list_goal_checkins(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Query(query): Query<ListCheckinsQuery>,
) -> ApiResult<Json<Vec<GoalCheckin>>> {
    let _caller = extract_caller(caller_ext)?;
    ensure_goal_exists(&state, id.trim()).await?;
    let rows = state
        .store
        .list_goal_checkins(
            id.trim(),
            query.limit.unwrap_or(DEFAULT_GOAL_CHECKINS_LIMIT),
        )
        .await?;
    Ok(Json(rows))
}

/// `POST /api/goals/{id}/checkin` (admin only).
async fn run_goal_checkin(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let (checkin, goal) = trigger_goal_checkin_now(&state, id.trim(), &caller.agent_id).await?;
    let status = if checkin.status == GoalCheckinStatus::AwaitingMeasurement {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(json!({ "checkin": checkin, "goal": goal }))))
}

// ---------------------------------------------------------------------------
// Repeatable Goal Meeting Configs & Runs
// ---------------------------------------------------------------------------

/// `GET /api/goals/{id}/meeting-configs`
async fn list_goal_meeting_configs(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<GoalMeetingConfig>>> {
    let _caller = extract_caller(caller_ext)?;
    ensure_goal_exists(&state, id.trim()).await?;
    let configs = state.store.list_goal_meeting_configs(id.trim()).await?;
    Ok(Json(configs))
}

#[derive(Debug, Deserialize)]
struct CreateMeetingConfigRequest {
    #[serde(default)]
    title: String,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    schedule_kind: Option<GoalMeetingScheduleKind>,
    #[serde(default)]
    interval_mins: Option<u32>,
    #[serde(default)]
    participants: Vec<GoalCrewMember>,
    #[serde(default)]
    scribe_agent_id: Option<String>,
    #[serde(default)]
    agenda_prompt: String,
    #[serde(default)]
    discussion_rounds: Option<u8>,
    #[serde(default)]
    max_turns: Option<u32>,
    #[serde(default)]
    allow_actions: Option<bool>,
    #[serde(default)]
    post_mode: Option<GoalMeetingPostMode>,
}

/// `POST /api/goals/{id}/meeting-configs` (admin only).
async fn create_goal_meeting_config(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(body): Json<CreateMeetingConfigRequest>,
) -> ApiResult<(StatusCode, Json<GoalMeetingConfig>)> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let config = state
        .store
        .upsert_goal_meeting_config(UpsertGoalMeetingConfig {
            id: None,
            goal_id: id.trim().to_string(),
            title: body.title,
            enabled: body.enabled.unwrap_or(true),
            schedule_kind: body.schedule_kind.unwrap_or_default(),
            interval_mins: body.interval_mins,
            participants: body.participants,
            scribe_agent_id: body.scribe_agent_id,
            agenda_prompt: body.agenda_prompt,
            discussion_rounds: body
                .discussion_rounds
                .unwrap_or(DEFAULT_GOAL_MEETING_DISCUSSION_ROUNDS),
            max_turns: body.max_turns.unwrap_or(DEFAULT_GOAL_MEETING_MAX_TURNS),
            allow_actions: body.allow_actions.unwrap_or(true),
            post_mode: body.post_mode.unwrap_or_default(),
        })
        .await?;
    Ok((StatusCode::CREATED, Json(config)))
}

#[derive(Debug, Default)]
enum NullablePatch<T> {
    #[default]
    Unchanged,
    Clear,
    Set(T),
}

impl<T> NullablePatch<T> {
    fn apply(self, existing: Option<T>) -> Option<T> {
        match self {
            Self::Unchanged => existing,
            Self::Clear => None,
            Self::Set(val) => Some(val),
        }
    }
}

fn deserialize_nullable_patch<'de, T, D>(deserializer: D) -> Result<NullablePatch<T>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Ok(match Option::<T>::deserialize(deserializer)? {
        Some(v) => NullablePatch::Set(v),
        None => NullablePatch::Clear,
    })
}

#[derive(Debug, Default, Deserialize)]
struct PatchMeetingConfigRequest {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    schedule_kind: Option<GoalMeetingScheduleKind>,
    #[serde(default, deserialize_with = "deserialize_nullable_patch")]
    interval_mins: NullablePatch<u32>,
    #[serde(default)]
    participants: Option<Vec<GoalCrewMember>>,
    #[serde(default, deserialize_with = "deserialize_nullable_patch")]
    scribe_agent_id: NullablePatch<String>,
    #[serde(default)]
    agenda_prompt: Option<String>,
    #[serde(default)]
    discussion_rounds: Option<u8>,
    #[serde(default)]
    max_turns: Option<u32>,
    #[serde(default)]
    allow_actions: Option<bool>,
    #[serde(default)]
    post_mode: Option<GoalMeetingPostMode>,
}

/// `PATCH /api/goals/{id}/meeting-configs/{config_id}` (admin only).
async fn update_goal_meeting_config(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path((id, config_id)): Path<(String, String)>,
    Json(patch): Json<PatchMeetingConfigRequest>,
) -> ApiResult<Json<GoalMeetingConfig>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let gid = id.trim();
    let cid = config_id.trim();
    let existing = state
        .store
        .get_goal_meeting_config(cid)
        .await?
        .filter(|cfg| cfg.goal_id == gid)
        .ok_or_else(|| ApiError::not_found(format!("goal meeting config '{cid}'")))?;
    let updated = state
        .store
        .upsert_goal_meeting_config(UpsertGoalMeetingConfig {
            id: Some(existing.id),
            goal_id: existing.goal_id,
            title: patch.title.unwrap_or(existing.title),
            enabled: patch.enabled.unwrap_or(existing.enabled),
            schedule_kind: patch.schedule_kind.unwrap_or(existing.schedule_kind),
            interval_mins: patch.interval_mins.apply(existing.interval_mins),
            participants: patch.participants.unwrap_or(existing.participants),
            scribe_agent_id: patch.scribe_agent_id.apply(existing.scribe_agent_id),
            agenda_prompt: patch.agenda_prompt.unwrap_or(existing.agenda_prompt),
            discussion_rounds: patch
                .discussion_rounds
                .unwrap_or(existing.discussion_rounds),
            max_turns: patch.max_turns.unwrap_or(existing.max_turns),
            allow_actions: patch.allow_actions.unwrap_or(existing.allow_actions),
            post_mode: patch.post_mode.unwrap_or(existing.post_mode),
        })
        .await?;
    Ok(Json(updated))
}

/// `DELETE /api/goals/{id}/meeting-configs/{config_id}` (admin only).
async fn delete_goal_meeting_config(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path((id, config_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let deleted = state
        .store
        .delete_goal_meeting_config(id.trim(), config_id.trim())
        .await?;
    Ok(Json(json!({
        "deleted": deleted,
        "config_id": config_id.trim(),
    })))
}

#[derive(Debug, Deserialize)]
struct ListMeetingsQuery {
    #[serde(default)]
    limit: Option<usize>,
}

/// `GET /api/goals/{id}/meetings`
async fn list_goal_meetings(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Query(query): Query<ListMeetingsQuery>,
) -> ApiResult<Json<Vec<GoalMeeting>>> {
    let _caller = extract_caller(caller_ext)?;
    ensure_goal_exists(&state, id.trim()).await?;
    let rows = state
        .store
        .list_goal_meetings(
            id.trim(),
            query.limit.unwrap_or(DEFAULT_GOAL_MEETINGS_LIMIT),
        )
        .await?;
    Ok(Json(rows))
}

#[derive(Debug, Default, Deserialize)]
struct StartGoalMeetingRequest {
    #[serde(default)]
    config_id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    agenda_prompt: Option<String>,
    #[serde(default)]
    participants: Option<Vec<GoalCrewMember>>,
    #[serde(default)]
    scribe_agent_id: Option<String>,
    #[serde(default)]
    discussion_rounds: Option<u8>,
    #[serde(default)]
    max_turns: Option<u32>,
    #[serde(default)]
    allow_actions: Option<bool>,
    #[serde(default)]
    post_mode: Option<GoalMeetingPostMode>,
}

/// `POST /api/goals/{id}/meetings/start` (admin only).
async fn start_goal_meeting(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    body: Option<Json<StartGoalMeetingRequest>>,
) -> ApiResult<(StatusCode, Json<GoalMeeting>)> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let req = body.map_or_default(|Json(b)| b);
    let meeting = start_goal_meeting_now(
        &state,
        id.trim(),
        &caller.agent_id,
        StartGoalMeetingOptions {
            config_id: req.config_id,
            title: req.title,
            agenda_prompt: req.agenda_prompt,
            participants: req.participants,
            scribe_agent_id: req.scribe_agent_id,
            discussion_rounds: req.discussion_rounds,
            max_turns: req.max_turns,
            allow_actions: req.allow_actions,
            post_mode: req.post_mode,
            ..Default::default()
        },
    )
    .await?;
    Ok((StatusCode::CREATED, Json(meeting)))
}

#[derive(Debug, Default, Deserialize)]
struct CancelGoalMeetingRequest {
    #[serde(default, alias = "error")]
    reason: Option<String>,
}

/// `POST /api/goals/{id}/meetings/{meeting_id}/cancel` (admin only).
async fn cancel_goal_meeting(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path((id, meeting_id)): Path<(String, String)>,
    body: Option<Json<CancelGoalMeetingRequest>>,
) -> ApiResult<Json<GoalMeeting>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let reason = body.and_then(|Json(b)| b.reason);
    let meeting =
        cancel_goal_meeting_now(&state, id.trim(), meeting_id.trim(), reason.as_deref()).await?;
    Ok(Json(meeting))
}

/// `POST /api/goals/{id}/plan` (admin only).
async fn trigger_goal_plan(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<TriggerGoalPlanResult>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let res = trigger_goal_plan_now(&state, id.trim(), &caller.agent_id).await?;
    Ok(Json(res))
}

// ---------------------------------------------------------------------------
// Checklist Step Submissions & Structured Experiments
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct ListStepSubmissionsQuery {
    #[serde(default)]
    status: Option<GoalStepSubmissionStatus>,
}

/// `GET /api/goals/{id}/step-submissions`
async fn list_goal_step_submissions(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Query(query): Query<ListStepSubmissionsQuery>,
) -> ApiResult<Json<Vec<GoalStepSubmission>>> {
    let _caller = extract_caller(caller_ext)?;
    ensure_goal_exists(&state, id.trim()).await?;
    let rows = state
        .store
        .list_goal_step_submissions(id.trim(), query.status)
        .await?;
    Ok(Json(rows))
}

#[derive(Debug, Deserialize)]
struct SubmitGoalStepRequest {
    checklist_item_id: String,
    summary: String,
    #[serde(default)]
    proof: Option<String>,
    #[serde(default)]
    attachment_ids: Vec<String>,
    #[serde(default)]
    item_ids: Vec<String>,
}

/// `POST /api/goals/{id}/step-submissions`
async fn submit_goal_step(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(body): Json<SubmitGoalStepRequest>,
) -> ApiResult<(StatusCode, Json<GoalStepSubmission>)> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let submission = state
        .store
        .create_goal_step_submission(SubmitGoalStep {
            goal_id: id.trim().to_string(),
            checklist_item_id: body.checklist_item_id,
            submitted_by: caller.agent_id,
            summary: body.summary,
            proof: body.proof,
            attachment_ids: body.attachment_ids,
            item_ids: body.item_ids,
        })
        .await?;
    Ok((StatusCode::CREATED, Json(submission)))
}

#[derive(Debug, Deserialize)]
struct ListExperimentsQuery {
    #[serde(default)]
    status: Option<GoalExperimentStatus>,
    #[serde(default)]
    limit: Option<usize>,
}

/// `GET /api/goals/{id}/experiments`
async fn list_goal_experiments(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Query(query): Query<ListExperimentsQuery>,
) -> ApiResult<Json<Vec<GoalExperiment>>> {
    let _caller = extract_caller(caller_ext)?;
    ensure_goal_exists(&state, id.trim()).await?;
    let rows = state
        .store
        .list_goal_experiments(
            id.trim(),
            query.status,
            query.limit.unwrap_or(DEFAULT_GOAL_EXPERIMENTS_LIMIT),
        )
        .await?;
    Ok(Json(rows))
}

#[derive(Debug, Deserialize)]
struct UpsertGoalExperimentRequest {
    #[serde(default, alias = "experiment_id")]
    id: Option<String>,
    title: String,
    #[serde(default)]
    hypothesis: String,
    #[serde(default)]
    status: GoalExperimentStatus,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    item_id: Option<String>,
    #[serde(default)]
    pr_number: Option<u64>,
    #[serde(default)]
    baseline_value: Option<f64>,
    #[serde(default)]
    result_value: Option<f64>,
    #[serde(default)]
    attachment_ids: Vec<String>,
    #[serde(default)]
    outcome_notes: Option<String>,
}

/// `POST /api/goals/{id}/experiments`
async fn upsert_goal_experiment(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(body): Json<UpsertGoalExperimentRequest>,
) -> ApiResult<(StatusCode, Json<GoalExperiment>)> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let is_new = body.id.as_deref().is_none_or(|s| s.trim().is_empty());
    let mut saved = state
        .store
        .upsert_goal_experiment(UpsertGoalExperiment {
            id: body.id,
            goal_id: id.trim().to_string(),
            title: body.title,
            hypothesis: body.hypothesis,
            status: body.status,
            branch: body.branch,
            item_id: body.item_id,
            pr_number: body.pr_number,
            baseline_value: body.baseline_value,
            result_value: body.result_value,
            attachment_ids: body.attachment_ids,
            outcome_notes: body.outcome_notes,
            memory_id: None,
            proposed_by: caller.agent_id.clone(),
        })
        .await?;

    if matches!(
        saved.status,
        GoalExperimentStatus::Kept | GoalExperimentStatus::Discarded
    ) && saved.memory_id.is_none()
        && saved
            .outcome_notes
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        && let Some(updated) = capture_experiment_memory(&state, &saved, &caller).await
    {
        saved = updated;
    }

    let status = if is_new {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(saved)))
}

async fn capture_experiment_memory(
    state: &AppState,
    exp: &GoalExperiment,
    caller: &McpCaller,
) -> Option<GoalExperiment> {
    let kind = match exp.status {
        GoalExperimentStatus::Kept => "decision",
        GoalExperimentStatus::Discarded => "gotcha",
        _ => return None,
    };
    let title: String = format!("Experiment ({}): {}", exp.status, exp.title)
        .chars()
        .take(MAX_MEMORY_TITLE_CHARS)
        .collect();
    let body = build_experiment_memory_body(exp);
    let slug = resolve_unique_memory_slug(state, &exp.project_slug, &title, &exp.id).await;
    let source = if caller.role == AgentRole::Agent {
        MemorySource::Agent
    } else {
        MemorySource::Human
    };
    let memory = match state
        .store
        .create_memory(CreateProjectMemory {
            project_slug: exp.project_slug.clone(),
            slug: Some(slug),
            title,
            body,
            recall: MemoryRecallMode::Ambient,
            kind: kind.to_string(),
            concepts: vec![
                "goal".to_string(),
                "experiment".to_string(),
                exp.status.as_str().to_string(),
            ],
            triggers: Vec::new(),
            scope: MemoryScope::default(),
            priority: DEFAULT_MEMORY_PRIORITY,
            source,
            repo_path: None,
            author_id: caller.agent_id.clone(),
            confidence: MemoryConfidence::Confirmed,
            links: vec![MemoryLink {
                rel: MemoryLinkRel::Evidence,
                target: format!("goal:{}", exp.goal_id),
            }],
            meta: BTreeMap::new(),
        })
        .await
    {
        Ok(mem) => mem,
        Err(err) => {
            warn!(experiment = %exp.id, error = %err, "failed to auto-capture experiment memory");
            return None;
        }
    };

    state
        .memory_engine
        .on_memory_mutated(&exp.project_slug, &memory.id, false)
        .await;

    state
        .store
        .upsert_goal_experiment(UpsertGoalExperiment {
            id: Some(exp.id.clone()),
            goal_id: exp.goal_id.clone(),
            title: exp.title.clone(),
            hypothesis: exp.hypothesis.clone(),
            status: exp.status,
            branch: exp.branch.clone(),
            item_id: exp.item_id.clone(),
            pr_number: exp.pr_number,
            baseline_value: exp.baseline_value,
            result_value: exp.result_value,
            attachment_ids: exp.attachment_ids.clone(),
            outcome_notes: exp.outcome_notes.clone(),
            memory_id: Some(memory.id),
            proposed_by: exp.proposed_by.clone(),
        })
        .await
        .ok()
}

fn build_experiment_memory_body(exp: &GoalExperiment) -> String {
    let mut out = String::new();
    if !exp.hypothesis.trim().is_empty() {
        let _ = writeln!(out, "**Hypothesis:** {}", exp.hypothesis.trim());
    }
    if let (Some(base), Some(res)) = (exp.baseline_value, exp.result_value) {
        let delta_txt = exp
            .delta
            .map_or_else(String::new, |d| format!(" (delta {d:+})"));
        let _ = writeln!(out, "**Measurement:** {base} → {res}{delta_txt}");
    }
    if let Some(ref branch) = exp.branch {
        let _ = writeln!(out, "**Branch:** `{branch}`");
    }
    if let Some(pr) = exp.pr_number {
        let _ = writeln!(out, "**PR:** #{pr}");
    }
    if let Some(ref notes) = exp.outcome_notes {
        if !out.is_empty() {
            out.push('\n');
        }
        let _ = write!(out, "**Outcome:** {}", notes.trim());
    }
    out.chars().take(MAX_MEMORY_BODY_CHARS).collect()
}

async fn resolve_unique_memory_slug(
    state: &AppState,
    project_slug: &str,
    title: &str,
    exp_id: &str,
) -> String {
    let base = slugify_memory_title(title);
    if state
        .store
        .get_memory_by_slug(project_slug, &base)
        .await
        .ok()
        .flatten()
        .is_none()
    {
        return base;
    }
    let short = &exp_id[..8.min(exp_id.len())];
    let suffix = format!("-{short}");
    let max_prefix = MAX_MEMORY_SLUG_CHARS.saturating_sub(suffix.len());
    let prefix: String = base.chars().take(max_prefix).collect();
    let trimmed = prefix.trim_end_matches('-');
    if trimmed.is_empty() {
        format!("exp{suffix}")
    } else {
        format!("{trimmed}{suffix}")
    }
}

async fn ensure_goal_exists(state: &AppState, goal_id: &str) -> ApiResult<()> {
    if state.store.get_goal(goal_id).await?.is_none() {
        return Err(ApiError::not_found(format!("goal '{goal_id}'")));
    }
    Ok(())
}
