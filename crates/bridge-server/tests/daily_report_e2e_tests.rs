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
use bridge_server::daily_report::{generate_report, publish_due_reports};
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
            include_private_activity: true,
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
    assert_eq!(defaults["worker_enabled"], true);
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
        includes_private_activity: false,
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

async fn seed_early_report_and_merge_pr(
    server: &TestServer,
    owner: &str,
    slug: &str,
    report_date: &str,
    early_end: Timestamp,
    pr_title: &str,
    pr_number: u64,
) -> Result<()> {
    let early_start = early_end.checked_sub(24.hours()).expect("early start");
    server.store.upsert_project(project(slug)).await?;
    let (saved, _) = server
        .store
        .save_daily_report(SaveDailyReport {
            project_slug: slug.to_string(),
            report_date: report_date.to_string(),
            window_start: bridge_core::format_timestamp(early_start),
            window_end: bridge_core::format_timestamp(early_end),
            summary: "early manual".to_string(),
            markdown: "# Early manual\n".to_string(),
            channel: "general".to_string(),
            generated_by: "zane".to_string(),
            includes_private_activity: true,
            regenerate: false,
        })
        .await?;
    server
        .store
        .set_daily_report_message(&saved.attachment_id, 1)
        .await?;
    let item = server
        .post_expect_json(
            "/api/items",
            Some(owner),
            json!({
                "project_slug": slug,
                "title": pr_title,
                "kind": "pr",
                "status": "in_review",
                "pr_number": pr_number
            }),
            StatusCode::CREATED,
        )
        .await?;
    let id = item["id"].as_str().context("item id")?;
    server
        .store
        .update_item(
            id,
            UpdateItem {
                status: Some(ItemStatus::Merged),
                from_github_sync: true,
                ..UpdateItem::default()
            },
        )
        .await?;
    Ok(())
}

#[tokio::test]
async fn early_manual_report_does_not_cancel_scheduled_report_or_drop_merges() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, owner) = server.mint_token("zane", AgentRole::Admin).await?;
    let zone = TimeZone::UTC;
    let merge_at = Timestamp::now();
    let early_end = merge_at.checked_sub(10.seconds()).expect("early end");
    let early_start = early_end.checked_sub(24.hours()).expect("early start");
    let scheduled = merge_at.checked_add(24.hours()).expect("tomorrow");
    let scheduled_hour = zone.to_offset(scheduled).to_datetime(scheduled).hour();
    let scheduled_date = zone
        .to_offset(scheduled)
        .to_datetime(scheduled)
        .date()
        .strftime("%Y-%m-%d")
        .to_string();

    seed_early_report_and_merge_pr(
        &server,
        &owner,
        "penny",
        &scheduled_date,
        early_end,
        "Merged after manual",
        101,
    )
    .await?;

    let store = server.store.as_ref();
    let mut settled = BTreeSet::new();
    let published =
        publish_due_reports(store, scheduled, &zone, scheduled_hour, &mut settled).await;
    assert_eq!(published, 1);

    let penny_row = server
        .store
        .get_daily_report("penny", &scheduled_date)
        .await?
        .context("penny scheduled report")?;
    assert_eq!(penny_row.revision, 2);
    assert_eq!(
        penny_row.window_start,
        bridge_core::format_timestamp(early_start)
    );
    assert_eq!(
        penny_row.filename,
        format!("daily-report-{scheduled_date}-r2.md")
    );
    let penny_md = String::from_utf8(
        server
            .store
            .get_attachment(&penny_row.attachment_id)
            .await?
            .data,
    )?;
    assert!(penny_md.contains("Merged after manual"), "{penny_md}");

    // Running again after the scheduled cutoff (even with a fresh `settled` set) must not republish.
    assert_eq!(
        publish_due_reports(
            store,
            scheduled,
            &zone,
            scheduled_hour,
            &mut BTreeSet::new()
        )
        .await,
        0
    );
    Ok(())
}

