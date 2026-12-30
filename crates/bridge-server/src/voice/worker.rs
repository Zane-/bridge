//! The voice worker's routes. They take the worker's own secret: hub tokens do not open them,
//! and the secret opens nothing else.

use std::convert::Infallible;
use std::future;
use std::time::Duration;

use axum::extract::{Path, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use bridge_core::{BridgeError, Call, HubEvent, ParticipantKind};
use futures_util::stream::{self, StreamExt};
use serde::Deserialize;
use serde_json::json;
use tokio_stream::wrappers::BroadcastStream;

use crate::error::{ApiError, ApiResult};
use crate::routes::events::wait_for_shutdown;
use crate::state::AppState;
use crate::voice::token::VideoGrant;
use crate::voice::{Ticket, VoiceRuntime};

/// Most running calls a snapshot holds (one per project).
const MAX_SNAPSHOT_CALLS: u32 = 500;

/// The worker's routes, behind its secret.
pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/voice/worker/events", get(events))
        .route("/api/voice/worker/calls/{id}/token", post(ticket))
        .route(
            "/api/voice/worker/calls/{id}/participants/{handle}/left",
            post(participant_left),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_worker,
        ))
        .with_state(state)
}

async fn require_worker(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let Some(voice) = state.voice.as_ref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let presented = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    if presented.is_some_and(|secret| voice.is_worker(secret)) {
        next.run(req).await
    } else {
        StatusCode::UNAUTHORIZED.into_response()
    }
}

fn call_event(call: &Call) -> Event {
    Event::default()
        .event("call_updated")
        .data(json!({ "call": call }).to_string())
}

/// `GET /api/voice/worker/events`: the running calls, then every change.
async fn events(State(state): State<AppState>) -> ApiResult<Response> {
    // Subscribe first, so a change made while the snapshot is read is not lost.
    let changes = state.store.subscribe();
    let connection = state.voice.as_ref().map(VoiceRuntime::connect_worker);
    let calls = state
        .store
        .list_calls(None, true, MAX_SNAPSHOT_CALLS)
        .await?;
    let snapshot = Event::default()
        .event("snapshot")
        .data(json!({ "calls": calls }).to_string());
    let live = BroadcastStream::new(changes)
        // A worker that fell behind reconnects and starts from a new snapshot.
        .take_while(|item| future::ready(item.is_ok()))
        .filter_map(|item| {
            future::ready(match item {
                Ok(HubEvent::CallUpdated(call)) => Some(call_event(&call)),
                _ => None,
            })
        });
    let frames = stream::once(future::ready(snapshot))
        .chain(live)
        .take_until(wait_for_shutdown(state.shutdown_rx.clone()))
        .map(move |frame| {
            // Held by the stream, so the worker counts as connected until it goes.
            let _connected = &connection;
            Ok::<_, Infallible>(frame)
        });
    Ok(Sse::new(frames)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response())
}

#[derive(Debug, Deserialize)]
struct TicketRequest {
    identity: String,
}

async fn find_call(state: &AppState, id: &str) -> ApiResult<Call> {
    state
        .store
        .get_call(id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("call '{id}'")))
}

/// `POST /api/voice/worker/calls/{id}/token`: the worker's ear, or one invited agent's voice.
async fn ticket(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<TicketRequest>,
) -> ApiResult<Json<Ticket>> {
    let call = find_call(&state, &id).await?;
    if !call.is_active() {
        return Err(ApiError(BridgeError::Conflict(
            "this call has ended".to_string(),
        )));
    }
    let identity = body.identity.as_str();
    let (grant, name) = if identity == "worker" {
        (VideoGrant::Listener, "worker")
    } else {
        let agent = identity
            .strip_prefix("agent:")
            .filter(|agent| call.has_present(agent, ParticipantKind::Agent))
            .ok_or_else(|| {
                ApiError::bad_request("identity must be 'worker' or an agent in this call")
            })?;
        (VideoGrant::Speaker, agent)
    };
    let voice = state
        .voice
        .as_ref()
        .ok_or_else(|| ApiError::not_found("voice"))?;
    Ok(Json(voice.ticket(&call, identity, name, grant)))
}

/// `POST /api/voice/worker/calls/{id}/participants/{handle}/left`: a person's connection dropped.
async fn participant_left(
    State(state): State<AppState>,
    Path((id, handle)): Path<(String, String)>,
) -> ApiResult<Json<Call>> {
    let was_running = find_call(&state, &id).await?.is_active();
    let call = state
        .store
        .leave_call(&id, &handle, ParticipantKind::Human)
        .await?;
    if was_running
        && !call.is_active()
        && let Some(voice) = state.voice.as_ref()
    {
        voice.close_room(&call.id);
    }
    Ok(Json(call))
}
