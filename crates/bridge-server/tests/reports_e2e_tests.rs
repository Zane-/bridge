//! End-to-end tests for daily reports: generating, scheduling, reading, downloading and who may.

#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::assert_is_empty,
    clippy::too_many_lines
)]

mod common;

use std::sync::Arc;

use anyhow::Result;
use bridge_connectors::GitHubBridge;
use bridge_core::{
    AgentRole, CreateToken, MemberRole, ReadMessagesFilter, now_utc, parse_timestamp, utc_date_key,
};
use bridge_server::reports::run_due_reports;
use bridge_server::{AppState, AuthConfig, BridgeRuntimeStatus, GitHubBridgeHooks};
use reqwest::StatusCode;
use serde_json::{Value, json};

use crate::common::TestServer;

const REPORTS: &str = "/api/projects/penny/reports";

/// State over the server's store, for driving the schedule at a chosen time.
fn worker_state(server: &TestServer) -> AppState {
    let store = Arc::clone(&server.store);
    let bridges = BridgeRuntimeStatus::default();
    let hooks = Arc::new(GitHubBridgeHooks::new(
        Arc::clone(&store),
        Arc::new(GitHubBridge::with_system_gh(Arc::clone(&store))),
        None,
        bridges.clone(),
    ));
    AppState::new(
        store,
        hooks,
        AuthConfig::fail_closed(),
        bridges,
        "http://test",
    )
}

async fn summaries(server: &TestServer, channel: &str) -> Result<Vec<bridge_core::Message>> {
    Ok(server
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("penny".to_string()),
            channel: Some(channel.to_string()),
            ..ReadMessagesFilter::default()
        })
        .await?)
}

#[tokio::test]
async fn generate_now_is_idempotent_and_readable() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::fail_closed(), vec![]).await?;
    let (_, zane) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, neon) = server.mint_token("neon-mac", AgentRole::Agent).await?;
    server.seed_penny_project(&zane).await?;
    server
        .post_expect_json(
            "/api/items",
            Some(&neon),
            json!({
                "project_slug": "penny", "kind": "task", "status": "in_review",
                "title": "Ping @neon-mac ![x](https://example.com/p.png)",
            }),
            StatusCode::CREATED,
        )
        .await?;
    server
        .post_expect_json(
            "/api/approvals",
            Some(&neon),
            json!({
                "project_slug": "penny", "title": "Ship it?", "action_kind": "deploy",
                "target": "hub",
            }),
            StatusCode::OK,
        )
        .await?;

    assert_eq!(
        server.post_status(REPORTS, Some(&neon), json!({})).await?,
        StatusCode::FORBIDDEN,
        "only an admin generates"
    );
    let first = server
        .post_expect_json(REPORTS, Some(&zane), json!({}), StatusCode::CREATED)
        .await?;
    let date = first["report_date"].as_str().unwrap().to_string();
    let again = server
        .post_expect_json(REPORTS, Some(&zane), json!({}), StatusCode::OK)
        .await?;
    assert_eq!(again, first);

    let posted = summaries(&server, "general").await?;
    let report_posts: Vec<_> = posted.iter().filter(|m| m.author_id == "bridge").collect();
    assert_eq!(report_posts.len(), 1);
    assert_eq!(report_posts[0].seq, first["message_seq"].as_i64().unwrap());
    assert!(report_posts[0].mentions.is_empty());
    assert!(report_posts[0].body.contains("1 in review"));
    assert!(report_posts[0].body.contains("1 waiting on you"));
    assert!(
        !report_posts[0].body.contains('@'),
        "titles stay out of chat"
    );

    let read = server
        .get_json(&format!("{REPORTS}/{date}"), Some(&neon))
        .await?;
    let markdown = read["markdown"].as_str().unwrap();
    assert!(markdown.contains("## In review (1)"));
    assert!(markdown.contains("Ship it?"));
    assert!(!markdown.contains("![x]"), "titles can't embed images");

    let download = server
        .get(&format!("{REPORTS}/{date}/download"), Some(&neon))
        .await?;
    assert_eq!(download.status(), StatusCode::OK);
    assert_eq!(
        download.headers()["content-disposition"],
        format!("attachment; filename=\"daily-report-{date}.md\"")
    );
    assert_eq!(download.text().await?, markdown);

    let files = server
        .get_json("/api/projects/penny/files?q=daily-report", Some(&neon))
        .await?;
    assert_eq!(files["total"], 1);

    let second = server
        .post_expect_json(
            REPORTS,
            Some(&zane),
            json!({ "regenerate": true }),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(second["revision"], 2);
    assert_eq!(second["window_start"], first["window_start"]);
    assert_ne!(second["message_seq"], first["message_seq"]);
    let listed = server.get_json(REPORTS, Some(&neon)).await?;
    assert_eq!(listed["reports"], json!([second]));

    assert_eq!(
        server
            .get_status(&format!("{REPORTS}/1999-01-01"), Some(&zane))
            .await?,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        server
            .get_status("/api/projects/nope/reports", Some(&zane))
            .await?,
        StatusCode::NOT_FOUND
    );
    Ok(())
}

