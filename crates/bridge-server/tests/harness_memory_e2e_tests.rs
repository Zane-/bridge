//! Registry-enforced per-harness end-to-end Memory & Authority test suite.
//!
//! Every supported dispatch harness registered in `bridge_dispatch::DriverRuntime::ALL`
//! (excluding `Mock`) and `bridge_core::SUPPORTED_DISPATCH_HARNESSES` MUST have a matching entry
//! in [`HARNESS_MEMORY_E2E_REGISTRY`]. Adding a new agent harness without wiring its real MCP
//! header contract and running it through the full memory lifecycle causes CI to fail.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use bridge_core::{
    AgentRole, ClaimDispatch, CompleteDispatchRun, DISPATCHED_PROFILE_HEADER,
    DISPATCHED_RUN_HEADER, DISPATCHED_SESSION_HEADER, DispatchRunState, HarnessMcpHeaderMode,
    MessageSource, PermissionProfile, PostMessage, RegisterAgent, SUPPORTED_DISPATCH_HARNESSES,
    SessionState,
};
use bridge_dispatch::{
    AgentDriver, AgyDriver, ClaudeDriver, DriverRuntime, build_agy_read_only_settings_json,
    build_agy_worktree_edit_settings_json, build_bridge_only_mcp_json_for_run,
    registered_dispatch_harnesses,
};
use bridge_server::AuthConfig;
use common::TestServer;
use reqwest::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Harness E2E Registry
// ---------------------------------------------------------------------------

type HeaderBuilder = fn(&str, &str, PermissionProfile, &str) -> Result<BTreeMap<String, String>>;

struct HarnessMemoryE2eSpec {
    runtime: DriverRuntime,
    build_dispatched_headers: HeaderBuilder,
}

/// Builds the real HTTP headers emitted by `ClaudeDriver` via `build_bridge_only_mcp_json_for_run`.
fn build_claude_driver_headers(
    hub_url: &str,
    token: &str,
    profile: PermissionProfile,
    run_id: &str,
) -> Result<BTreeMap<String, String>> {
    ensure!(
        ClaudeDriver::new(None)
            .capabilities()
            .enforces_strict_mcp_isolation,
        "ClaudeDriver must enforce strict per-run MCP isolation"
    );
    let raw = build_bridge_only_mcp_json_for_run(hub_url, token, profile, run_id);
    let parsed: Value = serde_json::from_str(&raw).context("parse Claude MCP JSON")?;
    let headers_obj = parsed["mcpServers"]["bridge"]["headers"]
        .as_object()
        .context("missing mcpServers.bridge.headers in Claude MCP JSON")?;
    ensure!(
        headers_obj.get("Authorization").and_then(Value::as_str)
            == Some(&format!("Bearer {token}")),
        "Claude MCP JSON Authorization header mismatch"
    );
    let mut out = BTreeMap::new();
    for (key, value) in headers_obj {
        if key == "Authorization" {
            continue;
        }
        let val = value
            .as_str()
            .with_context(|| format!("non-string header value for {key}"))?;
        out.insert(key.clone(), val.to_string());
    }
    Ok(out)
}

/// Builds the real HTTP headers emitted by `AgyDriver`'s static pre-registered MCP profile
/// (`bridge-dispatched` / `bridge-dispatched-edit`, without `X-Bridge-Dispatched-Run`).
fn build_agy_driver_headers(
    _hub_url: &str,
    _token: &str,
    profile: PermissionProfile,
    _run_id: &str,
) -> Result<BTreeMap<String, String>> {
    let caps = AgyDriver::new(None).capabilities();
    ensure!(
        !caps.enforces_strict_mcp_isolation
            && caps.max_supported_profile == PermissionProfile::WorktreeEdit,
        "AgyDriver capabilities drifted from static-MCP contract"
    );
    let settings = match profile {
        PermissionProfile::ReadReviewReply => {
            build_agy_read_only_settings_json(Path::new("/tmp/repo"))
        }
        PermissionProfile::WorktreeEdit => {
            build_agy_worktree_edit_settings_json(Path::new("/tmp/repo"))
        }
    };
    let expected_server = match profile {
        PermissionProfile::ReadReviewReply => "mcp(bridge-dispatched/*)",
        PermissionProfile::WorktreeEdit => "mcp(bridge-dispatched-edit/*)",
    };
    ensure!(
        settings.contains(expected_server),
        "AgyDriver settings JSON for {profile} must allow {expected_server}"
    );
    let mut out = BTreeMap::new();
    out.insert(DISPATCHED_SESSION_HEADER.to_string(), "1".to_string());
    out.insert(
        DISPATCHED_PROFILE_HEADER.to_string(),
        profile.as_str().to_string(),
    );
    Ok(out)
}

