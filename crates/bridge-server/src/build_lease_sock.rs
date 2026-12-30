//! Local Unix-domain socket RPC server for Hub build leases.
//!
//! Lets sandboxed agent turns (whose terminal sandbox blocks TCP networking) acquire, wait on,
//! heartbeat, and release build leases using their scoped `blt_...` token with the exact same
//! authentication, project/holder/priority pinning, and lease-ownership checks as HTTP `/api/leases/*`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bridge_core::{AcquireBuildLeaseRequest, BridgeStore};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::watch;
#[cfg(unix)]
use tracing::{debug, info, warn};

use crate::build_lease::{BuildLeaseService, LEASE_TOKEN_PREFIX, TurnLeaseToken, WaitLeaseOutcome};
use crate::state::{DispatchBaseline, resolve_effective_build_priority};

/// Maximum bytes accepted for one newline-delimited JSON RPC request over `lease.sock`.
pub const MAX_LEASE_SOCK_REQUEST_BYTES: usize = 64 * 1024;

const DEFAULT_WAIT_TIMEOUT_SECS: u64 = 25;
const MIN_WAIT_TIMEOUT_SECS: u64 = 1;
const MAX_WAIT_TIMEOUT_SECS: u64 = 30;

/// Newline-delimited JSON RPC request sent by `bridge lease` over `lease.sock`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeaseSockRequest {
    /// Bearer token (`blt_...` scoped turn token or owner/agent `brg_...` token).
    #[serde(default)]
    pub token: String,
    /// Operation name: `"status"`, `"acquire"`, `"wait"`, `"heartbeat"`, or `"release"`.
    pub op: String,
    /// Target lease ID for `"wait"`, `"heartbeat"`, or `"release"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_id: Option<String>,
    /// Poll timeout in seconds for `"wait"` (clamped to `1..=30`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    /// Optional TTL extension in seconds for `"heartbeat"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u64>,
    /// Acquire payload for `"acquire"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<AcquireBuildLeaseRequest>,
}

/// Newline-delimited JSON RPC response returned over `lease.sock`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeaseSockResponse {
    /// HTTP-equivalent status code (`200`, `400`, `401`, `403`, `404`, `410`).
    pub status: u16,
    /// JSON response payload matching the HTTP `/api/leases/*` body shape.
    pub body: Value,
}

impl LeaseSockResponse {
    fn ok(body: Value) -> Self {
        Self { status: 200, body }
    }

    fn err(status: u16, code: &str, message: impl Into<String>) -> Self {
        Self {
            status,
            body: json!({ "error": message.into(), "code": code }),
        }
    }
}

/// Shared context used by the local Unix-domain socket lease server.
#[derive(Clone)]
pub struct LeaseSocketContext {
    /// Build-lease service instance shared with the HTTP router and verification runner.
    pub build_leases: Arc<BuildLeaseService>,
    /// Persistent store used for project `build_priority` resolution and optional `brg_` token auth.
    pub store: Arc<dyn BridgeStore>,
    /// Local `dispatch.toml` baseline used as fallback for `build_priority`.
    pub dispatch_baseline: DispatchBaseline,
}

/// Resolves the Hub's default local build-lease Unix socket path beside `db_path`.
#[must_use]
pub fn default_lease_socket_path(db_path: &Path) -> PathBuf {
    let parent = db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(std::env::temp_dir, Path::to_path_buf);
    parent.join("lease.sock")
}

/// Binds and spawns the local Unix-domain socket build-lease RPC listener on Unix hosts.
///
/// Removes any stale socket at `socket_path`, binds with `0600` permissions, serves requests
/// until `shutdown_rx` signals `true`, and unlinks `socket_path` on exit.
///
/// # Errors
/// Returns an I/O error if the socket parent cannot be created, bound, or chmodded `0600`.
#[cfg(unix)]
pub fn spawn_lease_socket_server(
    socket_path: PathBuf,
    ctx: LeaseSocketContext,
    mut shutdown_rx: watch::Receiver<bool>,
) -> std::io::Result<tokio::task::JoinHandle<()>> {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};

    if let Some(parent) = socket_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    if std::fs::symlink_metadata(&socket_path).is_ok_and(|meta| meta.file_type().is_socket()) {
        let _ = std::fs::remove_file(&socket_path);
    }
    let listener = tokio::net::UnixListener::bind(&socket_path)?;
    std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))?;
    info!(path = %socket_path.display(), "build-lease Unix socket listening");

    Ok(tokio::spawn(async move {
        loop {
            if *shutdown_rx.borrow() {
                break;
            }
            tokio::select! {
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
                accepted = listener.accept() => {
                    match accepted {
                        Ok((stream, _addr)) => {
                            let conn_ctx = ctx.clone();
                            let conn_shutdown = shutdown_rx.clone();
                            tokio::spawn(async move {
                                handle_unix_connection(stream, conn_ctx, conn_shutdown).await;
                            });
                        }
                        Err(err) => {
                            warn!(error = %err, "build-lease Unix socket accept failed");
                        }
                    }
                }
            }
        }
        let _ = std::fs::remove_file(&socket_path);
        debug!(path = %socket_path.display(), "build-lease Unix socket closed and removed");
    }))
}

