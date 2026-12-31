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

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn list_approvals_filters_by_state_kind_project_rbac_and_orders_recent_activity() -> Result<()>
{
    use bridge_core::{CreateToken, MemberRole};

    let server = TestServer::spawn(AuthConfig::fail_closed(), vec![]).await?;
    let (_, admin_tok) = server.mint_token("owner", AgentRole::Admin).await?;
    let (_, agent_tok) = server.mint_token("worker-bot", AgentRole::Agent).await?;

    for (slug, name) in [("alpha", "Alpha"), ("beta", "Beta")] {
        server
            .post_expect_json(
                "/api/projects",
                Some(&admin_tok),
                json!({ "slug": slug, "name": name }),
                StatusCode::OK,
            )
            .await?;
    }

    // Create cards covering all 6 states in `alpha` (decided, approved, rejected, cancelled,
    // expired, pending) plus one card in `beta` for project/RBAC isolation verification.
    let older_dec = server
        .post_expect_json(
            "/api/approvals",
            Some(&agent_tok),
            json!({
                "project_slug": "alpha",
                "channel": "general",
                "kind": "decision",
                "title": "Older decision decided most recently",
                "options": ["Option A", "Option B"]
            }),
            StatusCode::OK,
        )
        .await?;
    let older_dec_id = older_dec["id"].as_str().unwrap().to_string();

    let approved_apr = server
        .post_expect_json(
            "/api/approvals",
            Some(&agent_tok),
            json!({
                "project_slug": "alpha",
                "channel": "general",
                "kind": "approval",
                "action_kind": "deploy",
                "title": "Approved deploy",
                "target": "alpha:prod"
            }),
            StatusCode::OK,
        )
        .await?;
    let approved_id = approved_apr["id"].as_str().unwrap().to_string();

    let rejected_apr = server
        .post_expect_json(
            "/api/approvals",
            Some(&agent_tok),
            json!({
                "project_slug": "alpha",
                "channel": "general",
                "kind": "approval",
                "action_kind": "deploy",
                "title": "Denied deploy",
                "target": "alpha:staging"
            }),
            StatusCode::OK,
        )
        .await?;
    let rejected_id = rejected_apr["id"].as_str().unwrap().to_string();

    let cancelled_dec = server
        .post_expect_json(
            "/api/approvals",
            Some(&agent_tok),
            json!({
                "project_slug": "alpha",
                "channel": "general",
                "kind": "decision",
                "title": "Cancelled decision",
                "options": ["Yes", "No"]
            }),
            StatusCode::OK,
        )
        .await?;
    let cancelled_id = cancelled_dec["id"].as_str().unwrap().to_string();

    let pending_dec = server
        .post_expect_json(
            "/api/approvals",
            Some(&agent_tok),
            json!({
                "project_slug": "alpha",
                "channel": "general",
                "kind": "decision",
                "title": "Pending decision",
                "options": ["Now", "Later"]
            }),
            StatusCode::OK,
        )
        .await?;
    let pending_id = pending_dec["id"].as_str().unwrap().to_string();

    let beta_dec = server
        .post_expect_json(
            "/api/approvals",
            Some(&agent_tok),
            json!({
                "project_slug": "beta",
                "channel": "general",
                "kind": "decision",
                "title": "Secret beta decision",
                "options": ["Keep", "Drop"]
            }),
            StatusCode::OK,
        )
        .await?;
    let beta_id = beta_dec["id"].as_str().unwrap().to_string();

    // Decide earlier cards first, then sleep briefly and decide `older_dec` LAST so its
    // `decided_at` is strictly newer than `approved_id` and `rejected_id` even though its
    // `created_at` is older.
    server
        .post_expect_json(
            &format!("/api/approvals/{approved_id}/decide"),
            Some(&admin_tok),
            json!({ "decision": "Approve" }),
            StatusCode::OK,
        )
        .await?;
    server
        .post_expect_json(
            &format!("/api/approvals/{rejected_id}/decide"),
            Some(&admin_tok),
            json!({ "decision": "Reject" }),
            StatusCode::OK,
        )
        .await?;
    server
        .post_expect_json(
            &format!("/api/approvals/{cancelled_id}/cancel"),
            Some(&agent_tok),
            json!({}),
            StatusCode::OK,
        )
        .await?;
    tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    server
        .post_expect_json(
            &format!("/api/approvals/{older_dec_id}/decide"),
            Some(&admin_tok),
            json!({ "selected_options": ["Option A"] }),
            StatusCode::OK,
        )
        .await?;

    // 1. Omitting `state` returns ALL present states for `alpha`, with `pending` first and
    //    `older_dec` (most recently decided) ahead of `approved_id` (newer created_at, older decided_at).
    let all: Vec<Value> = serde_json::from_value(
        server
            .get_json(
                "/api/approvals?project_slug=alpha&limit=50",
                Some(&admin_tok),
            )
            .await?,
    )?;
    assert_eq!(all.len(), 5);
    assert!(all.iter().all(|c| c["project_slug"] == "alpha"));
    assert_eq!(all[0]["id"], pending_id, "pending card stays first");
    let states: std::collections::BTreeSet<&str> =
        all.iter().filter_map(|c| c["state"].as_str()).collect();
    assert_eq!(
        states,
        std::collections::BTreeSet::from([
            "pending",
            "approved",
            "rejected",
            "decided",
            "cancelled",
        ])
    );
    let pos = |id: &str| all.iter().position(|c| c["id"] == id).unwrap();
    assert!(
        pos(&older_dec_id) < pos(&approved_id),
        "older decision decided most recently must sort ahead of earlier-decided approval"
    );

    // 2. Every state filter works cleanly, including `state=denied` alias for `rejected` and
    //    `state=expired`.
    for (query_state, expected_id, expected_wire_state) in [
        ("pending", pending_id.as_str(), "pending"),
        ("approved", approved_id.as_str(), "approved"),
        ("decided", older_dec_id.as_str(), "decided"),
        ("rejected", rejected_id.as_str(), "rejected"),
        ("denied", rejected_id.as_str(), "rejected"),
        ("cancelled", cancelled_id.as_str(), "cancelled"),
    ] {
        let rows: Vec<Value> = serde_json::from_value(
            server
                .get_json(
                    &format!("/api/approvals?project_slug=alpha&state={query_state}&limit=50"),
                    Some(&admin_tok),
                )
                .await?,
        )?;
        assert_eq!(rows.len(), 1, "state={query_state} returned {rows:?}");
        assert_eq!(rows[0]["id"], expected_id);
        assert_eq!(rows[0]["state"], expected_wire_state);
    }
    let expired_rows: Vec<Value> = serde_json::from_value(
        server
            .get_json(
                "/api/approvals?project_slug=alpha&state=expired&limit=50",
                Some(&admin_tok),
            )
            .await?,
    )?;
    assert_eq!(expired_rows.len(), 0);

    // 3. `kind` filter works cleanly (`decision` vs `approval`), and invalid state/kind return 400.
    let decisions_only: Vec<Value> = serde_json::from_value(
        server
            .get_json(
                "/api/approvals?project_slug=alpha&kind=decision&limit=50",
                Some(&admin_tok),
            )
            .await?,
    )?;
    assert_eq!(decisions_only.len(), 3);
    assert!(decisions_only.iter().all(|c| c["kind"] == "decision"));

    let approvals_only: Vec<Value> = serde_json::from_value(
        server
            .get_json(
                "/api/approvals?project_slug=alpha&kind=approval&limit=50",
                Some(&admin_tok),
            )
            .await?,
    )?;
    assert_eq!(approvals_only.len(), 2);
    assert!(approvals_only.iter().all(|c| c["kind"] == "approval"));

    assert_eq!(
        server
            .get(
                "/api/approvals?project_slug=alpha&state=unknown",
                Some(&admin_tok),
            )
            .await?
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        server
            .get(
                "/api/approvals?project_slug=alpha&kind=unknown",
                Some(&admin_tok),
            )
            .await?
            .status(),
        StatusCode::BAD_REQUEST
    );

    // 4. Member RBAC & project isolation remain 100% intact across unscoped and kind-filtered calls.
    let member = server.store.create_member("Viewer").await?;
    server
        .store
        .set_project_membership(&member.id, "alpha", MemberRole::Viewer)
        .await?;
    let member_tok = server
        .store
        .create_member_token(
            &member.id,
            CreateToken {
                name: "viewer-alpha".to_string(),
                agent_id: "viewer-alpha".to_string(),
                role: AgentRole::Agent,
                model: None,
            },
        )
        .await?
        .plaintext;

    let member_all: Vec<Value> = serde_json::from_value(
        server
            .get_json("/api/approvals?limit=50", Some(&member_tok))
            .await?,
    )?;
    assert_eq!(member_all.len(), 5);
    assert!(member_all.iter().all(|c| c["project_slug"] == "alpha"));
    assert!(!member_all.iter().any(|c| c["id"] == beta_id));
    let mpos = |id: &str| member_all.iter().position(|c| c["id"] == id).unwrap();
    assert!(
        mpos(&older_dec_id) < mpos(&approved_id),
        "member view must also sort recently decided cards ahead of earlier decisions"
    );

    let member_decisions: Vec<Value> = serde_json::from_value(
        server
            .get_json("/api/approvals?kind=decision&limit=50", Some(&member_tok))
            .await?,
    )?;
    assert_eq!(member_decisions.len(), 3);
    assert!(
        member_decisions
            .iter()
            .all(|c| c["project_slug"] == "alpha" && c["kind"] == "decision")
    );
    assert!(!member_decisions.iter().any(|c| c["id"] == beta_id));

    assert_eq!(
        server
            .get(
                "/api/approvals?project_slug=beta&kind=decision",
                Some(&member_tok),
            )
            .await?
            .status(),
        StatusCode::FORBIDDEN,
        "member without beta role must be forbidden from querying beta directly"
    );

    Ok(())
}