/// Exhaustive registry of per-harness E2E memory test cases.
///
/// Adding a new supported runtime to [`DriverRuntime`] without adding a matching E2E entry here
/// causes [`harness_registry_requires_e2e_memory_testcase_for_every_supported_harness`] to fail.
const HARNESS_MEMORY_E2E_REGISTRY: &[HarnessMemoryE2eSpec] = &[
    HarnessMemoryE2eSpec {
        runtime: DriverRuntime::Claude,
        build_dispatched_headers: build_claude_driver_headers,
    },
    HarnessMemoryE2eSpec {
        runtime: DriverRuntime::Agy,
        build_dispatched_headers: build_agy_driver_headers,
    },
];

// ---------------------------------------------------------------------------
// MCP & Dispatch Helpers
// ---------------------------------------------------------------------------

async fn initialize_mcp_session(
    server: &TestServer,
    token: &str,
    extra_headers: &BTreeMap<String, String>,
) -> Result<String> {
    let mut req = server
        .client
        .post(server.url("/mcp"))
        .bearer_auth(token)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "harness-e2e", "version": "1.0.0" }
            }
        }));
    for (k, v) in extra_headers {
        req = req.header(k.as_str(), v.as_str());
    }
    let resp = req.send().await?;
    ensure!(
        resp.status() == StatusCode::OK,
        "MCP initialize returned {}",
        resp.status()
    );
    let sid = resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .context("missing Mcp-Session-Id response header")?
        .to_string();
    Ok(sid)
}

async fn call_mcp_tool(
    server: &TestServer,
    token: &str,
    session_id: &str,
    extra_headers: &BTreeMap<String, String>,
    tool_name: &str,
    arguments: Value,
) -> Result<(bool, Value)> {
    let mut req = server
        .client
        .post(server.url("/mcp"))
        .bearer_auth(token)
        .header("Mcp-Session-Id", session_id);
    for (k, v) in extra_headers {
        req = req.header(k.as_str(), v.as_str());
    }
    let resp = req
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 42,
            "method": "tools/call",
            "params": {
                "name": tool_name,
                "arguments": arguments,
            }
        }))
        .send()
        .await?;
    ensure!(
        resp.status() == StatusCode::OK,
        "MCP tools/call {tool_name} HTTP {}",
        resp.status()
    );
    let body: Value = resp.json().await?;
    let is_error = body["result"]["isError"].as_bool().unwrap_or(false);
    let text = body["result"]["content"][0]["text"]
        .as_str()
        .with_context(|| format!("missing MCP content text for {tool_name}: {body}"))?;
    let parsed = serde_json::from_str::<Value>(text).unwrap_or_else(|_| Value::String(text.into()));
    Ok((is_error, parsed))
}

async fn seed_project(server: &TestServer, admin: &str, slug: &str) -> Result<()> {
    let resp = server
        .post_json(
            "/api/projects",
            Some(admin),
            json!({
                "slug": slug,
                "name": slug,
                "default_branch": "main",
            }),
        )
        .await?;
    ensure!(resp.status() == StatusCode::OK, "seed project {slug}");
    Ok(())
}

async fn register_agent(server: &TestServer, agent_id: &str, runtime: &str) -> Result<()> {
    server
        .store
        .register_agent(RegisterAgent {
            agent_id: agent_id.to_string(),
            display_name: agent_id.to_string(),
            model: format!("{runtime}-e2e"),
            environment: "harness-e2e".to_string(),
            capabilities: Vec::new(),
            avatar_url: None,
        })
        .await?;
    Ok(())
}

struct ClaimRunSpec<'a> {
    project_slug: &'a str,
    agent_id: &'a str,
    scope_key: &'a str,
    runtime: &'a str,
    profile: PermissionProfile,
    trigger_author_id: &'a str,
    trigger_author_role: AgentRole,
    trigger_source: MessageSource,
}

