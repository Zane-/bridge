//! `bridge lease` CLI subcommands (`status` and `run`) for Hub build-lease coordination.

use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use bridge_core::{
    AcquireBuildLeaseRequest, AcquireBuildLeaseResponse, BuildLeaseAcquireStatus,
    BuildLeaseSnapshot, BuildLeaseWaitReason, BuildPriority,
};
use reqwest::Client;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::time::MissedTickBehavior;

use crate::build_lease_sock::{LeaseSockRequest, LeaseSockResponse};
use crate::cli::{
    CLI_DEFAULT_HUB_URL, ENV_BRIDGE_HUB_URL, ENV_BRIDGE_PROJECT, ENV_BRIDGE_TOKEN, LeaseCmd,
    LeaseRunArgs, LeaseStatusArgs, non_empty_env,
};

/// Environment variable overriding the Hub base URL for `bridge lease`.
pub const ENV_BRIDGE_LEASE_URL: &str = "BRIDGE_LEASE_URL";
/// Environment variable pointing to the Hub's local Unix-domain build-lease socket.
pub const ENV_BRIDGE_LEASE_SOCK: &str = "BRIDGE_LEASE_SOCK";
/// Environment variable holding the scoped `blt_...` token for `bridge lease`.
pub const ENV_BRIDGE_LEASE_TOKEN: &str = "BRIDGE_LEASE_TOKEN";
/// Environment variable holding the default project slug for `bridge lease run`.
pub const ENV_BRIDGE_LEASE_PROJECT: &str = "BRIDGE_LEASE_PROJECT";
/// Environment variable holding the default holder/agent name for `bridge lease run`.
pub const ENV_BRIDGE_LEASE_AGENT: &str = "BRIDGE_LEASE_AGENT";
/// Environment variable disabling `/usr/bin/nice` wrapping when set to `1`/`true`/`yes`.
pub const ENV_BRIDGE_LEASE_SKIP_NICE: &str = "BRIDGE_LEASE_SKIP_NICE";

const API_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const API_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const WAIT_REQUEST_TIMEOUT: Duration = Duration::from_secs(35);
const WAIT_POLL_SECS: u64 = 25;
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(20);
const MAX_SOCK_RESPONSE_BYTES: usize = 256 * 1024;

/// Dispatches `bridge lease <status|run>`.
///
/// # Errors
/// Returns an error if `status` fails to reach the Hub or if `run` fails to spawn the child.
pub(super) async fn run_lease(action: LeaseCmd) -> Result<ExitCode> {
    match action {
        LeaseCmd::Status(args) => {
            run_lease_status(args).await?;
            Ok(ExitCode::SUCCESS)
        }
        LeaseCmd::Run(args) => run_lease_run(args).await,
    }
}

fn resolve_lease_hub_url(explicit: Option<&str>) -> String {
    let raw = explicit
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| non_empty_env(ENV_BRIDGE_LEASE_URL))
        .or_else(|| non_empty_env(ENV_BRIDGE_HUB_URL))
        .unwrap_or_else(|| CLI_DEFAULT_HUB_URL.to_string());
    raw.trim_end_matches('/').to_string()
}

fn resolve_lease_sock(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = explicit
        && !path.as_os_str().is_empty()
    {
        return Some(path.to_path_buf());
    }
    non_empty_env(ENV_BRIDGE_LEASE_SOCK).map(PathBuf::from)
}

fn resolve_lease_token(explicit: Option<&str>) -> Option<String> {
    explicit
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| non_empty_env(ENV_BRIDGE_LEASE_TOKEN))
        .or_else(|| non_empty_env(ENV_BRIDGE_TOKEN))
}

fn resolve_lease_project(explicit: Option<&str>) -> String {
    explicit
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| non_empty_env(ENV_BRIDGE_LEASE_PROJECT))
        .or_else(|| non_empty_env(ENV_BRIDGE_PROJECT))
        .unwrap_or_else(|| "external".to_string())
}

fn resolve_lease_holder(explicit: Option<&str>) -> String {
    explicit
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(|| non_empty_env(ENV_BRIDGE_LEASE_AGENT))
        .unwrap_or_else(|| "cli".to_string())
}

fn should_skip_nice(no_renice_flag: bool) -> bool {
    no_renice_flag
        || non_empty_env(ENV_BRIDGE_LEASE_SKIP_NICE)
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
}

