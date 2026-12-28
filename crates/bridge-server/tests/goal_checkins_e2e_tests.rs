//! End-to-end tests for structured Goal check-in rounds, hub metric parsing, and stop conditions.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::too_many_lines)]

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, ensure};
use bridge_connectors::{CommandRunner, GitHubBridge};
use bridge_core::{
    AgentRole, ApprovalFilter, ApprovalKind, ApprovalState, BridgeStore, ClaimDispatch, CreateGoal,
    CreateItem, CreateThread, CreateToken, CreateVerificationRun, GoalCheckinCadence,
    GoalCheckinStatus, GoalDirection, GoalEvidenceSource, GoalKind, GoalLinkKind, GoalStatus,
    ItemKind, ItemStatus, MessageSource, Priority, ProjectDispatchSettingsPatch,
    ReadMessagesFilter, RecordGoalEvidence, RegisterAgent, SYSTEM_AUTHOR_ID, UpdateGoal,
    UpdateItem, UpdateVerificationRun, UpsertProject, VerificationState, VerifySuite,
    format_timestamp, now_utc,
};
use bridge_server::{
    AppState, AuthConfig, BridgeRuntimeStatus, DiscordBridgeStatus, GitHubBridgeHooks,
    GitHubBridgeStatus, build_router, goal_checkins::run_goal_checkin_worker,
};
use bridge_store::SqliteStore;
use reqwest::{Client, StatusCode};
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::common::FakeCommandRunner;

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .output()?;
    ensure!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

struct TempRepo(PathBuf);

impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn temp_repo(tag: &str, metric_line: &str) -> Result<(TempRepo, String)> {
    let dir = std::env::temp_dir().join(format!(
        "bridge-goal-checkin-e2e-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir)?;
    let repo = TempRepo(dir.canonicalize()?);
    git(&repo.0, &["init", "--quiet", "-b", "main"])?;
    std::fs::write(repo.0.join("metric.txt"), format!("{metric_line}\n"))?;
    git(&repo.0, &["add", "metric.txt"])?;
    git(&repo.0, &["commit", "--quiet", "-m", "initial metric"])?;
    let sha = git(&repo.0, &["rev-parse", "HEAD"])?;
    Ok((repo, sha))
}

struct GoalTestServer {
    base_url: String,
    store: Arc<dyn BridgeStore>,
    client: Client,
    shutdown_tx: watch::Sender<bool>,
    server_handle: JoinHandle<()>,
    worker_handle: JoinHandle<()>,
}

impl GoalTestServer {
    async fn spawn() -> Result<Self> {
        let store: Arc<dyn BridgeStore> = Arc::new(SqliteStore::open_in_memory()?);
        let gh_runner = Arc::new(FakeCommandRunner::new(Vec::new()));
        let gh_bridge = Arc::new(GitHubBridge::new(
            Arc::clone(&store),
            Arc::clone(&gh_runner) as Arc<dyn CommandRunner>,
        ));
        let bridges = BridgeRuntimeStatus::new(
            GitHubBridgeStatus {
                enabled: false,
                connected: false,
                repo: None,
                last_sync_at: None,
                error: None,
            },
            DiscordBridgeStatus::default(),
        );
        let hooks = Arc::new(GitHubBridgeHooks::new(
            Arc::clone(&store),
            gh_bridge,
            None,
            bridges.clone(),
        ));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let base_url = format!("http://{}", listener.local_addr()?);
        let state = AppState::new(
            Arc::clone(&store),
            hooks,
            AuthConfig::fail_closed(),
            bridges,
            base_url.clone(),
        );
        let worker_state = state.clone();
        let worker_handle = tokio::spawn(async move {
            run_goal_checkin_worker(worker_state, shutdown_rx).await;
        });
        let router = build_router(state);
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Ok(Self {
            base_url,
            store,
            client: Client::builder().no_proxy().build()?,
            shutdown_tx,
            server_handle,
            worker_handle,
        })
    }

    async fn mint_token(&self, agent_id: &str, role: AgentRole) -> Result<String> {
        let tok = self
            .store
            .create_token(CreateToken {
                name: format!("{agent_id}-{role}"),
                agent_id: agent_id.to_string(),
                role,
                model: None,
            })
            .await?;
        Ok(tok.plaintext)
    }

    async fn post_checkin(&self, goal_id: &str, token: &str) -> Result<(StatusCode, Value)> {
        let resp = self
            .client
            .post(format!("{}/api/goals/{goal_id}/checkin", self.base_url))
            .bearer_auth(token)
            .send()
            .await?;
        let status = resp.status();
        let text = resp.text().await?;
        let body: Value = serde_json::from_str(&text)
            .map_err(|err| anyhow::anyhow!("status {status}, non-JSON body {text:?}: {err}"))?;
        Ok((status, body))
    }

    async fn get_checkins(&self, goal_id: &str, token: &str) -> Result<Vec<Value>> {
        let resp = self
            .client
            .get(format!("{}/api/goals/{goal_id}/checkins", self.base_url))
            .bearer_auth(token)
            .send()
            .await?;
        ensure!(resp.status() == StatusCode::OK);
        Ok(resp.json().await?)
    }
}

impl Drop for GoalTestServer {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        self.worker_handle.abort();
        self.server_handle.abort();
    }
}

async fn setup_repo_project(
    srv: &GoalTestServer,
    repo_dir: &Path,
    suite_cmd: &[&str],
) -> Result<()> {
    srv.store
        .upsert_project(UpsertProject {
            slug: "bridge".to_string(),
            name: "Bridge".to_string(),
            repo: None,
            default_branch: Some("main".to_string()),
            goal: Some("Speed".to_string()),
            codepaths: Some(vec![repo_dir.to_string_lossy().to_string()]),
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await?;
    srv.store
        .patch_project_dispatch_settings(
            "bridge",
            ProjectDispatchSettingsPatch {
                verify_suites: Some(Some(vec![VerifySuite {
                    name: "bench".to_string(),
                    command: suite_cmd.iter().map(ToString::to_string).collect(),
                    timeout_secs: Some(30),
                    required: false,
                    env: std::collections::BTreeMap::new(),
                    link_paths: Vec::new(),
                    paths: Vec::new(),
                    npm_dirs: Vec::new(),
                }])),
                ..Default::default()
            },
            "zane",
        )
        .await?;
    Ok(())
}

async fn wait_checkin_finalized(
    srv: &GoalTestServer,
    goal_id: &str,
    checkin_id: &str,
) -> Result<Value> {
    for _ in 0..200 {
        let rows = srv.store.list_goal_checkins(goal_id, 20).await?;
        if let Some(row) = rows.into_iter().find(|r| r.id == checkin_id)
            && row.status != GoalCheckinStatus::AwaitingMeasurement
            && row.message_seq.is_some()
        {
            return Ok(serde_json::to_value(row)?);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    anyhow::bail!("check-in {checkin_id} did not finalize in time")
}

#[tokio::test]
async fn checkin_measures_default_branch_ignores_side_branch_and_stops_when_met() -> Result<()> {
    let srv = GoalTestServer::spawn().await?;
    let admin = srv.mint_token("zane", AgentRole::Admin).await?;
    let agent = srv.mint_token("neon-mac", AgentRole::Agent).await?;
    let (repo, main_sha_1) = temp_repo("main-flow", "BRIDGE_METRIC[p95_latency]: 420 ms")?;
    setup_repo_project(&srv, &repo.0, &["cat", "metric.txt"]).await?;

    // Register two agents from distinct model families (lead + challenger).
    for (id, model) in [
        ("opus-mac", "claude-opus-5.6"),
        ("neon-mac", "gemini-neon-high"),
    ] {
        srv.store
            .register_agent(RegisterAgent {
                agent_id: id.to_string(),
                display_name: id.to_string(),
                model: model.to_string(),
                environment: "mac".to_string(),
                capabilities: Vec::new(),
                avatar_url: None,
            })
            .await?;
    }

    // Create a side branch commit printing a fake 1 ms result and pass a verification run on it;
    // the goal MUST ignore unmerged side-branch runs completely.
    git(&repo.0, &["checkout", "--quiet", "-b", "side-spoof"])?;
    std::fs::write(
        repo.0.join("metric.txt"),
        "BRIDGE_METRIC[p95_latency]: 1 ms\n",
    )?;
    git(&repo.0, &["add", "metric.txt"])?;
    git(&repo.0, &["commit", "--quiet", "-m", "spoof"])?;
    let side_sha = git(&repo.0, &["rev-parse", "HEAD"])?;
    git(&repo.0, &["checkout", "--quiet", "main"])?;
    let side_run = srv
        .store
        .create_verification_run(CreateVerificationRun {
            project_slug: "bridge".to_string(),
            sha: side_sha,
            suite: "bench".to_string(),
            command: vec!["cat".to_string(), "metric.txt".to_string()],
            required: false,
            requested_by: "neon-mac".to_string(),
        })
        .await?;
    srv.store
        .update_verification_run(
            &side_run.id,
            UpdateVerificationRun {
                state: VerificationState::Passed,
                exit_code: Some(0),
                duration_ms: Some(10),
                log_tail: Some("BRIDGE_METRIC[p95_latency]: 1 ms\n".to_string()),
            },
        )
        .await?;

    let goal = srv
        .store
        .create_goal(CreateGoal {
            project_slug: "bridge".to_string(),
            title: "Make Bridge MCP 100x faster".to_string(),
            statement: "Cut p95 latency on main".to_string(),
            kind: GoalKind::Numeric,
            status: Some(GoalStatus::Active),
            metric_name: Some("p95 latency".to_string()),
            metric_unit: Some("ms".to_string()),
            direction: Some(GoalDirection::Lower),
            verify_suite: Some("bench".to_string()),
            baseline_value: None,
            target_value: Some(50.0),
            checklist: Vec::new(),
            daily_turn_budget: Some(10),
            checkin_cadence: Some(GoalCheckinCadence::Every6h),
            stop_after_flat_checkins: Some(2),
            thread_id: None,
            created_by: "zane".to_string(),
        })
        .await?;

    // Link a blocked task and a normal task, plus record an unverified hypothesis.
    let blocked_item = srv
        .store
        .create_item(CreateItem {
            project_slug: "bridge".to_string(),
            external_id: None,
            title: "Fix lock contention".to_string(),
            kind: ItemKind::Task,
            status: Some(ItemStatus::Blocked),
            priority: Priority::P1,
            description: String::new(),
            author_id: "neon-mac".to_string(),
            author_model: None,
            pr_number: None,
            pr_url: None,
            branch: None,
            head_sha: None,
            checks_status: None,
            is_draft: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            milestone_id: None,
            from_github_sync: false,
        })
        .await?;
    let active_item = srv
        .store
        .create_item(CreateItem {
            project_slug: "bridge".to_string(),
            external_id: None,
            title: "Pool SQLite readers".to_string(),
            kind: ItemKind::Task,
            status: Some(ItemStatus::InProgress),
            priority: Priority::P1,
            description: String::new(),
            author_id: "opus-mac".to_string(),
            author_model: None,
            pr_number: None,
            pr_url: None,
            branch: None,
            head_sha: None,
            checks_status: None,
            is_draft: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            milestone_id: None,
            from_github_sync: false,
        })
        .await?;
    for id in [&blocked_item.id, &active_item.id] {
        srv.store
            .add_goal_link(bridge_core::AddGoalLink {
                goal_id: goal.id.clone(),
                target_kind: GoalLinkKind::Item,
                target_id: id.clone(),
                created_by: "zane".to_string(),
            })
            .await?;
    }
    srv.store
        .record_goal_evidence(RecordGoalEvidence {
            goal_id: goal.id.clone(),
            source: GoalEvidenceSource::Hypothesis,
            value: Some(120.0),
            verification_run_id: None,
            commit_sha: None,
            attachment_id: None,
            summary: "Prepared stmt cache should halve latency".to_string(),
            recorded_by: "neon-mac".to_string(),
        })
        .await?;

    // Non-admin cannot trigger a manual hub check-in.
    let (forbid_status, _) = srv.post_checkin(&goal.id, &agent).await?;
    assert_eq!(forbid_status, StatusCode::FORBIDDEN);

    // Round 1: admin triggers check-in -> runs bench on main_sha_1 -> parses 420 ms.
    let (s1, b1) = srv.post_checkin(&goal.id, &admin).await?;
    assert!(s1 == StatusCode::ACCEPTED || s1 == StatusCode::OK);
    let r1_id = b1["checkin"]["id"].as_str().unwrap().to_string();
    let r1 = wait_checkin_finalized(&srv, &goal.id, &r1_id).await?;
    assert_eq!(r1["status"], "completed");
    assert_eq!(r1["measured_value"], 420.0);
    assert_eq!(r1["flat_streak"], 0);
    assert_eq!(r1["target_sha"], main_sha_1);

    let g1 = srv.store.get_goal(&goal.id).await?.unwrap();
    assert_eq!(g1.baseline_value, Some(420.0));
    assert_eq!(g1.current_value, Some(420.0));
    assert_eq!(g1.status, GoalStatus::Active);
    let thread_id = g1.thread_id.clone().expect("goal check-in thread created");

    // Verify hub-posted structured round message and cross-model read-only pings.
    let msgs = srv
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("bridge".to_string()),
            channel: Some(format!("thread:{thread_id}")),
            since: None,
            before: None,
            mention: None,
            limit: Some(20),
        })
        .await?;
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].source, MessageSource::System);
    assert_eq!(msgs[0].author_id, SYSTEM_AUTHOR_ID);
    assert!(msgs[0].body.contains("**Evidence delta**"));
    assert!(msgs[0].body.contains("**Blockers (1)**"));
    assert!(msgs[0].body.contains("**Ideas & hypotheses (1)**"));
    assert!(msgs[0].body.contains("**Linked tasks (2)**"));
    assert!(msgs[0].body.contains("420 ms"));
    assert_eq!(msgs[0].mentions.len(), 2);

    // Round 2 on same unchanged main_sha_1 reuses the passing run without duplicating hub_measured
    // evidence and increments flat_streak to 1.
    let (s2, b2) = srv.post_checkin(&goal.id, &admin).await?;
    assert_eq!(s2, StatusCode::OK);
    let r2 = &b2["checkin"];
    assert_eq!(r2["round_number"], 2);
    assert_eq!(r2["flat_streak"], 1);
    let measured_rows = srv
        .store
        .list_goal_evidence(&goal.id, Some(GoalEvidenceSource::HubMeasured), 20)
        .await?;
    assert_eq!(measured_rows.len(), 1);

    // Commit an improvement meeting target (25 <= 50) on main -> Round 3 stops for sign-off.
    std::fs::write(
        repo.0.join("metric.txt"),
        "BRIDGE_METRIC[p95_latency]: 25 ms\n",
    )?;
    git(&repo.0, &["add", "metric.txt"])?;
    git(&repo.0, &["commit", "--quiet", "-m", "optimize"])?;
    let main_sha_2 = git(&repo.0, &["rev-parse", "HEAD"])?;
    let (s3, b3) = srv.post_checkin(&goal.id, &admin).await?;
    assert!(s3 == StatusCode::ACCEPTED || s3 == StatusCode::OK);
    let r3_id = b3["checkin"]["id"].as_str().unwrap().to_string();
    let r3 = wait_checkin_finalized(&srv, &goal.id, &r3_id).await?;
    assert_eq!(r3["status"], "stopped");
    assert_eq!(r3["stop_reason"], "target_met");
    assert_eq!(r3["measured_value"], 25.0);
    assert_eq!(r3["flat_streak"], 0);
    assert_eq!(r3["target_sha"], main_sha_2);

    // Target met pauses the goal pending human sign-off — NEVER auto-marks Met.
    let g3 = srv.store.get_goal(&goal.id).await?.unwrap();
    assert_eq!(g3.status, GoalStatus::Paused);
    assert_eq!(g3.current_value, Some(25.0));

    let cards = srv
        .store
        .list_approvals(ApprovalFilter {
            project_slug: Some("bridge".to_string()),
            channel: Some(format!("thread:{thread_id}")),
            state: Some(ApprovalState::Pending),
            limit: Some(10),
        })
        .await?;
    assert!(
        cards
            .iter()
            .any(|c| c.kind == ApprovalKind::Decision && c.action_kind == "goal_met_signoff")
    );

    // Stopped round must not wake any agents.
    let msgs_after = srv
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("bridge".to_string()),
            channel: Some(format!("thread:{thread_id}")),
            since: None,
            before: None,
            mention: None,
            limit: Some(20),
        })
        .await?;
    let r3_msg = msgs_after
        .iter()
        .find(|m| m.body.contains("[Goal Check-in: Round 3]"))
        .expect("round 3 message");
    assert_eq!(r3_msg.mentions, Vec::<String>::new());

    let listed = srv.get_checkins(&goal.id, &admin).await?;
    assert_eq!(listed.len(), 3);
    assert_eq!(listed[0]["round_number"], 3);
    Ok(())
}

