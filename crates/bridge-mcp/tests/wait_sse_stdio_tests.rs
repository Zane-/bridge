//! Integration tests for `bridge_wait`, `GET /mcp` SSE notifications, and stdio bridge.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::Response;
use bridge_core::{
    AgentRole, BridgeStore, CreateItem, CreateThread, ItemKind, MessageSource, PostMessage,
    Priority, ReviewVerdict, SubmitReview,
};
use bridge_mcp::{MCP_PROTOCOL_VERSION, McpCaller, McpState, mcp_router, run_stdio_bridge_with_io};
use common::{MockStore, call_tool, make_caller, spawn_mcp_server};
use serde_json::{Value, json};
use tokio::io::BufReader;
use tokio::net::TcpListener;

#[tokio::test]
async fn bridge_wait_instant_backlog_instant_wakeup_and_timeout() {
    let store = Arc::new(MockStore::new());
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) = spawn_mcp_server(state, Some(make_caller("neon", AgentRole::Agent)))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // 1. Pre-existing message after since_seq returns immediately without sleeping.
    store
        .post_message(PostMessage {
            project_slug: "penny".to_string(),
            channel: "general".to_string(),
            author_id: "zane".to_string(),
            author_display: None,
            author_role: None,
            body: "@neon check PR #1".to_string(),
            mentions: vec![],
            source: MessageSource::Discord,
            external_ref: None,
        })
        .await
        .unwrap();

    let t0 = Instant::now();
    let (is_err, backlog) = call_tool(
        &client,
        &base,
        "bridge_wait",
        json!({ "since_seq": 0, "mention": "neon", "timeout_secs": 5 }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(backlog["woke"], true);
    assert_eq!(backlog["latest_seq"], 1);
    assert_eq!(backlog["events"].as_array().unwrap().len(), 1);
    assert!(t0.elapsed() < Duration::from_millis(200));

    // 2. Blocking wait wakes in < 100ms on matching mention, ignoring unrelated mentions.
    let store_bg = Arc::clone(&store);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let _ = store_bg
            .post_message(PostMessage {
                project_slug: "penny".to_string(),
                channel: "general".to_string(),
                author_id: "zane".to_string(),
                author_display: None,
                author_role: None,
                body: "@opus unrelated".to_string(),
                mentions: vec![],
                source: MessageSource::Web,
                external_ref: None,
            })
            .await;
        tokio::time::sleep(Duration::from_millis(10)).await;
        let _ = store_bg
            .post_message(PostMessage {
                project_slug: "penny".to_string(),
                channel: "general".to_string(),
                author_id: "zane".to_string(),
                author_display: None,
                author_role: None,
                body: "@neon wake up now!".to_string(),
                mentions: vec![],
                source: MessageSource::Discord,
                external_ref: None,
            })
            .await;
    });

    let t1 = Instant::now();
    let (is_err, woke) = call_tool(
        &client,
        &base,
        "bridge_wait",
        json!({ "since_seq": 1, "mentions_only": true, "timeout_secs": 5 }),
    )
    .await
    .unwrap();
    let wakeup_elapsed = t1.elapsed();
    assert!(!is_err);
    assert_eq!(woke["woke"], true);
    assert_eq!(woke["latest_seq"], 3);
    assert_eq!(woke["events"][0]["data"]["seq"], 3);
    assert!(
        wakeup_elapsed < Duration::from_millis(100),
        "bridge_wait took {wakeup_elapsed:?}, expected < 100ms"
    );

    // 3. Timeout returns woke: false cleanly (~1s when timeout_secs = 1).
    let t2 = Instant::now();
    let (is_err, timed_out) = call_tool(
        &client,
        &base,
        "bridge_wait",
        json!({ "since_seq": 3, "timeout_secs": 1 }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(timed_out["woke"], false);
    assert_eq!(timed_out["latest_seq"], 3);
    assert_eq!(timed_out["events"].as_array().unwrap().len(), 0);
    assert!(t2.elapsed() >= Duration::from_millis(900));
}

#[tokio::test]
async fn bridge_wait_wakes_on_review_item_and_thread_events() {
    let store = Arc::new(MockStore::new());
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) = spawn_mcp_server(state, None).await.unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let item = store
        .create_item(CreateItem {
            project_slug: "penny".to_string(),
            external_id: None,
            title: "PR #99".to_string(),
            kind: ItemKind::Pr,
            status: None,
            priority: Priority::P1,
            description: String::new(),
            author_id: "neon".to_string(),
            author_model: None,
            pr_number: Some(99),
            pr_url: None,
            branch: None,
            head_sha: Some("deadbeef".to_string()),
            checks_status: None,
        })
        .await
        .unwrap();

    // Wake on ReviewSubmitted
    let store_rev = Arc::clone(&store);
    let item_id = item.id.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let _ = store_rev
            .submit_review(SubmitReview {
                item_id,
                reviewer_id: "opus".to_string(),
                reviewer_model: Some("claude-opus-4-6".to_string()),
                head_sha: "deadbeef".to_string(),
                verdict: ReviewVerdict::Approved,
                summary: "LGTM".to_string(),
                findings: vec![],
                github_comment_url: None,
                from_github_sync: false,
            })
            .await;
    });

    let t0 = Instant::now();
    let (is_err, woke_rev) = call_tool(
        &client,
        &base,
        "bridge_wait",
        json!({ "project_slug": "penny", "timeout_secs": 5 }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(woke_rev["woke"], true);
    assert_eq!(woke_rev["events"][0]["type"], "review_submitted");
    assert!(t0.elapsed() < Duration::from_millis(100));

    // Wake on ThreadUpdated
    let store_thr = Arc::clone(&store);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let _ = store_thr
            .create_thread(CreateThread {
                project_slug: "penny".to_string(),
                title: "Architecture Discussion".to_string(),
                body: "Let's discuss event sourcing".to_string(),
                category: Some("architecture".to_string()),
                author_id: "zane".to_string(),
                author_model: None,
                tags: vec![],
                pinned: false,
            })
            .await;
    });

    let t1 = Instant::now();
    let (is_err, woke_thr) = call_tool(
        &client,
        &base,
        "bridge_wait",
        json!({ "project_slug": "penny", "timeout_secs": 5 }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(woke_thr["woke"], true);
    assert_eq!(woke_thr["events"][0]["type"], "thread_updated");
    assert!(t1.elapsed() < Duration::from_millis(100));
}

#[tokio::test]
async fn bridge_wait_mentions_only_wakes_on_forum_thread_body_mentions() {
    let store = Arc::new(MockStore::new());
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) = spawn_mcp_server(state, Some(make_caller("opus", AgentRole::Agent)))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // 1. Direct @opus mention in new thread body wakes mentions_only waiter immediately,
    //    ignoring an earlier thread that mentions only @neon.
    let store_bg = Arc::clone(&store);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let _ = store_bg
            .create_thread(CreateThread {
                project_slug: "penny".to_string(),
                title: "Neon only".to_string(),
                body: "Hey @neon take a look".to_string(),
                category: Some("general".to_string()),
                author_id: "zane".to_string(),
                author_model: None,
                tags: vec![],
                pinned: false,
            })
            .await;
        tokio::time::sleep(Duration::from_millis(10)).await;
        let _ = store_bg
            .create_thread(CreateThread {
                project_slug: "penny".to_string(),
                title: "Need Opus review".to_string(),
                body: "Hey @opus please weigh in on this RFC".to_string(),
                category: Some("rfcs".to_string()),
                author_id: "zane".to_string(),
                author_model: None,
                tags: vec![],
                pinned: false,
            })
            .await;
    });

    let t0 = Instant::now();
    let (is_err, woke) = call_tool(
        &client,
        &base,
        "bridge_wait",
        json!({ "project_slug": "penny", "mentions_only": true, "timeout_secs": 5 }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(woke["woke"], true);
    assert_eq!(woke["events"][0]["type"], "thread_updated");
    assert_eq!(woke["events"][0]["data"]["title"], "Need Opus review");
    assert!(t0.elapsed() < Duration::from_millis(200));

    // 2. @all mention in new thread body also wakes mentions_only waiter immediately.
    let store_all = Arc::clone(&store);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let _ = store_all
            .create_thread(CreateThread {
                project_slug: "penny".to_string(),
                title: "Release freeze".to_string(),
                body: "@all please hold merges until 18:00 UTC".to_string(),
                category: Some("incidents".to_string()),
                author_id: "zane".to_string(),
                author_model: None,
                tags: vec![],
                pinned: false,
            })
            .await;
    });

    let t1 = Instant::now();
    let (is_err, woke_all) = call_tool(
        &client,
        &base,
        "bridge_wait",
        json!({ "project_slug": "penny", "mentions_only": true, "timeout_secs": 5 }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(woke_all["woke"], true);
    assert_eq!(woke_all["events"][0]["type"], "thread_updated");
    assert_eq!(woke_all["events"][0]["data"]["title"], "Release freeze");
    assert!(t1.elapsed() < Duration::from_millis(200));
}

#[tokio::test]
async fn get_mcp_sse_pushes_live_hub_events() {
    let store = Arc::new(MockStore::new());
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) = spawn_mcp_server(state, None).await.unwrap();
    let client = reqwest::Client::new();

    let mut resp = client
        .get(format!("http://{addr}/mcp"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(content_type.contains("text/event-stream"));

    let store_bg = Arc::clone(&store);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let _ = store_bg
            .post_message(PostMessage {
                project_slug: "bridge".to_string(),
                channel: "general".to_string(),
                author_id: "zane".to_string(),
                author_display: None,
                author_role: None,
                body: "hello SSE".to_string(),
                mentions: vec![],
                source: MessageSource::Web,
                external_ref: None,
            })
            .await;
    });

    let chunk = tokio::time::timeout(Duration::from_secs(2), resp.chunk())
        .await
        .expect("SSE timed out")
        .unwrap()
        .expect("stream ended early");
    let text = String::from_utf8_lossy(&chunk);
    assert!(text.contains("notifications/bridge/event"), "got: {text}");
    assert!(text.contains("hello SSE"), "got: {text}");
}