#[tokio::test]
async fn scheduled_window_pulls_back_to_previous_early_window_end() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, owner) = server.mint_token("zane", AgentRole::Admin).await?;
    let zone = TimeZone::UTC;
    let merge_at = Timestamp::now();
    let early_end = merge_at.checked_sub(10.seconds()).expect("early end");
    let prev_date = zone
        .to_offset(merge_at)
        .to_datetime(merge_at)
        .date()
        .strftime("%Y-%m-%d")
        .to_string();
    let gap_target = merge_at
        .checked_add(25.hours())
        .expect("tomorrow plus one hour");
    let gap_target_hour = zone.to_offset(gap_target).to_datetime(gap_target).hour();

    seed_early_report_and_merge_pr(
        &server,
        &owner,
        "gap",
        &prev_date,
        early_end,
        "Merged during gap",
        102,
    )
    .await?;

    let gap_published = publish_due_reports(
        server.store.as_ref(),
        gap_target,
        &zone,
        gap_target_hour,
        &mut BTreeSet::new(),
    )
    .await;
    assert_eq!(gap_published, 1);
    let gap_row = server
        .store
        .list_daily_reports("gap", 1)
        .await?
        .into_iter()
        .next()
        .context("gap report")?;
    let gap_md = String::from_utf8(
        server
            .store
            .get_attachment(&gap_row.attachment_id)
            .await?
            .data,
    )?;
    assert!(gap_md.contains("Merged during gap"), "{gap_md}");
    Ok(())
}

#[tokio::test]
async fn moving_schedule_later_does_not_republish_yesterday() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    server.store.upsert_project(project("penny")).await?;
    let (_, owner) = server.mint_token("zane", AgentRole::Admin).await?;
    let card = json!({
        "project_slug": "penny",
        "channel": "general",
        "title": "Approve release",
        "action_kind": "deploy",
        "target": "prod"
    });
    server
        .post_expect_json("/api/approvals", Some(&owner), card, StatusCode::OK)
        .await?;

    let zone = TimeZone::UTC;
    let store = server.store.as_ref();
    let mut settled = BTreeSet::new();
    let jan10_noon: Timestamp = "2027-01-10T12:00:00Z".parse()?;
    let jan11_noon: Timestamp = "2027-01-11T12:00:00Z".parse()?;
    assert_eq!(
        publish_due_reports(store, jan10_noon, &zone, 7, &mut settled).await,
        1
    );
    assert_eq!(
        publish_due_reports(store, jan11_noon, &zone, 7, &mut settled).await,
        1
    );

    // Move the schedule from 07:00 to 20:00 UTC at noon on Jan 11: the latest due window ends
    // Jan 10 20:00, which Jan 11's 07:00 report already covers through Jan 11 07:00.
    server
        .store
        .update_report_settings(
            "penny",
            UpdateReportSettings {
                time_utc: Some(Some("20:00".to_string())),
                ..UpdateReportSettings::default()
            },
        )
        .await?;
    assert_eq!(
        publish_due_reports(store, jan11_noon, &zone, 7, &mut settled).await,
        0
    );
    assert_eq!(
        server
            .store
            .get_daily_report("penny", "2027-01-10")
            .await?
            .context("jan 10")?
            .revision,
        1
    );
    assert_eq!(
        server
            .store
            .get_daily_report("penny", "2027-01-11")
            .await?
            .context("jan 11")?
            .revision,
        1
    );
    Ok(())
}