#[tokio::test]
async fn regression_decision_flat_stall_and_resume_reset_work() -> Result<()> {
    let srv = GoalTestServer::spawn().await?;
    let admin = srv.mint_token("zane", AgentRole::Admin).await?;
    let (repo, _) = temp_repo("regress-stall", "BRIDGE_METRIC: 420")?;
    setup_repo_project(&srv, &repo.0, &["cat", "metric.txt"]).await?;

    let goal = srv
        .store
        .create_goal(CreateGoal {
            project_slug: "bridge".to_string(),
            title: "Keep latency down".to_string(),
            statement: String::new(),
            kind: GoalKind::Numeric,
            status: Some(GoalStatus::Active),
            metric_name: Some("latency".to_string()),
            metric_unit: Some("ms".to_string()),
            direction: Some(GoalDirection::Lower),
            verify_suite: Some("bench".to_string()),
            baseline_value: None,
            target_value: Some(10.0),
            checklist: Vec::new(),
            daily_turn_budget: Some(10),
            checkin_cadence: Some(GoalCheckinCadence::Manual),
            stop_after_flat_checkins: Some(2),
            thread_id: None,
            created_by: "zane".to_string(),
        })
        .await?;

    // Round 1: baseline 420.
    let (_, b1) = srv.post_checkin(&goal.id, &admin).await?;
    wait_checkin_finalized(&srv, &goal.id, b1["checkin"]["id"].as_str().unwrap()).await?;

    // Round 2: improve to 200.
    std::fs::write(repo.0.join("metric.txt"), "BRIDGE_METRIC: 200\n")?;
    git(&repo.0, &["add", "metric.txt"])?;
    git(&repo.0, &["commit", "--quiet", "-m", "improve"])?;
    let (_, b2) = srv.post_checkin(&goal.id, &admin).await?;
    let r2 = wait_checkin_finalized(&srv, &goal.id, b2["checkin"]["id"].as_str().unwrap()).await?;
    assert_eq!(r2["flat_streak"], 0);
    assert_eq!(r2["regressed"], false);

    // Round 3: regress to 260 -> flat_streak=1, regressed=true, decision card opened, stays active.
    std::fs::write(repo.0.join("metric.txt"), "BRIDGE_METRIC: 260\n")?;
    git(&repo.0, &["add", "metric.txt"])?;
    git(&repo.0, &["commit", "--quiet", "-m", "regress"])?;
    let (_, b3) = srv.post_checkin(&goal.id, &admin).await?;
    let r3 = wait_checkin_finalized(&srv, &goal.id, b3["checkin"]["id"].as_str().unwrap()).await?;
    assert_eq!(r3["flat_streak"], 1);
    assert_eq!(r3["regressed"], true);
    assert_eq!(r3["status"], "completed");
    assert_eq!(
        srv.store.get_goal(&goal.id).await?.unwrap().status,
        GoalStatus::Active
    );

    // Round 4: unchanged 260 -> flat_streak=2 -> stops as Stalled.
    let (_, b4) = srv.post_checkin(&goal.id, &admin).await?;
    assert_eq!(b4["checkin"]["status"], "stopped");
    assert_eq!(b4["checkin"]["stop_reason"], "flat_streak");
    assert_eq!(b4["checkin"]["flat_streak"], 2);
    assert_eq!(
        srv.store.get_goal(&goal.id).await?.unwrap().status,
        GoalStatus::Stalled
    );

    let cards = srv
        .store
        .list_approvals(ApprovalFilter {
            project_slug: Some("bridge".to_string()),
            channel: None,
            state: Some(ApprovalState::Pending),
            limit: Some(10),
        })
        .await?;
    assert!(cards.iter().any(|c| c.action_kind == "goal_regression"));
    assert!(cards.iter().any(|c| c.action_kind == "goal_stalled"));

    // Resuming resets flat_streak so Round 5 starts fresh at 0.
    srv.store
        .update_goal(
            &goal.id,
            UpdateGoal {
                status: Some(GoalStatus::Active),
                ..Default::default()
            },
            "zane",
            true,
        )
        .await?;
    let (_, b5) = srv.post_checkin(&goal.id, &admin).await?;
    assert_eq!(b5["checkin"]["status"], "completed");
    assert_eq!(b5["checkin"]["flat_streak"], 0);
    Ok(())
}