#[tokio::test]
async fn stdio_bridge_tracks_session_bearer_token_and_skips_202() {
    let store = Arc::new(MockStore::new());
    let state = Arc::new(McpState::new(store));
    let expected_token = "brg_test_secret_token".to_string();

    let token_check = expected_token.clone();
    let app: Router = mcp_router(Arc::clone(&state)).layer(middleware::from_fn(
        move |mut req: Request, next: Next| {
            let expected = format!("Bearer {token_check}");
            async move {
                let auth_ok = req
                    .headers()
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v == expected);
                if !auth_ok {
                    return Response::builder()
                        .status(StatusCode::UNAUTHORIZED)
                        .body(axum::body::Body::from("unauthorized"))
                        .unwrap();
                }
                req.extensions_mut()
                    .insert(McpCaller::new("stdio-agent", AgentRole::Agent));
                next.run(req).await
            }
        },
    ));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // Happy path with valid bearer token
    let input_frames = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"bridge_register","arguments":{"model":"gemini-3"}}}"#,
    ]
    .join("\n")
        + "\n";

    let reader = BufReader::new(input_frames.as_bytes());
    let mut output = Vec::new();
    run_stdio_bridge_with_io(
        format!("http://{addr}"),
        Some(expected_token),
        reader,
        &mut output,
    )
    .await
    .unwrap();

    let out_str = String::from_utf8(output).unwrap();
    let lines: Vec<&str> = out_str.lines().collect();
    assert_eq!(lines.len(), 3, "unexpected stdout lines: {out_str}");

    let init: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(init["id"], 1);
    assert_eq!(init["result"]["protocolVersion"], MCP_PROTOCOL_VERSION);

    let ping: Value = serde_json::from_str(lines[1]).unwrap();
    assert_eq!(ping["id"], 2);
    assert_eq!(ping["result"], json!({}));

    let reg: Value = serde_json::from_str(lines[2]).unwrap();
    assert_eq!(reg["id"], 3);
    let reg_payload: Value =
        serde_json::from_str(reg["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(reg_payload["agent_id"], "stdio-agent");

    // Unauthorized call produces structured JSON-RPC auth error (-32001) on stdout
    let unauth_in = r#"{"jsonrpc":"2.0","id":9,"method":"ping"}"#.to_string() + "\n";
    let mut unauth_out = Vec::new();
    run_stdio_bridge_with_io(
        format!("http://{addr}/mcp"),
        Some("wrong-token".to_string()),
        BufReader::new(unauth_in.as_bytes()),
        &mut unauth_out,
    )
    .await
    .unwrap();
    let err_line: Value = serde_json::from_slice(&unauth_out).unwrap();
    assert_eq!(err_line["id"], 9);
    assert_eq!(err_line["error"]["code"], -32001);
}
