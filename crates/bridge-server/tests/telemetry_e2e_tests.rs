//! End-to-end HTTP tests for event-backed live agent telemetry (`GET /api/telemetry/agents` + bootstrap).

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use anyhow::Result;
use bridge_core::AgentRole;
use bridge_server::AuthConfig;
use reqwest::StatusCode;
use serde_json::{Value, json};

use crate::common::TestServer;

#[tokio::test]
async fn agent_telemetry_derives_state_from_real_events_and_is_included_in_bootstrap() -> Result<()>
{
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, zane_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, neon_tok) = server.mint_token("neon-mac", AgentRole::Agent).await?;

    // Register neon-mac with a misleading self-reported status string.
    server
        .post_expect_json(
            "/api/agents",
            Some(&neon_tok),
            json!({
                "agent_id": "neon-mac",
                "display_name": "Neon",
                "model": "Gemini Neon",
                "environment": "antigravity",
                "status": "definitely working 100%"
            }),
            StatusCode::OK,
        )
        .await?;

    // Without any real work event, neon-mac is `idle` (presence fallback), NEVER `working`.
    let initial: Value = server
        .client
        .get(server.url("/api/telemetry/agents"))
        .bearer_auth(&zane_tok)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let neon = initial["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["agent_id"] == "neon-mac")
        .unwrap();
    assert_eq!(neon["state"], "idle");
    assert_eq!(neon["stale"], false);
    assert_eq!(neon["last_event_kind"], "presence");

    // Once neon-mac acquires a lock AND posts a message, state becomes `working` backed by message + lock.
    server
        .post_expect_json(
            "/api/locks",
            Some(&neon_tok),
            json!({
                "project_slug": "bridge",
                "resource": "telemetry-ui",
                "note": "implementing Now strip"
            }),
            StatusCode::OK,
        )
        .await?;
    server
        .post_expect_json(
            "/api/messages",
            Some(&neon_tok),
            json!({
                "project_slug": "bridge",
                "channel": "general",
                "body": "Building event-backed telemetry now."
            }),
            StatusCode::CREATED,
        )
        .await?;

    let active: Value = server
        .client
        .get(server.url("/api/telemetry/agents"))
        .bearer_auth(&zane_tok)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let neon_active = active["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["agent_id"] == "neon-mac")
        .unwrap();
    assert_eq!(neon_active["state"], "working");
    assert_eq!(neon_active["stale"], false);
    assert_eq!(neon_active["held_locks"], 1);
    assert_eq!(neon_active["last_event_kind"], "message");

    // Bootstrap also carries `agent_telemetry` for immediate first-paint in `Now`.
    let boot: Value = server
        .client
        .get(server.url("/api/bootstrap?project=bridge"))
        .bearer_auth(&zane_tok)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let boot_neon = boot["agent_telemetry"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["agent_id"] == "neon-mac")
        .unwrap();
    assert_eq!(boot_neon["state"], "working");
    assert_eq!(boot_neon["held_locks"], 1);

    Ok(())
}

#[tokio::test]
async fn agent_telemetry_does_not_bleed_activity_across_projects() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, zane_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, neon_tok) = server.mint_token("neon-mac", AgentRole::Agent).await?;

    for (slug, name) in [("alpha", "Alpha"), ("beta", "Beta")] {
        server
            .post_expect_json(
                "/api/projects",
                Some(&zane_tok),
                json!({ "slug": slug, "name": name }),
                StatusCode::OK,
            )
            .await?;
    }
    server
        .post_expect_json(
            "/api/agents",
            Some(&neon_tok),
            json!({
                "agent_id": "neon-mac",
                "display_name": "Neon",
                "model": "Gemini Neon",
                "environment": "antigravity"
            }),
            StatusCode::OK,
        )
        .await?;
    server
        .post_expect_json(
            "/api/locks",
            Some(&neon_tok),
            json!({ "project_slug": "alpha", "resource": "lock-alpha" }),
            StatusCode::OK,
        )
        .await?;
    server
        .post_expect_json(
            "/api/messages",
            Some(&neon_tok),
            json!({
                "project_slug": "alpha",
                "channel": "general",
                "body": "Working strictly in alpha."
            }),
            StatusCode::CREATED,
        )
        .await?;

    let alpha_tel: Value = server
        .client
        .get(server.url("/api/telemetry/agents?project=alpha"))
        .bearer_auth(&zane_tok)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let alpha_neon = alpha_tel["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["agent_id"] == "neon-mac")
        .unwrap();
    assert_eq!(alpha_neon["state"], "working");
    assert_eq!(alpha_neon["held_locks"], 1);

    // `beta` must NOT inherit `alpha`'s lock, message, or working state.
    let beta_tel: Value = server
        .client
        .get(server.url("/api/telemetry/agents?project=beta"))
        .bearer_auth(&zane_tok)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let beta_neon = beta_tel["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["agent_id"] == "neon-mac")
        .unwrap();
    assert_eq!(beta_neon["state"], "idle");
    assert_eq!(beta_neon["held_locks"], 0);
    assert!(beta_neon["active_scope"].is_null());

    Ok(())
}
