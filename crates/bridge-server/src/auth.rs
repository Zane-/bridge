//! Fail-closed bearer authentication, startup security guardrails, and RBAC helpers.

use axum::Json;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use bridge_core::{AgentRole, BridgeError, BridgeResult};
use bridge_mcp::McpCaller;
use serde_json::json;
use tracing::error;

use crate::error::ApiError;
use crate::state::AppState;

/// Default operator handle injected when `--dev-no-auth` is enabled on loopback.
pub const DEV_NO_AUTH_AGENT_ID: &str = "zane";

/// Authentication runtime configuration attached to [`AppState`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AuthConfig {
    /// When `true` (loopback-only), bypasses bearer verification and injects
    /// `McpCaller { agent_id: "zane", role: AgentRole::Admin }`.
    pub dev_no_auth: bool,
}

impl AuthConfig {
    /// Fail-closed bearer authentication configuration (default).
    #[must_use]
    pub const fn fail_closed() -> Self {
        Self { dev_no_auth: false }
    }

    /// Loopback-only development configuration without bearer enforcement.
    #[must_use]
    pub const fn dev_no_auth() -> Self {
        Self { dev_no_auth: true }
    }

    /// Returns `true` when requests must present a valid bearer token.
    #[must_use]
    pub const fn is_auth_required(self) -> bool {
        !self.dev_no_auth
    }
}

/// Returns `true` when `host` resolves strictly to a loopback host literal.
#[must_use]
pub fn is_loopback_host(host: &str) -> bool {
    let trimmed = host.trim().trim_matches(['[', ']']);
    if trimmed.eq_ignore_ascii_case("localhost") {
        return true;
    }
    trimmed
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

/// Enforces fail-closed startup security invariants before binding a TCP socket.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if:
/// - `host` is empty,
/// - `host` is non-loopback without `allow_remote`, or
/// - `dev_no_auth` is requested alongside `allow_remote` or a non-loopback `host`.
pub fn validate_startup_security(
    host: &str,
    allow_remote: bool,
    dev_no_auth: bool,
) -> BridgeResult<()> {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return Err(BridgeError::InvalidInput(
            "host must not be empty".to_string(),
        ));
    }

    let loopback = is_loopback_host(trimmed);
    if dev_no_auth && (allow_remote || !loopback) {
        return Err(BridgeError::InvalidInput(format!(
            "refusing to start: --dev-no-auth is strictly forbidden with --allow-remote or non-loopback host '{trimmed}'"
        )));
    }

    if !loopback && !allow_remote {
        return Err(BridgeError::InvalidInput(format!(
            "refusing to bind non-loopback host '{trimmed}' without --allow-remote"
        )));
    }

    Ok(())
}

/// Extracts a bearer token from the `Authorization` header without logging its contents.
#[must_use]
pub fn extract_bearer_token(header_value: Option<&HeaderValue>) -> Option<&str> {
    let raw = header_value?.to_str().ok()?.trim();
    let (scheme, token) = raw.split_once(char::is_whitespace)?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let cleaned = token.trim();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

/// Axum middleware enforcing bearer authentication across `/api/*` and `/mcp`.
///
/// Never logs raw bearer tokens. On success attaches [`McpCaller`] as a request extension.
pub async fn auth_middleware(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    if state.auth.dev_no_auth {
        req.extensions_mut()
            .insert(McpCaller::new(DEV_NO_AUTH_AGENT_ID, AgentRole::Admin));
        return next.run(req).await;
    }

    let Some(token) = extract_bearer_token(req.headers().get(header::AUTHORIZATION)) else {
        return unauthorized_response("missing or malformed Authorization: Bearer token");
    };

    match state.store.authenticate_token(token).await {
        Ok(Some(record)) => {
            req.extensions_mut()
                .insert(McpCaller::new(record.agent_id, record.role));
            next.run(req).await
        }
        Ok(None) => unauthorized_response("invalid or revoked bearer token"),
        Err(err) => {
            error!(error = %err, "token authentication failed due to storage error");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "error": "authentication backend error",
                    "code": "storage_error",
                })),
            )
                .into_response()
        }
    }
}

/// Enforces write privileges (`Admin` or `Agent`) on mutating REST endpoints.
///
/// # Errors
/// Returns [`ApiError`] wrapping [`BridgeError::Forbidden`] (`403`) for `ReadOnly` callers.
pub fn require_write(caller: &McpCaller) -> Result<(), ApiError> {
    if caller.role.can_write() {
        Ok(())
    } else {
        Err(ApiError(BridgeError::Forbidden))
    }
}

/// Enforces administrative privileges (`Admin`) on sensitive endpoints (e.g. token management).
///
/// # Errors
/// Returns [`ApiError`] wrapping [`BridgeError::Forbidden`] (`403`) for non-admin callers.
pub fn require_admin(caller: &McpCaller) -> Result<(), ApiError> {
    if caller.role.is_admin() {
        Ok(())
    } else {
        Err(ApiError(BridgeError::Forbidden))
    }
}

fn unauthorized_response(message: &str) -> Response {
    let mut resp = (
        StatusCode::UNAUTHORIZED,
        Json(json!({
            "error": message,
            "code": "unauthorized",
        })),
    )
        .into_response();
    resp.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static("Bearer realm=\"bridge\""),
    );
    resp
}

#[cfg(test)]
mod tests {
    use axum::http::HeaderValue;

    use super::{extract_bearer_token, is_loopback_host, validate_startup_security};

    #[test]
    fn loopback_host_detection_covers_ipv4_ipv6_and_localhost() {
        assert!(is_loopback_host("127.0.0.1"));
        assert!(is_loopback_host("127.0.0.42"));
        assert!(is_loopback_host("localhost"));
        assert!(is_loopback_host("LOCALHOST"));
        assert!(is_loopback_host("::1"));
        assert!(is_loopback_host("[::1]"));
        assert!(!is_loopback_host("0.0.0.0"));
        assert!(!is_loopback_host("192.168.1.10"));
        assert!(!is_loopback_host("example.com"));
    }

    #[test]
    fn startup_security_rejects_unsafe_combinations() {
        assert!(validate_startup_security("127.0.0.1", false, false).is_ok());
        assert!(validate_startup_security("127.0.0.1", false, true).is_ok());
        assert!(validate_startup_security("0.0.0.0", true, false).is_ok());

        // Non-loopback without allow_remote
        assert!(validate_startup_security("0.0.0.0", false, false).is_err());
        // dev_no_auth with allow_remote
        assert!(validate_startup_security("127.0.0.1", true, true).is_err());
        // dev_no_auth with non-loopback host
        assert!(validate_startup_security("0.0.0.0", false, true).is_err());
        assert!(validate_startup_security("0.0.0.0", true, true).is_err());
        // Blank host
        assert!(validate_startup_security("   ", false, false).is_err());
    }

    #[test]
    fn bearer_token_extraction_parses_case_insensitively() {
        let valid = HeaderValue::from_static("Bearer brg_abc123");
        assert_eq!(extract_bearer_token(Some(&valid)), Some("brg_abc123"));

        let lower = HeaderValue::from_static("bearer   brg_xyz  ");
        assert_eq!(extract_bearer_token(Some(&lower)), Some("brg_xyz"));

        let empty = HeaderValue::from_static("Bearer   ");
        assert_eq!(extract_bearer_token(Some(&empty)), None);

        let wrong_scheme = HeaderValue::from_static("Basic dXNlcjpwYXNz");
        assert_eq!(extract_bearer_token(Some(&wrong_scheme)), None);
    }
}
