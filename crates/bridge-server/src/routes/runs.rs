//! Run events API: list runs, replay one run's events, request a cancel, per-agent stats, and
//! the dispatcher's batched event ingest.

use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use bridge_core::{
    AgentRole, AgentRunStats, BridgeError, DispatchRun, DispatchRunFilter, DispatchRunState,
    MAX_STEER_CHARS, MemberRole, Message, MessageSource, PostMessage, RunEvent, RunEventInput,
    SteerMode, format_timestamp, now_utc,
};
use bridge_mcp::{McpCaller, reach};
use serde::{Deserialize, Serialize};

use crate::auth::require_write;
use crate::error::{ApiError, ApiResult};
use crate::routes::dispatch::reporting_worker;
use crate::routes::{clean_opt, extract_caller};
use crate::state::AppState;

const DEFAULT_EVENT_PAGE: usize = 500;
const DEFAULT_STATS_DAYS: u32 = 7;
const MAX_STATS_DAYS: u32 = 90;

/// Run event routes.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/runs", get(list_runs))
        .route("/api/runs/{id}", get(get_run))
        .route("/api/runs/{id}/cancel", post(cancel_run))
        .route("/api/runs/{id}/steer", post(steer_run))
        .route("/api/agents/{id}/stats", get(agent_stats))
        .route("/api/dispatch/runs/{id}/events", post(ingest_events))
}

