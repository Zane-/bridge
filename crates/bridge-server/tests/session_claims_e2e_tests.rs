//! End-to-end MCP and REST tests for same-agent session-scoped claim leases.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use anyhow::{Context, Result};
use bridge_core::{
    AgentRole, DISPATCHED_PROFILE_HEADER, DISPATCHED_RUN_HEADER, DISPATCHED_SESSION_HEADER,
    MessageSource, PostMessage,
};
use bridge_server::AuthConfig;
use common::TestServer;
use reqwest::StatusCode;
use serde_json::{Value, json};

async fn call_mcp_with_headers(
    server: &TestServer,
    token: &str,
    session_id: Option<&str>,
    dispatched_run: Option<&str>,
    name: &str,
    args: Value,
) -> Result<(bool, Value)> {
    let mut req = server.client.post(server.url("/mcp")).bearer_auth(token);
    if let Some(sid) = session_id {
        req = req.header("Mcp-Session-Id", sid);
    }
    if let Some(run_id) = dispatched_run {
        req = req
            .header(DISPATCHED_SESSION_HEADER, "1")
            .header(DISPATCHED_PROFILE_HEADER, "worktree_edit")
            .header(DISPATCHED_RUN_HEADER, run_id);
    }
    let body: Value = req
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": name, "arguments": args }
        }))
        .send()
        .await?
        .json()
        .await?;
    let is_error = body["result"]["isError"].as_bool().unwrap_or(false);
    let text = body["result"]["content"][0]["text"]
        .as_str()
        .context("missing MCP text content")?;
    Ok((is_error, serde_json::from_str(text)?))
}

async fn claim_dispatch_run(
    server: &TestServer,
    token: &str,
    agent_id: &str,
    scope: &str,
) -> Result<String> {
    let msg = server
        .store
        .post_message(PostMessage {
            project_slug: "bridge".into(),
            channel: "general".into(),
            author_id: "zane".into(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: "build".into(),
            mentions: Vec::new(),
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?;
    let res = server
        .post_expect_json(
            "/api/dispatch/claim",
            Some(token),
            json!({
                "agent_id": agent_id,
                "project_slug": "bridge",
                "scope_key": scope,
                "reply_channel": "general",
                "runtime": "claude",
                "trigger_seq": msg.seq,
                "trigger_source": "web",
                "trigger_author_id": "zane",
                "worker_id": "w1",
                "permission_profile": "worktree_edit"
            }),
            StatusCode::OK,
        )
        .await?;
    Ok(res["run"]["id"].as_str().context("run id")?.to_string())
}

#[tokio::test]
async fn two_live_interactive_mcp_sessions_cannot_claim_same_item() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), Vec::new()).await?;
    let (_, admin_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, neon_tok) = server.mint_token("neon-mac", AgentRole::Agent).await?;

    let item = server
        .post_expect_json(
            "/api/items",
            Some(&admin_tok),
            json!({ "project_slug": "bridge", "title": "Fix overlap", "kind": "bug" }),
            StatusCode::CREATED,
        )
        .await?;
    let item_id = item["id"].as_str().unwrap().to_string();

    let sid_1 = server.mcp_initialize(&neon_tok).await?;
    let sid_2 = server.mcp_initialize(&neon_tok).await?;
    assert_ne!(sid_1, sid_2);

    let (is_err, claimed) = call_mcp_with_headers(
        &server,
        &neon_tok,
        Some(&sid_1),
        None,
        "bridge_claim",
        json!({ "item_id": item_id, "note": "session 1" }),
    )
    .await?;
    assert!(!is_err, "{claimed}");

    // Same session renews cleanly.
    let (is_err, renewed) = call_mcp_with_headers(
        &server,
        &neon_tok,
        Some(&sid_1),
        None,
        "bridge_claim",
        json!({ "item_id": item_id, "note": "renewed" }),
    )
    .await?;
    assert!(!is_err, "{renewed}");
    assert_eq!(renewed["lease_note"], "renewed");

    // Second live session of the same agent is refused without leaking sid_1.
    let (is_err, conflict) = call_mcp_with_headers(
        &server,
        &neon_tok,
        Some(&sid_2),
        None,
        "bridge_claim",
        json!({ "item_id": item_id, "note": "session 2" }),
    )
    .await?;
    assert!(is_err, "{conflict}");
    assert_eq!(conflict["code"], "already_claimed");
    assert_eq!(conflict["details"]["holder"], "neon-mac");
    assert_eq!(conflict["details"]["holder_scope"], "another MCP session");
    assert!(!conflict.to_string().contains(&sid_1), "{conflict}");

    // Closing session 1 frees session 2 to claim.
    let del_status = server
        .client
        .delete(server.url("/mcp"))
        .bearer_auth(&neon_tok)
        .header("Mcp-Session-Id", &sid_1)
        .send()
        .await?
        .status();
    assert_eq!(del_status, StatusCode::NO_CONTENT);

    let (is_err, taken) = call_mcp_with_headers(
        &server,
        &neon_tok,
        Some(&sid_2),
        None,
        "bridge_claim",
        json!({ "item_id": item_id, "note": "session 2 takes over" }),
    )
    .await?;
    assert!(!is_err, "{taken}");
    assert_eq!(taken["lease_note"], "session 2 takes over");
    Ok(())
}

