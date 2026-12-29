//! Health alerts, raised from a real store.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::{Context, Result};
use bridge_core::{
    AgentDispatchSettings, AgentRole, ClaimDispatch, CompleteDispatchRun, CreateItem, CreateToken,
    DispatchRunState, MemberRole, Message, MessageSource, NotificationPreferences,
    PermissionProfile, PostMessage, ReadMessagesFilter, ReviewVerdict, SessionState, SubmitReview,
    UpsertProject, UsageLimit,
};
use bridge_dispatch::is_bridge_system_message;
use bridge_server::AuthConfig;
use bridge_server::health_watchdog::publish_health_alerts;
use bridge_server::push::classify_message_push;
use jiff::{Timestamp, ToSpan};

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

/// Starts a turn on `penny` in a thread of its own and returns its run ID.
async fn start(server: &TestServer, agent: &str, seq: i64) -> Result<String> {
    start_in(server, agent, &format!("thread:{seq}"), seq).await
}

async fn start_in(server: &TestServer, agent: &str, scope: &str, seq: i64) -> Result<String> {
    let claim = server
        .store
        .claim_dispatch(claim_of(agent, scope, seq))
        .await?;
    Ok(claim.run.context("claimed")?.id)
}

fn claim_of(agent: &str, scope: &str, seq: i64) -> ClaimDispatch {
    ClaimDispatch {
        agent_id: agent.to_string(),
        project_slug: "penny".to_string(),
        scope_key: scope.to_string(),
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
    }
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
            expected_worker_id: None,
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

/// The first check after the hub starts.
async fn publish(server: &TestServer) -> Result<usize> {
    Watch::default().check(server, 0).await
}

/// A watchdog that keeps running, checking as if some minutes had passed.
#[derive(Default)]
struct Watch(BTreeSet<String>);

impl Watch {
    async fn check(&mut self, server: &TestServer, minutes: i64) -> Result<usize> {
        let now = Timestamp::now().checked_add(minutes.minutes())?;
        Ok(publish_health_alerts(server.store.as_ref(), now, &mut self.0).await?)
    }
}

/// Posts `body` from the owner in `#general` and returns its `seq`.
async fn say(server: &TestServer, body: &str, mentions: &[&str]) -> Result<i64> {
    Ok(server
        .store
        .post_message(PostMessage {
            project_slug: "penny".to_string(),
            channel: "general".to_string(),
            author_id: "zane".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: body.to_string(),
            mentions: mentions.iter().map(ToString::to_string).collect(),
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?
        .seq)
}

async fn time_out(server: &TestServer, run_id: String) -> Result<()> {
    server
        .store
        .complete_dispatch_run(CompleteDispatchRun {
            run_id,
            run_state: DispatchRunState::TimedOut,
            session_state: SessionState::Failed,
            session_id: None,
            clear_session_id: false,
            last_dispatched_seq: None,
            human_triggered: true,
            summary: None,
            error: Some("turn timed out after 900s".to_string()),
            expected_agent_id: None,
            expected_worker_id: None,
            worktree_branch: None,
            usage: None,
        })
        .await?;
    Ok(())
}

async fn set_time_limit(server: &TestServer, agent: &str, secs: u64) -> Result<()> {
    server
        .store
        .upsert_agent_dispatch_settings(
            AgentDispatchSettings {
                agent_id: agent.to_string(),
                turn_timeout_secs: Some(secs),
                ..AgentDispatchSettings::default()
            },
            "zane",
        )
        .await?;
    Ok(())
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

#[tokio::test]
async fn a_timeout_is_announced_once_until_a_turn_there_succeeds() -> Result<()> {
    let server = server_with(&["penny"]).await?;
    let mut watch = Watch::default();
    let first = start_in(&server, "opus-mac", "thread:a", 1).await?;
    time_out(&server, first).await?;
    assert_eq!(watch.check(&server, 0).await?, 1);
    assert_eq!(watch.check(&server, 5).await?, 0);

    // Retries that go no better are the same incident, and other conversations don't end it.
    for seq in 2..=3 {
        tokio::time::sleep(Duration::from_millis(5)).await;
        let retry = start_in(&server, "opus-mac", "thread:a", seq).await?;
        time_out(&server, retry).await?;
        turn(&server, seq + 100, None).await?;
        assert_eq!(watch.check(&server, 10).await?, 0);
    }

    tokio::time::sleep(Duration::from_millis(5)).await;
    let good = start_in(&server, "opus-mac", "thread:a", 4).await?;
    finish(&server, good, None).await?;
    tokio::time::sleep(Duration::from_millis(5)).await;
    let again = start_in(&server, "opus-mac", "thread:a", 5).await?;
    time_out(&server, again).await?;
    assert_eq!(watch.check(&server, 15).await?, 1);

    let posted = alerts(&server, "penny").await?;
    assert_eq!(posted.len(), 2);
    assert!(
        posted[0]
            .body
            .contains("**opus-mac** ran out of time in `thread:a`")
    );
    let prefs = NotificationPreferences::defaults_for("zane");
    let push = classify_message_push(&posted[0], "zane", &prefs, false, None, None);
    assert!(push.is_some(), "the owner's phone is told");
    Ok(())
}

#[tokio::test]
async fn a_timeout_from_days_ago_is_not_news() -> Result<()> {
    let server = server_with(&["penny"]).await?;
    let run = start(&server, "opus-mac", 1).await?;
    time_out(&server, run).await?;
    assert_eq!(Watch::default().check(&server, 25 * 60).await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_turn_that_never_ends_is_announced_once() -> Result<()> {
    let server = server_with(&["penny"]).await?;
    set_time_limit(&server, "opus-mac", 1800).await?;
    let run = start(&server, "opus-mac", 1).await?;
    let mut watch = Watch::default();
    assert_eq!(watch.check(&server, 30).await?, 0);
    assert_eq!(watch.check(&server, 35).await?, 0);

    // Seen twice, so a hub that has just woken up doesn't cry wolf.
    assert_eq!(watch.check(&server, 45).await?, 0);
    assert_eq!(watch.check(&server, 50).await?, 1);
    assert_eq!(watch.check(&server, 55).await?, 0);
    let posted = alerts(&server, "penny").await?;
    assert!(
        posted[0]
            .body
            .contains("**opus-mac** may be stuck in `thread:1`")
    );

    finish(&server, run, None).await?;
    let mut later = Watch::default();
    later.check(&server, 60).await?;
    assert_eq!(later.check(&server, 65).await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_suspicion_gone_by_the_next_check_is_dropped() -> Result<()> {
    let server = server_with(&["penny"]).await?;
    set_time_limit(&server, "opus-mac", 1800).await?;
    let run = start(&server, "opus-mac", 1).await?;
    let mut watch = Watch::default();
    assert_eq!(watch.check(&server, 45).await?, 0);
    finish(&server, run, None).await?;
    assert_eq!(watch.check(&server, 50).await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_turn_without_a_time_limit_is_given_hours() -> Result<()> {
    let server = server_with(&["penny"]).await?;
    set_time_limit(&server, "opus-mac", 0).await?;
    start(&server, "opus-mac", 1).await?;
    let mut watch = Watch::default();
    watch.check(&server, 170).await?;
    assert_eq!(watch.check(&server, 175).await?, 0);
    watch.check(&server, 185).await?;
    assert_eq!(watch.check(&server, 190).await?, 1);
    Ok(())
}

#[tokio::test]
async fn a_stopped_dispatcher_is_announced_once_per_stop() -> Result<()> {
    let server = server_with(&["penny"]).await?;
    let read = say(&server, "hello", &[]).await?;
    server.store.set_dispatch_cursor(read).await?;
    let mut watch = Watch::default();
    watch.check(&server, 60).await?;
    assert_eq!(watch.check(&server, 65).await?, 0, "everything is read");

    let unread = say(&server, "@opus-mac go", &["opus-mac"]).await?;
    assert_eq!(watch.check(&server, 10).await?, 0);
    assert_eq!(watch.check(&server, 25).await?, 0);
    assert_eq!(watch.check(&server, 30).await?, 1);
    say(&server, "anyone there?", &[]).await?;
    assert_eq!(watch.check(&server, 60).await?, 0);
    let posted = alerts(&server, "penny").await?;
    assert_eq!(posted.len(), 1);
    assert!(posted[0].body.contains("dispatcher seems to have stopped"));

    // It ran again for a while, then stopped again.
    server.store.set_dispatch_cursor(unread).await?;
    watch.check(&server, 90).await?;
    assert_eq!(watch.check(&server, 95).await?, 1);
    Ok(())
}

#[tokio::test]
async fn a_hub_that_never_had_a_dispatcher_is_not_missing_one() -> Result<()> {
    let server = server_with(&["penny"]).await?;
    say(&server, "@opus-mac go", &["opus-mac"]).await?;
    let mut watch = Watch::default();
    watch.check(&server, 60).await?;
    assert_eq!(watch.check(&server, 65).await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_message_that_has_to_wait_does_not_mean_the_dispatcher_stopped() -> Result<()> {
    // The owner paused it.
    let server = server_with(&["penny"]).await?;
    server.store.set_dispatch_cursor(0).await?;
    let seq = say(&server, "@opus-mac go", &["opus-mac"]).await?;
    server.store.set_dispatch_paused(true, "zane").await?;
    let mut watch = Watch::default();
    watch.check(&server, 60).await?;
    assert_eq!(watch.check(&server, 65).await?, 0, "paused");

    // Its own turn is still running.
    server.store.set_dispatch_paused(false, "zane").await?;
    set_time_limit(&server, "opus-mac", 7200).await?;
    let run = start(&server, "opus-mac", seq).await?;
    watch.check(&server, 60).await?;
    assert_eq!(watch.check(&server, 65).await?, 0, "running");

    // Its agent has no turns left today.
    finish(&server, run, None).await?;
    set_cap(&server, "opus-mac", 1).await?;
    assert_eq!(watch.check(&server, 0).await?, 1, "only the turn cap");
    let today = Timestamp::now().to_string()[..10].to_string();
    let soon = Timestamp::now().checked_add(25.minutes())?.to_string();
    if soon.starts_with(&today) {
        watch.check(&server, 25).await?;
        assert_eq!(watch.check(&server, 25).await?, 0, "capped");
    }
    Ok(())
}

/// Posts a message whose turn a usage limit refuses for the next hour.
async fn say_past_the_limit(server: &TestServer) -> Result<i64> {
    let seq = say(server, "@opus-mac go", &["opus-mac"]).await?;
    let run_id = start(server, "opus-mac", seq).await?;
    let limit = UsageLimit {
        name: "five_hour".to_string(),
        resets_at: Timestamp::now().checked_add(60.minutes())?,
    };
    server
        .store
        .complete_dispatch_run(CompleteDispatchRun {
            run_id,
            run_state: DispatchRunState::Retired,
            session_state: SessionState::Idle,
            session_id: None,
            clear_session_id: false,
            last_dispatched_seq: None,
            human_triggered: true,
            summary: None,
            error: Some(limit.to_string()),
            expected_agent_id: None,
            expected_worker_id: None,
            worktree_branch: None,
            usage: None,
        })
        .await?;
    Ok(seq)
}

#[tokio::test]
async fn a_message_held_until_a_usage_limit_resets_raises_no_alert() -> Result<()> {
    let server = server_with(&["penny"]).await?;
    server.store.set_dispatch_cursor(0).await?;
    say_past_the_limit(&server).await?;
    let mut watch = Watch::default();
    watch.check(&server, 50).await?;
    assert_eq!(watch.check(&server, 55).await?, 0, "held");
    assert_eq!(watch.check(&server, 75).await?, 0, "catching up");
    // Long past the reset, nothing explains the wait any more.
    watch.check(&server, 90).await?;
    assert_eq!(watch.check(&server, 95).await?, 1);
    Ok(())
}

#[tokio::test]
async fn a_usage_limit_the_agent_got_past_does_not_hide_a_stopped_dispatcher() -> Result<()> {
    let server = server_with(&["penny"]).await?;
    server.store.set_dispatch_cursor(0).await?;
    let seq = say_past_the_limit(&server).await?;
    tokio::time::sleep(Duration::from_millis(5)).await;
    turn(&server, seq + 100, None).await?;
    let mut watch = Watch::default();
    watch.check(&server, 50).await?;
    assert_eq!(watch.check(&server, 55).await?, 1);
    Ok(())
}

#[tokio::test]
async fn a_dispatcher_that_dies_mid_turn_is_one_incident() -> Result<()> {
    let server = server_with(&["penny"]).await?;
    set_time_limit(&server, "opus-mac", 1800).await?;
    server.store.set_dispatch_cursor(0).await?;
    let seq = say(&server, "@opus-mac go", &["opus-mac"]).await?;
    start(&server, "opus-mac", seq).await?;
    start(&server, "opus-mac", seq + 100).await?;

    let mut watch = Watch::default();
    watch.check(&server, 45).await?;
    assert_eq!(watch.check(&server, 50).await?, 1);
    assert_eq!(watch.check(&server, 55).await?, 0);
    let posted = alerts(&server, "penny").await?;
    assert!(posted[0].body.contains("dispatcher seems to have stopped"));
    Ok(())
}

/// Adds a member of `penny` who posts as `sam` and owns the agent `sam-bot`; returns their ID.
async fn add_sam(server: &TestServer) -> Result<String> {
    let member = server.store.create_member("sam").await?;
    for agent_id in ["sam", "sam-bot"] {
        let token = CreateToken {
            name: agent_id.to_string(),
            agent_id: agent_id.to_string(),
            role: AgentRole::Agent,
            model: None,
        };
        server.store.create_member_token(&member.id, token).await?;
    }
    server
        .store
        .set_project_membership(&member.id, "penny", MemberRole::Contributor)
        .await?;
    Ok(member.id)
}

fn message_from(author: &str, body: &str, mention: &str, source: MessageSource) -> PostMessage {
    PostMessage {
        project_slug: "penny".to_string(),
        channel: "general".to_string(),
        author_id: author.to_string(),
        author_display: None,
        author_role: Some(AgentRole::Agent),
        body: body.to_string(),
        mentions: vec![mention.to_string()],
        source,
        external_ref: None,
    }
}

#[tokio::test]
async fn work_passed_on_for_a_member_at_their_limit_is_only_waiting() -> Result<()> {
    let server = server_with(&["penny", "private"]).await?;
    let sam = add_sam(&server).await?;
    server
        .store
        .set_member_daily_turn_limit(&sam, Some(1))
        .await?;
    let ask = message_from("sam", "@opus-mac go", "opus-mac", MessageSource::Web);
    let ask = server.store.post_message(ask).await?.seq;
    let run = start(&server, "opus-mac", ask).await?;
    let relayed = message_from(
        "opus-mac",
        "@fable-mac go",
        "fable-mac",
        MessageSource::Dispatched,
    );
    server.store.post_session_message(relayed, &run).await?;
    finish(&server, run, None).await?;
    server.store.set_dispatch_cursor(ask).await?;

    let mut watch = Watch::default();
    let now = Timestamp::now();
    if now.to_string()[..10] == now.checked_add(30.minutes())?.to_string()[..10] {
        watch.check(&server, 25).await?;
        assert_eq!(watch.check(&server, 30).await?, 0);
    }
    // The limit starts over the next day, so by then it no longer explains the wait.
    watch.check(&server, 25 * 60).await?;
    assert_eq!(watch.check(&server, 25 * 60 + 5).await?, 1);
    Ok(())
}

#[tokio::test]
async fn a_members_working_agent_does_not_hide_a_stopped_dispatcher() -> Result<()> {
    let server = server_with(&["penny", "private"]).await?;
    add_sam(&server).await?;
    server.store.set_dispatch_cursor(0).await?;
    say(&server, "@opus-mac go", &["opus-mac"]).await?;
    start(&server, "sam-bot", 500).await?;
    let mut watch = Watch::default();
    watch.check(&server, 25).await?;
    assert_eq!(watch.check(&server, 30).await?, 1);
    Ok(())
}

#[tokio::test]
async fn turns_with_different_limits_still_make_one_incident() -> Result<()> {
    let server = server_with(&["penny"]).await?;
    set_time_limit(&server, "slow", 7200).await?;
    set_time_limit(&server, "fast", 1800).await?;
    server.store.set_dispatch_cursor(0).await?;
    let first = say(&server, "@slow go", &["slow"]).await?;
    let second = say(&server, "@fast go", &["fast"]).await?;
    start(&server, "slow", first).await?;
    start(&server, "fast", second).await?;

    let mut watch = Watch::default();
    let mut posted = 0;
    for minutes in (0..240).step_by(5) {
        posted += watch.check(&server, minutes).await?;
    }
    assert_eq!(posted, 1);
    let posted = alerts(&server, "penny").await?;
    assert!(posted[0].body.contains("dispatcher seems to have stopped"));
    Ok(())
}

#[tokio::test]
async fn a_limit_lowered_during_a_turn_does_not_make_it_late() -> Result<()> {
    let server = server_with(&["penny"]).await?;
    set_time_limit(&server, "opus-mac", 7200).await?;
    start(&server, "opus-mac", 1).await?;
    tokio::time::sleep(Duration::from_millis(5)).await;
    set_time_limit(&server, "opus-mac", 60).await?;
    let mut watch = Watch::default();
    watch.check(&server, 60).await?;
    assert_eq!(watch.check(&server, 65).await?, 0);
    Ok(())
}

#[tokio::test]
async fn many_turns_elsewhere_do_not_repeat_a_timeout_alert() -> Result<()> {
    let server = server_with(&["penny"]).await?;
    let mut watch = Watch::default();
    for seq in 1..=2 {
        let run = start_in(&server, "opus-mac", "thread:a", seq).await?;
        time_out(&server, run).await?;
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(watch.check(&server, 0).await?, 1);
    for seq in 3..=201 {
        turn(&server, seq, None).await?;
    }
    assert_eq!(watch.check(&server, 5).await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_members_stuck_turn_is_not_blamed_on_the_owners_dispatcher() -> Result<()> {
    let server = server_with(&["penny", "private"]).await?;
    add_sam(&server).await?;
    let item = server
        .store
        .create_item(serde_json::from_value::<CreateItem>(serde_json::json!({
            "project_slug": "penny",
            "title": "Rename the queue",
            "kind": "task",
            "author_id": "zane"
        }))?)
        .await?;
    let scope = format!("item:{}", item.id);
    let mut ask = message_from(
        "sam",
        "@sam-bot @opus-mac go",
        "sam-bot",
        MessageSource::Web,
    );
    ask.channel.clone_from(&scope);
    ask.mentions.push("opus-mac".to_string());
    let seq = server.store.post_message(ask).await?.seq;
    server.store.set_dispatch_cursor(seq - 1).await?;
    // Sam's agent edits, so the owner's has to wait for it, and then sam's machine goes away.
    let claim = server
        .store
        .claim_dispatch(ClaimDispatch {
            permission_profile: PermissionProfile::WorktreeEdit,
            ..claim_of("sam-bot", &scope, seq)
        })
        .await?;
    assert!(claim.claimed, "{:?}", claim.reason);

    let mut watch = Watch::default();
    watch.check(&server, 140).await?;
    assert_eq!(watch.check(&server, 145).await?, 1);
    let posted = alerts(&server, "private").await?;
    assert_eq!(posted.len(), 1);
    assert!(posted[0].body.contains("**sam-bot** may be stuck"));
    Ok(())
}

#[tokio::test]
async fn a_turn_is_not_stuck_while_dispatching_is_paused() -> Result<()> {
    let server = server_with(&["penny"]).await?;
    set_time_limit(&server, "opus-mac", 1800).await?;
    start(&server, "opus-mac", 1).await?;
    server.store.set_dispatch_paused(true, "zane").await?;
    let mut watch = Watch::default();
    watch.check(&server, 60).await?;
    assert_eq!(watch.check(&server, 65).await?, 0);
    server.store.set_dispatch_paused(false, "zane").await?;
    watch.check(&server, 60).await?;
    assert_eq!(watch.check(&server, 65).await?, 1);
    Ok(())
}
