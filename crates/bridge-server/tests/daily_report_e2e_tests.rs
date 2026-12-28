//! The hub's daily report, published against a real store.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use std::collections::BTreeSet;

use anyhow::{Context, Result};
use bridge_core::{
    AgentRole, BridgeError, ClaimDispatch, CompleteDispatchRun, CreateItem, DispatchRunState,
    ItemKind, ItemStatus, MemberRole, Message, MessageSource, PermissionProfile, PostMessage,
    ProjectFilesQuery, ReadMessagesFilter, SessionState, UpdateItem, UpsertProject,
};
use bridge_server::AuthConfig;
use bridge_server::daily_report::publish_due_reports;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};
use reqwest::StatusCode;
use serde_json::{Value, json};

use crate::common::TestServer;

fn project(slug: &str) -> UpsertProject {
    UpsertProject {
        slug: slug.to_string(),
        name: slug.to_uppercase(),
        repo: None,
        default_branch: None,
        goal: None,
        codepaths: None,
        conventions: None,
        discord_channel_id: None,
        discord_webhook_url: None,
    }
}

/// A report time whose window holds everything recorded from now on.
fn tomorrow() -> (Timestamp, i8) {
    let now = Timestamp::now();
    let hour = TimeZone::UTC.to_offset(now).to_datetime(now).hour();
    (now.checked_add(24.hours()).expect("tomorrow"), hour)
}

async fn announcements(server: &TestServer, slug: &str) -> Result<Vec<Message>> {
    Ok(server
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some(slug.to_string()),
            channel: Some("general".to_string()),
            ..ReadMessagesFilter::default()
        })
        .await?
        .into_iter()
        .filter(|m| m.source == MessageSource::System)
        .collect())
}

/// Returns the text of each report file in the project's Files.
async fn reports(server: &TestServer, slug: &str) -> Result<Vec<String>> {
    let files = server
        .store
        .list_project_files(ProjectFilesQuery {
            project_slug: slug.to_string(),
            ..ProjectFilesQuery::default()
        })
        .await?
        .files;
    let mut texts = Vec::new();
    for file in files {
        assert!(file.filename.starts_with("daily-report-"), "{file:?}");
        let stored = server.store.get_attachment(&file.id).await?;
        texts.push(String::from_utf8(stored.data)?);
    }
    Ok(texts)
}

async fn create(server: &TestServer, token: &str, path: &str, body: Value) -> Result<()> {
    server
        .post_expect_json(path, Some(token), body, StatusCode::CREATED)
        .await?;
    Ok(())
}

