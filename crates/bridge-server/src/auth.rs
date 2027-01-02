//! Fail-closed bearer authentication, startup security guardrails, and RBAC helpers.

use axum::Json;
use axum::extract::{MatchedPath, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use bridge_core::{
    AgentRole, BridgeError, BridgeResult, BridgeStore, DISPATCHED_SESSION_HEADER, ParticipantKind,
    typed_by_person,
};
use bridge_mcp::{CallScope, McpCaller, MemberScope, apply_dispatched_headers};
use serde::Deserialize;
use serde_json::json;
use tracing::error;

use crate::build_lease::LEASE_TOKEN_PREFIX;
use crate::error::ApiError;
use crate::member_gate::authorize_request;
use crate::state::AppState;
use crate::voice::sessions::CALL_TOKEN_PREFIX;

pub use bridge_core::DEV_NO_AUTH_AGENT_ID;

/// Name of the `HttpOnly` session cookie used by Web clients.
pub const SESSION_COOKIE_NAME: &str = "bridge_session";

const SESSION_COOKIE_MAX_AGE_SECS: u64 = 30 * 24 * 60 * 60;

/// Authentication runtime configuration attached to [`AppState`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AuthConfig {
    /// When `true` (loopback-only), bypasses bearer verification and injects
    /// `McpCaller { agent_id: DEV_NO_AUTH_AGENT_ID, role: AgentRole::Admin }`.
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

/// Extracts the `bridge_session` cookie value across all `Cookie` headers without logging contents.
#[must_use]
pub fn extract_session_cookie_from_headers(headers: &HeaderMap) -> Option<&str> {
    for value in headers.get_all(header::COOKIE) {
        if let Some(tok) = extract_session_cookie(Some(value)) {
            return Some(tok);
        }
    }
    None
}

/// Extracts the `bridge_session` cookie value from a single `Cookie` header without logging its contents.
#[must_use]
pub fn extract_session_cookie(header_value: Option<&HeaderValue>) -> Option<&str> {
    let raw = header_value?.to_str().ok()?;
    for pair in raw.split(';') {
        let Some((name, val)) = pair.split_once('=') else {
            continue;
        };
        if name.trim() == SESSION_COOKIE_NAME {
            let cleaned = val.trim();
            if !cleaned.is_empty() {
                return Some(cleaned);
            }
        }
    }
    None
}

/// Returns `true` when proxy headers indicate the client connected over HTTPS.
#[must_use]
pub fn is_https_request(headers: &HeaderMap) -> bool {
    if let Some(proto) = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        && proto
            .split(',')
            .next()
            .is_some_and(|p| p.trim().eq_ignore_ascii_case("https"))
    {
        return true;
    }
    if let Some(forwarded) = headers.get(header::FORWARDED).and_then(|v| v.to_str().ok())
        && forwarded.to_ascii_lowercase().contains("proto=https")
    {
        return true;
    }
    false
}

/// Formats the `Set-Cookie` header value for the Bridge `HttpOnly` web session.
#[must_use]
pub fn build_session_cookie(token: &str, max_age_secs: u64, secure: bool) -> String {
    let mut cookie = format!(
        "{SESSION_COOKIE_NAME}={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age={max_age_secs}"
    );
    if secure {
        cookie.push_str("; Secure");
    }
    cookie
}

/// Request payload for `POST /api/auth/session`.
#[derive(Deserialize)]
pub struct CreateSessionRequest {
    /// Bearer token (`brg_...`) to verify and store in the `HttpOnly` session cookie.
    #[serde(default)]
    pub token: String,
}

impl std::fmt::Debug for CreateSessionRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreateSessionRequest")
            .field("token", &"[REDACTED]")
            .finish()
    }
}