fn default_command_label(command: &[String]) -> String {
    let Some(first) = command.first() else {
        return "build".to_string();
    };
    let bin = Path::new(first)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(first);
    match command.get(1) {
        Some(arg) if !arg.starts_with('-') => format!("{bin} {arg}"),
        _ => bin.to_string(),
    }
}

fn format_wait_reason(reason: Option<BuildLeaseWaitReason>) -> &'static str {
    match reason {
        Some(BuildLeaseWaitReason::PoolFull) => "pool_full",
        Some(BuildLeaseWaitReason::HostLoadHigh) => "host_load_high",
        None => "queued",
    }
}

fn build_http_client(timeout: Duration) -> Result<Client> {
    Client::builder()
        .connect_timeout(API_CONNECT_TIMEOUT)
        .timeout(timeout)
        .build()
        .context("failed to build HTTP client for build lease")
}

/// Dual-transport client preferring the Hub Unix-domain socket when present (for sandboxed turns
/// without TCP networking), falling back cleanly to HTTP.
#[derive(Clone)]
struct LeaseTransport {
    api_client: Client,
    wait_client: Client,
    hub: String,
    sock: Option<PathBuf>,
    token: Option<String>,
}

enum TransportReply {
    Status { status: u16, body: Value },
    Unreachable(String),
}

impl LeaseTransport {
    fn new(hub: String, sock: Option<PathBuf>, token: Option<String>) -> Result<Self> {
        Ok(Self {
            api_client: build_http_client(API_REQUEST_TIMEOUT)?,
            wait_client: build_http_client(WAIT_REQUEST_TIMEOUT)?,
            hub,
            sock,
            token,
        })
    }

    fn live_socket(&self) -> Option<&Path> {
        #[cfg(unix)]
        {
            self.sock.as_deref().filter(|p| p.exists())
        }
        #[cfg(not(unix))]
        {
            None
        }
    }

    async fn call_status(&self) -> TransportReply {
        if let Some(sock) = self.live_socket() {
            let rpc = LeaseSockRequest {
                token: self.token.clone().unwrap_or_default(),
                op: "status".to_string(),
                lease_id: None,
                timeout_secs: None,
                ttl_secs: None,
                request: None,
            };
            if let Ok(resp) = send_unix_rpc(sock, &rpc, API_REQUEST_TIMEOUT).await {
                return TransportReply::Status {
                    status: resp.status,
                    body: resp.body,
                };
            }
        }
        let mut req = self.api_client.get(format!("{}/api/leases", self.hub));
        if let Some(ref tok) = self.token {
            req = req.bearer_auth(tok);
        }
        send_http_json(req).await
    }

    async fn call_acquire(&self, acquire: &AcquireBuildLeaseRequest) -> TransportReply {
        if let Some(sock) = self.live_socket() {
            let rpc = LeaseSockRequest {
                token: self.token.clone().unwrap_or_default(),
                op: "acquire".to_string(),
                lease_id: None,
                timeout_secs: None,
                ttl_secs: None,
                request: Some(acquire.clone()),
            };
            if let Ok(resp) = send_unix_rpc(sock, &rpc, API_REQUEST_TIMEOUT).await {
                return TransportReply::Status {
                    status: resp.status,
                    body: resp.body,
                };
            }
        }
        let mut req = self
            .api_client
            .post(format!("{}/api/leases/acquire", self.hub))
            .json(acquire);
        if let Some(ref tok) = self.token {
            req = req.bearer_auth(tok);
        }
        send_http_json(req).await
    }

    async fn call_wait(&self, lease_id: &str) -> TransportReply {
        if let Some(sock) = self.live_socket() {
            let rpc = LeaseSockRequest {
                token: self.token.clone().unwrap_or_default(),
                op: "wait".to_string(),
                lease_id: Some(lease_id.to_string()),
                timeout_secs: Some(WAIT_POLL_SECS),
                ttl_secs: None,
                request: None,
            };
            if let Ok(resp) = send_unix_rpc(sock, &rpc, WAIT_REQUEST_TIMEOUT).await {
                return TransportReply::Status {
                    status: resp.status,
                    body: resp.body,
                };
            }
        }
        let url = format!(
            "{}/api/leases/{lease_id}/wait?timeout_secs={WAIT_POLL_SECS}",
            self.hub
        );
        let mut req = self.wait_client.get(url);
        if let Some(ref tok) = self.token {
            req = req.bearer_auth(tok);
        }
        send_http_json(req).await
    }

