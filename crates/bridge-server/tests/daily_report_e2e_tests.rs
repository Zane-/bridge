//! The hub's daily report, published against a real store.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use std::collections::BTreeSet;

use anyhow::{Context, Result};
use bridge_core::{
    AgentRole, ClaimDispatch, CompleteDispatchRun, DispatchRunState, ItemStatus, MemberRole,
    Message, MessageSource, PermissionProfile, ProjectFilesQuery, ReadMessagesFilter, SessionState,
    UpdateItem, UpsertProject,
};
use bridge_dispatch::is_bridge_system_message;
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
            expected_worker_id: None,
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
        "**opus-mac**: 1 turn, 1 failed, cost not reported. Last error: OAuth token has expired",
    ] {
        assert!(texts[0].contains(expected), "{expected}:\n{}", texts[0]);
    }

    let posted = announcements(&server, "penny").await?;
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].author_id, "bridge");
    // Only the owner is named, and the router would ignore the message even if an agent were.
    assert_eq!(posted[0].mentions, ["zane"]);
    assert!(!is_bridge_system_message(&posted[0]));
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
async fn a_task_with_a_pr_attached_is_listed_as_that_pr() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    server.store.upsert_project(project("penny")).await?;
    let (_, owner) = server.mint_token("zane", AgentRole::Admin).await?;
    let (now, hour) = tomorrow();

    for (title, pr_number, status) in [
        ("Rate limit logins", Some(7), "in_review"),
        ("Rename the queue", Some(8), "changes_requested"),
        ("Add a logout link", Some(9), "in_review"),
        ("Drop the old login", Some(10), "closed"),
        ("Parent of a PR", None, "in_review"),
        ("Write the runbook", None, "closed"),
    ] {
        let item = json!({
            "project_slug": "penny", "title": title, "kind": "task",
            "pr_number": pr_number, "status": status
        });
        let created = server
            .post_expect_json("/api/items", Some(&owner), item, StatusCode::CREATED)
            .await?;
        if pr_number == Some(9) {
            let merged = UpdateItem {
                status: Some(ItemStatus::Merged),
                from_github_sync: true,
                ..UpdateItem::default()
            };
            let id = created["id"].as_str().context("item id")?;
            server.store.update_item(id, merged).await?;
        }
    }

    let store = server.store.as_ref();
    let published =
        publish_due_reports(store, now, &TimeZone::UTC, hour, &mut BTreeSet::new()).await;
    assert_eq!(published, 1);
    let texts = reports(&server, "penny").await?;
    for expected in [
        "## Merged (1)\n\n- #9 Add a logout link",
        "## Tasks finished (1)\n\n- Write the runbook",
        "## Waiting on review (1)\n\n- #7 Rate limit logins",
        "## Changes requested (1)\n\n- #8 Rename the queue",
    ] {
        assert!(texts[0].contains(expected), "{expected}:\n{}", texts[0]);
    }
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
    let (store, zone) = (server.store.as_ref(), TimeZone::UTC);
    failed_turn(&server, "penny").await?;

    // A report with nothing in it would still tell the viewer that agents ran.
    let published = publish_due_reports(store, now, &zone, hour, &mut BTreeSet::new()).await;
    assert_eq!(published, 0);
    assert_eq!(reports(&server, "penny").await?, Vec::<String>::new());
    assert_eq!(announcements(&server, "penny").await?.len(), 0);

    let item = json!({
        "project_slug": "penny", "title": "Ship the login page", "kind": "pr", "status": "in_review"
    });
    create(&server, &owner, "/api/items", item).await?;
    let published = publish_due_reports(store, now, &zone, hour, &mut BTreeSet::new()).await;
    assert_eq!(published, 1);
    let texts = reports(&server, "penny").await?;
    assert!(texts[0].contains("Ship the login page"), "{}", texts[0]);
    for hidden in ["## Agents", "opus-mac"] {
        assert!(!texts[0].contains(hidden), "{hidden}:\n{}", texts[0]);
    }
    let posted = announcements(&server, "penny").await?;
    assert!(!posted[0].body.contains("agent turn"), "{}", posted[0].body);

    // The owner still hears of the failure, in a project nobody else can read.
    server.store.upsert_project(project("private")).await?;
    publish_due_reports(store, now, &zone, hour, &mut BTreeSet::new()).await;
    let texts = reports(&server, "private").await?;
    assert!(texts[0].contains("cannot sign in"), "{}", texts[0]);
    Ok(())
}