/// `POST /api/auth/session` — validates a bearer token and sets an `HttpOnly` session cookie.
pub async fn create_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<CreateSessionRequest>,
) -> Response {
    let secure = is_https_request(&headers);
    if state.auth.dev_no_auth {
        return (
            StatusCode::OK,
            Json(json!({
                "authenticated": true,
                "agent_id": DEV_NO_AUTH_AGENT_ID,
                "role": AgentRole::Admin,
                "dev_no_auth": true,
            })),
        )
            .into_response();
    }

    let token = body.token.trim();
    if token.is_empty()
        || token
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace() || b == b';')
    {
        return unauthorized_response("missing or malformed bearer token");
    }

    match state.store.authenticate_token(token).await {
        Ok(Some(record)) => {
            let cookie_str = build_session_cookie(token, SESSION_COOKIE_MAX_AGE_SECS, secure);
            let mut resp = (
                StatusCode::OK,
                Json(json!({
                    "authenticated": true,
                    "agent_id": record.agent_id,
                    "role": record.role,
                    "dev_no_auth": false,
                })),
            )
                .into_response();
            if let Ok(header_val) = HeaderValue::from_str(&cookie_str) {
                resp.headers_mut().insert(header::SET_COOKIE, header_val);
            }
            resp
        }
        Ok(None) => unauthorized_response("invalid or revoked bearer token"),
        Err(err) => {
            error!(error = %err, "session authentication failed due to storage error");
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

/// `DELETE /api/auth/session` — clears the `bridge_session` `HttpOnly` cookie.
pub async fn clear_session(headers: HeaderMap) -> Response {
    let secure = is_https_request(&headers);
    let cookie_str = build_session_cookie("", 0, secure);
    let mut resp = (StatusCode::OK, Json(json!({ "authenticated": false }))).into_response();
    if let Ok(header_val) = HeaderValue::from_str(&cookie_str) {
        resp.headers_mut().insert(header::SET_COOKIE, header_val);
    }
    resp
}

/// Axum middleware enforcing bearer or `HttpOnly` session-cookie authentication across `/api/*` and `/mcp`.
///
/// Never logs raw bearer tokens or cookie values. On success attaches [`McpCaller`] as a request extension.
/// A member's token and any dispatched turn the hub owner didn't start also have to pass
/// [`crate::member_gate`].
pub async fn auth_middleware(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    // Checked first: with `dev_no_auth` every other request is the admin's.
    if let Some(token) = extract_bearer_token(req.headers().get(header::AUTHORIZATION))
        .filter(|token| token.starts_with(CALL_TOKEN_PREFIX))
    {
        let token = token.to_string();
        return run_call_session(&state, &token, req, next).await;
    }
    if let Some(token) = extract_bearer_token(req.headers().get(header::AUTHORIZATION))
        .filter(|token| token.starts_with(LEASE_TOKEN_PREFIX))
    {
        let token = token.to_string();
        return run_lease_session(&state, &token, req, next).await;
    }

    if state.auth.dev_no_auth {
        let mut caller = McpCaller::new(DEV_NO_AUTH_AGENT_ID, AgentRole::Admin);
        apply_dispatched_headers(&mut caller, req.headers());
        if caller.dispatched {
            req = match authorize_request(state.store.as_ref(), &mut caller, req).await {
                Ok(req) => req,
                Err(refused) => return refused,
            };
        }
        return run_as(&state, caller, None, req, next).await;
    }

    let token = extract_bearer_token(req.headers().get(header::AUTHORIZATION))
        .or_else(|| extract_session_cookie_from_headers(req.headers()));
    let Some(token) = token else {
        return unauthorized_response("missing or malformed Authorization: Bearer token");
    };

    match state.store.authenticate_token(token).await {
        Ok(Some(record)) => {
            let token_id = record.id;
            let mut caller = McpCaller::new(record.agent_id, record.role).with_model(record.model);
            apply_dispatched_headers(&mut caller, req.headers());
            if let Some(member_id) = record.member_id {
                let store = state.store.as_ref();
                let scope = match MemberScope::load(store, &member_id).await {
                    Ok(scope) => scope,
                    Err(err) => return ApiError(err).into_response(),
                };
                caller = caller.with_member(scope);
            }
            if caller.member.is_some() || caller.dispatched {
                req = match authorize_request(state.store.as_ref(), &mut caller, req).await {
                    Ok(req) => req,
                    Err(refused) => return refused,
                };
            }
            run_as(&state, caller, Some(&token_id), req, next).await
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

/// Runs a request made with a call credential: MCP only, and only while its agent is in the call,
/// or for the few minutes it has to summarize the call.
async fn run_call_session(state: &AppState, token: &str, mut req: Request, next: Next) -> Response {
    let ended = || unauthorized_response("this call credential no longer works");
    let Some(voice) = &state.voice else {
        return ended();
    };
    let Some(grant) = voice.sessions.grant(token) else {
        return ended();
    };
    let call = match state.store.get_call(&grant.call_id).await {
        Ok(call) => call,
        Err(err) => return ApiError(err).into_response(),
    };
    // Read on every request, so turning actions off takes effect at once.
    let may_act = grant.wrap_up_until.is_none()
        && call
            .as_ref()
            .is_some_and(|call| call.agent_may_act(&grant.agent_id));
    let works = match grant.wrap_up_until {
        Some(until) => std::time::Instant::now() < until,
        None => call.is_some_and(|call| {
            call.is_active() && call.has_present(&grant.agent_id, ParticipantKind::Agent)
        }),
    };
    if !works {
        voice.sessions.discard(token);
        return ended();
    }
    // The REST API has no rules for this credential, so all of it is closed.
    if req.uri().path() != "/mcp" {
        return ApiError(BridgeError::Forbidden).into_response();
    }
    req.extensions_mut().insert(McpCaller::call_session(
        grant.agent_id,
        CallScope {
            call_id: grant.call_id,
            project_slug: grant.project_slug,
            may_act,
        },
    ));
    next.run(req).await
}

/// Returns `true` strictly for the five build-lease pool routes a `blt_` turn token may invoke.
fn is_lease_token_allowed_route(
    method: &Method,
    matched_path: Option<&str>,
    uri_path: &str,
) -> bool {
    if uri_path == "/api/leases/turn-token" {
        return false;
    }
    let Some(path) = matched_path else {
        return false;
    };
    matches!(
        (method, path),
        (&Method::GET, "/api/leases" | "/api/leases/{id}/wait")
            | (
                &Method::POST,
                "/api/leases/acquire" | "/api/leases/{id}/heartbeat"
            )
            | (&Method::DELETE, "/api/leases/{id}")
    )
}

/// Runs a request authenticated with an ephemeral `blt_` turn lease token, rejecting every path
/// outside `/api/leases` pool operations with `401 Unauthorized`.
async fn run_lease_session(
    state: &AppState,
    token: &str,
    mut req: Request,
    next: Next,
) -> Response {
    let matched_path = req
        .extensions()
        .get::<MatchedPath>()
        .map(MatchedPath::as_str);
    if !is_lease_token_allowed_route(req.method(), matched_path, req.uri().path()) {
        return unauthorized_response("build lease token is not permitted on this endpoint");
    }
    let Some(grant) = state.build_leases.verify_turn_token(token) else {
        return unauthorized_response("invalid or expired build lease token");
    };
    let caller = McpCaller::new(grant.agent_id.clone(), AgentRole::Agent);
    req.extensions_mut().insert(caller);
    req.extensions_mut().insert(grant);
    next.run(req).await
}

/// Request extension present only on a write made by a person signed in as themselves (see
/// [`is_person`]). Routes that only a person may use require it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ByPerson;

/// Runs an authenticated request, noting whether a person made it.
async fn run_as(
    state: &AppState,
    caller: McpCaller,
    token_id: Option<&str>,
    mut req: Request,
    next: Next,
) -> Response {
    let writes = !matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    let is_agent_route = req.uri().path().starts_with("/mcp")
        || req.headers().contains_key(DISPATCHED_SESSION_HEADER);
    let by_person = writes
        && !is_agent_route
        && match is_person(state.store.as_ref(), &caller, token_id).await {
            Ok(by_person) => by_person,
            Err(err) => return ApiError(err).into_response(),
        };
    let handle = caller.agent_id.clone();
    req.extensions_mut().insert(caller);
    if by_person {
        req.extensions_mut().insert(ByPerson);
        typed_by_person(handle, next.run(req)).await
    } else {
        next.run(req).await
    }
}

/// Whether `caller` signs in as a person, so what they type is kept as typed.
///
/// A member's own sign-in counts and the tokens they made for their agents don't. The hub owner
/// has no such record: an admin token counts unless its handle is registered as an agent or the
/// token is bound to a model.
async fn is_person(
    store: &dyn BridgeStore,
    caller: &McpCaller,
    token_id: Option<&str>,
) -> BridgeResult<bool> {
    if let Some(member) = caller.member.as_deref() {
        let sign_in = store.member_sign_in_token_id(&member.member_id).await?;
        return Ok(token_id.is_some() && sign_in.as_deref() == token_id);
    }
    if caller.role != AgentRole::Admin || caller.model.is_some() {
        return Ok(false);
    }
    let agents = store.list_agents().await?;
    Ok(!agents
        .iter()
        .any(|agent| agent.agent_id.eq_ignore_ascii_case(&caller.agent_id)))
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
    use axum::http::{HeaderMap, HeaderValue, header};

    use super::{
        build_session_cookie, extract_bearer_token, extract_session_cookie,
        extract_session_cookie_from_headers, is_https_request, is_loopback_host,
        validate_startup_security,
    };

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

    #[test]
    fn session_cookie_extraction_and_formatting_enforce_security_flags() {
        let header = HeaderValue::from_static("theme=dark; bridge_session=brg_tok123; other=1");
        assert_eq!(extract_session_cookie(Some(&header)), Some("brg_tok123"));

        let missing = HeaderValue::from_static("theme=dark; foo=bar");
        assert_eq!(extract_session_cookie(Some(&missing)), None);

        let empty = HeaderValue::from_static("bridge_session=   ");
        assert_eq!(extract_session_cookie(Some(&empty)), None);

        let plain_cookie = build_session_cookie("brg_tok123", 3600, false);
        assert!(plain_cookie.contains("bridge_session=brg_tok123"));
        assert!(plain_cookie.contains("HttpOnly"));
        assert!(plain_cookie.contains("SameSite=Lax"));
        assert!(plain_cookie.contains("Path=/"));
        assert!(!plain_cookie.contains("Secure"));

        let tls_cookie = build_session_cookie("brg_tok123", 3600, true);
        assert!(tls_cookie.contains("; Secure"));

        let mut headers = HeaderMap::new();
        assert!(!is_https_request(&headers));
        headers.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        assert!(is_https_request(&headers));

        // Multiple HTTP/2 Cookie headers must all be searched.
        headers.append(header::COOKIE, HeaderValue::from_static("theme=dark"));
        headers.append(
            header::COOKIE,
            HeaderValue::from_static("other=1; bridge_session=brg_multi_h2"),
        );
        assert_eq!(
            extract_session_cookie_from_headers(&headers),
            Some("brg_multi_h2")
        );
    }
}
