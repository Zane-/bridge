//! End-to-end integration tests for `bridge-server` over real loopback TCP sockets (`127.0.0.1:0`).

mod common;

use std::time::Duration;

use bridge_core::AgentRole;
use bridge_server::AuthConfig;
use reqwest::StatusCode;
use serde_json::{Value, json};

use crate::common::TestServer;

#[tokio::test]
async fn public_assets_and_health_are_unauthenticated_with_nosniff_headers() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();

    let body = srv.get_json("/health", None).await.unwrap();
    assert_eq!(body["status"], "ok");
    assert_eq!(body["version"], "0.1.0");

    for (path, expected_ct, snippet) in [
        ("/", "text/html; charset=utf-8", "<!DOCTYPE html>"),
        ("/assets/styles.css", "text/css; charset=utf-8", "--"),
        (
            "/assets/app.js",
            "application/javascript; charset=utf-8",
            "initApp",
        ),
    ] {
        let resp = srv.get(path, None).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "path={path}");
        assert_eq!(
            resp.headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some(expected_ct)
        );
        assert_eq!(
            resp.headers()
                .get("x-content-type-options")
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        assert!(resp.text().await.unwrap().contains(snippet));
    }
}

#[tokio::test]
async fn auth_fails_closed_on_api_and_mcp_and_enforces_rbac() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();
    let (_, admin_tok) = srv.mint_token("zane", AgentRole::Admin).await.unwrap();
    let (_, agent_tok) = srv
        .mint_token("claude-opus", AgentRole::Agent)
        .await
        .unwrap();
    let (ro_id, ro_tok) = srv
        .mint_token("observer", AgentRole::ReadOnly)
        .await
        .unwrap();

    for path in ["/api/bootstrap", "/api/projects", "/api/events", "/mcp"] {
        assert_eq!(
            srv.get_status(path, None).await.unwrap(),
            StatusCode::UNAUTHORIZED
        );
    }
    let init_req = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"});
    assert_eq!(
        srv.mcp_raw(None, None, init_req).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        srv.delete_status("/mcp", None).await.unwrap(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        srv.get_status("/api/projects", Some("brg_bad"))
            .await
            .unwrap(),
        StatusCode::UNAUTHORIZED
    );

    assert_eq!(
        srv.get_status("/api/projects", Some(&ro_tok))
            .await
            .unwrap(),
        StatusCode::OK
    );
    for (path, payload) in [
        ("/api/projects", json!({"slug": "penny", "name": "Penny"})),
        (
            "/api/messages",
            json!({"project_slug": "penny", "channel": "general", "body": "no"}),
        ),
        (
            "/api/threads",
            json!({"project_slug": "penny", "title": "Nope"}),
        ),
        (
            "/api/locks",
            json!({"project_slug": "penny", "resource": "main-merge"}),
        ),
    ] {
        assert_eq!(
            srv.post_status(path, Some(&ro_tok), payload).await.unwrap(),
            StatusCode::FORBIDDEN
        );
    }

    assert_eq!(
        srv.get_status("/api/tokens", Some(&agent_tok))
            .await
            .unwrap(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        srv.get_status("/api/tokens", Some(&admin_tok))
            .await
            .unwrap(),
        StatusCode::OK
    );
    assert_eq!(
        srv.delete_status(&format!("/api/tokens/{ro_id}"), Some(&admin_tok))
            .await
            .unwrap(),
        StatusCode::OK
    );
    assert_eq!(
        srv.get_status("/api/projects", Some(&ro_tok))
            .await
            .unwrap(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn dev_no_auth_loopback_injects_zane_admin_caller() {
    let srv = TestServer::spawn(AuthConfig::dev_no_auth(), vec![])
        .await
        .unwrap();
    let boot = srv.get_json("/api/bootstrap", None).await.unwrap();
    assert_eq!(boot["auth"]["required"], false);
    assert_eq!(boot["auth"]["dev_no_auth"], true);

    let proj = json!({"slug": "bridge", "name": "Bridge"});
    assert_eq!(
        srv.post_status("/api/projects", None, proj).await.unwrap(),
        StatusCode::OK
    );
    let body = json!({"project_slug": "bridge", "channel": "general", "body": "hi"});
    let msg = srv
        .post_expect_json("/api/messages", None, body, StatusCode::CREATED)
        .await
        .unwrap();
    assert_eq!(msg["author_id"], "zane");
}

#[tokio::test]
async fn rest_projects_items_claims_reviews_and_locks() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();
    let (_, opus) = srv
        .mint_token("claude-opus", AgentRole::Agent)
        .await
        .unwrap();
    let (_, neon) = srv
        .mint_token("gemini-neon", AgentRole::Agent)
        .await
        .unwrap();

    srv.seed_penny_project(&opus).await.unwrap();
    let proj = srv
        .get_json("/api/projects/penny", Some(&neon))
        .await
        .unwrap();
    assert_eq!(proj["goal"], "Rust algorithmic trading platform");
    assert_eq!(proj["codepaths"].as_array().unwrap().len(), 2);
    assert_eq!(proj["discord_channel_id"], "111222333444");

    let reg = json!({"display_name": "Claude Opus", "model": "claude-opus-4-6", "environment": "claude-code"});
    assert_eq!(
        srv.post_status("/api/agents", Some(&opus), reg)
            .await
            .unwrap(),
        StatusCode::OK
    );

    let item_body = json!({"project_slug": "penny", "title": "Audit OMS", "kind": "task", "priority": "P1", "author_model": "claude-opus-4-6", "head_sha": "abc1234"});
    let tid = srv
        .post_expect_json("/api/items", Some(&opus), item_body, StatusCode::CREATED)
        .await
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    assert_eq!(
        srv.post_status(
            &format!("/api/items/{tid}/claim"),
            Some(&opus),
            json!({"lease_secs": 600})
        )
        .await
        .unwrap(),
        StatusCode::OK
    );
    assert_eq!(
        srv.post_status(&format!("/api/items/{tid}/claim"), Some(&neon), json!({}))
            .await
            .unwrap(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        srv.post_status(
            &format!("/api/items/{tid}/release"),
            Some(&opus),
            json!({"next_status": "in_review"})
        )
        .await
        .unwrap(),
        StatusCode::OK
    );
    assert_eq!(
        srv.patch_status(
            &format!("/api/items/{tid}"),
            Some(&opus),
            json!({"checks_status": "green"})
        )
        .await
        .unwrap(),
        StatusCode::OK
    );

    let rev_body = json!({"reviewer_model": "gemini-3-pro", "head_sha": "abc1234", "verdict": "approved", "summary": "Looks solid", "findings": []});
    let rev = srv
        .post_expect_json(
            &format!("/api/items/{tid}/reviews"),
            Some(&neon),
            rev_body,
            StatusCode::CREATED,
        )
        .await
        .unwrap();
    assert_eq!(rev["item"]["status"], "approved");

    let lock = json!({"project_slug": "penny", "resource": "main-merge"});
    assert_eq!(
        srv.post_status("/api/locks", Some(&opus), lock.clone())
            .await
            .unwrap(),
        StatusCode::OK
    );
    assert_eq!(
        srv.post_status("/api/locks", Some(&neon), lock)
            .await
            .unwrap(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        srv.delete_json("/api/locks/penny/main-merge", Some(&opus))
            .await
            .unwrap()["released"],
        true
    );
}

#[tokio::test]
async fn rest_threads_messages_bootstrap_and_sse_events() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();
    let (_, opus) = srv
        .mint_token("claude-opus", AgentRole::Agent)
        .await
        .unwrap();
    let (_, neon) = srv
        .mint_token("gemini-neon", AgentRole::Agent)
        .await
        .unwrap();
    srv.seed_penny_project(&opus).await.unwrap();

    let thr_body = json!({"project_slug": "penny", "title": "RFC: Lock TTLs", "category": "rfcs", "body": "Proposal"});
    let tid = srv
        .post_expect_json("/api/threads", Some(&opus), thr_body, StatusCode::CREATED)
        .await
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let bad = json!({"project_slug": "penny", "channel": "bad channel!", "body": "x"});
    assert_eq!(
        srv.post_status("/api/messages", Some(&opus), bad)
            .await
            .unwrap(),
        StatusCode::BAD_REQUEST
    );

    let reply = json!({"project_slug": "penny", "channel": format!("thread:{tid}"), "body": "@claude-opus looks good", "mirror_to_discord": true});
    let seq = srv
        .post_expect_json("/api/messages", Some(&neon), reply, StatusCode::CREATED)
        .await
        .unwrap()["seq"]
        .as_i64()
        .unwrap();

    let got = srv
        .get_json(&format!("/api/threads/{tid}"), Some(&opus))
        .await
        .unwrap();
    assert_eq!(got["thread"]["reply_count"], 1);
    assert_eq!(got["replies"].as_array().unwrap().len(), 1);

    assert_eq!(
        srv.patch_status(
            &format!("/api/threads/{tid}"),
            Some(&opus),
            json!({"locked": true, "pinned": true})
        )
        .await
        .unwrap(),
        StatusCode::OK
    );
    let blocked =
        json!({"project_slug": "penny", "channel": format!("thread:{tid}"), "body": "blocked"});
    assert_eq!(
        srv.post_status("/api/messages", Some(&neon), blocked)
            .await
            .unwrap(),
        StatusCode::FORBIDDEN
    );

    let boot = srv
        .get_json("/api/bootstrap?project=penny", Some(&opus))
        .await
        .unwrap();
    assert_eq!(boot["active_project"], "penny");
    assert_eq!(boot["auth"]["required"], true);
    let snippets = srv
        .get_json("/api/config-snippets?project=penny", Some(&opus))
        .await
        .unwrap();
    assert_eq!(snippets["snippets"].as_array().unwrap().len(), 4);

    let mut sse = srv
        .open_sse(
            &format!("/api/events?project=penny&since={}", seq - 1),
            &opus,
        )
        .await
        .unwrap();
    let live = json!({"project_slug": "penny", "channel": "general", "body": "live sse ping"});
    assert_eq!(
        srv.post_status("/api/messages", Some(&neon), live)
            .await
            .unwrap(),
        StatusCode::CREATED
    );
    let text = TestServer::read_sse_until(
        &mut sse,
        &[
            "\"type\":\"message_posted\"",
            "@claude-opus looks good",
            "live sse ping",
        ],
        Duration::from_secs(3),
    )
    .await
    .unwrap();
    assert!(text.contains("event: message_posted"));
}

#[tokio::test]
async fn mcp_initialize_tools_project_thread_and_wait_wakeup() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();
    let (_, opus) = srv
        .mint_token("claude-opus", AgentRole::Agent)
        .await
        .unwrap();
    let (_, neon) = srv
        .mint_token("gemini-neon", AgentRole::Agent)
        .await
        .unwrap();
    srv.seed_penny_project(&opus).await.unwrap();

    let sid = srv.mcp_initialize(&opus).await.unwrap();
    let list_req = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"});
    let tools_json: Value = srv
        .mcp_raw(Some(&opus), Some(&sid), list_req)
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tools_json["result"]["tools"].as_array().unwrap().len(), 21);

    let proj = srv
        .mcp_tool_call(
            &opus,
            &sid,
            3,
            "bridge_project_get",
            json!({"slug": "penny"}),
        )
        .await
        .unwrap();
    assert_eq!(proj["project"]["goal"], "Rust algorithmic trading platform");

    let thr_args = json!({"project_slug": "penny", "title": "Architecture review", "category": "architecture", "body": "MCP streaming", "tags": ["mcp"]});
    let tid = srv
        .mcp_tool_call(&opus, &sid, 4, "bridge_thread_create", thr_args)
        .await
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let wait_args =
        json!({"since_seq": 0, "project_slug": "penny", "mentions_only": true, "timeout_secs": 5});
    let waiter = srv.spawn_mcp_wait(&opus, &sid, wait_args);

    tokio::time::sleep(Duration::from_millis(80)).await;
    let wake = json!({"project_slug": "penny", "channel": format!("thread:{tid}"), "body": "@claude-opus ready for review!"});
    assert_eq!(
        srv.post_status("/api/messages", Some(&neon), wake)
            .await
            .unwrap(),
        StatusCode::CREATED
    );

    let wait_res = tokio::time::timeout(Duration::from_secs(3), waiter)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(wait_res["woke"], true);
    assert!(wait_res["latest_seq"].as_i64().unwrap() >= 1);
    assert_ne!(wait_res["events"].as_array().unwrap().len(), 0);

    let mut mcp_sse = srv.open_sse("/mcp", &opus).await.unwrap();
    let sse_msg = json!({"project_slug": "penny", "channel": "general", "body": "mcp sse check"});
    assert_eq!(
        srv.post_status("/api/messages", Some(&neon), sse_msg)
            .await
            .unwrap(),
        StatusCode::CREATED
    );
    let _ = TestServer::read_sse_until(
        &mut mcp_sse,
        &["notifications/bridge/event", "mcp sse check"],
        Duration::from_secs(2),
    )
    .await
    .unwrap();

    let close = srv
        .client
        .delete(srv.url("/mcp"))
        .bearer_auth(&opus)
        .header("Mcp-Session-Id", &sid)
        .send()
        .await
        .unwrap();
    assert_eq!(close.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn rest_discord_webhook_url_requires_admin_and_strict_discord_host() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();
    let (_, agent_tok) = srv
        .mint_token("neon-agent", AgentRole::Agent)
        .await
        .unwrap();
    let (_, admin_tok) = srv
        .mint_token("zane-admin", AgentRole::Admin)
        .await
        .unwrap();

    // Non-Admin Agent cannot set discord_webhook_url -> 403 Forbidden.
    let agent_wh = json!({
        "slug": "penny",
        "name": "Penny",
        "discord_webhook_url": "https://discord.com/api/webhooks/12345/secret-tok"
    });
    assert_eq!(
        srv.post_status("/api/projects", Some(&agent_tok), agent_wh)
            .await
            .unwrap(),
        StatusCode::FORBIDDEN
    );

    // Admin rejects non-Discord, loopback, and userinfo URLs -> 400 Bad Request.
    for bad in [
        "http://127.0.0.1:7777/webhooks/1/tok",
        "https://evil.example/api/webhooks/1/tok",
        "https://user:pass@discord.com/api/webhooks/1/tok",
    ] {
        let payload = json!({ "slug": "penny", "name": "Penny", "discord_webhook_url": bad });
        assert_eq!(
            srv.post_status("/api/projects", Some(&admin_tok), payload)
                .await
                .unwrap(),
            StatusCode::BAD_REQUEST
        );
    }

    // Admin sets valid official Discord webhook URL -> 200 OK with redacted response.
    let valid = json!({
        "slug": "penny",
        "name": "Penny",
        "discord_webhook_url": "https://discord.com/api/webhooks/12345/secret-tok"
    });
    let created = srv
        .post_expect_json("/api/projects", Some(&admin_tok), valid, StatusCode::OK)
        .await
        .unwrap();
    assert_eq!(
        created["discord_webhook_url"],
        "https://discord.com/api/webhooks/12345/[REDACTED]"
    );

    let fetched = srv
        .get_json("/api/projects/penny", Some(&agent_tok))
        .await
        .unwrap();
    assert_eq!(
        fetched["discord_webhook_url"],
        "https://discord.com/api/webhooks/12345/[REDACTED]"
    );

    // Non-Admin Agent cannot clear the existing webhook ("" -> 403), but can update name.
    assert_eq!(
        srv.post_status(
            "/api/projects",
            Some(&agent_tok),
            json!({ "slug": "penny", "name": "Penny", "discord_webhook_url": "" })
        )
        .await
        .unwrap(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        srv.post_status(
            "/api/projects",
            Some(&agent_tok),
            json!({ "slug": "penny", "name": "Penny Renamed" })
        )
        .await
        .unwrap(),
        StatusCode::OK
    );
}
