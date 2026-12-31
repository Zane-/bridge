//! End-to-end tests for admin Assign & Run (`POST /api/items/{id}/assign`).

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use anyhow::Result;
use bridge_core::AgentRole;
use bridge_server::AuthConfig;
use reqwest::StatusCode;
use serde_json::json;

use crate::common::TestServer;

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn admin_assign_and_run_claims_item_and_posts_defused_brief() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, zane_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, neon_tok) = server.mint_token("neon-mac", AgentRole::Agent).await?;
    let (_, opus_tok) = server.mint_token("opus-mac", AgentRole::Agent).await?;

    for (id, tok) in [("neon-mac", &neon_tok), ("opus-mac", &opus_tok)] {
        server
            .post_expect_json(
                "/api/agents",
                Some(tok),
                json!({ "agent_id": id, "model": "test", "environment": "test" }),
                StatusCode::OK,
            )
            .await?;
    }

    let item = server
        .post_expect_json(
            "/api/items",
            Some(&zane_tok),
            json!({
                "project_slug": "bridge",
                "title": "Add milestones table",
                "kind": "task",
                "status": "ready",
                "description": "Coordinate with @opus-mac and @all before shipping.",
                "acceptance_criteria": [
                    { "text": "Schema migration", "done": false },
                    { "text": "Already done", "done": true, "proof": "abc" }
                ]
            }),
            StatusCode::CREATED,
        )
        .await?;
    let item_id = item["id"].as_str().unwrap().to_string();
    let assign_path = format!("/api/items/{item_id}/assign");

    // Non-admin agents cannot assign.
    let status = server
        .post_status(
            &assign_path,
            Some(&neon_tok),
            json!({ "agent_id": "neon-mac", "run": true }),
        )
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Unknown agents are rejected (typo guard).
    let status = server
        .post_status(
            &assign_path,
            Some(&zane_tok),
            json!({ "agent_id": "nobody-here", "run": true }),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // `run` without an agent is a bad request.
    let status = server
        .post_status(&assign_path, Some(&zane_tok), json!({ "run": true }))
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Assign & Run.
    let res = server
        .post_expect_json(
            &assign_path,
            Some(&zane_tok),
            json!({ "agent_id": "neon-mac", "run": true, "note": "ping @opus-mac when done" }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(res["item"]["assignee_id"], "neon-mac");
    assert_eq!(res["item"]["status"], "in_progress");
    assert_eq!(res["item"]["claim_scope"], format!("item:{item_id}"));
    assert!(
        res["item"]["lease_note"]
            .as_str()
            .unwrap()
            .starts_with("assigned by zane")
    );
    let msg = &res["message"];
    assert_eq!(msg["channel"], format!("item:{item_id}"));
    assert_eq!(msg["author_id"], "zane");
    assert_eq!(msg["author_role"], "admin");
    assert_eq!(msg["source"], "web");
    // Only the assignee is woken — @opus-mac / @all inside content are defused.
    assert_eq!(msg["mentions"], json!(["neon-mac"]));
    let body = msg["body"].as_str().unwrap();
    assert!(body.starts_with("@neon-mac [assign] Add milestones table"));
    assert!(body.contains("- [ ] Schema migration"));
    assert!(!body.contains("Already done"));
    assert!(body.contains("**Note**"));

    // Reassigning to another agent overrides the live lease; no run -> no message.
    let res = server
        .post_expect_json(
            &assign_path,
            Some(&zane_tok),
            json!({ "agent_id": "opus-mac" }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(res["item"]["assignee_id"], "opus-mac");
    assert!(res["item"]["claim_scope"].is_null());
    assert!(res["message"].is_null());

    // Unassign clears the claim.
    let res = server
        .post_expect_json(
            &assign_path,
            Some(&zane_tok),
            json!({ "agent_id": null }),
            StatusCode::OK,
        )
        .await?;
    assert!(res["item"]["assignee_id"].is_null());
    assert!(res["item"]["lease_expires_at"].is_null());
    assert!(res["item"]["claim_scope"].is_null());
    assert!(res["message"].is_null());

    // Closed items cannot start a run.
    server
        .patch_json(
            &format!("/api/items/{item_id}"),
            Some(&zane_tok),
            json!({ "status": "closed" }),
        )
        .await?;
    let status = server
        .post_status(
            &assign_path,
            Some(&zane_tok),
            json!({ "agent_id": "neon-mac", "run": true }),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT);

    // Missing item -> 404.
    let status = server
        .post_status(
            "/api/items/does-not-exist/assign",
            Some(&zane_tok),
            json!({ "agent_id": "neon-mac" }),
        )
        .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}
