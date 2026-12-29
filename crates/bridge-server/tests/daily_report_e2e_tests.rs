//! The hub's daily report, published against a real store.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use std::collections::BTreeSet;

use anyhow::{Context, Result};
use bridge_core::{
    AgentRole, ClaimDispatch, CompleteDispatchRun, CreateToken, CreateVerificationRun,
    DispatchRunState, ItemStatus, MemberRole, Message, MessageSource, PermissionProfile,
    ProjectFilesQuery, ReadMessagesFilter, SaveDailyReport, SessionState, UpdateItem,
    UpdateReportSettings, UpdateVerificationRun, UpsertProject, VerificationState,
};
use bridge_dispatch::is_bridge_system_message;
use bridge_server::AuthConfig;
use bridge_server::daily_report::publish_due_reports;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};
use reqwest::{StatusCode, header};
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

async fn mint_member_token(
    server: &TestServer,
    slug: &str,
    handle: &str,
    role: MemberRole,
) -> Result<String> {
    let member = server.store.create_member(handle).await?;
    server
        .store
        .set_project_membership(&member.id, slug, role)
        .await?;
    let created = server
        .store
        .create_member_token(
            &member.id,
            CreateToken {
                name: handle.to_string(),
                agent_id: handle.to_string(),
                role: AgentRole::Agent,
                model: None,
            },
        )
        .await?;
    Ok(created.plaintext)
}

async fn add_verification_run(
    server: &TestServer,
    slug: &str,
    sha: &str,
    suite: &str,
    state: VerificationState,
) -> Result<()> {
    let run = server
        .store
        .create_verification_run(CreateVerificationRun {
            project_slug: slug.to_string(),
            sha: sha.to_string(),
            suite: suite.to_string(),
            command: vec!["cargo".to_string(), "test".to_string()],
            required: true,
            requested_by: "zane".to_string(),
        })
        .await?;
    server
        .store
        .update_verification_run(
            &run.id,
            UpdateVerificationRun {
                state,
                exit_code: Some(i32::from(state != VerificationState::Passed)),
                duration_ms: Some(1200),
                log_tail: None,
            },
        )
        .await?;
    Ok(())
}

