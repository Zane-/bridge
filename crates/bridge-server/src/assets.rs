//! Public unauthenticated endpoints: health check and embedded Expo Universal Web UI assets.

use axum::Json;
use axum::http::{HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use include_dir::{Dir, include_dir};
use serde_json::{Value, json};

// `build.rs` picks `app/dist`, or `web-placeholder` when a debug build has no web app.
static APP_DIST: Dir<'_> = include_dir!("$BRIDGE_WEB_DIR");

const CACHE_NO_CACHE: &str = "no-cache";
const CACHE_IMMUTABLE: &str = "public, max-age=31536000, immutable";

/// `GET /health` — unauthenticated liveness probe.
pub async fn health() -> Json<Value> {
    Json(json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

/// `GET /` — serves the embedded Expo Universal Web UI `index.html`.
pub async fn index_html() -> Response {
    serve_index()
}

/// Fallback handler serving embedded Expo static files and client-side SPA routes.
///
/// - Rejects path traversal attempts (raw or percent-encoded `.` / `..` / `\`).
/// - Returns `404` JSON for any unknown `/api/*` or `/mcp/*` route regardless of HTTP method.
/// - Returns `405 Method Not Allowed` for non-`GET`/`HEAD` requests to non-API paths.
/// - Serves exact files from `app/dist/` with accurate `Content-Type` and `nosniff`.
/// - Applies long-lived `immutable` caching to hashed `/_expo/static/*` bundles.
/// - Serves `index.html` (`200 OK`) for client-side Expo Router paths (`/chat`, `/reviews`, etc.).
pub async fn serve_spa(method: Method, uri: Uri) -> Response {
    let raw_path = uri.path();
    let rel_path = raw_path.trim_start_matches('/');

    if has_unsafe_path_syntax(raw_path) {
        let mut resp = (StatusCode::BAD_REQUEST, "Invalid path").into_response();
        resp.headers_mut().insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        return resp;
    }

    if is_reserved_api_path(rel_path) {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({
                "error": "route not found",
                "code": "not_found",
            })),
        )
            .into_response();
    }

    if !matches!(method, Method::GET | Method::HEAD) {
        let mut resp = (StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed").into_response();
        let headers = resp.headers_mut();
        headers.insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        return resp;
    }

    if rel_path.is_empty() {
        return serve_index();
    }

    if let Some(file) = APP_DIST.get_file(rel_path) {
        let content_type = content_type_for_path(rel_path);
        let cache_control = if rel_path.starts_with("_expo/static/") {
            CACHE_IMMUTABLE
        } else {
            CACHE_NO_CACHE
        };
        return bytes_response(file.contents(), content_type, cache_control);
    }

    if looks_like_static_asset(rel_path) {
        return not_found_asset_response();
    }

    serve_index()
}

fn has_unsafe_path_syntax(raw_path: &str) -> bool {
    if raw_path.contains('\0') || raw_path.contains('\\') {
        return true;
    }
    let lower = raw_path.to_ascii_lowercase();
    if lower.contains("%2e")
        || lower.contains("%5c")
        || lower.contains("%2f")
        || lower.contains("%00")
    {
        return true;
    }
    raw_path
        .trim_start_matches('/')
        .split('/')
        .any(|seg| seg == ".." || seg == ".")
}

fn serve_index() -> Response {
    APP_DIST.get_file("index.html").map_or_else(
        || {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Embedded web app index.html is missing",
            )
                .into_response()
        },
        |file| bytes_response(file.contents(), "text/html; charset=utf-8", CACHE_NO_CACHE),
    )
}

fn is_reserved_api_path(rel_path: &str) -> bool {
    rel_path == "api"
        || rel_path.starts_with("api/")
        || rel_path == "mcp"
        || rel_path.starts_with("mcp/")
}

fn looks_like_static_asset(rel_path: &str) -> bool {
    if rel_path.starts_with("_expo/") || rel_path.starts_with("assets/") {
        return true;
    }
    let last_segment = rel_path.rsplit('/').next().unwrap_or(rel_path);
    matches!(
        last_segment.rsplit_once('.').map(|(_, ext)| ext),
        Some(
            "js" | "mjs"
                | "css"
                | "map"
                | "json"
                | "png"
                | "jpg"
                | "jpeg"
                | "webp"
                | "svg"
                | "ico"
                | "ttf"
                | "woff"
                | "woff2"
                | "wasm"
        )
    )
}

fn content_type_for_path(rel_path: &str) -> &'static str {
    if rel_path == "manifest.json" || rel_path.ends_with("/manifest.json") {
        return "application/manifest+json; charset=utf-8";
    }
    match rel_path.rsplit_once('.').map(|(_, ext)| ext) {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json" | "map") => "application/json; charset=utf-8",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("ico") => "image/x-icon",
        Some("ttf") => "font/ttf",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    }
}

fn bytes_response(
    body: &'static [u8],
    content_type: &'static str,
    cache_control: &'static str,
) -> Response {
    let mut resp = (StatusCode::OK, body).into_response();
    let headers = resp.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control),
    );
    resp
}

fn not_found_asset_response() -> Response {
    let mut resp = (StatusCode::NOT_FOUND, "Not Found").into_response();
    resp.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    resp
}

#[cfg(test)]
mod tests {
    use super::{
        content_type_for_path, has_unsafe_path_syntax, is_reserved_api_path,
        looks_like_static_asset,
    };

    #[test]
    fn content_types_and_static_asset_classification_are_accurate() {
        assert_eq!(
            content_type_for_path("index.html"),
            "text/html; charset=utf-8"
        );
        assert_eq!(
            content_type_for_path("manifest.json"),
            "application/manifest+json; charset=utf-8"
        );
        assert_eq!(
            content_type_for_path("_expo/static/js/web/entry-abc.js"),
            "application/javascript; charset=utf-8"
        );
        assert_eq!(
            content_type_for_path("_expo/static/css/main.css"),
            "text/css; charset=utf-8"
        );
        assert_eq!(content_type_for_path("apple-touch-icon.png"), "image/png");
        assert_eq!(content_type_for_path("font.woff2"), "font/woff2");

        assert!(looks_like_static_asset("_expo/static/js/missing.js"));
        assert!(looks_like_static_asset("assets/foo.png"));
        assert!(looks_like_static_asset("missing.css"));
        assert!(!looks_like_static_asset("reviews"));
        assert!(!looks_like_static_asset("thread/thr-123"));
        assert!(!looks_like_static_asset("item/abc-def"));

        assert!(is_reserved_api_path("api"));
        assert!(is_reserved_api_path("api/unknown"));
        assert!(is_reserved_api_path("mcp"));
        assert!(is_reserved_api_path("mcp/extra"));
        assert!(!is_reserved_api_path("reviews"));

        assert!(has_unsafe_path_syntax("/%2e%2e/etc/passwd"));
        assert!(has_unsafe_path_syntax("/%2E%2E/secret"));
        assert!(has_unsafe_path_syntax("/foo\\bar"));
        assert!(has_unsafe_path_syntax("/../etc/passwd"));
        assert!(!has_unsafe_path_syntax("/thread/thr-123"));
    }
}
