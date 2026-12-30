use std::sync::Arc;

use axum::Router;
use axum::routing::{get, post};
use bridge_core::{
    CreateGoal, CreateThread, GoalKind, GoalStatus, UsageLimit, VoiceConfig, now_utc,
};
use jiff::ToSpan as _;

use super::testing::{FIXTURES, Night, assert_only_failure, assert_passes_with};
use super::*;
use crate::voice::VoiceRuntime;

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

/// Voice turned on, with secrets named so that no real environment has them.
fn voice_config(url: &str) -> VoiceConfig {
    VoiceConfig {
        enabled: true,
        livekit_url: Some(url.to_string()),
        api_key_env: "BRIDGE_DOCTOR_TEST_UNSET_KEY".to_string(),
        api_secret_env: "BRIDGE_DOCTOR_TEST_UNSET_SECRET".to_string(),
        worker_token_env: "BRIDGE_DOCTOR_TEST_UNSET_WORKER".to_string(),
        ..VoiceConfig::default()
    }
}

/// A hub whose secrets are all set, talking to the `LiveKit` at `url`.
async fn night_with_voice(url: &str) -> Night {
    let config = voice_config(url);
    let voice = VoiceRuntime::from_config(&config, |name| {
        Some(format!("{name}-doctor-test-secret-0123456789abcdef"))
    })
    .unwrap()
    .unwrap();
    Night::ready_with(|state| {
        state
            .with_voice(Some(Arc::new(voice)))
            .with_voice_config(config)
    })
    .await
}