#[cfg(unix)]
async fn handle_unix_connection(
    stream: tokio::net::UnixStream,
    ctx: LeaseSocketContext,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let (mut reader, mut writer) = stream.into_split();
    let mut buf = Vec::with_capacity(512);
    let mut byte = [0_u8; 1];
    loop {
        if buf.len() >= MAX_LEASE_SOCK_REQUEST_BYTES {
            let resp = LeaseSockResponse::err(400, "invalid_input", "request exceeds size limit");
            write_response_line(&mut writer, &resp).await;
            return;
        }
        match reader.read(&mut byte).await {
            Ok(0) => break,
            Ok(_) => {
                if byte[0] == b'\n' {
                    break;
                }
                buf.push(byte[0]);
            }
            Err(_) => return,
        }
    }
    if buf.is_empty() {
        return;
    }

    let req: LeaseSockRequest = match serde_json::from_slice(&buf) {
        Ok(parsed) => parsed,
        Err(err) => {
            let resp = LeaseSockResponse::err(400, "invalid_input", format!("invalid JSON: {err}"));
            write_response_line(&mut writer, &resp).await;
            return;
        }
    };

    let resp = tokio::select! {
        res = dispatch_socket_request(&ctx, req) => res,
        _ = shutdown_rx.changed() => {
            LeaseSockResponse::err(503, "shutting_down", "hub is shutting down")
        }
    };
    write_response_line(&mut writer, &resp).await;
    let _ = writer.shutdown().await;
}

#[cfg(unix)]
async fn write_response_line(
    writer: &mut tokio::net::unix::OwnedWriteHalf,
    resp: &LeaseSockResponse,
) {
    use tokio::io::AsyncWriteExt;

    if let Ok(mut line) = serde_json::to_string(resp) {
        line.push('\n');
        let _ = writer.write_all(line.as_bytes()).await;
    }
}

enum SocketAuth {
    Turn(TurnLeaseToken),
    HubAgent { agent_id: String, can_write: bool },
}

async fn authenticate_socket(ctx: &LeaseSocketContext, raw_token: &str) -> Option<SocketAuth> {
    let token = raw_token.trim();
    if token.is_empty() {
        return None;
    }
    if token.starts_with(LEASE_TOKEN_PREFIX) {
        return ctx
            .build_leases
            .verify_turn_token(token)
            .map(SocketAuth::Turn);
    }
    let record = ctx.store.authenticate_token(token).await.ok()??;
    if record.member_id.is_some() {
        return None;
    }
    Some(SocketAuth::HubAgent {
        agent_id: record.agent_id,
        can_write: record.role.can_write(),
    })
}

fn check_socket_ownership(
    build_leases: &BuildLeaseService,
    auth: &SocketAuth,
    lease_id: &str,
) -> Option<LeaseSockResponse> {
    let SocketAuth::Turn(grant) = auth else {
        return None;
    };
    if !build_leases.check_turn_token_lease_ownership(grant, lease_id) {
        return Some(LeaseSockResponse::err(
            403,
            "forbidden",
            "build lease belongs to another project or holder",
        ));
    }
    None
}

async fn dispatch_socket_request(
    ctx: &LeaseSocketContext,
    req: LeaseSockRequest,
) -> LeaseSockResponse {
    let Some(auth) = authenticate_socket(ctx, &req.token).await else {
        return LeaseSockResponse::err(401, "unauthorized", "invalid or expired build lease token");
    };
    match req.op.trim() {
        "status" => match serde_json::to_value(ctx.build_leases.snapshot()) {
            Ok(val) => LeaseSockResponse::ok(val),
            Err(err) => LeaseSockResponse::err(500, "internal", err.to_string()),
        },
        "acquire" => handle_socket_acquire(ctx, &auth, req.request).await,
        "wait" => handle_socket_wait(ctx, &auth, req.lease_id.as_deref(), req.timeout_secs).await,
        "heartbeat" => handle_socket_heartbeat(ctx, &auth, req.lease_id.as_deref(), req.ttl_secs),
        "release" => handle_socket_release(ctx, &auth, req.lease_id.as_deref()),
        other => {
            LeaseSockResponse::err(400, "invalid_input", format!("unknown lease op '{other}'"))
        }
    }
}

