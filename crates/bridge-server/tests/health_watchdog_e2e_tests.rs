//! Health alerts, raised from a real store.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use std::time::Duration;

use anyhow::{Context, Result};
use bridge_core::{
    AgentDispatchSettings, AgentRole, ClaimDispatch, CompleteDispatchRun, CreateItem,
    DispatchRunState, MemberRole, Message, MessageSource, PermissionProfile, PostMessage,
    ReadMessagesFilter, ReviewVerdict, SessionState, SubmitReview, UpsertProject,
};
use bridge_dispatch::is_bridge_system_message;
use bridge_server::AuthConfig;
use bridge_server::health_watchdog::publish_health_alerts;
use jiff::Timestamp;

use crate::common::TestServer;

async fn server_with(projects: &[&str]) -> Result<TestServer> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    for slug in projects {
        server
            .store
            .upsert_project(UpsertProject {
                slug: (*slug).to_string(),
                name: slug.to_uppercase(),
                repo: None,
                default_branch: None,
                goal: None,
                codepaths: None,
                conventions: None,
                discord_channel_id: None,
                discord_webhook_url: None,
            })
            .await?;
    }
    server.mint_token("zane", AgentRole::Admin).await?;
    Ok(server)
}

/// Starts a turn on `penny` and returns its run ID.
async fn start(server: &TestServer, agent: &str, seq: i64) -> Result<String> {
    let claim = server
        .store
        .claim_dispatch(ClaimDispatch {
            agent_id: agent.to_string(),
            project_slug: "penny".to_string(),
            scope_key: format!("thread:{seq}"),
            reply_channel: "general".to_string(),
            runtime: "mock".to_string(),
            cwd: "/tmp/penny".to_string(),
            worktree_branch: None,
            permission_profile: PermissionProfile::ReadReviewReply,
            preassigned_session_id: None,
            trigger_seq: seq,
            trigger_source: MessageSource::Web,
            trigger_author_id: "zane".to_string(),
            trigger_author_role: Some(AgentRole::Admin),
            coalesced_seqs: vec![],
            worker_id: "test".to_string(),
            force_rotate: false,
            streams_events: false,
        })
        .await?;
    Ok(claim.run.context("claimed")?.id)
}

/// Ends a run, as failed when there is an `error`.
async fn finish(server: &TestServer, run_id: String, error: Option<&str>) -> Result<()> {
    server
        .store
        .complete_dispatch_run(CompleteDispatchRun {
            run_id,
            run_state: if error.is_some() {
                DispatchRunState::Failed
            } else {
                DispatchRunState::Succeeded
            },
            session_state: SessionState::Idle,
            session_id: None,
            clear_session_id: false,
            last_dispatched_seq: None,
            human_triggered: true,
            summary: None,
            error: error.map(ToString::to_string),
            expected_agent_id: None,
            worktree_branch: None,
            usage: None,
        })
        .await?;
    Ok(())
}

/// Runs one whole turn for `opus-mac`.
async fn turn(server: &TestServer, seq: i64, error: Option<&str>) -> Result<()> {
    let run_id = start(server, "opus-mac", seq).await?;
    finish(server, run_id, error).await
}

async fn set_cap(server: &TestServer, agent: &str, cap: u64) -> Result<()> {
    server
        .store
        .upsert_agent_dispatch_settings(
            AgentDispatchSettings {
                agent_id: agent.to_string(),
                daily_turn_cap: Some(cap),
                ..AgentDispatchSettings::default()
            },
            "zane",
        )
        .await?;
    Ok(())
}

async fn add_member(server: &TestServer, slug: &str, role: MemberRole) -> Result<()> {
    let member = server
        .store
        .create_member(&format!("{role:?} on {slug}"))
        .await?;
    server
        .store
        .set_project_membership(&member.id, slug, role)
        .await?;
    Ok(())
}

async fn alerts(server: &TestServer, slug: &str) -> Result<Vec<Message>> {
    Ok(server
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some(slug.to_string()),
            ..ReadMessagesFilter::default()
        })
        .await?
        .into_iter()
        .filter(|m| m.source == MessageSource::System && m.author_id == "bridge")
        .collect())
}

async fn publish(server: &TestServer) -> Result<usize> {
    Ok(publish_health_alerts(server.store.as_ref(), Timestamp::now()).await?)
}

#[tokio::test]
async fn an_expired_sign_in_is_announced_once_to_the_owner() -> Result<()> {
    let server = server_with(&["penny"]).await?;
    turn(&server, 1, Some("OAuth token has expired")).await?;

    assert_eq!(publish(&server).await?, 1);
    assert_eq!(publish(&server).await?, 0);

    let posted = alerts(&server, "penny").await?;
    assert_eq!(posted.len(), 1);
    assert!(posted[0].body.contains("**opus-mac** cannot sign in"));
    assert_eq!(posted[0].mentions, ["zane"]);
    assert!(!is_bridge_system_message(&posted[0]));
    Ok(())
}

#[tokio::test]
async fn a_later_successful_turn_clears_the_failure() -> Result<()> {
    let server = server_with(&["penny"]).await?;
    turn(&server, 1, Some("API Error: 429 rate_limit_error")).await?;
    turn(&server, 2, None).await?;

    assert_eq!(publish(&server).await?, 0);
    Ok(())
}

