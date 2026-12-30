//! End-to-end tests for Bridge's Orchestrator MCP Control Layer, `/api/subagents/*` REST routes,
//! bootstrap `subagents`, `GitHubBridgeHooks` build-lease & target-validation wiring, and
//! `DispatcherRunner` cross-model subagent execution.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use bridge_core::{
    AgentRole, CreateSubagentTask, CreateToken, DISPATCHED_PROFILE_HEADER, DISPATCHED_RUN_HEADER,
    DISPATCHED_SESSION_HEADER, MemberRole, MessageSource, PermissionProfile, PostMessage,
    RegisterAgent, RunEventData, RunEventInput, SubagentStatus, SubagentTask, SubagentWorktreeMode,
    UpdateSubagentTask,
};
use bridge_dispatch::{
    AgentDispatchConfig, AgentDriver, DispatchConfig, DispatcherRunner, DriverRuntime, MockDriver,
    ProjectDispatchConfig, RunOptions,
};
use bridge_server::{AuthConfig, BuildLeaseService};
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::task::JoinHandle;

use crate::common::TestServer;

/// Hermetic temporary git repository + isolated worktree root cleaned up on drop.
struct TempGitRepo {
    base: PathBuf,
    repo: PathBuf,
    worktrees: PathBuf,
}

impl TempGitRepo {
    fn create(tag: &str) -> Result<Self> {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let base = std::env::temp_dir().join(format!(
            "bridge-orch-e2e-{tag}-{}-{nonce}",
            std::process::id()
        ));
        let repo = base.join("repo");
        let worktrees = base.join("worktrees");
        std::fs::create_dir_all(&repo)?;
        std::fs::write(repo.join("README.md"), "# Orchestrator E2E Repo\n")?;
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.name", "Bridge E2E"][..],
            &["config", "user.email", "e2e@example.invalid"][..],
            &["add", "README.md"][..],
            &["commit", "-q", "-m", "initial commit"][..],
        ] {
            let st = Command::new("git").args(args).current_dir(&repo).status()?;
            ensure!(st.success(), "git {args:?} failed");
        }
        Ok(Self {
            base,
            repo,
            worktrees,
        })
    }
}

impl Drop for TempGitRepo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

struct ClaimSpec<'a> {
    agent_token: &'a str,
    agent_id: &'a str,
    project: &'a str,
    scope: &'a str,
    trigger_author: &'a str,
    trigger_role: AgentRole,
    trigger_source: MessageSource,
}

fn mock_agent_cfg(agent_id: &str, enabled: bool, allowed_projects: &[&str]) -> AgentDispatchConfig {
    AgentDispatchConfig {
        agent_id: agent_id.to_string(),
        display_name: None,
        runtime: DriverRuntime::Mock,
        enabled,
        binary: None,
        token_file: None,
        allowed_projects: allowed_projects.iter().map(ToString::to_string).collect(),
        permission_profile: PermissionProfile::WorktreeEdit,
        model: None,
        max_concurrent: 2,
        turn_timeout_secs: 60,
        daily_turn_cap: 50,
        rotate_after_turns: 25,
        rotate_after_idle_secs: 14_400,
        max_agent_bounces: 4,
        allowed_tools: Vec::new(),
        extra_args: Vec::new(),
    }
}

fn make_dispatch_config(hub_url: &str, repo: &Path, project_slug: &str) -> DispatchConfig {
    let mut projects = BTreeMap::new();
    projects.insert(
        project_slug.to_string(),
        ProjectDispatchConfig {
            enabled: true,
            cwd: repo.to_path_buf(),
            allow_agent_worktree_edit: true,
            allow_approval_gated_merge: false,
            lead_agent: None,
            ..ProjectDispatchConfig::default()
        },
    );
    DispatchConfig {
        enabled: true,
        hub_url: hub_url.to_string(),
        worker_id: Some("orch-e2e-worker".to_string()),
        token_file: None,
        poll_interval_secs: 5,
        waiter_grace_secs: 120,
        projects,
        agents: vec![
            mock_agent_cfg("opus-mac", true, &[project_slug]),
            mock_agent_cfg("neon-mac", true, &[project_slug]),
            mock_agent_cfg("disabled-bot", false, &[project_slug]),
            mock_agent_cfg("other-proj-bot", true, &["beta"]),
        ],
    }
}

async fn seed_project_and_agents(srv: &TestServer, admin: &str, slug: &str) -> Result<()> {
    let resp = srv
        .post_json(
            "/api/projects",
            Some(admin),
            json!({ "slug": slug, "name": slug, "default_branch": "main" }),
        )
        .await?;
    ensure!(resp.status() == StatusCode::OK, "seed project {slug}");
    for agent_id in ["neon-mac", "opus-mac"] {
        srv.store
            .register_agent(RegisterAgent {
                agent_id: agent_id.to_string(),
                display_name: agent_id.to_string(),
                model: "mock-v1".to_string(),
                environment: "test".to_string(),
                capabilities: Vec::new(),
                avatar_url: None,
            })
            .await?;
    }
    Ok(())
}

async fn create_sample_subagent(
    srv: &TestServer,
    role: Option<&str>,
    prompt: &str,
) -> Result<SubagentTask> {
    Ok(srv
        .store
        .create_subagent(CreateSubagentTask {
            id: None,
            project_slug: "alpha".to_string(),
            parent_run_id: None,
            parent_agent_id: "neon-mac".to_string(),
            parent_item_id: None,
            target_agent_id: "opus-mac".to_string(),
            role: role.map(ToString::to_string),
            prompt: prompt.to_string(),
            worktree_mode: SubagentWorktreeMode::ReadOnly,
            model_override: None,
            effort: None,
            depth: 1,
        })
        .await?)
}

async fn seed_contributor_member(srv: &TestServer, project: &str) -> Result<String> {
    let member = srv.store.create_member("Sam").await?;
    srv.store
        .set_project_membership(&member.id, project, MemberRole::Contributor)
        .await?;
    let tok = srv
        .store
        .create_member_token(
            &member.id,
            CreateToken {
                name: "sam".to_string(),
                agent_id: "sam".to_string(),
                role: AgentRole::Agent,
                model: None,
            },
        )
        .await?;
    Ok(tok.plaintext)
}

