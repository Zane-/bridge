//! Owner/admin-only runtime observability endpoints for persistent TTL caches (`/api/cache/*`).

use axum::extract::{Extension, State};
use axum::routing::get;
use axum::{Json, Router};
use bridge_core::{AgentRole, BridgeError, CacheStats};
use bridge_mcp::McpCaller;
use serde::{Deserialize, Serialize};

use crate::error::{ApiError, ApiResult};
use crate::routes::extract_caller;
use crate::state::AppState;

/// Mounts all `/api/cache/*` endpoints (owner/admin-only).
pub fn routes() -> Router<AppState> {
    Router::new().route("/api/cache/stats", get(get_cache_stats))
}

/// Response payload for `GET /api/cache/stats`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheStatsResponse {
    /// Live runtime and persistence lifecycle telemetry for every registered TTL cache.
    pub caches: Vec<CacheStats>,
}

const fn is_hub_owner_admin(caller: &McpCaller) -> bool {
    matches!(caller.role, AgentRole::Admin) && caller.member.is_none() && caller.held_to.is_none()
}

/// `GET /api/cache/stats`
///
/// Returns live RAM and persistence telemetry snapshots for every registered persistent TTL cache.
/// Restricted strictly to the hub owner (`AgentRole::Admin`, non-member, non-held).
pub async fn get_cache_stats(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
) -> ApiResult<Json<CacheStatsResponse>> {
    let caller = extract_caller(caller_ext)?;
    if !is_hub_owner_admin(&caller) {
        return Err(ApiError(BridgeError::Forbidden));
    }
    Ok(Json(CacheStatsResponse {
        caches: state.cache_registry.all_stats(),
    }))
}
