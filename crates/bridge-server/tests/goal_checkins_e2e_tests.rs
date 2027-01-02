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
    AgentRole, ApprovalFilter, ApprovalKind, ApprovalState, BridgeStore, ClaimDispatch,
    CompleteDispatchRun, CreateGoal, CreateItem, CreateThread, CreateToken, CreateVerificationRun,
    DispatchRunState, GoalCheckinCadence, GoalCheckinStatus, GoalDirection, GoalEvidenceSource,
    GoalKind, GoalLinkKind, GoalStatus, HubEvent, ItemKind, ItemStatus, MessageSource,
    PermissionProfile, Priority, ProjectDispatchSettingsPatch, ReadMessagesFilter,
    RecordGoalEvidence, RegisterAgent, SYSTEM_AUTHOR_ID, SessionState, UpdateGoal, UpdateItem,
    UpdateVerificationRun, UpsertProject, VerificationState, VerifySuite, format_timestamp,
    now_utc, thread_channel,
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
                main_checks: None,
            },
            DiscordBridgeStatus::default(),
        );
        let build_leases = Arc::new(bridge_server::BuildLeaseService::new_for_test(8, 15.0, 0.0));
        let hooks = Arc::new(
            GitHubBridgeHooks::new(Arc::clone(&store), gh_bridge, None, bridges.clone())
                .with_build_leases(Arc::clone(&build_leases)),
        );
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let base_url = format!("http://{}", listener.local_addr()?);
        let state = AppState::new(
            Arc::clone(&store),
            hooks,
            AuthConfig::fail_closed(),
            bridges,
            base_url.clone(),
        )
        .with_build_leases(build_leases);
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
            let needs_card = row.stop_reason.is_some() || row.regressed;
            if !needs_card || row.decision_id.is_some() {
                return Ok(serde_json::to_value(row)?);
            }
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
            is_fork: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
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
            is_fork: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await?;
    for id in [&blocked_item.id, &active_item.id] {
        srv.store
            .add_goal_link(bridge_core::AddGoalLink {
                goal_id: goal.id.clone(),
                target_kind: GoalLinkKind::Item,
                target_id: id.clone(),
                checklist_item_id: None,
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
            exclude_subagent_channels: false,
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

    // Move `active_item` out of `in_progress` so Round 2 on the unchanged `main_sha_1` is not
    // shielded by active linked work, reuses the passing run without duplicating `hub_measured`
    // evidence, and increments `flat_streak` to 1.
    srv.store
        .update_item(
            &active_item.id,
            UpdateItem {
                status: Some(ItemStatus::Ready),
                ..Default::default()
            },
        )
        .await?;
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
            exclude_subagent_channels: false,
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

    let all_cards = srv
        .store
        .list_approvals(ApprovalFilter {
            project_slug: Some("bridge".to_string()),
            channel: None,
            state: None,
            limit: Some(10),
        })
        .await?;
    assert!(
        all_cards
            .iter()
            .any(|c| c.action_kind == "goal_regression" && c.state == ApprovalState::Cancelled),
        "older round 3 regression card must be cancelled once round 4 finalizes"
    );
    let pending_cards: Vec<_> = all_cards
        .iter()
        .filter(|c| c.state == ApprovalState::Pending)
        .collect();
    assert_eq!(pending_cards.len(), 1);
    assert_eq!(pending_cards[0].action_kind, "goal_stalled");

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
            is_fork: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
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
            checklist_item_id: None,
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
                coalesced_seqs: Vec::new(),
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
                coalesced_seqs: Vec::new(),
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
            is_fork: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await?;
    srv.store
        .add_goal_link(bridge_core::AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Item,
            target_id: pr.id.clone(),
            checklist_item_id: None,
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
            is_fork: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await?;
    srv.store
        .add_goal_link(bridge_core::AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Item,
            target_id: pr2.id.clone(),
            checklist_item_id: None,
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
            is_fork: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await?;
    srv.store
        .add_goal_link(bridge_core::AddGoalLink {
            goal_id: goal_id.into(),
            target_kind: GoalLinkKind::Item,
            target_id: it.id.clone(),
            checklist_item_id: None,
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
            is_fork: false,
            parent_id: Some(parent_id),
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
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
                coalesced_seqs: Vec::new(),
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
            session_run_id: None,
        })
        .await?;
    let _ = srv
        .store
        .decide_approval(bridge_core::DecideApproval {
            approval_id: forged.id,
            decision: "Pause goal".into(),
            selected_options: vec!["Pause goal".into()],
            other_text: None,
            allowed_command: None,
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

#[tokio::test]
async fn stale_signoff_and_regression_cards_cannot_act_on_current_goal_state() -> Result<()> {
    let srv = GoalTestServer::spawn().await?;
    let admin = srv.mint_token("zane", AgentRole::Admin).await?;
    let (repo, _) = temp_repo("stale-cards", "BRIDGE_METRIC: 5 ms")?;
    setup_repo_project(&srv, &repo.0, &["cat", "metric.txt"]).await?;

    // Target 10 ms (lower is better).
    let goal = mk_goal(&srv, GoalCheckinCadence::Manual, 3).await?;

    // Part A (exact repro): Round 1 measures 5 ms -> goal pauses and opens sign-off card.
    let (_, b1) = srv.post_checkin(&goal.id, &admin).await?;
    let c1 = wait_checkin_finalized(&srv, &goal.id, b1["checkin"]["id"].as_str().unwrap()).await?;
    assert_eq!(
        srv.store.get_goal(&goal.id).await?.unwrap().status,
        GoalStatus::Paused
    );
    let card1_id = c1["decision_id"]
        .as_str()
        .expect("round 1 target_met must open sign-off card")
        .to_string();

    // Leave round 1 card undecided; resume the goal in Goals -> round 1 card is cancelled.
    srv.store
        .update_goal(
            &goal.id,
            bridge_core::UpdateGoal {
                status: Some(GoalStatus::Active),
                ..Default::default()
            },
            "zane",
            true,
        )
        .await?;
    assert_eq!(
        srv.store.get_approval(&card1_id).await?.unwrap().state,
        ApprovalState::Cancelled,
        "resuming a goal must cancel its older pending decision card"
    );

    // Round 2 measures 900 ms, then admin pauses the goal again.
    std::fs::write(repo.0.join("metric.txt"), "BRIDGE_METRIC: 900 ms\n")?;
    git(&repo.0, &["commit", "--quiet", "-am", "regressed 900ms"])?;
    let (_, b2) = srv.post_checkin(&goal.id, &admin).await?;
    wait_checkin_finalized(&srv, &goal.id, b2["checkin"]["id"].as_str().unwrap()).await?;
    srv.store
        .update_goal(
            &goal.id,
            bridge_core::UpdateGoal {
                status: Some(GoalStatus::Paused),
                ..Default::default()
            },
            "zane",
            true,
        )
        .await?;

    // Choosing "Mark met" on the round 1 card must be rejected and leave goal Paused @ 900 ms.
    let resp = srv
        .client
        .post(format!("{}/api/approvals/{card1_id}/decide", srv.base_url))
        .bearer_auth(&admin)
        .json(&serde_json::json!({
            "decision": "Mark met",
            "selected_options": ["Mark met"],
        }))
        .send()
        .await?;
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    let g_after_a = srv.store.get_goal(&goal.id).await?.unwrap();
    assert_eq!(g_after_a.status, GoalStatus::Paused);
    assert_eq!(g_after_a.current_value, Some(900.0));

    // Part B: Even on the latest round without resuming, tightening target_value so target is
    // no longer met must stop "Mark met" from transitioning the goal to Met.
    srv.store
        .update_goal(
            &goal.id,
            bridge_core::UpdateGoal {
                status: Some(GoalStatus::Active),
                ..Default::default()
            },
            "zane",
            true,
        )
        .await?;
    std::fs::write(repo.0.join("metric.txt"), "BRIDGE_METRIC: 5 ms\n")?;
    git(&repo.0, &["commit", "--quiet", "-am", "back to 5ms"])?;
    let (_, b3) = srv.post_checkin(&goal.id, &admin).await?;
    let c3 = wait_checkin_finalized(&srv, &goal.id, b3["checkin"]["id"].as_str().unwrap()).await?;
    let card3_id = c3["decision_id"]
        .as_str()
        .expect("round 3 target_met must open sign-off card")
        .to_string();
    // Tighten target from 10 ms to 2 ms while still Paused -> 5 ms no longer meets target.
    srv.store
        .update_goal(
            &goal.id,
            bridge_core::UpdateGoal {
                target_value: Some(2.0),
                ..Default::default()
            },
            "zane",
            true,
        )
        .await?;
    let resp = srv
        .client
        .post(format!("{}/api/approvals/{card3_id}/decide", srv.base_url))
        .bearer_auth(&admin)
        .json(&serde_json::json!({
            "decision": "Mark met",
            "selected_options": ["Mark met"],
        }))
        .send()
        .await?;
    assert_eq!(resp.status(), StatusCode::OK);
    for _ in 0..50 {
        let rows = srv.store.list_goal_checkins(&goal.id, 10).await?;
        if rows.iter().any(|c| {
            c.decision_id.as_deref() == Some(card3_id.as_str()) && c.decision_applied_at.is_some()
        }) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        srv.store.get_goal(&goal.id).await?.unwrap().status,
        GoalStatus::Paused,
        "Mark met must re-check goal_target_met and leave unmet goal Paused"
    );

    // Part C: An older round's pending regression card must NOT act after a newer round finalizes
    // (even when the goal stayed Active with no resume in between).
    srv.store
        .update_goal(
            &goal.id,
            bridge_core::UpdateGoal {
                status: Some(GoalStatus::Active),
                ..Default::default()
            },
            "zane",
            true,
        )
        .await?;
    // Round 4: 50 ms (regression from 5 ms -> opens `goal_regression` card4, goal stays Active).
    std::fs::write(repo.0.join("metric.txt"), "BRIDGE_METRIC: 50 ms\n")?;
    git(&repo.0, &["commit", "--quiet", "-am", "50ms"])?;
    let (_, b4) = srv.post_checkin(&goal.id, &admin).await?;
    let c4 = wait_checkin_finalized(&srv, &goal.id, b4["checkin"]["id"].as_str().unwrap()).await?;
    let card4_id = c4["decision_id"]
        .as_str()
        .expect("round 4 regression must open goal_regression card")
        .to_string();
    // Round 5: 120 ms (regression from 50 ms -> opens card5 and cancels older pending card4).
    std::fs::write(repo.0.join("metric.txt"), "BRIDGE_METRIC: 120 ms\n")?;
    git(&repo.0, &["commit", "--quiet", "-am", "120ms regressed"])?;
    let (_, b5) = srv.post_checkin(&goal.id, &admin).await?;
    let c5 = wait_checkin_finalized(&srv, &goal.id, b5["checkin"]["id"].as_str().unwrap()).await?;
    let reg_card_id = c5["decision_id"]
        .as_str()
        .expect("regression round must open goal_regression card")
        .to_string();
    assert_eq!(
        srv.store.get_approval(&card4_id).await?.unwrap().state,
        ApprovalState::Cancelled,
        "opening a newer decision card must cancel older pending cards for the same goal"
    );
    // Round 6: 40 ms (improves -> no new card, finalizing round 6 cancels outdated round 5 card).
    std::fs::write(repo.0.join("metric.txt"), "BRIDGE_METRIC: 40 ms\n")?;
    git(&repo.0, &["commit", "--quiet", "-am", "40ms improved"])?;
    let (_, b6) = srv.post_checkin(&goal.id, &admin).await?;
    wait_checkin_finalized(&srv, &goal.id, b6["checkin"]["id"].as_str().unwrap()).await?;
    assert_eq!(
        srv.store.get_approval(&reg_card_id).await?.unwrap().state,
        ApprovalState::Cancelled,
        "finalizing a newer round must cancel pending decision cards from earlier rounds"
    );

    // Deciding the outdated round-5 regression card "Pause goal" must return 409 Conflict
    // and leave the goal Active.
    let resp = srv
        .client
        .post(format!(
            "{}/api/approvals/{reg_card_id}/decide",
            srv.base_url
        ))
        .bearer_auth(&admin)
        .json(&serde_json::json!({
            "decision": "Pause goal",
            "selected_options": ["Pause goal"],
        }))
        .send()
        .await?;
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    assert_eq!(
        srv.store.get_goal(&goal.id).await?.unwrap().status,
        GoalStatus::Active,
        "outdated regression card from an older round must not pause the goal"
    );
    Ok(())
}

#[tokio::test]
async fn unapplied_decided_card_is_reconciled_once_when_live_event_is_missed() -> Result<()> {
    // Standalone store with NO live background worker -> simulates hub restart / lagged stream.
    let store = Arc::new(SqliteStore::open_in_memory()?);
    store
        .upsert_project(UpsertProject {
            slug: "bridge".into(),
            name: "Bridge".into(),
            repo: None,
            default_branch: Some("main".into()),
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await?;
    let goal = store
        .create_goal(CreateGoal {
            project_slug: "bridge".into(),
            title: "Checklist target".into(),
            statement: String::new(),
            kind: GoalKind::Checklist,
            status: Some(GoalStatus::Active),
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            target_value: None,
            checklist: vec![bridge_core::GoalChecklistItem {
                id: "c1".into(),
                text: "Ship".into(),
                done: true,
                proof: None,
            }],
            daily_turn_budget: Some(10),
            checkin_cadence: Some(GoalCheckinCadence::Manual),
            stop_after_flat_checkins: Some(3),
            thread_id: None,
            created_by: "zane".into(),
        })
        .await?;

    let checkin = store
        .create_goal_checkin(bridge_core::CreateGoalCheckin {
            goal_id: goal.id.clone(),
            trigger_kind: bridge_core::GoalCheckinTrigger::Manual,
            trigger_ref: "manual:recover:1".into(),
            target_sha: None,
            verification_run_id: None,
            expected_command: Vec::new(),
            turns_used_today: 0,
            summary: "Checklist done".into(),
            skip_if_pending: true,
        })
        .await?
        .unwrap();
    let (finalized, paused_goal, _) = store
        .finalize_goal_checkin(bridge_core::FinalizeGoalCheckin {
            checkin_id: checkin.id.clone(),
            parsed_metric: None,
            verification_run_id: None,
            evidence_summary: String::new(),
            expected_sha: None,
            recorded_by: bridge_core::SYSTEM_AUTHOR_ID.into(),
            turns_used_today: 0,
            summary: "Checklist done".into(),
            cancel: false,
            allow_flat_increment: true,
        })
        .await?
        .unwrap();
    assert_eq!(paused_goal.status, GoalStatus::Paused);
    assert_eq!(
        finalized.stop_reason,
        Some(bridge_core::GoalStopReason::TargetMet)
    );

    // Finding #4 check: fresh finalized round is skipped by 60s age filter, returned with 0s.
    assert!(
        store
            .list_unposted_finalized_goal_checkins(60)
            .await?
            .is_empty(),
        "rounds finalized within 60s must be skipped by the unposted sweep"
    );
    assert_eq!(
        store.list_unposted_finalized_goal_checkins(0).await?.len(),
        1
    );

    // Finding #4 check: ensure_goal_checkin_decision_card is strictly idempotent (no duplicate card).
    let card_req = || bridge_core::CreateApproval {
        project_slug: "bridge".into(),
        channel: "general".into(),
        requester_id: bridge_core::SYSTEM_AUTHOR_ID.into(),
        requester_role: Some(AgentRole::Admin),
        kind: ApprovalKind::Decision,
        action_kind: "goal_met_signoff".into(),
        title: "Goal target met".into(),
        target: format!("goal:{}", goal.id),
        multi_select: false,
        min_selections: None,
        max_selections: None,
        allow_other: true,
        details: String::new(),
        options: vec![
            bridge_core::ApprovalOptionInput::Label("Mark met".into()),
            bridge_core::ApprovalOptionInput::Label("Keep paused".into()),
        ],
        ttl_secs: Some(3600),
        post_message: false,
        source: MessageSource::System,
        session_run_id: None,
    };
    let card_id_1 = store
        .ensure_goal_checkin_decision_card(&checkin.id, card_req())
        .await?
        .expect("latest finalized round must open a decision card");
    let card_id_2 = store
        .ensure_goal_checkin_decision_card(&checkin.id, card_req())
        .await?
        .expect("re-ensuring same round must return existing decision card ID");
    assert_eq!(
        card_id_1, card_id_2,
        "concurrent/duplicate sweep must reuse the existing decision card ID"
    );
    assert_eq!(
        store
            .list_approvals(ApprovalFilter {
                project_slug: Some("bridge".into()),
                channel: None,
                state: None,
                limit: Some(10),
            })
            .await?
            .len(),
        1,
        "only one decision card may exist for the round"
    );
    // attach_goal_checkin_message must never overwrite an existing decision_id.
    let reattached = store
        .attach_goal_checkin_message(&checkin.id, None, None, Some("apr-orphan".into()))
        .await?;
    assert_eq!(reattached.decision_id.as_deref(), Some(card_id_1.as_str()));

    // Decide the card while no live worker is listening.
    let _ = store
        .decide_approval(bridge_core::DecideApproval {
            approval_id: card_id_1.clone(),
            decision: "Mark met".into(),
            selected_options: vec!["Mark met".into()],
            other_text: None,
            allowed_command: None,
            note: None,
            decided_by: "zane".into(),
            decided_by_role: Some(AgentRole::Admin),
            source: MessageSource::Web,
        })
        .await?;
    assert_eq!(
        store.get_goal(&goal.id).await?.unwrap().status,
        GoalStatus::Paused
    );

    // 60s sweep discovery finds the unapplied decided card and applies it once.
    assert_eq!(
        store.list_unapplied_goal_checkin_decisions().await?,
        vec![card_id_1.clone()]
    );
    let applied = store.apply_goal_checkin_decision(&card_id_1).await?;
    assert_eq!(applied.unwrap().status, GoalStatus::Met);
    assert!(
        store
            .list_unapplied_goal_checkin_decisions()
            .await?
            .is_empty(),
        "applied decision must not be returned again by the sweep"
    );
    let after = store.list_goal_checkins(&goal.id, 5).await?;
    assert!(after[0].decision_applied_at.is_some());

    // Even if goal is later moved back to Paused, re-applying the same card is a strict no-op.
    store
        .update_goal(
            &goal.id,
            bridge_core::UpdateGoal {
                status: Some(GoalStatus::Paused),
                ..Default::default()
            },
            "zane",
            true,
        )
        .await?;
    assert!(
        store
            .apply_goal_checkin_decision(&card_id_1)
            .await?
            .is_none()
    );
    assert_eq!(
        store.get_goal(&goal.id).await?.unwrap().status,
        GoalStatus::Paused
    );
    Ok(())
}

#[tokio::test]
async fn client_cannot_squat_goal_checkin_external_ref_prefix() -> Result<()> {
    let srv = GoalTestServer::spawn().await?;
    let admin = srv.mint_token("zane", AgentRole::Admin).await?;
    let agent = srv.mint_token("neon-mac", AgentRole::Agent).await?;
    let (repo, _) = temp_repo("ext-ref", "BRIDGE_METRIC: 80 ms")?;
    setup_repo_project(&srv, &repo.0, &["cat", "metric.txt"]).await?;

    let goal = mk_goal(&srv, GoalCheckinCadence::Manual, 3).await?;
    let squatted_ref = format!(
        "{}{}:round-1",
        bridge_core::GOAL_CHECKIN_EXTERNAL_REF_PREFIX,
        goal.id
    );

    // Client POST with reserved `goal-checkin:` prefix (or leading whitespace) must be rejected.
    for candidate in [&squatted_ref, &format!("  {squatted_ref}")] {
        let resp = srv
            .client
            .post(format!("{}/api/messages", srv.base_url))
            .bearer_auth(&agent)
            .json(&serde_json::json!({
                "project_slug": "bridge",
                "channel": "general",
                "body": "squat attempt",
                "external_ref": candidate,
            }))
            .send()
            .await?;
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "client post using reserved goal-checkin: prefix must be rejected"
        );
    }

    // Hub's own round 1 check-in message must still post cleanly with that exact external_ref.
    let (_, b1) = srv.post_checkin(&goal.id, &admin).await?;
    let c1 = wait_checkin_finalized(&srv, &goal.id, b1["checkin"]["id"].as_str().unwrap()).await?;
    assert!(
        c1["message_seq"].as_i64().is_some(),
        "hub check-in message must post cleanly after blocked client squat"
    );
    let tid = c1["thread_id"].as_str().unwrap();
    let msgs = srv
        .store
        .read_messages(bridge_core::ReadMessagesFilter {
            project_slug: Some("bridge".into()),
            channel: Some(bridge_core::thread_channel(tid)),
            ..Default::default()
        })
        .await?;
    assert!(
        msgs.iter()
            .any(|m| m.external_ref.as_deref() == Some(squatted_ref.as_str()))
    );
    Ok(())
}

#[tokio::test]
async fn locked_thread_general_fallback_omits_agent_mentions() -> Result<()> {
    let srv = GoalTestServer::spawn().await?;
    let admin = srv.mint_token("zane", AgentRole::Admin).await?;
    let (repo, _) = temp_repo("fallback-mentions", "BRIDGE_METRIC: 100 ms")?;
    setup_repo_project(&srv, &repo.0, &["cat", "metric.txt"]).await?;

    // Register two dispatch-enabled agents from distinct model families.
    for (id, model) in [
        ("opus-mac", "claude-opus-5.6"),
        ("neon-mac", "gemini-neon-high"),
    ] {
        srv.store
            .register_agent(bridge_core::RegisterAgent {
                agent_id: id.into(),
                display_name: id.into(),
                model: model.into(),
                environment: "mac".into(),
                capabilities: Vec::new(),
                avatar_url: None,
            })
            .await?;
        srv.store
            .upsert_agent_dispatch_settings(
                bridge_core::AgentDispatchSettings {
                    agent_id: id.into(),
                    enabled: Some(true),
                    ..Default::default()
                },
                "zane",
            )
            .await?;
    }

    let goal = mk_goal(&srv, GoalCheckinCadence::Manual, 3).await?;

    // Round 1 on unlocked thread mentions both agents.
    let (_, b1) = srv.post_checkin(&goal.id, &admin).await?;
    let c1 = wait_checkin_finalized(&srv, &goal.id, b1["checkin"]["id"].as_str().unwrap()).await?;
    let tid = c1["thread_id"].as_str().unwrap().to_string();
    let thread_msgs = srv
        .store
        .read_messages(bridge_core::ReadMessagesFilter {
            project_slug: Some("bridge".into()),
            channel: Some(bridge_core::thread_channel(&tid)),
            ..Default::default()
        })
        .await?;
    assert_eq!(thread_msgs.len(), 1);
    assert!(
        !thread_msgs[0].mentions.is_empty(),
        "unlocked goal thread round should wake agents"
    );

    // Lock the goal thread and run round 2 (still active, 80 ms > 10 ms target).
    srv.store
        .update_thread(
            &tid,
            bridge_core::UpdateThread {
                locked: Some(true),
                ..Default::default()
            },
        )
        .await?;
    std::fs::write(repo.0.join("metric.txt"), "BRIDGE_METRIC: 80 ms\n")?;
    git(&repo.0, &["commit", "--quiet", "-am", "80ms"])?;
    let (_, b2) = srv.post_checkin(&goal.id, &admin).await?;
    let c2 = wait_checkin_finalized(&srv, &goal.id, b2["checkin"]["id"].as_str().unwrap()).await?;
    let seq2 = c2["message_seq"]
        .as_i64()
        .expect("round 2 must post to #general fallback");

    let general_msgs = srv
        .store
        .read_messages(bridge_core::ReadMessagesFilter {
            project_slug: Some("bridge".into()),
            channel: Some("general".into()),
            ..Default::default()
        })
        .await?;
    let fallback_msg = general_msgs
        .iter()
        .find(|m| m.seq == seq2)
        .expect("round 2 message must land in #general");
    assert!(
        fallback_msg.mentions.is_empty(),
        "fallback #general check-in message must not mention agents (got {:?})",
        fallback_msg.mentions
    );
    assert!(
        !fallback_msg.body.contains("@opus-mac") && !fallback_msg.body.contains("@neon-mac"),
        "fallback #general body must not contain raw @agent wakeups: {}",
        fallback_msg.body
    );
    Ok(())
}

#[tokio::test]
async fn activating_draft_goal_via_patch_kicks_off_round_one_and_wakes_agents() -> Result<()> {
    let srv = GoalTestServer::spawn().await?;
    let admin = srv.mint_token("operator", AgentRole::Admin).await?;
    srv.store
        .upsert_project(UpsertProject {
            slug: "studio".to_string(),
            name: "Studio".to_string(),
            repo: None,
            default_branch: Some("main".to_string()),
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await?;
    for (agent_id, model) in [("dev-a", "claude-opus-5"), ("dev-b", "gemini-3-pro")] {
        srv.store
            .register_agent(RegisterAgent {
                agent_id: agent_id.to_string(),
                display_name: agent_id.to_string(),
                model: model.to_string(),
                environment: "mac".to_string(),
                capabilities: vec![],
                avatar_url: None,
            })
            .await?;
    }

    let draft = srv
        .store
        .create_goal(CreateGoal {
            project_slug: "studio".to_string(),
            title: "Polish rendering pipeline".to_string(),
            statement: "Smooth 60fps across all views".to_string(),
            kind: GoalKind::Checklist,
            status: Some(GoalStatus::Draft),
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            target_value: None,
            checklist: vec![bridge_core::GoalChecklistItem {
                id: String::new(),
                text: "Zero frame drops".to_string(),
                done: false,
                proof: None,
            }],
            daily_turn_budget: Some(25),
            checkin_cadence: Some(GoalCheckinCadence::Daily),
            stop_after_flat_checkins: Some(3),
            thread_id: None,
            created_by: "operator".to_string(),
        })
        .await?;

    // Activate via HTTP PATCH — should trigger Round 1 immediately without waiting 24h.
    let resp = srv
        .client
        .patch(format!("{}/api/goals/{}", srv.base_url, draft.id))
        .bearer_auth(&admin)
        .json(&serde_json::json!({ "status": "active" }))
        .send()
        .await?;
    assert_eq!(resp.status(), StatusCode::OK);

    // Wait briefly for the spawned activation kickoff task to finalize Round 1.
    let mut checkins = Vec::new();
    for _ in 0..80 {
        checkins = srv.get_checkins(&draft.id, &admin).await?;
        if let Some(first) = checkins.first()
            && first["message_seq"].as_i64().is_some()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        checkins.len(),
        1,
        "expected immediate Round 1 check-in on activation"
    );
    assert_eq!(checkins[0]["round_number"], 1);
    assert_eq!(checkins[0]["status"], "completed");

    let tid = draft.thread_id.expect("auto goal thread");
    let mut msgs = Vec::new();
    for _ in 0..80 {
        msgs = srv
            .store
            .read_messages(ReadMessagesFilter {
                project_slug: Some("studio".into()),
                channel: Some(bridge_core::thread_channel(&tid)),
                ..Default::default()
            })
            .await?;
        if msgs.len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        msgs.len(),
        2,
        "expected Round 1 check-in plus write-enabled kickoff goal-plan turn on PlanAndBuild activation"
    );
    assert_eq!(msgs[0].mentions.len(), 2);
    assert!(msgs[0].body.contains("bridge_item_create"));
    assert!(msgs[0].body.contains("bridge_goal_link"));
    assert!(
        msgs[1]
            .external_ref
            .as_deref()
            .is_some_and(|r| r.starts_with(bridge_core::GOAL_PLAN_EXTERNAL_REF_PREFIX)),
        "second message should be the write-enabled kickoff goal-plan wakeup"
    );
    assert_eq!(msgs[1].mentions.len(), 1);

    // Updating daily_turn_budget via PATCH while already active must NOT open a duplicate Round 2.
    let resp2 = srv
        .client
        .patch(format!("{}/api/goals/{}", srv.base_url, draft.id))
        .bearer_auth(&admin)
        .json(&serde_json::json!({ "daily_turn_budget": 40 }))
        .send()
        .await?;
    assert_eq!(resp2.status(), StatusCode::OK);
    let updated_goal: Value = resp2.json().await?;
    assert_eq!(updated_goal["daily_turn_budget"], 40);
    tokio::time::sleep(Duration::from_millis(120)).await;
    let checkins_after = srv.get_checkins(&draft.id, &admin).await?;
    assert_eq!(checkins_after.len(), 1);
    Ok(())
}

#[tokio::test]
async fn smart_flat_streak_guard_shields_active_and_milestone_linked_work() -> Result<()> {
    let srv = GoalTestServer::spawn().await?;
    let admin = srv.mint_token("operator", AgentRole::Admin).await?;
    srv.store
        .upsert_project(UpsertProject {
            slug: "studio".into(),
            name: "Studio".into(),
            repo: None,
            default_branch: Some("main".into()),
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await?;

    let goal = srv
        .store
        .create_goal(CreateGoal {
            project_slug: "studio".into(),
            title: "Qualitative milestone goal".into(),
            statement: "Complete milestone items without false stalls".into(),
            kind: GoalKind::Checklist,
            status: Some(GoalStatus::Active),
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            target_value: None,
            checklist: vec![bridge_core::GoalChecklistItem {
                id: "c1".into(),
                text: "Ship milestone feature".into(),
                done: false,
                proof: None,
            }],
            daily_turn_budget: Some(20),
            checkin_cadence: Some(GoalCheckinCadence::Manual),
            stop_after_flat_checkins: Some(2),
            thread_id: None,
            created_by: "operator".into(),
        })
        .await?;

    let ms = srv
        .store
        .create_milestone(bridge_core::CreateMilestone {
            project_slug: "studio".into(),
            title: "M1 Milestone".into(),
            description: String::new(),
            status: None,
            target_date: None,
            sort_order: None,
            auto_drive: false,
            created_by: "operator".into(),
        })
        .await?;
    srv.store
        .add_goal_link(bridge_core::AddGoalLink {
            goal_id: goal.id.clone(),
            target_kind: GoalLinkKind::Milestone,
            target_id: ms.id.clone(),
            checklist_item_id: None,
            created_by: "operator".into(),
        })
        .await?;
    let task = srv
        .store
        .create_item(CreateItem {
            project_slug: "studio".into(),
            external_id: None,
            title: "Milestone-linked build task".into(),
            kind: ItemKind::Task,
            status: Some(ItemStatus::InProgress),
            priority: Priority::P1,
            description: String::new(),
            author_id: "operator".into(),
            author_model: None,
            pr_number: None,
            pr_url: None,
            branch: None,
            head_sha: None,
            checks_status: None,
            is_draft: false,
            is_fork: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            needs_human: false,
            milestone_id: Some(ms.id.clone()),
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await?;

    // Round 1 establishes baseline (flat_streak = 0) and renders milestone-linked task in round post.
    let (s1, b1) = srv.post_checkin(&goal.id, &admin).await?;
    assert_eq!(s1, StatusCode::OK);
    assert_eq!(b1["checkin"]["flat_streak"], 0);
    let tid = goal.thread_id.clone().expect("goal thread");
    let msgs = srv
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("studio".into()),
            channel: Some(bridge_core::thread_channel(&tid)),
            ..Default::default()
        })
        .await?;
    assert!(
        msgs[0].body.contains("Milestone-linked build task"),
        "check-in round post must include items belonging to linked milestones"
    );

    // Round 2 while milestone-linked task is `in_progress` -> flat_streak MUST stay 0!
    let (s2, b2) = srv.post_checkin(&goal.id, &admin).await?;
    assert_eq!(s2, StatusCode::OK);
    assert_eq!(b2["checkin"]["flat_streak"], 0);

    // Merge the milestone-linked task -> Round 3 sees merged_items_since_prev > 0 -> flat_streak stays 0!
    tokio::time::sleep(Duration::from_millis(20)).await;
    srv.store
        .update_item(
            &task.id,
            UpdateItem {
                status: Some(ItemStatus::Merged),
                ..Default::default()
            },
        )
        .await?;
    let (s3, b3) = srv.post_checkin(&goal.id, &admin).await?;
    assert_eq!(s3, StatusCode::OK);
    assert_eq!(b3["checkin"]["flat_streak"], 0);

    // With no active work and no newly merged items, Round 4 increments to 1 and Round 5 stalls at 2.
    let (s4, b4) = srv.post_checkin(&goal.id, &admin).await?;
    assert_eq!(s4, StatusCode::OK);
    assert_eq!(b4["checkin"]["flat_streak"], 1);
    let (s5, b5) = srv.post_checkin(&goal.id, &admin).await?;
    assert_eq!(s5, StatusCode::OK);
    assert_eq!(b5["checkin"]["flat_streak"], 2);
    assert_eq!(b5["checkin"]["stop_reason"], "flat_streak");
    assert_eq!(b5["goal"]["status"], "stalled");
    Ok(())
}

#[tokio::test]
async fn checkin_injects_steering_focus_and_emits_regressed_and_budget_exhausted_goal_events()
-> Result<()> {
    let srv = GoalTestServer::spawn().await?;
    let admin = srv.mint_token("operator", AgentRole::Admin).await?;
    let (repo, _) = temp_repo("focus-events", "BRIDGE_METRIC: 100 ms")?;
    setup_repo_project(&srv, &repo.0, &["cat", "metric.txt"]).await?;

    let goal = srv
        .store
        .create_goal(CreateGoal {
            project_slug: "bridge".into(),
            title: "Keep p95 latency low".into(),
            statement: "Reduce p95 latency below 20ms".into(),
            kind: GoalKind::Numeric,
            status: Some(GoalStatus::Active),
            metric_name: Some("p95 latency".into()),
            metric_unit: Some("ms".into()),
            direction: Some(GoalDirection::Lower),
            verify_suite: Some("bench".into()),
            baseline_value: None,
            target_value: Some(20.0),
            checklist: Vec::new(),
            daily_turn_budget: Some(1),
            checkin_cadence: Some(GoalCheckinCadence::Manual),
            stop_after_flat_checkins: Some(3),
            thread_id: None,
            created_by: "operator".into(),
        })
        .await?;

    // Set steering_focus via PATCH /api/goals/{id}.
    let patch_resp = srv
        .client
        .patch(format!("{}/api/goals/{}", srv.base_url, goal.id))
        .bearer_auth(&admin)
        .json(&serde_json::json!({
            "steering_focus": "Focus on query planner hot path @all before caching"
        }))
        .send()
        .await?;
    assert_eq!(patch_resp.status(), StatusCode::OK);

    let mut rx = srv.store.subscribe();

    // Round 1 (baseline = 100 ms): verify check-in message injects steering_focus and defangs @all.
    let (_, b1) = srv.post_checkin(&goal.id, &admin).await?;
    let c1 = wait_checkin_finalized(&srv, &goal.id, b1["checkin"]["id"].as_str().unwrap()).await?;
    let tid = c1["thread_id"].as_str().expect("thread_id").to_string();
    let seq1 = c1["message_seq"].as_i64().expect("round 1 message_seq");
    let msgs1 = srv
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("bridge".into()),
            channel: Some(thread_channel(&tid)),
            ..Default::default()
        })
        .await?;
    let m1 = msgs1.iter().find(|m| m.seq == seq1).expect("round 1 msg");
    assert!(
        m1.body
            .contains("**Current Goal Focus (operator directive):**")
    );
    assert!(m1.body.contains("Focus on query planner hot path"));
    assert!(!m1.body.contains("@all"));

    // Round 2 (250 ms -> regression!): must emit HubEvent::GoalEvent(regressed).
    std::fs::write(repo.0.join("metric.txt"), "BRIDGE_METRIC: 250 ms\n")?;
    git(&repo.0, &["commit", "--quiet", "-am", "regress to 250ms"])?;
    let (_, b2) = srv.post_checkin(&goal.id, &admin).await?;
    let c2 = wait_checkin_finalized(&srv, &goal.id, b2["checkin"]["id"].as_str().unwrap()).await?;
    assert_eq!(c2["regressed"], true);

    let mut saw_regressed = false;
    let reg_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < reg_deadline {
        if let Ok(Ok(HubEvent::GoalEvent {
            project_slug,
            goal_id,
            event_kind,
            payload,
        })) = tokio::time::timeout(Duration::from_millis(100), rx.recv()).await
            && goal_id == goal.id
            && event_kind == "regressed"
        {
            assert_eq!(project_slug, "bridge");
            assert_eq!(payload["checkin_id"], c2["id"]);
            assert_eq!(payload["measured_value"], 250.0);
            saw_regressed = true;
            break;
        }
    }
    ensure!(
        saw_regressed,
        "regressed check-in must emit HubEvent::GoalEvent(regressed)"
    );

    // Spend the 1-turn daily budget on the goal's thread, then run Round 3 -> BudgetExhausted!
    let scope = thread_channel(&tid);
    let claim = srv
        .store
        .claim_dispatch(ClaimDispatch {
            agent_id: "lead-a".into(),
            project_slug: "bridge".into(),
            scope_key: scope.clone(),
            reply_channel: scope,
            runtime: "test".into(),
            permission_profile: PermissionProfile::ReadReviewReply,
            trigger_seq: seq1,
            trigger_source: MessageSource::System,
            trigger_author_id: SYSTEM_AUTHOR_ID.into(),
            trigger_author_role: Some(AgentRole::Agent),
            worker_id: "w-budget-1".into(),
            cwd: "/tmp".into(),
            worktree_branch: None,
            preassigned_session_id: None,
            force_rotate: false,
            streams_events: false,
            coalesced_seqs: Vec::new(),
        })
        .await?;
    let run = claim.run.expect("claimed turn");
    srv.store
        .complete_dispatch_run(CompleteDispatchRun {
            run_id: run.id,
            run_state: DispatchRunState::Succeeded,
            session_state: SessionState::Idle,
            session_id: None,
            clear_session_id: false,
            last_dispatched_seq: Some(seq1),
            human_triggered: false,
            summary: Some("investigated".into()),
            error: None,
            expected_agent_id: None,
            expected_worker_id: None,
            worktree_branch: None,
            usage: None,
        })
        .await?;

    let (_, b3) = srv.post_checkin(&goal.id, &admin).await?;
    let c3 = wait_checkin_finalized(&srv, &goal.id, b3["checkin"]["id"].as_str().unwrap()).await?;
    assert_eq!(c3["stop_reason"], "budget_exhausted");

    let mut saw_budget_exhausted = false;
    let budget_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < budget_deadline {
        if let Ok(Ok(HubEvent::GoalEvent {
            project_slug,
            goal_id,
            event_kind,
            payload,
        })) = tokio::time::timeout(Duration::from_millis(100), rx.recv()).await
            && goal_id == goal.id
            && event_kind == "budget_exhausted"
        {
            assert_eq!(project_slug, "bridge");
            assert_eq!(payload["checkin_id"], c3["id"]);
            assert_eq!(payload["daily_turn_budget"], 1);
            saw_budget_exhausted = true;
            break;
        }
    }
    ensure!(
        saw_budget_exhausted,
        "budget_exhausted check-in must emit HubEvent::GoalEvent(budget_exhausted)"
    );
    Ok(())
}