async fn call_mcp_with_headers(
    srv: &TestServer,
    token: &str,
    session_id: &str,
    dispatched: Option<(Option<&str>, &str)>,
    name: &str,
    arguments: Value,
) -> Result<(bool, Value)> {
    let mut req = srv
        .client
        .post(srv.url("/mcp"))
        .bearer_auth(token)
        .header("Mcp-Session-Id", session_id);
    if let Some((run_id, profile)) = dispatched {
        req = req
            .header(DISPATCHED_SESSION_HEADER, "1")
            .header(DISPATCHED_PROFILE_HEADER, profile);
        if let Some(rid) = run_id {
            req = req.header(DISPATCHED_RUN_HEADER, rid);
        }
    }
    let resp = req
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        }))
        .send()
        .await?;
    ensure!(
        resp.status() == StatusCode::OK,
        "MCP HTTP {}",
        resp.status()
    );
    let body: Value = resp.json().await?;
    let is_error = body["result"]["isError"].as_bool().unwrap_or(false);
    let text = body["result"]["content"][0]["text"]
        .as_str()
        .with_context(|| format!("missing MCP content text in {body}"))?;
    let parsed = serde_json::from_str::<Value>(text).unwrap_or_else(|_| Value::String(text.into()));
    Ok((is_error, parsed))
}

fn spawn_mcp_subagent_wait(
    srv: &TestServer,
    token: &str,
    session_id: &str,
    subagent_id: &str,
) -> JoinHandle<Result<Value>> {
    let client = srv.client.clone();
    let url = srv.url("/mcp");
    let tok = token.to_string();
    let sid = session_id.to_string();
    let sub_id = subagent_id.to_string();
    tokio::spawn(async move {
        let resp = client
            .post(url)
            .bearer_auth(tok)
            .header("Mcp-Session-Id", sid)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 22,
                "method": "tools/call",
                "params": {
                    "name": "bridge_subagent_wait",
                    "arguments": { "subagent_ids": [sub_id], "timeout_secs": 15 }
                }
            }))
            .send()
            .await?;
        ensure!(resp.status() == StatusCode::OK);
        let body: Value = resp.json().await?;
        let text = body["result"]["content"][0]["text"]
            .as_str()
            .context("wait text")?;
        Ok(serde_json::from_str(text)?)
    })
}

async fn claim_run(srv: &TestServer, spec: ClaimSpec<'_>) -> Result<String> {
    let msg = srv
        .store
        .post_message(PostMessage {
            project_slug: spec.project.to_string(),
            channel: "general".to_string(),
            author_id: spec.trigger_author.to_string(),
            author_display: None,
            author_role: Some(spec.trigger_role),
            body: format!("@{} run task on {}", spec.agent_id, spec.scope),
            mentions: vec![spec.agent_id.to_string()],
            source: spec.trigger_source,
            external_ref: None,
        })
        .await?;
    let claimed = srv
        .post_expect_json(
            "/api/dispatch/claim",
            Some(spec.agent_token),
            json!({
                "agent_id": spec.agent_id,
                "project_slug": spec.project,
                "scope_key": spec.scope,
                "reply_channel": "general",
                "runtime": "mock",
                "cwd": "/tmp/work",
                "permission_profile": "worktree_edit",
                "trigger_seq": msg.seq,
                "trigger_source": spec.trigger_source,
                "trigger_author_id": spec.trigger_author,
                "trigger_author_role": spec.trigger_role,
                "worker_id": "orch-e2e-worker",
                "streams_events": true
            }),
            StatusCode::OK,
        )
        .await?;
    ensure!(claimed["claimed"] == true, "claim failed: {claimed}");
    Ok(claimed["run"]["id"]
        .as_str()
        .context("missing run.id")?
        .to_string())
}

fn build_runner(
    hub_url: &str,
    repo: &TempGitRepo,
    admin_tok: &str,
    opus_tok: &str,
    neon_tok: &str,
    opus_mock: Arc<MockDriver>,
) -> Result<DispatcherRunner> {
    let cfg = make_dispatch_config(hub_url, &repo.repo, "alpha");
    let mut drivers: BTreeMap<String, Arc<dyn AgentDriver>> = BTreeMap::new();
    drivers.insert("opus-mac".to_string(), opus_mock as Arc<dyn AgentDriver>);
    drivers.insert(
        "neon-mac".to_string(),
        Arc::new(MockDriver::new(true)) as Arc<dyn AgentDriver>,
    );
    let mut tokens = BTreeMap::new();
    tokens.insert("opus-mac".to_string(), opus_tok.to_string());
    tokens.insert("neon-mac".to_string(), neon_tok.to_string());
    Ok(
        DispatcherRunner::with_tokens_and_drivers(cfg, admin_tok, &tokens, &drivers, false)?
            .with_worktree_root(repo.worktrees.clone()),
    )
}

async fn run_once(runner: &DispatcherRunner) -> Result<()> {
    runner
        .run(RunOptions {
            dry_run: false,
            once: true,
            since_seq: Some(0),
        })
        .await?;
    Ok(())
}

async fn seed_active_and_queued_leases(
    srv: &TestServer,
    neon: &str,
    opus: &str,
) -> Result<(String, String)> {
    let active = srv
        .post_expect_json(
            "/api/leases/acquire",
            Some(neon),
            json!({ "project_slug": "alpha", "holder": "neon-mac", "label": "cargo test", "units": 4 }),
            StatusCode::OK,
        )
        .await?;
    ensure!(active["status"] == "granted");
    let queued = srv
        .post_expect_json(
            "/api/leases/acquire",
            Some(opus),
            json!({ "project_slug": "alpha", "holder": "opus-mac", "label": "cargo clippy", "units": 4 }),
            StatusCode::OK,
        )
        .await?;
    ensure!(queued["status"] == "queued");
    Ok((
        active["lease_id"].as_str().context("active id")?.into(),
        queued["lease_id"].as_str().context("queued id")?.into(),
    ))
}

async fn assert_observability_tools(srv: &TestServer, neon: &str, sub_id: &str) -> Result<()> {
    let sid = srv.mcp_initialize(neon).await?;
    let runs = srv
        .mcp_tool_call(
            neon,
            &sid,
            1,
            "bridge_runs_list",
            json!({ "project_slug": "alpha" }),
        )
        .await?;
    assert_eq!(runs["count"], 1);
    let run_id = runs["runs"][0]["id"].as_str().context("run id")?;

    let inspected = srv
        .mcp_tool_call(
            neon,
            &sid,
            2,
            "bridge_run_inspect",
            json!({ "run_id": run_id, "tail_events": 10 }),
        )
        .await?;
    assert_eq!(inspected["run"]["id"], run_id);
    assert!(
        inspected["events"]
            .as_array()
            .is_some_and(|e| !e.is_empty())
    );

    let sessions = srv
        .mcp_tool_call(
            neon,
            &sid,
            3,
            "bridge_sessions_list",
            json!({ "project_slug": "alpha" }),
        )
        .await?;
    assert_eq!(sessions["count"], 1);
    assert_eq!(sessions["sessions"][0]["agent_id"], "opus-mac");

    let lease_snap = srv
        .mcp_tool_call(neon, &sid, 4, "bridge_leases_status", json!({}))
        .await?;
    assert_eq!(lease_snap["pool_capacity"], 4);
    assert_eq!(lease_snap["used_units"], 4);
    assert_eq!(lease_snap["active"].as_array().map(Vec::len), Some(1));
    assert_eq!(lease_snap["queued"].as_array().map(Vec::len), Some(1));

    let sub_list = srv
        .mcp_tool_call(
            neon,
            &sid,
            5,
            "bridge_subagent_status",
            json!({ "project_slug": "alpha" }),
        )
        .await?;
    assert_eq!(sub_list["count"], 1);
    assert_eq!(sub_list["subagents"][0]["id"], sub_id);
    let sub_detail = srv
        .mcp_tool_call(
            neon,
            &sid,
            6,
            "bridge_subagent_status",
            json!({ "subagent_id": sub_id }),
        )
        .await?;
    assert_eq!(sub_detail["subagent"]["id"], sub_id);
    assert!(sub_detail["messages"].is_array());
    Ok(())
}