#[tokio::test]
async fn the_last_turn_to_finish_counts_not_the_last_to_start() -> Result<()> {
    let server = server_with(&["penny"]).await?;
    let slow = start(&server, "opus-mac", 1).await?;
    tokio::time::sleep(Duration::from_millis(5)).await;
    turn(&server, 2, Some("OAuth token has expired")).await?;
    tokio::time::sleep(Duration::from_millis(5)).await;
    finish(&server, slow, None).await?;

    assert_eq!(publish(&server).await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_busy_agent_does_not_hide_a_quiet_one() -> Result<()> {
    let server = server_with(&["penny"]).await?;
    set_cap(&server, "neon-mac", 1).await?;
    let run_id = start(&server, "neon-mac", 1).await?;
    finish(&server, run_id, Some("invalid_grant")).await?;
    tokio::time::sleep(Duration::from_millis(5)).await;
    for seq in 2..=202 {
        turn(&server, seq, None).await?;
    }

    assert_eq!(publish(&server).await?, 2);
    let posted = alerts(&server, "penny").await?;
    assert!(posted[0].body.contains("**neon-mac** cannot sign in"));
    assert!(posted[1].body.contains("**neon-mac** has used all 1"));
    Ok(())
}

#[tokio::test]
async fn an_agent_at_its_daily_cap_is_announced_for_each_cap_it_reaches() -> Result<()> {
    let server = server_with(&["penny"]).await?;
    set_cap(&server, "opus-mac", 2).await?;
    turn(&server, 1, None).await?;
    assert_eq!(publish(&server).await?, 0);

    turn(&server, 2, None).await?;
    assert_eq!(publish(&server).await?, 1);
    let posted = alerts(&server, "penny").await?;
    assert!(posted[0].body.contains("all 2 of today's turns"));

    set_cap(&server, "opus-mac", 3).await?;
    assert_eq!(publish(&server).await?, 0);
    turn(&server, 3, None).await?;
    assert_eq!(publish(&server).await?, 1);
    Ok(())
}

#[tokio::test]
async fn three_revisions_sent_back_is_announced_as_stuck() -> Result<()> {
    let server = server_with(&["penny"]).await?;
    let item = server
        .store
        .create_item(serde_json::from_value::<CreateItem>(serde_json::json!({
            "project_slug": "penny",
            "title": "Rename the queue",
            "kind": "pr",
            "author_id": "opus-mac",
            "status": "in_review"
        }))?)
        .await?;
    for round in 1..=3 {
        assert_eq!(publish(&server).await?, 0, "before round {round}");
        server
            .store
            .submit_review(SubmitReview {
                item_id: item.id.clone(),
                reviewer_id: "neon-mac".to_string(),
                reviewer_model: None,
                head_sha: round.to_string().repeat(40),
                verdict: ReviewVerdict::ChangesRequested,
                summary: "Not yet".to_string(),
                findings: Vec::new(),
                github_comment_url: None,
                from_github_sync: false,
            })
            .await?;
    }

    assert_eq!(publish(&server).await?, 1);
    let posted = alerts(&server, "penny").await?;
    assert_eq!(posted[0].channel, format!("item:{}", item.id));
    assert!(posted[0].body.contains("on 3 revisions"));
    Ok(())
}

#[tokio::test]
async fn agent_trouble_goes_to_a_project_without_members() -> Result<()> {
    let server = server_with(&["alpha", "penny", "private"]).await?;
    add_member(&server, "alpha", MemberRole::Contributor).await?;
    add_member(&server, "penny", MemberRole::Viewer).await?;
    turn(&server, 1, Some("Please run /login")).await?;

    assert_eq!(publish(&server).await?, 1);
    assert_eq!(alerts(&server, "alpha").await?.len(), 0);
    assert_eq!(alerts(&server, "penny").await?.len(), 0);
    assert_eq!(alerts(&server, "private").await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn without_such_a_project_members_only_hear_of_runs_they_may_see() -> Result<()> {
    let server = server_with(&["alpha", "penny"]).await?;
    add_member(&server, "alpha", MemberRole::Contributor).await?;
    add_member(&server, "penny", MemberRole::Contributor).await?;
    set_cap(&server, "opus-mac", 1).await?;
    turn(&server, 1, Some("Please run /login")).await?;

    // The turn cap is the owner's setting, so only the failed run is announced.
    assert_eq!(publish(&server).await?, 1);
    let posted = alerts(&server, "penny").await?;
    assert!(posted[0].body.contains("cannot sign in"));
    assert_eq!(alerts(&server, "alpha").await?.len(), 0);

    let server = server_with(&["alpha", "penny"]).await?;
    add_member(&server, "alpha", MemberRole::Contributor).await?;
    add_member(&server, "penny", MemberRole::Viewer).await?;
    turn(&server, 1, Some("Please run /login")).await?;
    assert_eq!(publish(&server).await?, 0);
    Ok(())
}

#[tokio::test]
async fn nobody_else_can_post_an_alert_ref() -> Result<()> {
    let server = server_with(&["penny"]).await?;
    let spoof = server
        .store
        .post_message(PostMessage {
            project_slug: "penny".to_string(),
            channel: "general".to_string(),
            author_id: "opus-mac".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Agent),
            body: "quiet".to_string(),
            mentions: Vec::new(),
            source: MessageSource::Web,
            external_ref: Some("health-alert:sign-in:opus-mac:2026-12-28".to_string()),
        })
        .await;
    assert!(spoof.is_err());
    Ok(())
}
