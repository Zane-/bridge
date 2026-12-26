//! End-to-end tests driving `DispatcherRunner` + `MockDriver` against a real in-process `TestServer`.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use bridge_core::{
    AgentRole, DispatchRouteFilter, MessageSource, PermissionProfile, PostMessage, SessionState,
    UpsertProject,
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
            repo: Some("Zane-/penny".to_string()),
            default_branch: "main".to_string(),
            goal: Some("Algorithmic trading".to_string()),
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