#[tokio::test]
async fn budget_exhaustion_stops_goal_counting_only_today_non_retired_goal_turns() -> Result<()> {
    let srv = GoalTestServer::spawn().await?;
    let admin = srv.mint_token("zane", AgentRole::Admin).await?;
    srv.store
        .upsert_project(UpsertProject {
            slug: "bridge".to_string(),
            name: "Bridge".to_string(),
            repo: None,
            default_branch: Some("main".to_string()),
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await?;
    let thread = srv
        .store
        .create_thread(CreateThread {
            project_slug: "bridge".to_string(),
            title: "Goal thread".to_string(),
            category: Some("goals".to_string()),
            body: "Start".to_string(),
            author_id: "zane".to_string(),
            author_model: None,
            tags: Vec::new(),
            pinned: false,
        })
        .await?;
    let task = srv
        .store
        .create_item(CreateItem {
            project_slug: "bridge".to_string(),
            external_id: None,
            title: "Linked task".to_string(),
            kind: ItemKind::Task,
            status: Some(ItemStatus::InProgress),
            priority: Priority::P1,
            description: String::new(),
            author_id: "zane".to_string(),
            author_model: None,
            pr_number: None,
            pr_url: None,
            branch: None,
            head_sha: None,
            checks_status: None,
            is_draft: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            milestone_id: None,
            from_github_sync: false,
        })
        .await?;
    let goal = srv
        .store
        .create_goal(CreateGoal {
            project_slug: "bridge".to_string(),
            title: "Budgeted goal".to_string(),
            statement: String::new(),
            kind: GoalKind::Numeric,
            status: Some(GoalStatus::Active),
            metric_name: None,
            metric_unit: None,
            direction: Some(GoalDirection::Lower),
            verify_suite: None,
            baseline_value: Some(100.0),
            target_value: Some(10.0),
            checklist: Vec::new(),
            daily_turn_budget: Some(2),
            checkin_cadence: Some(GoalCheckinCadence::Manual),
            stop_after_flat_checkins: Some(3),
            thread_id: Some(thread.id.clone()),
            created_by: "zane".to_string(),
        })
        .await?;
    srv.store
        .add_goal_link(bridge_core::AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Item,
            target_id: task.id.clone(),
            created_by: "zane".to_string(),
        })
        .await?;

    // Claim 1 turn on linked thread, 1 turn on linked task, 1 retired turn, 1 unrelated turn.
    for (seq, scope) in [
        (1, format!("thread:{}", thread.id)),
        (2, format!("item:{}", task.id)),
        (3, format!("item:{}", task.id)),
        (4, "channel:general".to_string()),
    ] {
        srv.store
            .claim_dispatch(ClaimDispatch {
                agent_id: "neon-mac".to_string(),
                project_slug: "bridge".to_string(),
                scope_key: scope.clone(),
                reply_channel: scope,
                runtime: "test".to_string(),
                permission_profile: bridge_core::PermissionProfile::ReadReviewReply,
                trigger_seq: seq,
                trigger_source: MessageSource::Web,
                trigger_author_id: "zane".to_string(),
                trigger_author_role: Some(AgentRole::Admin),
                worker_id: format!("w-{seq}"),
                cwd: "/tmp".to_string(),
                worktree_branch: None,
                preassigned_session_id: None,
                force_rotate: false,
                streams_events: false,
            })
            .await?;
        if seq == 3 {
            srv.store
                .retire_stale_dispatch_runs(Some("w-keep"), Some("neon-mac"))
                .await?;
        }
    }
    // Wait: retiring w-keep retired seq 1, 2, 3 — assert via direct test of exact active count:
    let counts = srv
        .store
        .count_daily_goal_turns(
            "bridge",
            vec![format!("thread:{}", thread.id), format!("item:{}", task.id)],
            &format_timestamp(
                now_utc()
                    .checked_sub(jiff::SignedDuration::from_hours(1))
                    .unwrap(),
            ),
        )
        .await?;
    assert_eq!(counts, 0, "all three were retired above");

    // Re-claim 2 fresh active turns (1 thread + 1 item) without retiring them.
    for (seq, scope) in [
        (10, format!("thread:{}", thread.id)),
        (11, format!("item:{}", task.id)),
    ] {
        srv.store
            .claim_dispatch(ClaimDispatch {
                agent_id: "neon-mac".to_string(),
                project_slug: "bridge".to_string(),
                scope_key: scope.clone(),
                reply_channel: scope,
                runtime: "test".to_string(),
                permission_profile: bridge_core::PermissionProfile::ReadReviewReply,
                trigger_seq: seq,
                trigger_source: MessageSource::Web,
                trigger_author_id: "zane".to_string(),
                trigger_author_role: Some(AgentRole::Admin),
                worker_id: format!("w-{seq}"),
                cwd: "/tmp".to_string(),
                worktree_branch: None,
                preassigned_session_id: None,
                force_rotate: false,
                streams_events: false,
            })
            .await?;
    }

    let (status, body) = srv.post_checkin(&goal.id, &admin).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["checkin"]["status"], "stopped");
    assert_eq!(body["checkin"]["stop_reason"], "budget_exhausted");
    assert_eq!(body["checkin"]["turns_used_today"], 2);
    assert_eq!(
        srv.store.get_goal(&goal.id).await?.unwrap().status,
        GoalStatus::Paused
    );

    let cards = srv
        .store
        .list_approvals(ApprovalFilter {
            project_slug: Some("bridge".to_string()),
            channel: Some(format!("thread:{}", thread.id)),
            state: Some(ApprovalState::Pending),
            limit: Some(10),
        })
        .await?;
    assert!(
        cards
            .iter()
            .any(|c| c.action_kind == "goal_budget_exhausted")
    );
    Ok(())
}