async fn claim_run(server: &TestServer, spec: ClaimRunSpec<'_>) -> Result<String> {
    let msg = server
        .store
        .post_message(PostMessage {
            project_slug: spec.project_slug.to_string(),
            channel: "general".to_string(),
            author_id: spec.trigger_author_id.to_string(),
            author_display: None,
            author_role: Some(spec.trigger_author_role),
            body: format!("@{} trigger {}", spec.agent_id, spec.scope_key),
            mentions: vec![spec.agent_id.to_string()],
            source: spec.trigger_source,
            external_ref: None,
        })
        .await?;
    let outcome = server
        .store
        .claim_dispatch(ClaimDispatch {
            agent_id: spec.agent_id.to_string(),
            project_slug: spec.project_slug.to_string(),
            scope_key: spec.scope_key.to_string(),
            reply_channel: "general".to_string(),
            runtime: spec.runtime.to_string(),
            cwd: "/tmp/work".to_string(),
            worktree_branch: Some(format!("bridge/{}/e2e", spec.agent_id)),
            permission_profile: spec.profile,
            preassigned_session_id: Some(format!("sess-{}", Uuid::new_v4())),
            trigger_seq: msg.seq,
            coalesced_seqs: vec![msg.seq],
            trigger_source: spec.trigger_source,
            trigger_author_id: spec.trigger_author_id.to_string(),
            trigger_author_role: Some(spec.trigger_author_role),
            worker_id: "harness-e2e-worker".to_string(),
            streams_events: false,
            force_rotate: false,
        })
        .await?;
    let run = outcome
        .run
        .with_context(|| format!("expected claimed run for {}", spec.scope_key))?;
    Ok(run.id)
}

