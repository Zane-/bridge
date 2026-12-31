//! REST handlers for a call's floor: who is called on, dismissed or cut off, and the hands agents'
//! runners put up (`docs/voice-protocol.md`).

use axum::Json;
use axum::Router;
use axum::extract::{Extension, Path, State};
use axum::http::HeaderMap;
use axum::routing::post;
use bridge_core::{BridgeError, Call, HandReply, ParticipantKind};
use bridge_mcp::McpCaller;
use serde::Deserialize;

use crate::error::{ApiError, ApiResult};
use crate::routes::calls::{find, person, runner, voice};
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/calls/{id}/agents/{agent_id}/call-on", post(call_on))
        .route("/api/calls/{id}/agents/{agent_id}/dismiss", post(dismiss))
        .route("/api/calls/{id}/interrupt", post(interrupt))
        .route("/api/calls/{id}/hand", post(hand))
}

/// The floor belongs to whoever is talking, so only a person in the call may direct it.
async fn person_in_call(
    state: &AppState,
    caller_ext: Option<Extension<McpCaller>>,
    id: &str,
) -> ApiResult<()> {
    voice(state)?;
    let caller = person(caller_ext)?;
    if find(state, id)
        .await?
        .has_present(&caller.agent_id, ParticipantKind::Human)
    {
        Ok(())
    } else {
        Err(ApiError(BridgeError::Forbidden))
    }
}

/// `POST /api/calls/{id}/agents/{agent_id}/call-on`
async fn call_on(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path((id, agent_id)): Path<(String, String)>,
) -> ApiResult<Json<Call>> {
    person_in_call(&state, caller_ext, &id).await?;
    Ok(Json(
        state.store.call_on_agent(&id, agent_id.trim()).await?,
    ))
}

/// `POST /api/calls/{id}/agents/{agent_id}/dismiss`
async fn dismiss(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path((id, agent_id)): Path<(String, String)>,
) -> ApiResult<Json<Call>> {
    person_in_call(&state, caller_ext, &id).await?;
    Ok(Json(
        state.store.dismiss_call_hand(&id, agent_id.trim()).await?,
    ))
}

/// `POST /api/calls/{id}/interrupt`
async fn interrupt(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Call>> {
    person_in_call(&state, caller_ext, &id).await?;
    Ok(Json(state.store.interrupt_call(&id).await?))
}

#[derive(Debug, Deserialize)]
struct HandRequest {
    request_id: String,
    #[serde(default)]
    preview: String,
    #[serde(default)]
    text: Option<String>,
}

/// `POST /api/calls/{id}/hand`: an invited agent's runner answers a request for a draft, or passes
/// by sending no text. Which agent it is comes from the token.
async fn hand(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<HandRequest>,
) -> ApiResult<Json<Call>> {
    voice(&state)?;
    let caller = runner(caller_ext, &headers)?;
    let reply = HandReply {
        request_id: body.request_id,
        preview: body.preview,
        text: body.text,
    };
    Ok(Json(
        state
            .store
            .submit_call_hand(&id, &caller.agent_id, reply)
            .await?,
    ))
}