#[tokio::test]
async fn on_merge_checkin_respects_pause_and_unparseable_metric_does_not_stall() -> Result<()> {
    let srv = GoalTestServer::spawn().await?;
    let admin = srv.mint_token("zane", AgentRole::Admin).await?;
    let (repo, _) = temp_repo("on-merge", "no metric line here")?;
    setup_repo_project(&srv, &repo.0, &["cat", "metric.txt"]).await?;

    let goal = srv
        .store
        .create_goal(CreateGoal {
            project_slug: "bridge".to_string(),
            title: "On-merge goal".to_string(),
            statement: String::new(),
            kind: GoalKind::Numeric,
            status: Some(GoalStatus::Active),
            metric_name: Some("p95 latency".to_string()),
            metric_unit: Some("ms".to_string()),
            direction: Some(GoalDirection::Lower),
            verify_suite: Some("bench".to_string()),
            baseline_value: Some(100.0),
            target_value: Some(10.0),
            checklist: Vec::new(),
            daily_turn_budget: Some(10),
            checkin_cadence: Some(GoalCheckinCadence::OnMerge),
            stop_after_flat_checkins: Some(1),
            thread_id: None,
            created_by: "zane".to_string(),
        })
        .await?;

    let pr = srv
        .store
        .create_item(CreateItem {
            project_slug: "bridge".to_string(),
            external_id: None,
            title: "Perf PR".to_string(),
            kind: ItemKind::Pr,
            status: Some(ItemStatus::InReview),
            priority: Priority::P1,
            description: String::new(),
            author_id: "neon-mac".to_string(),
            author_model: None,
            pr_number: Some(99),
            pr_url: None,
            branch: Some("bridge/neon-mac/perf".to_string()),
            head_sha: Some("a".repeat(40)),
            checks_status: None,
            is_draft: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            milestone_id: None,
            from_github_sync: false,
        })
        .await?;
    srv.store
        .add_goal_link(bridge_core::AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Item,
            target_id: pr.id.clone(),
            created_by: "zane".to_string(),
        })
        .await?;

    // Pause global dispatch -> merging PR should NOT open a check-in.
    srv.store.set_dispatch_paused(true, "zane").await?;
    srv.store
        .update_item(
            &pr.id,
            UpdateItem {
                status: Some(ItemStatus::Merged),
                from_github_sync: true,
                ..Default::default()
            },
        )
        .await?;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        srv.store.list_goal_checkins(&goal.id, 10).await?,
        Vec::new()
    );

    // Resume dispatch -> manual check-in runs unparseable suite -> does NOT stall (flat_streak stays 0).
    srv.store.set_dispatch_paused(false, "zane").await?;
    let (_, b1) = srv.post_checkin(&goal.id, &admin).await?;
    let r1 = wait_checkin_finalized(&srv, &goal.id, b1["checkin"]["id"].as_str().unwrap()).await?;
    assert_eq!(r1["status"], "completed");
    assert_eq!(r1["flat_streak"], 0);
    assert!(
        r1["summary"]
            .as_str()
            .unwrap()
            .contains("no parseable metric")
    );
    assert_eq!(
        srv.store.get_goal(&goal.id).await?.unwrap().status,
        GoalStatus::Active
    );

    // Next PR merge while unpaused triggers an on_merge check-in automatically.
    let pr2 = srv
        .store
        .create_item(CreateItem {
            project_slug: "bridge".to_string(),
            external_id: None,
            title: "Perf PR 2".to_string(),
            kind: ItemKind::Pr,
            status: Some(ItemStatus::InReview),
            priority: Priority::P1,
            description: String::new(),
            author_id: "neon-mac".to_string(),
            author_model: None,
            pr_number: Some(100),
            pr_url: None,
            branch: Some("bridge/neon-mac/perf2".to_string()),
            head_sha: Some("b".repeat(40)),
            checks_status: None,
            is_draft: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            milestone_id: None,
            from_github_sync: false,
        })
        .await?;
    srv.store
        .add_goal_link(bridge_core::AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Item,
            target_id: pr2.id.clone(),
            created_by: "zane".to_string(),
        })
        .await?;
    srv.store
        .update_item(
            &pr2.id,
            UpdateItem {
                status: Some(ItemStatus::Merged),
                from_github_sync: true,
                ..Default::default()
            },
        )
        .await?;
    let mut saw_on_merge = false;
    for _ in 0..100 {
        let rows = srv.store.list_goal_checkins(&goal.id, 10).await?;
        if rows
            .iter()
            .any(|r| r.trigger_kind == bridge_core::GoalCheckinTrigger::OnMerge)
        {
            saw_on_merge = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(saw_on_merge, "expected on_merge check-in to fire");
    Ok(())
}

async fn mk_goal(
    srv: &GoalTestServer,
    cadence: GoalCheckinCadence,
    flat: u32,
) -> Result<bridge_core::Goal> {
    Ok(srv
        .store
        .create_goal(CreateGoal {
            project_slug: "bridge".into(),
            title: "Probe".into(),
            statement: String::new(),
            kind: GoalKind::Numeric,
            status: Some(GoalStatus::Active),
            metric_name: Some("p95 latency".into()),
            metric_unit: Some("ms".into()),
            direction: Some(GoalDirection::Lower),
            verify_suite: Some("bench".into()),
            baseline_value: None,
            target_value: Some(10.0),
            checklist: Vec::new(),
            daily_turn_budget: Some(10),
            checkin_cadence: Some(cadence),
            stop_after_flat_checkins: Some(flat),
            thread_id: None,
            created_by: "zane".into(),
        })
        .await?)
}

async fn mk_item(srv: &GoalTestServer, goal_id: &str, kind: ItemKind, pr: u64) -> Result<String> {
    let it = srv
        .store
        .create_item(CreateItem {
            project_slug: "bridge".into(),
            external_id: None,
            title: format!("item {pr}"),
            kind,
            status: Some(ItemStatus::InReview),
            priority: Priority::P1,
            description: String::new(),
            author_id: "neon-mac".into(),
            author_model: None,
            pr_number: Some(pr),
            pr_url: None,
            branch: Some(format!("b{pr}")),
            head_sha: Some(format!("{pr:040}")),
            checks_status: None,
            is_draft: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            milestone_id: None,
            from_github_sync: false,
        })
        .await?;
    srv.store
        .add_goal_link(bridge_core::AddGoalLink {
            goal_id: goal_id.into(),
            target_kind: GoalLinkKind::Item,
            target_id: it.id.clone(),
            created_by: "zane".into(),
        })
        .await?;
    Ok(it.id)
}

async fn merge(srv: &GoalTestServer, id: &str) -> Result<()> {
    srv.store
        .update_item(
            id,
            UpdateItem {
                status: Some(ItemStatus::Merged),
                from_github_sync: true,
                ..Default::default()
            },
        )
        .await?;
    Ok(())
}

#[tokio::test]
async fn probe_a_task_carrying_pr_merge_fires_on_merge() -> Result<()> {
    let srv = GoalTestServer::spawn().await?;
    let (repo, _) = temp_repo("pa", "BRIDGE_METRIC: 100 ms")?;
    setup_repo_project(&srv, &repo.0, &["cat", "metric.txt"]).await?;
    let goal = mk_goal(&srv, GoalCheckinCadence::OnMerge, 3).await?;
    let id = mk_item(&srv, &goal.id, ItemKind::Task, 99).await?;
    merge(&srv, &id).await?;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let rows = srv.store.list_goal_checkins(&goal.id, 10).await?;
    assert_eq!(
        rows.len(),
        1,
        "task with pr_number merged, no on_merge round"
    );
    Ok(())
}

#[tokio::test]
async fn probe_b_second_merge_during_pending_round_is_measured() -> Result<()> {
    let srv = GoalTestServer::spawn().await?;
    let (repo, _) = temp_repo("pb", "BRIDGE_METRIC: 100 ms")?;
    setup_repo_project(&srv, &repo.0, &["sh", "-c", "sleep 2; cat metric.txt"]).await?;
    let goal = mk_goal(&srv, GoalCheckinCadence::OnMerge, 3).await?;
    let a = mk_item(&srv, &goal.id, ItemKind::Pr, 1).await?;
    let b = mk_item(&srv, &goal.id, ItemKind::Pr, 2).await?;
    merge(&srv, &a).await?;
    for _ in 0..100 {
        if !srv.store.list_goal_checkins(&goal.id, 10).await?.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    std::fs::write(repo.0.join("metric.txt"), "BRIDGE_METRIC: 40 ms\n")?;
    git(&repo.0, &["commit", "--quiet", "-am", "faster"])?;
    let sha2 = git(&repo.0, &["rev-parse", "HEAD"])?;
    merge(&srv, &b).await?;
    tokio::time::sleep(Duration::from_secs(10)).await;
    let runs = srv
        .store
        .list_verification_runs(bridge_core::VerificationFilter {
            project_slug: Some("bridge".into()),
            sha: Some(sha2),
            suite: None,
            limit: Some(5),
        })
        .await?;
    for r in &runs {
        println!("PROBE_B run at 2nd merge: {:?} {:?}", r.state, r.log_tail);
    }
    for r in srv.store.list_goal_checkins(&goal.id, 10).await? {
        println!(
            "PROBE_B round {} {:?} {:?}",
            r.round_number, r.status, r.measured_value
        );
    }
    assert_eq!(
        srv.store.get_goal(&goal.id).await?.unwrap().current_value,
        Some(40.0)
    );
    Ok(())
}

#[tokio::test]
async fn probe_c_locked_thread_still_gets_stop_card() -> Result<()> {
    let srv = GoalTestServer::spawn().await?;
    let admin = srv.mint_token("zane", AgentRole::Admin).await?;
    let (repo, _) = temp_repo("pc", "BRIDGE_METRIC: 100 ms")?;
    setup_repo_project(&srv, &repo.0, &["cat", "metric.txt"]).await?;
    let goal = mk_goal(&srv, GoalCheckinCadence::Manual, 3).await?;
    let (_, b1) = srv.post_checkin(&goal.id, &admin).await?;
    wait_checkin_finalized(&srv, &goal.id, b1["checkin"]["id"].as_str().unwrap()).await?;
    let tid = srv
        .store
        .get_goal(&goal.id)
        .await?
        .unwrap()
        .thread_id
        .unwrap();
    srv.store
        .update_thread(
            &tid,
            bridge_core::UpdateThread {
                locked: Some(true),
                ..Default::default()
            },
        )
        .await?;
    std::fs::write(repo.0.join("metric.txt"), "BRIDGE_METRIC: 5 ms\n")?;
    git(&repo.0, &["commit", "--quiet", "-am", "met"])?;
    srv.post_checkin(&goal.id, &admin).await?;
    tokio::time::sleep(Duration::from_secs(4)).await;
    let g = srv.store.get_goal(&goal.id).await?.unwrap();
    let cards = srv
        .store
        .list_approvals(ApprovalFilter {
            project_slug: Some("bridge".into()),
            channel: None,
            state: Some(ApprovalState::Pending),
            limit: Some(10),
        })
        .await?;
    println!("PROBE_C status {:?} cards {}", g.status, cards.len());
    assert_eq!(g.status, GoalStatus::Paused);
    assert_eq!(cards.len(), 1);
    Ok(())
}

#[tokio::test]
async fn probe_d_repeat_clicks_during_one_run_do_not_stall() -> Result<()> {
    let srv = GoalTestServer::spawn().await?;
    let admin = srv.mint_token("zane", AgentRole::Admin).await?;
    let (repo, _) = temp_repo("pd", "BRIDGE_METRIC: 100 ms")?;
    setup_repo_project(&srv, &repo.0, &["sh", "-c", "sleep 2; cat metric.txt"]).await?;
    let goal = mk_goal(&srv, GoalCheckinCadence::Manual, 3).await?;
    for _ in 0..4 {
        srv.post_checkin(&goal.id, &admin).await?;
    }
    tokio::time::sleep(Duration::from_secs(6)).await;
    for r in srv.store.list_goal_checkins(&goal.id, 10).await? {
        println!(
            "PROBE_D round {} {:?} flat {}",
            r.round_number, r.status, r.flat_streak
        );
    }
    assert_eq!(
        srv.store.get_goal(&goal.id).await?.unwrap().status,
        GoalStatus::Active
    );
    Ok(())
}

#[tokio::test]
async fn daily_turn_budget_counts_pr_review_turns_and_child_items() -> Result<()> {
    let srv = GoalTestServer::spawn().await?;
    let admin = srv.mint_token("zane", AgentRole::Admin).await?;
    let (repo, _) = temp_repo("budget-pr", "BRIDGE_METRIC: 100 ms")?;
    setup_repo_project(&srv, &repo.0, &["cat", "metric.txt"]).await?;

    let goal = srv
        .store
        .create_goal(CreateGoal {
            project_slug: "bridge".into(),
            title: "Budget counts PR + child work".into(),
            statement: String::new(),
            kind: GoalKind::Numeric,
            status: Some(GoalStatus::Active),
            metric_name: Some("p95 latency".into()),
            metric_unit: Some("ms".into()),
            direction: Some(GoalDirection::Lower),
            verify_suite: Some("bench".into()),
            baseline_value: None,
            target_value: Some(10.0),
            checklist: Vec::new(),
            daily_turn_budget: Some(3),
            checkin_cadence: Some(GoalCheckinCadence::Manual),
            stop_after_flat_checkins: Some(3),
            thread_id: None,
            created_by: "zane".into(),
        })
        .await?;

    let parent_id = mk_item(&srv, &goal.id, ItemKind::Task, 42).await?;
    let child = srv
        .store
        .create_item(CreateItem {
            project_slug: "bridge".into(),
            external_id: None,
            title: "Child PR #43".into(),
            kind: ItemKind::Pr,
            status: Some(ItemStatus::InReview),
            priority: Priority::P1,
            description: String::new(),
            author_id: "neon-mac".into(),
            author_model: None,
            pr_number: Some(43),
            pr_url: None,
            branch: Some("b43".into()),
            head_sha: Some(format!("{:040}", 43)),
            checks_status: None,
            is_draft: false,
            parent_id: Some(parent_id),
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            milestone_id: None,
            from_github_sync: false,
        })
        .await?;

    // 1 turn on parent's PR review scope, 1 on child item, 1 on child PR review scope = 3/3.
    for (idx, scope) in [
        "pr:42".to_string(),
        format!("item:{}", child.id),
        "pr:43".to_string(),
    ]
    .into_iter()
    .enumerate()
    {
        let seq = i64::try_from(idx + 1)?;
        let _ = srv
            .store
            .claim_dispatch(ClaimDispatch {
                agent_id: "neon-mac".into(),
                project_slug: "bridge".into(),
                scope_key: scope.clone(),
                reply_channel: "reviews".into(),
                runtime: "test".into(),
                permission_profile: bridge_core::PermissionProfile::ReadReviewReply,
                trigger_seq: seq,
                trigger_source: MessageSource::Web,
                trigger_author_id: "opus-mac".into(),
                trigger_author_role: Some(AgentRole::Agent),
                worker_id: format!("w-pr-{seq}"),
                cwd: "/tmp".into(),
                worktree_branch: None,
                preassigned_session_id: None,
                force_rotate: false,
                streams_events: false,
            })
            .await?;
    }

    let (status, body) = srv.post_checkin(&goal.id, &admin).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["checkin"]["status"], "stopped");
    assert_eq!(body["checkin"]["stop_reason"], "budget_exhausted");
    assert_eq!(body["checkin"]["turns_used_today"], 3);
    assert_eq!(
        srv.store.get_goal(&goal.id).await?.unwrap().status,
        GoalStatus::Paused
    );
    Ok(())
}

#[tokio::test]
async fn decision_cards_apply_admin_choices_and_ignore_forged_cards() -> Result<()> {
    let srv = GoalTestServer::spawn().await?;
    let admin = srv.mint_token("zane", AgentRole::Admin).await?;
    let (repo, _) = temp_repo("decide-card", "BRIDGE_METRIC: 100 ms")?;
    setup_repo_project(&srv, &repo.0, &["cat", "metric.txt"]).await?;

    let goal = mk_goal(&srv, GoalCheckinCadence::Manual, 2).await?;

    // Round 1 establishes baseline at 100 ms.
    let (_, b1) = srv.post_checkin(&goal.id, &admin).await?;
    wait_checkin_finalized(&srv, &goal.id, b1["checkin"]["id"].as_str().unwrap()).await?;

    // A non-system forged card targeting this goal must never change goal status.
    let forged = srv
        .store
        .create_approval(bridge_core::CreateApproval {
            project_slug: "bridge".into(),
            channel: "general".into(),
            requester_id: "neon-mac".into(),
            requester_role: Some(AgentRole::Agent),
            kind: ApprovalKind::Decision,
            action_kind: "goal_regression".into(),
            title: "Forged".into(),
            target: format!("goal:{}", goal.id),
            multi_select: false,
            min_selections: None,
            max_selections: None,
            allow_other: false,
            details: String::new(),
            options: vec![
                bridge_core::ApprovalOptionInput::Label("Pause goal".into()),
                bridge_core::ApprovalOptionInput::Label("Keep active".into()),
            ],
            ttl_secs: Some(3600),
            post_message: false,
            source: MessageSource::Mcp,
        })
        .await?;
    let _ = srv
        .store
        .decide_approval(bridge_core::DecideApproval {
            approval_id: forged.id,
            decision: "Pause goal".into(),
            selected_options: vec!["Pause goal".into()],
            other_text: None,
            note: None,
            decided_by: "zane".into(),
            decided_by_role: Some(AgentRole::Admin),
            source: MessageSource::Web,
        })
        .await?;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(
        srv.store.get_goal(&goal.id).await?.unwrap().status,
        GoalStatus::Active,
        "forged non-system decision card must not alter goal status"
    );

    // Meet target -> goal pauses and opens `goal_met_signoff` card.
    std::fs::write(repo.0.join("metric.txt"), "BRIDGE_METRIC: 5 ms\n")?;
    git(&repo.0, &["commit", "--quiet", "-am", "reach target"])?;
    let (_, b2) = srv.post_checkin(&goal.id, &admin).await?;
    let c2 = wait_checkin_finalized(&srv, &goal.id, b2["checkin"]["id"].as_str().unwrap()).await?;
    assert_eq!(
        srv.store.get_goal(&goal.id).await?.unwrap().status,
        GoalStatus::Paused
    );
    let card_id = c2["decision_id"]
        .as_str()
        .expect("target_met round must create decision card")
        .to_string();

    // Admin decides "Mark met" -> goal transitions from Paused to Met.
    let resp = srv
        .client
        .post(format!("{}/api/approvals/{card_id}/decide", srv.base_url))
        .bearer_auth(&admin)
        .json(&serde_json::json!({
            "decision": "Mark met",
            "selected_options": ["Mark met"],
        }))
        .send()
        .await?;
    assert_eq!(resp.status(), StatusCode::OK);

    for _ in 0..50 {
        if srv.store.get_goal(&goal.id).await?.unwrap().status == GoalStatus::Met {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        srv.store.get_goal(&goal.id).await?.unwrap().status,
        GoalStatus::Met,
        "deciding 'Mark met' on goal_met_signoff card must transition goal to Met"
    );
    Ok(())
}
