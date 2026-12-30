//! End-to-end tests for the Hub build-lease priority queue REST API, scoped `blt_` turn
//! tokens, per-project `build_priority` inheritance, bootstrap/member isolation, SSE events,
//! and `bridge lease` CLI execution.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use std::collections::BTreeMap;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use bridge_core::{
    AcquireBuildLeaseRequest, AgentRole, BuildPriority, CreateToken, HostLoadMetrics,
    LocalProjectDispatch, MemberRole,
};
use bridge_server::cli::{Cli, run as run_cli};
use bridge_server::{
    AuthConfig, BuildLeaseService, LEASE_TOKEN_PREFIX, LeaseSockRequest, LeaseSockResponse,
    LeaseSocketContext, spawn_lease_socket_server,
};
use clap::Parser;
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::common::TestServer;

async fn spawn_lease_server(capacity: usize, watermark: f64, load: f64) -> Result<TestServer> {
    let leases = Arc::new(BuildLeaseService::new_for_test(capacity, watermark, load));
    TestServer::spawn_with(AuthConfig::fail_closed(), Vec::new(), move |state| {
        state.with_build_leases(leases)
    })
    .await
}

async fn seed_project(srv: &TestServer, admin: &str, slug: &str) -> Result<()> {
    let resp = srv
        .post_json(
            "/api/projects",
            Some(admin),
            json!({ "slug": slug, "name": slug }),
        )
        .await?;
    assert_eq!(resp.status(), StatusCode::OK);
    Ok(())
}

async fn acquire_lease_json(
    srv: &TestServer,
    token: &str,
    project: &str,
    label: &str,
    units: usize,
    priority: Option<&str>,
) -> Result<Value> {
    let mut payload = json!({
        "project_slug": project,
        "holder": "builder",
        "label": label,
        "units": units,
    });
    if let Some(prio) = priority
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("priority".to_string(), json!(prio));
    }
    srv.post_expect_json("/api/leases/acquire", Some(token), payload, StatusCode::OK)
        .await
}

