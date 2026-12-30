//! REST handlers for voice calls (`docs/voice-protocol.md`).

use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use bridge_core::{BridgeError, Call, CallLine, ParticipantKind, request_by_person};
use bridge_mcp::McpCaller;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::auth::require_write;
use crate::error::{ApiError, ApiResult};
use crate::routes::extract_caller;
use crate::state::AppState;
use crate::voice::token::VideoGrant;
use crate::voice::{Ticket, VoiceRuntime};

const DEFAULT_CALL_LIMIT: u32 = 20;
const MAX_CALL_LIMIT: u32 = 100;
const DEFAULT_LINE_LIMIT: u32 = 1_000;
const MAX_LINE_LIMIT: u32 = 5_000;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/voice", get(status))
        .route(
            "/api/projects/{slug}/calls",
            get(list_calls).post(start_call),
        )
        .route("/api/calls/{id}", get(get_call))
        .route("/api/calls/{id}/transcript", get(get_transcript))
        .route("/api/calls/{id}/join", post(join_call))
        .route("/api/calls/{id}/leave", post(leave_call))
        .route("/api/calls/{id}/end", post(end_call))
}

fn voice(state: &AppState) -> ApiResult<&Arc<VoiceRuntime>> {
    state.voice.as_ref().ok_or_else(|| {
        ApiError(BridgeError::Conflict(
            "voice calls are not configured".to_string(),
        ))
    })
}

/// Who is changing a call. It must be a person: agents and dispatched sessions do not start,
/// join or end calls.
fn person(caller_ext: Option<Extension<McpCaller>>) -> ApiResult<McpCaller> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    if request_by_person() {
        Ok(caller)
    } else {
        Err(ApiError(BridgeError::Forbidden))
    }
}

async fn find(state: &AppState, id: &str) -> ApiResult<Call> {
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
    limit: Option<u32>,
    offset: Option<u32>,
}

/// `GET /api/calls/{id}/transcript`
async fn get_transcript(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Query(query): Query<TranscriptQuery>,
) -> ApiResult<Json<Vec<CallLine>>> {
    let _caller = extract_caller(caller_ext)?;
    voice(&state)?;
    let call = find(&state, &id).await?;
    let limit = query
        .limit
        .unwrap_or(DEFAULT_LINE_LIMIT)
        .clamp(1, MAX_LINE_LIMIT);
    Ok(Json(
        state
            .store
            .list_call_lines(&call.id, limit, query.offset.unwrap_or(0))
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
