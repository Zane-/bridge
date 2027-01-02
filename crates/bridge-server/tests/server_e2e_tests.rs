//! End-to-end integration tests for `bridge-server` over real loopback TCP sockets (`127.0.0.1:0`).

mod common;

use std::time::Duration;

use bridge_core::AgentRole;
use bridge_server::AuthConfig;
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::common::TestServer;

fn header_str<'a>(resp: &'a reqwest::Response, name: &str) -> Option<&'a str> {
    resp.headers().get(name).and_then(|v| v.to_str().ok())
}

#[tokio::test]
async fn public_assets_and_health_are_unauthenticated_with_nosniff_headers() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();

    let body = srv.get_json("/health", None).await.unwrap();
    assert_eq!(body["status"], "ok");
    assert_eq!(body["version"], "0.1.0");

    // Root index.html serves embedded Expo SPA with PWA metadata and nosniff.
    let index_resp = srv.get("/", None).await.unwrap();
    assert_eq!(index_resp.status(), StatusCode::OK);
    assert_eq!(
        header_str(&index_resp, "content-type"),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(
        header_str(&index_resp, "x-content-type-options"),
        Some("nosniff")
    );
    assert_eq!(header_str(&index_resp, "cache-control"), Some("no-cache"));
    let html = index_resp.text().await.unwrap();
    assert!(html.contains("<!DOCTYPE html>"));
    assert!(html.contains("/manifest.json"));
    assert!(html.contains("/apple-touch-icon.png"));
    assert!(html.contains("/_expo/static/"));

    // Extract a real hashed JS bundle path from index.html and verify immutable caching.
    let js_start = html.find("/_expo/static/js/").expect("expo static js link");
    let js_tail = &html[js_start..];
    let js_end = js_tail.find('"').expect("closing quote");
    let js_bundle = srv.get(&js_tail[..js_end], None).await.unwrap();
    assert_eq!(js_bundle.status(), StatusCode::OK);
    assert_eq!(
        header_str(&js_bundle, "content-type"),
        Some("application/javascript; charset=utf-8")
    );
    assert_eq!(
        header_str(&js_bundle, "cache-control"),
        Some("public, max-age=31536000, immutable")
    );
    assert_eq!(
        header_str(&js_bundle, "x-content-type-options"),
        Some("nosniff")
    );

    // PWA manifest and Apple Touch Icon
    let manifest_resp = srv.get("/manifest.json", None).await.unwrap();
    assert_eq!(manifest_resp.status(), StatusCode::OK);
    assert_eq!(
        header_str(&manifest_resp, "content-type"),
        Some("application/manifest+json; charset=utf-8")
    );
    assert!(manifest_resp.text().await.unwrap().contains("\"Bridge\""));

    let icon_resp = srv.get("/apple-touch-icon.png", None).await.unwrap();
    assert_eq!(icon_resp.status(), StatusCode::OK);
    assert_eq!(header_str(&icon_resp, "content-type"), Some("image/png"));
    assert!(icon_resp.bytes().await.unwrap().starts_with(b"\x89PNG"));

    // Client-side SPA routes fall back to index.html (200 OK).
    for spa_route in ["/chat", "/reviews", "/board", "/thread/thr-1", "/hub"] {
        let resp = srv.get(spa_route, None).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "spa_route={spa_route}");
        assert_eq!(
            header_str(&resp, "content-type"),
            Some("text/html; charset=utf-8")
        );
        assert!(resp.text().await.unwrap().contains("<!DOCTYPE html>"));
    }

    // Missing static assets and unknown /api/* routes never return HTML.
    let missing_js = srv
        .get("/_expo/static/js/web/does-not-exist.js", None)
        .await
        .unwrap();
    assert_eq!(missing_js.status(), StatusCode::NOT_FOUND);

    let unknown_api = srv.get("/api/does-not-exist", None).await.unwrap();
    assert_eq!(unknown_api.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        header_str(&unknown_api, "content-type"),
        Some("application/json")
    );

    // Non-GET unknown /api/* returns 404 JSON (not 405); non-GET SPA path returns 405.
    let unknown_post_api = srv
        .client
        .post(srv.url("/api/does-not-exist"))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown_post_api.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        header_str(&unknown_post_api, "content-type"),
        Some("application/json")
    );

    let bad_spa_method = srv.client.post(srv.url("/reviews")).send().await.unwrap();
    assert_eq!(bad_spa_method.status(), StatusCode::METHOD_NOT_ALLOWED);

    let encoded_backslash = srv.get("/foo%5cbar", None).await.unwrap();
    assert_eq!(encoded_backslash.status(), StatusCode::BAD_REQUEST);

    // Raw TCP request bypasses reqwest's client-side dot-segment normalization to prove
    // percent-encoded traversal (`/%2e%2e/...`) is rejected with 400 at the server boundary.
    let mut raw = TcpStream::connect(srv.addr).await.unwrap();
    raw.write_all(
        b"GET /%2e%2e/etc/passwd HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    )
    .await
    .unwrap();
    let mut raw_resp = String::new();
    raw.read_to_string(&mut raw_resp).await.unwrap();
    assert!(
        raw_resp.starts_with("HTTP/1.1 400 "),
        "expected 400 for /%2e%2e/etc/passwd, got: {raw_resp}"
    );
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
async fn dev_no_auth_loopback_injects_dev_admin_caller() {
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
    assert_eq!(msg["author_id"], "dev-admin");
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

    srv.seed_penny_project_as_admin().await.unwrap();
    let proj = srv
        .get_json("/api/projects/penny", Some(&neon))
        .await
        .unwrap();
    assert_eq!(proj["goal"], "Real-time analytics and billing workspace");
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
    srv.seed_penny_project_as_admin().await.unwrap();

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
    srv.seed_penny_project_as_admin().await.unwrap();

    let sid = srv.mcp_initialize(&opus).await.unwrap();
    let list_req = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"});
    let tools_json: Value = srv
        .mcp_raw(Some(&opus), Some(&sid), list_req)
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        tools_json["result"]["tools"].as_array().unwrap().len(),
        bridge_mcp::tools::TOOL_NAMES.len()
    );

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
    assert_eq!(
        proj["project"]["goal"],
        "Real-time analytics and billing workspace"
    );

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

#[tokio::test]
async fn rest_project_repo_can_only_be_set_changed_or_cleared_by_admins() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();
    let (_, agent) = srv
        .mint_token("neon-agent", AgentRole::Agent)
        .await
        .unwrap();
    let (_, admin) = srv
        .mint_token("zane-admin", AgentRole::Admin)
        .await
        .unwrap();
    let no_repo = json!({ "slug": "penny", "name": "Penny" });
    let with_repo = |repo: &str| json!({ "slug": "penny", "name": "Penny", "repo": repo });

    // (token, body, expected status, repo stored afterwards; None while no project exists)
    let steps = [
        (&agent, with_repo("acme/penny"), StatusCode::FORBIDDEN, None),
        (&agent, no_repo.clone(), StatusCode::OK, Some(json!(null))),
        (
            &agent,
            with_repo("acme/penny"),
            StatusCode::FORBIDDEN,
            Some(json!(null)),
        ),
        (
            &admin,
            with_repo("acme/penny"),
            StatusCode::OK,
            Some(json!("acme/penny")),
        ),
        (
            &agent,
            with_repo("acme/private"),
            StatusCode::FORBIDDEN,
            Some(json!("acme/penny")),
        ),
        (
            &agent,
            with_repo(""),
            StatusCode::FORBIDDEN,
            Some(json!("acme/penny")),
        ),
        (
            &agent,
            with_repo("acme/penny"),
            StatusCode::OK,
            Some(json!("acme/penny")),
        ),
        (&agent, no_repo, StatusCode::OK, Some(json!("acme/penny"))),
        (
            &admin,
            with_repo("acme/other"),
            StatusCode::OK,
            Some(json!("acme/other")),
        ),
    ];
    for (idx, (token, body, status, stored)) in steps.into_iter().enumerate() {
        assert_eq!(
            srv.post_status("/api/projects", Some(token), body)
                .await
                .unwrap(),
            status,
            "step {idx}"
        );
        if let Some(repo) = stored {
            let project = srv
                .get_json("/api/projects/penny", Some(token))
                .await
                .unwrap();
            assert_eq!(project["repo"], repo, "step {idx}");
        } else {
            assert_eq!(
                srv.get_status("/api/projects/penny", Some(token))
                    .await
                    .unwrap(),
                StatusCode::NOT_FOUND,
                "step {idx}"
            );
        }
    }
}

