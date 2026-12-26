//! Protected REST and SSE route handlers mounted under `/api/*`.

mod collab;
mod events;
mod items;
mod workspace;

use axum::Router;
use axum::extract::Extension;
use axum::routing::{delete, get, post};
use collab_core::CollabError;
use collab_mcp::McpCaller;

use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

/// Builds the authenticated `/api/*` Axum router.
pub fn api_router() -> Router<AppState> {
    Router::new()
        // Bootstrap, bridges, config snippets, and GitHub sync
        .route("/api/bootstrap", get(workspace::get_bootstrap))
        .route("/api/bridges/status", get(workspace::get_bridges_status))
        .route("/api/config-snippets", get(workspace::get_config_snippets))
        .route("/api/github/sync", post(workspace::post_github_sync))
        // Projects & agents
        .route(
            "/api/projects",
            get(workspace::list_projects).post(workspace::upsert_project),
        )
        .route("/api/projects/{slug}", get(workspace::get_project))
        .route(
            "/api/agents",
            get(workspace::list_agents).post(workspace::register_agent),
        )
        // Admin token management
        .route(
            "/api/tokens",
            get(workspace::list_tokens).post(workspace::create_token),
        )
        .route("/api/tokens/{id}", delete(workspace::revoke_token))
        // Work items & reviews
        .route(
            "/api/items",
            get(items::list_items).post(items::create_item),
        )
        .route(
            "/api/items/{id}",
            get(items::get_item).patch(items::update_item),
        )
        .route("/api/items/{id}/claim", post(items::claim_item))
        .route("/api/items/{id}/release", post(items::release_item))
        .route(
            "/api/items/{id}/reviews",
            get(items::list_reviews).post(items::submit_review),
        )
        .route("/api/review-queue", get(items::get_review_queue))
        // Locks, messages, and forum threads
        .route(
            "/api/locks",
            get(collab::list_locks).post(collab::acquire_lock),
        )
        .route(
            "/api/locks/{project}/{resource}",
            delete(collab::release_lock),
        )
        .route(
            "/api/messages",
            get(collab::list_messages).post(collab::post_message),
        )
        .route(
            "/api/threads",
            get(collab::list_threads).post(collab::create_thread),
        )
        .route(
            "/api/threads/{id}",
            get(collab::get_thread).patch(collab::update_thread),
        )
        // Live Server-Sent Events stream
        .route("/api/events", get(events::stream_events))
}

/// Extracts the authenticated [`McpCaller`] inserted by auth middleware, failing closed if absent.
pub(crate) fn extract_caller(ext: Option<Extension<McpCaller>>) -> ApiResult<McpCaller> {
    ext.map(|Extension(caller)| caller)
        .ok_or(ApiError(CollabError::Unauthorized))
}

/// Normalizes an optional query/body string by trimming and dropping empty values.
pub(crate) fn clean_opt(value: Option<String>) -> Option<String> {
    value
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Resolves an optional actor override, falling back to `caller.agent_id`.
pub(crate) fn resolve_actor(explicit: Option<String>, caller: &McpCaller) -> ApiResult<String> {
    let actor = clean_opt(explicit).unwrap_or_else(|| caller.agent_id.trim().to_string());
    if actor.is_empty() {
        return Err(ApiError::bad_request("actor identifier must not be empty"));
    }
    Ok(actor)
}