/// Enough of `LiveKit` for the hub's two checks: it answers its root and lists rooms.
async fn livekit() -> String {
    let router = Router::new().route("/", get(|| async { "OK" })).route(
        "/twirp/livekit.RoomService/ListRooms",
        post(|| async { "{}" }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    url
}

#[tokio::test]
async fn calls_that_are_off_are_not_a_problem() {
    let night = Night::ready().await;
    assert_passes_with(&night.diagnose().await, Level::Ok, "voice", "calls are off");
}

#[tokio::test]
async fn calls_missing_a_secret_say_which() {
    let night =
        Night::ready_with(|state| state.with_voice_config(voice_config("ws://127.0.0.1:1"))).await;
    assert_only_failure(
        &night.diagnose().await,
        "voice",
        "BRIDGE_DOCTOR_TEST_UNSET_WORKER is not set",
    );
}

#[tokio::test]
async fn working_calls_pass_and_no_secret_is_shown() {
    let night = night_with_voice(&livekit().await).await;
    let report = night.diagnose().await;
    assert_passes_with(&report, Level::Ok, "voice", "accepts the hub's key");
    assert_passes_with(&report, Level::Ok, "voice", "answers from the hub machine");
    assert_passes_with(&report, Level::Warn, "voice", "no voice worker");
    let shown = format!("{report:?}");
    assert!(!shown.contains("doctor-test-secret"), "{shown}");
}

#[tokio::test]
async fn a_livekit_that_is_down_fails_both_checks() {
    let night = night_with_voice("ws://127.0.0.1:1").await;
    let report = night.diagnose().await;
    let failed: Vec<&str> = report
        .lines
        .iter()
        .filter(|(level, ..)| *level == Level::Fail)
        .map(|(_, area, _)| *area)
        .collect();
    assert_eq!(failed, ["voice", "voice"], "{:#?}", report.lines);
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
    // The tool must then be on this terminal's PATH, so name one directly.
    night.edit_config(
        "runtime = \"claude\"",
        &format!("runtime = \"claude\"\nbinary = \"{FIXTURES}/signed_in/claude\""),
    );
    assert_passes_with(
        &night.diagnose().await,
        Level::Warn,
        "dispatcher",
        "does not show it is running",
    );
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
    night.start_turn(seq, "channel:general").await;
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
async fn a_refused_sign_in_fails_whatever_the_tool_says() {
    let night = Night::ready().await;
    night.fail_turn("Not logged in. Please run /login").await;
    // `claude auth status` says yes even to a stored login that is refused.
    assert_only_failure(&night.diagnose().await, "agent CLI", "could not sign in");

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

#[tokio::test]
async fn a_message_held_for_a_spent_goal_budget_is_not_a_dead_dispatcher() {
    let night = Night::ready().await;
    let goal = night
        .store
        .create_goal(CreateGoal {
            project_slug: "penny".to_string(),
            title: "Budgeted".to_string(),
            statement: String::new(),
            kind: GoalKind::Checklist,
            status: Some(GoalStatus::Active),
            metric_name: None,
            metric_unit: None,
            direction: None,
            verify_suite: None,
            baseline_value: None,
            target_value: None,
            checklist: Vec::new(),
            daily_turn_budget: Some(1),
            checkin_cadence: None,
            stop_after_flat_checkins: None,
            thread_id: None,
            created_by: "admin".to_string(),
        })
        .await
        .unwrap();
    let (thread, _) = night
        .store
        .ensure_goal_thread(
            &goal.id,
            CreateThread {
                project_slug: "penny".to_string(),
                title: "Budgeted".to_string(),
                body: String::new(),
                tags: Vec::new(),
                category: None,
                author_id: "admin".to_string(),
                author_model: None,
                pinned: false,
            },
        )
        .await
        .unwrap();
    let thread = format!("thread:{}", thread.id);
    night.fail_turn_in(&thread, &thread, "exit 1").await;
    night.post_in(&thread).await;
    assert_passes_with(
        &night.diagnose_in(30).await,
        Level::Warn,
        "dispatcher",
        "its goal has used today's turns",
    );
}

#[tokio::test]
async fn a_message_held_for_the_daily_cap_is_not_a_dead_dispatcher() {
    let night = Night::ready().await;
    night.fail_turn("exit 1").await;
    night.edit_config("runtime = ", "daily_turn_cap = 1\nruntime = ");
    assert_passes_with(
        &night.diagnose_in(30).await,
        Level::Warn,
        "dispatcher",
        "opus has used all of today's turns",
    );
}

#[tokio::test]
async fn a_message_held_for_a_usage_limit_is_not_a_dead_dispatcher() {
    let night = Night::ready().await;
    let limit = UsageLimit {
        name: "five_hour".to_string(),
        resets_at: now_utc().checked_add(60.minutes()).unwrap(),
    };
    night.hold_turn(&limit).await;
    assert_passes_with(
        &night.diagnose_in(30).await,
        Level::Warn,
        "dispatcher",
        "opus has reached its usage limit, which resets at",
    );
    assert_only_failure(
        &night.diagnose_in(70).await,
        "dispatcher",
        "not picking up messages",
    );
}

#[tokio::test]
async fn a_disabled_first_agents_token_is_checked_when_the_dispatcher_signs_in_with_it() {
    let night = Night::ready().await;
    let id = night.mint("old", AgentRole::Agent).await;
    let dir = night.dir.display().to_string();
    night.edit_config(&format!("token_file = \"{dir}/admin.token\"\n"), "");
    night.edit_config(
        "[[agents]]",
        &format!(
            "[[agents]]\nagent_id = \"old\"\nruntime = \"claude\"\n\
             token_file = \"{dir}/old.token\"\n\n[[agents]]"
        ),
    );
    assert_eq!(night.diagnose().await.failures(), 0);
    night.store.revoke_token(&id).await.unwrap();
    assert_only_failure(&night.diagnose().await, "tokens", "old's token is revoked");
}

#[tokio::test]
async fn a_project_name_the_hub_does_not_have_fails() {
    let night = Night::ready().await;
    night.edit_config("[projects.penny]", "[projects.Penny]");
    assert_only_failure(&night.diagnose().await, "project", "exactly this name");
}

#[tokio::test]
async fn entries_the_hub_has_not_loaded_fail() {
    let night = Night::ready().await;
    let loaded = DispatchConfig::from_toml_str("enabled = true").unwrap();
    night.state.dispatch_baseline.apply_dispatch_config(&loaded);
    assert_only_failure(&night.diagnose().await, "config", "for penny, opus");
}

#[tokio::test]
async fn a_usage_limit_is_a_warning() {
    let night = Night::ready().await;
    night.fail_turn("You've hit your limit").await;
    assert_passes_with(
        &night.diagnose().await,
        Level::Warn,
        "agent CLI",
        "hit a usage limit",
    );
}