#[tokio::test]
async fn observability_tools_read_runs_events_sessions_leases_and_subagents() -> Result<()> {
    let repo = TempGitRepo::create("obs")?;
    let leases = Arc::new(BuildLeaseService::new_for_test(4, 15.0, 0.0));
    let srv = TestServer::spawn_with(AuthConfig::fail_closed(), Vec::new(), move |state| {
        state.with_build_leases(leases)
    })
    .await?;
    let (_, admin) = srv.mint_token("owner", AgentRole::Admin).await?;
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    seed_project_and_agents(&srv, &admin, "alpha").await?;

    let runner = build_runner(
        &srv.base_url,
        &repo,
        &admin,
        &opus,
        &neon,
        Arc::new(MockDriver::new(true)),
    )?;
    srv.store
        .post_message(PostMessage {
            project_slug: "alpha".to_string(),
            channel: "general".to_string(),
            author_id: "owner".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: "@opus-mac inspect status".to_string(),
            mentions: vec!["opus-mac".to_string()],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?;
    run_once(&runner).await?;
    let _ = seed_active_and_queued_leases(&srv, &neon, &opus).await?;
    let sub = create_sample_subagent(&srv, Some("Auditor"), "Audit error paths").await?;

    assert_observability_tools(&srv, &neon, &sub.id).await
}

#[tokio::test]
async fn cross_model_subagent_spawn_dispatch_wait_and_bootstrap() -> Result<()> {
    let repo = TempGitRepo::create("spawn-wait")?;
    let srv = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, admin) = srv.mint_token("owner", AgentRole::Admin).await?;
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    seed_project_and_agents(&srv, &admin, "alpha").await?;

    let opus_mock = Arc::new(MockDriver::new(true));
    let runner = build_runner(
        &srv.base_url,
        &repo,
        &admin,
        &opus,
        &neon,
        Arc::clone(&opus_mock),
    )?;
    srv.dispatch_baseline.set_reloader(runner.reloader());
    let parent_run_id = claim_run(
        &srv,
        ClaimSpec {
            agent_token: &neon,
            agent_id: "neon-mac",
            project: "alpha",
            scope: "channel:general",
            trigger_author: "owner",
            trigger_role: AgentRole::Admin,
            trigger_source: MessageSource::Web,
        },
    )
    .await?;
    let mut sse = srv.open_sse("/api/events?project=alpha", &admin).await?;

    let sid = srv.mcp_initialize(&neon).await?;
    let (is_err, spawned) = call_mcp_with_headers(
        &srv,
        &neon,
        &sid,
        Some((Some(&parent_run_id), "worktree_edit")),
        "bridge_subagent_spawn",
        json!({
            "project_slug": "alpha",
            "target_agent_id": "opus-mac",
            "role": "Test Engineer",
            "prompt": "Write unit tests for parser",
            "worktree_mode": "isolated",
            "model_override": "claude-opus-4-6",
            "effort": "high"
        }),
    )
    .await?;
    ensure!(!is_err, "spawn failed: {spawned}");
    let sub_id = spawned["subagent"]["id"]
        .as_str()
        .context("subagent id")?
        .to_string();
    assert_eq!(spawned["subagent"]["status"], "queued");
    assert_eq!(spawned["subagent"]["parent_run_id"], parent_run_id);

    let detail = srv
        .get_json(&format!("/api/subagents/{sub_id}"), Some(&opus))
        .await?;
    assert_eq!(detail["subagent"]["id"], sub_id);
    assert_eq!(
        srv.get_status("/api/subagents/sub-missing", Some(&opus))
            .await?,
        StatusCode::NOT_FOUND
    );

    let wait_task = spawn_mcp_subagent_wait(&srv, &neon, &sid, &sub_id);
    tokio::time::sleep(Duration::from_millis(60)).await;
    run_once(&runner).await?;

    let wait_result = tokio::time::timeout(Duration::from_secs(5), wait_task).await???;
    assert_eq!(wait_result["ready"], true);
    assert_eq!(wait_result["timed_out"], false);
    assert_eq!(wait_result["subagents"][0]["status"], "completed");
    assert!(
        wait_result["subagents"][0]["result_summary"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );

    let calls = opus_mock.recorded_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].scope_key, format!("subagent:{sub_id}"));
    assert_eq!(calls[0].permission_profile, PermissionProfile::WorktreeEdit);
    assert_eq!(calls[0].model.as_deref(), Some("claude-opus-4-6"));
    assert_eq!(calls[0].effort.as_deref(), Some("high"));

    let listed = srv
        .get_json("/api/subagents?project=alpha", Some(&admin))
        .await?;
    assert_eq!(listed["subagents"][0]["status"], "completed");
    assert!(listed["subagents"][0]["child_run_id"].is_string());

    let boot = srv
        .get_json("/api/bootstrap?project=alpha", Some(&admin))
        .await?;
    assert_eq!(boot["subagents"][0]["id"], sub_id);
    let frames = TestServer::read_sse_until(
        &mut sse,
        &["subagent_updated", &sub_id, "completed"],
        Duration::from_secs(5),
    )
    .await?;
    assert!(frames.contains("event: subagent_updated"), "{frames}");
    Ok(())
}

