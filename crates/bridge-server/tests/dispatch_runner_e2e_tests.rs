//! End-to-end tests driving `DispatcherRunner` + `MockDriver` against a real in-process `TestServer`.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use bridge_core::{
    AddGoalLink, AgentRole, CreateGoal, CreateItem, CreateThread, CreateToken, DispatchRouteFilter,
    GoalKind, GoalLinkKind, GoalStatus, ItemKind, MemberRole, MessageSource, Origin,
    PermissionProfile, PostMessage, Priority, SessionState, UpsertProject,
};
use bridge_dispatch::{
    AgentDispatchConfig, AgentDriver, DispatchConfig, DispatcherRunner, DriverRuntime, MockDriver,
    ProjectDispatchConfig, RunOptions,
};
use bridge_server::AuthConfig;
use serde_json::json;

use crate::common::TestServer;

fn make_test_config(hub_url: &str, max_bounces: i64) -> DispatchConfig {
    let mut projects = BTreeMap::new();
    projects.insert(
        "penny".to_string(),
        ProjectDispatchConfig {
            enabled: true,
            cwd: PathBuf::from("/tmp/penny"),
            allow_agent_worktree_edit: false,
            allow_approval_gated_merge: false,
            lead_agent: None,
            ..ProjectDispatchConfig::default()
        },
    );
    DispatchConfig {
        enabled: true,
        hub_url: hub_url.to_string(),
        worker_id: Some("test-worker-1".to_string()),
        token_file: None,
        poll_interval_secs: 5,
        waiter_grace_secs: 120,
        projects,
        agents: vec![AgentDispatchConfig {
            agent_id: "opus-mac".to_string(),
            display_name: Some("Tuppence".to_string()),
            runtime: DriverRuntime::Mock,
            enabled: true,
            binary: None,
            token_file: None,
            allowed_projects: vec!["penny".to_string()],
            permission_profile: PermissionProfile::ReadReviewReply,
            model: None,
            max_concurrent: 2,
            turn_timeout_secs: 60,
            daily_turn_cap: 50,
            rotate_after_turns: 25,
            rotate_after_idle_secs: 14_400,
            max_agent_bounces: max_bounces,
            allowed_tools: vec![],
            extra_args: vec![],
        }],
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn runner_end_to_end_provenance_resume_dedup_waiter_pause_and_bounce_cap() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    server
        .store
        .upsert_project(UpsertProject {
            slug: "penny".to_string(),
            name: "Penny".to_string(),
            repo: Some("acme/orbit".to_string()),
            default_branch: Some("main".to_string()),
            goal: Some("Real-time billing workspace".to_string()),
            codepaths: None,
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await?;

    let (_, admin_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus_tok) = server.mint_token("opus-mac", AgentRole::Agent).await?;

    let mock = Arc::new(MockDriver::new(true));
    let mut drivers: BTreeMap<String, Arc<dyn AgentDriver>> = BTreeMap::new();
    drivers.insert(
        "opus-mac".to_string(),
        Arc::clone(&mock) as Arc<dyn AgentDriver>,
    );
    let mut agent_tokens = BTreeMap::new();
    agent_tokens.insert("opus-mac".to_string(), opus_tok.clone());

    let runner = DispatcherRunner::with_tokens_and_drivers(
        make_test_config(&server.base_url, 1),
        &admin_tok,
        &agent_tokens,
        &drivers,
        false,
    )?;

    // 1. Untrusted Discord message mentioning @opus-mac MUST be ignored.
    server
        .store
        .post_message(PostMessage {
            project_slug: "penny".to_string(),
            channel: "reviews".to_string(),
            author_id: "discord-user".to_string(),
            author_display: None,
            author_role: None,
            body: "@opus-mac please review #1548".to_string(),
            mentions: vec!["opus-mac".to_string()],
            source: MessageSource::Discord,
            external_ref: None,
        })
        .await?;

    // 2. Trusted Web Admin message mentioning @opus-mac about #1548 MUST dispatch to pr:1548.
    let m2 = server
        .store
        .post_message(PostMessage {
            project_slug: "penny".to_string(),
            channel: "reviews".to_string(),
            author_id: "zane".to_string(),
            author_display: Some("Zane".to_string()),
            author_role: Some(AgentRole::Admin),
            body: "@opus-mac check PR #1548".to_string(),
            mentions: vec!["opus-mac".to_string()],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?;

    runner
        .run(RunOptions {
            dry_run: false,
            once: true,
            since_seq: Some(0),
        })
        .await?;

    let calls = mock.recorded_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].scope_key, "pr:1548");
    assert_eq!(calls[0].reply_channel, "reviews");
    assert!(!calls[0].resume_existing);
    assert_ne!(calls[0].session_id, "");
    let first_sid = calls[0].session_id.clone();

    // 3. Re-running from since_seq=0 MUST NOT re-dispatch m2 (record-first UNIQUE claim dedup).
    runner
        .run(RunOptions {
            dry_run: false,
            once: true,
            since_seq: Some(0),
        })
        .await?;
    assert_eq!(mock.recorded_calls().len(), 1);

    // 4. Follow-up from neon-mac (Agent) on #1548 RESUMES exact same session_id & hits consecutive_agent_turns=1.
    let m3 = server
        .store
        .post_message(PostMessage {
            project_slug: "penny".to_string(),
            channel: "reviews".to_string(),
            author_id: "neon-mac".to_string(),
            author_display: Some("Neon".to_string()),
            author_role: Some(AgentRole::Agent),
            body: "@Tuppence updated #1548".to_string(),
            mentions: vec!["tuppence".to_string()],
            source: MessageSource::Mcp,
            external_ref: None,
        })
        .await?;

    runner
        .run(RunOptions {
            dry_run: false,
            once: true,
            since_seq: Some(m2.seq),
        })
        .await?;
    let calls = mock.recorded_calls();
    assert_eq!(calls.len(), 2);
    assert!(calls[1].resume_existing);
    assert_eq!(calls[1].session_id, first_sid);

    // 5. Next Agent-to-Agent message exceeds max_agent_bounces=1 -> skipped and route becomes NeedsInput!
    let m4 = server
        .store
        .post_message(PostMessage {
            project_slug: "penny".to_string(),
            channel: "reviews".to_string(),
            author_id: "neon-mac".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Agent),
            body: "@opus-mac bounce #1548 again".to_string(),
            mentions: vec!["opus-mac".to_string()],
            source: MessageSource::Mcp,
            external_ref: None,
        })
        .await?;

    runner
        .run(RunOptions {
            dry_run: false,
            once: true,
            since_seq: Some(m3.seq),
        })
        .await?;
    assert_eq!(mock.recorded_calls().len(), 2);
    let routes = server
        .store
        .list_session_routes(DispatchRouteFilter::default())
        .await?;
    assert_eq!(routes.len(), 1);
    assert_eq!(routes[0].state, SessionState::NeedsInput);

    // 6. Active interactive bridge_wait waiter causes stand-down even for a human message!
    let waiter_id = server
        .store
        .register_waiter("opus-mac", Some("penny"), None)
        .expect("register waiter");
    let m5 = server
        .store
        .post_message(PostMessage {
            project_slug: "penny".to_string(),
            channel: "reviews".to_string(),
            author_id: "zane".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: "@opus-mac while interactive on #1548".to_string(),
            mentions: vec!["opus-mac".to_string()],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?;
    runner
        .run(RunOptions {
            dry_run: false,
            once: true,
            since_seq: Some(m4.seq),
        })
        .await?;
    assert_eq!(mock.recorded_calls().len(), 2);

    // 7. Releasing waiter with 0s grace + global pause still blocks dispatch until resumed.
    server.store.release_waiter(&waiter_id, 0);
    server
        .post_expect_json(
            "/api/dispatch/pause",
            Some(&admin_tok),
            json!({ "paused": true }),
            reqwest::StatusCode::OK,
        )
        .await?;
    let m6 = server
        .store
        .post_message(PostMessage {
            project_slug: "penny".to_string(),
            channel: "reviews".to_string(),
            author_id: "zane".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: "@opus-mac while paused #1548".to_string(),
            mentions: vec!["opus-mac".to_string()],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?;
    runner
        .run(RunOptions {
            dry_run: false,
            once: true,
            since_seq: Some(m5.seq),
        })
        .await?;
    assert_eq!(mock.recorded_calls().len(), 2);

    // 8. Resuming dispatch allows the next human message to reset bounce count and run!
    server
        .post_expect_json(
            "/api/dispatch/pause",
            Some(&admin_tok),
            json!({ "paused": false }),
            reqwest::StatusCode::OK,
        )
        .await?;
    server
        .store
        .post_message(PostMessage {
            project_slug: "penny".to_string(),
            channel: "reviews".to_string(),
            author_id: "zane".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: "@opus-mac resumed #1548".to_string(),
            mentions: vec!["opus-mac".to_string()],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?;
    runner
        .run(RunOptions {
            dry_run: false,
            once: true,
            since_seq: Some(m6.seq),
        })
        .await?;
    assert_eq!(mock.recorded_calls().len(), 3);
    let routes_final = server
        .store
        .list_session_routes(DispatchRouteFilter::default())
        .await?;
    assert_eq!(routes_final[0].state, SessionState::Idle);
    assert_eq!(routes_final[0].consecutive_agent_turns, 0);
    assert_eq!(routes_final[0].turn_count, 3);

    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn failed_first_turn_clears_session_id_and_grace_window_rechecks_unhandled_message()
-> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, admin_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus_tok) = server.mint_token("opus-mac", AgentRole::Agent).await?;

    let mock = Arc::new(MockDriver::new(true));
    let mut drivers: BTreeMap<String, Arc<dyn AgentDriver>> = BTreeMap::new();
    drivers.insert(
        "opus-mac".to_string(),
        Arc::clone(&mock) as Arc<dyn AgentDriver>,
    );
    let mut agent_tokens = BTreeMap::new();
    agent_tokens.insert("opus-mac".to_string(), opus_tok);

    let runner = DispatcherRunner::with_tokens_and_drivers(
        make_test_config(&server.base_url, 2),
        &admin_tok,
        &agent_tokens,
        &drivers,
        false,
    )?;

    // 1. Cold-start failure clears the pre-assigned session_id so the next turn cold-starts instead of failing `--resume`.
    mock.fail_next("simulated cli crash on first start");
    let m1 = server
        .store
        .post_message(PostMessage {
            project_slug: "penny".to_string(),
            channel: "reviews".to_string(),
            author_id: "zane".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: "@opus-mac review **#1600**".to_string(),
            mentions: vec!["opus-mac".to_string()],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?;
    runner
        .run(RunOptions {
            dry_run: false,
            once: true,
            since_seq: Some(0),
        })
        .await?;

    let routes = server
        .store
        .list_session_routes(DispatchRouteFilter::default())
        .await?;
    assert_eq!(routes.len(), 1);
    assert_eq!(routes[0].scope_key, "pr:1600");
    assert_eq!(routes[0].state, SessionState::Failed);
    assert_eq!(routes[0].session_id, "");

    // Next turn cold-starts cleanly with a fresh session ID (resume_existing = false).
    let m2 = server
        .store
        .post_message(PostMessage {
            project_slug: "penny".to_string(),
            channel: "reviews".to_string(),
            author_id: "zane".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: "@opus-mac retry **#1600**".to_string(),
            mentions: vec!["opus-mac".to_string()],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?;
    runner
        .run(RunOptions {
            dry_run: false,
            once: true,
            since_seq: Some(m1.seq),
        })
        .await?;
    let calls = mock.recorded_calls();
    assert_eq!(calls.len(), 2);
    assert!(!calls[1].resume_existing);
    assert_ne!(calls[1].session_id, "");
    assert_ne!(calls[1].session_id, calls[0].session_id);

    // 2. Message arriving during a 1s waiter grace window is re-checked after grace expires and dispatched if unhandled.
    let wid = server
        .store
        .register_waiter("opus-mac", Some("penny"), None)
        .expect("register waiter");
    server.store.release_waiter(&wid, 1);

    server
        .store
        .post_message(PostMessage {
            project_slug: "penny".to_string(),
            channel: "reviews".to_string(),
            author_id: "zane".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: "@opus-mac follow up **#1600** after waiter left".to_string(),
            mentions: vec!["opus-mac".to_string()],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?;

    runner
        .run(RunOptions {
            dry_run: false,
            once: true,
            since_seq: Some(m2.seq),
        })
        .await?;

    assert_eq!(
        mock.recorded_calls().len(),
        3,
        "unhandled message during grace window must dispatch once grace closes"
    );
    Ok(())
}

#[tokio::test]
async fn lead_agent_alone_triages_all_only_messages() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, admin_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus_tok) = server.mint_token("opus-mac", AgentRole::Agent).await?;
    let (_, neon_tok) = server.mint_token("neon-mac", AgentRole::Agent).await?;

    let opus = Arc::new(MockDriver::new(true));
    let neon = Arc::new(MockDriver::new(true));
    let mut drivers: BTreeMap<String, Arc<dyn AgentDriver>> = BTreeMap::new();
    drivers.insert(
        "opus-mac".to_string(),
        Arc::clone(&opus) as Arc<dyn AgentDriver>,
    );
    drivers.insert(
        "neon-mac".to_string(),
        Arc::clone(&neon) as Arc<dyn AgentDriver>,
    );
    let mut agent_tokens = BTreeMap::new();
    agent_tokens.insert("opus-mac".to_string(), opus_tok);
    agent_tokens.insert("neon-mac".to_string(), neon_tok);

    let mut cfg = make_test_config(&server.base_url, 4);
    let mut neon_cfg = cfg.agents[0].clone();
    neon_cfg.agent_id = "neon-mac".to_string();
    neon_cfg.display_name = Some("Neon".to_string());
    cfg.agents.push(neon_cfg);
    cfg.projects.get_mut("penny").unwrap().lead_agent = Some("opus-mac".to_string());
    let runner =
        DispatcherRunner::with_tokens_and_drivers(cfg, &admin_tok, &agent_tokens, &drivers, false)?;

    let post = |channel: &str, body: &str, mentions: &[&str]| PostMessage {
        project_slug: "penny".to_string(),
        channel: channel.to_string(),
        author_id: "zane".to_string(),
        author_display: None,
        author_role: Some(AgentRole::Admin),
        body: body.to_string(),
        mentions: mentions.iter().map(ToString::to_string).collect(),
        source: MessageSource::Web,
        external_ref: None,
    };
    let once = RunOptions {
        dry_run: false,
        once: true,
        since_seq: Some(0),
    };

    // @all only: just the lead runs, with the triage protocol and roster.
    server
        .store
        .post_message(post("general", "@all what's next?", &["all"]))
        .await?;
    runner.run(once.clone()).await?;
    assert_eq!(opus.recorded_calls().len(), 1);
    assert_eq!(
        neon.recorded_calls().len(),
        0,
        "non-lead must defer @all to the lead"
    );
    let prompt = &opus.recorded_calls()[0].prompt;
    assert!(prompt.contains("[LEAD TRIAGE]"), "{prompt}");
    assert!(prompt.contains("@neon-mac"), "{prompt}");

    // An explicit mention still reaches that agent directly (no triage section for it).
    server
        .store
        .post_message(post("reviews", "@neon-mac look at the app", &["neon-mac"]))
        .await?;
    runner.run(once).await?;
    assert_eq!(neon.recorded_calls().len(), 1);
    assert!(!neon.recorded_calls()[0].prompt.contains("[LEAD TRIAGE]"));
    Ok(())
}

#[tokio::test]
async fn a_coalesced_turn_is_recorded_with_everyone_in_the_batch() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, admin_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus_tok) = server.mint_token("opus-mac", AgentRole::Agent).await?;
    let sam = server.store.create_member("Sam").await?;
    server
        .store
        .create_member_token(
            &sam.id,
            CreateToken {
                name: "Sam".to_string(),
                agent_id: "sam".to_string(),
                role: AgentRole::Agent,
                model: None,
            },
        )
        .await?;

    let mock = Arc::new(MockDriver::new(true));
    mock.set_delay(Some(std::time::Duration::from_millis(80)));
    let mut drivers: BTreeMap<String, Arc<dyn AgentDriver>> = BTreeMap::new();
    drivers.insert(
        "opus-mac".to_string(),
        Arc::clone(&mock) as Arc<dyn AgentDriver>,
    );
    let mut agent_tokens = BTreeMap::new();
    agent_tokens.insert("opus-mac".to_string(), opus_tok);
    let runner = DispatcherRunner::with_tokens_and_drivers(
        make_test_config(&server.base_url, 6),
        &admin_tok,
        &agent_tokens,
        &drivers,
        false,
    )?;

    // The owner's first message starts a turn; the other two wait behind it as one batch.
    let mut seqs = Vec::new();
    for (author, role) in [
        ("zane", AgentRole::Admin),
        ("sam", AgentRole::Agent),
        ("zane", AgentRole::Admin),
    ] {
        let message = server
            .store
            .post_message(PostMessage {
                project_slug: "penny".to_string(),
                channel: "general".to_string(),
                author_id: author.to_string(),
                author_display: None,
                author_role: Some(role),
                body: "@opus-mac go".to_string(),
                mentions: vec!["opus-mac".to_string()],
                source: MessageSource::Web,
                external_ref: None,
            })
            .await?;
        seqs.push(message.seq);
    }

    runner
        .run(RunOptions {
            dry_run: false,
            once: true,
            since_seq: Some(0),
        })
        .await?;

    let runs = server.store.list_dispatch_runs(None, None, 10).await?;
    let origin_of = |seq: i64| {
        runs.iter()
            .find(|run| run.trigger_seq == seq)
            .and_then(|run| run.origin.clone())
    };
    assert_eq!(runs.len(), 2);
    assert_eq!(origin_of(seqs[0]), Some(Origin::owner()));
    // Sam and the owner are both behind the batch.
    assert_eq!(
        origin_of(seqs[2]),
        Origin::least(Some(Origin::owner()), Some(Origin::member(sam.id)))
    );
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn a_member_without_a_work_grant_gets_a_talk_turn() -> Result<()> {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let base = std::env::temp_dir().join(format!("bridge-e2e-talk-{}-{nonce}", std::process::id()));
    let repo = base.join("repo");
    let wt_root = base.join("worktrees");
    std::fs::create_dir_all(&repo)?;
    std::fs::write(repo.join("README.md"), "# E2E Repo\n")?;
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.name", "Bridge E2E"][..],
        &["config", "user.email", "e2e@example.invalid"][..],
        &["add", "README.md"][..],
        &["commit", "-q", "-m", "init"][..],
    ] {
        let st = std::process::Command::new("git")
            .args(args)
            .current_dir(&repo)
            .status()?;
        assert!(st.success(), "git {args:?} failed");
    }

    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, admin_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus_tok) = server.mint_token("opus-mac", AgentRole::Agent).await?;
    seed_penny(&server).await?;
    let sam = server.store.create_member("Sam").await?;
    server
        .store
        .set_project_membership(&sam.id, "penny", MemberRole::Contributor)
        .await?;
    server
        .store
        .create_member_token(
            &sam.id,
            CreateToken {
                name: "Sam".to_string(),
                agent_id: "sam".to_string(),
                role: AgentRole::Agent,
                model: None,
            },
        )
        .await?;

    let mut cfg = make_test_config(&server.base_url, 4);
    let penny = cfg.projects.get_mut("penny").unwrap();
    penny.cwd = repo;
    // Without this a member's message would not ask for an edit session in the first place.
    penny.allow_agent_worktree_edit = true;
    cfg.agents[0].permission_profile = PermissionProfile::WorktreeEdit;

    let mock = Arc::new(MockDriver::new(true));
    let mut drivers: BTreeMap<String, Arc<dyn AgentDriver>> = BTreeMap::new();
    drivers.insert("opus-mac".to_string(), mock.clone());
    let mut tokens = BTreeMap::new();
    tokens.insert("opus-mac".to_string(), opus_tok);
    let runner =
        DispatcherRunner::with_tokens_and_drivers(cfg, &admin_tok, &tokens, &drivers, false)?
            .with_worktree_root(wt_root);

    let ask = || PostMessage {
        project_slug: "penny".to_string(),
        channel: "general".to_string(),
        author_id: "sam".to_string(),
        author_display: None,
        author_role: Some(AgentRole::Agent),
        body: "@opus-mac fix the typo".to_string(),
        mentions: vec!["opus-mac".to_string()],
        source: MessageSource::Web,
        external_ref: None,
    };

    for (granted, expected) in [
        (false, PermissionProfile::ReadReviewReply),
        (true, PermissionProfile::WorktreeEdit),
    ] {
        if granted {
            server.store.set_delegation_grant(&sam.id, "penny").await?;
        }
        let seq = server.store.post_message(ask()).await?.seq;
        runner
            .run(RunOptions {
                dry_run: false,
                once: true,
                since_seq: Some(seq - 1),
            })
            .await?;
        let calls = mock.recorded_calls();
        let last = calls.last().expect("the message got a reply turn");
        assert_eq!(last.permission_profile, expected, "granted: {granted}");
    }
    assert_eq!(mock.recorded_calls().len(), 2);

    // The owner doesn't pick up the member's CLI session, only their own.
    for resumed in [false, true] {
        let message = PostMessage {
            author_id: "zane".to_string(),
            author_role: Some(AgentRole::Admin),
            ..ask()
        };
        let seq = server.store.post_message(message).await?.seq;
        runner
            .run(RunOptions {
                dry_run: false,
                once: true,
                since_seq: Some(seq - 1),
            })
            .await?;
        let calls = mock.recorded_calls();
        let last = calls.last().expect("the owner's turn ran");
        assert_eq!(last.resume_existing, resumed);
        assert_ne!(last.session_id, calls[1].session_id);
    }

    let _ = std::fs::remove_dir_all(&base);
    Ok(())
}

#[tokio::test]
async fn coalesced_agent_message_behind_human_preserves_human_priority() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, admin_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus_tok) = server.mint_token("opus-mac", AgentRole::Agent).await?;

    let mock = Arc::new(MockDriver::new(true));
    // Delay turns briefly so messages posted during the same batch coalesce behind the running turn.
    mock.set_delay(Some(std::time::Duration::from_millis(80)));
    let mut drivers: BTreeMap<String, Arc<dyn AgentDriver>> = BTreeMap::new();
    drivers.insert(
        "opus-mac".to_string(),
        Arc::clone(&mock) as Arc<dyn AgentDriver>,
    );
    let mut agent_tokens = BTreeMap::new();
    agent_tokens.insert("opus-mac".to_string(), opus_tok);

    // max_agent_bounces = 1
    let runner = DispatcherRunner::with_tokens_and_drivers(
        make_test_config(&server.base_url, 1),
        &admin_tok,
        &agent_tokens,
        &drivers,
        false,
    )?;

    // Turn 1: agent-triggered -> sets consecutive_agent_turns = 1 (at bounce cap!).
    // Messages 2 (human) + 3 (agent) arrive in the same poll sweep while turn 1 is still running:
    // message 2 sets pending.human_triggered = true, message 3 coalesces behind it and MUST preserve
    // human_triggered = true (OR) so the coalesced turn runs instead of hitting BounceCapReached.
    server
        .store
        .post_message(PostMessage {
            project_slug: "penny".to_string(),
            channel: "general".to_string(),
            author_id: "neon-mac".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Agent),
            body: "@opus-mac first agent msg".to_string(),
            mentions: vec!["opus-mac".to_string()],
            source: MessageSource::Mcp,
            external_ref: None,
        })
        .await?;
    server
        .store
        .post_message(PostMessage {
            project_slug: "penny".to_string(),
            channel: "general".to_string(),
            author_id: "zane".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: "@opus-mac human instruction".to_string(),
            mentions: vec!["opus-mac".to_string()],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?;
    server
        .store
        .post_message(PostMessage {
            project_slug: "penny".to_string(),
            channel: "general".to_string(),
            author_id: "neon-mac".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Agent),
            body: "@opus-mac extra context from agent".to_string(),
            mentions: vec!["opus-mac".to_string()],
            source: MessageSource::Mcp,
            external_ref: None,
        })
        .await?;

    runner
        .run(RunOptions {
            dry_run: false,
            once: true,
            since_seq: Some(0),
        })
        .await?;

    assert_eq!(
        mock.recorded_calls().len(),
        2,
        "coalesced turn must retain human priority and bypass bounce cap"
    );
    let routes = server
        .store
        .list_session_routes(DispatchRouteFilter::default())
        .await?;
    assert_eq!(routes[0].state, SessionState::Idle);
    assert_eq!(routes[0].consecutive_agent_turns, 0);
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn phase2_worktree_edit_human_escalation_and_agent_downgrade_e2e() -> Result<()> {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let base = std::env::temp_dir().join(format!("bridge-e2e-wt-{}-{nonce}", std::process::id()));
    let repo = base.join("repo");
    let wt_root = base.join("worktrees");
    init_git_repo(&repo)?;

    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, admin_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus_tok) = server.mint_token("opus-mac", AgentRole::Agent).await?;

    server
        .store
        .upsert_project(UpsertProject {
            slug: "penny".to_string(),
            name: "Penny".to_string(),
            repo: Some("acme/orbit".to_string()),
            default_branch: Some("main".to_string()),
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await?;

    let mut cfg = make_test_config(&server.base_url, 4);
    cfg.projects.get_mut("penny").unwrap().cwd = repo.clone();
    cfg.agents[0].permission_profile = PermissionProfile::WorktreeEdit;

    let mock = Arc::new(MockDriver::new(true));
    let mut drivers: BTreeMap<String, Arc<dyn AgentDriver>> = BTreeMap::new();
    drivers.insert("opus-mac".to_string(), mock.clone());
    let mut tokens = BTreeMap::new();
    tokens.insert("opus-mac".to_string(), opus_tok);

    let runner =
        DispatcherRunner::with_tokens_and_drivers(cfg, &admin_tok, &tokens, &drivers, false)?
            .with_worktree_root(wt_root.clone());

    let thread = server
        .store
        .create_thread(CreateThread {
            project_slug: "penny".to_string(),
            title: "Phase 2 test".to_string(),
            category: Some("architecture".to_string()),
            body: "Ship Phase 2".to_string(),
            author_id: "zane".to_string(),
            author_model: None,
            tags: vec![],
            pinned: false,
        })
        .await?;
    let thread_ch = format!("thread:{}", thread.id);
    let expected_branch = format!(
        "bridge/opus-mac/thread-{}",
        thread
            .id
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(8)
            .collect::<String>()
            .to_ascii_lowercase()
    );

    // 1. Verified Admin Web message escalates to WorktreeEdit inside an isolated git worktree.
    server
        .store
        .post_message(PostMessage {
            project_slug: "penny".to_string(),
            channel: thread_ch.clone(),
            author_id: "zane".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: "@opus-mac implement phase 2".to_string(),
            mentions: vec!["opus-mac".to_string()],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?;

    runner
        .run(RunOptions {
            dry_run: false,
            once: true,
            since_seq: Some(0),
        })
        .await?;

    let calls_1 = mock.recorded_calls();
    assert_eq!(calls_1.len(), 1);
    assert_eq!(
        calls_1[0].permission_profile,
        PermissionProfile::WorktreeEdit
    );
    assert!(
        calls_1[0].cwd.starts_with(&wt_root),
        "expected isolated worktree cwd under {}, got {}",
        wt_root.display(),
        calls_1[0].cwd.display()
    );
    assert!(
        calls_1[0]
            .prompt
            .contains(&format!("Worktree branch: {expected_branch}"))
    );

    let routes_1 = server
        .store
        .list_session_routes(DispatchRouteFilter::default())
        .await?;
    assert_eq!(routes_1.len(), 1);
    assert_eq!(
        routes_1[0].permission_profile,
        PermissionProfile::WorktreeEdit
    );
    assert_eq!(
        routes_1[0].worktree_branch.as_deref(),
        Some(expected_branch.as_str())
    );
    let wt_path = PathBuf::from(&routes_1[0].cwd);
    assert!(wt_path.join(".git").exists());

    // 2. Peer agent message in the same thread MUST downgrade to ReadReviewReply (no escalation),
    //    while reusing the existing worktree cwd read-only so CLI resume stays aligned.
    let after_seq = server
        .store
        .post_message(PostMessage {
            project_slug: "penny".to_string(),
            channel: thread_ch,
            author_id: "neon-mac".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Agent),
            body: "@opus-mac quick status check?".to_string(),
            mentions: vec!["opus-mac".to_string()],
            source: MessageSource::Mcp,
            external_ref: None,
        })
        .await?
        .seq;

    runner
        .run(RunOptions {
            dry_run: false,
            once: true,
            since_seq: Some(after_seq - 1),
        })
        .await?;

    let calls_2 = mock.recorded_calls();
    assert_eq!(calls_2.len(), 2);
    assert_eq!(
        calls_2[1].permission_profile,
        PermissionProfile::ReadReviewReply,
        "agent-to-agent turn must NEVER escalate to worktree_edit"
    );
    assert_eq!(calls_2[1].cwd, wt_path);
    assert!(
        !calls_2[1]
            .allowed_tools
            .iter()
            .any(|t| t == "Edit" || t == "Write"),
        "downgraded turn must strip write tools: {:?}",
        calls_2[1].allowed_tools
    );

    let _ = bridge_dispatch::cleanup_worktree_if_clean(&wt_root, &wt_path);
    let _ = std::fs::remove_dir_all(&base);
    Ok(())
}

/// Creates `repo` with one commit on `main`, enough to cut worktrees from.
fn init_git_repo(repo: &std::path::Path) -> Result<()> {
    std::fs::create_dir_all(repo)?;
    std::fs::write(repo.join("README.md"), "# E2E Repo\n")?;
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.name", "Bridge E2E"][..],
        &["config", "user.email", "e2e@example.invalid"][..],
        &["add", "README.md"][..],
        &["commit", "-q", "-m", "init"][..],
    ] {
        let st = std::process::Command::new("git")
            .args(args)
            .current_dir(repo)
            .status()?;
        assert!(st.success(), "git {args:?} failed");
    }
    Ok(())
}

#[tokio::test]
async fn a_goal_with_agent_edits_off_keeps_peer_turns_read_only() -> Result<()> {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let base = std::env::temp_dir().join(format!("bridge-e2e-goal-{}-{nonce}", std::process::id()));
    let repo = base.join("repo");
    init_git_repo(&repo)?;

    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, admin_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus_tok) = server.mint_token("opus-mac", AgentRole::Agent).await?;
    seed_penny(&server).await?;

    let mut cfg = make_test_config(&server.base_url, 4);
    let project = cfg.projects.get_mut("penny").context("penny config")?;
    project.cwd = repo.clone();
    project.allow_agent_worktree_edit = true;
    cfg.agents[0].permission_profile = PermissionProfile::WorktreeEdit;

    let mock = Arc::new(MockDriver::new(true));
    let mut drivers: BTreeMap<String, Arc<dyn AgentDriver>> = BTreeMap::new();
    drivers.insert("opus-mac".to_string(), mock.clone());
    let mut tokens = BTreeMap::new();
    tokens.insert("opus-mac".to_string(), opus_tok);
    let runner =
        DispatcherRunner::with_tokens_and_drivers(cfg, &admin_tok, &tokens, &drivers, false)?
            .with_worktree_root(base.join("worktrees"));

    let thread = server
        .store
        .create_thread(CreateThread {
            project_slug: "penny".to_string(),
            title: "Goal check-in".to_string(),
            category: None,
            body: "Plan".to_string(),
            author_id: "zane".to_string(),
            author_model: None,
            tags: vec![],
            pinned: false,
        })
        .await?;
    let goal: serde_json::Value = server
        .post_json(
            "/api/projects/penny/goals",
            Some(&admin_tok),
            serde_json::json!({ "title": "Held back", "kind": "checklist", "thread_id": thread.id }),
        )
        .await?
        .json()
        .await?;
    let autonomy = format!(
        "/api/goals/{}/autonomy",
        goal["id"].as_str().context("goal id")?
    );

    for (agent_edits, expected) in [
        (false, PermissionProfile::ReadReviewReply),
        (true, PermissionProfile::WorktreeEdit),
    ] {
        let set = server
            .patch_json(
                &autonomy,
                Some(&admin_tok),
                serde_json::json!({ "agent_edits": agent_edits }),
            )
            .await?;
        assert!(set.status().is_success(), "{}", set.status());
        // Both a peer and the hub's own work wakeups can ask for edits.
        for (author, source, external_ref) in [
            ("neon-mac", MessageSource::Mcp, None),
            (
                "bridge",
                MessageSource::System,
                Some(format!("autopilot-work:rule:creq:{agent_edits}")),
            ),
        ] {
            let seq = ping_opus(&server, &thread.id, author, source, external_ref).await?;
            runner
                .run(RunOptions {
                    dry_run: false,
                    once: true,
                    since_seq: Some(seq - 1),
                })
                .await?;
            let calls = mock.recorded_calls();
            let last = calls.last().context("a dispatched turn")?;
            assert_eq!(
                last.permission_profile, expected,
                "agent_edits={agent_edits}, author={author}"
            );
        }
    }
    assert_eq!(mock.recorded_calls().len(), 4);

    let _ = std::fs::remove_dir_all(&base);
    Ok(())
}

/// Posts a message asking `opus-mac` for a turn in the thread, returning its seq.
async fn ping_opus(
    server: &TestServer,
    thread_id: &str,
    author: &str,
    source: MessageSource,
    external_ref: Option<String>,
) -> Result<i64> {
    let posted = server
        .store
        .post_message(PostMessage {
            project_slug: "penny".to_string(),
            channel: format!("thread:{thread_id}"),
            author_id: author.to_string(),
            author_display: None,
            author_role: Some(AgentRole::Agent),
            body: "@opus-mac your turn".to_string(),
            mentions: vec!["opus-mac".to_string()],
            source,
            external_ref,
        })
        .await?;
    Ok(posted.seq)
}

async fn seed_penny(server: &TestServer) -> Result<()> {
    server
        .store
        .upsert_project(UpsertProject {
            slug: "penny".to_string(),
            name: "Penny".to_string(),
            repo: Some("acme/orbit".to_string()),
            default_branch: Some("main".to_string()),
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await?;
    Ok(())
}

async fn post_admin_mention(server: &TestServer, body: &str) -> Result<i64> {
    let msg = server
        .store
        .post_message(PostMessage {
            project_slug: "penny".to_string(),
            channel: "general".to_string(),
            author_id: "zane".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: body.to_string(),
            mentions: vec!["opus-mac".to_string()],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?;
    Ok(msg.seq)
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn runner_streams_run_events_records_usage_and_honours_cancel() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    seed_penny(&server).await?;
    let (_, admin_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus_tok) = server.mint_token("opus-mac", AgentRole::Agent).await?;

    let mock = Arc::new(MockDriver::new(true));
    let mut drivers: BTreeMap<String, Arc<dyn AgentDriver>> = BTreeMap::new();
    drivers.insert(
        "opus-mac".to_string(),
        Arc::clone(&mock) as Arc<dyn AgentDriver>,
    );
    let mut agent_tokens = BTreeMap::new();
    agent_tokens.insert("opus-mac".to_string(), opus_tok.clone());
    let runner = DispatcherRunner::with_tokens_and_drivers(
        make_test_config(&server.base_url, 3),
        &admin_tok,
        &agent_tokens,
        &drivers,
        false,
    )?;

    // 1. A normal turn: streamed tool events land in the run log and usage is recorded.
    post_admin_mention(&server, "@opus-mac run the store tests").await?;
    runner
        .run(RunOptions {
            dry_run: false,
            once: true,
            since_seq: Some(0),
        })
        .await?;
    let runs = server
        .get_json(
            "/api/runs?project=penny&agent_id=opus-mac",
            Some(&admin_tok),
        )
        .await?;
    let first = &runs["runs"][0];
    assert_eq!(first["state"], "succeeded");
    assert_eq!(first["streams_events"], true);
    assert_eq!(first["input_tokens"], 120);
    assert_eq!(first["output_tokens"], 30);
    assert!(first["duration_ms"].is_i64());
    let run_id = first["id"].as_str().unwrap().to_string();
    let detail = server
        .get_json(&format!("/api/runs/{run_id}"), Some(&admin_tok))
        .await?;
    let kinds: Vec<&str> = detail["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect();
    for kind in ["state", "text", "tool_call", "tool_result"] {
        assert!(kinds.contains(&kind), "missing {kind} in {kinds:?}");
    }
    let tool_call = detail["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["kind"] == "tool_call")
        .unwrap();
    assert_eq!(tool_call["data"]["tool"], "Bash");
    assert_eq!(tool_call["data"]["summary"], "cargo test -p bridge-store");

    // 2. A long turn is cancelled mid-flight via the API.
    mock.set_delay(Some(std::time::Duration::from_secs(30)));
    let seq = post_admin_mention(&server, "@opus-mac do the long thing").await?;
    let started = std::time::Instant::now();
    let cancel_flow = async {
        let mut cancelled_id = None;
        for _ in 0..100 {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            let active = server
                .get_json(
                    "/api/runs?project=penny&agent_id=opus-mac&active=true",
                    Some(&admin_tok),
                )
                .await
                .unwrap();
            if let Some(id) = active["runs"][0]["id"].as_str() {
                server
                    .post_expect_json(
                        &format!("/api/runs/{id}/cancel"),
                        Some(&admin_tok),
                        json!({}),
                        reqwest::StatusCode::ACCEPTED,
                    )
                    .await
                    .unwrap();
                cancelled_id = Some(id.to_string());
                break;
            }
        }
        cancelled_id
    };
    let (run_result, cancelled_id) = tokio::join!(
        runner.run(RunOptions {
            dry_run: false,
            once: true,
            since_seq: Some(seq - 1),
        }),
        cancel_flow
    );
    run_result?;
    let cancelled_id = cancelled_id.expect("long run never became active");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(20),
        "cancel did not stop the 30s turn early"
    );
    let detail = server
        .get_json(&format!("/api/runs/{cancelled_id}"), Some(&admin_tok))
        .await?;
    assert_eq!(detail["run"]["state"], "cancelled");
    assert_eq!(detail["run"]["cancel_requested_by"], "zane");
    assert!(
        detail["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "tool_call"),
        "events streamed before the cancel must be kept"
    );
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn runner_post_claim_rotation_and_setup_failure_sync_workspace_to_hub() -> Result<()> {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let base = std::env::temp_dir().join(format!(
        "bridge-e2e-rotate-sync-{}-{nonce}",
        std::process::id()
    ));
    let origin = base.join("origin.git");
    let repo = base.join("repo");
    let merger = base.join("merger");
    let not_a_repo = base.join("not-a-repo");
    let wt_root = base.join("worktrees");
    std::fs::create_dir_all(&origin)?;
    std::fs::create_dir_all(&repo)?;
    std::fs::create_dir_all(&merger)?;
    std::fs::create_dir_all(&not_a_repo)?;

    let run_git = |cwd: &std::path::Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Bridge E2E")
            .env("GIT_AUTHOR_EMAIL", "e2e@example.invalid")
            .env("GIT_COMMITTER_NAME", "Bridge E2E")
            .env("GIT_COMMITTER_EMAIL", "e2e@example.invalid")
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };

    run_git(&origin, &["init", "--bare", "-b", "main"]);
    run_git(&repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("README.md"), "# Rotation E2E\n")?;
    run_git(&repo, &["add", "README.md"]);
    run_git(&repo, &["commit", "-m", "initial"]);
    run_git(
        &repo,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    run_git(&repo, &["push", "-u", "origin", "main"]);

    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, admin_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus_tok) = server.mint_token("opus-mac", AgentRole::Agent).await?;

    for (slug, name) in [("penny", "Penny"), ("broken", "Broken")] {
        server
            .store
            .upsert_project(UpsertProject {
                slug: slug.to_string(),
                name: name.to_string(),
                repo: None,
                default_branch: Some("main".to_string()),
                goal: None,
                codepaths: None,
                conventions: None,
                discord_channel_id: None,
                discord_webhook_url: None,
            })
            .await?;
    }

    let mock = Arc::new(MockDriver::new(true));
    let mut drivers: BTreeMap<String, Arc<dyn AgentDriver>> = BTreeMap::new();
    drivers.insert(
        "opus-mac".to_string(),
        Arc::clone(&mock) as Arc<dyn AgentDriver>,
    );
    let mut agent_tokens = BTreeMap::new();
    agent_tokens.insert("opus-mac".to_string(), opus_tok);

    let mut cfg = make_test_config(&server.base_url, 6);
    cfg.projects.get_mut("penny").unwrap().cwd = repo.clone();
    cfg.projects.insert(
        "broken".to_string(),
        ProjectDispatchConfig {
            enabled: true,
            cwd: not_a_repo.clone(),
            allow_agent_worktree_edit: false,
            allow_approval_gated_merge: false,
            lead_agent: None,
            ..ProjectDispatchConfig::default()
        },
    );
    cfg.agents[0].permission_profile = PermissionProfile::WorktreeEdit;
    cfg.agents[0].allowed_projects = vec!["penny".to_string(), "broken".to_string()];

    let runner =
        DispatcherRunner::with_tokens_and_drivers(cfg, &admin_tok, &agent_tokens, &drivers, false)?
            .with_worktree_root(wt_root.clone());

    // 1. Turn 1 on `penny` provisions `bridge/opus-mac/ch-general`.
    let seq1 = post_admin_mention(&server, "@opus-mac start work on ch-general").await?;
    runner
        .run(RunOptions {
            dry_run: false,
            once: true,
            since_seq: Some(seq1 - 1),
        })
        .await?;
    let wt_path = wt_root.join("penny/opus-mac/ch-general");
    assert!(wt_path.exists());

    // Commit on `bridge/opus-mac/ch-general` and merge into `origin/main` via a second clone.
    std::fs::write(wt_path.join("shipped.txt"), "shipped\n")?;
    run_git(&wt_path, &["add", "shipped.txt"]);
    run_git(&wt_path, &["commit", "-m", "shipped feature"]);
    run_git(&wt_path, &["push", "origin", "bridge/opus-mac/ch-general"]);
    run_git(&merger, &["clone", origin.to_str().unwrap(), "."]);
    run_git(&merger, &["fetch", "origin", "bridge/opus-mac/ch-general"]);
    run_git(
        &merger,
        &[
            "merge",
            "--no-ff",
            "-m",
            "merge shipped",
            "origin/bridge/opus-mac/ch-general",
        ],
    );
    run_git(&merger, &["push", "origin", "main"]);

    // 2. Turn 2 rotates post-claim onto `bridge/opus-mac/ch-general-r2`, and BOTH route and run
    //    on the Hub MUST record `-r2` (while Turn 1's run stays immutable on `ch-general`).
    let seq2 = post_admin_mention(&server, "@opus-mac start next feature").await?;
    runner
        .run(RunOptions {
            dry_run: false,
            once: true,
            since_seq: Some(seq2 - 1),
        })
        .await?;

    let calls = mock.recorded_calls();
    assert_eq!(calls.len(), 2);
    assert!(
        calls[1]
            .prompt
            .contains("Worktree branch: bridge/opus-mac/ch-general-r2 (rotated from merged 'bridge/opus-mac/ch-general')")
    );

    let routes = server
        .store
        .list_session_routes(DispatchRouteFilter {
            project_slug: Some("penny".to_string()),
            agent_id: Some("opus-mac".to_string()),
            scope_key: Some("channel:general".to_string()),
        })
        .await?;
    assert_eq!(routes.len(), 1);
    assert_eq!(
        routes[0].worktree_branch.as_deref(),
        Some("bridge/opus-mac/ch-general-r2")
    );

    let runs = server
        .store
        .list_dispatch_runs(Some("penny"), Some("opus-mac"), 10)
        .await?;
    let first_run = runs.iter().find(|r| r.trigger_seq == seq1).unwrap();
    let second_run = runs.iter().find(|r| r.trigger_seq == seq2).unwrap();
    assert_eq!(
        first_run.worktree_branch.as_deref(),
        Some("bridge/opus-mac/ch-general")
    );
    assert_eq!(
        second_run.worktree_branch.as_deref(),
        Some("bridge/opus-mac/ch-general-r2")
    );

    // 3. Worktree setup failure on `broken` (non-git dir) falls back to ReadReviewReply in
    //    `not_a_repo`, syncs the actual cwd/profile/branch=None back to the Hub, and starts a
    //    fresh session (resume_existing == false).
    let broken_msg = server
        .store
        .post_message(PostMessage {
            project_slug: "broken".to_string(),
            channel: "general".to_string(),
            author_id: "zane".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: "@opus-mac edit broken project".to_string(),
            mentions: vec!["opus-mac".to_string()],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?;
    runner
        .run(RunOptions {
            dry_run: false,
            once: true,
            since_seq: Some(broken_msg.seq - 1),
        })
        .await?;

    let all_calls = mock.recorded_calls();
    assert_eq!(all_calls.len(), 3);
    assert_eq!(
        all_calls[2].permission_profile,
        PermissionProfile::ReadReviewReply
    );
    assert_eq!(all_calls[2].cwd, not_a_repo);
    assert!(!all_calls[2].resume_existing);

    let broken_routes = server
        .store
        .list_session_routes(DispatchRouteFilter {
            project_slug: Some("broken".to_string()),
            agent_id: Some("opus-mac".to_string()),
            scope_key: Some("channel:general".to_string()),
        })
        .await?;
    assert_eq!(broken_routes.len(), 1);
    assert_eq!(
        broken_routes[0].permission_profile,
        PermissionProfile::ReadReviewReply
    );
    assert_eq!(broken_routes[0].cwd, not_a_repo.to_string_lossy());
    assert_eq!(broken_routes[0].worktree_branch, None);

    let broken_runs = server
        .store
        .list_dispatch_runs(Some("broken"), Some("opus-mac"), 10)
        .await?;
    let broken_run = broken_runs
        .iter()
        .find(|r| r.trigger_seq == broken_msg.seq)
        .unwrap();
    assert_eq!(
        broken_run.permission_profile,
        PermissionProfile::ReadReviewReply
    );
    assert_eq!(broken_run.worktree_branch, None);

    let _ = std::fs::remove_dir_all(&base);
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn messages_sent_while_paused_or_across_dispatcher_restart_are_guaranteed_delivered()
-> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, admin_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus_tok) = server.mint_token("opus-mac", AgentRole::Agent).await?;

    let mock = Arc::new(MockDriver::new(true));
    let mut drivers: BTreeMap<String, Arc<dyn AgentDriver>> = BTreeMap::new();
    drivers.insert(
        "opus-mac".to_string(),
        Arc::clone(&mock) as Arc<dyn AgentDriver>,
    );
    let mut agent_tokens = BTreeMap::new();
    agent_tokens.insert("opus-mac".to_string(), opus_tok);

    let post_human = |channel: &str, body: &str| PostMessage {
        project_slug: "penny".to_string(),
        channel: channel.to_string(),
        author_id: "zane".to_string(),
        author_display: None,
        author_role: Some(AgentRole::Admin),
        body: body.to_string(),
        mentions: vec!["opus-mac".to_string()],
        source: MessageSource::Web,
        external_ref: None,
    };

    // Seed a historical message BEFORE the dispatcher has ever run (must NOT be replayed on first boot).
    let historical = server
        .store
        .post_message(post_human("general", "@opus-mac ancient message"))
        .await?;

    // 1. Start live runner #1 (continuous SSE + polling, no since_seq override).
    let runner1 = Arc::new(DispatcherRunner::with_tokens_and_drivers(
        make_test_config(&server.base_url, 4),
        &admin_tok,
        &agent_tokens,
        &drivers,
        false,
    )?);
    let (stop1_tx, stop1_rx) = tokio::sync::watch::channel(false);
    let handle1 = {
        let r = Arc::clone(&runner1);
        tokio::spawn(async move { r.run_until_shutdown(RunOptions::default(), stop1_rx).await })
    };
    // Wait until runner #1 persists its initial baseline cursor.
    for _ in 0..40 {
        if server.store.get_dispatch_control().await?.cursor_seq == Some(historical.seq) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(
        server.store.get_dispatch_control().await?.cursor_seq,
        Some(historical.seq)
    );
    assert_eq!(mock.recorded_calls().len(), 0);

    // 2. Pause dispatch globally, then send a message while paused.
    server
        .post_expect_json(
            "/api/dispatch/pause",
            Some(&admin_tok),
            json!({ "paused": true }),
            reqwest::StatusCode::OK,
        )
        .await?;
    let m_paused = server
        .store
        .post_message(post_human("general", "@opus-mac sent while paused"))
        .await?;
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    assert_eq!(mock.recorded_calls().len(), 0);
    // Persisted cursor MUST stay frozen before m_paused!
    assert_eq!(
        server.store.get_dispatch_control().await?.cursor_seq,
        Some(historical.seq)
    );

    // 3. Shut down runner #1 (simulating Hub deploy restart during pause) and post another message
    //    while completely offline in a different channel so both dispatch independently.
    let _ = stop1_tx.send(true);
    handle1.await??;
    let m_offline = server
        .store
        .post_message(post_human("reviews", "@opus-mac sent while restarting #99"))
        .await?;

    // 4. Start brand-new runner #2 with since_seq = None (resumes from persisted cursor_seq),
    //    then unpause globally — BOTH m_paused and m_offline MUST deliver immediately via SSE!
    let runner2 = Arc::new(DispatcherRunner::with_tokens_and_drivers(
        make_test_config(&server.base_url, 4),
        &admin_tok,
        &agent_tokens,
        &drivers,
        false,
    )?);
    let (stop2_tx, stop2_rx) = tokio::sync::watch::channel(false);
    let handle2 = {
        let r = Arc::clone(&runner2);
        tokio::spawn(async move { r.run_until_shutdown(RunOptions::default(), stop2_rx).await })
    };
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(mock.recorded_calls().len(), 0);

    server
        .post_expect_json(
            "/api/dispatch/pause",
            Some(&admin_tok),
            json!({ "paused": false }),
            reqwest::StatusCode::OK,
        )
        .await?;
    for _ in 0..60 {
        if mock.recorded_calls().len() >= 2
            && server.store.get_dispatch_control().await?.cursor_seq == Some(m_offline.seq)
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    let _ = stop2_tx.send(true);
    handle2.await??;

    let calls = mock.recorded_calls();
    assert_eq!(
        calls.len(),
        2,
        "expected both paused and offline messages delivered"
    );
    let runs = server
        .store
        .list_dispatch_runs(Some("penny"), Some("opus-mac"), 10)
        .await?;
    let seqs: Vec<i64> = runs.iter().map(|r| r.trigger_seq).collect();
    assert!(
        seqs.contains(&m_paused.seq),
        "missed paused message: {seqs:?}"
    );
    assert!(
        seqs.contains(&m_offline.seq),
        "missed offline message: {seqs:?}"
    );
    assert!(
        !seqs.contains(&historical.seq),
        "replayed historical message: {seqs:?}"
    );
    assert_eq!(
        server.store.get_dispatch_control().await?.cursor_seq,
        Some(m_offline.seq)
    );
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn an_owner_message_releases_a_turn_held_on_a_spent_goal_budget() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    seed_penny(&server).await?;
    let (_, admin_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus_tok) = server.mint_token("opus-mac", AgentRole::Agent).await?;

    let task = server
        .store
        .create_item(CreateItem {
            project_slug: "penny".to_string(),
            external_id: None,
            title: "Task".to_string(),
            kind: ItemKind::Task,
            status: None,
            priority: Priority::P2,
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
    let goal = server
        .store
        .create_goal(CreateGoal {
            project_slug: "penny".to_string(),
            title: "Goal".to_string(),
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
            created_by: "zane".to_string(),
        })
        .await?;
    server
        .store
        .add_goal_link(AddGoalLink {
            goal_id: goal.id,
            target_kind: GoalLinkKind::Item,
            target_id: task.id.clone(),
            checklist_item_id: None,
            created_by: "zane".to_string(),
        })
        .await?;

    let mock = Arc::new(MockDriver::new(true));
    let mut drivers: BTreeMap<String, Arc<dyn AgentDriver>> = BTreeMap::new();
    drivers.insert(
        "opus-mac".to_string(),
        Arc::clone(&mock) as Arc<dyn AgentDriver>,
    );
    let mut agent_tokens = BTreeMap::new();
    agent_tokens.insert("opus-mac".to_string(), opus_tok);
    let runner = Arc::new(
        DispatcherRunner::with_tokens_and_drivers(
            make_test_config(&server.base_url, 4),
            &admin_tok,
            &agent_tokens,
            &drivers,
            false,
        )?
        .with_capped_retry(std::time::Duration::from_millis(50)),
    );
    let in_task = |author: &str, role, body: &str| PostMessage {
        project_slug: "penny".to_string(),
        channel: format!("item:{}", task.id),
        author_id: author.to_string(),
        author_display: None,
        author_role: Some(role),
        body: body.to_string(),
        mentions: vec!["opus-mac".to_string()],
        source: MessageSource::Web,
        external_ref: None,
    };
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let handle = {
        let runner = Arc::clone(&runner);
        tokio::spawn(async move {
            runner
                .run_until_shutdown(RunOptions::default(), stop_rx)
                .await
        })
    };
    let turns = async |count: usize| -> Result<()> {
        for _ in 0..100 {
            if mock.recorded_calls().len() >= count {
                return Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        anyhow::bail!("turn {count} never ran");
    };

    // Let the dispatcher take its starting cursor before anything is posted.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    // The budget's one turn.
    server
        .store
        .post_message(in_task("neon-mac", AgentRole::Agent, "@opus-mac one"))
        .await?;
    turns(1).await?;

    let held = server
        .store
        .post_message(in_task("neon-mac", AgentRole::Agent, "@opus-mac two"))
        .await?;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(mock.recorded_calls().len(), 1);

    let asked = server
        .store
        .post_message(in_task("zane", AgentRole::Admin, "@opus-mac do it now"))
        .await?;
    turns(2).await?;
    let _ = stop_tx.send(true);
    handle.await??;

    // Both went out in one turn.
    assert_eq!(mock.recorded_calls().len(), 2);
    let runs = server
        .store
        .list_dispatch_runs(Some("penny"), Some("opus-mac"), 10)
        .await?;
    let seqs: Vec<i64> = runs.iter().map(|r| r.trigger_seq).collect();
    assert_eq!(seqs.len(), 2, "{seqs:?}");
    assert!(seqs.contains(&asked.seq), "{seqs:?}");
    assert!(!seqs.contains(&held.seq), "{seqs:?}");
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn turn_over_the_daily_cap_is_held_until_the_cap_is_raised_not_dropped() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, admin_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus_tok) = server.mint_token("opus-mac", AgentRole::Agent).await?;

    let mock = Arc::new(MockDriver::new(true));
    let mut drivers: BTreeMap<String, Arc<dyn AgentDriver>> = BTreeMap::new();
    drivers.insert(
        "opus-mac".to_string(),
        Arc::clone(&mock) as Arc<dyn AgentDriver>,
    );
    let mut agent_tokens = BTreeMap::new();
    agent_tokens.insert("opus-mac".to_string(), opus_tok.clone());

    // A reload reads tokens from disk, so the reloaded config needs real token files.
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let token_dir =
        std::env::temp_dir().join(format!("bridge-e2e-cap-{}-{nonce}", std::process::id()));
    std::fs::create_dir_all(&token_dir)?;
    std::fs::write(token_dir.join("hub"), &admin_tok)?;
    std::fs::write(token_dir.join("opus"), &opus_tok)?;

    let mut config = make_test_config(&server.base_url, 4);
    config.agents[0].daily_turn_cap = 1;
    config.poll_interval_secs = 3;
    let runner = Arc::new(
        DispatcherRunner::with_tokens_and_drivers(
            config,
            &admin_tok,
            &agent_tokens,
            &drivers,
            false,
        )?
        .with_capped_retry(std::time::Duration::from_millis(50)),
    );
    let post_human = |body: &str| PostMessage {
        project_slug: "penny".to_string(),
        channel: "reviews".to_string(),
        author_id: "zane".to_string(),
        author_display: None,
        author_role: Some(AgentRole::Admin),
        body: body.to_string(),
        mentions: vec!["opus-mac".to_string()],
        source: MessageSource::Web,
        external_ref: None,
    };
    let once = |since_seq| RunOptions {
        dry_run: false,
        once: true,
        since_seq,
    };

    let first = server
        .store
        .post_message(post_human("@opus-mac check #1"))
        .await?;
    runner.run(once(Some(0))).await?;
    assert_eq!(mock.recorded_calls().len(), 1);

    // Over the cap: a one-shot pass must return, leaving the cursor before the held message.
    let capped = server
        .store
        .post_message(post_human("@opus-mac check #2"))
        .await?;
    runner.run(once(Some(first.seq))).await?;
    assert_eq!(mock.recorded_calls().len(), 1);
    assert!(
        server
            .store
            .get_dispatch_control()
            .await?
            .cursor_seq
            .is_some_and(|seq| seq < capped.seq),
        "cursor passed the capped message"
    );

    // A live dispatcher redelivers it and holds it until the cap is raised.
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let handle = {
        let runner = Arc::clone(&runner);
        tokio::spawn(async move {
            runner
                .run_until_shutdown(RunOptions::default(), stop_rx)
                .await
        })
    };
    let settle = || tokio::time::sleep(std::time::Duration::from_millis(300));
    // Waits until `calls` turns have run and the dispatcher is done with message `cursor`. The
    // cursor is saved on a poll tick, so this has to allow for several of them.
    let released = async |calls: usize, cursor: i64| -> Result<()> {
        for _ in 0..400 {
            let persisted = server.store.get_dispatch_control().await?.cursor_seq;
            if mock.recorded_calls().len() == calls && persisted.is_some_and(|seq| seq >= cursor) {
                return Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        anyhow::bail!(
            "expected {calls} turns and a cursor of at least {cursor}, got {} turns and {:?}",
            mock.recorded_calls().len(),
            server.store.get_dispatch_control().await?.cursor_seq
        );
    };
    settle().await;
    assert_eq!(mock.recorded_calls().len(), 1);

    // A listener that connects now was never sent the held message, and its post about
    // something else in the same channel does not answer it.
    let late_listener = server
        .store
        .register_waiter("opus-mac", Some("penny"), None)
        .expect("register waiter");
    let mut unrelated = post_human("merged PR #99");
    unrelated.author_id = "opus-mac".to_string();
    unrelated.author_role = Some(AgentRole::Agent);
    unrelated.mentions = vec![];
    server.store.post_message(unrelated).await?;
    settle().await;

    // Raising the cap in `dispatch.toml` releases the held turn.
    let mut raised = make_test_config(&server.base_url, 4);
    raised.agents[0].daily_turn_cap = 2;
    raised.poll_interval_secs = 3;
    raised.token_file = Some(token_dir.join("hub"));
    raised.agents[0].token_file = Some(token_dir.join("opus"));
    runner.reloader().reload(raised)?;
    released(2, capped.seq).await?;
    server.store.release_waiter(&late_listener, 0);

    // So does raising it in the hub's agent settings.
    let next = server
        .store
        .post_message(post_human("@opus-mac check #3"))
        .await?;
    settle().await;
    assert_eq!(mock.recorded_calls().len(), 2);
    let status = server
        .patch_status(
            "/api/dispatch/agents/opus-mac",
            Some(&admin_tok),
            json!({ "daily_turn_cap": 5 }),
        )
        .await?;
    assert_eq!(status, reqwest::StatusCode::OK);
    released(3, next.seq).await?;

    // A listener that acknowledges a held message takes it, even though it connected later.
    let set_cap = async |cap: u64| {
        server
            .patch_status(
                "/api/dispatch/agents/opus-mac",
                Some(&admin_tok),
                json!({ "daily_turn_cap": cap }),
            )
            .await
    };
    assert_eq!(set_cap(3).await?, reqwest::StatusCode::OK);
    let taken = server
        .store
        .post_message(post_human("@opus-mac check #4"))
        .await?;
    settle().await;
    let listener = server
        .store
        .register_waiter("opus-mac", Some("penny"), None)
        .expect("register waiter");
    server.store.ack_messages("opus-mac", &[taken.seq]).await?;
    // The listener must stay until the dispatcher has rechecked the held message and moved past
    // it. A fixed wait is too short on a slow machine, and the message then runs as a turn too.
    released(3, taken.seq).await?;
    server.store.release_waiter(&listener, 0);
    assert_eq!(set_cap(5).await?, reqwest::StatusCode::OK);
    let last = server
        .store
        .post_message(post_human("@opus-mac check #5"))
        .await?;
    released(4, last.seq).await?;

    stop_tx.send(true)?;
    handle.await??;
    let scopes: Vec<_> = mock
        .recorded_calls()
        .into_iter()
        .map(|call| call.scope_key)
        .collect();
    assert_eq!(scopes, ["pr:1", "pr:2", "pr:3", "pr:5"]);
    let _ = std::fs::remove_dir_all(&token_dir);
    Ok(())
}

#[tokio::test]
async fn catch_up_skips_acknowledged_messages_and_ignores_listeners_that_missed_one() -> Result<()>
{
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, admin_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus_tok) = server.mint_token("opus-mac", AgentRole::Agent).await?;

    let mock = Arc::new(MockDriver::new(true));
    let mut drivers: BTreeMap<String, Arc<dyn AgentDriver>> = BTreeMap::new();
    drivers.insert(
        "opus-mac".to_string(),
        Arc::clone(&mock) as Arc<dyn AgentDriver>,
    );
    let mut agent_tokens = BTreeMap::new();
    agent_tokens.insert("opus-mac".to_string(), opus_tok);
    let runner = DispatcherRunner::with_tokens_and_drivers(
        make_test_config(&server.base_url, 4),
        &admin_tok,
        &agent_tokens,
        &drivers,
        false,
    )?;
    let post = |body: &str| PostMessage {
        project_slug: "penny".to_string(),
        channel: "reviews".to_string(),
        author_id: "zane".to_string(),
        author_display: None,
        author_role: Some(AgentRole::Admin),
        body: body.to_string(),
        mentions: vec!["opus-mac".to_string()],
        source: MessageSource::Web,
        external_ref: None,
    };

    let seen = server
        .store
        .post_message(post("@opus-mac check #1"))
        .await?;
    server.store.ack_messages("opus-mac", &[seen.seq]).await?;
    server
        .store
        .post_message(post("@opus-mac check #2"))
        .await?;
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    server
        .store
        .register_waiter("opus-mac", Some("penny"), None)
        .expect("register waiter");

    runner
        .run(RunOptions {
            dry_run: false,
            once: true,
            since_seq: Some(0),
        })
        .await?;
    let scopes: Vec<_> = mock
        .recorded_calls()
        .into_iter()
        .map(|call| call.scope_key)
        .collect();
    assert_eq!(scopes, ["pr:2"]);
    Ok(())
}

fn init_temp_swift_git_repo() -> Result<(PathBuf, PathBuf)> {
    let tmp = std::env::temp_dir().join(format!(
        "bridge-swift-proj-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let origin = tmp.join("origin.git");
    let repo = tmp.join("repo");
    std::fs::create_dir_all(&origin)?;
    std::fs::create_dir_all(&repo)?;
    let run_git = |dir: &std::path::Path, args: &[&str]| -> Result<()> {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@bridge.local")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@bridge.local")
            .output()?;
        anyhow::ensure!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(())
    };
    run_git(&origin, &["init", "--bare", "-b", "main"])?;
    run_git(&repo, &["init", "-b", "main"])?;
    std::fs::write(repo.join("Package.swift"), "// swift-tools-version: 6.0\n")?;
    run_git(&repo, &["add", "."])?;
    run_git(&repo, &["commit", "-m", "init"])?;
    run_git(
        &repo,
        &["remote", "add", "origin", origin.to_string_lossy().as_ref()],
    )?;
    run_git(&repo, &["push", "-u", "origin", "main"])?;
    Ok((tmp, repo))
}

#[tokio::test]
async fn non_held_turn_resolves_detected_swift_toolchain_extra_commands_and_auto_merge_prompt()
-> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, admin_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus_tok) = server.mint_token("opus-mac", AgentRole::Agent).await?;
    let (tmp, repo) = init_temp_swift_git_repo()?;

    server
        .post_expect_json(
            "/api/projects",
            Some(&admin_tok),
            json!({ "slug": "mobile", "name": "Mobile" }),
            reqwest::StatusCode::OK,
        )
        .await?;
    let patch_resp = server
        .client
        .patch(server.url("/api/dispatch/projects/mobile"))
        .bearer_auth(&admin_tok)
        .json(&json!({
            "auto_merge": true,
            "allowed_commands": ["just"]
        }))
        .send()
        .await?;
    assert_eq!(patch_resp.status(), reqwest::StatusCode::OK);

    let mut cfg = make_test_config(&server.base_url, 4);
    cfg.projects.insert(
        "mobile".to_string(),
        ProjectDispatchConfig {
            enabled: true,
            cwd: repo.clone(),
            allow_agent_worktree_edit: true,
            allow_approval_gated_merge: false,
            lead_agent: None,
            toolchains: None,
            allowed_commands: Vec::new(),
            build_priority: None,
        },
    );
    for agent in &mut cfg.agents {
        agent.allowed_projects.push("mobile".to_string());
        agent.permission_profile = PermissionProfile::WorktreeEdit;
    }

    let mock = Arc::new(MockDriver::new(true));
    let mut drivers: BTreeMap<String, Arc<dyn AgentDriver>> = BTreeMap::new();
    drivers.insert(
        "opus-mac".to_string(),
        Arc::clone(&mock) as Arc<dyn AgentDriver>,
    );
    let mut agent_tokens = BTreeMap::new();
    agent_tokens.insert("opus-mac".to_string(), opus_tok);
    let runner =
        DispatcherRunner::with_tokens_and_drivers(cfg, &admin_tok, &agent_tokens, &drivers, false)?
            .with_worktree_root(tmp.join("worktrees"));

    server
        .store
        .post_message(PostMessage {
            project_slug: "mobile".to_string(),
            channel: "general".to_string(),
            author_id: "zane".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: "@opus-mac build and merge PR #1".to_string(),
            mentions: vec!["opus-mac".to_string()],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?;

    runner
        .run(RunOptions {
            dry_run: false,
            once: true,
            since_seq: Some(0),
        })
        .await?;

    let calls = mock.recorded_calls();
    assert_eq!(calls.len(), 1);
    let call = &calls[0];
    assert_eq!(
        call.toolchains,
        vec![bridge_core::ToolchainPreset::SwiftIos]
    );
    assert_eq!(call.extra_allowed_commands, vec!["just".to_string()]);
    assert!(call.allowed_tools.iter().any(|t| t == "Bash(swift:*)"));
    assert!(call.allowed_tools.iter().any(|t| t == "Bash(xcodebuild:*)"));
    assert!(
        call.allowed_tools
            .iter()
            .any(|t| t == "Bash(gh pr ready:*)")
    );
    assert!(call.allowed_tools.iter().any(|t| t == "Bash(just:*)"));
    assert!(
        call.prompt
            .contains("Auto-merge is ENABLED for this project")
    );

    let _ = std::fs::remove_dir_all(&tmp);
    Ok(())
}
