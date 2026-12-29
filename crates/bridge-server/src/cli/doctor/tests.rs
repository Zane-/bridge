use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use bridge_connectors::GitHubBridge;
use bridge_core::{
    ClaimDispatch, CompleteDispatchRun, CreateToken, DispatchRunState, MessageSource, PostMessage,
    RegisterPushDevice, SessionState, UpsertProject,
};
use bridge_dispatch::DispatcherRunner;
use jiff::ToSpan;

use super::*;
use crate::auth::AuthConfig;
use crate::hooks::{
    BridgeRuntimeStatus, DiscordBridgeStatus, GitHubBridgeHooks, GitHubBridgeStatus,
};
use crate::state::AppState;

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src/cli/doctor/fixtures");

/// A hub that is ready for the night: its own folder, database, config and port.
struct Night {
    dir: PathBuf,
    store: Arc<SqliteStore>,
    state: AppState,
    args: DoctorArgs,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Night {
    fn drop(&mut self) {
        self.server.abort();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Night {
    async fn ready() -> Self {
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
        let state = AppState::new(
            dyn_store,
            hooks,
            AuthConfig::default(),
            bridges,
            url.clone(),
        );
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
        let runner = DispatcherRunner::from_config(config, false, &BTreeMap::new()).unwrap();
        let baseline = &night.state.dispatch_baseline;
        baseline.set_config_path(night.dir.join("dispatch.toml"));
        baseline.set_reloader(runner.reloader());
        night.store.set_dispatch_cursor(0).await.unwrap();
        night
    }

    async fn mint(&self, agent: &str, role: AgentRole) -> String {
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

    fn config(&self, toml: &str) {
        std::fs::write(self.dir.join("dispatch.toml"), toml).unwrap();
    }

    fn edit_config(&self, from: &str, to: &str) {
        let toml = std::fs::read_to_string(self.dir.join("dispatch.toml")).unwrap();
        assert!(toml.contains(from), "{from} is not in the config");
        self.config(&toml.replacen(from, to, 1));
    }

    /// Points the hub's launcher at one set of stand-in agent tools.
    fn tools(&self, set: &str) {
        std::fs::write(
            self.dir.join("run-hub.sh"),
            format!("#!/usr/bin/env bash\nexport PATH=\"{FIXTURES}/{set}:/usr/bin:/bin\"\n"),
        )
        .unwrap();
    }

    async fn post(&self) -> i64 {
        self.store
            .post_message(PostMessage {
                project_slug: "penny".to_string(),
                channel: "general".to_string(),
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

    async fn start_turn(&self, seq: i64) -> String {
        self.store
            .claim_dispatch(ClaimDispatch {
                agent_id: "opus".to_string(),
                project_slug: "penny".to_string(),
                scope_key: format!("thread:{seq}"),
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

    async fn fail_turn(&self, error: &str) {
        let run_id = self.start_turn(self.post().await).await;
        self.store
            .complete_dispatch_run(CompleteDispatchRun {
                run_id,
                run_state: DispatchRunState::Failed,
                session_state: SessionState::Idle,
                session_id: None,
                clear_session_id: false,
                last_dispatched_seq: None,
                human_triggered: true,
                summary: None,
                error: Some(error.to_string()),
                expected_agent_id: None,
                worktree_branch: None,
                usage: None,
            })
            .await
            .unwrap();
    }

    async fn register_phone(&self) {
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

    async fn diagnose(&self) -> Report {
        diagnose(&self.args, now_utc()).await
    }

    async fn diagnose_in(&self, minutes: i64) -> Report {
        let later = now_utc().checked_add(minutes.minutes()).unwrap();
        diagnose(&self.args, later).await
    }
}

/// Asserts that `reason` is the only failure.
#[track_caller]
fn assert_only_failure(report: &Report, area: &str, reason: &str) {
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
fn assert_passes_with(report: &Report, level: Level, area: &str, text: &str) {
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

#[tokio::test]
async fn a_ready_hub_passes_and_no_token_is_shown() {
    let night = Night::ready().await;
    let report = night.diagnose().await;
    assert_passes_with(&report, Level::Ok, "dispatcher", "no message is waiting");
    assert_passes_with(&report, Level::Ok, "agent CLI", "claude is signed in");
    assert_passes_with(&report, Level::Warn, "push", "not set up");
    let shown = format!("{report:?}");
    assert!(!shown.contains("brg_"), "{shown}");
}

#[tokio::test]
async fn a_failure_makes_the_command_fail() {
    let mut night = Night::ready().await;
    let args = |night: &Night| DoctorArgs {
        db: night.args.db.clone(),
        dispatch_config: night.args.dispatch_config.clone(),
        hub: night.args.hub.clone(),
        external_dispatcher: false,
        discord_token_env: night.args.discord_token_env.clone(),
    };
    run_doctor(args(&night)).await.unwrap();
    night.args.hub = Some("http://127.0.0.1:1".to_string());
    assert!(run_doctor(args(&night)).await.is_err());
}

#[tokio::test]
async fn a_missing_database_is_reported_and_not_created() {
    let mut night = Night::ready().await;
    let missing = night.dir.join("elsewhere.db");
    night.args.db = Some(missing.clone());
    assert_only_failure(&night.diagnose().await, "database", "there is no database");
    assert!(!missing.exists());
}

#[tokio::test]
async fn a_hub_that_is_down_is_the_only_failure() {
    let mut night = Night::ready().await;
    night.args.hub = Some("http://127.0.0.1:1".to_string());
    assert_only_failure(&night.diagnose().await, "hub", "not reachable");
}

#[tokio::test]
async fn config_problems_are_named() {
    let mut night = Night::ready().await;
    night.args.hub = Some(night.state.hub_public_url.clone());
    night.edit_config("enabled = true", "enabled = false");
    assert_only_failure(&night.diagnose().await, "config", "auto-routing is off");

    night.config("enabled = maybe");
    assert_only_failure(&night.diagnose().await, "config", "invalid dispatch TOML");

    std::fs::remove_file(night.dir.join("dispatch.toml")).unwrap();
    assert_only_failure(&night.diagnose().await, "config", "--init-config");
}

#[tokio::test]
async fn project_folders_must_exist_and_be_editable() {
    let night = Night::ready().await;
    // Without a repository above it either, unlike a folder inside one.
    std::fs::remove_dir_all(night.dir.join("repo/.git")).unwrap();
    assert_only_failure(&night.diagnose().await, "project", "not a git checkout");
    std::fs::remove_dir_all(night.dir.join("repo")).unwrap();
    assert_only_failure(&night.diagnose().await, "project", "is missing");
}

#[tokio::test]
async fn an_agent_switched_off_in_the_app_counts_as_off() {
    let night = Night::ready().await;
    night
        .store
        .upsert_agent_dispatch_settings(
            AgentDispatchSettings {
                agent_id: "opus".to_string(),
                enabled: Some(false),
                ..Default::default()
            },
            "admin",
        )
        .await
        .unwrap();
    assert_only_failure(&night.diagnose().await, "agents", "nothing will run");
}

#[tokio::test]
async fn token_problems_name_their_owner() {
    let night = Night::ready().await;
    let id = night.mint("opus", AgentRole::Agent).await;
    night.store.revoke_token(&id).await.unwrap();
    assert_only_failure(&night.diagnose().await, "tokens", "opus's token is revoked");

    night.mint("opus", AgentRole::ReadOnly).await;
    assert_only_failure(&night.diagnose().await, "tokens", "read-only");

    std::fs::remove_file(night.dir.join("opus.token")).unwrap();
    assert_only_failure(&night.diagnose().await, "tokens", "opus: failed to read");
}

#[tokio::test]
async fn a_dispatcher_the_hub_did_not_load_fails_unless_it_runs_elsewhere() {
    let mut night = Night::ready().await;
    night.state.dispatch_baseline = crate::state::DispatchBaseline::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    night.args.hub = Some(format!("http://{}", listener.local_addr().unwrap()));
    let router = crate::http::build_router(night.state.clone());
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    assert_only_failure(&night.diagnose().await, "dispatcher", "is not running it");
    night.args.external_dispatcher = true;
    assert_eq!(night.diagnose().await.failures(), 0);
    server.abort();
}

#[tokio::test]
async fn a_loaded_dispatcher_that_stopped_reading_messages_fails() {
    let night = Night::ready().await;
    let seq = night.post().await;
    // It may simply not have polled yet.
    assert_eq!(night.diagnose().await.failures(), 0);
    let stuck = night.diagnose_in(30).await;
    assert_only_failure(&stuck, "dispatcher", "not picking up messages");

    // A turn in progress holds the cursor back, but only for as long as it may run.
    night.start_turn(seq).await;
    let busy = night.diagnose_in(20).await;
    assert_passes_with(&busy, Level::Ok, "dispatcher", "turns in progress");
    let overrun = night.diagnose_in(120).await;
    assert_only_failure(&overrun, "dispatcher", "not picking up messages");
}

#[tokio::test]
async fn a_paused_dispatcher_fails() {
    let night = Night::ready().await;
    night.store.set_dispatch_paused(true, "zane").await.unwrap();
    assert_only_failure(&night.diagnose().await, "dispatcher", "paused by zane");
}

#[tokio::test]
async fn agent_tools_must_be_installed_and_signed_in() {
    let night = Night::ready().await;
    night.tools("signed_out");
    assert_only_failure(&night.diagnose().await, "agent CLI", "claude auth login");
    night.tools("nothing_here");
    // The stand-ins come first, but a real `claude` in /usr/bin would be found too.
    night.edit_config(
        "runtime = \"claude\"",
        "runtime = \"claude\"\nbinary = \"claude-not-installed\"",
    );
    assert_only_failure(&night.diagnose().await, "agent CLI", "was not found");
}

#[tokio::test]
async fn a_refused_sign_in_fails_a_tool_that_cannot_report_its_own() {
    let night = Night::ready().await;
    night.fail_turn("Not logged in. Please run /login").await;
    let claude = night.diagnose().await;
    assert_passes_with(&claude, Level::Warn, "agent CLI", "is signed in now");

    night.edit_config("runtime = \"claude\"", "runtime = \"agy\"");
    assert_only_failure(&night.diagnose().await, "agent CLI", "could not sign in");
}

#[tokio::test]
async fn a_registered_phone_the_hub_cannot_reach_fails() {
    let night = Night::ready().await;
    night.register_phone().await;
    assert_only_failure(&night.diagnose().await, "push", "BRIDGE_APNS_KEY_ID");
}

#[test]
fn only_a_literal_launcher_path_is_used() {
    use super::agent_cli::launcher_path;
    let script = "#!/usr/bin/env bash\nset -e\nexport PATH=\"/opt/bin:/bin\"\n";
    assert_eq!(launcher_path(script).as_deref(), Some("/opt/bin:/bin"));
    assert_eq!(launcher_path("export PATH=\"/x:$PATH\"\n"), None);
}