#[tokio::test]
async fn the_schedule_runs_once_a_day_at_the_configured_time() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::fail_closed(), vec![]).await?;
    let (_, zane) = server.mint_token("zane", AgentRole::Admin).await?;
    server.seed_penny_project(&zane).await?;
    let settings = "/api/projects/penny/report-settings";
    let patched = server
        .patch_json(
            settings,
            Some(&zane),
            json!({ "time_utc": "12:00", "channel": "ops" }),
        )
        .await?;
    assert_eq!(patched.status(), StatusCode::OK);

    let state = worker_state(&server);
    let today = utc_date_key(now_utc());
    let at = |time: &str| parse_timestamp(&format!("{today}T{time}:00.000Z")).unwrap();
    let reports = async || server.store.list_daily_reports("penny", 10).await;

    run_due_reports(&state, at("11:59")).await;
    assert!(reports().await?.is_empty());
    run_due_reports(&state, at("12:00")).await;
    run_due_reports(&state, at("12:01")).await;
    assert_eq!(reports().await?.len(), 1);
    assert_eq!(summaries(&server, "ops").await?.len(), 1);

    let off = server
        .patch_json(settings, Some(&zane), json!({ "enabled": false }))
        .await?;
    assert_eq!(off.status(), StatusCode::OK);
    let tomorrow = at("12:00") + jiff::SignedDuration::from_hours(24);
    run_due_reports(&state, tomorrow).await;
    assert_eq!(reports().await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn members_read_their_projects_reports_and_nothing_else() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::fail_closed(), vec![]).await?;
    let (_, zane) = server.mint_token("zane", AgentRole::Admin).await?;
    server.seed_penny_project(&zane).await?;
    let report: Value = server
        .post_expect_json(REPORTS, Some(&zane), json!({}), StatusCode::CREATED)
        .await?;
    let date = report["report_date"].as_str().unwrap();
    let attachment = report["attachment_id"].as_str().unwrap();

    let viewer = server.store.create_member("Vee").await?;
    let outsider = server.store.create_member("Ozz").await?;
    server
        .store
        .set_project_membership(&viewer.id, "penny", MemberRole::Viewer)
        .await?;
    let mut tokens = Vec::new();
    for (member, agent) in [(&viewer, "vee"), (&outsider, "ozz")] {
        let created = server
            .store
            .create_member_token(
                &member.id,
                CreateToken {
                    name: agent.to_string(),
                    agent_id: agent.to_string(),
                    role: AgentRole::Agent,
                    model: None,
                },
            )
            .await?;
        tokens.push(created.plaintext);
    }
    let paths = [
        REPORTS.to_string(),
        format!("{REPORTS}/{date}"),
        format!("{REPORTS}/{date}/download"),
        format!("/api/attachments/{attachment}"),
    ];
    for path in &paths {
        assert_eq!(
            server.get_status(path, Some(&tokens[0])).await?,
            StatusCode::OK,
            "{path}"
        );
        assert_eq!(
            server.get_status(path, Some(&tokens[1])).await?,
            StatusCode::FORBIDDEN,
            "{path}"
        );
    }
    assert_eq!(
        server
            .post_status(REPORTS, Some(&tokens[0]), json!({}))
            .await?,
        StatusCode::FORBIDDEN
    );
    Ok(())
}