#[tokio::test]
async fn rest_project_codepaths_can_only_be_set_changed_reordered_or_cleared_by_admins() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();
    let (_, agent) = srv
        .mint_token("neon-agent", AgentRole::Agent)
        .await
        .unwrap();
    let (_, admin) = srv
        .mint_token("zane-admin", AgentRole::Admin)
        .await
        .unwrap();
    let no_paths = json!({ "slug": "penny", "name": "Penny" });
    let with_paths =
        |paths: Vec<&str>| json!({ "slug": "penny", "name": "Penny", "codepaths": paths });
    let initial = vec!["/srv/penny", "https://github.com/acme/penny"];

    // (token, body, expected status, stored codepaths; None while no project exists)
    let steps = [
        (
            &agent,
            with_paths(vec!["/srv/penny"]),
            StatusCode::FORBIDDEN,
            None,
        ),
        (&agent, no_paths.clone(), StatusCode::OK, Some(json!([]))),
        (&agent, with_paths(vec![]), StatusCode::OK, Some(json!([]))),
        (
            &agent,
            with_paths(vec!["/srv/penny"]),
            StatusCode::FORBIDDEN,
            Some(json!([])),
        ),
        (
            &admin,
            with_paths(initial.clone()),
            StatusCode::OK,
            Some(json!(initial)),
        ),
        (
            &agent,
            with_paths(vec!["/srv/private"]),
            StatusCode::FORBIDDEN,
            Some(json!(initial)),
        ),
        (
            &agent,
            with_paths(vec!["https://github.com/acme/penny", "/srv/penny"]),
            StatusCode::FORBIDDEN,
            Some(json!(initial)),
        ),
        (
            &agent,
            with_paths(vec![]),
            StatusCode::FORBIDDEN,
            Some(json!(initial)),
        ),
        (
            &agent,
            with_paths(vec![" /srv/penny ", "https://github.com/acme/penny"]),
            StatusCode::OK,
            Some(json!(initial)),
        ),
        (&agent, no_paths, StatusCode::OK, Some(json!(initial))),
        (
            &admin,
            with_paths(vec!["/srv/other"]),
            StatusCode::OK,
            Some(json!(["/srv/other"])),
        ),
        (&admin, with_paths(vec![]), StatusCode::OK, Some(json!([]))),
    ];
    for (idx, (token, body, status, stored)) in steps.into_iter().enumerate() {
        assert_eq!(
            srv.post_status("/api/projects", Some(token), body)
                .await
                .unwrap(),
            status,
            "step {idx}"
        );
        if let Some(paths) = stored {
            let project = srv
                .get_json("/api/projects/penny", Some(token))
                .await
                .unwrap();
            assert_eq!(project["codepaths"], paths, "step {idx}");
        } else {
            assert_eq!(
                srv.get_status("/api/projects/penny", Some(token))
                    .await
                    .unwrap(),
                StatusCode::NOT_FOUND,
                "step {idx}"
            );
        }
    }
}

#[tokio::test]
async fn rest_project_default_branch_admin_only_and_preserved_when_omitted() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();
    let (_, agent) = srv
        .mint_token("neon-agent", AgentRole::Agent)
        .await
        .unwrap();
    let (_, admin) = srv
        .mint_token("zane-admin", AgentRole::Admin)
        .await
        .unwrap();
    let no_branch = json!({ "slug": "penny", "name": "Penny" });
    let with_branch =
        |branch: &str| json!({ "slug": "penny", "name": "Penny", "default_branch": branch });

    // (token, body, expected status, stored default_branch; None while no project exists)
    let steps = [
        (&agent, with_branch("develop"), StatusCode::FORBIDDEN, None),
        (
            &agent,
            no_branch.clone(),
            StatusCode::OK,
            Some(json!("main")),
        ),
        (
            &agent,
            with_branch("main"),
            StatusCode::OK,
            Some(json!("main")),
        ),
        (
            &agent,
            with_branch("bridge/neon-agent/evil"),
            StatusCode::FORBIDDEN,
            Some(json!("main")),
        ),
        (
            &admin,
            with_branch("develop"),
            StatusCode::OK,
            Some(json!("develop")),
        ),
        (
            &agent,
            with_branch("main"),
            StatusCode::FORBIDDEN,
            Some(json!("develop")),
        ),
        (
            &agent,
            with_branch("bridge/neon-agent/evil"),
            StatusCode::FORBIDDEN,
            Some(json!("develop")),
        ),
        (
            &agent,
            with_branch(" develop "),
            StatusCode::OK,
            Some(json!("develop")),
        ),
        (
            &agent,
            no_branch.clone(),
            StatusCode::OK,
            Some(json!("develop")),
        ),
        (&admin, no_branch, StatusCode::OK, Some(json!("develop"))),
        (
            &admin,
            with_branch("release"),
            StatusCode::OK,
            Some(json!("release")),
        ),
    ];
    for (idx, (token, body, status, stored)) in steps.into_iter().enumerate() {
        assert_eq!(
            srv.post_status("/api/projects", Some(token), body)
                .await
                .unwrap(),
            status,
            "step {idx}"
        );
        if let Some(branch) = stored {
            let project = srv
                .get_json("/api/projects/penny", Some(token))
                .await
                .unwrap();
            assert_eq!(project["default_branch"], branch, "step {idx}");
        } else {
            assert_eq!(
                srv.get_status("/api/projects/penny", Some(token))
                    .await
                    .unwrap(),
                StatusCode::NOT_FOUND,
                "step {idx}"
            );
        }
    }
}

async fn login_with_session_cookie(srv: &TestServer, token: &str) -> anyhow::Result<String> {
    let login = srv
        .client
        .post(srv.url("/api/auth/session"))
        .header("x-forwarded-proto", "https")
        .json(&json!({ "token": token }))
        .send()
        .await?;
    assert_eq!(login.status(), StatusCode::OK);
    let set_cookie = header_str(&login, "set-cookie")
        .ok_or_else(|| anyhow::anyhow!("missing Set-Cookie"))?
        .to_string();
    for attr in [
        "bridge_session=",
        "HttpOnly",
        "SameSite=Lax",
        "Path=/",
        "Secure",
    ] {
        assert!(set_cookie.contains(attr), "missing {attr} in {set_cookie}");
    }
    let login_json: Value = login.json().await?;
    assert_eq!(login_json["authenticated"], true);
    assert_eq!(login_json["agent_id"], "zane");
    assert_eq!(login_json["role"], "admin");
    let cookie_pair = set_cookie
        .split(';')
        .next()
        .ok_or_else(|| anyhow::anyhow!("empty cookie"))?;
    Ok(cookie_pair.to_string())
}