    async fn call_heartbeat(&self, lease_id: &str) {
        if let Some(sock) = self.live_socket() {
            let rpc = LeaseSockRequest {
                token: self.token.clone().unwrap_or_default(),
                op: "heartbeat".to_string(),
                lease_id: Some(lease_id.to_string()),
                timeout_secs: None,
                ttl_secs: None,
                request: None,
            };
            if send_unix_rpc(sock, &rpc, API_REQUEST_TIMEOUT).await.is_ok() {
                return;
            }
        }
        let url = format!("{}/api/leases/{lease_id}/heartbeat", self.hub);
        let mut req = self.api_client.post(url).json(&json!({}));
        if let Some(ref tok) = self.token {
            req = req.bearer_auth(tok);
        }
        let _ = req.send().await;
    }

    async fn call_release(&self, lease_id: &str) {
        if let Some(sock) = self.live_socket() {
            let rpc = LeaseSockRequest {
                token: self.token.clone().unwrap_or_default(),
                op: "release".to_string(),
                lease_id: Some(lease_id.to_string()),
                timeout_secs: None,
                ttl_secs: None,
                request: None,
            };
            if send_unix_rpc(sock, &rpc, API_REQUEST_TIMEOUT).await.is_ok() {
                return;
            }
        }
        let mut req = self
            .api_client
            .delete(format!("{}/api/leases/{lease_id}", self.hub));
        if let Some(ref tok) = self.token {
            req = req.bearer_auth(tok);
        }
        let _ = req.send().await;
    }
}

async fn send_http_json(req: reqwest::RequestBuilder) -> TransportReply {
    match req.send().await {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let body = resp.json::<Value>().await.unwrap_or(Value::Null);
            TransportReply::Status { status, body }
        }
        Err(err) => TransportReply::Unreachable(err.to_string()),
    }
}

#[cfg(unix)]
async fn send_unix_rpc(
    sock_path: &Path,
    req: &LeaseSockRequest,
    timeout: Duration,
) -> Result<LeaseSockResponse> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    tokio::time::timeout(timeout, async {
        let mut stream = tokio::net::UnixStream::connect(sock_path).await?;
        let mut line = serde_json::to_string(req)?;
        line.push('\n');
        stream.write_all(line.as_bytes()).await?;
        stream.shutdown().await?;

        let mut buf = Vec::with_capacity(1024);
        let mut chunk = [0_u8; 2048];
        loop {
            let n = stream.read(&mut chunk).await?;
            if n == 0 {
                break;
            }
            if buf.len().saturating_add(n) > MAX_SOCK_RESPONSE_BYTES {
                bail!("build-lease socket response exceeded limit");
            }
            buf.extend_from_slice(&chunk[..n]);
            if buf.contains(&b'\n') {
                break;
            }
        }
        let end = buf.iter().position(|&b| b == b'\n').unwrap_or(buf.len());
        let parsed: LeaseSockResponse = serde_json::from_slice(&buf[..end])?;
        Ok(parsed)
    })
    .await
    .context("build-lease Unix socket request timed out")?
}

#[cfg(not(unix))]
async fn send_unix_rpc(
    _sock_path: &Path,
    _req: &LeaseSockRequest,
    _timeout: Duration,
) -> Result<LeaseSockResponse> {
    bail!("Unix-domain sockets are not supported on this platform")
}

async fn run_lease_status(args: LeaseStatusArgs) -> Result<()> {
    let hub = resolve_lease_hub_url(args.hub.as_deref());
    let sock = resolve_lease_sock(args.sock.as_deref());
    let token = resolve_lease_token(args.token.as_deref());
    let transport = LeaseTransport::new(hub.clone(), sock, token)?;
    match transport.call_status().await {
        TransportReply::Unreachable(err) => bail!("failed to reach Hub at {hub}/api/leases: {err}"),
        TransportReply::Status { status, body } if !(200..300).contains(&status) => {
            bail!("GET {hub}/api/leases returned {status}: {body}");
        }
        TransportReply::Status { body, .. } => {
            let snapshot: BuildLeaseSnapshot = serde_json::from_value(body)
                .context("failed to decode build lease snapshot JSON")?;
            if args.json {
                println!("{}", serde_json::to_string_pretty(&snapshot)?);
            } else {
                print_human_snapshot(&snapshot);
            }
            Ok(())
        }
    }
}