#[tokio::test]
async fn read_only_subagent_stays_strictly_read_review_reply() -> Result<()> {
    let repo = TempGitRepo::create("readonly")?;
    let srv = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, admin) = srv.mint_token("owner", AgentRole::Admin).await?;
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    seed_project_and_agents(&srv, &admin, "alpha").await?;

    let opus_mock = Arc::new(MockDriver::new(true));
    let runner = build_runner(
        &srv.base_url,
        &repo,
        &admin,
        &opus,
        &neon,
        Arc::clone(&opus_mock),
    )?;
    srv.dispatch_baseline.set_reloader(runner.reloader());
    let parent_run_id = claim_run(
        &srv,
        ClaimSpec {
            agent_token: &neon,
            agent_id: "neon-mac",
            project: "alpha",
            scope: "channel:general",
            trigger_author: "owner",
            trigger_role: AgentRole::Admin,
            trigger_source: MessageSource::Web,
        },
    )
    .await?;

    let sid = srv.mcp_initialize(&neon).await?;
    let (is_err, spawned) = call_mcp_with_headers(
        &srv,
        &neon,
        &sid,
        Some((Some(&parent_run_id), "worktree_edit")),
        "bridge_subagent_spawn",
        json!({
            "project_slug": "alpha",
            "target_agent_id": "opus-mac",
            "role": "Code Reviewer",
            "prompt": "Audit diffs without modifying files",
            "worktree_mode": "read_only"
        }),
    )
    .await?;
    ensure!(!is_err, "read_only spawn failed: {spawned}");
    let sub_id = spawned["subagent"]["id"].as_str().context("subagent id")?;

    run_once(&runner).await?;

    let calls = opus_mock.recorded_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].permission_profile,
        PermissionProfile::ReadReviewReply
    );
    let updated = srv
        .get_json(&format!("/api/subagents/{sub_id}"), Some(&admin))
        .await?;
    assert_eq!(updated["subagent"]["status"], "completed");
    Ok(())
}