#[tokio::test]
async fn leases_snapshot_acquire_heartbeat_and_release() -> Result<()> {
    let srv = spawn_lease_server(4, 16.0, 1.0).await?;
    let (_, admin) = srv.mint_token("owner", AgentRole::Admin).await?;
    let (_, agent) = srv.mint_token("builder", AgentRole::Agent).await?;

    let initial = srv.get_json("/api/leases", Some(&admin)).await?;
    assert_eq!(initial["pool_capacity"], 4);
    assert_eq!(initial["used_units"], 0);
    assert_eq!(initial["available_units"], 4);
    assert_eq!(initial["host"]["load_shedding"], false);

    let holder = srv
        .post_expect_json(
            "/api/leases/acquire",
            Some(&agent),
            json!({
                "project_slug": "alpha",
                "holder": "builder",
                "label": "cargo test",
                "units": 4,
                "priority": "normal",
                "ttl_secs": 30
            }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(holder["status"], "granted");
    assert_eq!(holder["granted_units"], 4);
    assert_eq!(holder["nice_level"], 10);
    let holder_id = holder["lease_id"].as_str().context("holder lease_id")?;

    let before_expires = holder["snapshot"]["active"][0]["expires_at"]
        .as_str()
        .context("before expires_at")?;
    let hb = srv
        .post_expect_json(
            &format!("/api/leases/{holder_id}/heartbeat"),
            Some(&agent),
            json!({ "ttl_secs": 300 }),
            StatusCode::OK,
        )
        .await?;
    let after_expires = hb["lease"]["expires_at"]
        .as_str()
        .context("after expires_at")?;
    assert!(
        after_expires > before_expires,
        "heartbeat should extend expires_at: before={before_expires}, after={after_expires}"
    );
    assert_eq!(
        srv.post_status(
            "/api/leases/bl-does-not-exist/heartbeat",
            Some(&agent),
            json!({})
        )
        .await?,
        StatusCode::NOT_FOUND
    );

    let rel = srv
        .delete_json(&format!("/api/leases/{holder_id}"), Some(&agent))
        .await?;
    assert_eq!(rel["released"], true);
    assert_eq!(rel["snapshot"]["used_units"], 0);
    assert_eq!(
        srv.get_status(
            &format!("/api/leases/{holder_id}/wait?timeout_secs=1"),
            Some(&agent)
        )
        .await?,
        StatusCode::NOT_FOUND
    );
    Ok(())
}

#[tokio::test]
async fn leases_priority_ordering_and_wait_wakes_immediately_on_release() -> Result<()> {
    let srv = spawn_lease_server(4, 16.0, 1.0).await?;
    let (_, agent) = srv.mint_token("builder", AgentRole::Agent).await?;

    let holder =
        acquire_lease_json(&srv, &agent, "alpha", "active build", 4, Some("normal")).await?;
    assert_eq!(holder["status"], "granted");
    let holder_id = holder["lease_id"].as_str().context("holder lease_id")?;

    // Queue a low-priority build first, then a high-priority build -> high overtakes low!
    let low = acquire_lease_json(&srv, &agent, "beta", "low build", 4, Some("low")).await?;
    assert_eq!(low["status"], "queued");
    assert_eq!(low["position"], 1);
    assert_eq!(low["wait_reason"], "pool_full");
    let low_id = low["lease_id"]
        .as_str()
        .context("low lease_id")?
        .to_string();

    let high = acquire_lease_json(&srv, &agent, "alpha", "high build", 4, Some("high")).await?;
    assert_eq!(high["status"], "queued");
    assert_eq!(
        high["position"], 1,
        "high priority must overtake low priority"
    );
    let high_id = high["lease_id"]
        .as_str()
        .context("high lease_id")?
        .to_string();

    // Start long-poll /wait on high_id and release holder_id -> /wait must wake immediately!
    let wait_client = srv.client.clone();
    let wait_url = srv.url(&format!("/api/leases/{high_id}/wait?timeout_secs=25"));
    let wait_token = agent.clone();
    let wait_started = Instant::now();
    let waiter = tokio::spawn(async move {
        let resp = wait_client
            .get(wait_url)
            .bearer_auth(wait_token)
            .send()
            .await?;
        assert_eq!(resp.status(), StatusCode::OK);
        Ok::<Value, anyhow::Error>(resp.json().await?)
    });

    tokio::time::sleep(Duration::from_millis(60)).await;
    let released = srv
        .delete_json(&format!("/api/leases/{holder_id}"), Some(&agent))
        .await?;
    assert_eq!(released["released"], true);

    let high_granted = tokio::time::timeout(Duration::from_secs(3), waiter).await???;
    assert_eq!(high_granted["status"], "granted");
    assert_eq!(high_granted["lease_id"], high_id);
    assert_eq!(high_granted["granted_units"], 4);
    assert_eq!(high_granted["nice_level"], 4);
    assert!(
        wait_started.elapsed() < Duration::from_secs(3),
        "/wait should wake immediately on release"
    );

    // Low waiter stays queued until high releases, then gets granted immediately.
    let low_wait = srv
        .get_json(
            &format!("/api/leases/{low_id}/wait?timeout_secs=1"),
            Some(&agent),
        )
        .await?;
    assert_eq!(low_wait["status"], "queued");
    assert_eq!(low_wait["position"], 1);

    let _ = srv
        .delete_json(&format!("/api/leases/{high_id}"), Some(&agent))
        .await?;
    let low_granted = srv
        .get_json(
            &format!("/api/leases/{low_id}/wait?timeout_secs=2"),
            Some(&agent),
        )
        .await?;
    assert_eq!(low_granted["status"], "granted");
    assert_eq!(low_granted["nice_level"], 15);
    Ok(())
}

#[tokio::test]
async fn scoped_turn_token_works_on_lease_routes_and_is_rejected_everywhere_else() -> Result<()> {
    let srv = spawn_lease_server(4, 16.0, 0.5).await?;
    let (_, agent) = srv.mint_token("builder", AgentRole::Agent).await?;

    // Mint a turn token as the agent.
    let minted = srv
        .post_expect_json(
            "/api/leases/turn-token",
            Some(&agent),
            json!({
                "project_slug": "alpha",
                "agent_id": "builder",
                "ttl_secs": 300
            }),
            StatusCode::OK,
        )
        .await?;
    let blt = minted["token"].as_str().context("turn token")?.to_string();
    assert!(blt.starts_with(LEASE_TOKEN_PREFIX), "token={blt}");
    assert!(minted["expires_at"].as_str().is_some_and(|s| !s.is_empty()));

    // Works on all 5 allowed lease routes.
    let snap = srv.get_json("/api/leases", Some(&blt)).await?;
    assert_eq!(snap["pool_capacity"], 4);

    let acq = srv
        .post_expect_json(
            "/api/leases/acquire",
            Some(&blt),
            json!({
                "project_slug": "alpha",
                "holder": "builder",
                "label": "swift test",
                "units": 2
            }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(acq["status"], "granted");
    let lease_id = acq["lease_id"].as_str().context("lease_id")?.to_string();

    let waited = srv
        .get_json(
            &format!("/api/leases/{lease_id}/wait?timeout_secs=1"),
            Some(&blt),
        )
        .await?;
    assert_eq!(waited["status"], "granted");

    let hb = srv
        .post_expect_json(
            &format!("/api/leases/{lease_id}/heartbeat"),
            Some(&blt),
            json!({ "ttl_secs": 120 }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(hb["lease"]["id"], lease_id);

    let rel = srv
        .delete_json(&format!("/api/leases/{lease_id}"), Some(&blt))
        .await?;
    assert_eq!(rel["released"], true);

    // Strictly 401 Unauthorized on ALL other endpoints, including /api/leases/turn-token & /mcp!
    assert_eq!(
        srv.get_status("/api/messages", Some(&blt)).await?,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        srv.post_status(
            "/api/messages",
            Some(&blt),
            json!({ "project_slug": "alpha", "channel": "general", "body": "hijack" })
        )
        .await?,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        srv.get_status("/api/bootstrap", Some(&blt)).await?,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        srv.post_status(
            "/api/leases/turn-token",
            Some(&blt),
            json!({ "project_slug": "alpha", "agent_id": "builder" })
        )
        .await?,
        StatusCode::UNAUTHORIZED
    );
    let mcp_resp = srv
        .mcp_raw(
            Some(&blt),
            None,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": {},
                    "clientInfo": { "name": "test", "version": "1.0" }
                }
            }),
        )
        .await?;
    assert_eq!(mcp_resp.status(), StatusCode::UNAUTHORIZED);
    Ok(())
}

#[tokio::test]
async fn patch_project_build_priority_persists_and_acquire_inherits_it() -> Result<()> {
    let srv = spawn_lease_server(8, 16.0, 0.5).await?;
    let (_, admin) = srv.mint_token("owner", AgentRole::Admin).await?;
    let (_, agent) = srv.mint_token("builder", AgentRole::Agent).await?;
    seed_project(&srv, &admin, "alpha").await?;

    // Baseline fallback from dispatch.toml (`low`) applies before any live DB override.
    srv.dispatch_baseline.set(BTreeMap::from([(
        "alpha".to_string(),
        LocalProjectDispatch {
            enabled: true,
            allow_agent_worktree_edit: true,
            lead_agent: None,
            toolchains: None,
            detected_toolchains: Vec::new(),
            build_priority: Some(BuildPriority::Low),
        },
    )]));

    let from_baseline = srv
        .post_expect_json(
            "/api/leases/acquire",
            Some(&agent),
            json!({
                "project_slug": "alpha",
                "holder": "builder",
                "label": "baseline check",
                "units": 2
            }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(from_baseline["priority"], "low");
    assert_eq!(from_baseline["nice_level"], 15);
    let _ = srv
        .delete_json(
            &format!(
                "/api/leases/{}",
                from_baseline["lease_id"].as_str().unwrap()
            ),
            Some(&agent),
        )
        .await?;

    // PATCH build_priority -> high persists in dispatch_project_settings and overrides baseline.
    let patched = srv
        .patch_json(
            "/api/dispatch/projects/alpha",
            Some(&admin),
            json!({ "build_priority": "high" }),
        )
        .await?;
    assert_eq!(patched.status(), StatusCode::OK);
    let patched_body: Value = patched.json().await?;
    assert_eq!(patched_body["build_priority"], "high");
    assert_eq!(patched_body["local"]["build_priority"], "low");

    let inherited_high = srv
        .post_expect_json(
            "/api/leases/acquire",
            Some(&agent),
            json!({
                "project_slug": "alpha",
                "holder": "builder",
                "label": "high override check",
                "units": 2
            }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(inherited_high["priority"], "high");
    assert_eq!(inherited_high["nice_level"], 4);
    let _ = srv
        .delete_json(
            &format!(
                "/api/leases/{}",
                inherited_high["lease_id"].as_str().unwrap()
            ),
            Some(&agent),
        )
        .await?;

    // Explicit `null` clears the live override back to the dispatch.toml baseline (`low`).
    let cleared = srv
        .patch_json(
            "/api/dispatch/projects/alpha",
            Some(&admin),
            json!({ "build_priority": null }),
        )
        .await?;
    assert_eq!(cleared.status(), StatusCode::OK);
    let cleared_body: Value = cleared.json().await?;
    assert!(cleared_body["build_priority"].is_null());

    let back_to_baseline = srv
        .post_expect_json(
            "/api/leases/acquire",
            Some(&agent),
            json!({
                "project_slug": "alpha",
                "holder": "builder",
                "label": "cleared override check",
                "units": 2
            }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(back_to_baseline["priority"], "low");
    assert_eq!(back_to_baseline["nice_level"], 15);
    Ok(())
}

#[tokio::test]
async fn bootstrap_includes_build_leases_for_owner_and_omits_for_invited_member() -> Result<()> {
    let srv = spawn_lease_server(6, 16.0, 0.5).await?;
    let (_, owner) = srv.mint_token("owner", AgentRole::Admin).await?;
    seed_project(&srv, &owner, "alpha").await?;

    let member = srv.store.create_member("Invited Member").await?;
    srv.store
        .set_project_membership(&member.id, "alpha", MemberRole::Contributor)
        .await?;
    let member_token = srv
        .store
        .create_member_token(
            &member.id,
            CreateToken {
                name: "member-signin".to_string(),
                agent_id: "guest".to_string(),
                role: AgentRole::Agent,
                model: None,
            },
        )
        .await?
        .plaintext;

    // Owner bootstrap contains build_leases snapshot.
    let owner_boot = srv.get_json("/api/bootstrap", Some(&owner)).await?;
    assert_eq!(owner_boot["build_leases"]["pool_capacity"], 6);
    assert_eq!(owner_boot["build_leases"]["available_units"], 6);

    // Member bootstrap omits build_leases entirely.
    let member_boot = srv.get_json("/api/bootstrap", Some(&member_token)).await?;
    assert!(
        member_boot.get("build_leases").is_none(),
        "invited member must not see build_leases in bootstrap: {member_boot}"
    );

    // Invited member is forbidden from accessing /api/leases* endpoints.
    assert_eq!(
        srv.get_status("/api/leases", Some(&member_token)).await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        srv.post_status(
            "/api/leases/acquire",
            Some(&member_token),
            json!({ "project_slug": "alpha", "holder": "guest", "label": "hijack" })
        )
        .await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        srv.post_status(
            "/api/leases/turn-token",
            Some(&member_token),
            json!({ "project_slug": "alpha", "agent_id": "guest" })
        )
        .await?,
        StatusCode::FORBIDDEN
    );
    Ok(())
}

#[tokio::test]
async fn sse_broadcasts_build_leases_updated_and_cli_lease_run_preserves_exit_code() -> Result<()> {
    let srv = spawn_lease_server(4, 16.0, 0.5).await?;
    let (_, owner) = srv.mint_token("owner", AgentRole::Admin).await?;
    let (_, agent) = srv.mint_token("builder", AgentRole::Agent).await?;

    let mut sse = srv.open_sse("/api/events", &owner).await?;

    // Run `bridge lease run` against the live server and verify exact exit code (42) and cleanup.
    let cli = Cli::try_parse_from([
        "bridge",
        "lease",
        "run",
        "--hub",
        &srv.base_url,
        "--token",
        &agent,
        "--project",
        "alpha",
        "--holder",
        "builder",
        "--label",
        "cli-smoke",
        "--units",
        "2",
        "--no-renice",
        "--",
        "sh",
        "-c",
        "test \"$CARGO_BUILD_JOBS\" = 2 && test \"$MAKEFLAGS\" = -j2 && exit 42",
    ])?;
    let code = run_cli(cli).await?;
    assert_eq!(code, ExitCode::from(42));

    // Pool is cleanly back to 0 used units after child exit.
    let snap = srv.get_json("/api/leases", Some(&owner)).await?;
    assert_eq!(snap["used_units"], 0);

    // Owner SSE stream received the live `build_leases_updated` event!
    let frame = TestServer::read_sse_until(
        &mut sse,
        &["event: build_leases_updated", "cli-smoke"],
        Duration::from_secs(3),
    )
    .await?;
    assert!(frame.contains("build_leases_updated"), "{frame}");

    // Fail-open when Hub is unreachable: still runs child and preserves exact exit code (7).
    let fail_open_cli = Cli::try_parse_from([
        "bridge",
        "lease",
        "run",
        "--hub",
        "http://127.0.0.1:1",
        "--no-renice",
        "--",
        "sh",
        "-c",
        "exit 7",
    ])?;
    let fail_open_code = run_cli(fail_open_cli).await?;
    assert_eq!(fail_open_code, ExitCode::from(7));
    Ok(())
}

#[tokio::test]
async fn turn_token_pins_project_priority_and_blocks_cross_holder_mutation() -> Result<()> {
    let srv = spawn_lease_server(8, 16.0, 0.5).await?;
    let (_, admin) = srv.mint_token("owner", AgentRole::Admin).await?;
    let (_, agent) = srv.mint_token("builder", AgentRole::Agent).await?;
    seed_project(&srv, &admin, "low-proj").await?;
    seed_project(&srv, &admin, "high-proj").await?;

    let p1 = srv
        .patch_json(
            "/api/dispatch/projects/low-proj",
            Some(&admin),
            json!({ "build_priority": "low" }),
        )
        .await?;
    assert_eq!(p1.status(), StatusCode::OK);
    let p2 = srv
        .patch_json(
            "/api/dispatch/projects/high-proj",
            Some(&admin),
            json!({ "build_priority": "high" }),
        )
        .await?;
    assert_eq!(p2.status(), StatusCode::OK);

    let minted = srv
        .post_expect_json(
            "/api/leases/turn-token",
            Some(&agent),
            json!({ "project_slug": "low-proj", "agent_id": "builder", "ttl_secs": 300 }),
            StatusCode::OK,
        )
        .await?;
    let blt = minted["token"].as_str().context("turn token")?;

    // Attempt to spoof high-proj, another holder, and high priority -> pinned to low-proj/builder/low!
    let acq = srv
        .post_expect_json(
            "/api/leases/acquire",
            Some(blt),
            json!({
                "project_slug": "high-proj",
                "holder": "hub-verify",
                "label": "spoof attempt",
                "units": 2,
                "priority": "high"
            }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(acq["priority"], "low");
    assert_eq!(acq["nice_level"], 15);
    assert_eq!(acq["snapshot"]["active"][0]["project_slug"], "low-proj");
    assert_eq!(acq["snapshot"]["active"][0]["holder"], "builder");

    // Another holder (hub-verify) holds a lease; blt_ token cannot wait, heartbeat, or release it!
    let verify_lease = srv
        .post_expect_json(
            "/api/leases/acquire",
            Some(&admin),
            json!({
                "project_slug": "high-proj",
                "holder": "hub-verify",
                "label": "verify: unit",
                "units": 2
            }),
            StatusCode::OK,
        )
        .await?;
    let verify_id = verify_lease["lease_id"].as_str().context("verify id")?;

    assert_eq!(
        srv.get_status(
            &format!("/api/leases/{verify_id}/wait?timeout_secs=1"),
            Some(blt)
        )
        .await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        srv.post_status(
            &format!("/api/leases/{verify_id}/heartbeat"),
            Some(blt),
            json!({})
        )
        .await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        srv.delete_status(&format!("/api/leases/{verify_id}"), Some(blt))
            .await?,
        StatusCode::FORBIDDEN
    );

    // hub-verify lease is still active and untouched.
    let snap = srv.get_json("/api/leases", Some(&admin)).await?;
    assert!(
        snap["active"]
            .as_array()
            .is_some_and(|list| list.iter().any(|l| l["id"] == verify_id))
    );
    Ok(())
}

#[tokio::test]
async fn admin_cancel_of_queued_lease_returns_410_and_cli_aborts_without_running_child()
-> Result<()> {
    let srv = spawn_lease_server(4, 16.0, 0.5).await?;
    let (_, admin) = srv.mint_token("owner", AgentRole::Admin).await?;
    let (_, agent) = srv.mint_token("builder", AgentRole::Agent).await?;

    // Occupy full pool so the CLI request queues.
    let holder = acquire_lease_json(&srv, &admin, "alpha", "blocking", 4, Some("high")).await?;
    assert_eq!(holder["status"], "granted");

    let marker = std::env::temp_dir().join(format!(
        "bridge-lease-cancel-marker-{}-{}.txt",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let marker_arg = marker.to_string_lossy().into_owned();
    let cli = Cli::try_parse_from([
        "bridge",
        "lease",
        "run",
        "--hub",
        &srv.base_url,
        "--token",
        &agent,
        "--project",
        "alpha",
        "--holder",
        "builder",
        "--label",
        "cancellable-build",
        "--units",
        "4",
        "--no-renice",
        "--",
        "sh",
        "-c",
        &format!("touch \"{marker_arg}\""),
    ])?;
    let cli_task = tokio::spawn(async move { run_cli(cli).await });

    // Wait for the CLI build to appear in the queue.
    let mut queued_id = None;
    for _ in 0..80 {
        let snap = srv.get_json("/api/leases", Some(&admin)).await?;
        if let Some(id) = snap["queued"]
            .as_array()
            .and_then(|arr| arr.iter().find(|q| q["label"] == "cancellable-build"))
            .and_then(|q| q["id"].as_str())
        {
            queued_id = Some(id.to_string());
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let queued_id = queued_id.context("CLI build did not enqueue")?;

    // Admin cancels the queued waiter.
    let cancelled = srv
        .delete_json(&format!("/api/leases/{queued_id}"), Some(&admin))
        .await?;
    assert_eq!(cancelled["released"], true);

    // Direct /wait returns 410 Gone for the cancelled waiter.
    assert_eq!(
        srv.get_status(
            &format!("/api/leases/{queued_id}/wait?timeout_secs=1"),
            Some(&agent)
        )
        .await?,
        StatusCode::GONE
    );

    // CLI exits non-zero (130) and NEVER ran the child command.
    let exit_code = tokio::time::timeout(Duration::from_secs(3), cli_task).await???;
    assert_eq!(exit_code, ExitCode::from(130));
    assert!(
        !marker.exists(),
        "cancelled queued build must NOT execute child command"
    );
    Ok(())
}

#[cfg(unix)]
async fn raw_unix_rpc(
    sock_path: &std::path::Path,
    req: &LeaseSockRequest,
) -> Result<LeaseSockResponse> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut stream = tokio::net::UnixStream::connect(sock_path).await?;
    let mut line = serde_json::to_string(req)?;
    line.push('\n');
    stream.write_all(line.as_bytes()).await?;
    stream.shutdown().await?;
    let mut out = String::new();
    stream.read_to_string(&mut out).await?;
    Ok(serde_json::from_str(out.trim())?)
}

#[cfg(unix)]
fn sock_op(token: &str, op: &str, lease_id: Option<&str>) -> LeaseSockRequest {
    LeaseSockRequest {
        token: token.to_string(),
        op: op.to_string(),
        lease_id: lease_id.map(ToString::to_string),
        timeout_secs: None,
        ttl_secs: None,
        request: None,
    }
}

#[cfg(unix)]
fn spawn_test_unix_socket(
    srv: &TestServer,
) -> Result<(
    std::path::PathBuf,
    watch::Sender<bool>,
    tokio::task::JoinHandle<()>,
)> {
    let short_id = &uuid::Uuid::new_v4().simple().to_string()[..8];
    let sock_path = std::env::temp_dir().join(format!("bl-{}-{short_id}.sock", std::process::id()));
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let handle = spawn_lease_socket_server(
        sock_path.clone(),
        LeaseSocketContext {
            build_leases: Arc::clone(&srv.state.build_leases),
            store: Arc::clone(&srv.store),
            dispatch_baseline: srv.dispatch_baseline.clone(),
        },
        shutdown_rx,
    )?;
    Ok((sock_path, shutdown_tx, handle))
}

#[cfg(unix)]
#[tokio::test]
async fn unix_socket_transport_enforces_auth_ownership_and_runs_cli() -> Result<()> {
    let srv = spawn_lease_server(4, 16.0, 0.5).await?;
    let (_, admin) = srv.mint_token("owner", AgentRole::Admin).await?;
    let (_, agent) = srv.mint_token("builder", AgentRole::Agent).await?;
    seed_project(&srv, &admin, "alpha").await?;
    let _ = srv
        .patch_json(
            "/api/dispatch/projects/alpha",
            Some(&admin),
            json!({ "build_priority": "high" }),
        )
        .await?;
    let (sock_path, shutdown_tx, sock_handle) = spawn_test_unix_socket(&srv)?;

    assert_eq!(
        raw_unix_rpc(&sock_path, &sock_op("blt_invalid", "status", None))
            .await?
            .status,
        401
    );

    let minted = srv
        .post_expect_json(
            "/api/leases/turn-token",
            Some(&agent),
            json!({ "project_slug": "alpha", "agent_id": "builder", "ttl_secs": 300 }),
            StatusCode::OK,
        )
        .await?;
    let blt = minted["token"].as_str().context("turn token")?.to_string();

    // Acquire -> heartbeat -> cross-holder 403 -> own release over Unix socket.
    let mut acq_req = sock_op(&blt, "acquire", None);
    acq_req.request = Some(AcquireBuildLeaseRequest {
        project_slug: "spoofed".to_string(),
        holder: "other".to_string(),
        label: "sock-build".to_string(),
        units: Some(2),
        priority: Some(BuildPriority::Low),
        pid: None,
        ttl_secs: None,
    });
    let acq = raw_unix_rpc(&sock_path, &acq_req).await?;
    assert_eq!(acq.status, 200);
    assert_eq!(acq.body["priority"], "high");
    assert_eq!(acq.body["nice_level"], 4);
    let lease_id = acq.body["lease_id"].as_str().context("lease_id")?;

    let mut hb_req = sock_op(&blt, "heartbeat", Some(lease_id));
    hb_req.ttl_secs = Some(180);
    let hb = raw_unix_rpc(&sock_path, &hb_req).await?;
    assert_eq!(hb.status, 200);
    assert_eq!(hb.body["lease"]["id"], lease_id);

    let other_lease = srv
        .post_expect_json(
            "/api/leases/acquire",
            Some(&admin),
            json!({ "project_slug": "alpha", "holder": "hub-verify", "label": "verify", "units": 2 }),
            StatusCode::OK,
        )
        .await?;
    let other_id = other_lease["lease_id"].as_str().context("other id")?;
    assert_eq!(
        raw_unix_rpc(&sock_path, &sock_op(&blt, "release", Some(other_id)))
            .await?
            .status,
        403
    );

    let own_del = raw_unix_rpc(&sock_path, &sock_op(&blt, "release", Some(lease_id))).await?;
    assert_eq!(own_del.status, 200);
    assert_eq!(own_del.body["released"], true);
    let _ = srv
        .delete_json(&format!("/api/leases/{other_id}"), Some(&admin))
        .await?;

    // `bridge lease run` works over `--sock` even when `--hub` points to an unreachable TCP port!
    let sock_cli = Cli::try_parse_from([
        "bridge",
        "lease",
        "run",
        "--hub",
        "http://127.0.0.1:1",
        "--sock",
        sock_path.to_str().context("utf8 sock path")?,
        "--token",
        &blt,
        "--units",
        "2",
        "--no-renice",
        "--",
        "sh",
        "-c",
        "test \"$CARGO_BUILD_JOBS\" = 2 && exit 19",
    ])?;
    assert_eq!(run_cli(sock_cli).await?, ExitCode::from(19));
    assert_eq!(
        srv.get_json("/api/leases", Some(&admin)).await?["used_units"],
        0
    );

    let _ = shutdown_tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(2), sock_handle).await;
    assert!(
        !sock_path.exists(),
        "socket file should be removed on shutdown"
    );
    Ok(())
}

#[tokio::test]
async fn request_promoting_earlier_queued_waiter_after_load_drop_wakes_wait_immediately()
-> Result<()> {
    let load = Arc::new(Mutex::new(20.0_f64));
    let load_ref = Arc::clone(&load);
    let leases = Arc::new(BuildLeaseService::with_custom_sampler(
        4,
        10.0,
        8,
        move |cpus, wm| {
            let current = *load_ref.lock().unwrap();
            HostLoadMetrics {
                cpu_count: cpus,
                load_1m: current,
                load_5m: current,
                load_15m: current,
                load_high_watermark: wm,
                load_shedding: current > wm,
            }
        },
    ));
    let srv = TestServer::spawn_with(AuthConfig::fail_closed(), Vec::new(), move |state| {
        state.with_build_leases(leases)
    })
    .await?;
    let (_, agent) = srv.mint_token("builder", AgentRole::Agent).await?;

    // Under load shedding (20.0 > 10.0), first lease caps at 2u and second queues with host_load_high.
    let r1 = acquire_lease_json(&srv, &agent, "alpha", "first", 4, Some("normal")).await?;
    assert_eq!(r1["status"], "granted");
    assert_eq!(r1["granted_units"], 2);
    let r2 = acquire_lease_json(&srv, &agent, "beta", "second", 2, Some("normal")).await?;
    assert_eq!(r2["status"], "queued");
    assert_eq!(r2["wait_reason"], "host_load_high");
    let r2_id = r2["lease_id"].as_str().context("r2 id")?.to_string();

    // Start long-poll /wait on r2.
    let wait_client = srv.client.clone();
    let wait_url = srv.url(&format!("/api/leases/{r2_id}/wait?timeout_secs=25"));
    let wait_token = agent.clone();
    let started = Instant::now();
    let waiter = tokio::spawn(async move {
        let resp = wait_client
            .get(wait_url)
            .bearer_auth(wait_token)
            .send()
            .await?;
        assert_eq!(resp.status(), StatusCode::OK);
        Ok::<Value, anyhow::Error>(resp.json().await?)
    });

    tokio::time::sleep(Duration::from_millis(60)).await;
    // Drop host load below watermark (without running reaper) and submit r3 -> promotes r2!
    *load.lock().unwrap() = 1.0;
    let r3 = acquire_lease_json(&srv, &agent, "gamma", "third", 2, Some("normal")).await?;
    assert_eq!(r3["status"], "queued");

    let r2_granted = tokio::time::timeout(Duration::from_secs(3), waiter).await???;
    assert_eq!(r2_granted["status"], "granted");
    assert_eq!(r2_granted["lease_id"], r2_id);
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "r2 /wait must wake immediately when r3 request() promotes r2"
    );
    Ok(())
}