#[derive(Debug, Default, Deserialize)]
pub struct RunListQuery {
    #[serde(default, alias = "project_slug")]
    pub project: Option<String>,
    #[serde(default)]
    pub scope_key: Option<String>,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub active: Option<bool>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct RunListResponse {
    pub runs: Vec<DispatchRun>,
}

/// `GET /api/runs?project=&scope_key=&agent_id=&state=&active=&limit=`
pub async fn list_runs(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<RunListQuery>,
) -> ApiResult<Json<RunListResponse>> {
    let caller = extract_caller(caller_ext)?;
    let run_state = clean_opt(query.state)
        .map(|s| s.parse::<DispatchRunState>())
        .transpose()?;
    let filter = DispatchRunFilter {
        project_slug: clean_opt(query.project),
        agent_id: clean_opt(query.agent_id),
        scope_key: clean_opt(query.scope_key),
        state: run_state,
        active_only: query.active.unwrap_or(false),
        limit: query.limit,
    };
    let reach = caller.reach(MemberRole::Contributor);
    let runs = reach::query_dispatch_runs(state.store.as_ref(), &reach, filter).await?;
    Ok(Json(RunListResponse { runs }))
}

#[derive(Debug, Default, Deserialize)]
pub struct RunEventsQuery {
    #[serde(default)]
    pub after_seq: Option<i64>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct RunDetailResponse {
    pub run: DispatchRun,
    pub events: Vec<RunEvent>,
    /// More events exist past this page; fetch again with `after_seq` = last `seq`.
    pub has_more: bool,
    /// The run hit the per-run event cap, so later events were not stored.
    pub truncated: bool,
}

async fn load_run(state: &AppState, id: &str) -> ApiResult<DispatchRun> {
    state
        .store
        .get_dispatch_run(id.trim())
        .await?
        .ok_or_else(|| {
            ApiError(BridgeError::NotFound(format!(
                "dispatch run '{}'",
                id.trim()
            )))
        })
}

/// `GET /api/runs/{id}?after_seq=&limit=`: run plus a page of its events (replay/catch-up).
pub async fn get_run(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Query(query): Query<RunEventsQuery>,
) -> ApiResult<Json<RunDetailResponse>> {
    let _caller = extract_caller(caller_ext)?;
    let run = load_run(&state, &id).await?;
    let (events, has_more) = state
        .store
        .list_run_events(
            &run.id,
            query.after_seq.unwrap_or(0),
            query.limit.unwrap_or(DEFAULT_EVENT_PAGE),
        )
        .await?;
    let truncated = run.event_count >= bridge_core::MAX_RUN_EVENTS;
    Ok(Json(RunDetailResponse {
        run,
        events,
        has_more,
        truncated,
    }))
}

#[derive(Debug, Serialize)]
pub struct RunResponse {
    pub run: DispatchRun,
}

/// `POST /api/runs/{id}/cancel`: records a cancel request (admin, or the human who triggered
/// the run). The dispatcher stops the process and finishes the run as `cancelled`.
pub async fn cancel_run(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<(StatusCode, Json<RunResponse>)> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let run = load_run(&state, &id).await?;
    let is_trigger_author = run.trigger_author_id.eq_ignore_ascii_case(&caller.agent_id);
    if caller.role != AgentRole::Admin && !is_trigger_author {
        return Err(ApiError(BridgeError::Forbidden));
    }
    let run = state
        .store
        .request_run_cancel(&run.id, &caller.agent_id)
        .await?;
    Ok((StatusCode::ACCEPTED, Json(RunResponse { run })))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SteerRequest {
    pub text: String,
    #[serde(default)]
    pub mode: SteerMode,
}

#[derive(Debug, Serialize)]
pub struct SteerResponse {
    pub run: DispatchRun,
    /// Reserved for a future dedicated follow-up run; steers are currently delivered by the
    /// normal per-scope dispatch queue, so this is always `null`.
    pub queued_run: Option<DispatchRun>,
    /// The `@agent [steer] …` message posted to the run's reply channel.
    pub message: Message,
}

/// `POST /api/runs/{id}/steer {text, mode}`: records a `steer` event and posts an
/// `@agent [steer] …` message in the run's reply channel so the dispatcher delivers it as the
/// agent's next turn. `mode = "interrupt"` also requests a cancel of the current turn (409 once
/// the run has finished). Admin, or the human who triggered the run.
pub async fn steer_run(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(body): Json<SteerRequest>,
) -> ApiResult<(StatusCode, Json<SteerResponse>)> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let text = body.text.trim();
    if text.is_empty() {
        return Err(ApiError::bad_request("steer text must not be empty"));
    }
    if text.chars().count() > MAX_STEER_CHARS {
        return Err(ApiError::bad_request(format!(
            "steer text exceeds {MAX_STEER_CHARS} characters"
        )));
    }
    let run = load_run(&state, &id).await?;
    let is_trigger_author = run.trigger_author_id.eq_ignore_ascii_case(&caller.agent_id);
    if caller.role != AgentRole::Admin && !is_trigger_author {
        return Err(ApiError(BridgeError::Forbidden));
    }
    if run.reply_channel.trim().is_empty() {
        return Err(ApiError(BridgeError::Conflict(format!(
            "dispatch run '{}' has no reply channel to steer",
            run.id
        ))));
    }
    if body.mode == SteerMode::Interrupt && run.state.is_terminal() {
        return Err(ApiError(BridgeError::Conflict(format!(
            "dispatch run '{}' already finished ({}); use mode 'queue'",
            run.id, run.state
        ))));
    }
    // Record the Steer event BEFORE requesting cancel so interrupt-cancelled subagent runs
    // always observe the Interrupt steer event during completion sync.
    let (mut run, _events) = state
        .store
        .record_run_steer(&run.id, &caller.agent_id, text, body.mode)
        .await?;
    if body.mode == SteerMode::Interrupt {
        run = state
            .store
            .request_run_cancel(&run.id, &caller.agent_id)
            .await?;
    }
    let message = state
        .store
        .post_message(PostMessage {
            project_slug: run.project_slug.clone(),
            channel: run.reply_channel.clone(),
            author_id: caller.agent_id.clone(),
            author_display: None,
            author_role: Some(caller.role),
            body: format!("@{} [steer] {text}", run.agent_id),
            mentions: vec![run.agent_id.clone()],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(SteerResponse {
            run,
            queued_run: None,
            message,
        }),
    ))
}

#[derive(Debug, Default, Deserialize)]
pub struct StatsQuery {
    #[serde(default)]
    pub days: Option<u32>,
}

/// `GET /api/agents/{id}/stats?days=7`
pub async fn agent_stats(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(agent_id): Path<String>,
    Query(query): Query<StatsQuery>,
) -> ApiResult<Json<AgentRunStats>> {
    let _caller = extract_caller(caller_ext)?;
    let days = query
        .days
        .unwrap_or(DEFAULT_STATS_DAYS)
        .clamp(1, MAX_STATS_DAYS);
    let since = rfc3339_before_days(days)?;
    Ok(Json(
        state
            .store
            .agent_run_stats(agent_id.trim(), &since, days)
            .await?,
    ))
}

fn rfc3339_before_days(days: u32) -> ApiResult<String> {
    let secs = i64::from(days) * 86_400;
    let since = now_utc()
        .checked_sub(jiff::SignedDuration::from_secs(secs))
        .map_err(|err| ApiError(BridgeError::InvalidInput(format!("stats window: {err}"))))?;
    Ok(format_timestamp(since))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IngestEventsRequest {
    pub events: Vec<RunEventInput>,
}

#[derive(Debug, Serialize)]
pub struct IngestEventsResponse {
    pub run: DispatchRun,
    pub stored: usize,
    pub last_seq: i64,
}

/// `POST /api/dispatch/runs/{id}/events`: batched dispatcher ingest. Non-admin callers may only
/// append to their own runs.
pub async fn ingest_events(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<IngestEventsRequest>,
) -> ApiResult<Json<IngestEventsResponse>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let expected = (caller.role != AgentRole::Admin).then(|| caller.agent_id.clone());
    let (run, stored) = state
        .store
        .append_run_events(
            id.trim(),
            body.events,
            expected.as_deref(),
            reporting_worker(&headers).as_deref(),
        )
        .await?;
    Ok(Json(IngestEventsResponse {
        last_seq: run.event_count,
        stored: stored.len(),
        run,
    }))
}
