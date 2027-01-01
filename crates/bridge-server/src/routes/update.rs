//! `/api/update`: see whether Bridge is behind, and update it.
//!
//! An update runs the repository's code on the hub machine, so only the hub owner reads it and
//! only the owner signed in as a person starts one. There is no MCP tool.

use axum::Router;
use axum::extract::{Extension, Json, Query, State};
use axum::http::StatusCode;
use axum::routing::get;
use bridge_core::{BridgeError, DispatchRunFilter};
use bridge_mcp::McpCaller;
use serde::Deserialize;

use super::extract_caller;
use crate::auth::ByPerson;
use crate::error::{ApiError, ApiResult};
use crate::self_update::{Job, StartError, Status};
use crate::state::AppState;

pub(super) fn routes() -> Router<AppState> {
    Router::new().route("/api/update", get(get_update).post(start_update))
}

#[derive(Debug, Deserialize)]
struct StatusQuery {
    /// Ask GitHub for new commits first.
    #[serde(default)]
    check: bool,
}

#[derive(Debug, Deserialize)]
struct StartBody {
    server: bool,
    #[serde(default)]
    devices: Vec<String>,
}

fn require_owner(state: &AppState, caller_ext: Option<Extension<McpCaller>>) -> ApiResult<()> {
    let caller = extract_caller(caller_ext)?;
    // An agent's session can carry the owner's token, which doesn't make it the owner.
    let agent = caller.dispatched || caller.model.is_some() || caller.call.is_some();
    let owner =
        !agent && caller.role.is_admin() && caller.member.is_none() && caller.held_to.is_none();
    // Without sign-in, every local process would be the owner.
    if owner && !state.auth.dev_no_auth {
        Ok(())
    } else {
        Err(ApiError(BridgeError::Forbidden))
    }
}

async fn get_update(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<StatusQuery>,
) -> ApiResult<Json<Status>> {
    require_owner(&state, caller_ext)?;
    let mut status = state.updater.status(query.check).await;
    status.active_runs = state
        .store
        .query_dispatch_runs(DispatchRunFilter {
            active_only: true,
            limit: Some(200),
            ..DispatchRunFilter::default()
        })
        .await?
        .len();
    Ok(Json(status))
}

async fn start_update(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    by_person: Option<Extension<ByPerson>>,
    Json(body): Json<StartBody>,
) -> ApiResult<(StatusCode, Json<Job>)> {
    require_owner(&state, caller_ext)?;
    if by_person.is_none() {
        return Err(ApiError(BridgeError::Forbidden));
    }
    match state.updater.start(body.server, &body.devices).await {
        Ok(job) => Ok((StatusCode::ACCEPTED, Json(job))),
        Err(StartError::Invalid(reason)) => Err(ApiError::bad_request(reason)),
        Err(StartError::Blocked(reason)) => Err(ApiError(BridgeError::Conflict(reason))),
    }
}