fn print_human_snapshot(snap: &BuildLeaseSnapshot) {
    let shed = if snap.host.load_shedding {
        " [LOAD SHEDDING]"
    } else {
        ""
    };
    println!(
        "Build Lease Pool: {}/{} units used ({} free)",
        snap.used_units, snap.pool_capacity, snap.available_units
    );
    println!(
        "Host CPU Load:    {:.2} / {:.2} / {:.2} ({} cores, watermark {:.2}){shed}",
        snap.host.load_1m,
        snap.host.load_5m,
        snap.host.load_15m,
        snap.host.cpu_count,
        snap.host.load_high_watermark
    );
    println!("Updated:          {}", snap.updated_at);
    println!();

    if snap.active.is_empty() {
        println!("Active Leases: none");
    } else {
        println!("Active Leases ({}):", snap.active.len());
        for entry in &snap.active {
            println!(
                "  {}  project={}  holder={}  priority={} (nice +{})  units={}  label=\"{}\"  expires={}",
                entry.id,
                entry.project_slug,
                entry.holder,
                entry.priority,
                entry.nice_level,
                entry.units,
                entry.label,
                entry.expires_at
            );
        }
    }

    if snap.queued.is_empty() {
        println!("Queued Waiters: none");
    } else {
        println!("Queued Waiters ({}):", snap.queued.len());
        for entry in &snap.queued {
            println!(
                "  #{} {}  project={}  holder={}  priority={} (eff={})  units={}  reason={}  label=\"{}\"",
                entry.position,
                entry.id,
                entry.project_slug,
                entry.holder,
                entry.priority,
                entry.effective_priority,
                entry.units,
                format_wait_reason(Some(entry.wait_reason)),
                entry.label
            );
        }
    }
}

enum LeaseAcquireOutcome {
    Held {
        lease_id: String,
        granted_units: usize,
        nice_level: i32,
    },
    FailOpen {
        nice_level: i32,
    },
    Cancelled(u8),
}

async fn acquire_or_fail_open(
    transport: &LeaseTransport,
    req_body: &AcquireBuildLeaseRequest,
) -> LeaseAcquireOutcome {
    let body = match transport.call_acquire(req_body).await {
        TransportReply::Unreachable(err) => {
            eprintln!("bridge-lease: Hub unreachable ({err}); failing open without lease");
            return LeaseAcquireOutcome::FailOpen {
                nice_level: BuildPriority::Normal.nice_level(),
            };
        }
        TransportReply::Status { status, .. } if !(200..300).contains(&status) => {
            eprintln!("bridge-lease: Hub returned {status} on acquire; failing open without lease");
            return LeaseAcquireOutcome::FailOpen {
                nice_level: BuildPriority::Normal.nice_level(),
            };
        }
        TransportReply::Status { body, .. } => body,
    };

    let initial: AcquireBuildLeaseResponse = match serde_json::from_value(body) {
        Ok(parsed) => parsed,
        Err(err) => {
            eprintln!("bridge-lease: invalid acquire response ({err}); failing open without lease");
            return LeaseAcquireOutcome::FailOpen {
                nice_level: BuildPriority::Normal.nice_level(),
            };
        }
    };
    if initial.status == BuildLeaseAcquireStatus::Granted {
        return LeaseAcquireOutcome::Held {
            lease_id: initial.lease_id,
            granted_units: initial.granted_units,
            nice_level: initial.nice_level,
        };
    }

    eprintln!(
        "bridge-lease: queued (#{}, priority={}, reason={}) — waiting...",
        initial.position.unwrap_or(1),
        initial.priority,
        format_wait_reason(initial.wait_reason),
    );
    wait_until_granted(transport, &initial.lease_id).await
}

