//! End-to-end HTTP + RBAC tests for `/api/dispatch/*` endpoints and bootstrap snapshot.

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
async fn dispatch_api_lifecycle_rbac_and_bootstrap() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;

    let (_, admin_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus_tok) = server.mint_token("opus-mac", AgentRole::Agent).await?;
    let (_, neon_tok) = server.mint_token("neon-mac", AgentRole::Agent).await?;
    let (_, ro_tok) = server.mint_token("observer", AgentRole::ReadOnly).await?;

    // 1. Bootstrap includes dispatch snapshot.
    let boot_json: Value = server.get_json("/api/bootstrap", Some(&admin_tok)).await?;
    assert_eq!(boot_json["dispatch"]["control"]["paused"], false);
    assert!(boot_json["dispatch"]["routes"].is_array());
    assert!(boot_json["dispatch"]["waiters"].is_array());

    // 2. ReadOnly cannot claim dispatch or pause.
    let claim_body = json!({
        "agent_id": "opus-mac",
        "project_slug": "bridge",
        "scope_key": "thread:t1",
        "reply_channel": "thread:t1",
        "runtime": "claude",
        "cwd": "/Users/zane/Projects/bridge",
        "permission_profile": "read_review_reply",
        "preassigned_session_id": "uuid-opus-1",
        "trigger_seq": 100,
        "trigger_source": "web",
        "trigger_author_id": "zane",
        "trigger_author_role": "admin",
        "worker_id": "worker-a"
    });
    assert_eq!(
        server
            .post_status("/api/dispatch/claim", Some(&ro_tok), claim_body.clone())
            .await?,
        StatusCode::FORBIDDEN
    );

    // 3. Agent cannot claim another agent's dispatch or toggle global pause.
    assert_eq!(
        server
            .post_status("/api/dispatch/claim", Some(&neon_tok), claim_body.clone())
            .await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        server
            .post_status(
                "/api/dispatch/pause",
                Some(&opus_tok),
                json!({ "paused": true })
            )
            .await?,
        StatusCode::FORBIDDEN
    );

    // 4. Owning agent claims its own route, cross-agent completion/reset are forbidden, then completes.
    let claim_json = server
        .post_expect_json(
            "/api/dispatch/claim",
            Some(&opus_tok),
            claim_body,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(claim_json["claimed"], true);
    let route_id = claim_json["route"]["id"].as_str().unwrap().to_string();
    let run_id = claim_json["run"]["id"].as_str().unwrap().to_string();

    assert_eq!(
        server
            .post_status(
                &format!("/api/dispatch/runs/{run_id}/complete"),
                Some(&neon_tok),
                json!({
                    "run_state": "succeeded",
                    "session_state": "idle",
                    "human_triggered": true
                })
            )
            .await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        server
            .post_status(
                &format!("/api/dispatch/routes/{route_id}/reset"),
                Some(&neon_tok),
                json!({})
            )
            .await?,
        StatusCode::FORBIDDEN
    );

    let done_json = server
        .post_expect_json(
            &format!("/api/dispatch/runs/{run_id}/complete"),
            Some(&opus_tok),
            json!({
                "run_state": "succeeded",
                "session_state": "idle",
                "last_dispatched_seq": 100,
                "human_triggered": true,
                "summary": "replied cleanly"
            }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(done_json["route"]["turn_count"], 1);
    assert_eq!(done_json["route"]["state"], "idle");

    // 5. Daily count, admin pause, and admin reset succeed.
    let daily_json = server
        .get_json(
            "/api/dispatch/daily-count?agent_id=opus-mac&since=2020-01-01T00:00:00Z",
            Some(&opus_tok),
        )
        .await?;
    assert_eq!(daily_json["count"], 1);

    let pause_json = server
        .post_expect_json(
            "/api/dispatch/pause",
            Some(&admin_tok),
            json!({ "paused": true }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(pause_json["paused"], true);

    let reset_json = server
        .post_expect_json(
            &format!("/api/dispatch/routes/{route_id}/reset"),
            Some(&admin_tok),
            json!({}),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(reset_json["session_id"], "");
    assert_eq!(reset_json["turn_count"], 0);

    Ok(())
}
