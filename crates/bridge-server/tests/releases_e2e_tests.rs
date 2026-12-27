//! End-to-end HTTP tests for the "What's New" release manifest and per-person seen markers.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use anyhow::Result;
use bridge_core::AgentRole;
use bridge_server::AuthConfig;
use reqwest::StatusCode;
use serde_json::{Value, json};

use crate::common::TestServer;

#[tokio::test]
async fn releases_endpoint_tracks_seen_per_person_across_devices_and_rejects_unknown_versions()
-> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, zane_web_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, zane_ios_tok) = server.mint_token("Zane", AgentRole::Admin).await?;
    let (_, opus_tok) = server.mint_token("opus-mac", AgentRole::Agent).await?;

    // Unauthenticated call is rejected.
    let unauth = server
        .client
        .get(server.url("/api/releases"))
        .send()
        .await?;
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // Initial state for zane: latest_version present, nothing seen yet.
    let initial: Value = server
        .client
        .get(server.url("/api/releases"))
        .bearer_auth(&zane_web_tok)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let latest = initial["latest_version"].as_str().unwrap().to_string();
    assert_eq!(latest, "0.6.0");
    assert!(initial["last_seen_version"].is_null());
    assert_eq!(initial["seen_versions"], json!([]));
    assert!(initial["releases"].as_array().unwrap().len() >= 3);

    // Unknown version returns 404.
    let bad = server
        .client
        .post(server.url("/api/releases/99.99.99/seen"))
        .bearer_auth(&zane_web_tok)
        .json(&json!({}))
        .send()
        .await?;
    assert_eq!(bad.status(), StatusCode::NOT_FOUND);

    // Operator marks latest version (0.6.0) seen on Web.
    let marked: Value = server
        .post_expect_json(
            &format!("/api/releases/{latest}/seen"),
            Some(&zane_web_tok),
            json!({}),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(marked["seen"]["agent_id"], "zane");
    assert_eq!(marked["seen"]["version"], latest);
    assert_eq!(marked["last_seen_version"], latest);
    assert_eq!(marked["seen_versions"], json!([latest]));

    // Zane's second device (iOS token with different casing) immediately sees it marked seen.
    let zane_ios: Value = server
        .client
        .get(server.url("/api/releases"))
        .bearer_auth(&zane_ios_tok)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(zane_ios["last_seen_version"], latest);
    assert_eq!(zane_ios["seen_versions"], json!([latest]));

    // Another user (opus-mac) has independent seen state.
    let opus_view: Value = server
        .client
        .get(server.url("/api/releases"))
        .bearer_auth(&opus_tok)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert!(opus_view["last_seen_version"].is_null());
    assert_eq!(opus_view["seen_versions"], json!([]));
    assert_eq!(opus_view["pending_approvals_total"], 0);

    Ok(())
}

#[tokio::test]
async fn releases_and_bootstrap_report_cross_project_pending_approvals() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, zane_web_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus_tok) = server.mint_token("opus-mac", AgentRole::Agent).await?;

    // A pending approval in another project (`bridge`) is reflected in both `/api/releases` and
    // `/api/bootstrap?project=penny` so the approval-first guard never opens the slideshow over it.
    server
        .post_expect_json(
            "/api/projects",
            Some(&zane_web_tok),
            json!({ "slug": "penny", "name": "Penny" }),
            StatusCode::OK,
        )
        .await?;
    server
        .post_expect_json(
            "/api/projects",
            Some(&zane_web_tok),
            json!({ "slug": "bridge", "name": "Bridge" }),
            StatusCode::OK,
        )
        .await?;
    server
        .post_expect_json(
            "/api/approvals",
            Some(&opus_tok),
            json!({
                "project_slug": "bridge",
                "channel": "general",
                "action_kind": "live_probe",
                "title": "Run live security check",
                "target": "bridge:dispatch",
                "details": "Cross-project approval test"
            }),
            StatusCode::OK,
        )
        .await?;

    let releases_with_pending: Value = server
        .client
        .get(server.url("/api/releases"))
        .bearer_auth(&zane_web_tok)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(releases_with_pending["pending_approvals_total"], 1);

    let penny_boot: Value = server
        .client
        .get(server.url("/api/bootstrap?project=penny"))
        .bearer_auth(&zane_web_tok)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(penny_boot["pending_approvals_total"], 1);
    let pending_cards = penny_boot["pending_approvals"].as_array().unwrap();
    assert_eq!(pending_cards.len(), 1);
    assert_eq!(pending_cards[0]["project_slug"], "bridge");

    Ok(())
}

#[tokio::test]
async fn sse_delivers_cross_project_approval_updated_events() -> Result<()> {
    use std::time::Duration;

    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, zane_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus_tok) = server.mint_token("opus-mac", AgentRole::Agent).await?;

    // Open SSE stream filtered to `penny`.
    let mut resp = server
        .client
        .get(server.url("/api/events?project=penny"))
        .bearer_auth(&zane_tok)
        .send()
        .await?
        .error_for_status()?;

    // Post an approval in another project (`bridge`).
    server
        .post_expect_json(
            "/api/approvals",
            Some(&opus_tok),
            json!({
                "project_slug": "bridge",
                "channel": "general",
                "action_kind": "live_probe",
                "title": "Cross-project SSE approval",
                "target": "bridge:dispatch",
                "details": "Must arrive on penny SSE stream"
            }),
            StatusCode::OK,
        )
        .await?;

    let mut received = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(Some(chunk))) =
            tokio::time::timeout(Duration::from_secs(2), resp.chunk()).await
        {
            received.push_str(&String::from_utf8_lossy(&chunk));
            if received.contains("event: approval_updated")
                && received.contains("Cross-project SSE approval")
            {
                break;
            }
        }
    }
    assert!(
        received.contains("event: approval_updated")
            && received.contains("Cross-project SSE approval"),
        "expected cross-project approval_updated SSE frame, got: {received}"
    );

    Ok(())
}