async fn wait_until_granted(transport: &LeaseTransport, lease_id: &str) -> LeaseAcquireOutcome {
    loop {
        let reply = tokio::select! {
            res = transport.call_wait(lease_id) => res,
            sig = wait_termination_signal() => {
                transport.call_release(lease_id).await;
                return LeaseAcquireOutcome::Cancelled(sig);
            }
        };
        let body = match reply {
            TransportReply::Unreachable(err) => {
                eprintln!(
                    "bridge-lease: Hub unreachable while waiting ({err}); failing open without lease"
                );
                return LeaseAcquireOutcome::FailOpen {
                    nice_level: BuildPriority::Normal.nice_level(),
                };
            }
            TransportReply::Status {
                status: 404 | 410, ..
            } => {
                eprintln!("bridge-lease: lease cancelled by hub; aborting build");
                return LeaseAcquireOutcome::Cancelled(130);
            }
            TransportReply::Status { status, .. } if status >= 500 => {
                eprintln!(
                    "bridge-lease: Hub returned {status} while waiting; failing open without lease"
                );
                return LeaseAcquireOutcome::FailOpen {
                    nice_level: BuildPriority::Normal.nice_level(),
                };
            }
            TransportReply::Status { status, .. } if !(200..300).contains(&status) => {
                eprintln!("bridge-lease: Hub rejected wait with {status}; aborting build");
                return LeaseAcquireOutcome::Cancelled(1);
            }
            TransportReply::Status { body, .. } => body,
        };
        let state: AcquireBuildLeaseResponse = match serde_json::from_value(body) {
            Ok(parsed) => parsed,
            Err(err) => {
                eprintln!(
                    "bridge-lease: invalid wait response ({err}); failing open without lease"
                );
                return LeaseAcquireOutcome::FailOpen {
                    nice_level: BuildPriority::Normal.nice_level(),
                };
            }
        };
        if state.status == BuildLeaseAcquireStatus::Granted {
            return LeaseAcquireOutcome::Held {
                lease_id: state.lease_id,
                granted_units: state.granted_units,
                nice_level: state.nice_level,
            };
        }
    }
}

fn spawn_heartbeat_task(
    transport: LeaseTransport,
    lease_id: String,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(HEARTBEAT_INTERVAL);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        ticker.tick().await;
        loop {
            ticker.tick().await;
            transport.call_heartbeat(&lease_id).await;
        }
    })
}

/// Injects compiler parallelism flags (`xcodebuild -jobs <N>`, `swift build|test -j <N>`)
/// when the invocation performs a real build/test/archive and does not already specify a job flag.
#[must_use]
pub fn inject_parallelism_args(
    program: &str,
    args: &[String],
    granted_units: usize,
) -> Vec<String> {
    let bin = Path::new(program)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(program);
    let units = granted_units.max(1).to_string();

    if bin == "xcodebuild" {
        let is_metadata = args.iter().any(|a| {
            matches!(
                a.as_str(),
                "-version"
                    | "-list"
                    | "-showsdks"
                    | "-usage"
                    | "-help"
                    | "--help"
                    | "-checkFirstLaunchStatus"
            )
        });
        let has_build_action = args.iter().any(|a| {
            matches!(
                a.as_str(),
                "build"
                    | "test"
                    | "archive"
                    | "analyze"
                    | "build-for-testing"
                    | "test-without-building"
                    | "install"
            )
        });
        let has_jobs = args.iter().any(|a| a == "-jobs" || a.starts_with("-jobs="));
        if !is_metadata && has_build_action && !has_jobs {
            let mut out = Vec::with_capacity(args.len() + 2);
            out.push("-jobs".to_string());
            out.push(units);
            out.extend_from_slice(args);
            return out;
        }
        return args.to_vec();
    }

    if bin == "swift" {
        let is_build_or_test = matches!(args.first().map(String::as_str), Some("build" | "test"));
        let has_jobs = args.iter().any(|a| {
            a == "-j"
                || a == "--jobs"
                || a.starts_with("--jobs=")
                || a.strip_prefix("-j").is_some_and(|rest| {
                    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
                })
        });
        if is_build_or_test && !has_jobs {
            let mut out = Vec::with_capacity(args.len() + 2);
            out.push(args[0].clone());
            out.push("-j".to_string());
            out.push(units);
            out.extend_from_slice(&args[1..]);
            return out;
        }
    }

    args.to_vec()
}