async fn handle_socket_acquire(
    ctx: &LeaseSocketContext,
    auth: &SocketAuth,
    request: Option<AcquireBuildLeaseRequest>,
) -> LeaseSockResponse {
    let Some(mut acquire) = request else {
        return LeaseSockResponse::err(400, "invalid_input", "missing acquire request payload");
    };
    match auth {
        SocketAuth::Turn(grant) => {
            acquire.project_slug.clone_from(&grant.project_slug);
            acquire.holder.clone_from(&grant.agent_id);
            acquire.priority = None;
        }
        SocketAuth::HubAgent {
            agent_id,
            can_write,
        } => {
            if !*can_write {
                return LeaseSockResponse::err(403, "forbidden", "write access required");
            }
            if acquire.project_slug.trim().is_empty() {
                acquire.project_slug = "external".to_string();
            }
            if acquire.holder.trim().is_empty() {
                acquire.holder.clone_from(agent_id);
            }
        }
    }
    if acquire.label.trim().is_empty() {
        acquire.label = "build".to_string();
    }
    if acquire.priority.is_none() {
        let resolved = resolve_effective_build_priority(
            ctx.store.as_ref(),
            &ctx.dispatch_baseline,
            &acquire.project_slug,
        )
        .await;
        acquire.priority = Some(resolved);
    }
    let resp = ctx.build_leases.request(acquire);
    match serde_json::to_value(resp) {
        Ok(val) => LeaseSockResponse::ok(val),
        Err(err) => LeaseSockResponse::err(500, "internal", err.to_string()),
    }
}

async fn handle_socket_wait(
    ctx: &LeaseSocketContext,
    auth: &SocketAuth,
    lease_id: Option<&str>,
    timeout_secs: Option<u64>,
) -> LeaseSockResponse {
    let Some(id) = lease_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return LeaseSockResponse::err(400, "invalid_input", "missing lease_id");
    };
    if let Some(denied) = check_socket_ownership(&ctx.build_leases, auth, id) {
        return denied;
    }
    let clamped = timeout_secs
        .unwrap_or(DEFAULT_WAIT_TIMEOUT_SECS)
        .clamp(MIN_WAIT_TIMEOUT_SECS, MAX_WAIT_TIMEOUT_SECS);
    match ctx
        .build_leases
        .wait_for_lease(id, Duration::from_secs(clamped))
        .await
    {
        WaitLeaseOutcome::State(resp) => match serde_json::to_value(resp) {
            Ok(val) => LeaseSockResponse::ok(val),
            Err(err) => LeaseSockResponse::err(500, "internal", err.to_string()),
        },
        WaitLeaseOutcome::Cancelled => {
            LeaseSockResponse::err(410, "gone", "build lease was cancelled")
        }
        WaitLeaseOutcome::NotFound => {
            LeaseSockResponse::err(404, "not_found", format!("build lease '{id}' not found"))
        }
    }
}

fn handle_socket_heartbeat(
    ctx: &LeaseSocketContext,
    auth: &SocketAuth,
    lease_id: Option<&str>,
    ttl_secs: Option<u64>,
) -> LeaseSockResponse {
    if matches!(
        auth,
        SocketAuth::HubAgent {
            can_write: false,
            ..
        }
    ) {
        return LeaseSockResponse::err(403, "forbidden", "write access required");
    }
    let Some(id) = lease_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return LeaseSockResponse::err(400, "invalid_input", "missing lease_id");
    };
    if let Some(denied) = check_socket_ownership(&ctx.build_leases, auth, id) {
        return denied;
    }
    match ctx.build_leases.heartbeat(id, ttl_secs) {
        Some(lease) => LeaseSockResponse::ok(json!({ "lease": lease })),
        None => LeaseSockResponse::err(
            404,
            "not_found",
            format!("active build lease '{id}' not found"),
        ),
    }
}

fn handle_socket_release(
    ctx: &LeaseSocketContext,
    auth: &SocketAuth,
    lease_id: Option<&str>,
) -> LeaseSockResponse {
    if matches!(
        auth,
        SocketAuth::HubAgent {
            can_write: false,
            ..
        }
    ) {
        return LeaseSockResponse::err(403, "forbidden", "write access required");
    }
    let Some(id) = lease_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return LeaseSockResponse::err(400, "invalid_input", "missing lease_id");
    };
    if let Some(denied) = check_socket_ownership(&ctx.build_leases, auth, id) {
        return denied;
    }
    let (released, snapshot) = ctx.build_leases.release(id);
    LeaseSockResponse::ok(json!({ "released": released, "snapshot": snapshot }))
}