async fn failed_turn(server: &TestServer, slug: &str) -> Result<()> {
    let claim = server
        .store
        .claim_dispatch(ClaimDispatch {
            agent_id: "opus-mac".to_string(),
            project_slug: slug.to_string(),
            scope_key: "channel:general".to_string(),
            reply_channel: "general".to_string(),
            runtime: "mock".to_string(),
            cwd: "/tmp/penny".to_string(),
            worktree_branch: None,
            permission_profile: PermissionProfile::ReadReviewReply,
            preassigned_session_id: None,
            trigger_seq: 1,
            trigger_source: MessageSource::Web,
            trigger_author_id: "zane".to_string(),
            trigger_author_role: Some(AgentRole::Admin),
            coalesced_seqs: vec![],
            worker_id: "test".to_string(),
            force_rotate: false,
            streams_events: false,
        })
        .await?;
    let run = claim.run.context("claimed")?;
    server
        .store
        .complete_dispatch_run(CompleteDispatchRun {
            run_id: run.id,
            run_state: DispatchRunState::Failed,
            session_state: SessionState::Failed,
            session_id: None,
            clear_session_id: false,
            last_dispatched_seq: None,
            human_triggered: true,
            summary: None,
            error: Some("OAuth token has expired".to_string()),
            expected_agent_id: None,
            worktree_branch: None,
            usage: None,
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn each_project_with_news_gets_one_report_in_its_files() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    for slug in ["penny", "quiet"] {
        server.store.upsert_project(project(slug)).await?;
    }
    let (_, owner) = server.mint_token("zane", AgentRole::Admin).await?;
    let (now, hour) = tomorrow();

    for (title, status) in [
        ("Ship the login page", "in_review"),
        ("Pick a queue library", "blocked"),
    ] {
        create(
            &server,
            &owner,
            "/api/items",
            json!({ "project_slug": "penny", "title": title, "kind": "pr", "status": status }),
        )
        .await?;
    }
    let card = json!({
        "project_slug": "penny",
        "channel": "general",
        "title": "Merge the login page",
        "action_kind": "merge_pr",
        "target": "PR 1"
    });
    server
        .post_expect_json("/api/approvals", Some(&owner), card, StatusCode::OK)
        .await?;
    failed_turn(&server, "penny").await?;

    let zone = TimeZone::UTC;
    let mut settled = BTreeSet::new();
    let store = server.store.as_ref();
    assert_eq!(
        publish_due_reports(store, now, &zone, hour, &mut settled).await,
        1
    );

    let texts = reports(&server, "penny").await?;
    assert_eq!(texts.len(), 1);
    for expected in [
        "## Needs you (1)",
        "Merge the login page",
        "## Waiting on review (1)",
        "Ship the login page",
        "## Blocked (1)",
        "**opus-mac**: 1 turn, 1 failed. Last error: OAuth token has expired",
    ] {
        assert!(texts[0].contains(expected), "{expected}:\n{}", texts[0]);
    }

    let posted = announcements(&server, "penny").await?;
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].author_id, "bridge");
    assert_eq!(posted[0].mentions, ["zane"]);
    // An untrusted role keeps the dispatcher from starting a turn, whoever is named.
    assert_eq!(posted[0].author_role, Some(AgentRole::ReadOnly));
    assert!(posted[0].body.contains("1 waiting on review"));
    assert!(posted[0].body.contains("1 agent turn (1 failed)"));
    assert!(posted[0].body.contains("](/api/attachments/"));
    assert_eq!(reports(&server, "quiet").await?, Vec::<String>::new());

    // A restarted hub forgets `settled` but must not publish the same day twice.
    let again = publish_due_reports(store, now, &zone, hour, &mut BTreeSet::new()).await;
    assert_eq!(again, 0);
    assert_eq!(reports(&server, "penny").await?.len(), 1);
    assert_eq!(announcements(&server, "penny").await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_project_with_viewers_leaves_agent_runs_out() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    server.store.upsert_project(project("penny")).await?;
    let member = server.store.create_member("Sam").await?;
    server
        .store
        .set_project_membership(&member.id, "penny", MemberRole::Viewer)
        .await?;
    let (_, owner) = server.mint_token("zane", AgentRole::Admin).await?;
    let (now, hour) = tomorrow();
    failed_turn(&server, "penny").await?;
    let store = server.store.as_ref();
    let zone = TimeZone::UTC;

    // Runs alone are not news here, or the report would give them away by existing.
    let published = publish_due_reports(store, now, &zone, hour, &mut BTreeSet::new()).await;
    assert_eq!(published, 0);
    assert_eq!(reports(&server, "penny").await?, Vec::<String>::new());
    assert_eq!(announcements(&server, "penny").await?.len(), 0);

    create(
        &server,
        &owner,
        "/api/items",
        json!({ "project_slug": "penny", "title": "Pick a queue", "kind": "task", "status": "blocked" }),
    )
    .await?;
    let published = publish_due_reports(store, now, &zone, hour, &mut BTreeSet::new()).await;
    assert_eq!(published, 1);
    let texts = reports(&server, "penny").await?;
    assert!(texts[0].contains("## Blocked (1)"), "{}", texts[0]);
    assert!(!texts[0].contains("opus-mac"), "{}", texts[0]);
    let posted = announcements(&server, "penny").await?;
    assert!(!posted[0].body.contains("agent turn"), "{}", posted[0].body);
    Ok(())
}

#[tokio::test]
async fn a_pr_recorded_on_a_task_is_reported_as_a_pr() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    server.store.upsert_project(project("penny")).await?;
    let (now, hour) = tomorrow();

    for (number, title, kind, status) in [
        (11, "Add search", ItemKind::Task, ItemStatus::InReview),
        (
            12,
            "Add export",
            ItemKind::Task,
            ItemStatus::ChangesRequested,
        ),
        (13, "Add login", ItemKind::Bug, ItemStatus::Merged),
    ] {
        let input: CreateItem = serde_json::from_value(json!({
            "project_slug": "penny",
            "title": title,
            "kind": kind,
            "status": "in_review",
            "author_id": "opus-mac",
            "pr_number": number
        }))?;
        let item = server.store.create_item(input).await?;
        // As on a real hub: opened in review, then moved on by a review or a merge.
        server
            .store
            .update_item(
                &item.id,
                UpdateItem {
                    status: Some(status),
                    // Only GitHub sync may record a merge.
                    from_github_sync: true,
                    ..UpdateItem::default()
                },
            )
            .await?;
    }

    let published = publish_due_reports(
        server.store.as_ref(),
        now,
        &TimeZone::UTC,
        hour,
        &mut BTreeSet::new(),
    )
    .await;
    assert_eq!(published, 1);
    let texts = reports(&server, "penny").await?;
    for expected in [
        "## Merged (1)\n\n- #13 Add login",
        "## Waiting on review (1)\n\n- #11 Add search",
        "## Changes requested (1)\n\n- #12 Add export",
    ] {
        assert!(texts[0].contains(expected), "{expected}:\n{}", texts[0]);
    }
    assert!(!texts[0].contains("## Tasks finished"), "{}", texts[0]);
    Ok(())
}

#[tokio::test]
async fn only_the_hub_can_claim_a_days_report() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    server.store.upsert_project(project("penny")).await?;

    for source in [
        MessageSource::Web,
        MessageSource::Mcp,
        MessageSource::System,
    ] {
        let result = server
            .store
            .post_message(PostMessage {
                project_slug: "penny".to_string(),
                channel: "general".to_string(),
                author_id: "opus-mac".to_string(),
                author_display: None,
                author_role: Some(AgentRole::Agent),
                body: "not a report".to_string(),
                mentions: vec![],
                source,
                external_ref: Some("daily-report:penny:2026-12-28".to_string()),
            })
            .await;
        assert!(
            matches!(result, Err(BridgeError::InvalidInput(_))),
            "{source:?}: {result:?}"
        );
    }
    Ok(())
}