fn build_child_command(
    program: &str,
    args: &[String],
    granted_units: Option<usize>,
    nice_level: i32,
    no_renice: bool,
) -> Command {
    let rewritten = granted_units.map_or_else(
        || args.to_vec(),
        |units| inject_parallelism_args(program, args, units),
    );
    #[cfg(unix)]
    let use_nice = !no_renice && nice_level > 0 && Path::new("/usr/bin/nice").exists();
    #[cfg(not(unix))]
    let use_nice = false;

    let mut cmd = if use_nice {
        let mut nice_cmd = Command::new("/usr/bin/nice");
        nice_cmd
            .arg("-n")
            .arg(nice_level.to_string())
            .arg(program)
            .args(&rewritten);
        nice_cmd
    } else {
        let mut direct_cmd = Command::new(program);
        direct_cmd.args(&rewritten);
        direct_cmd
    };

    if let Some(units) = granted_units {
        cmd.env("CARGO_BUILD_JOBS", units.to_string())
            .env("MAKEFLAGS", format!("-j{units}"));
    }
    cmd.stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    #[cfg(unix)]
    cmd.process_group(0);
    cmd
}

async fn terminate_child_process_group(child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        let kill_bin = if Path::new("/bin/kill").exists() {
            "/bin/kill"
        } else {
            "kill"
        };
        let pgid = format!("-{pid}");
        let _ = Command::new(kill_bin)
            .args(["-TERM", "--", &pgid])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
        if tokio::time::timeout(Duration::from_secs(1), child.wait())
            .await
            .is_ok()
        {
            return;
        }
        let _ = Command::new(kill_bin)
            .args(["-KILL", "--", &pgid])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
        let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
        return;
    }
    let _ = child.start_kill();
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
}

async fn run_lease_run(args: LeaseRunArgs) -> Result<ExitCode> {
    let Some((program, child_args)) = args.command.split_first() else {
        bail!("a command is required after `--`");
    };
    let transport = LeaseTransport::new(
        resolve_lease_hub_url(args.hub.as_deref()),
        resolve_lease_sock(args.sock.as_deref()),
        resolve_lease_token(args.token.as_deref()),
    )?;
    let acquire_req = AcquireBuildLeaseRequest {
        project_slug: resolve_lease_project(args.project.as_deref()),
        holder: resolve_lease_holder(args.holder.as_deref()),
        label: args
            .label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(|| default_command_label(&args.command), ToString::to_string),
        units: args.units,
        priority: args.priority,
        pid: Some(std::process::id()),
        ttl_secs: None,
    };

    let (lease_id, granted_units, nice_level) =
        match acquire_or_fail_open(&transport, &acquire_req).await {
            LeaseAcquireOutcome::Held {
                lease_id,
                granted_units,
                nice_level,
            } => (Some(lease_id), Some(granted_units), nice_level),
            LeaseAcquireOutcome::FailOpen { nice_level } => (None, None, nice_level),
            LeaseAcquireOutcome::Cancelled(code) => return Ok(ExitCode::from(code)),
        };

    let heartbeat_handle = lease_id
        .as_ref()
        .map(|id| spawn_heartbeat_task(transport.clone(), id.clone()));

    let mut cmd = build_child_command(
        program,
        child_args,
        granted_units,
        nice_level,
        should_skip_nice(args.no_renice),
    );
    let spawn_result = cmd.spawn();
    let exit_code = match spawn_result {
        Ok(mut child) => tokio::select! {
            status = child.wait() => match status {
                Ok(exit) => exit_status_code(exit),
                Err(err) => {
                    eprintln!("bridge-lease: failed waiting on child `{program}`: {err}");
                    1
                }
            },
            sig = wait_termination_signal() => {
                terminate_child_process_group(&mut child).await;
                sig
            }
        },
        Err(err) => {
            if let Some(handle) = heartbeat_handle {
                handle.abort();
            }
            if let Some(ref id) = lease_id {
                transport.call_release(id).await;
            }
            return Err(err).with_context(|| format!("failed to spawn `{program}`"));
        }
    };

    if let Some(handle) = heartbeat_handle {
        handle.abort();
    }
    if let Some(ref id) = lease_id {
        transport.call_release(id).await;
    }
    Ok(ExitCode::from(exit_code))
}

fn exit_status_code(status: std::process::ExitStatus) -> u8 {
    if let Some(code) = status.code() {
        return u8::try_from(code).unwrap_or(1);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return u8::try_from(128_i32.saturating_add(sig)).unwrap_or(1);
        }
    }
    1
}

#[cfg(unix)]
async fn wait_termination_signal() -> u8 {
    let sigterm = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut stream) => {
                let _ = stream.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => 130,
        () = sigterm => 143,
    }
}