#[tokio::test]
async fn viewer_added_later_cannot_read_earlier_private_reports() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    server.store.upsert_project(project("penny")).await?;
    let (_, owner) = server.mint_token("zane", AgentRole::Admin).await?;

    // Before any Viewer exists, generate a report containing Agents and Goals sections.
    link_active_goal(&server, &owner, "penny", "Fix flaky", "Cut flakes", 4).await?;
    failed_turn(&server, "penny").await?;
    let created = server
        .post_expect_json(
            "/api/projects/penny/reports",
            Some(&owner),
            json!({}),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(created["includes_private_activity"], true);
    let today = created["report_date"].as_str().context("date")?.to_string();

    // Also seed a Viewer-safe historical report so we verify list filtering keeps safe entries.
    server
        .store
        .save_daily_report(SaveDailyReport {
            project_slug: "penny".to_string(),
            report_date: "2026-12-01".to_string(),
            window_start: "2026-11-30T07:00:00.000Z".to_string(),
            window_end: "2026-12-01T07:00:00.000Z".to_string(),
            summary: "1 PR merged".to_string(),
            markdown: "# Safe report\n".to_string(),
            channel: "general".to_string(),
            generated_by: "bridge".to_string(),
            includes_private_activity: false,
            regenerate: false,
        })
        .await?;

    // Add a Viewer AFTER the private report was written.
    let viewer = mint_member_token(&server, "penny", "sam", MemberRole::Viewer).await?;

    let viewer_list = server
        .get_json("/api/projects/penny/reports", Some(&viewer))
        .await?;
    let dates: Vec<&str> = viewer_list["reports"]
        .as_array()
        .context("reports array")?
        .iter()
        .filter_map(|r| r["report_date"].as_str())
        .collect();
    assert_eq!(dates, vec!["2026-12-01"]);

    assert_eq!(
        server
            .get_status(
                &format!("/api/projects/penny/reports/{today}"),
                Some(&viewer)
            )
            .await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        server
            .get_status(
                &format!("/api/projects/penny/reports/{today}/download"),
                Some(&viewer)
            )
            .await?,
        StatusCode::FORBIDDEN
    );

    // Owner still reads the private report intact.
    let owner_read = server
        .get_json(
            &format!("/api/projects/penny/reports/{today}"),
            Some(&owner),
        )
        .await?;
    let owner_md = owner_read["markdown"].as_str().context("owner markdown")?;
    assert!(
        owner_md.contains("## Agents") && owner_md.contains("## Goals"),
        "{owner_md}"
    );

    // Regenerating after the Viewer joined produces a Viewer-safe report the Viewer can read.
    let regen = server
        .post_expect_json(
            "/api/projects/penny/reports",
            Some(&owner),
            json!({ "regenerate": true }),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(regen["includes_private_activity"], false);
    let viewer_read = server
        .get_json(
            &format!("/api/projects/penny/reports/{today}"),
            Some(&viewer),
        )
        .await?;
    let viewer_md = viewer_read["markdown"]
        .as_str()
        .context("viewer markdown")?;
    for hidden in [
        "## Agents",
        "## Goals",
        "opus-mac",
        "Cut flakes",
        "agent turn",
    ] {
        assert!(!viewer_md.contains(hidden), "{hidden}:\n{viewer_md}");
    }
    Ok(())
}

#[tokio::test]
async fn deleting_report_attachment_does_not_republish_day_after_restart() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    server.store.upsert_project(project("penny")).await?;
    let (_, owner) = server.mint_token("zane", AgentRole::Admin).await?;
    let (now, hour) = tomorrow();
    let zone = TimeZone::UTC;

    create(
        &server,
        &owner,
        "/api/items",
        json!({ "project_slug": "penny", "title": "Ship fix", "kind": "pr", "status": "in_review" }),
    )
    .await?;

    let store = server.store.as_ref();
    assert_eq!(
        publish_due_reports(store, now, &zone, hour, &mut BTreeSet::new()).await,
        1
    );
    let date = zone
        .to_offset(now)
        .to_datetime(now)
        .date()
        .strftime("%Y-%m-%d")
        .to_string();
    let report = server
        .store
        .get_daily_report("penny", &date)
        .await?
        .context("saved report")?;
    assert_eq!(
        server
            .delete_status(
                &format!("/api/attachments/{}", report.attachment_id),
                Some(&owner)
            )
            .await?,
        StatusCode::NO_CONTENT
    );

    // After restart (`settled` empty), the day must stay settled and not republish.
    assert_eq!(
        publish_due_reports(store, now, &zone, hour, &mut BTreeSet::new()).await,
        0
    );
    assert_eq!(announcements(&server, "penny").await?.len(), 1);
    assert_eq!(reports(&server, "penny").await?, Vec::<String>::new());
    Ok(())
}

