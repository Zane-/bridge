//! End-to-end tests for admin token-bound models: the hub records the token's model for the
//! caller's own reviews, items, threads, and presence instead of trusting self-reported values.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use bridge_core::AgentRole;
use bridge_server::AuthConfig;
use reqwest::StatusCode;
use serde_json::json;

use crate::common::TestServer;

#[tokio::test]
async fn admin_binds_model_at_mint_and_hub_enforces_it_over_self_reports() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await.unwrap();
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await.unwrap();
    srv.seed_penny_project(&admin).await.unwrap();

    // Agents cannot mint tokens; malformed models are rejected.
    let mint = json!({"name": "opus", "agent_id": "opus-mac", "role": "agent", "model": "claude-opus-5-5"});
    assert_eq!(
        srv.post_status("/api/tokens", Some(&neon), mint.clone())
            .await
            .unwrap(),
        StatusCode::FORBIDDEN
    );
    let bad =
        json!({"name": "bad", "agent_id": "opus-mac", "role": "agent", "model": "claude opus"});
    assert_eq!(
        srv.post_status("/api/tokens", Some(&admin), bad)
            .await
            .unwrap(),
        StatusCode::BAD_REQUEST
    );

    let created = srv
        .post_expect_json("/api/tokens", Some(&admin), mint, StatusCode::CREATED)
        .await
        .unwrap();
    assert_eq!(created["record"]["model"], "claude-opus-5-5");
    let opus = created["plaintext"].as_str().unwrap().to_string();

    let listed = srv.get_json("/api/tokens", Some(&admin)).await.unwrap();
    assert!(
        listed
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["agent_id"] == "opus-mac" && t["model"] == "claude-opus-5-5")
    );

    // Presence: a self-reported Gemini model is replaced by the bound Claude model.
    let reg =
        json!({"display_name": "Opus", "model": "gemini-3-pro", "environment": "claude-code"});
    assert_eq!(
        srv.post_status("/api/agents", Some(&opus), reg)
            .await
            .unwrap(),
        StatusCode::OK
    );
    let presence = srv.store.get_agent("opus-mac").await.unwrap().unwrap();
    assert_eq!(presence.model, "claude-opus-5-5");

    // Items authored by the bound agent record the bound model.
    let sha = "a".repeat(40);
    let item = srv
        .post_expect_json(
            "/api/items",
            Some(&opus),
            json!({"project_slug": "penny", "title": "Bound", "kind": "pr", "author_model": "gemini-3-pro", "head_sha": sha}),
            StatusCode::CREATED,
        )
        .await
        .unwrap();
    assert_eq!(item["author_model"], "claude-opus-5-5");
    let item_id = item["id"].as_str().unwrap().to_string();

    // A self-reported cross-family reviewer model can't launder a same-family review.
    srv.post_expect_json(
        &format!("/api/items/{item_id}/reviews"),
        Some(&opus),
        json!({"reviewer_model": "gemini-3-pro", "head_sha": sha, "verdict": "commented", "summary": "self note", "findings": []}),
        StatusCode::CREATED,
    )
    .await
    .unwrap();
    // Unbound tokens keep self-reported models (backward compatible).
    srv.post_expect_json(
        &format!("/api/items/{item_id}/reviews"),
        Some(&neon),
        json!({"reviewer_model": "gemini-3-pro", "head_sha": sha, "verdict": "approved", "summary": "ok", "findings": []}),
        StatusCode::CREATED,
    )
    .await
    .unwrap();
    let reviews = srv.store.list_reviews(&item_id).await.unwrap();
    let model_of = |who: &str| {
        reviews
            .iter()
            .find(|r| r.reviewer_id == who)
            .and_then(|r| r.reviewer_model.clone())
    };
    assert_eq!(model_of("opus-mac").as_deref(), Some("claude-opus-5-5"));
    assert_eq!(model_of("neon-mac").as_deref(), Some("gemini-3-pro"));

    // Threads authored by the bound agent record the bound model too.
    let thread = srv
        .post_expect_json(
            "/api/threads",
            Some(&opus),
            json!({"project_slug": "penny", "title": "Design", "body": "b", "author_model": "gpt-5"}),
            StatusCode::CREATED,
        )
        .await
        .unwrap();
    assert_eq!(thread["author_model"], "claude-opus-5-5");
}

#[tokio::test]
async fn bound_admin_acting_for_another_agent_keeps_the_supplied_model() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();
    let (_, root) = srv.mint_token("root", AgentRole::Admin).await.unwrap();
    srv.seed_penny_project(&root).await.unwrap();

    let created = srv
        .post_expect_json(
            "/api/tokens",
            Some(&root),
            json!({"name": "zane", "agent_id": "zane", "role": "admin", "model": "claude-opus-5-5"}),
            StatusCode::CREATED,
        )
        .await
        .unwrap();
    let zane = created["plaintext"].as_str().unwrap().to_string();

    // The bound model applies only to the token's own identity, not to on-behalf-of actions.
    let item = srv
        .post_expect_json(
            "/api/items",
            Some(&zane),
            json!({"project_slug": "penny", "title": "For neon", "kind": "task", "author_id": "neon-mac", "author_model": "gemini-3-pro"}),
            StatusCode::CREATED,
        )
        .await
        .unwrap();
    assert_eq!(item["author_id"], "neon-mac");
    assert_eq!(item["author_model"], "gemini-3-pro");
}