#[cfg(not(unix))]
async fn wait_termination_signal() -> u8 {
    let _ = tokio::signal::ctrl_c().await;
    130
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use clap::Parser;

    use super::*;
    use crate::cli::{Cli, Commands};

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn injects_jobs_for_xcodebuild_build_actions_only() {
        assert_eq!(
            inject_parallelism_args("/usr/bin/xcodebuild", &args(&["-scheme", "App", "test"]), 4),
            args(&["-jobs", "4", "-scheme", "App", "test"])
        );
        assert_eq!(
            inject_parallelism_args("xcodebuild", &args(&["archive", "-scheme", "App"]), 2),
            args(&["-jobs", "2", "archive", "-scheme", "App"])
        );
        assert_eq!(
            inject_parallelism_args("xcodebuild", &args(&["-version"]), 4),
            args(&["-version"])
        );
        assert_eq!(
            inject_parallelism_args(
                "xcodebuild",
                &args(&["-list", "-project", "App.xcodeproj"]),
                4
            ),
            args(&["-list", "-project", "App.xcodeproj"])
        );
        assert_eq!(
            inject_parallelism_args("xcodebuild", &args(&["-showsdks"]), 4),
            args(&["-showsdks"])
        );
        assert_eq!(
            inject_parallelism_args("xcodebuild", &args(&["build", "-jobs", "2"]), 6),
            args(&["build", "-jobs", "2"])
        );
    }

    #[test]
    fn injects_jobs_for_swift_build_and_test_only() {
        assert_eq!(
            inject_parallelism_args("/usr/bin/swift", &args(&["build", "-c", "release"]), 4),
            args(&["build", "-j", "4", "-c", "release"])
        );
        assert_eq!(
            inject_parallelism_args("swift", &args(&["test", "--filter", "Core"]), 3),
            args(&["test", "-j", "3", "--filter", "Core"])
        );
        assert_eq!(
            inject_parallelism_args("swift", &args(&["build", "-j", "2"]), 6),
            args(&["build", "-j", "2"])
        );
        assert_eq!(
            inject_parallelism_args("swift", &args(&["test", "--jobs=2"]), 6),
            args(&["test", "--jobs=2"])
        );
        assert_eq!(
            inject_parallelism_args("swift", &args(&["build", "-j2"]), 6),
            args(&["build", "-j2"])
        );
        assert_eq!(
            inject_parallelism_args("swift", &args(&["--version"]), 4),
            args(&["--version"])
        );
        assert_eq!(
            inject_parallelism_args("swift", &args(&["package", "describe"]), 4),
            args(&["package", "describe"])
        );
    }

    #[test]
    fn parses_bridge_lease_cli_subcommands() {
        let parsed = Cli::try_parse_from([
            "bridge",
            "lease",
            "run",
            "--project",
            "alpha",
            "--holder",
            "builder",
            "--label",
            "cargo test",
            "--units",
            "4",
            "--priority",
            "high",
            "--sock",
            "/tmp/lease.sock",
            "--no-renice",
            "--",
            "/usr/bin/cargo",
            "test",
            "--workspace",
        ])
        .expect("parse lease run");
        let run = match parsed.command {
            Commands::Lease {
                action: LeaseCmd::Run(run),
            } => Some(run),
            _ => None,
        }
        .expect("expected lease run subcommand");
        assert_eq!(run.project.as_deref(), Some("alpha"));
        assert_eq!(run.holder.as_deref(), Some("builder"));
        assert_eq!(run.label.as_deref(), Some("cargo test"));
        assert_eq!(run.units, Some(4));
        assert_eq!(run.priority, Some(BuildPriority::High));
        assert_eq!(run.sock.as_deref(), Some(Path::new("/tmp/lease.sock")));
        assert!(run.no_renice);
        assert_eq!(
            run.command,
            args(&["/usr/bin/cargo", "test", "--workspace"])
        );

        let status = Cli::try_parse_from([
            "bridge",
            "lease",
            "status",
            "--sock",
            "/tmp/lease.sock",
            "--json",
        ])
        .expect("parse lease status");
        assert!(matches!(
            status.command,
            Commands::Lease {
                action: LeaseCmd::Status(LeaseStatusArgs { json: true, .. })
            }
        ));
    }
}
