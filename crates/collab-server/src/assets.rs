//! Public unauthenticated endpoints: health check and embedded Web UI assets.

use axum::Json;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

const INDEX_HTML: &str = include_str!("../../../web/index.html");
const STYLES_CSS: &str = include_str!("../../../web/styles.css");
const APP_JS: &str = include_str!("../../../web/app.js");

/// `GET /health` — unauthenticated liveness probe.
pub async fn health() -> Json<Value> {
    Json(json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

/// `GET /` — serves the embedded single-page Collab Web UI HTML.
pub async fn index_html() -> Response {
    asset_response(INDEX_HTML, "text/html; charset=utf-8")
}

/// `GET /assets/styles.css` — serves the embedded Web UI stylesheet.
pub async fn styles_css() -> Response {
    asset_response(STYLES_CSS, "text/css; charset=utf-8")
}

/// `GET /assets/app.js` — serves the embedded ES2022 Web UI module.
pub async fn app_js() -> Response {
    asset_response(APP_JS, "application/javascript; charset=utf-8")
}

fn asset_response(body: &'static str, content_type: &'static str) -> Response {
    let mut resp = (StatusCode::OK, body).into_response();
    let headers = resp.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    resp
}