#[tokio::test]
async fn generate_now_is_owner_only_idempotent_regenerates_and_works_on_quiet_days() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    server.store.upsert_project(project("penny")).await?;
    let (_, owner) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, owner_agent) = server.mint_token("opus-mac", AgentRole::Agent).await?;
    let viewer = mint_member_token(&server, "penny", "sam", MemberRole::Viewer).await?;
    let contrib = mint_member_token(&server, "penny", "pat", MemberRole::Contributor).await?;

    // Non-admin tokens (including owner-side Agent tokens) cannot generate or read/write settings.
    for token in [&owner_agent, &viewer, &contrib] {
        assert_eq!(
            server
                .post_status("/api/projects/penny/reports", Some(token), json!({}))
                .await?,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            server
                .get_status("/api/projects/penny/report-settings", Some(token))
                .await?,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            server
                .patch_status(
                    "/api/projects/penny/report-settings",
                    Some(token),
                    json!({ "enabled": false })
                )
                .await?,
            StatusCode::FORBIDDEN
        );
    }

    // Explicit Generate now succeeds even on a quiet day.
    let first = server
        .post_expect_json(
            "/api/projects/penny/reports",
            Some(&owner),
            json!({}),
            StatusCode::CREATED,
        )
        .await?;
    let date = first["report_date"].as_str().context("date")?.to_string();
    assert_eq!(first["revision"], 1);
    assert_eq!(first["generated_by"], "zane");
    assert_eq!(first["filename"], format!("daily-report-{date}.md"));

    // Calling again without regenerate returns the same report with 200 OK.
    let same = server
        .post_expect_json(
            "/api/projects/penny/reports",
            Some(&owner),
            json!({}),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(same["attachment_id"], first["attachment_id"]);

    // Regenerating produces revision 2 (-r2.md) and keeps both announcements.
    let second = server
        .post_expect_json(
            "/api/projects/penny/reports",
            Some(&owner),
            json!({ "regenerate": true }),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(second["revision"], 2);
    assert_eq!(second["filename"], format!("daily-report-{date}-r2.md"));
    assert_ne!(second["attachment_id"], first["attachment_id"]);
    assert_eq!(announcements(&server, "penny").await?.len(), 2);

    // Unknown fields are rejected cleanly.
    assert_eq!(
        server
            .post_status(
                "/api/projects/penny/reports",
                Some(&owner),
                json!({ "unknown": true })
            )
            .await?,
        StatusCode::BAD_REQUEST
    );
    Ok(())
}

async fn link_active_goal(
    server: &TestServer,
    owner: &str,
    slug: &str,
    item_title: &str,
    goal_title: &str,
    daily_turn_budget: u32,
) -> Result<String> {
    let item = server
        .post_expect_json(
            "/api/items",
            Some(owner),
            json!({
                "project_slug": slug,
                "title": item_title,
                "kind": "task",
                "status": "in_progress"
            }),
            StatusCode::CREATED,
        )
        .await?;
    let item_id = item["id"].as_str().context("item id")?.to_string();
    let goal = server
        .post_expect_json(
            &format!("/api/projects/{slug}/goals"),
            Some(owner),
            json!({
                "title": goal_title,
                "daily_turn_budget": daily_turn_budget,
                "status": "active"
            }),
            StatusCode::CREATED,
        )
        .await?;
    let goal_id = goal["id"].as_str().context("goal id")?;
    server
        .post_expect_json(
            &format!("/api/goals/{goal_id}/links"),
            Some(owner),
            json!({ "target_kind": "item", "target_id": item_id }),
            StatusCode::CREATED,
        )
        .await?;
    Ok(item_id)
}

async fn run_succeeded_turn(server: &TestServer, slug: &str, scope_key: &str) -> Result<()> {
    let claim = server
        .store
        .claim_dispatch(ClaimDispatch {
            agent_id: "opus-mac".to_string(),
            project_slug: slug.to_string(),
            scope_key: scope_key.to_string(),
            reply_channel: scope_key.to_string(),
            runtime: "mock".to_string(),
            cwd: format!("/tmp/{slug}"),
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
            run_state: DispatchRunState::Succeeded,
            session_state: SessionState::Idle,
            session_id: None,
            clear_session_id: false,
            last_dispatched_seq: None,
            human_triggered: true,
            summary: None,
            error: None,
            expected_agent_id: None,
            expected_worker_id: None,
            worktree_branch: None,
            usage: None,
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn member_access_and_download_headers_enforce_viewer_boundaries() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    server.store.upsert_project(project("penny")).await?;
    server.store.upsert_project(project("other")).await?;
    let (_, owner) = server.mint_token("zane", AgentRole::Admin).await?;
    let viewer = mint_member_token(&server, "penny", "sam", MemberRole::Viewer).await?;

    // Seed agent activity, a goal turn, and a failed verification run in `penny`.
    link_active_goal(&server, &owner, "penny", "Fix tests", "Reduce flakiness", 5).await?;
    failed_turn(&server, "penny").await?;
    add_verification_run(
        &server,
        "penny",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "rust",
        VerificationState::Failed,
    )
    .await?;

    let created = server
        .post_expect_json(
            "/api/projects/penny/reports",
            Some(&owner),
            json!({}),
            StatusCode::CREATED,
        )
        .await?;
    let date = created["report_date"].as_str().context("date")?;

    let listed = server
        .get_json("/api/projects/penny/reports", Some(&viewer))
        .await?;
    assert_eq!(listed["reports"].as_array().unwrap().len(), 1);
    let read = server
        .get_json(
            &format!("/api/projects/penny/reports/{date}"),
            Some(&viewer),
        )
        .await?;
    let markdown = read["markdown"].as_str().context("markdown")?;
    assert!(
        markdown.contains("## Failed verification (1)"),
        "{markdown}"
    );
    assert!(
        markdown.contains("rust at `aaaaaaaaaaaa`: failed"),
        "{markdown}"
    );
    for hidden in [
        "## Agents",
        "## Goals",
        "opus-mac",
        "Reduce flakiness",
        "agent turn",
    ] {
        assert!(!markdown.contains(hidden), "{hidden}:\n{markdown}");
    }

    let dl = server
        .get(
            &format!("/api/projects/penny/reports/{date}/download"),
            Some(&viewer),
        )
        .await?;
    assert_eq!(dl.status(), StatusCode::OK);
    let hdr = |name| dl.headers().get(name).and_then(|v| v.to_str().ok());
    assert_eq!(
        hdr(header::CONTENT_SECURITY_POLICY),
        Some("sandbox; default-src 'none'")
    );
    assert_eq!(hdr(header::X_CONTENT_TYPE_OPTIONS), Some("nosniff"));
    assert_eq!(hdr(header::CACHE_CONTROL), Some("private, no-cache"));

    // Viewer cannot reach another project's reports.
    for path in [
        "/api/projects/other/reports".to_string(),
        format!("/api/projects/other/reports/{date}"),
        format!("/api/projects/other/reports/{date}/download"),
    ] {
        assert_eq!(
            server.get_status(&path, Some(&viewer)).await?,
            StatusCode::FORBIDDEN,
            "{path}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn per_project_settings_control_enable_time_and_channel() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    server.store.upsert_project(project("penny")).await?;
    server.store.upsert_project(project("muted")).await?;
    let (_, owner) = server.mint_token("zane", AgentRole::Admin).await?;
    let (now, hour) = tomorrow();

    // Defaults expose hub fallback hour & zone cleanly.
    let defaults = server
        .get_json("/api/projects/penny/report-settings", Some(&owner))
        .await?;
    assert_eq!(defaults["enabled"], true);
    assert!(defaults["time_utc"].is_null());
    assert_eq!(defaults["channel"], "general");
    assert_eq!(defaults["default_hour_local"], 7);

    // Validation rejects bad time/channel values.
    assert_eq!(
        server
            .patch_status(
                "/api/projects/penny/report-settings",
                Some(&owner),
                json!({ "time_utc": "25:00" })
            )
            .await?,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        server
            .patch_status(
                "/api/projects/penny/report-settings",
                Some(&owner),
                json!({ "channel": "thread:abc" })
            )
            .await?,
        StatusCode::BAD_REQUEST
    );

    // Disable `muted`, route `penny` to `#ops` at 08:30 UTC.
    server
        .patch_status(
            "/api/projects/muted/report-settings",
            Some(&owner),
            json!({ "enabled": false }),
        )
        .await?;
    let configured = server
        .patch_status(
            "/api/projects/penny/report-settings",
            Some(&owner),
            json!({ "time_utc": "08:30", "channel": "#Ops" }),
        )
        .await?;
    assert_eq!(configured, StatusCode::OK);
    let view = server
        .get_json("/api/projects/penny/report-settings", Some(&owner))
        .await?;
    assert_eq!(view["time_utc"], "08:30");
    assert_eq!(view["channel"], "ops");

    for slug in ["penny", "muted"] {
        create(
            &server,
            &owner,
            "/api/items",
            json!({ "project_slug": slug, "title": "Open PR", "kind": "pr", "status": "in_review" }),
        )
        .await?;
    }

    let store = server.store.as_ref();
    let zone = TimeZone::UTC;
    let published = publish_due_reports(store, now, &zone, hour, &mut BTreeSet::new()).await;
    assert_eq!(published, 1);
    assert_eq!(reports(&server, "muted").await?, Vec::<String>::new());

    let ops_msgs = server
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("penny".to_string()),
            channel: Some("ops".to_string()),
            ..ReadMessagesFilter::default()
        })
        .await?;
    assert_eq!(ops_msgs.len(), 1);
    assert!(ops_msgs[0].body.contains("1 waiting on review"));
    assert_eq!(announcements(&server, "penny").await?, []);

    // Clearing `time_utc: null` resets back to hub default while keeping channel.
    server
        .patch_status(
            "/api/projects/penny/report-settings",
            Some(&owner),
            json!({ "time_utc": null }),
        )
        .await?;
    let reset = server
        .get_json("/api/projects/penny/report-settings", Some(&owner))
        .await?;
    assert!(reset["time_utc"].is_null());
    assert_eq!(reset["channel"], "ops");
    Ok(())
}

#[tokio::test]
async fn report_includes_verification_failures_goal_budgets_and_retries_across_midnight()
-> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    server.store.upsert_project(project("penny")).await?;
    let (_, owner) = server.mint_token("zane", AgentRole::Admin).await?;
    let (now, hour) = tomorrow();

    let item_id =
        link_active_goal(&server, &owner, "penny", "Tune latency", "Cut latency", 4).await?;
    run_succeeded_turn(&server, "penny", &format!("item:{item_id}")).await?;

    // One failed suite, one flaky suite (failed and passed on same SHA).
    let (sha_fail, sha_flaky) = (
        "1111111111111111111111111111111111111111",
        "2222222222222222222222222222222222222222",
    );
    add_verification_run(
        &server,
        "penny",
        sha_fail,
        "rust",
        VerificationState::Failed,
    )
    .await?;
    add_verification_run(
        &server,
        "penny",
        sha_flaky,
        "e2e",
        VerificationState::Failed,
    )
    .await?;
    add_verification_run(
        &server,
        "penny",
        sha_flaky,
        "e2e",
        VerificationState::Passed,
    )
    .await?;

    // Seed an unannounced report from an earlier day (simulating failure just before midnight).
    let ops = UpdateReportSettings {
        channel: Some("ops".to_string()),
        ..UpdateReportSettings::default()
    };
    server.store.update_report_settings("penny", ops).await?;
    let prior = SaveDailyReport {
        project_slug: "penny".to_string(),
        report_date: "2026-12-01".to_string(),
        window_start: "2026-11-30T08:00:00.000Z".to_string(),
        window_end: "2026-12-01T08:00:00.000Z".to_string(),
        summary: "2 PRs merged".to_string(),
        markdown: "# Earlier report\n".to_string(),
        channel: "ops".to_string(),
        generated_by: "bridge".to_string(),
        regenerate: false,
    };
    assert_eq!(
        server.store.save_daily_report(prior).await?.0.message_seq,
        None
    );

    let store = server.store.as_ref();
    let published =
        publish_due_reports(store, now, &TimeZone::UTC, hour, &mut BTreeSet::new()).await;
    assert_eq!(published, 2);

    let ops_msgs = server
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("penny".to_string()),
            channel: Some("ops".to_string()),
            ..ReadMessagesFilter::default()
        })
        .await?;
    assert_eq!(ops_msgs.len(), 2);
    assert!(ops_msgs.iter().any(|m| m.body.contains("2 PRs merged")));
    let today_msg = ops_msgs
        .iter()
        .find(|m| m.body.contains("1 failed verify"))
        .context("today announcement")?;
    assert!(today_msg.body.contains("1 flaky verify") && today_msg.body.contains("1 agent turn"));
    let prior_after = server.store.get_daily_report("penny", "2026-12-01").await?;
    assert!(prior_after.context("prior report")?.message_seq.is_some());

    let texts = reports(&server, "penny").await?;
    let today_md = texts
        .iter()
        .find(|t| t.contains("# Daily report: PENNY"))
        .context("today report")?;
    for expected in [
        "## Failed verification (1)",
        "rust at `111111111111`: failed",
        "## Flaky verification (1)",
        "e2e at `222222222222`: failed",
        "## Goals (1)",
        "**Cut latency** (active): 1 turn / 4 daily budget",
    ] {
        assert!(today_md.contains(expected), "{expected}:\n{today_md}");
    }
    Ok(())
}
