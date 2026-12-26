//! End-to-end HTTP + RBAC tests for first-class approval/decision cards and thread following.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use anyhow::Result;
use bridge_core::AgentRole;
use bridge_server::AuthConfig;
use reqwest::StatusCode;
use serde_json::{Value, json};

use crate::common::TestServer;

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn approvals_rbac_atomic_decide_audit_message_and_thread_follows() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;

    let (_, admin_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus_tok) = server.mint_token("opus-mac", AgentRole::Agent).await?;
    let (_, neon_tok) = server.mint_token("neon-mac", AgentRole::Agent).await?;
    let (_, ro_tok) = server.mint_token("viewer", AgentRole::ReadOnly).await?;

    // 1. ReadOnly cannot create approvals.
    let req_body = json!({
        "project_slug": "bridge",
        "channel": "general",
        "action_kind": "enable_dispatcher",
        "title": "Enable read-only auto-routing for bridge",
        "target": "bridge:neon-mac (read_review_reply)",
        "details": "Only routes authenticated Web/MCP mentions in project bridge."
    });
    assert_eq!(
        server
            .post_status("/api/approvals", Some(&ro_tok), req_body.clone())
            .await?,
        StatusCode::FORBIDDEN
    );

    // 2. Agent creates an approval card -> linked message posted + pending state.
    let created = server
        .post_expect_json("/api/approvals", Some(&opus_tok), req_body, StatusCode::OK)
        .await?;
    let approval_id = created["id"].as_str().unwrap().to_string();
    assert_eq!(created["state"], "pending");
    assert_eq!(created["requester_id"], "opus-mac");
    assert!(created["message_seq"].as_i64().unwrap_or(0) > 0);
    assert_eq!(created["options"], json!(["Approve", "Reject"]));

    // 3. Agent CANNOT decide (Admin-only!), and another Agent CANNOT cancel it.
    assert_eq!(
        server
            .post_status(
                &format!("/api/approvals/{approval_id}/decide"),
                Some(&opus_tok),
                json!({ "decision": "Approve" })
            )
            .await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        server
            .post_status(
                &format!("/api/approvals/{approval_id}/cancel"),
                Some(&neon_tok),
                json!({})
            )
            .await?,
        StatusCode::FORBIDDEN
    );

    // 4. Admin decides with note -> transitions to Approved, posts audit message mentioning requester.
    let decided = server
        .post_expect_json(
            &format!("/api/approvals/{approval_id}/decide"),
            Some(&admin_tok),
            json!({ "decision": "approve", "note": "Looks safe for bridge." }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(decided["approval"]["state"], "approved");
    assert_eq!(decided["approval"]["decision"], "Approve");
    assert_eq!(decided["approval"]["decided_by"], "zane");
    assert!(
        decided["audit_message_seq"].as_i64().unwrap_or(0)
            > created["message_seq"].as_i64().unwrap()
    );

    // Duplicate decision on already-approved card returns 409 Conflict.
    assert_eq!(
        server
            .post_status(
                &format!("/api/approvals/{approval_id}/decide"),
                Some(&admin_tok),
                json!({ "decision": "Reject" })
            )
            .await?,
        StatusCode::CONFLICT
    );

    // 5. Requester can cancel its own still-pending multi-option approval.
    let multi = server
        .post_expect_json(
            "/api/approvals",
            Some(&neon_tok),
            json!({
                "project_slug": "bridge",
                "channel": "general",
                "action_kind": "accept_rfc",
                "title": "Choose mockup renderer",
                "target": "bridge:app/html-viewer",
                "options": ["Sandboxed iframe", "Native WebView", "Reject"]
            }),
            StatusCode::OK,
        )
        .await?;
    let multi_id = multi["id"].as_str().unwrap().to_string();
    let cancelled = server
        .post_expect_json(
            &format!("/api/approvals/{multi_id}/cancel"),
            Some(&neon_tok),
            json!({}),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(cancelled["state"], "cancelled");

    // 6. Thread following: thread creation auto-follows; explicit unfollow persists across replies.
    let thread = server
        .post_expect_json(
            "/api/threads",
            Some(&admin_tok),
            json!({
                "project_slug": "bridge",
                "title": "Design review",
                "body": "Discussing approval cards",
                "category": "architecture"
            }),
            StatusCode::CREATED,
        )
        .await?;
    let tid = thread["id"].as_str().unwrap().to_string();

    let boot1: Value = server
        .get_json("/api/bootstrap?project=bridge", Some(&admin_tok))
        .await?;
    assert!(
        boot1["followed_thread_ids"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some(tid.as_str())),
        "thread creator should auto-follow"
    );
    assert_eq!(boot1["approvals"].as_array().unwrap().len(), 2);

    // Explicit unfollow removes it and stays unfollowed even after posting a reply.
    let unfollow = server
        .post_expect_json(
            &format!("/api/threads/{tid}/follow"),
            Some(&admin_tok),
            json!({ "following": false }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(unfollow["following"], false);

    server
        .post_expect_json(
            "/api/messages",
            Some(&admin_tok),
            json!({
                "project_slug": "bridge",
                "channel": format!("thread:{tid}"),
                "body": "Replying without re-following"
            }),
            StatusCode::CREATED,
        )
        .await?;
    let boot2: Value = server
        .get_json("/api/bootstrap?project=bridge", Some(&admin_tok))
        .await?;
    assert!(
        !boot2["followed_thread_ids"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some(tid.as_str())),
        "explicit unfollow must not be overwritten by later replies"
    );

    // Explicit re-follow restores it.
    let refollow = server
        .post_expect_json(
            &format!("/api/threads/{tid}/follow"),
            Some(&admin_tok),
            json!({ "following": true }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(refollow["following"], true);

    Ok(())
}