#[tokio::test]
async fn report_settings_reports_worker_disabled_and_manual_generate_handles_deleted_attachment()
-> Result<()> {
    let server = TestServer::spawn_with(AuthConfig::default(), vec![], |state| {
        state.with_daily_report_enabled(false)
    })
    .await?;
    server.store.upsert_project(project("penny")).await?;
    let (_, owner) = server.mint_token("zane", AgentRole::Admin).await?;

    let view = server
        .get_json("/api/projects/penny/report-settings", Some(&owner))
        .await?;
    assert_eq!(view["enabled"], true);
    assert_eq!(view["worker_enabled"], false);

    // Verify `generate_report` still increments revisions after the previous attachment is gone.
    let project = server
        .store
        .get_project("penny")
        .await?
        .context("project")?;
    let (first, created) = generate_report(
        server.store.as_ref(),
        &project,
        Timestamp::now(),
        "zane",
        false,
    )
    .await?;
    assert!(created);
    assert_eq!(first.revision, 1);
    server.store.delete_attachment(&first.attachment_id).await?;
    let (second, created) = generate_report(
        server.store.as_ref(),
        &project,
        Timestamp::now(),
        "zane",
        true,
    )
    .await?;
    assert!(created);
    assert_eq!(second.revision, 2);
    Ok(())
}

#[tokio::test]
async fn verification_failure_is_attributed_by_finished_at() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    server.store.upsert_project(project("penny")).await?;
    server
        .store
        .update_report_settings(
            "penny",
            UpdateReportSettings {
                time_utc: Some(Some("00:00".to_string())),
                ..UpdateReportSettings::default()
            },
        )
        .await?;
    let run = server
        .store
        .create_verification_run(CreateVerificationRun {
            project_slug: "penny".to_string(),
            sha: "3333333333333333333333333333333333333333".to_string(),
            suite: "rust".to_string(),
            command: vec!["cargo".to_string(), "test".to_string()],
            required: true,
            requested_by: "zane".to_string(),
        })
        .await?;
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let cutoff = Timestamp::now();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    server
        .store
        .update_verification_run(
            &run.id,
            UpdateVerificationRun {
                state: VerificationState::Failed,
                exit_code: Some(1),
                duration_ms: Some(40),
                log_tail: Some("boom".to_string()),
            },
        )
        .await?;

    // Place the window start strictly between `created_at` and `finished_at`.
    let zone = TimeZone::UTC;
    let created_ts = bridge_core::parse_timestamp(&run.created_at)?;
    assert!(created_ts < cutoff);
    let prev_date = zone
        .to_offset(cutoff)
        .to_datetime(cutoff)
        .date()
        .yesterday()?
        .strftime("%Y-%m-%d")
        .to_string();
    server
        .store
        .save_daily_report(SaveDailyReport {
            project_slug: "penny".to_string(),
            report_date: prev_date,
            window_start: bridge_core::format_timestamp(cutoff.checked_sub(24.hours()).unwrap()),
            window_end: bridge_core::format_timestamp(cutoff),
            summary: "prior".to_string(),
            markdown: "# Prior\n".to_string(),
            channel: "general".to_string(),
            generated_by: "bridge".to_string(),
            includes_private_activity: false,
            regenerate: false,
        })
        .await?;
    let project = server
        .store
        .get_project("penny")
        .await?
        .context("project")?;
    // Advance `report_at` by 1s so `finished_at` cannot tie with the exclusive window end.
    let report_at = Timestamp::now().checked_add(1.second()).expect("report at");
    let (report, created) =
        generate_report(server.store.as_ref(), &project, report_at, "zane", false).await?;
    assert!(created);
    let md = String::from_utf8(
        server
            .store
            .get_attachment(&report.attachment_id)
            .await?
            .data,
    )?;
    assert!(md.contains("rust at `333333333333`: failed"), "{md}");
    Ok(())
}

struct PrivacyFixture {
    owner: String,
    viewer: String,
    contributor: String,
    r1_id: String,
    r2_id: String,
    safe_hist_id: String,
    archived_priv_id: String,
    other_priv_id: String,
    notes_id: String,
}