async fn complete_run(server: &TestServer, run_id: &str) -> Result<()> {
    server
        .store
        .complete_dispatch_run(CompleteDispatchRun {
            run_id: run_id.to_string(),
            run_state: DispatchRunState::Succeeded,
            session_state: SessionState::Idle,
            session_id: None,
            clear_session_id: false,
            last_dispatched_seq: None,
            human_triggered: false,
            summary: Some("completed in harness E2E".to_string()),
            error: None,
            expected_agent_id: None,
            expected_worker_id: None,
            worktree_branch: None,
            usage: None,
        })
        .await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Gate 1: Registry Completeness & Real-Driver Header Parity
// ---------------------------------------------------------------------------

#[test]
fn harness_registry_requires_e2e_memory_testcase_for_every_supported_harness() -> Result<()> {
    let mut expected_runtimes = BTreeSet::new();
    for runtime in DriverRuntime::ALL {
        if *runtime == DriverRuntime::Mock {
            continue;
        }
        expected_runtimes.insert(runtime.as_str());
    }

    let registered_dispatch: BTreeSet<&str> = registered_dispatch_harnesses()
        .iter()
        .map(|d| d.runtime)
        .collect();
    let core_supported: BTreeSet<&str> = SUPPORTED_DISPATCH_HARNESSES
        .iter()
        .map(|d| d.runtime)
        .collect();
    assert_eq!(
        registered_dispatch, expected_runtimes,
        "bridge_dispatch::registered_dispatch_harnesses() drifted from DriverRuntime::ALL"
    );
    assert_eq!(
        core_supported, expected_runtimes,
        "bridge_core::SUPPORTED_DISPATCH_HARNESSES drifted from DriverRuntime::ALL"
    );

    let mut covered_runtimes = BTreeSet::new();
    for entry in HARNESS_MEMORY_E2E_REGISTRY {
        let rt = entry.runtime.as_str();
        assert!(
            entry.runtime != DriverRuntime::Mock,
            "HARNESS_MEMORY_E2E_REGISTRY must contain real dispatch harnesses, not Mock"
        );
        assert!(
            covered_runtimes.insert(rt),
            "duplicate harness '{rt}' in HARNESS_MEMORY_E2E_REGISTRY"
        );
        let desc = entry
            .runtime
            .harness_descriptor()
            .with_context(|| format!("missing HarnessDescriptor for '{rt}'"))?;

        for profile in [
            PermissionProfile::ReadReviewReply,
            PermissionProfile::WorktreeEdit,
        ] {
            let actual = (entry.build_dispatched_headers)(
                "http://127.0.0.1:7777",
                "tok-e2e",
                profile,
                "drun-e2e",
            )?;
            let expected: BTreeMap<String, String> = desc
                .dispatched_mcp_headers(profile, "drun-e2e")
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect();
            assert_eq!(
                actual, expected,
                "Harness '{rt}' real driver MCP headers drifted from HarnessDescriptor for {profile}"
            );
        }
    }

    let missing: Vec<&str> = expected_runtimes
        .difference(&covered_runtimes)
        .copied()
        .collect();
    assert!(
        missing.is_empty(),
        "Registered dispatch harness(es) {missing:?} are missing a full E2E memory testcase in \
         HARNESS_MEMORY_E2E_REGISTRY (crates/bridge-server/tests/harness_memory_e2e_tests.rs). \
         Add a HarnessMemoryE2eSpec with the driver's real MCP header builder."
    );
    assert_eq!(covered_runtimes, expected_runtimes);
    Ok(())
}

// ---------------------------------------------------------------------------
// Gate 2: Full Per-Harness E2E Memory & Authority Lifecycle
// ---------------------------------------------------------------------------

#[tokio::test]
async fn every_registered_harness_passes_full_memory_e2e_lifecycle() -> Result<()> {
    for entry in HARNESS_MEMORY_E2E_REGISTRY {
        run_full_memory_lifecycle_for_harness(entry)
            .await
            .with_context(|| format!("harness '{}' E2E memory lifecycle failed", entry.runtime))?;
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
async fn run_full_memory_lifecycle_for_harness(entry: &HarnessMemoryE2eSpec) -> Result<()> {
    let runtime = entry.runtime;
    let runtime_str = runtime.as_str();
    let desc = runtime
        .harness_descriptor()
        .with_context(|| format!("missing descriptor for {runtime_str}"))?;

    let server = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, admin_token) = server.mint_token("owner-admin", AgentRole::Admin).await?;
    let agent_id = format!("agent-{runtime_str}");
    let peer_agent_id = format!("peer-{runtime_str}");
    let (_, agent_token) = server.mint_token(&agent_id, AgentRole::Agent).await?;

    seed_project(&server, &admin_token, "alpha").await?;
    seed_project(&server, &admin_token, "beta").await?;
    register_agent(&server, &agent_id, runtime_str).await?;
    register_agent(&server, &peer_agent_id, runtime_str).await?;

    // Enable strict pin-approval policy on both projects to verify human-admin vs autonomous
    // pin governance end-to-end.
    for slug in ["alpha", "beta"] {
        let resp = server
            .patch_json(
                &format!("/api/projects/{slug}/memories/settings"),
                Some(&admin_token),
                json!({ "require_pin_approval": true }),
            )
            .await?;
        ensure!(
            resp.status() == StatusCode::OK,
            "enable require_pin_approval on {slug}: {}",
            resp.status()
        );
    }

    // =========================================================================
    // Phase 1: Active human-admin WorktreeEdit run (full memory + config + orchestrator)
    // =========================================================================
    let admin_run_id = claim_run(
        &server,
        ClaimRunSpec {
            project_slug: "alpha",
            agent_id: &agent_id,
            scope_key: "item:harness-admin-1",
            runtime: runtime_str,
            profile: PermissionProfile::WorktreeEdit,
            trigger_author_id: "owner-admin",
            trigger_author_role: AgentRole::Admin,
            trigger_source: MessageSource::Web,
        },
    )
    .await?;

    let headers = (entry.build_dispatched_headers)(
        &server.base_url,
        &agent_token,
        PermissionProfile::WorktreeEdit,
        &admin_run_id,
    )?;
    let session_id = initialize_mcp_session(&server, &agent_token, &headers).await?;

    // 1a. Remember ambient memory with explicit `project`.
    let (is_err, remembered) = call_mcp_tool(
        &server,
        &agent_token,
        &session_id,
        &headers,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": format!("{runtime_str} explicit project fact"),
            "body": "Always pass explicit workspace flags during hermetic builds.",
            "recall": "ambient",
            "kind": "workflow",
            "concepts": ["builds", runtime_str],
            "triggers": ["hermetic builds"]
        }),
    )
    .await?;
    ensure!(
        !is_err,
        "[{runtime_str}] bridge_memory_remember (explicit project) failed: {remembered}"
    );
    let mem_id = remembered["memory"]["id"]
        .as_str()
        .context("remembered memory id")?
        .to_string();
    ensure!(
        remembered["memory"]["confidence"] == "confirmed",
        "[{runtime_str}] human-admin turn remember should be confirmed: {remembered}"
    );

    // 1b. Remember ambient memory with OMITTED `project` (inferred from active run).
    let (is_err, inferred_mem) = call_mcp_tool(
        &server,
        &agent_token,
        &session_id,
        &headers,
        "bridge_memory_remember",
        json!({
            "title": format!("{runtime_str} inferred project fact"),
            "body": "Project slug should infer cleanly from the active dispatched run.",
            "recall": "ambient",
            "concepts": ["inference", runtime_str]
        }),
    )
    .await?;
    ensure!(
        !is_err,
        "[{runtime_str}] bridge_memory_remember (omitted project) failed: {inferred_mem}"
    );
    ensure!(
        inferred_mem["memory"]["project_slug"] == "alpha",
        "[{runtime_str}] omitted project should infer 'alpha': {inferred_mem}"
    );

    // 1c. Read / Search / Index round-trip.
    let (is_err, search_res) = call_mcp_tool(
        &server,
        &agent_token,
        &session_id,
        &headers,
        "bridge_memory_search",
        json!({ "project": "alpha", "query": "hermetic builds" }),
    )
    .await?;
    ensure!(
        !is_err && search_res["count"].as_u64().unwrap_or(0) >= 1,
        "[{runtime_str}] bridge_memory_search failed: {search_res}"
    );

    let (is_err, get_res) = call_mcp_tool(
        &server,
        &agent_token,
        &session_id,
        &headers,
        "bridge_memory_get",
        json!({ "id": mem_id }),
    )
    .await?;
    ensure!(
        !is_err && get_res["memory"]["id"] == mem_id,
        "[{runtime_str}] bridge_memory_get failed: {get_res}"
    );

    let (is_err, index_res) = call_mcp_tool(
        &server,
        &agent_token,
        &session_id,
        &headers,
        "bridge_memory_index",
        json!({ "project": "alpha" }),
    )
    .await?;
    ensure!(
        !is_err && index_res["total"].as_u64().unwrap_or(0) >= 2,
        "[{runtime_str}] bridge_memory_index failed: {index_res}"
    );

    // 1d. Update memory.
    let (is_err, updated_res) = call_mcp_tool(
        &server,
        &agent_token,
        &session_id,
        &headers,
        "bridge_memory_update",
        json!({
            "id": mem_id,
            "body": "Always pass explicit workspace flags and verify clean exit codes.",
            "concepts": ["builds", "verification", runtime_str]
        }),
    )
    .await?;
    ensure!(
        !is_err,
        "[{runtime_str}] bridge_memory_update failed: {updated_res}"
    );

    // 1e. Direct pinned memory succeeds during human-admin turn even when require_pin_approval=true.
    let (is_err, pinned_res) = call_mcp_tool(
        &server,
        &agent_token,
        &session_id,
        &headers,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": format!("{runtime_str} pinned rule"),
            "body": "Never bypass CI verification before merging.",
            "recall": "pinned",
            "concepts": ["ci"]
        }),
    )
    .await?;
    ensure!(
        !is_err,
        "[{runtime_str}] bridge_memory_remember (pinned human-admin) failed: {pinned_res}"
    );
    ensure!(
        pinned_res["memory"]["recall"] == "pinned" && pinned_res["status"] == "created",
        "[{runtime_str}] human-admin turn should pin directly: {pinned_res}"
    );

    // 1f. Living checkpoint write.
    let (is_err, cp_res) = call_mcp_tool(
        &server,
        &agent_token,
        &session_id,
        &headers,
        "bridge_memory_checkpoint",
        json!({
            "project": "alpha",
            "workstream": format!("{runtime_str}-e2e-checkpoint"),
            "title": format!("{runtime_str} checkpoint"),
            "goal": "Verify per-harness checkpoint persistence",
            "current_state": "All memory tools passing",
            "key_decisions": ["Use registry-enforced harness E2E gate"],
            "touched_files": ["crates/bridge-core/src/harnesses.rs"],
            "next_steps": ["Promote debugging playbook to skill"]
        }),
    )
    .await?;
    ensure!(
        !is_err,
        "[{runtime_str}] bridge_memory_checkpoint failed: {cp_res}"
    );

    // 1g. Playbook + promote to admin-managed triggered skill.
    let (is_err, pb_res) = call_mcp_tool(
        &server,
        &agent_token,
        &session_id,
        &headers,
        "bridge_memory_checkpoint",
        json!({
            "project": "alpha",
            "kind": "playbook",
            "workstream": format!("{runtime_str}-debug-playbook"),
            "title": format!("{runtime_str} debug playbook"),
            "symptom": "Static MCP harness receives forbidden on memory write",
            "root_cause": "Missing X-Bridge-Dispatched-Run header rejected static-MCP runtime",
            "diagnostic_steps": ["Inspect active worktree_edit dispatch runs"],
            "fix_pattern": "Resolve active static-MCP run via harness registry",
            "regression_tests": ["cargo test -p bridge-server --test harness_memory_e2e_tests"]
        }),
    )
    .await?;
    ensure!(
        !is_err,
        "[{runtime_str}] bridge_memory_checkpoint (playbook) failed: {pb_res}"
    );
    let pb_id = pb_res["memory"]["id"]
        .as_str()
        .context("playbook memory id")?
        .to_string();

    let (is_err, promote_res) = call_mcp_tool(
        &server,
        &agent_token,
        &session_id,
        &headers,
        "bridge_skill_promote_from_playbook",
        json!({
            "project": "alpha",
            "memory_id": pb_id
        }),
    )
    .await?;
    ensure!(
        !is_err,
        "[{runtime_str}] bridge_skill_promote_from_playbook failed: {promote_res}"
    );
    ensure!(
        promote_res["mode"] == "scaffold"
            && promote_res["markdown"]
                .as_str()
                .is_some_and(|m| m.contains("schema: bridge-skill/v2")),
        "[{runtime_str}] expected scaffold markdown on promote: {promote_res}"
    );

    // 1h. Forget memory.
    let (is_err, forget_res) = call_mcp_tool(
        &server,
        &agent_token,
        &session_id,
        &headers,
        "bridge_memory_forget",
        json!({ "id": mem_id }),
    )
    .await?;
    ensure!(
        !is_err,
        "[{runtime_str}] bridge_memory_forget failed: {forget_res}"
    );

    // 1i. Config authority & orchestrator tools also succeed for every registered harness on an
    //     active human-admin WorktreeEdit run.
    let (is_err, skill_res) = call_mcp_tool(
        &server,
        &agent_token,
        &session_id,
        &headers,
        "bridge_skill_create",
        json!({
            "project": "alpha",
            "name": format!("{runtime_str}-e2e-skill"),
            "description": "Verify owner config authority per harness",
            "body": "Run tests before opening a PR."
        }),
    )
    .await?;
    ensure!(
        !is_err,
        "[{runtime_str}] bridge_skill_create failed on human-admin run: {skill_res}"
    );

    let (is_err, autopilot_res) = call_mcp_tool(
        &server,
        &agent_token,
        &session_id,
        &headers,
        "bridge_autopilot_create",
        json!({
            "project": "alpha",
            "name": format!("{runtime_str} checks watcher"),
            "trigger": "checks_failed",
            "action": "post_wakeup",
            "target_agent": agent_id
        }),
    )
    .await?;
    ensure!(
        !is_err,
        "[{runtime_str}] bridge_autopilot_create failed on human-admin run: {autopilot_res}"
    );

    let (is_err, subagent_res) = call_mcp_tool(
        &server,
        &agent_token,
        &session_id,
        &headers,
        "bridge_subagent_spawn",
        json!({
            "project": "alpha",
            "target_agent_id": peer_agent_id,
            "prompt": "Verify read-only helper task"
        }),
    )
    .await?;
    ensure!(
        !is_err,
        "[{runtime_str}] bridge_subagent_spawn failed on human-admin run: {subagent_res}"
    );

    // 1j. Cross-project guard while holding an active `alpha` run.
    let (cross_err, cross_val) = call_mcp_tool(
        &server,
        &agent_token,
        &session_id,
        &headers,
        "bridge_memory_remember",
        json!({
            "project": "beta",
            "title": format!("{runtime_str} cross-project pin attempt"),
            "body": "Cross-project write must never inherit alpha human-admin authority.",
            "recall": "pinned"
        }),
    )
    .await?;
    if desc.uses_static_mcp_config() {
        ensure!(
            cross_err && cross_val["code"] == "forbidden",
            "[{runtime_str}] static-MCP cross-project write must fail closed: {cross_val}"
        );
    } else {
        ensure!(
            !cross_err && cross_val["status"] == "staged_for_pin_approval",
            "[{runtime_str}] dynamic-MCP cross-project pin must not inherit alpha admin privilege: {cross_val}"
        );
    }

    // 1k. ReadReviewReply profile MUST fail closed even while an active WorktreeEdit run exists.
    let ro_headers = (entry.build_dispatched_headers)(
        &server.base_url,
        &agent_token,
        PermissionProfile::ReadReviewReply,
        &admin_run_id,
    )?;
    let (ro_err, ro_val) = call_mcp_tool(
        &server,
        &agent_token,
        &session_id,
        &ro_headers,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "read-only profile blocked",
            "body": "Read-only dispatched sessions may never write memories."
        }),
    )
    .await?;
    ensure!(
        ro_err && ro_val["code"] == "forbidden",
        "[{runtime_str}] ReadReviewReply profile must fail closed on write: {ro_val}"
    );

    // 1l. Dynamic-MCP harnesses omitting X-Bridge-Dispatched-Run MUST still fail closed!
    if desc.mcp_header_mode == HarnessMcpHeaderMode::DynamicPerRunConfig {
        let mut stripped_headers = headers.clone();
        stripped_headers.remove(DISPATCHED_RUN_HEADER);
        let (strip_err, strip_val) = call_mcp_tool(
            &server,
            &agent_token,
            &session_id,
            &stripped_headers,
            "bridge_memory_remember",
            json!({
                "project": "alpha",
                "title": "missing run header on dynamic harness",
                "body": "Dynamic-MCP harnesses must fail closed if X-Bridge-Dispatched-Run is missing."
            }),
        )
        .await?;
        ensure!(
            strip_err && strip_val["code"] == "forbidden",
            "[{runtime_str}] dynamic-MCP harness omitting {DISPATCHED_RUN_HEADER} must fail closed: {strip_val}"
        );
    }

    // 1m. Static-MCP concurrent-run strict intersection invariants.
    if desc.uses_static_mcp_config() {
        // Concurrent autonomous run on alpha downgrades human-admin authority (pinned stages,
        // owner config & orchestrator fail closed), while ambient write still succeeds.
        let auto_concurrent_id = claim_run(
            &server,
            ClaimRunSpec {
                project_slug: "alpha",
                agent_id: &agent_id,
                scope_key: "item:harness-concurrent-auto",
                runtime: runtime_str,
                profile: PermissionProfile::WorktreeEdit,
                trigger_author_id: &peer_agent_id,
                trigger_author_role: AgentRole::Agent,
                trigger_source: MessageSource::Web,
            },
        )
        .await?;

        let (pin_err, pin_val) = call_mcp_tool(
            &server,
            &agent_token,
            &session_id,
            &headers,
            "bridge_memory_remember",
            json!({
                "project": "alpha",
                "title": "concurrent auto downgrades pin",
                "body": "Must stage for pin approval when a non-admin run is concurrent.",
                "recall": "pinned"
            }),
        )
        .await?;
        ensure!(
            !pin_err
                && pin_val["status"] == "staged_for_pin_approval"
                && pin_val["memory"]["recall"] == "hidden",
            "[{runtime_str}] concurrent autonomous run must downgrade pin to staged: {pin_val}"
        );

        let (skill_err, skill_val) = call_mcp_tool(
            &server,
            &agent_token,
            &session_id,
            &headers,
            "bridge_skill_create",
            json!({
                "project": "alpha",
                "name": "concurrent-blocked-skill",
                "description": "Blocked when autonomous run is active",
                "body": "Should be forbidden."
            }),
        )
        .await?;
        ensure!(
            skill_err && skill_val["code"] == "forbidden",
            "[{runtime_str}] concurrent autonomous run must fail closed on owner skill create: {skill_val}"
        );

        // Concurrent untrusted Discord run on alpha blocks ALL memory writes (fail-closed!).
        let discord_concurrent_id = claim_run(
            &server,
            ClaimRunSpec {
                project_slug: "alpha",
                agent_id: &agent_id,
                scope_key: "item:harness-concurrent-discord",
                runtime: runtime_str,
                profile: PermissionProfile::WorktreeEdit,
                trigger_author_id: "discord-user",
                trigger_author_role: AgentRole::Admin,
                trigger_source: MessageSource::Discord,
            },
        )
        .await?;

        let (disc_err, disc_val) = call_mcp_tool(
            &server,
            &agent_token,
            &session_id,
            &headers,
            "bridge_memory_remember",
            json!({
                "project": "alpha",
                "title": "concurrent discord must fail closed",
                "body": "Untrusted Discord run must block ambient memory writes too."
            }),
        )
        .await?;
        ensure!(
            disc_err && disc_val["code"] == "forbidden",
            "[{runtime_str}] concurrent Discord run must fail closed: {disc_val}"
        );

        complete_run(&server, &discord_concurrent_id).await?;
        complete_run(&server, &auto_concurrent_id).await?;
    }

    // Complete the human-admin run -> zero active runs MUST now fail closed!
    complete_run(&server, &admin_run_id).await?;

    let (closed_err, closed_val) = call_mcp_tool(
        &server,
        &agent_token,
        &session_id,
        &headers,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "completed run blocked",
            "body": "No active dispatch run should fail closed."
        }),
    )
    .await?;
    ensure!(
        closed_err && closed_val["code"] == "forbidden",
        "[{runtime_str}] completed/zero active runs must fail closed: {closed_val}"
    );

    // =========================================================================
    // Phase 2: Autonomous (non-admin) WorktreeEdit run
    // =========================================================================
    let auto_run_id = claim_run(
        &server,
        ClaimRunSpec {
            project_slug: "alpha",
            agent_id: &agent_id,
            scope_key: "item:harness-auto-1",
            runtime: runtime_str,
            profile: PermissionProfile::WorktreeEdit,
            trigger_author_id: &peer_agent_id,
            trigger_author_role: AgentRole::Agent,
            trigger_source: MessageSource::Web,
        },
    )
    .await?;
    let auto_headers = (entry.build_dispatched_headers)(
        &server.base_url,
        &agent_token,
        PermissionProfile::WorktreeEdit,
        &auto_run_id,
    )?;

    let (amb_err, amb_val) = call_mcp_tool(
        &server,
        &agent_token,
        &session_id,
        &auto_headers,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": format!("{runtime_str} autonomous ambient note"),
            "body": "Autonomous turn stores ambient knowledge as inferred.",
            "recall": "ambient"
        }),
    )
    .await?;
    ensure!(
        !amb_err && amb_val["memory"]["confidence"] == "inferred",
        "[{runtime_str}] autonomous ambient remember failed: {amb_val}"
    );

    let (staged_err, staged_val) = call_mcp_tool(
        &server,
        &agent_token,
        &session_id,
        &auto_headers,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": format!("{runtime_str} autonomous pin proposal"),
            "body": "Autonomous pin request must stage for admin review.",
            "recall": "pinned"
        }),
    )
    .await?;
    ensure!(
        !staged_err
            && staged_val["status"] == "staged_for_pin_approval"
            && staged_val["memory"]["recall"] == "hidden"
            && staged_val["memory"]["confidence"] == "needs_review",
        "[{runtime_str}] autonomous pin proposal must stage as hidden/needs_review: {staged_val}"
    );
    complete_run(&server, &auto_run_id).await?;

    // =========================================================================
    // Phase 3: Untrusted Discord-triggered WorktreeEdit run MUST fail closed
    // =========================================================================
    let discord_run_id = claim_run(
        &server,
        ClaimRunSpec {
            project_slug: "alpha",
            agent_id: &agent_id,
            scope_key: "item:harness-discord-1",
            runtime: runtime_str,
            profile: PermissionProfile::WorktreeEdit,
            trigger_author_id: "discord-user",
            trigger_author_role: AgentRole::Admin,
            trigger_source: MessageSource::Discord,
        },
    )
    .await?;
    let discord_headers = (entry.build_dispatched_headers)(
        &server.base_url,
        &agent_token,
        PermissionProfile::WorktreeEdit,
        &discord_run_id,
    )?;

    let (untrusted_err, untrusted_val) = call_mcp_tool(
        &server,
        &agent_token,
        &session_id,
        &discord_headers,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "untrusted discord memory",
            "body": "Must be blocked to prevent memory poisoning."
        }),
    )
    .await?;
    ensure!(
        untrusted_err && untrusted_val["code"] == "forbidden",
        "[{runtime_str}] Discord-triggered run must fail closed on memory write: {untrusted_val}"
    );
    complete_run(&server, &discord_run_id).await?;

    Ok(())
}
