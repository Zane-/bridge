//! REST handlers for voice calls (`docs/voice-protocol.md`).

use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{delete, get, post};
use bridge_core::{
    AgentCallUsage, BridgeError, Call, CallAgentState, CallLine, DISPATCHED_SESSION_HEADER,
    ModelSelection, ParticipantKind, Speech, UsdCost, request_by_person,
};
use bridge_mcp::McpCaller;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::warn;

use crate::auth::{require_admin, require_write};
use crate::error::{ApiError, ApiResult};
use crate::routes::extract_caller;
use crate::state::AppState;
use crate::voice::briefing;
use crate::voice::sessions::CallGrant;
use crate::voice::setup::{self, CheckReport, SetupStatus};
use crate::voice::token::VideoGrant;
use crate::voice::{Ticket, VoiceRuntime};

const DEFAULT_CALL_LIMIT: u32 = 20;
const MAX_CALL_LIMIT: u32 = 100;
const DEFAULT_LINE_LIMIT: u32 = 500;
const MAX_LINE_LIMIT: u32 = 1_000;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/voice", get(status))
        .route("/api/voice/setup", get(setup_status))
        .route("/api/voice/setup/check", post(setup_check))
        .route(
            "/api/projects/{slug}/calls",
            get(list_calls).post(start_call),
        )
        .route("/api/calls/{id}", get(get_call))
        .route("/api/calls/{id}/join", post(join_call))
        .route("/api/calls/{id}/leave", post(leave_call))
        .route("/api/calls/{id}/end", post(end_call))
        .route("/api/calls/{id}/transcript", get(transcript))
        .route("/api/calls/{id}/agents", post(invite_agent))
        .route("/api/calls/{id}/agents/{agent_id}", delete(remove_agent))
        .route("/api/calls/{id}/session", post(start_session))
        .route("/api/calls/{id}/speech", post(say))
        .route("/api/calls/{id}/usage", post(agent_usage))
        .route("/api/calls/{id}/agent-state", post(agent_state))
}

pub(super) fn voice(state: &AppState) -> ApiResult<&Arc<VoiceRuntime>> {
    state.voice.as_ref().ok_or_else(|| {
        ApiError(BridgeError::Conflict(
            "voice calls are not configured".to_string(),
        ))
    })
}

/// Who is changing a call. It must be a person: agents and dispatched sessions do not start,
/// join or end calls.
pub(super) fn person(caller_ext: Option<Extension<McpCaller>>) -> ApiResult<McpCaller> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    if request_by_person() {
        Ok(caller)
    } else {
        Err(ApiError(BridgeError::Forbidden))
    }
}

/// An agent's runner, using that agent's own token. A call session only reads, so what its agent
/// says or proposes reaches the hub this way, as data. Dispatched sessions and members are refused,
/// as for `POST /api/calls/{id}/session`.
pub(super) fn runner(
    caller_ext: Option<Extension<McpCaller>>,
    headers: &HeaderMap,
) -> ApiResult<McpCaller> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    if headers.contains_key(DISPATCHED_SESSION_HEADER) || caller.member.is_some() {
        return Err(ApiError(BridgeError::Forbidden));
    }
    Ok(caller)
}

pub(super) async fn find(state: &AppState, id: &str) -> ApiResult<Call> {
    state
        .store
        .get_call(id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("call '{id}'")))
}

/// `GET /api/voice`
async fn status(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
) -> ApiResult<Json<Value>> {
    let _caller = extract_caller(caller_ext)?;
    Ok(Json(json!({ "enabled": state.voice.is_some() })))
}

/// `GET /api/voice/setup`: what the hub owner has configured. Never a secret.
async fn setup_status(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
) -> ApiResult<Json<SetupStatus>> {
    require_admin(&extract_caller(caller_ext)?)?;
    Ok(Json(setup::status(
        &state.voice_config,
        state.voice.as_deref(),
        state.store.voice_speech_status(),
        |name| std::env::var(name).ok(),
    )))
}

/// `POST /api/voice/setup/check`: asks LiveKit whether it works.
async fn setup_check(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
) -> ApiResult<Json<CheckReport>> {
    require_admin(&extract_caller(caller_ext)?)?;
    Ok(Json(setup::check(voice(&state)?).await))
}

#[derive(Debug, Default, Deserialize)]
struct ListQuery {
    limit: Option<u32>,
}

/// `GET /api/projects/{slug}/calls`
async fn list_calls(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
    Query(query): Query<ListQuery>,
) -> ApiResult<Json<Vec<Call>>> {
    let _caller = extract_caller(caller_ext)?;
    voice(&state)?;
    let limit = query
        .limit
        .unwrap_or(DEFAULT_CALL_LIMIT)
        .clamp(1, MAX_CALL_LIMIT);
    Ok(Json(
        state
            .store
            .list_calls(Some(slug.trim()), false, limit)
            .await?,
    ))
}

#[derive(Debug, Default, Deserialize)]
struct StartRequest {
    #[serde(default)]
    title: String,
}