async fn seed_privacy_fixture(server: &TestServer) -> Result<PrivacyFixture> {
    server.store.upsert_project(project("penny")).await?;
    server.store.upsert_project(project("other")).await?;
    let (_, owner) = server.mint_token("zane", AgentRole::Admin).await?;

    // Before any Viewer exists, generate r1 containing Agents and Goals sections.
    link_active_goal(server, &owner, "penny", "Fix flaky", "Cut flakes", 4).await?;
    failed_turn(server, "penny").await?;
    let r1 = server
        .post_expect_json(
            "/api/projects/penny/reports",
            Some(&owner),
            json!({}),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(r1["includes_private_activity"], true);
    let r1_id = r1["attachment_id"].as_str().context("r1 id")?.to_string();

    let safe_hist = seed_report(server, "penny", "2026-12-01", "# Safe report\n", false).await?;
    let archived_priv =
        seed_report(server, "penny", "2026-11-20", "# Archived private\n", true).await?;
    server
        .store
        .set_attachment_archived(&archived_priv, true)
        .await?;
    let other_priv = seed_report(server, "other", "2026-12-02", "# Other private\n", true).await?;
    let notes = server
        .store
        .create_attachment(bridge_core::CreateAttachment {
            project_slug: "penny".to_string(),
            uploader_id: "opus-mac".to_string(),
            filename: "daily-report-notes.md".to_string(),
            content_type: "text/markdown".to_string(),
            data: b"# Shared notes\n".to_vec(),
        })
        .await?;

    // Add a Viewer (`sam`) on penny, and `kim` as Contributor on penny & Viewer on other.
    let viewer = mint_member_token(server, "penny", "sam", MemberRole::Viewer).await?;
    let kim = server.store.create_member("kim").await?;
    server
        .store
        .set_project_membership(&kim.id, "penny", MemberRole::Contributor)
        .await?;
    server
        .store
        .set_project_membership(&kim.id, "other", MemberRole::Viewer)
        .await?;
    let contributor = server
        .store
        .create_member_token(
            &kim.id,
            CreateToken {
                name: "kim".to_string(),
                agent_id: "kim".to_string(),
                role: AgentRole::Agent,
                model: None,
            },
        )
        .await?
        .plaintext;

    // Regenerate after `sam` joined: r2 is Viewer-safe, while superseded r1 stays private.
    let r2 = server
        .post_expect_json(
            "/api/projects/penny/reports",
            Some(&owner),
            json!({ "regenerate": true }),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(r2["includes_private_activity"], false);
    let r2_id = r2["attachment_id"].as_str().context("r2 id")?.to_string();

    Ok(PrivacyFixture {
        owner,
        viewer,
        contributor,
        r1_id,
        r2_id,
        safe_hist_id: safe_hist,
        archived_priv_id: archived_priv,
        other_priv_id: other_priv,
        notes_id: notes.id,
    })
}

async fn seed_report(
    server: &TestServer,
    slug: &str,
    date: &str,
    markdown: &str,
    includes_private_activity: bool,
) -> Result<String> {
    let (saved, _) = server
        .store
        .save_daily_report(SaveDailyReport {
            project_slug: slug.to_string(),
            report_date: date.to_string(),
            window_start: format!("{date}T00:00:00.000Z"),
            window_end: format!("{date}T07:00:00.000Z"),
            summary: "seeded".to_string(),
            markdown: markdown.to_string(),
            channel: "general".to_string(),
            generated_by: "bridge".to_string(),
            includes_private_activity,
            regenerate: false,
        })
        .await?;
    Ok(saved.attachment_id)
}

async fn assert_mcp_read_forbidden(
    server: &TestServer,
    token: &str,
    session_id: &str,
    req_id: i64,
    args: Value,
) -> Result<()> {
    let resp = server
        .mcp_raw(
            Some(token),
            Some(session_id),
            json!({
                "jsonrpc": "2.0", "id": req_id, "method": "tools/call",
                "params": { "name": "bridge_attachment_read", "arguments": args }
            }),
        )
        .await?;
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await?;
    assert_eq!(body["result"]["isError"], true, "{body}");
    let msg = body["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    assert!(msg.contains("forbidden"), "{body}");
    Ok(())
}

async fn assert_mcp_viewer_privacy(server: &TestServer, fx: &PrivacyFixture) -> Result<()> {
    let viewer_sid = server.mcp_initialize(&fx.viewer).await?;
    let viewer_mcp_files = server
        .mcp_tool_call(
            &fx.viewer,
            &viewer_sid,
            1,
            "bridge_file_list",
            json!({ "project_slug": "penny" }),
        )
        .await?;
    let mcp_ids: Vec<&str> = viewer_mcp_files["files"]
        .as_array()
        .context("mcp files")?
        .iter()
        .filter_map(|f| f["id"].as_str())
        .collect();
    assert!(!mcp_ids.contains(&fx.r1_id.as_str()), "{mcp_ids:?}");
    assert!(mcp_ids.contains(&fx.r2_id.as_str()), "{mcp_ids:?}");
    assert_eq!(viewer_mcp_files["archived_total"], 0);

    for (req_id, args) in [
        (2, json!({ "attachment_id": fx.r1_id })),
        (
            3,
            json!({ "attachment_id": format!("/api/attachments/{}", fx.r1_id), "stage_to_workspace": true }),
        ),
    ] {
        assert_mcp_read_forbidden(server, &fx.viewer, &viewer_sid, req_id, args).await?;
    }
    let viewer_r2 = server
        .mcp_tool_call(
            &fx.viewer,
            &viewer_sid,
            4,
            "bridge_attachment_read",
            json!({ "attachment_id": fx.r2_id }),
        )
        .await?;
    assert!(
        !viewer_r2["content"]
            .as_str()
            .unwrap_or_default()
            .contains("## Agents")
    );

    let kim_sid = server.mcp_initialize(&fx.contributor).await?;
    let kim_r1 = server
        .mcp_tool_call(
            &fx.contributor,
            &kim_sid,
            1,
            "bridge_attachment_read",
            json!({ "attachment_id": fx.r1_id }),
        )
        .await?;
    assert!(
        kim_r1["content"]
            .as_str()
            .unwrap_or_default()
            .contains("## Agents")
    );
    assert_mcp_read_forbidden(
        server,
        &fx.contributor,
        &kim_sid,
        2,
        json!({ "attachment_id": fx.other_priv_id }),
    )
    .await
}

#[tokio::test]
async fn viewer_cannot_read_private_or_superseded_reports_in_files_attachments_or_mcp() -> Result<()>
{
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let fx = seed_privacy_fixture(&server).await?;

    // REST Files: Viewer sees only r2, safe_hist, and notes (not superseded r1 or archived private).
    let viewer_files = server
        .get_json("/api/projects/penny/files", Some(&fx.viewer))
        .await?;
    let mut viewer_ids: Vec<&str> = viewer_files["files"]
        .as_array()
        .context("files array")?
        .iter()
        .filter_map(|f| f["id"].as_str())
        .collect();
    viewer_ids.sort_unstable();
    let mut expected = vec![
        fx.notes_id.as_str(),
        fx.r2_id.as_str(),
        fx.safe_hist_id.as_str(),
    ];
    expected.sort_unstable();
    assert_eq!(viewer_ids, expected);
    assert_eq!(viewer_files["total"], 3);
    assert_eq!(viewer_files["counts"]["document"], 3);
    assert_eq!(viewer_files["archived_total"], 0);

    for path in [
        "/api/projects/penny/files?channel=general",
        "/api/projects/penny/files?q=daily-report",
        "/api/projects/penny/files?archived=true",
    ] {
        let body = server.get_json(path, Some(&fx.viewer)).await?;
        let ids: Vec<&str> = body["files"]
            .as_array()
            .context("files array")?
            .iter()
            .filter_map(|f| f["id"].as_str())
            .collect();
        assert!(!ids.contains(&fx.r1_id.as_str()), "{path}: {ids:?}");
        assert!(
            !ids.contains(&fx.archived_priv_id.as_str()),
            "{path}: {ids:?}"
        );
        assert_eq!(body["archived_total"], 0, "{path}: {body}");
    }

    for denied in [fx.r1_id.as_str(), fx.archived_priv_id.as_str()] {
        assert_eq!(
            server
                .get_status(&format!("/api/attachments/{denied}"), Some(&fx.viewer))
                .await?,
            StatusCode::FORBIDDEN
        );
    }
    let r2_body = server
        .get(&format!("/api/attachments/{}", fx.r2_id), Some(&fx.viewer))
        .await?;
    assert_eq!(r2_body.status(), StatusCode::OK);
    let r2_text = r2_body.text().await?;
    assert!(
        !r2_text.contains("## Agents") && !r2_text.contains("## Goals"),
        "{r2_text}"
    );
    assert_eq!(
        server
            .get_status(
                &format!("/api/attachments/{}", fx.notes_id),
                Some(&fx.viewer)
            )
            .await?,
        StatusCode::OK
    );

    for allowed in [&fx.owner, &fx.contributor] {
        let listed = server
            .get_json("/api/projects/penny/files", Some(allowed))
            .await?;
        let ids: Vec<&str> = listed["files"]
            .as_array()
            .context("files array")?
            .iter()
            .filter_map(|f| f["id"].as_str())
            .collect();
        assert!(ids.contains(&fx.r1_id.as_str()), "{ids:?}");
        assert_eq!(listed["archived_total"], 1);
        let r1_resp = server
            .get(&format!("/api/attachments/{}", fx.r1_id), Some(allowed))
            .await?;
        assert_eq!(r1_resp.status(), StatusCode::OK);
        let r1_text = r1_resp.text().await?;
        assert!(
            r1_text.contains("## Agents") && r1_text.contains("## Goals"),
            "{r1_text}"
        );
    }
    assert_eq!(
        server
            .get_status(
                &format!("/api/attachments/{}", fx.other_priv_id),
                Some(&fx.contributor)
            )
            .await?,
        StatusCode::FORBIDDEN
    );

    assert_mcp_viewer_privacy(&server, &fx).await
}

#[tokio::test]
async fn on_demand_report_includes_activity_recorded_in_the_same_millisecond_without_double_counting()
-> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let proj = server.store.upsert_project(project("penny")).await?;
    server.mint_token("zane", AgentRole::Admin).await?;

    add_verification_run(
        &server,
        "penny",
        "cccccccccccccccccccccccccccccccccccccccc",
        "rust",
        VerificationState::Failed,
    )
    .await?;
    let runs = server
        .store
        .list_verification_runs(bridge_core::VerificationFilter {
            project_slug: Some("penny".to_string()),
            sha: None,
            suite: None,
            limit: Some(5),
        })
        .await?;
    let exact_ts = bridge_core::parse_timestamp(
        runs[0]
            .finished_at
            .as_deref()
            .context("verification finished_at")?,
    )?;

    // Generating on-demand at the exact same millisecond as `finished_at` must include the run.
    let (report, created) =
        generate_report(server.store.as_ref(), &proj, exact_ts, "zane", false).await?;
    assert!(created);
    let md = String::from_utf8(
        server
            .store
            .get_attachment(&report.attachment_id)
            .await?
            .data,
    )?;
    assert!(md.contains("## Failed verification (1)"), "{md}");
    assert!(md.contains("rust at `cccccccccccc`: failed"), "{md}");

    // A later report chained from `report.window_end` must not double-count the same run.
    let tomorrow_ts = exact_ts.checked_add(24.hours()).expect("next day");
    let (next_report, created_next) =
        generate_report(server.store.as_ref(), &proj, tomorrow_ts, "zane", false).await?;
    assert!(created_next);
    let next_md = String::from_utf8(
        server
            .store
            .get_attachment(&next_report.attachment_id)
            .await?
            .data,
    )?;
    assert!(
        !next_md.contains("## Failed verification"),
        "next report must not double-count prior boundary event:\n{next_md}"
    );

    // Midnight-rollover boundary: an on-demand report at 23:59:59.999Z advances `window_end` to
    // 00:00:00.000Z of the next day; generating the next day's report right at 00:00:00.000Z
    // must chain cleanly from `prev.window_end` rather than falling back 24h.
    let rollover_proj = server.store.upsert_project(project("midnight")).await?;
    server
        .store
        .update_report_settings(
            "midnight",
            UpdateReportSettings {
                time_utc: Some(Some("07:00".to_string())),
                ..UpdateReportSettings::default()
            },
        )
        .await?;
    let before_midnight: Timestamp = "2027-02-10T23:59:59.999Z".parse()?;
    let at_midnight: Timestamp = "2027-02-11T00:00:00.000Z".parse()?;
    let (late_report, _) = generate_report(
        server.store.as_ref(),
        &rollover_proj,
        before_midnight,
        "zane",
        false,
    )
    .await?;
    assert_eq!(late_report.window_end, "2027-02-11T00:00:00.000Z");
    let (midnight_report, _) = generate_report(
        server.store.as_ref(),
        &rollover_proj,
        at_midnight,
        "zane",
        false,
    )
    .await?;
    assert_eq!(midnight_report.window_start, "2027-02-11T00:00:00.000Z");
    assert_eq!(midnight_report.window_end, "2027-02-11T00:00:00.001Z");
    Ok(())
}
