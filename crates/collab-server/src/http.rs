//! Top-level Axum router combining public assets, authenticated REST/SSE API, and MCP host.

use axum::Router;
use axum::http::{HeaderName, Method, header};
use axum::middleware;
use axum::routing::get;
use tower_http::cors::{Any, CorsLayer};
use tower_http::trace::TraceLayer;

use crate::assets;
use crate::auth::auth_middleware;
use crate::routes::api_router;
use crate::state::AppState;

/// Constructs the full Collab HTTP/SSE/MCP Axum router.
///
/// Public unauthenticated routes are strictly limited to:
/// - `GET /health`
/// - `GET /`
/// - `GET /assets/styles.css`
/// - `GET /assets/app.js`
///
/// Every `/api/*` endpoint and `/mcp` (`POST`, `GET`, `DELETE`) is wrapped by
/// [`auth_middleware`].
pub fn build_router(state: AppState) -> Router {
    let public_routes = Router::new()
        .route("/health", get(assets::health))
        .route("/", get(assets::index_html))
        .route("/assets/styles.css", get(assets::styles_css))
        .route("/assets/app.js", get(assets::app_js));

    let mcp_routes = collab_mcp::mcp_router(state.mcp_state());
    let rest_routes = api_router().with_state(state.clone());

    let protected_routes = rest_routes
        .merge(mcp_routes)
        .layer(middleware::from_fn_with_state(state, auth_middleware));

    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods([
            Method::GET,
            Method::POST,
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
        .layer(cors)
        .layer(TraceLayer::new_for_http())
}
