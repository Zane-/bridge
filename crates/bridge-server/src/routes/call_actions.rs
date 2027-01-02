//! Whether a voice call's agents only read, or may also change the hub.

use axum::Json;
use axum::Router;
use axum::extract::{Extension, Path, State};
use axum::routing::post;
use bridge_core::Call;
use bridge_mcp::McpCaller;
use serde::Deserialize;

use crate::auth::require_admin;
use crate::error::ApiResult;
use crate::routes::calls::{person, voice};
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/calls/{id}/actions", post(set_actions))
}

#[derive(Debug, Deserialize)]
struct ActionsRequest {
    enabled: bool,
}

/// `POST /api/calls/{id}/actions`: the hub owner, as a person, lets this call's agents act or
/// returns them to only reading. Off until turned on, and only for this call.
async fn set_actions(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(body): Json<ActionsRequest>,
) -> ApiResult<Json<Call>> {
    voice(&state)?;
    require_admin(&person(caller_ext)?)?;
    Ok(Json(
        state
            .store
            .set_call_agents_can_act(&id, body.enabled)
            .await?,
    ))
}