#[tokio::test]
async fn dispatched_claim_sets_claim_scope_blocks_thread_and_shows_in_who() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), Vec::new()).await?;
    let (_, admin_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus_tok) = server.mint_token("opus-mac", AgentRole::Agent).await?;

    let item = server
        .post_expect_json(
            "/api/items",
            Some(&admin_tok),
            json!({ "project_slug": "bridge", "title": "Scoped task", "kind": "task" }),
            StatusCode::CREATED,
        )
        .await?;
    let item_id = item["id"].as_str().unwrap().to_string();
    let item_scope = format!("item:{item_id}");

    let item_run = claim_dispatch_run(&server, &opus_tok, "opus-mac", &item_scope).await?;
    let thread_run = claim_dispatch_run(&server, &opus_tok, "opus-mac", "thread:t1").await?;

    let (is_err, claimed) = call_mcp_with_headers(
        &server,
        &opus_tok,
        None,
        Some(&item_run),
        "bridge_claim",
        json!({ "item_id": item_id }),
    )
    .await?;
    assert!(!is_err, "{claimed}");
    assert_eq!(claimed["claim_scope"], item_scope);

    let (is_err, conflict) = call_mcp_with_headers(
        &server,
        &opus_tok,
        None,
        Some(&thread_run),
        "bridge_claim",
        json!({ "item_id": item_id }),
    )
    .await?;
    assert!(is_err, "{conflict}");
    assert_eq!(conflict["code"], "already_claimed");
    assert_eq!(conflict["details"]["holder_scope"], item_scope);

    let (is_err, who) = call_mcp_with_headers(
        &server,
        &opus_tok,
        None,
        Some(&item_run),
        "bridge_who",
        json!({ "project_slug": "bridge" }),
    )
    .await?;
    assert!(!is_err, "{who}");
    assert_eq!(who["active_claims"][0]["claim_scope"], item_scope);
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn unknown_mcp_session_id_returns_404_and_sibling_release_is_refused() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), Vec::new()).await?;
    let (_, admin_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, neon_tok) = server.mint_token("neon-mac", AgentRole::Agent).await?;

    let item = server
        .post_expect_json(
            "/api/items",
            Some(&admin_tok),
            json!({ "project_slug": "bridge", "title": "Restart guard", "kind": "bug" }),
            StatusCode::CREATED,
        )
        .await?;
    let item_id = item["id"].as_str().unwrap().to_string();

    // Unregistered Mcp-Session-Id (e.g. from before a hub restart) must return HTTP 404.
    for (method, params) in [
        (
            "tools/call",
            json!({ "name": "bridge_claim", "arguments": { "item_id": item_id } }),
        ),
        ("notifications/initialized", json!({})),
    ] {
        let resp = server
            .client
            .post(server.url("/mcp"))
            .bearer_auth(&neon_tok)
            .header("Mcp-Session-Id", "pre-restart-unknown-sid")
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": method,
                "params": params
            }))
            .send()
            .await?;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "method={method}");
        assert!(resp.headers().get("mcp-session-id").is_none());
        let body: Value = resp.json().await?;
        assert_eq!(body["error"]["code"], -32001, "body={body}");
        assert_eq!(body["error"]["message"], "Session not found", "body={body}");
    }

    // A dispatched request naming a run ID bypasses the 404 so running turns survive restarts.
    let run_id = claim_dispatch_run(&server, &neon_tok, "neon-mac", "thread:restart").await?;
    let disp_resp = server
        .client
        .post(server.url("/mcp"))
        .bearer_auth(&neon_tok)
        .header("Mcp-Session-Id", "pre-restart-unknown-sid")
        .header(DISPATCHED_SESSION_HEADER, "1")
        .header(DISPATCHED_PROFILE_HEADER, "worktree_edit")
        .header(DISPATCHED_RUN_HEADER, &run_id)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "bridge_who", "arguments": { "project_slug": "bridge" } }
        }))
        .send()
        .await?;
    assert_eq!(disp_resp.status(), StatusCode::OK);

    // Reinitializing with a stale session ID succeeds and issues a fresh session ID.
    let reinit = server
        .client
        .post(server.url("/mcp"))
        .bearer_auth(&neon_tok)
        .header("Mcp-Session-Id", "pre-restart-unknown-sid")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "1" }
            }
        }))
        .send()
        .await?;
    assert_eq!(reinit.status(), StatusCode::OK);
    let sid_1 = reinit
        .headers()
        .get("mcp-session-id")
        .unwrap()
        .to_str()?
        .to_string();
    assert_ne!(sid_1, "pre-restart-unknown-sid");
    let sid_2 = server.mcp_initialize(&neon_tok).await?;

    let (is_err, _) = call_mcp_with_headers(
        &server,
        &neon_tok,
        Some(&sid_1),
        None,
        "bridge_claim",
        json!({ "item_id": item_id }),
    )
    .await?;
    assert!(!is_err);

    // Sibling live MCP session cannot release sid_1's lease without force.
    let (is_err, rel_err) = call_mcp_with_headers(
        &server,
        &neon_tok,
        Some(&sid_2),
        None,
        "bridge_release",
        json!({ "item_id": item_id }),
    )
    .await?;
    assert!(is_err, "{rel_err}");
    assert_eq!(rel_err["code"], "forbidden");

    let (is_err, released) = call_mcp_with_headers(
        &server,
        &neon_tok,
        Some(&sid_1),
        None,
        "bridge_release",
        json!({ "item_id": item_id, "next_status": "ready" }),
    )
    .await?;
    assert!(!is_err, "{released}");
    assert!(released["assignee_id"].is_null());
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn stdio_bridge_reinitializes_and_retries_once_on_404() -> Result<()> {
    use std::io::Cursor;
    use std::sync::{Arc, Mutex};

    use axum::http::HeaderMap;
    use axum::response::IntoResponse;
    use axum::routing::post;
    use axum::{Json, Router};
    use tokio::io::BufReader;
    use tokio::net::TcpListener;

    #[derive(Default)]
    struct MockState {
        init_count: usize,
        saw_restart_404: bool,
        calls: Vec<(String, Option<String>)>,
    }

    let state = Arc::new(Mutex::new(MockState::default()));
    let app_state = Arc::clone(&state);
    let app = Router::new().route(
        "/mcp",
        post(move |headers: HeaderMap, Json(req): Json<Value>| {
            let state = Arc::clone(&app_state);
            async move {
                let method = req["method"].as_str().unwrap_or_default().to_string();
                let sid = headers
                    .get("mcp-session-id")
                    .and_then(|v| v.to_str().ok())
                    .map(ToString::to_string);
                let mut guard = state.lock().unwrap();
                guard.calls.push((method.clone(), sid.clone()));

                if method == "initialize" {
                    guard.init_count += 1;
                    let new_sid = format!("sid-{}", guard.init_count);
                    return (
                        StatusCode::OK,
                        [("mcp-session-id", new_sid)],
                        Json(json!({ "jsonrpc": "2.0", "id": req["id"], "result": {} })),
                    )
                        .into_response();
                }
                if method.starts_with("notifications/") {
                    return StatusCode::ACCEPTED.into_response();
                }
                if sid.as_deref() == Some("sid-1") && !guard.saw_restart_404 {
                    guard.saw_restart_404 = true;
                    return (
                        StatusCode::NOT_FOUND,
                        Json(json!({
                            "jsonrpc": "2.0",
                            "id": req["id"],
                            "error": { "code": -32001, "message": "Session not found" }
                        })),
                    )
                        .into_response();
                }
                (
                    StatusCode::OK,
                    Json(json!({
                        "jsonrpc": "2.0",
                        "id": req["id"],
                        "result": { "sid": sid }
                    })),
                )
                    .into_response()
            }
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let input = [
        json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }).to_string(),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "ping" } })
            .to_string(),
    ]
    .join("\n");
    let mut output = Vec::new();
    bridge_mcp::run_stdio_bridge_with_io(
        format!("http://{addr}"),
        None,
        BufReader::new(Cursor::new(input.into_bytes())),
        &mut output,
    )
    .await?;
    server_task.abort();

    let lines: Vec<Value> = String::from_utf8(output)?
        .lines()
        .map(serde_json::from_str)
        .collect::<std::result::Result<_, _>>()?;
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[1]["result"]["sid"], "sid-2");

    let recorded = state.lock().unwrap();
    assert_eq!(recorded.init_count, 2);
    assert!(recorded.saw_restart_404);
    assert!(
        recorded
            .calls
            .iter()
            .any(|(m, s)| m == "notifications/initialized" && s.as_deref() == Some("sid-2"))
    );
    Ok(())
}
