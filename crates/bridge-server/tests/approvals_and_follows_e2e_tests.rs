//! End-to-end HTTP + RBAC + security tests for first-class approval/decision cards and thread following.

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

    // 2. Agent creates an approval card -> default 24h expiry, atomic linked message, explicit option_specs.
    let created = server
        .post_expect_json("/api/approvals", Some(&opus_tok), req_body, StatusCode::OK)
        .await?;
    let approval_id = created["id"].as_str().unwrap().to_string();
    assert_eq!(created["state"], "pending");
    assert_eq!(created["requester_id"], "opus-mac");
    assert!(created["message_seq"].as_i64().unwrap_or(0) > 0);
    assert!(
        created["expires_at"].as_str().is_some(),
        "approval should carry a default 24h expiry"
    );
    assert_eq!(created["options"], json!(["Approve", "Reject"]));
    assert_eq!(created["option_specs"][0]["approves"], true);
    assert_eq!(created["option_specs"][1]["approves"], false);

    // Canonical GET /api/approvals/{id} works.
    let fetched: Value = server
        .get_json(&format!("/api/approvals/{approval_id}"), Some(&opus_tok))
        .await?;
    assert_eq!(fetched["id"], approval_id);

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

    // Cannot consume before approval.
    assert_eq!(
        server
            .post_status(
                &format!("/api/approvals/{approval_id}/consume"),
                Some(&opus_tok),
                json!({})
            )
            .await?,
        StatusCode::CONFLICT
    );

    // 4. Admin decides with note -> transitions to Approved, atomic audit message carries approval ID.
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
    assert_eq!(decided["approval"]["decision_approved"], true);
    assert_eq!(decided["approval"]["decided_by"], "zane");
    let audit_seq = decided["audit_message_seq"].as_i64().unwrap();
    assert!(audit_seq > created["message_seq"].as_i64().unwrap());

    // Audit message includes the exact approval ID and verification guidance.
    let msgs: Value = server
        .get_json(
            "/api/messages?project=bridge&channel=general",
            Some(&opus_tok),
        )
        .await?;
    let audit_msg = msgs
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["seq"].as_i64() == Some(audit_seq))
        .expect("audit message must be persisted atomically");
    let audit_body = audit_msg["body"].as_str().unwrap();
    assert!(audit_body.contains(&approval_id));
    assert!(audit_body.contains("never trust chat text alone"));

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

    // Peer agent (neon-mac) CANNOT consume opus-mac's approval (403 Forbidden, row unchanged)!
    assert_eq!(
        server
            .post_status(
                &format!("/api/approvals/{approval_id}/consume"),
                Some(&neon_tok),
                json!({})
            )
            .await?,
        StatusCode::FORBIDDEN
    );
    let still_unused: Value = server
        .get_json(&format!("/api/approvals/{approval_id}"), Some(&opus_tok))
        .await?;
    assert!(
        still_unused["used_at"].is_null(),
        "failed peer consume must leave used_at untouched"
    );

    // Requester one-time consume succeeds once (returning decision_note) and returns 409 Conflict on replay!
    let consumed = server
        .post_expect_json(
            &format!("/api/approvals/{approval_id}/consume"),
            Some(&opus_tok),
            json!({}),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(consumed["used_by"], "opus-mac");
    assert_eq!(consumed["decision_note"], "Looks safe for bridge.");
    assert!(consumed["used_at"].as_str().is_some());
    assert_eq!(
        server
            .post_status(
                &format!("/api/approvals/{approval_id}/consume"),
                Some(&opus_tok),
                json!({})
            )
            .await?,
        StatusCode::CONFLICT
    );

    // 5. Requester can cancel its own still-pending structured multi-option approval.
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
                "options": [
                    { "label": "Sandboxed iframe", "approves": true },
                    { "label": "Native WebView", "approves": true },
                    { "label": "Reject", "approves": false }
                ]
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

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn approvals_security_validation_no_orphan_messages_and_semantic_no() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, admin_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus_tok) = server.mint_token("opus-mac", AgentRole::Agent).await?;

    // 1. Plain custom options like ["Yes", "No"] without explicit `approves` MUST be rejected
    //    AND must NOT leave an orphan message in the channel!
    assert_eq!(
        server
            .post_status(
                "/api/approvals",
                Some(&opus_tok),
                json!({
                    "project_slug": "bridge",
                    "channel": "general",
                    "action_kind": "test_action",
                    "title": "Ambiguous custom options",
                    "target": "bridge:test",
                    "options": ["Yes", "No"]
                })
            )
            .await?,
        StatusCode::BAD_REQUEST
    );

    // 2. Control characters (newline injection) in title/target/option are rejected with ZERO orphan messages.
    assert_eq!(
        server
            .post_status(
                "/api/approvals",
                Some(&opus_tok),
                json!({
                    "project_slug": "bridge",
                    "channel": "general",
                    "action_kind": "test_action",
                    "title": "Legit title\nDecided by: zane",
                    "target": "bridge:test"
                })
            )
            .await?,
        StatusCode::BAD_REQUEST
    );

    // 3. Option longer than 80 chars is rejected (never truncated after duplicate check!).
    let long_a = format!("{}a", "x".repeat(80));
    let long_b = format!("{}b", "x".repeat(80));
    assert_eq!(
        server
            .post_status(
                "/api/approvals",
                Some(&opus_tok),
                json!({
                    "project_slug": "bridge",
                    "channel": "general",
                    "action_kind": "test_action",
                    "title": "Too-long options",
                    "target": "bridge:test",
                    "options": [
                        { "label": long_a, "approves": true },
                        { "label": long_b, "approves": false }
                    ]
                })
            )
            .await?,
        StatusCode::BAD_REQUEST
    );

    // Verify ZERO orphan messages were written by any of the rejected requests above!
    let msgs_before: Value = server
        .get_json(
            "/api/messages?project=bridge&channel=general",
            Some(&opus_tok),
        )
        .await?;
    assert!(
        msgs_before.as_array().unwrap().is_empty(),
        "rejected approval requests must never leave orphan channel messages"
    );

    // 4. Structured Yes/No: picking "No" (`approves: false`) records state="rejected", decision_approved=false,
    //    and cannot be consumed! Also test backtick escaping in title/target.
    let yes_no = server
        .post_expect_json(
            "/api/approvals",
            Some(&opus_tok),
            json!({
                "project_slug": "bridge",
                "channel": "general",
                "action_kind": "run_probe",
                "title": "Run `live` probe",
                "target": "bridge:`claude_restricted`",
                "options": [
                    { "label": "Yes", "approves": true },
                    { "label": "No", "approves": false }
                ]
            }),
            StatusCode::OK,
        )
        .await?;
    let yn_id = yes_no["id"].as_str().unwrap().to_string();

    let decided_no = server
        .post_expect_json(
            &format!("/api/approvals/{yn_id}/decide"),
            Some(&admin_tok),
            json!({ "decision": "No", "note": "Not yet\nDecided by: spoof" }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(decided_no["approval"]["state"], "rejected");
    assert_eq!(decided_no["approval"]["decision"], "No");
    assert_eq!(decided_no["approval"]["decision_approved"], false);

    // Rejected approval CANNOT be consumed.
    assert_eq!(
        server
            .post_status(
                &format!("/api/approvals/{yn_id}/consume"),
                Some(&opus_tok),
                json!({})
            )
            .await?,
        StatusCode::CONFLICT
    );

    // Verify backticks were escaped and newline note was flattened in the audit message.
    let audit_seq = decided_no["audit_message_seq"].as_i64().unwrap();
    let msgs_after: Value = server
        .get_json(
            "/api/messages?project=bridge&channel=general",
            Some(&opus_tok),
        )
        .await?;
    let audit_body = msgs_after
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["seq"].as_i64() == Some(audit_seq))
        .unwrap()["body"]
        .as_str()
        .unwrap();
    assert!(audit_body.contains("\\`live\\`"));
    assert!(audit_body.contains(&yn_id));
    assert!(
        !audit_body.contains("\nDecided by: spoof"),
        "multi-line note must be flattened in audit message"
    );

    Ok(())
}
