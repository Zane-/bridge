//! A temporary hub for the doctor's tests.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bridge_connectors::GitHubBridge;
use bridge_core::{
    ClaimDispatch, CompleteDispatchRun, CreateToken, DispatchRunState, MessageSource, PostMessage,
    RegisterPushDevice, SessionState, UpsertProject, UsageLimit,
};
use bridge_dispatch::DispatcherRunner;
use jiff::ToSpan;

use super::*;
use crate::auth::AuthConfig;
use crate::hooks::{
    BridgeRuntimeStatus, DiscordBridgeStatus, GitHubBridgeHooks, GitHubBridgeStatus,
};
use crate::state::AppState;

pub(super) const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src/cli/doctor/fixtures");

/// A hub that is ready for the night: its own folder, database, config and port.
pub(super) struct Night {
    pub(super) dir: PathBuf,
    pub(super) store: Arc<SqliteStore>,
    pub(super) state: AppState,
    pub(super) args: DoctorArgs,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Night {
    fn drop(&mut self) {
        self.server.abort();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Night {
    pub(super) async fn ready() -> Self {
        Self::ready_with(|state| state).await
    }

    /// A ready hub whose state `adjust` has changed before it starts serving.
    pub(super) async fn ready_with(adjust: impl FnOnce(AppState) -> AppState) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "bridge-doctor-{}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
            now_utc().as_nanosecond()
        ));
        std::fs::create_dir_all(dir.join("repo/.git")).unwrap();
        let db = dir.join("bridge.db");
        let store = Arc::new(SqliteStore::open(&db).unwrap());
        store
            .upsert_project(UpsertProject {
                slug: "penny".to_string(),
                name: "Penny".to_string(),
                repo: None,
                default_branch: None,
                goal: None,
                codepaths: None,
                conventions: None,
                discord_channel_id: None,
                discord_webhook_url: None,
            })
            .await
            .unwrap();

        let dyn_store: Arc<dyn BridgeStore> = store.clone();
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
        let hooks = Arc::new(GitHubBridgeHooks::new(
            Arc::clone(&dyn_store),
            Arc::new(GitHubBridge::with_system_gh(Arc::clone(&dyn_store))),
            None,
            bridges.clone(),
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let state = adjust(AppState::new(
            dyn_store,
            hooks,
            AuthConfig::default(),
            bridges,
            url.clone(),
        ));
        let router = crate::http::build_router(state.clone());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let night = Self {
            args: DoctorArgs {
                db: Some(db),
                dispatch_config: Some(dir.join("dispatch.toml")),
                hub: None,
                external_dispatcher: false,
                discord_token_env: "BRIDGE_DOCTOR_TEST_UNSET".to_string(),
            },
            dir,
            store,
            state,
            server,
        };
        night.mint("admin", AgentRole::Admin).await;
        night.mint("opus", AgentRole::Agent).await;
        night.config(&format!(
            r#"enabled = true
hub_url = "{url}"
token_file = "{dir}/admin.token"

[projects.penny]
enabled = true
cwd = "{dir}/repo"

[[agents]]
agent_id = "opus"
runtime = "claude"
enabled = true
token_file = "{dir}/opus.token"
allowed_projects = ["penny"]
permission_profile = "worktree_edit"
"#,
            dir = night.dir.display()
        ));
        night.tools("signed_in");
        let config = DispatchConfig::load(&night.dir.join("dispatch.toml")).unwrap();
        let runner =
            DispatcherRunner::from_config(config.clone(), false, &BTreeMap::new()).unwrap();
        let baseline = &night.state.dispatch_baseline;
        baseline.apply_dispatch_config(&config);
        baseline.set_config_path(night.dir.join("dispatch.toml"));
        baseline.set_reloader(runner.reloader());
        night.store.set_dispatch_cursor(0).await.unwrap();
        night
    }

    pub(super) async fn mint(&self, agent: &str, role: AgentRole) -> String {
        let created = self
            .store
            .create_token(CreateToken {
                name: agent.to_string(),
                agent_id: agent.to_string(),
                role,
                model: None,
            })
            .await
            .unwrap();
        std::fs::write(self.dir.join(format!("{agent}.token")), created.plaintext).unwrap();
        created.record.id
    }

    pub(super) fn config(&self, toml: &str) {
        std::fs::write(self.dir.join("dispatch.toml"), toml).unwrap();
    }

    pub(super) fn edit_config(&self, from: &str, to: &str) {
        let toml = std::fs::read_to_string(self.dir.join("dispatch.toml")).unwrap();
        assert!(toml.contains(from), "{from} is not in the config");
        self.config(&toml.replacen(from, to, 1));
    }

    /// Points the hub's launcher at one set of stand-in agent tools.
    pub(super) fn tools(&self, set: &str) {
        std::fs::write(
            self.dir.join("run-hub.sh"),
            format!("#!/usr/bin/env bash\nexport PATH=\"{FIXTURES}/{set}:/usr/bin:/bin\"\n"),
        )
        .unwrap();
    }

    pub(super) async fn post(&self) -> i64 {
        self.post_in("general").await
    }

    pub(super) async fn post_in(&self, channel: &str) -> i64 {
        self.store
            .post_message(PostMessage {
                project_slug: "penny".to_string(),
                channel: channel.to_string(),
                author_id: "admin".to_string(),
                author_display: None,
                author_role: Some(AgentRole::Admin),
                body: "@opus hello".to_string(),
                mentions: vec!["opus".to_string()],
                source: MessageSource::Web,
                external_ref: None,
            })
            .await
            .unwrap()
            .seq
    }

    pub(super) async fn start_turn(&self, seq: i64, scope: &str) -> String {
        self.store
            .claim_dispatch(ClaimDispatch {
                agent_id: "opus".to_string(),
                project_slug: "penny".to_string(),
                scope_key: scope.to_string(),
                reply_channel: "general".to_string(),
                runtime: "claude".to_string(),
                cwd: "/tmp".to_string(),
                worktree_branch: None,
                permission_profile: PermissionProfile::ReadReviewReply,
                preassigned_session_id: None,
                trigger_seq: seq,
                trigger_source: MessageSource::Web,
                trigger_author_id: "admin".to_string(),
                trigger_author_role: Some(AgentRole::Admin),
                coalesced_seqs: vec![],
                worker_id: "test".to_string(),
                force_rotate: false,
                streams_events: false,
            })
            .await
            .unwrap()
            .run
            .unwrap()
            .id
    }

    pub(super) async fn fail_turn(&self, error: &str) {
        self.fail_turn_in("general", "channel:general", error).await;
    }

    /// Ends a turn as the dispatcher does when it will run it again after `limit` resets.
    pub(super) async fn hold_turn(&self, limit: &UsageLimit) {
        let run_id = self.start_turn(self.post().await, "channel:general").await;
        self.end_turn(run_id, DispatchRunState::Retired, &limit.to_string())
            .await;
    }

    pub(super) async fn fail_turn_in(&self, channel: &str, scope: &str, error: &str) {
        let run_id = self.start_turn(self.post_in(channel).await, scope).await;
        self.end_turn(run_id, DispatchRunState::Failed, error).await;
    }

    async fn end_turn(&self, run_id: String, run_state: DispatchRunState, error: &str) {
        self.store
            .complete_dispatch_run(CompleteDispatchRun {
                run_id,
                run_state,
                session_state: SessionState::Idle,
                session_id: None,
                clear_session_id: false,
                last_dispatched_seq: None,
                human_triggered: true,
                summary: None,
                error: Some(error.to_string()),
                expected_agent_id: None,
                expected_worker_id: None,
                worktree_branch: None,
                usage: None,
            })
            .await
            .unwrap();
    }

    pub(super) async fn register_phone(&self) {
        self.store
            .register_push_device(RegisterPushDevice {
                agent_id: "admin".to_string(),
                platform: "ios".to_string(),
                device_token: "ab".repeat(32),
                bundle_id: "com.example.bridge".to_string(),
                sandbox: false,
                device_name: None,
            })
            .await
            .unwrap();
    }

    pub(super) async fn diagnose(&self) -> Report {
        diagnose(&self.args, now_utc()).await
    }

    pub(super) async fn diagnose_in(&self, minutes: i64) -> Report {
        let later = now_utc().checked_add(minutes.minutes()).unwrap();
        diagnose(&self.args, later).await
    }
}

/// Asserts that `reason` is the only failure.
#[track_caller]
pub(super) fn assert_only_failure(report: &Report, area: &str, reason: &str) {
    let failed: Vec<_> = report
        .lines
        .iter()
        .filter(|(level, ..)| *level == Level::Fail)
        .collect();
    assert!(
        failed.len() == 1 && failed[0].1 == area && failed[0].2.contains(reason),
        "expected one {area} failure with {reason:?}, got {:#?}",
        report.lines
    );
}

#[track_caller]
pub(super) fn assert_passes_with(report: &Report, level: Level, area: &str, text: &str) {
    assert_eq!(report.failures(), 0, "{:#?}", report.lines);
    assert!(
        report
            .lines
            .iter()
            .any(|(l, a, t)| *l == level && *a == area && t.contains(text)),
        "no {level:?} {area} line with {text:?} in {:#?}",
        report.lines
    );
}