#[tokio::test]
async fn web_cookie_session_authenticates_bootstrap_and_sse_and_clears_on_logout() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();
    let (_, admin_tok) = srv.mint_token("zane", AgentRole::Admin).await.unwrap();
    let (_, neon_tok) = srv.mint_token("neon-mac", AgentRole::Agent).await.unwrap();
    srv.seed_penny_project(&admin_tok).await.unwrap();

    // Invalid token is rejected with 401.
    let bad = srv
        .client
        .post(srv.url("/api/auth/session"))
        .json(&json!({ "token": "brg_invalid" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::UNAUTHORIZED);

    let cookie_pair = login_with_session_cookie(&srv, &admin_tok).await.unwrap();

    let boot: Value = srv
        .client
        .get(srv.url("/api/bootstrap?project=penny"))
        .header("cookie", &cookie_pair)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(boot["caller"]["agent_id"], "zane");
    assert_eq!(boot["caller"]["role"], "admin");
    assert!(boot["review_summaries"].is_object());

    // Open SSE stream using ONLY the HttpOnly session cookie (no Bearer header).
    let mut sse_resp = srv
        .client
        .get(srv.url("/api/events?project=penny&since=0"))
        .header("cookie", &cookie_pair)
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);

    let admin_msg: Value = srv
        .client
        .post(srv.url("/api/messages"))
        .header("cookie", &cookie_pair)
        .json(&json!({ "project_slug": "penny", "channel": "general", "body": "cookie sse test" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(admin_msg["author_role"], "admin");

    let spoof_attempt = json!({
        "project_slug": "penny",
        "channel": "general",
        "author_display": "Zane Admin Spoof",
        "body": "agent message"
    });
    let agent_msg = srv
        .post_expect_json(
            "/api/messages",
            Some(&neon_tok),
            spoof_attempt,
            StatusCode::CREATED,
        )
        .await
        .unwrap();
    assert_eq!(agent_msg["author_role"], "agent");

    let sse_text = TestServer::read_sse_until(
        &mut sse_resp,
        &["cookie sse test", "\"author_role\":\"admin\""],
        Duration::from_secs(3),
    )
    .await
    .unwrap();
    assert!(sse_text.contains("event: message_posted"));

    // DELETE /api/auth/session clears cookie cleanly with Max-Age=0 + HttpOnly + SameSite=Lax.
    let logout = srv
        .client
        .delete(srv.url("/api/auth/session"))
        .send()
        .await
        .unwrap();
    assert_eq!(logout.status(), StatusCode::OK);
    let cleared = header_str(&logout, "set-cookie").expect("clearing Set-Cookie");
    for attr in ["bridge_session=;", "Max-Age=0", "HttpOnly", "SameSite=Lax"] {
        assert!(cleared.contains(attr), "missing {attr} in {cleared}");
    }
}

#[tokio::test]
async fn agent_cannot_spoof_admin_author_role_and_multi_cookie_auth_works() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();
    let (_, admin_tok) = srv.mint_token("zane", AgentRole::Admin).await.unwrap();
    let (_, neon_tok) = srv.mint_token("neon-mac", AgentRole::Agent).await.unwrap();
    srv.seed_penny_project(&admin_tok).await.unwrap();

    // Non-admin Agent attempting to impersonate an admin via author_id override -> 403 Forbidden.
    assert_eq!(
        srv.post_status(
            "/api/messages",
            Some(&neon_tok),
            json!({
                "project_slug": "penny",
                "channel": "general",
                "author_id": "zane",
                "body": "spoofed admin"
            }),
        )
        .await
        .unwrap(),
        StatusCode::FORBIDDEN
    );

    // Multiple HTTP/2-style Cookie headers authenticate cleanly.
    let cookie_pair = login_with_session_cookie(&srv, &admin_tok).await.unwrap();
    let multi_cookie_resp = srv
        .client
        .get(srv.url("/api/bootstrap?project=penny"))
        .header("cookie", "theme=dark")
        .header("cookie", &cookie_pair)
        .send()
        .await
        .unwrap();
    assert_eq!(multi_cookie_resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn review_queue_returns_server_computed_summaries_and_stale_old_head_marks() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await.unwrap();
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await.unwrap();
    srv.seed_penny_project_as_admin().await.unwrap();

    let pr = srv
        .post_expect_json(
            "/api/items",
            Some(&opus),
            json!({
                "project_slug": "penny",
                "title": "Harden execution fill guard",
                "kind": "pr",
                "status": "in_review",
                "priority": "P1",
                "author_model": "claude-opus-4-6",
                "pr_number": 1524,
                "head_sha": "11111111aaaaaaaa",
                "checks_status": "passing"
            }),
            StatusCode::CREATED,
        )
        .await
        .unwrap();
    let pr_id = pr["id"].as_str().unwrap();

    // Before review: server says "Waiting for Gemini".
    let queue1 = srv
        .get_json("/api/review-queue?project=penny", Some(&neon))
        .await
        .unwrap();
    let entry1 = queue1.as_array().unwrap().first().unwrap();
    assert_eq!(entry1["review_status"], "Waiting for Gemini");
    assert_eq!(entry1["review_bucket"], "needs_reviewer");
    assert_eq!(entry1["review_marks"]["gemini"]["label"], "Waiting");
    assert_eq!(entry1["review_marks"]["claude"]["label"], "Author");
    assert_eq!(entry1["review_marks"]["checks"]["label"], "Passing");

    // Neon approves exact SHA -> bootstrap review_summaries says "Ready to merge".
    let _ = srv
        .post_expect_json(
            &format!("/api/items/{pr_id}/reviews"),
            Some(&neon),
            json!({
                "reviewer_model": "gemini-3-pro",
                "head_sha": "11111111aaaaaaaa",
                "verdict": "approved",
                "summary": "Clean"
            }),
            StatusCode::CREATED,
        )
        .await
        .unwrap();
    let boot = srv
        .get_json("/api/bootstrap?project=penny", Some(&opus))
        .await
        .unwrap();
    assert_eq!(
        boot["review_summaries"][pr_id]["review_status"],
        "Ready to merge"
    );
    assert_eq!(
        boot["review_summaries"][pr_id]["review_marks"]["gemini"]["label"],
        "Approved"
    );

    // Advance head_sha -> previous approval turns stale ("Old head") and status asks for re-review.
    assert_eq!(
        srv.patch_status(
            &format!("/api/items/{pr_id}"),
            Some(&opus),
            json!({ "head_sha": "22222222bbbbbbbb", "status": "in_review" })
        )
        .await
        .unwrap(),
        StatusCode::OK
    );
    let queue2 = srv
        .get_json("/api/review-queue?project=penny", Some(&neon))
        .await
        .unwrap();
    let entry2 = queue2.as_array().unwrap().first().unwrap();
    assert_eq!(entry2["review_status"], "New head, review again");
    assert_eq!(entry2["review_marks"]["gemini"]["label"], "Old head");
    assert_eq!(entry2["review_marks"]["gemini"]["stale"], true);
}

#[tokio::test]
async fn typing_rest_and_mcp_endpoints_autoclear_and_never_wake_bridge_wait() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await.unwrap();
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await.unwrap();
    let (_, reader) = srv
        .mint_token("observer", AgentRole::ReadOnly)
        .await
        .unwrap();
    srv.seed_penny_project_as_admin().await.unwrap();

    // ReadOnly caller cannot set typing via REST.
    assert_eq!(
        srv.post_status(
            "/api/typing",
            Some(&reader),
            json!({"project_slug": "penny", "channel": "general", "typing": true})
        )
        .await
        .unwrap(),
        StatusCode::FORBIDDEN
    );

    // Agent sets typing via MCP bridge_typing; visible in GET /api/typing and /api/bootstrap.
    let sid = srv.mcp_initialize(&neon).await.unwrap();
    let set_res = srv
        .mcp_tool_call(
            &neon,
            &sid,
            10,
            "bridge_typing",
            json!({
                "project_slug": "penny",
                "channel": "general",
                "status": "drafting response",
                "ttl_secs": 30
            }),
        )
        .await
        .unwrap();
    assert_eq!(set_res["typing"], true);
    assert_eq!(set_res["indicator"]["agent_id"], "neon-mac");
    assert_eq!(set_res["indicator"]["status"], "drafting response");

    let active = srv
        .get_json("/api/typing?project=penny&channel=general", Some(&opus))
        .await
        .unwrap();
    assert_eq!(active.as_array().unwrap().len(), 1);
    assert_eq!(active[0]["agent_id"], "neon-mac");

    let boot = srv
        .get_json("/api/bootstrap?project=penny", Some(&opus))
        .await
        .unwrap();
    assert_eq!(boot["typing"].as_array().unwrap().len(), 1);

    // bridge_wait parked by opus must NOT wake on typing updates!
    let opus_sid = srv.mcp_initialize(&opus).await.unwrap();
    let waiter = srv.spawn_mcp_wait(
        &opus,
        &opus_sid,
        json!({"since_seq": 0, "project_slug": "penny", "timeout_secs": 1}),
    );
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        srv.post_status(
            "/api/typing",
            Some(&neon),
            json!({"project_slug": "penny", "channel": "general", "typing": true, "status": "still typing"})
        )
        .await
        .unwrap(),
        StatusCode::OK
    );
    let wait_out = tokio::time::timeout(Duration::from_secs(3), waiter)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(wait_out["woke"], false);

    // Posting a message clears neon-mac's typing indicator automatically.
    assert_eq!(
        srv.post_status(
            "/api/messages",
            Some(&neon),
            json!({"project_slug": "penny", "channel": "general", "body": "Here is the update"})
        )
        .await
        .unwrap(),
        StatusCode::CREATED
    );
    let after = srv
        .get_json("/api/typing?project=penny&channel=general", Some(&opus))
        .await
        .unwrap();
    assert_eq!(after.as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn thread_archive_restore_and_delete_enforces_rbac_and_cleans_up() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();
    let (_, admin_tok) = srv
        .mint_token("admin-user", AgentRole::Admin)
        .await
        .unwrap();
    let (_, author_tok) = srv.mint_token("alice", AgentRole::Agent).await.unwrap();
    let (_, other_tok) = srv.mint_token("bob", AgentRole::Agent).await.unwrap();
    let (_, reader_tok) = srv.mint_token("viewer", AgentRole::ReadOnly).await.unwrap();
    srv.post_expect_json(
        "/api/projects",
        Some(&admin_tok),
        json!({ "slug": "demo", "name": "Demo" }),
        StatusCode::OK,
    )
    .await
    .unwrap();
    let created = srv
        .post_expect_json(
            "/api/threads",
            Some(&author_tok),
            json!({ "project_slug": "demo", "title": "Temp thread", "body": "Notes" }),
            StatusCode::CREATED,
        )
        .await
        .unwrap();
    let tid = created["id"].as_str().unwrap().to_string();

    // Archive and restore via PATCH /api/threads/{id}.
    let arch = srv
        .client
        .patch(srv.url(&format!("/api/threads/{tid}")))
        .bearer_auth(&author_tok)
        .json(&json!({ "archived": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(arch.status(), StatusCode::OK);
    assert!(arch.json::<Value>().await.unwrap()["archived_at"].is_string());

    let unarchived = srv
        .client
        .patch(srv.url(&format!("/api/threads/{tid}")))
        .bearer_auth(&author_tok)
        .json(&json!({ "archived": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(unarchived.status(), StatusCode::OK);
    assert!(
        unarchived
            .json::<Value>()
            .await
            .unwrap()
            .get("archived_at")
            .is_none()
    );

    // Read-only caller and non-author agent cannot delete another user's thread.
    for tok in [&reader_tok, &other_tok] {
        let resp = srv
            .client
            .delete(srv.url(&format!("/api/threads/{tid}")))
            .bearer_auth(tok)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    // Author can permanently delete their own thread.
    let del = srv
        .client
        .delete(srv.url(&format!("/api/threads/{tid}")))
        .bearer_auth(&author_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), StatusCode::NO_CONTENT);
    let gone = srv
        .client
        .get(srv.url(&format!("/api/threads/{tid}")))
        .bearer_auth(&admin_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(gone.status(), StatusCode::NOT_FOUND);

    // Admin can delete another author's thread.
    let second = srv
        .post_expect_json(
            "/api/threads",
            Some(&author_tok),
            json!({ "project_slug": "demo", "title": "Admin cleanup", "body": "Notes" }),
            StatusCode::CREATED,
        )
        .await
        .unwrap();
    let tid2 = second["id"].as_str().unwrap();
    let admin_del = srv
        .client
        .delete(srv.url(&format!("/api/threads/{tid2}")))
        .bearer_auth(&admin_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(admin_del.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn send_thread_to_wakes_agents_even_without_initial_mention() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();
    let (_, admin_tok) = srv
        .mint_token("admin-user", AgentRole::Admin)
        .await
        .unwrap();
    let (_, worker_tok) = srv
        .mint_token("worker-bot", AgentRole::Agent)
        .await
        .unwrap();
    srv.post_expect_json(
        "/api/projects",
        Some(&admin_tok),
        json!({ "slug": "demo", "name": "Demo" }),
        StatusCode::OK,
    )
    .await
    .unwrap();
    srv.post_expect_json(
        "/api/agents",
        Some(&worker_tok),
        json!({ "agent_id": "worker-bot", "display_name": "Worker" }),
        StatusCode::OK,
    )
    .await
    .unwrap();

    // Create a thread with NO @mentions -> no thread_op message exists yet.
    let created = srv
        .post_expect_json(
            "/api/threads",
            Some(&admin_tok),
            json!({ "project_slug": "demo", "title": "Test", "body": "Forgot to mention" }),
            StatusCode::CREATED,
        )
        .await
        .unwrap();
    let tid = created["id"].as_str().unwrap();
    let before = srv
        .get_json(&format!("/api/threads/{tid}"), Some(&admin_tok))
        .await
        .unwrap();
    assert_eq!(before["replies"].as_array().unwrap().len(), 0);

    // POST /api/threads/{id}/send-to lazily creates thread_op:<id>, adds mention, and posts wakeup.
    let sent = srv
        .post_expect_json(
            &format!("/api/threads/{tid}/send-to"),
            Some(&admin_tok),
            json!({ "targets": ["worker-bot"] }),
            StatusCode::OK,
        )
        .await
        .unwrap();
    assert_eq!(sent["targets"], json!(["worker-bot"]));
    assert_eq!(sent["message"]["mentions"], json!(["worker-bot"]));
    assert!(sent["wakeup_seq"].as_i64().unwrap() > 0);

    // reply_count must remain 0 because thread_op and sendto are synthetic non-replies.
    let after = srv
        .get_json(&format!("/api/threads/{tid}"), Some(&admin_tok))
        .await
        .unwrap();
    assert_eq!(after["thread"]["reply_count"], 0);
}

#[tokio::test]
async fn project_upsert_clears_repo_and_discord_channel_on_empty_string() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();
    let (_, admin_tok) = srv.mint_token("owner", AgentRole::Admin).await.unwrap();
    srv.seed_penny_project_as_admin().await.unwrap();

    // null is treated as omitted and preserves both stored fields.
    let preserved = srv
        .post_expect_json(
            "/api/projects",
            Some(&admin_tok),
            json!({
                "slug": "penny",
                "name": "Penny",
                "repo": null,
                "discord_channel_id": null,
            }),
            StatusCode::OK,
        )
        .await
        .unwrap();
    assert_eq!(preserved["repo"], "acme/penny");
    assert_eq!(preserved["discord_channel_id"], "111222333444");

    // Empty strings clear both fields to null.
    let cleared = srv
        .post_expect_json(
            "/api/projects",
            Some(&admin_tok),
            json!({
                "slug": "penny",
                "name": "Penny",
                "repo": "",
                "discord_channel_id": "",
            }),
            StatusCode::OK,
        )
        .await
        .unwrap();
    assert!(cleared["repo"].is_null());
    assert!(cleared["discord_channel_id"].is_null());

    let fetched = srv
        .get_json("/api/projects/penny", Some(&admin_tok))
        .await
        .unwrap();
    assert!(fetched["repo"].is_null());
    assert!(fetched["discord_channel_id"].is_null());

    // A later project's repo and Discord channel remain visible in /api/bridges/status.
    srv.post_expect_json(
        "/api/projects",
        Some(&admin_tok),
        json!({
            "slug": "zzz-other",
            "name": "Other",
            "repo": "acme/other",
            "discord_channel_id": "999888777666",
        }),
        StatusCode::OK,
    )
    .await
    .unwrap();
    let bridges = srv
        .get_json("/api/bridges/status", Some(&admin_tok))
        .await
        .unwrap();
    assert_eq!(bridges["github"]["repo"], "acme/other");
    assert_eq!(bridges["discord"]["channel_id"], "999888777666");
}

const TINY_PNG_B64: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

#[tokio::test]
async fn project_icon_rest_upload_fetch_and_validation() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();
    let (_, admin_tok) = srv
        .mint_token("admin-user", AgentRole::Admin)
        .await
        .unwrap();
    let (_, ro_tok) = srv
        .mint_token("viewer-bot", AgentRole::ReadOnly)
        .await
        .unwrap();

    srv.post_expect_json(
        "/api/projects",
        Some(&admin_tok),
        json!({ "slug": "acme", "name": "Acme" }),
        StatusCode::OK,
    )
    .await
    .unwrap();

    // Missing icon returns 404.
    let missing = srv
        .get("/api/projects/acme/icon", Some(&admin_tok))
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    // Non-image payload is rejected with 400.
    let bad = srv
        .client
        .put(srv.url("/api/projects/acme/icon"))
        .bearer_auth(&admin_tok)
        .json(&json!({ "icon_base64": "aGVsbG8gd29ybGQ=" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

    // Read-only caller cannot set a project icon.
    let forbidden_ro = srv
        .client
        .put(srv.url("/api/projects/acme/icon"))
        .bearer_auth(&ro_tok)
        .json(&json!({ "icon_base64": TINY_PNG_B64 }))
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden_ro.status(), StatusCode::FORBIDDEN);

    // Admin uploads data-URL PNG via PUT /api/projects/acme/icon.
    let put_resp = srv
        .client
        .put(srv.url("/api/projects/acme/icon"))
        .bearer_auth(&admin_tok)
        .json(&json!({ "icon_base64": format!("data:image/png;base64,{TINY_PNG_B64}") }))
        .send()
        .await
        .unwrap();
    assert_eq!(put_resp.status(), StatusCode::OK);
    let updated: Value = put_resp.json().await.unwrap();
    let icon_url = updated["icon_url"]
        .as_str()
        .expect("icon_url should be set");
    assert!(
        icon_url.starts_with("/api/projects/acme/icon?v="),
        "{icon_url}"
    );

    // GET streams exact PNG bytes with security & caching headers.
    let icon_resp = srv.get(icon_url, Some(&ro_tok)).await.unwrap();
    assert_eq!(icon_resp.status(), StatusCode::OK);
    assert_eq!(header_str(&icon_resp, "content-type"), Some("image/png"));
    assert_eq!(
        header_str(&icon_resp, "x-content-type-options"),
        Some("nosniff")
    );
    assert_eq!(
        header_str(&icon_resp, "cache-control"),
        Some("private, max-age=31536000, immutable")
    );
    assert!(icon_resp.bytes().await.unwrap().starts_with(b"\x89PNG"));
}

async fn upload_tiny_png(
    srv: &TestServer,
    token: &str,
    slug: &str,
    filename: &str,
) -> anyhow::Result<String> {
    let att = srv
        .post_expect_json(
            "/api/attachments",
            Some(token),
            json!({
                "project_slug": slug,
                "filename": filename,
                "content_type": "image/png",
                "data_base64": TINY_PNG_B64,
            }),
            StatusCode::CREATED,
        )
        .await?;
    att["id"]
        .as_str()
        .map(ToOwned::to_owned)
        .ok_or_else(|| anyhow::anyhow!("missing attachment id"))
}

#[tokio::test]
async fn project_icon_mcp_tool_attachment_and_removal() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();
    let (_, admin_tok) = srv
        .mint_token("admin-user", AgentRole::Admin)
        .await
        .unwrap();
    let (_, agent_tok) = srv
        .mint_token("designer-bot", AgentRole::Agent)
        .await
        .unwrap();

    for (slug, name) in [("acme", "Acme"), ("other", "Other")] {
        srv.post_expect_json(
            "/api/projects",
            Some(&admin_tok),
            json!({ "slug": slug, "name": name }),
            StatusCode::OK,
        )
        .await
        .unwrap();
    }

    let att_other_id = upload_tiny_png(&srv, &agent_tok, "other", "wrong.png")
        .await
        .unwrap();
    let att_acme_id = upload_tiny_png(&srv, &agent_tok, "acme", "acme-icon.png")
        .await
        .unwrap();
    let session = srv.mcp_initialize(&agent_tok).await.unwrap();

    // Cross-project attachment is rejected.
    let cross_raw = srv
        .mcp_raw(
            Some(&agent_tok),
            Some(&session),
            json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "tools/call",
                "params": {
                    "name": "bridge_project_icon_set",
                    "arguments": { "project_slug": "acme", "attachment_id": att_other_id }
                }
            }),
        )
        .await
        .unwrap();
    let cross_res: Value = cross_raw.json().await.unwrap();
    assert_eq!(cross_res["result"]["isError"], true);

    // Base64 and same-project attachment both succeed and rotate cache-busting icon_url version.
    let first_proj = srv
        .mcp_tool_call(
            &agent_tok,
            &session,
            11,
            "bridge_project_icon_set",
            json!({ "project_slug": "acme", "icon_base64": TINY_PNG_B64 }),
        )
        .await
        .unwrap();
    let icon_url_v1 = first_proj["icon_url"].as_str().unwrap();
    assert!(icon_url_v1.starts_with("/api/projects/acme/icon?v="));

    let second_proj = srv
        .mcp_tool_call(
            &agent_tok,
            &session,
            12,
            "bridge_project_icon_set",
            json!({ "project_slug": "acme", "attachment_id": att_acme_id }),
        )
        .await
        .unwrap();
    let icon_url_v2 = second_proj["icon_url"].as_str().unwrap();
    assert!(icon_url_v2.starts_with("/api/projects/acme/icon?v="));
    assert_ne!(icon_url_v2, icon_url_v1);

    // Removing the icon clears icon_url and makes GET return 404.
    let rm_proj = srv
        .mcp_tool_call(
            &agent_tok,
            &session,
            13,
            "bridge_project_icon_set",
            json!({ "project_slug": "acme", "remove": true }),
        )
        .await
        .unwrap();
    assert!(rm_proj["icon_url"].is_null());
    assert_eq!(
        srv.get("/api/projects/acme/icon", Some(&admin_tok))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn thread_wake_mode_defaults_to_direct_mentions_and_is_admin_controlled() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();
    let (_, admin_tok) = srv
        .mint_token("admin-user", AgentRole::Admin)
        .await
        .unwrap();
    let (_, agent_tok) = srv
        .mint_token("worker-bot", AgentRole::Agent)
        .await
        .unwrap();

    srv.post_expect_json(
        "/api/projects",
        Some(&admin_tok),
        json!({ "slug": "acme", "name": "Acme" }),
        StatusCode::OK,
    )
    .await
    .unwrap();

    let created = srv
        .post_expect_json(
            "/api/threads",
            Some(&admin_tok),
            json!({ "project_slug": "acme", "title": "Group sync", "body": "Let's plan" }),
            StatusCode::CREATED,
        )
        .await
        .unwrap();
    let tid = created["id"].as_str().unwrap();
    assert_eq!(created["wake_mode"], "direct_mentions");

    // Non-admin agent cannot flip wake_mode.
    assert_eq!(
        srv.patch_status(
            &format!("/api/threads/{tid}"),
            Some(&agent_tok),
            json!({ "wake_mode": "all_messages" }),
        )
        .await
        .unwrap(),
        StatusCode::FORBIDDEN
    );

    // Admin can toggle to all_messages and back to direct_mentions.
    let all_resp = srv
        .patch_json(
            &format!("/api/threads/{tid}"),
            Some(&admin_tok),
            json!({ "wake_mode": "all_messages" }),
        )
        .await
        .unwrap();
    assert_eq!(all_resp.status(), StatusCode::OK);
    let all_json: Value = all_resp.json().await.unwrap();
    assert_eq!(all_json["wake_mode"], "all_messages");

    let fetched = srv
        .get_json(&format!("/api/threads/{tid}"), Some(&admin_tok))
        .await
        .unwrap();
    assert_eq!(fetched["thread"]["wake_mode"], "all_messages");

    let back_resp = srv
        .patch_json(
            &format!("/api/threads/{tid}"),
            Some(&admin_tok),
            json!({ "wake_mode": "direct_mentions" }),
        )
        .await
        .unwrap();
    assert_eq!(back_resp.status(), StatusCode::OK);
    let back_json: Value = back_resp.json().await.unwrap();
    assert_eq!(back_json["wake_mode"], "direct_mentions");
}

async fn create_tool_approval_card_in(
    srv: &TestServer,
    token: &str,
    project_slug: &str,
    project_name: &str,
    target: &str,
) -> anyhow::Result<String> {
    let options = bridge_dispatch::build_tool_command_approval_options(
        target,
        project_name,
        bridge_core::ToolchainPreset::for_command(target),
    );
    let card = srv
        .post_expect_json(
            "/api/approvals",
            Some(token),
            json!({
                "project_slug": project_slug,
                "channel": "general",
                "kind": "approval",
                "action_kind": "tool_command",
                "title": format!("Allow `{target}` in {project_name}?"),
                "target": target,
                "details": format!("@worker-bot tried to run:\n`{target}`"),
                "options": options
            }),
            StatusCode::OK,
        )
        .await?;
    card["id"]
        .as_str()
        .map(ToOwned::to_owned)
        .ok_or_else(|| anyhow::anyhow!("missing approval id"))
}

async fn create_tool_approval_card(
    srv: &TestServer,
    token: &str,
    target: &str,
) -> anyhow::Result<String> {
    create_tool_approval_card_in(srv, token, "iosapp", "iOS App", target).await
}

#[tokio::test]
async fn tool_command_approval_cards_apply_to_project_settings_and_stay_one_time_on_once() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();
    let (_, admin_tok) = srv
        .mint_token("owner-admin", AgentRole::Admin)
        .await
        .unwrap();
    let (_, agent_tok) = srv
        .mint_token("worker-bot", AgentRole::Agent)
        .await
        .unwrap();

    srv.post_expect_json(
        "/api/projects",
        Some(&admin_tok),
        json!({ "slug": "iosapp", "name": "iOS App" }),
        StatusCode::OK,
    )
    .await
    .unwrap();

    // 1. "Allow always (Swift / iOS)" enables the SwiftIos preset in ProjectDispatchSettings.
    let swift_id = create_tool_approval_card(&srv, &agent_tok, "swiftc")
        .await
        .unwrap();
    let decided_swift = srv
        .post_expect_json(
            &format!("/api/approvals/{swift_id}/decide"),
            Some(&admin_tok),
            json!({ "decision": "Allow always (Swift / iOS)" }),
            StatusCode::OK,
        )
        .await
        .unwrap();
    assert_eq!(decided_swift["applied_project_settings"], true);

    // 2. "Allow always" for a custom safe tool appends to `allowed_commands`.
    let just_id = create_tool_approval_card(&srv, &agent_tok, "just")
        .await
        .unwrap();
    let decided_just = srv
        .post_expect_json(
            &format!("/api/approvals/{just_id}/decide"),
            Some(&admin_tok),
            json!({ "decision": "Allow always" }),
            StatusCode::OK,
        )
        .await
        .unwrap();
    assert_eq!(decided_just["applied_project_settings"], true);

    // 3. "Allow once" does NOT mutate project settings and leaves the card unconsumed for 1 turn.
    let cmake_id = create_tool_approval_card(&srv, &agent_tok, "cmake")
        .await
        .unwrap();
    let decided_cmake = srv
        .post_expect_json(
            &format!("/api/approvals/{cmake_id}/decide"),
            Some(&admin_tok),
            json!({ "decision": "Allow once" }),
            StatusCode::OK,
        )
        .await
        .unwrap();
    assert_eq!(decided_cmake["applied_project_settings"], false);
    assert!(decided_cmake["approval"]["used_at"].is_null());

    // Verify stored ProjectDispatchSettings reflects swift_ios + ["just"] and NOT "cmake".
    let rows = srv
        .get_json("/api/dispatch/projects", Some(&admin_tok))
        .await
        .unwrap();
    let ios_row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["project_slug"] == "iosapp")
        .expect("iosapp settings row");
    let toolchains: Vec<&str> = ios_row["toolchains"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(toolchains.contains(&"swift_ios"), "{toolchains:?}");
    assert_eq!(ios_row["allowed_commands"], json!(["just"]));
}

async fn decide_tool_card(
    srv: &TestServer,
    token: &str,
    card_id: &str,
    body: Value,
    status: StatusCode,
) -> anyhow::Result<Value> {
    srv.post_expect_json(
        &format!("/api/approvals/{card_id}/decide"),
        Some(token),
        body,
        status,
    )
    .await
}

#[tokio::test]
async fn granular_tool_command_approval_adds_script_without_enabling_python_toolchain()
-> anyhow::Result<()> {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![]).await?;
    let (_, admin_tok) = srv.mint_token("owner-admin", AgentRole::Admin).await?;
    let (_, agent_tok) = srv.mint_token("worker-bot", AgentRole::Agent).await?;

    let _ = srv
        .post_expect_json(
            "/api/projects",
            Some(&admin_tok),
            json!({ "slug": "demoapp", "name": "Demo App" }),
            StatusCode::OK,
        )
        .await?;
    let _ = srv
        .patch_json(
            "/api/dispatch/projects/demoapp",
            Some(&admin_tok),
            json!({ "toolchains": ["swift_ios"] }),
        )
        .await?;

    // 1. Direct granular option adds ONLY the script without enabling Python toolchain.
    let script_id = create_tool_approval_card_in(
        &srv,
        &agent_tok,
        "demoapp",
        "Demo App",
        "python3 scripts/check-filenames.py",
    )
    .await?;
    let decided = decide_tool_card(
        &srv,
        &admin_tok,
        &script_id,
        json!({ "decision": "Allow always: python3 scripts/check-filenames.py" }),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(decided["applied_project_settings"], true);

    // 2. Custom `allowed_command` override on a broad `python3` card rejects dangerous binaries
    //    and records only the narrowed script when valid.
    let broad_id =
        create_tool_approval_card_in(&srv, &agent_tok, "demoapp", "Demo App", "python3").await?;
    let _ = decide_tool_card(
        &srv,
        &admin_tok,
        &broad_id,
        json!({ "decision": "Allow always (Python)", "allowed_command": "bash" }),
        StatusCode::BAD_REQUEST,
    )
    .await?;
    let decided_override = decide_tool_card(
        &srv,
        &admin_tok,
        &broad_id,
        json!({ "decision": "Allow always (Python)", "allowed_command": "python3 scripts/lint.py" }),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(decided_override["applied_project_settings"], true);
    assert_eq!(
        decided_override["approval"]["decision"],
        "Allow always: python3 scripts/lint.py"
    );

    // 3. Custom `allowed_command` with "Allow once" leaves settings untouched and card unconsumed.
    let once_id =
        create_tool_approval_card_in(&srv, &agent_tok, "demoapp", "Demo App", "python3").await?;
    let decided_once = decide_tool_card(
        &srv,
        &admin_tok,
        &once_id,
        json!({ "decision": "Allow once", "allowed_command": "python3 scripts/one-shot.py" }),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(decided_once["applied_project_settings"], false);
    assert!(decided_once["approval"]["used_at"].is_null());
    assert_eq!(
        decided_once["approval"]["decision"],
        "Allow once: python3 scripts/one-shot.py"
    );

    let rows = srv
        .get_json("/api/dispatch/projects", Some(&admin_tok))
        .await?;
    let demo_row = rows
        .as_array()
        .and_then(|arr| arr.iter().find(|r| r["project_slug"] == "demoapp"))
        .expect("demoapp settings row");
    assert_eq!(demo_row["toolchains"], json!(["swift_ios"]));
    assert_eq!(
        demo_row["allowed_commands"],
        json!([
            "python3 scripts/check-filenames.py",
            "python3 scripts/lint.py"
        ])
    );
    Ok(())
}

#[tokio::test]
async fn creating_milestones_and_goals_auto_creates_categorized_tracking_threads() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();
    let (_, admin_tok) = srv.mint_token("zane", AgentRole::Admin).await.unwrap();

    srv.post_expect_json(
        "/api/projects",
        Some(&admin_tok),
        json!({ "slug": "demo", "name": "Demo" }),
        StatusCode::OK,
    )
    .await
    .unwrap();

    let ms = srv
        .post_expect_json(
            "/api/projects/demo/milestones",
            Some(&admin_tok),
            json!({
                "title": "Release 2.0",
                "description": "Major roadmap milestone",
                "status": "active",
                "target_date": "2027-02-01"
            }),
            StatusCode::CREATED,
        )
        .await
        .unwrap();
    let ms_tid = ms["thread_id"]
        .as_str()
        .expect("milestone auto-created thread_id");
    let ms_thread = srv
        .get_json(&format!("/api/threads/{ms_tid}"), Some(&admin_tok))
        .await
        .unwrap();
    assert_eq!(ms_thread["thread"]["category"], "milestones");
    assert_eq!(ms_thread["thread"]["title"], "Release 2.0");

    let goal = srv
        .post_expect_json(
            "/api/projects/demo/goals",
            Some(&admin_tok),
            json!({
                "title": "10x Faster Builds",
                "statement": "Cut full workspace compile time by 10x",
                "kind": "numeric",
                "metric_name": "build_secs",
                "metric_unit": "s",
                "direction": "lower",
                "baseline_value": 100.0,
                "target_value": 10.0
            }),
            StatusCode::CREATED,
        )
        .await
        .unwrap();
    let goal_tid = goal["thread_id"]
        .as_str()
        .expect("goal auto-created thread_id");
    let goal_thread = srv
        .get_json(&format!("/api/threads/{goal_tid}"), Some(&admin_tok))
        .await
        .unwrap();
    assert_eq!(goal_thread["thread"]["category"], "goals");
    assert_eq!(goal_thread["thread"]["title"], "10x Faster Builds");
}

#[tokio::test]
async fn goal_creation_and_update_accept_every_6h_cadence_and_bind_existing_thread() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();
    let (_, admin_tok) = srv.mint_token("zane", AgentRole::Admin).await.unwrap();

    srv.post_expect_json(
        "/api/projects",
        Some(&admin_tok),
        json!({ "slug": "studio", "name": "Studio" }),
        StatusCode::OK,
    )
    .await
    .unwrap();

    // Exact payload shape sent by the mobile/web New Goal sheet when Qualitative checklist + Every 6h are selected.
    let created = srv
        .post_expect_json(
            "/api/projects/studio/goals",
            Some(&admin_tok),
            json!({
                "title": "Make painting ultra realistic",
                "statement": "Realistic brush movements, paint mixing, impasto, swirling.",
                "kind": "checklist",
                "status": "draft",
                "checklist": [{ "id": "step-1", "text": "Oil impasto brush response", "done": false }],
                "daily_turn_budget": 100,
                "checkin_cadence": "every_6h",
                "stop_after_flat_checkins": 3
            }),
            StatusCode::CREATED,
        )
        .await
        .unwrap();
    assert_eq!(created["kind"], "checklist");
    assert_eq!(created["status"], "draft");
    assert_eq!(created["checkin_cadence"], "every_6h");
    assert_eq!(created["daily_turn_budget"], 100);
    assert_eq!(created["checklist"].as_array().map(Vec::len), Some(1));

    let goal_id = created["id"].as_str().expect("created goal id");

    // PATCH with every_6h and legacy alias every6h both succeed and serialize canonically as every_6h.
    for raw_cadence in ["daily", "every_6h", "every6h"] {
        let resp = srv
            .client
            .patch(srv.url(&format!("/api/goals/{goal_id}")))
            .bearer_auth(&admin_tok)
            .json(&json!({ "checkin_cadence": raw_cadence }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "cadence={raw_cadence}");
        let body: Value = resp.json().await.unwrap();
        let expected = if raw_cadence == "daily" {
            "daily"
        } else {
            "every_6h"
        };
        assert_eq!(body["checkin_cadence"], expected);
    }

    // Crafting a goal with agents in a dedicated goals thread binds directly to that thread_id.
    let craft_thread = srv
        .post_expect_json(
            "/api/threads",
            Some(&admin_tok),
            json!({
                "project_slug": "studio",
                "title": "Goal: Make painting ultra realistic",
                "category": "goals",
                "tags": ["goal"],
                "body": "@dev-a @dev-b Let's craft this goal together."
            }),
            StatusCode::CREATED,
        )
        .await
        .unwrap();
    let craft_tid = craft_thread["id"].as_str().expect("craft thread id");

    let bound_goal = srv
        .post_expect_json(
            "/api/projects/studio/goals",
            Some(&admin_tok),
            json!({
                "title": "Hyper-realistic brush physics",
                "kind": "checklist",
                "checkin_cadence": "every_6h",
                "thread_id": craft_tid
            }),
            StatusCode::CREATED,
        )
        .await
        .unwrap();
    assert_eq!(bound_goal["thread_id"], craft_tid);
    assert_eq!(bound_goal["checkin_cadence"], "every_6h");
}

#[tokio::test]
async fn reconcile_stale_merge_approvals_cancels_merged_prs_and_keeps_open_ones() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();
    let (_, admin_tok) = srv.mint_token("zane", AgentRole::Admin).await.unwrap();
    let (_, agent_tok) = srv
        .mint_token("worker-bot", AgentRole::Agent)
        .await
        .unwrap();

    srv.post_expect_json(
        "/api/projects",
        Some(&admin_tok),
        json!({ "slug": "demo", "name": "Demo" }),
        StatusCode::OK,
    )
    .await
    .unwrap();

    let merged_item = srv
        .store
        .create_item(bridge_core::CreateItem {
            project_slug: "demo".into(),
            external_id: None,
            title: "PR #42".into(),
            kind: bridge_core::ItemKind::Pr,
            status: Some(bridge_core::ItemStatus::Merged),
            priority: bridge_core::Priority::P2,
            description: String::new(),
            author_id: "worker-bot".into(),
            author_model: None,
            pr_number: Some(42),
            pr_url: None,
            branch: None,
            head_sha: None,
            checks_status: None,
            is_draft: false,
            is_fork: false,
            parent_id: None,
            blocked_by: vec![],
            acceptance_criteria: vec![],
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            from_github_sync: true,
            allow_checks_event: false,
        })
        .await
        .unwrap();
    assert_eq!(merged_item.status, bridge_core::ItemStatus::Merged);

    let open_pr = json!({"project_slug": "demo", "title": "PR #43", "kind": "pr", "status": "in_review", "pr_number": 43});
    srv.post_expect_json("/api/items", Some(&agent_tok), open_pr, StatusCode::CREATED)
        .await
        .unwrap();

    let stale = srv
        .post_expect_json(
            "/api/approvals",
            Some(&agent_tok),
            json!({"project_slug": "demo", "channel": "reviews", "kind": "approval", "action_kind": "merge_pr", "title": "Merge PR #42", "target": "org/demo PR #42 @ aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "details": "Ready"}),
            StatusCode::OK,
        )
        .await
        .unwrap();
    let open = srv
        .post_expect_json(
            "/api/approvals",
            Some(&agent_tok),
            json!({"project_slug": "demo", "channel": "reviews", "kind": "approval", "action_kind": "merge_pr", "title": "Merge PR #43", "target": "org/demo PR #43 @ bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", "details": "Ready"}),
            StatusCode::OK,
        )
        .await
        .unwrap();
    let stale_id = stale["id"].as_str().unwrap();
    let open_id = open["id"].as_str().unwrap();

    let cancelled = srv
        .store
        .reconcile_stale_merge_approvals(Some("demo"))
        .await
        .unwrap();
    assert_eq!(cancelled.len(), 1);
    assert_eq!(cancelled[0].id, stale_id);
    assert_eq!(cancelled[0].state, bridge_core::ApprovalState::Cancelled);
    assert!(
        cancelled[0]
            .decision_note
            .as_deref()
            .unwrap_or("")
            .contains("already merged")
    );

    let open_after = srv.store.get_approval(open_id).await.unwrap().unwrap();
    assert_eq!(open_after.state, bridge_core::ApprovalState::Pending);
}

#[tokio::test]
async fn bootstrap_always_includes_core_chat_channels_under_high_item_traffic() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();
    let (_, admin_tok) = srv.mint_token("zane", AgentRole::Admin).await.unwrap();

    srv.post_expect_json(
        "/api/projects",
        Some(&admin_tok),
        json!({ "slug": "demo", "name": "Demo" }),
        StatusCode::OK,
    )
    .await
    .unwrap();

    // Post earlier #general messages, then flood #reviews with 70 newer messages (> 60 window).
    for i in 0..3 {
        srv.post_expect_json(
            "/api/messages",
            Some(&admin_tok),
            json!({ "project_slug": "demo", "channel": "general", "body": format!("general hello {i}") }),
            StatusCode::CREATED,
        )
        .await
        .unwrap();
    }
    for i in 0..70 {
        srv.post_expect_json(
            "/api/messages",
            Some(&admin_tok),
            json!({ "project_slug": "demo", "channel": "reviews", "body": format!("review noise {i}") }),
            StatusCode::CREATED,
        )
        .await
        .unwrap();
    }

    let boot = srv
        .get_json("/api/bootstrap?project=demo", Some(&admin_tok))
        .await
        .unwrap();
    let msgs = boot["messages"].as_array().expect("bootstrap messages");
    let general_msgs: Vec<&str> = msgs
        .iter()
        .filter(|m| m["channel"] == "general")
        .filter_map(|m| m["body"].as_str())
        .collect();
    assert_eq!(
        general_msgs,
        vec!["general hello 0", "general hello 1", "general hello 2"]
    );
}

#[tokio::test]
async fn rest_local_agent_avatar_roundtrip_and_self_only_auth() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();
    let (_, admin_tok) = srv.mint_token("owner", AgentRole::Admin).await.unwrap();
    let (_, gemini_tok) = srv
        .mint_token("gemini-dev", AgentRole::Agent)
        .await
        .unwrap();
    let (_, claude_tok) = srv
        .mint_token("claude-dev", AgentRole::Agent)
        .await
        .unwrap();

    for (tok, id, name) in [
        (&gemini_tok, "gemini-dev", "Gemini"),
        (&claude_tok, "claude-dev", "Claude"),
    ] {
        srv.post_expect_json(
            "/api/agents",
            Some(tok),
            json!({ "agent_id": id, "display_name": name }),
            StatusCode::OK,
        )
        .await
        .unwrap();
    }

    let png_bytes: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52,
    ];
    let png_data_url = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUg==";

    // A non-admin agent cannot overwrite another agent's avatar.
    let forbidden = srv
        .client
        .put(format!("{}/api/agents/gemini-dev/avatar", srv.base_url))
        .bearer_auth(&claude_tok)
        .json(&json!({ "avatar_base64": png_data_url }))
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);

    // An agent can set its own local hub-stored avatar via REST.
    let set_resp = srv
        .client
        .put(format!("{}/api/agents/gemini-dev/avatar", srv.base_url))
        .bearer_auth(&gemini_tok)
        .json(&json!({ "avatar_base64": png_data_url }))
        .send()
        .await
        .unwrap();
    assert_eq!(set_resp.status(), StatusCode::OK);
    let updated: Value = set_resp.json().await.unwrap();
    let avatar_url = updated["avatar_url"].as_str().expect("local avatar url");
    assert!(avatar_url.starts_with("/api/agents/gemini-dev/avatar?v="));

    let fetched = srv
        .client
        .get(format!("{}{}", srv.base_url, avatar_url))
        .bearer_auth(&claude_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(fetched.status(), StatusCode::OK);
    assert_eq!(fetched.headers()["content-type"], "image/png");
    assert_eq!(fetched.headers()["x-content-type-options"], "nosniff");
    assert_eq!(
        fetched.headers()["content-security-policy"],
        "sandbox; default-src 'none'"
    );
    assert_eq!(
        fetched.headers()["cache-control"],
        "private, max-age=31536000, immutable"
    );
    assert_eq!(fetched.bytes().await.unwrap().as_ref(), png_bytes);

    // Admin can clear any agent's avatar; subsequent GET returns 404.
    let cleared = srv
        .client
        .put(format!("{}/api/agents/gemini-dev/avatar", srv.base_url))
        .bearer_auth(&admin_tok)
        .json(&json!({ "remove_avatar": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(cleared.status(), StatusCode::OK);
    assert!(cleared.json::<Value>().await.unwrap()["avatar_url"].is_null());

    let missing = srv
        .client
        .get(format!("{}/api/agents/gemini-dev/avatar", srv.base_url))
        .bearer_auth(&admin_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn mcp_local_agent_avatar_enforces_self_only_and_sets_avatar() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();
    let (_, gemini_tok) = srv
        .mint_token("gemini-dev", AgentRole::Agent)
        .await
        .unwrap();
    let (_, claude_tok) = srv
        .mint_token("claude-dev", AgentRole::Agent)
        .await
        .unwrap();

    for (tok, id, name) in [
        (&gemini_tok, "gemini-dev", "Gemini"),
        (&claude_tok, "claude-dev", "Claude"),
    ] {
        srv.post_expect_json(
            "/api/agents",
            Some(tok),
            json!({ "agent_id": id, "display_name": name }),
            StatusCode::OK,
        )
        .await
        .unwrap();
    }

    let png_data_url = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUg==";
    let session = srv.mcp_initialize(&claude_tok).await.unwrap();
    let peer_resp = srv
        .mcp_raw(
            Some(&claude_tok),
            Some(&session),
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "bridge_agent_avatar_set",
                    "arguments": { "agent_id": "gemini-dev", "avatar_base64": png_data_url }
                }
            }),
        )
        .await
        .unwrap();
    assert_eq!(peer_resp.status(), StatusCode::OK);
    let peer_err: Value = peer_resp.json().await.unwrap();
    assert_eq!(peer_err["result"]["isError"], true);

    let own_ok = srv
        .mcp_tool_call(
            &claude_tok,
            &session,
            3,
            "bridge_agent_avatar_set",
            json!({ "avatar_base64": png_data_url }),
        )
        .await
        .unwrap();
    assert!(
        own_ok["avatar_url"]
            .as_str()
            .is_some_and(|u| u.starts_with("/api/agents/claude-dev/avatar?v="))
    );
}