/// `POST /api/projects/{slug}/calls`
async fn start_call(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
    Json(body): Json<StartRequest>,
) -> ApiResult<(StatusCode, Json<Call>)> {
    // Calls being off is answered before who is asking, here and below.
    voice(&state)?;
    let caller = person(caller_ext)?;
    let (call, new) = state
        .store
        .start_call(slug.trim(), &body.title, &caller.agent_id)
        .await?;
    let status = if new {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(call)))
}

/// `GET /api/calls/{id}`
async fn get_call(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Call>> {
    let _caller = extract_caller(caller_ext)?;
    voice(&state)?;
    Ok(Json(find(&state, &id).await?))
}

#[derive(Debug, Default, Deserialize)]
struct TranscriptQuery {
    after: Option<i64>,
    limit: Option<u32>,
}

/// `GET /api/calls/{id}/transcript`
async fn transcript(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Query(query): Query<TranscriptQuery>,
) -> ApiResult<Json<Vec<CallLine>>> {
    let _caller = extract_caller(caller_ext)?;
    voice(&state)?;
    let limit = query
        .limit
        .unwrap_or(DEFAULT_LINE_LIMIT)
        .clamp(1, MAX_LINE_LIMIT);
    Ok(Json(
        state
            .store
            .list_call_lines(&id, query.after.unwrap_or(0), limit)
            .await?,
    ))
}

#[derive(Debug, Serialize)]
struct Joined {
    call: Call,
    #[serde(flatten)]
    ticket: Ticket,
}

/// `POST /api/calls/{id}/join`
async fn join_call(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Joined>> {
    let voice = voice(&state)?;
    let caller = person(caller_ext)?;
    let handle = caller.agent_id.as_str();
    let call = state
        .store
        .join_call(&id, handle, ParticipantKind::Human)
        .await?;
    let ticket = voice.ticket(&call, &format!("user:{handle}"), handle, VideoGrant::Person);
    Ok(Json(Joined { call, ticket }))
}

/// `POST /api/calls/{id}/leave`
async fn leave_call(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Call>> {
    let voice = voice(&state)?;
    let caller = person(caller_ext)?;
    let was_running = find(&state, &id).await?.is_active();
    let call = state
        .store
        .leave_call(&id, &caller.agent_id, ParticipantKind::Human)
        .await?;
    if was_running && !call.is_active() {
        voice.close_room(&call.id);
    }
    Ok(Json(call))
}

/// `POST /api/calls/{id}/end`: for someone in the call, whoever started it, or a hub admin.
async fn end_call(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Call>> {
    let voice = voice(&state)?;
    let caller = person(caller_ext)?;
    let call = find(&state, &id).await?;
    let may_end = caller.role.is_admin()
        || call.has_present(&caller.agent_id, ParticipantKind::Human)
        || call.started_by.eq_ignore_ascii_case(&caller.agent_id);
    if !may_end {
        return Err(ApiError(BridgeError::Forbidden));
    }
    let was_running = call.is_active();
    let call = state.store.end_call(&id, &caller.agent_id).await?;
    if was_running {
        voice.close_room(&call.id);
    }
    Ok(Json(call))
}

#[derive(Debug, Deserialize)]
struct InviteRequest {
    agent_id: String,
}

/// `POST /api/calls/{id}/agents`: a person brings one of the hub's agents into the call. Members
/// are refused this route (`crate::access`), so a teammate cannot direct an agent through a call.
async fn invite_agent(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(body): Json<InviteRequest>,
) -> ApiResult<Json<Call>> {
    voice(&state)?;
    person(caller_ext)?;
    let wanted = body.agent_id.trim();
    let agent = state
        .store
        .list_owner_agents()
        .await?
        .into_iter()
        .find(|agent| agent.agent_id.eq_ignore_ascii_case(wanted))
        .ok_or_else(|| ApiError::not_found(format!("agent '{wanted}'")))?;
    Ok(Json(
        state
            .store
            .join_call(&id, &agent.agent_id, ParticipantKind::Agent)
            .await?,
    ))
}

/// `DELETE /api/calls/{id}/agents/{agent_id}`: takes an agent out and ends its session.
async fn remove_agent(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path((id, agent_id)): Path<(String, String)>,
) -> ApiResult<Json<Call>> {
    let voice = voice(&state)?;
    person(caller_ext)?;
    let call = find(&state, &id).await?;
    // The stored spelling, which is what the store matches.
    let Some(agent) = call.participants.iter().find(|p| {
        p.kind == ParticipantKind::Agent && p.handle.eq_ignore_ascii_case(agent_id.trim())
    }) else {
        return Ok(Json(call));
    };
    let call = state
        .store
        .leave_call(&id, &agent.handle, ParticipantKind::Agent)
        .await?;
    voice.sessions.revoke(&call.id, &agent.handle);
    Ok(Json(call))
}

#[derive(Debug, Serialize)]
struct SessionCredential {
    call_id: String,
    project_slug: String,
    token: String,
    /// What the agent is told about the project as it joins.
    briefing: String,
    /// The model the owner picked for this agent's calls.
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<ModelSelection>,
}

#[derive(Debug, Default, Deserialize)]
struct SessionRequest {
    /// What people call the agent, beyond its handle.
    #[serde(default)]
    names: Vec<String>,
}

/// `POST /api/calls/{id}/session`: an invited agent's runner takes the credential its call session
/// uses, with the agent's own token. It opens less than that token does.
async fn start_session(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Option<Json<SessionRequest>>,
) -> ApiResult<Json<SessionCredential>> {
    let voice = voice(&state)?;
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    // A dispatched session may be held to one project, which a call elsewhere would widen.
    if headers.contains_key(DISPATCHED_SESSION_HEADER) {
        return Err(ApiError(BridgeError::Forbidden));
    }
    let call = find(&state, &id).await?;
    if !call.is_active() {
        return Err(ApiError(BridgeError::Conflict(
            "this call has ended".to_string(),
        )));
    }
    if !call.has_present(&caller.agent_id, ParticipantKind::Agent) {
        return Err(ApiError(BridgeError::Forbidden));
    }
    if let Some(Json(SessionRequest { names })) = body
        && !names.is_empty()
    {
        state
            .store
            .set_call_agent_names(&call.id, &caller.agent_id, names)
            .await?;
    }
    let settings = state.store.voice_settings().await?;
    let model = settings
        .models
        .iter()
        .find(|(agent, _)| agent.eq_ignore_ascii_case(&caller.agent_id))
        .map(|(_, selection)| selection.clone());
    // An agent with no briefing is still worth having in the call.
    let briefing = briefing::briefing(&*state.store, &call.project_slug, &settings.instructions)
        .await
        .unwrap_or_else(|err| {
            warn!(call = %call.id, error = %err, "could not write a call briefing");
            String::new()
        });
    let token = voice.sessions.mint(CallGrant {
        call_id: call.id.clone(),
        project_slug: call.project_slug.clone(),
        agent_id: caller.agent_id,
        wrap_up_until: None,
    });
    Ok(Json(SessionCredential {
        call_id: call.id,
        project_slug: call.project_slug,
        token,
        briefing,
        model,
    }))
}

#[derive(Debug, Deserialize)]
struct SayRequest {
    text: String,
    /// The hand the reply answers. One that was dismissed or asked again takes no reply.
    #[serde(default)]
    request_id: Option<String>,
}

/// `POST /api/calls/{id}/speech`: a called-on agent's runner hands in the agent's reply, which the
/// voice worker speaks. Who is speaking comes from the token, never from the request.
async fn say(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<SayRequest>,
) -> ApiResult<(StatusCode, Json<Speech>)> {
    voice(&state)?;
    let caller = runner(caller_ext, &headers)?;
    if !find(&state, &id)
        .await?
        .has_present(&caller.agent_id, ParticipantKind::Agent)
    {
        return Err(ApiError(BridgeError::Forbidden));
    }
    let speech = state
        .store
        .request_speech(
            &id,
            &caller.agent_id,
            &body.text,
            body.request_id.as_deref(),
        )
        .await?;
    Ok((StatusCode::ACCEPTED, Json(speech)))
}

fn parse_non_negative_usd(field: &str, value: Option<f64>) -> ApiResult<Option<UsdCost>> {
    match value {
        None => Ok(None),
        Some(usd) if usd.is_finite() && (0.0..=1.0e9).contains(&usd) => {
            Ok(Some(UsdCost::from_usd(usd)))
        }
        Some(_) => Err(ApiError::bad_request(format!(
            "{field} must be a finite non-negative number"
        ))),
    }
}

#[derive(Debug, Deserialize)]
struct AgentUsageRequest {
    session_id: String,
    session_cost_usd: Option<f64>,
    #[serde(default)]
    replies_used: u32,
    #[serde(default)]
    reply_budget: u32,
}

/// `POST /api/calls/{id}/usage`: records an invited agent's CLI session running-cost delta and
/// stay reply count.
async fn agent_usage(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<AgentUsageRequest>,
) -> ApiResult<Json<Call>> {
    voice(&state)?;
    let caller = runner(caller_ext, &headers)?;
    let session_cost_usd = parse_non_negative_usd("session_cost_usd", body.session_cost_usd)?;
    let call = state
        .store
        .record_agent_call_usage(
            &id,
            &caller.agent_id,
            AgentCallUsage {
                session_id: body.session_id,
                session_cost_usd,
                replies_used: body.replies_used,
                reply_budget: body.reply_budget,
            },
        )
        .await?;
    Ok(Json(call))
}

#[derive(Debug, Deserialize)]
struct AgentStateRequest {
    state: CallAgentState,
    #[serde(default)]
    detail: Option<String>,
}

/// `POST /api/calls/{id}/agent-state`: updates an invited agent's availability in a running call
/// (active, paused, usage limit, daily cap, or turn budget).
async fn agent_state(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<AgentStateRequest>,
) -> ApiResult<Json<Call>> {
    voice(&state)?;
    let caller = runner(caller_ext, &headers)?;
    let call = state
        .store
        .set_call_agent_state(&id, &caller.agent_id, body.state, body.detail.as_deref())
        .await?;
    Ok(Json(call))
}