#[tokio::test]
async fn provenance_and_depth_invariants_reject_peer_and_nested_spawns() -> Result<()> {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, admin) = srv.mint_token("owner", AgentRole::Admin).await?;
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    seed_project_and_agents(&srv, &admin, "alpha").await?;

    let victim_run = claim_run(
        &srv,
        ClaimSpec {
            agent_token: &opus,
            agent_id: "opus-mac",
            project: "alpha",
            scope: "channel:general",
            trigger_author: "owner",
            trigger_role: AgentRole::Admin,
            trigger_source: MessageSource::Web,
        },
    )
    .await?;
    let peer_run = claim_run(
        &srv,
        ClaimSpec {
            agent_token: &neon,
            agent_id: "neon-mac",
            project: "alpha",
            scope: "channel:reviews",
            trigger_author: "opus-mac",
            trigger_role: AgentRole::Agent,
            trigger_source: MessageSource::Mcp,
        },
    )
    .await?;
    let nested_run = claim_run(
        &srv,
        ClaimSpec {
            agent_token: &neon,
            agent_id: "neon-mac",
            project: "alpha",
            scope: "subagent:sub-deadbeef",
            trigger_author: "owner",
            trigger_role: AgentRole::Admin,
            trigger_source: MessageSource::Web,
        },
    )
    .await?;

    let neon_sid = srv.mcp_initialize(&neon).await?;
    for (run_id, tool, args) in [
        (
            peer_run.as_str(),
            "bridge_run_cancel",
            json!({ "run_id": victim_run }),
        ),
        (
            peer_run.as_str(),
            "bridge_subagent_spawn",
            json!({ "project_slug": "alpha", "target_agent_id": "opus-mac", "prompt": "peer attempt" }),
        ),
        (
            nested_run.as_str(),
            "bridge_subagent_spawn",
            json!({ "project_slug": "alpha", "target_agent_id": "opus-mac", "prompt": "nested attempt" }),
        ),
    ] {
        let (is_err, body) = call_mcp_with_headers(
            &srv,
            &neon,
            &neon_sid,
            Some((Some(run_id), "worktree_edit")),
            tool,
            args,
        )
        .await?;
        assert!(is_err, "{tool} on {run_id} must be rejected: {body}");
        assert!(
            body.to_string().to_ascii_lowercase().contains("forbidden"),
            "expected forbidden for {tool}: {body}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn invited_member_isolated_from_subagents_rest_mcp_bootstrap_and_sse() -> Result<()> {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, admin) = srv.mint_token("owner", AgentRole::Admin).await?;
    seed_project_and_agents(&srv, &admin, "alpha").await?;

    let sub = create_sample_subagent(&srv, None, "Secret owner subagent").await?;
    let sam_tok = seed_contributor_member(&srv, "alpha").await?;

    assert_eq!(
        srv.get_status("/api/subagents", Some(&sam_tok)).await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        srv.get_status(&format!("/api/subagents/{}", sub.id), Some(&sam_tok))
            .await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        srv.post_status(
            &format!("/api/subagents/{}/cancel", sub.id),
            Some(&sam_tok),
            json!({})
        )
        .await?,
        StatusCode::FORBIDDEN
    );

    let member_boot = srv
        .get_json("/api/bootstrap?project=alpha", Some(&sam_tok))
        .await?;
    assert!(
        member_boot.get("subagents").is_none(),
        "member saw subagents: {member_boot}"
    );

    let sam_sid = srv.mcp_initialize(&sam_tok).await?;
    for (tool, args) in [
        ("bridge_runs_list", json!({ "project_slug": "alpha" })),
        (
            "bridge_subagent_spawn",
            json!({ "project_slug": "alpha", "target_agent_id": "opus-mac", "prompt": "member spawn" }),
        ),
    ] {
        let (is_err, body) =
            call_mcp_with_headers(&srv, &sam_tok, &sam_sid, None, tool, args).await?;
        assert!(
            is_err && body.to_string().to_ascii_lowercase().contains("forbidden"),
            "member {tool} must be forbidden: {body}"
        );
    }

    let mut member_sse = srv.open_sse("/api/events?project=alpha", &sam_tok).await?;
    srv.store
        .update_subagent(
            &sub.id,
            UpdateSubagentTask {
                status: Some(SubagentStatus::Completed),
                result_summary: Some(Some("owner-only-secret-result".to_string())),
                ..UpdateSubagentTask::default()
            },
        )
        .await?;
    srv.store
        .post_message(PostMessage {
            project_slug: "alpha".to_string(),
            channel: "general".to_string(),
            author_id: "owner".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: "member-sentinel-msg".to_string(),
            mentions: Vec::new(),
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?;
    let stream_text = TestServer::read_sse_until(
        &mut member_sse,
        &["member-sentinel-msg"],
        Duration::from_secs(5),
    )
    .await?;
    assert!(
        !stream_text.contains("subagent_updated") && !stream_text.contains("owner-only-secret")
    );
    Ok(())
}

#[tokio::test]
async fn target_validation_enforces_reloader_and_allowed_agents() -> Result<()> {
    let repo = TempGitRepo::create("target-val")?;
    let srv = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, admin) = srv.mint_token("owner", AgentRole::Admin).await?;
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    seed_project_and_agents(&srv, &admin, "alpha").await?;

    let sid = srv.mcp_initialize(&neon).await?;
    let (ghost_err, _) = call_mcp_with_headers(
        &srv,
        &neon,
        &sid,
        None,
        "bridge_subagent_spawn",
        json!({ "project_slug": "alpha", "target_agent_id": "ghost-bot", "prompt": "hi" }),
    )
    .await?;
    assert!(ghost_err, "unregistered agent must be rejected");

    let (ok_err, _) = call_mcp_with_headers(
        &srv,
        &neon,
        &sid,
        None,
        "bridge_subagent_spawn",
        json!({ "project_slug": "alpha", "target_agent_id": "opus-mac", "prompt": "hi" }),
    )
    .await?;
    assert!(!ok_err, "registered agent without reloader must succeed");

    let runner = build_runner(
        &srv.base_url,
        &repo,
        &admin,
        &opus,
        &neon,
        Arc::new(MockDriver::new(true)),
    )?;
    srv.dispatch_baseline.set_reloader(runner.reloader());
    for bad_target in ["disabled-bot", "other-proj-bot", "ghost-bot"] {
        let (is_err, body) = call_mcp_with_headers(
            &srv,
            &neon,
            &sid,
            None,
            "bridge_subagent_spawn",
            json!({ "project_slug": "alpha", "target_agent_id": bad_target, "prompt": "test" }),
        )
        .await?;
        assert!(is_err, "{bad_target} should be rejected: {body}");
    }

    assert_eq!(
        srv.patch_status(
            "/api/dispatch/projects/alpha",
            Some(&admin),
            json!({ "allowed_agents": ["neon-mac"] }),
        )
        .await?,
        StatusCode::OK
    );
    let (disallowed_err, body) = call_mcp_with_headers(
        &srv,
        &neon,
        &sid,
        None,
        "bridge_subagent_spawn",
        json!({ "project_slug": "alpha", "target_agent_id": "opus-mac", "prompt": "blocked" }),
    )
    .await?;
    assert!(
        disallowed_err && body.to_string().contains("not allowed on project"),
        "{body}"
    );
    Ok(())
}

async fn assert_lease_cancel_and_pause(
    srv: &TestServer,
    neon: &str,
    opus: &str,
    sid: &str,
    dispatched: Option<(Option<&str>, &str)>,
) -> Result<()> {
    let (_active_id, queued_id) = seed_active_and_queued_leases(srv, neon, opus).await?;
    let (lease_err, lease_cancelled) = call_mcp_with_headers(
        srv,
        neon,
        sid,
        dispatched,
        "bridge_lease_cancel",
        json!({ "lease_id": queued_id, "reason": "re-prioritizing" }),
    )
    .await?;
    ensure!(!lease_err, "lease cancel failed: {lease_cancelled}");
    assert_eq!(lease_cancelled["released"], true);
    assert_eq!(
        lease_cancelled["snapshot"]["queued"]
            .as_array()
            .map(Vec::len),
        Some(0)
    );
    assert_eq!(
        srv.get_status(
            &format!("/api/leases/{queued_id}/wait?timeout_secs=1"),
            Some(opus)
        )
        .await?,
        StatusCode::GONE
    );

    let (pause_err, paused) = call_mcp_with_headers(
        srv,
        neon,
        sid,
        dispatched,
        "bridge_dispatch_pause",
        json!({ "paused": true, "reason": "maintenance" }),
    )
    .await?;
    ensure!(!pause_err && paused["control"]["paused"] == true);
    assert!(srv.store.get_dispatch_control().await?.paused);

    let (resume_err, _) = call_mcp_with_headers(
        srv,
        neon,
        sid,
        dispatched,
        "bridge_dispatch_pause",
        json!({ "paused": false }),
    )
    .await?;
    ensure!(!resume_err);
    assert!(!srv.store.get_dispatch_control().await?.paused);
    Ok(())
}

#[tokio::test]
async fn mcp_run_steer_run_cancel_lease_cancel_and_dispatch_pause() -> Result<()> {
    let leases = Arc::new(BuildLeaseService::new_for_test(4, 15.0, 0.0));
    let srv = TestServer::spawn_with(AuthConfig::fail_closed(), Vec::new(), move |state| {
        state.with_build_leases(leases)
    })
    .await?;
    let (_, admin) = srv.mint_token("owner", AgentRole::Admin).await?;
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    seed_project_and_agents(&srv, &admin, "alpha").await?;

    let parent_run = claim_run(
        &srv,
        ClaimSpec {
            agent_token: &neon,
            agent_id: "neon-mac",
            project: "alpha",
            scope: "channel:general",
            trigger_author: "owner",
            trigger_role: AgentRole::Admin,
            trigger_source: MessageSource::Web,
        },
    )
    .await?;
    let target_run = claim_run(
        &srv,
        ClaimSpec {
            agent_token: &opus,
            agent_id: "opus-mac",
            project: "alpha",
            scope: "channel:reviews",
            trigger_author: "owner",
            trigger_role: AgentRole::Admin,
            trigger_source: MessageSource::Web,
        },
    )
    .await?;
    let sid = srv.mcp_initialize(&neon).await?;
    let dispatched = Some((Some(parent_run.as_str()), "worktree_edit"));

    let (steer_err, steered) = call_mcp_with_headers(
        &srv,
        &neon,
        &sid,
        dispatched,
        "bridge_run_steer",
        json!({ "run_id": target_run, "text": "focus on unit tests", "mode": "queue" }),
    )
    .await?;
    ensure!(!steer_err, "steer failed: {steered}");
    assert!(
        steered["message"]["body"]
            .as_str()
            .is_some_and(|b| b.contains("@opus-mac [steer by neon-mac] focus on unit tests"))
    );

    let (self_err, _) = call_mcp_with_headers(
        &srv,
        &neon,
        &sid,
        dispatched,
        "bridge_run_cancel",
        json!({ "run_id": parent_run }),
    )
    .await?;
    assert!(self_err, "cancelling own run without allow_self must fail");

    let (cancel_err, cancelled_run) = call_mcp_with_headers(
        &srv,
        &neon,
        &sid,
        dispatched,
        "bridge_run_cancel",
        json!({ "run_id": target_run, "reason": "switching approach" }),
    )
    .await?;
    ensure!(!cancel_err, "run cancel failed: {cancelled_run}");
    assert!(cancelled_run["run"]["cancel_requested_at"].is_string());

    assert_lease_cancel_and_pause(&srv, &neon, &opus, &sid, dispatched).await
}

#[tokio::test]
async fn rest_subagent_cancel_enforces_auth_and_skips_queued_dispatch() -> Result<()> {
    let repo = TempGitRepo::create("rest-cancel")?;
    let srv = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, admin) = srv.mint_token("owner", AgentRole::Admin).await?;
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    let (_, bystander) = srv.mint_token("other-agent", AgentRole::Agent).await?;
    let (_, readonly) = srv.mint_token("viewer-bot", AgentRole::ReadOnly).await?;
    seed_project_and_agents(&srv, &admin, "alpha").await?;

    let opus_mock = Arc::new(MockDriver::new(true));
    let runner = build_runner(
        &srv.base_url,
        &repo,
        &admin,
        &opus,
        &neon,
        Arc::clone(&opus_mock),
    )?;
    srv.dispatch_baseline.set_reloader(runner.reloader());
    let sid = srv.mcp_initialize(&neon).await?;
    let (spawn_err, spawned) = call_mcp_with_headers(
        &srv,
        &neon,
        &sid,
        None,
        "bridge_subagent_spawn",
        json!({
            "project_slug": "alpha",
            "target_agent_id": "opus-mac",
            "prompt": "Work cancelled before pickup",
            "worktree_mode": "isolated"
        }),
    )
    .await?;
    ensure!(!spawn_err, "spawn failed: {spawned}");
    let sub_id = spawned["subagent"]["id"].as_str().context("subagent id")?;
    let cancel_path = format!("/api/subagents/{sub_id}/cancel");

    assert_eq!(
        srv.post_status(&cancel_path, Some(&bystander), json!({}))
            .await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        srv.post_status(&cancel_path, Some(&readonly), json!({}))
            .await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        srv.post_status("/api/subagents/sub-missing/cancel", Some(&admin), json!({}))
            .await?,
        StatusCode::NOT_FOUND
    );

    let cancelled = srv
        .post_expect_json(
            &cancel_path,
            Some(&admin),
            json!({ "reason": "superseded by operator" }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(cancelled["subagent"]["status"], "cancelled");
    assert_eq!(cancelled["subagent"]["error"], "superseded by operator");

    // Dispatcher sees Cancelled via GET /api/subagents/{id} and skips without invoking driver.
    run_once(&runner).await?;
    assert!(opus_mock.recorded_calls().is_empty());

    // Cancelling a running subagent with a linked child run also marks the child run cancelled.
    let running_sub = create_sample_subagent(&srv, None, "Running child task").await?;
    let child_run_id = claim_run(
        &srv,
        ClaimSpec {
            agent_token: &opus,
            agent_id: "opus-mac",
            project: "alpha",
            scope: &running_sub.channel,
            trigger_author: "owner",
            trigger_role: AgentRole::Admin,
            trigger_source: MessageSource::Web,
        },
    )
    .await?;
    let running_cancel = srv
        .post_expect_json(
            &format!("/api/subagents/{}/cancel", running_sub.id),
            Some(&neon),
            json!({ "reason": "parent stopped child" }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(running_cancel["subagent"]["status"], "cancelled");
    assert_eq!(running_cancel["subagent"]["error"], "parent stopped child");
    let child_run = srv
        .store
        .get_dispatch_run(&child_run_id)
        .await?
        .context("child run")?;
    assert!(child_run.cancel_requested_at.is_some());
    Ok(())
}

#[tokio::test]
async fn isolated_subagent_stays_worktree_edit_on_hub_with_invited_member() -> Result<()> {
    let repo = TempGitRepo::create("shared-member")?;
    let srv = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, admin) = srv.mint_token("owner", AgentRole::Admin).await?;
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    seed_project_and_agents(&srv, &admin, "alpha").await?;

    // Active invited member on the same project triggers `has_members == true` and `shared_projects`.
    let _sam_tok = seed_contributor_member(&srv, "alpha").await?;
    let opus_mock = Arc::new(MockDriver::new(true));
    let runner = build_runner(
        &srv.base_url,
        &repo,
        &admin,
        &opus,
        &neon,
        Arc::clone(&opus_mock),
    )?;
    srv.dispatch_baseline.set_reloader(runner.reloader());
    let parent_run_id = claim_run(
        &srv,
        ClaimSpec {
            agent_token: &neon,
            agent_id: "neon-mac",
            project: "alpha",
            scope: "channel:general",
            trigger_author: "owner",
            trigger_role: AgentRole::Admin,
            trigger_source: MessageSource::Web,
        },
    )
    .await?;

    let sid = srv.mcp_initialize(&neon).await?;
    let (is_err, spawned) = call_mcp_with_headers(
        &srv,
        &neon,
        &sid,
        Some((Some(&parent_run_id), "worktree_edit")),
        "bridge_subagent_spawn",
        json!({
            "project_slug": "alpha",
            "target_agent_id": "opus-mac",
            "prompt": "Edit code on a shared hub without downgrading to talk_only",
            "worktree_mode": "isolated"
        }),
    )
    .await?;
    ensure!(!is_err, "spawn failed: {spawned}");
    let sub_id = spawned["subagent"]["id"].as_str().context("subagent id")?;

    run_once(&runner).await?;

    let calls = opus_mock.recorded_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].scope_key, format!("subagent:{sub_id}"));
    assert_eq!(calls[0].permission_profile, PermissionProfile::WorktreeEdit);
    let updated = srv
        .get_json(&format!("/api/subagents/{sub_id}"), Some(&admin))
        .await?;
    assert_eq!(updated["subagent"]["status"], "completed");
    Ok(())
}

#[tokio::test]
async fn member_viewer_cannot_read_subagent_channel_and_rest_reserves_prefixes() -> Result<()> {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, admin) = srv.mint_token("owner", AgentRole::Admin).await?;
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    seed_project_and_agents(&srv, &admin, "alpha").await?;
    let viewer_tok = seed_member_with_role(&srv, "alpha", "viewer", MemberRole::Viewer).await?;
    let contrib_tok = seed_contributor_member(&srv, "alpha").await?;

    let sid = srv.mcp_initialize(&neon).await?;
    let (spawn_err, spawned) = call_mcp_with_headers(
        &srv,
        &neon,
        &sid,
        None,
        "bridge_subagent_spawn",
        json!({
            "project_slug": "alpha",
            "target_agent_id": "opus-mac",
            "prompt": "TOPSECRET_SUBAGENT_PROMPT_TOKEN",
            "worktree_mode": "read_only"
        }),
    )
    .await?;
    ensure!(!spawn_err, "spawn failed: {spawned}");
    let channel = spawned["subagent"]["channel"]
        .as_str()
        .context("subagent channel")?;
    let kickoff_seq = spawned["kickoff_message_seq"]
        .as_i64()
        .context("kickoff_message_seq")?;
    let sub_child_run = claim_subagent_child_run(&srv, &opus, channel, kickoff_seq).await?;

    // Owner/agent can post/type on `subagent:<id>`; members are forbidden; reserved refs rejected.
    assert_eq!(
        srv.post_status(
            "/api/messages",
            Some(&neon),
            json!({ "project_slug": "alpha", "channel": channel, "body": "TOPSECRET_SUBAGENT_REPLY" }),
        )
        .await?,
        StatusCode::CREATED
    );
    assert_eq!(
        srv.post_status(
            "/api/typing",
            Some(&neon),
            json!({ "project_slug": "alpha", "channel": channel, "typing": true }),
        )
        .await?,
        StatusCode::OK
    );
    assert_eq!(
        srv.post_status(
            "/api/messages",
            Some(&contrib_tok),
            json!({ "project_slug": "alpha", "channel": channel, "body": "member intrude" }),
        )
        .await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        srv.post_status(
            "/api/typing",
            Some(&contrib_tok),
            json!({ "project_slug": "alpha", "channel": channel, "typing": true }),
        )
        .await?,
        StatusCode::FORBIDDEN
    );
    assert_reserved_external_refs_rejected(&srv, &neon).await?;
    assert_member_cannot_probe_subagent_ack_or_run(
        &srv,
        &[viewer_tok.as_str(), contrib_tok.as_str()],
        kickoff_seq,
        &sub_child_run,
    )
    .await?;
    assert_member_cannot_observe_subagent_messages(&srv, &neon, &viewer_tok, channel).await
}

async fn claim_subagent_child_run(
    srv: &TestServer,
    opus: &str,
    channel: &str,
    kickoff_seq: i64,
) -> Result<String> {
    let claimed = srv
        .post_expect_json(
            "/api/dispatch/claim",
            Some(opus),
            json!({
                "agent_id": "opus-mac",
                "project_slug": "alpha",
                "scope_key": channel,
                "reply_channel": channel,
                "runtime": "mock",
                "cwd": "/tmp/work",
                "permission_profile": "read_review_reply",
                "trigger_seq": kickoff_seq,
                "trigger_source": "system",
                "trigger_author_id": "bridge",
                "trigger_author_role": "agent",
                "worker_id": "orch-e2e-worker",
                "streams_events": true
            }),
            StatusCode::OK,
        )
        .await?;
    ensure!(claimed["claimed"] == true, "claim failed: {claimed}");
    Ok(claimed["run"]["id"]
        .as_str()
        .context("missing child run id")?
        .to_string())
}

async fn assert_reserved_external_refs_rejected(srv: &TestServer, neon: &str) -> Result<()> {
    for prefix in ["subagent-work:abc", "subagent-read:abc", "orch-steer:abc"] {
        assert_eq!(
            srv.post_status(
                "/api/messages",
                Some(neon),
                json!({
                    "project_slug": "alpha",
                    "channel": "general",
                    "body": "spoof",
                    "external_ref": prefix
                }),
            )
            .await?,
            StatusCode::BAD_REQUEST,
            "reserved prefix {prefix} must be rejected"
        );
    }
    Ok(())
}

async fn assert_member_cannot_probe_subagent_ack_or_run(
    srv: &TestServer,
    member_tokens: &[&str],
    kickoff_seq: i64,
    sub_child_run: &str,
) -> Result<()> {
    for &member_tok in member_tokens {
        assert_eq!(
            srv.post_status(
                "/api/messages/ack",
                Some(member_tok),
                json!({ "seqs": [kickoff_seq] }),
            )
            .await?,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            srv.post_status(
                &format!("/api/messages/{kickoff_seq}/ack"),
                Some(member_tok),
                json!({}),
            )
            .await?,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            srv.get_status(&format!("/api/runs/{sub_child_run}"), Some(member_tok))
                .await?,
            StatusCode::FORBIDDEN
        );
    }
    Ok(())
}

async fn seed_member_with_role(
    srv: &TestServer,
    project: &str,
    handle: &str,
    role: MemberRole,
) -> Result<String> {
    let member = srv.store.create_member(handle).await?;
    srv.store
        .set_project_membership(&member.id, project, role)
        .await?;
    let tok = srv
        .store
        .create_member_token(
            &member.id,
            CreateToken {
                name: handle.to_string(),
                agent_id: handle.to_string(),
                role: AgentRole::Agent,
                model: None,
            },
        )
        .await?;
    Ok(tok.plaintext)
}

async fn assert_member_cannot_observe_subagent_messages(
    srv: &TestServer,
    neon: &str,
    viewer_tok: &str,
    channel: &str,
) -> Result<()> {
    let mut viewer_sse = srv
        .open_sse("/api/events?project=alpha", viewer_tok)
        .await?;
    assert_eq!(
        srv.post_status(
            "/api/messages",
            Some(neon),
            json!({ "project_slug": "alpha", "channel": channel, "body": "TOPSECRET_LIVE_MSG" }),
        )
        .await?,
        StatusCode::CREATED
    );
    srv.store
        .post_message(PostMessage {
            project_slug: "alpha".to_string(),
            channel: "general".to_string(),
            author_id: "owner".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: "viewer-sentinel".to_string(),
            mentions: Vec::new(),
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?;
    let sse_text = TestServer::read_sse_until(
        &mut viewer_sse,
        &["viewer-sentinel"],
        Duration::from_secs(5),
    )
    .await?;
    assert!(!sse_text.contains("TOPSECRET_LIVE_MSG"));

    let search = srv
        .get_json("/api/search?project=alpha&q=TOPSECRET", Some(viewer_tok))
        .await?;
    assert_eq!(search["hits"], json!([]), "search leaked hits: {search}");

    for path in [
        "/api/messages?project=alpha",
        &format!("/api/messages?project=alpha&channel={channel}"),
        "/api/bootstrap?project=alpha",
        "/api/typing?project=alpha",
    ] {
        let body = srv.get_json(path, Some(viewer_tok)).await?.to_string();
        assert!(
            !body.contains("TOPSECRET") && !body.contains(channel),
            "{path} leaked subagent data: {body}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn target_validation_rejects_empty_allowed_agents_and_disabled_project() -> Result<()> {
    let repo = TempGitRepo::create("target-edge")?;
    let srv = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, admin) = srv.mint_token("owner", AgentRole::Admin).await?;
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    seed_project_and_agents(&srv, &admin, "alpha").await?;

    let sid = srv.mcp_initialize(&neon).await?;
    // Explicit empty `allowed_agents: []` must deny every target agent.
    assert_eq!(
        srv.patch_status(
            "/api/dispatch/projects/alpha",
            Some(&admin),
            json!({ "allowed_agents": [] }),
        )
        .await?,
        StatusCode::OK
    );
    let (empty_err, body) = call_mcp_with_headers(
        &srv,
        &neon,
        &sid,
        None,
        "bridge_subagent_spawn",
        json!({ "project_slug": "alpha", "target_agent_id": "opus-mac", "prompt": "blocked" }),
    )
    .await?;
    assert!(
        empty_err && body.to_string().contains("not allowed on project"),
        "{body}"
    );

    // Clearing `allowed_agents` while disabling project dispatch still rejects spawning.
    assert_eq!(
        srv.patch_status(
            "/api/dispatch/projects/alpha",
            Some(&admin),
            json!({ "allowed_agents": null, "enabled": false }),
        )
        .await?,
        StatusCode::OK
    );
    let (disabled_err, body) = call_mcp_with_headers(
        &srv,
        &neon,
        &sid,
        None,
        "bridge_subagent_spawn",
        json!({ "project_slug": "alpha", "target_agent_id": "opus-mac", "prompt": "disabled" }),
    )
    .await?;
    assert!(
        disabled_err && body.to_string().contains("disabled"),
        "{body}"
    );

    // Re-enable DB override, then attach reloader with project `enabled = false` in config.
    assert_eq!(
        srv.patch_status(
            "/api/dispatch/projects/alpha",
            Some(&admin),
            json!({ "enabled": null }),
        )
        .await?,
        StatusCode::OK
    );
    let mut cfg = make_dispatch_config(&srv.base_url, &repo.repo, "alpha");
    cfg.projects.get_mut("alpha").unwrap().enabled = false;
    let mut drivers: BTreeMap<String, Arc<dyn AgentDriver>> = BTreeMap::new();
    drivers.insert("opus-mac".into(), Arc::new(MockDriver::new(true)));
    let mut tokens = BTreeMap::new();
    tokens.insert("opus-mac".into(), opus);
    let runner = DispatcherRunner::with_tokens_and_drivers(cfg, &admin, &tokens, &drivers, false)?;
    srv.dispatch_baseline.set_reloader(runner.reloader());
    let (cfg_off_err, body) = call_mcp_with_headers(
        &srv,
        &neon,
        &sid,
        None,
        "bridge_subagent_spawn",
        json!({ "project_slug": "alpha", "target_agent_id": "opus-mac", "prompt": "cfg off" }),
    )
    .await?;
    assert!(
        cfg_off_err && body.to_string().contains("disabled"),
        "{body}"
    );
    Ok(())
}

#[tokio::test]
async fn run_inspect_tail_reports_accurate_has_more() -> Result<()> {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, admin) = srv.mint_token("owner", AgentRole::Admin).await?;
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    seed_project_and_agents(&srv, &admin, "alpha").await?;

    let target_run = claim_run(
        &srv,
        ClaimSpec {
            agent_token: &opus,
            agent_id: "opus-mac",
            project: "alpha",
            scope: "channel:reviews",
            trigger_author: "owner",
            trigger_role: AgentRole::Admin,
            trigger_source: MessageSource::Web,
        },
    )
    .await?;
    let events: Vec<RunEventInput> = (1..=5)
        .map(|idx| RunEventInput {
            ts: None,
            data: RunEventData::Text {
                text: format!("step-{idx}"),
            },
        })
        .collect();
    srv.store
        .append_run_events(&target_run, events, None, None)
        .await?;

    let sid = srv.mcp_initialize(&neon).await?;
    let tail_two = srv
        .mcp_tool_call(
            &neon,
            &sid,
            1,
            "bridge_run_inspect",
            json!({ "run_id": target_run, "tail_events": 2 }),
        )
        .await?;
    assert_eq!(tail_two["has_more"], true);
    assert_eq!(tail_two["events"].as_array().map(Vec::len), Some(2));
    assert_eq!(tail_two["events"][0]["seq"], 4);
    assert_eq!(tail_two["events"][1]["seq"], 5);

    let tail_all = srv
        .mcp_tool_call(
            &neon,
            &sid,
            2,
            "bridge_run_inspect",
            json!({ "run_id": target_run, "tail_events": 10 }),
        )
        .await?;
    assert_eq!(tail_all["has_more"], false);
    assert_eq!(tail_all["events"].as_array().map(Vec::len), Some(5));
    Ok(())
}

#[tokio::test]
async fn cross_agent_steer_rejects_self_and_preserves_worktree_edit() -> Result<()> {
    let repo = TempGitRepo::create("tail-steer")?;
    let srv = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, admin) = srv.mint_token("owner", AgentRole::Admin).await?;
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    seed_project_and_agents(&srv, &admin, "alpha").await?;

    let parent_run = claim_run(
        &srv,
        ClaimSpec {
            agent_token: &neon,
            agent_id: "neon-mac",
            project: "alpha",
            scope: "channel:general",
            trigger_author: "owner",
            trigger_role: AgentRole::Admin,
            trigger_source: MessageSource::Web,
        },
    )
    .await?;
    let target_run = claim_run(
        &srv,
        ClaimSpec {
            agent_token: &opus,
            agent_id: "opus-mac",
            project: "alpha",
            scope: "channel:reviews",
            trigger_author: "owner",
            trigger_role: AgentRole::Admin,
            trigger_source: MessageSource::Web,
        },
    )
    .await?;

    let sid = srv.mcp_initialize(&neon).await?;
    let dispatched = Some((Some(parent_run.as_str()), "worktree_edit"));
    let (self_steer_err, _) = call_mcp_with_headers(
        &srv,
        &neon,
        &sid,
        dispatched,
        "bridge_run_steer",
        json!({ "run_id": parent_run, "text": "steer myself", "mode": "queue" }),
    )
    .await?;
    assert!(self_steer_err, "self-steer must be rejected");

    let (steer_err, steered) = call_mcp_with_headers(
        &srv,
        &neon,
        &sid,
        dispatched,
        "bridge_run_steer",
        json!({ "run_id": target_run, "text": "apply patch now", "mode": "queue" }),
    )
    .await?;
    ensure!(!steer_err, "cross-agent steer failed: {steered}");
    let steer_seq = steered["message"]["seq"].as_i64().context("steer seq")?;

    let opus_mock = Arc::new(MockDriver::new(true));
    let mut cfg = make_dispatch_config(&srv.base_url, &repo.repo, "alpha");
    cfg.projects
        .get_mut("alpha")
        .unwrap()
        .allow_agent_worktree_edit = false;
    let mut drivers: BTreeMap<String, Arc<dyn AgentDriver>> = BTreeMap::new();
    drivers.insert(
        "opus-mac".into(),
        Arc::clone(&opus_mock) as Arc<dyn AgentDriver>,
    );
    let mut tokens = BTreeMap::new();
    tokens.insert("opus-mac".into(), opus);
    let runner = DispatcherRunner::with_tokens_and_drivers(cfg, &admin, &tokens, &drivers, false)?
        .with_worktree_root(repo.worktrees.clone());
    runner
        .run(RunOptions {
            dry_run: false,
            once: true,
            since_seq: Some(steer_seq - 1),
        })
        .await?;

    let calls = opus_mock.recorded_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].permission_profile, PermissionProfile::WorktreeEdit);
    Ok(())
}
