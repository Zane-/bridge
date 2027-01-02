//! Top-level Axum router combining public assets, authenticated REST/SSE API, and MCP host.

use axum::Router;
use axum::http::{HeaderName, Method, header};
use axum::middleware;
use axum::routing::{get, post};
use tower_http::cors::{Any, CorsLayer};
use tower_http::trace::TraceLayer;

use crate::auth::{auth_middleware, clear_session, create_session};
use crate::routes::api_router;
use crate::state::AppState;
use crate::{assets, join, voice};

/// Constructs the full Bridge HTTP/SSE/MCP Axum router.
///
/// Public unauthenticated routes are strictly limited to:
/// - `GET /health`
/// - `POST /api/auth/session` and `DELETE /api/auth/session` (web `HttpOnly` session login/logout)
/// - `POST /api/invites/preview` and `POST /api/invites/redeem` (the invite code is the credential)
/// - Embedded UI static assets and SPA fallback
///
/// The voice worker's routes under `/api/voice/worker/` take its own secret (`voice/worker.rs`).
///
/// Every other `/api/*` endpoint and `/mcp` (`POST`, `GET`, `DELETE`) is wrapped by
/// [`auth_middleware`].
pub fn build_router(state: AppState) -> Router {
    let public_routes = Router::new()
        .route("/health", get(assets::health))
        .route(
            "/api/auth/session",
            post(create_session).delete(clear_session),
        )
        .route("/api/invites/preview", post(join::preview_invite))
        .route("/api/invites/redeem", post(join::redeem_invite))
        .route("/", get(assets::index_html))
        .with_state(state.clone());

    let mcp_routes = bridge_mcp::mcp_router(state.mcp_state());
    let rest_routes = api_router().with_state(state.clone());

    let protected_routes = rest_routes
        .merge(mcp_routes)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ));

    // The voice worker signs in with its own secret, which is not a hub token.
    let worker_routes = voice::worker::router(state);

    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([
            header::AUTHORIZATION,
            header::CONTENT_TYPE,
            header::ACCEPT,
            HeaderName::from_static("mcp-session-id"),
        ])
        .expose_headers([HeaderName::from_static("mcp-session-id")]);

    public_routes
        .merge(protected_routes)
        .merge(worker_routes)
        .fallback(assets::serve_spa)
        .layer(cors)
        .layer(TraceLayer::new_for_http())
}
