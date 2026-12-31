//! Loopback HTTP and runner integration tests for Milestone M2 Context Hooks
//! (`POST /context/pre-turn`, `POST /context/post-turn`, `POST /context/session-event`,
//! transparent `404` fallback to legacy `/memories/recall`, and multi-hook prompt assembly).

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bridge_core::{
    AgentRole, ContextInjection, DISPATCHED_PROFILE_HEADER, DISPATCHED_RUN_HEADER,
    DISPATCHED_SESSION_HEADER, HookExecutionTrace, HookPhase, HookRunStatus, Message,
    MessageSource, PermissionProfile, PostTurnContext, PreTurnContext, PreTurnHookResponse,
    SessionLifecycleEvent, SessionLifecycleKind, SkillMode, format_context_injections, now_rfc3339,
};
use bridge_dispatch::{
    AgentDispatchConfig, AgentDriver, DispatchConfig, DispatchedHeaders, DispatcherRunner,
    DriverRuntime, HubClient, MockDriver, PreTurnContextOutcome, ProjectDispatchConfig,
    ProjectMergePolicy, RunOptions, TurnPromptInput, build_turn_prompt,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

async fn read_http_request(sock: &mut TcpStream) -> String {
    let mut data = Vec::new();
    let mut buf = [0_u8; 4096];
    let mut header_end: Option<usize> = None;
    let mut content_len = 0_usize;
    while let Ok(n) = sock.read(&mut buf).await {
        if n == 0 {
            break;
        }
        data.extend_from_slice(&buf[..n]);
        if header_end.is_none()
            && let Some(pos) = data.windows(4).position(|w| w == b"\r\n\r\n")
        {
            let end = pos + 4;
            header_end = Some(end);
            let headers = String::from_utf8_lossy(&data[..pos]);
            for line in headers.lines() {
                if let Some((k, v)) = line.split_once(':')
                    && k.trim().eq_ignore_ascii_case("content-length")
                {
                    content_len = v.trim().parse().unwrap_or(0);
                }
            }
        }
        if let Some(end) = header_end
            && data.len() >= end + content_len
        {
            break;
        }
    }
    String::from_utf8_lossy(&data).to_string()
}

async fn write_http_response(sock: &mut TcpStream, status: &str, content_type: &str, body: &str) {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    sock.write_all(resp.as_bytes()).await.expect("write resp");
    let _ = sock.shutdown().await;
}

fn sample_msg(seq: i64, body: &str) -> Message {
    Message {
        seq,
        project_slug: "demo".to_string(),
        channel: "general".to_string(),
        author_id: "user".to_string(),
        author_display: None,
        author_role: Some(AgentRole::Admin),
        source: MessageSource::Web,
        body: body.to_string(),
        mentions: vec!["worker-1".to_string()],
        external_ref: None,
        pinned: false,
        quiet: false,
        created_at: "2026-12-30T17:00:00Z".to_string(),
        reads: Vec::new(),
        not_started: Vec::new(),
    }
}

fn test_runner_config(addr: SocketAddr) -> DispatchConfig {
    let agent_cfg = AgentDispatchConfig {
        agent_id: "worker-1".to_string(),
        display_name: Some("Worker One".to_string()),
        runtime: DriverRuntime::Mock,
        enabled: true,
        binary: None,
        token_file: None,
        allowed_projects: vec!["demo".to_string()],
        permission_profile: PermissionProfile::ReadReviewReply,
        model: None,
        max_concurrent: 2,
        turn_timeout_secs: 600,
        daily_turn_cap: 60,
        rotate_after_turns: 25,
        rotate_after_idle_secs: 14_400,
        max_agent_bounces: 4,
        allowed_tools: vec![],
        extra_args: vec![],
    };
    DispatchConfig {
        enabled: true,
        hub_url: format!("http://{addr}"),
        worker_id: Some("w-test".to_string()),
        token_file: None,
        poll_interval_secs: 1,
        waiter_grace_secs: 10,
        projects: BTreeMap::from([(
            "demo".to_string(),
            ProjectDispatchConfig {
                enabled: true,
                cwd: std::env::temp_dir(),
                allow_agent_worktree_edit: true,
                ..ProjectDispatchConfig::default()
            },
        )]),
        agents: vec![agent_cfg],
    }
}

fn mock_route(cwd: &str, seq: i64, state: &str, session_id: &str, updated_at: &str) -> Value {
    json!({
        "id": "rt-ctx-1",
        "agent_id": "worker-1",
        "project_slug": "demo",
        "scope_key": "channel:general",
        "reply_channel": "general",
        "runtime": "mock",
        "session_id": session_id,
        "cwd": cwd,
        "worktree_branch": null,
        "state": state,
        "permission_profile": "read_review_reply",
        "turn_count": if seq <= 100 { 1 } else { 2 },
        "consecutive_agent_turns": 0,
        "last_dispatched_seq": seq,
        "last_error": null,
        "created_at": updated_at,
        "updated_at": updated_at,
        "reset_at": null,
    })
}

fn mock_run(run_id: &str, seq: i64) -> Value {
    json!({
        "id": run_id,
        "route_id": "rt-ctx-1",
        "agent_id": "worker-1",
        "project_slug": "demo",
        "scope_key": "channel:general",
        "trigger_seq": seq,
        "trigger_source": "web",
        "trigger_author_id": "user",
        "trigger_author_role": "admin",
        "state": "claimed",
        "worker_id": "w-test",
        "started_at": "2026-12-30T17:00:00Z",
        "reply_channel": "general",
        "permission_profile": "read_review_reply",
        "runtime": "mock",
    })
}

#[derive(Clone, Copy)]
enum HubContextMode {
    M2Hooks,
    Legacy404,
    Transient503,
}

fn parse_http_headers(raw: &str) -> BTreeMap<String, String> {
    let head = raw.split("\r\n\r\n").next().unwrap_or(raw);
    let mut map = BTreeMap::new();
    for line in head.lines().skip(1) {
        if let Some((k, v)) = line.split_once(':') {
            map.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    map
}

struct ContextMockHubState {
    mode: HubContextMode,
    turn: AtomicUsize,
    completed_runs: AtomicUsize,
    pre_turn_payloads: Mutex<Vec<Value>>,
    legacy_recall_payloads: Mutex<Vec<Value>>,
    post_turn_payloads: Mutex<Vec<Value>>,
    post_turn_headers: Mutex<Vec<BTreeMap<String, String>>>,
    lifecycle_order: Mutex<Vec<(String, String)>>,
    post_turn_delay: Option<Duration>,
    session_event_delay: Option<Duration>,
    record_session_events_in_order: bool,
    session_event_payloads: Mutex<Vec<Value>>,
    session_event_headers: Mutex<Vec<BTreeMap<String, String>>>,
    turn1_msg: Message,
    turn2_msg: Message,
    turn3_msg: Message,
}

impl ContextMockHubState {
    fn new(mode: HubContextMode, turn2_body: &str) -> Arc<Self> {
        Arc::new(Self {
            mode,
            turn: AtomicUsize::new(0),
            completed_runs: AtomicUsize::new(0),
            pre_turn_payloads: Mutex::new(Vec::new()),
            legacy_recall_payloads: Mutex::new(Vec::new()),
            post_turn_payloads: Mutex::new(Vec::new()),
            post_turn_headers: Mutex::new(Vec::new()),
            lifecycle_order: Mutex::new(Vec::new()),
            post_turn_delay: None,
            session_event_delay: None,
            record_session_events_in_order: false,
            session_event_payloads: Mutex::new(Vec::new()),
            session_event_headers: Mutex::new(Vec::new()),
            turn1_msg: sample_msg(
                100,
                "@worker-1 inspect crates/bridge-dispatch/src/prompt.rs and keep 🚀UTF-8 safe",
            ),
            turn2_msg: sample_msg(101, turn2_body),
            turn3_msg: sample_msg(102, "@worker-1 fresh turn after idle rotation"),
        })
    }

    fn with_post_turn_delay(mode: HubContextMode, turn2_body: &str, delay: Duration) -> Arc<Self> {
        let mut st = Arc::try_unwrap(Self::new(mode, turn2_body)).ok().unwrap();
        st.post_turn_delay = Some(delay);
        Arc::new(st)
    }

    fn with_session_event_delay(
        mode: HubContextMode,
        turn2_body: &str,
        delay: Duration,
    ) -> Arc<Self> {
        let mut st = Arc::try_unwrap(Self::new(mode, turn2_body)).ok().unwrap();
        st.session_event_delay = Some(delay);
        st.record_session_events_in_order = true;
        Arc::new(st)
    }
}

fn build_m2_pre_turn_response(has_known_revision: bool) -> PreTurnHookResponse {
    let mut injections = vec![ContextInjection {
        hook_id: "skills.trigger".to_string(),
        section_tag: "ACTIVE SKILLS".to_string(),
        priority: 50,
        char_budget: 4_000,
        content: "- prompt-hygiene: Keep section headers deduplicated.".to_string(),
        trace_items: Vec::new(),
        cache_hit: false,
        meta: json!({}),
    }];
    let mem_injection = if has_known_revision {
        ContextInjection {
            hook_id: "memory.recall".to_string(),
            section_tag: "PROJECT MEMORY".to_string(),
            priority: 100,
            char_budget: 8_000,
            content: "[MEMORY INDEX]\n1 indexed memory.\nConcepts: prompts".to_string(),
            trace_items: Vec::new(),
            cache_hit: true,
            meta: json!({
                "pinned_revision": "sha256-m2-rev-1",
                "injected_memory_ids": [],
                "pinned_count": 0,
                "ambient_count": 0
            }),
        }
    } else {
        ContextInjection {
            hook_id: "memory.recall".to_string(),
            section_tag: "PROJECT MEMORY".to_string(),
            priority: 100,
            char_budget: 8_000,
            content: "[PINNED MEMORIES]\nAlways follow rules.\n\n[RECALLED MEMORIES]\nKeep memory right after skills.".to_string(),
            trace_items: Vec::new(),
            cache_hit: false,
            meta: json!({
                "pinned_revision": "sha256-m2-rev-1",
                "injected_memory_ids": ["mem-a1", "mem-a2"],
                "pinned_count": 1,
                "ambient_count": 2
            }),
        }
    };
    injections.push(mem_injection);

    let (prompt_section, total_chars, truncated) = format_context_injections(&injections, 16_000);
    PreTurnHookResponse {
        project_slug: "demo".to_string(),
        prompt_section,
        total_chars,
        total_char_budget: 16_000,
        truncated,
        injections,
        traces: vec![HookExecutionTrace {
            id: "tr-1".to_string(),
            project_slug: "demo".to_string(),
            run_id: "drun-ctx-1".to_string(),
            hook_id: "memory.recall".to_string(),
            phase: HookPhase::PreTurn,
            status: HookRunStatus::Ok,
            duration_ms: 4,
            cache_hit: has_known_revision,
            chars_injected: total_chars,
            items: Vec::new(),
            note: None,
            created_at: "2026-12-30T17:00:00Z".to_string(),
        }],
    }
}

fn legacy_recall_body(has_known_revision: bool) -> String {
    if has_known_revision {
        json!({
            "project_slug": "demo",
            "pinned": [],
            "pinned_chars": 0,
            "pinned_budget": 4000,
            "pinned_dropped": 0,
            "pinned_revision": "sha256-legacy-rev-1",
            "ambient": [],
            "ambient_chars": 0,
            "ambient_budget": 4000,
            "indexed_concepts": ["prompts"],
            "indexed_count": 1,
            "retrieval_mode": "hybrid",
            "embedding_provider": "ollama",
            "embedding_model": "nomic-embed-text",
            "prompt_section": "[MEMORY INDEX]\n1 indexed memory.\nConcepts: prompts\n"
        })
        .to_string()
    } else {
        json!({
            "project_slug": "demo",
            "pinned": [],
            "pinned_chars": 40,
            "pinned_budget": 4000,
            "pinned_dropped": 0,
            "pinned_revision": "sha256-legacy-rev-1",
            "ambient": [{
                "memory": {
                    "id": "mem-legacy-1",
                    "project_slug": "demo",
                    "slug": "prompt-order",
                    "title": "Prompt Order",
                    "body": "Keep memory right after skills.",
                    "recall": "ambient",
                    "kind": "architecture",
                    "concepts": ["prompts"],
                    "triggers": ["crates/bridge-dispatch/src/prompt.rs"],
                    "scope": {"agents": [], "modes": []},
                    "priority": 60,
                    "source": "human",
                    "author_id": "user",
                    "confidence": "confirmed",
                    "links": [],
                    "meta": {},
                    "content_hash": "hash-1",
                    "recall_count": 1,
                    "embedded": true,
                    "created_at": "2026-12-30T17:00:00Z",
                    "updated_at": "2026-12-30T17:00:00Z"
                },
                "score": 0.91,
                "vector_score": 0.88,
                "lexical_score": 0.72,
                "trigger_boost": 0.15,
                "reason": "trigger=crates/bridge-dispatch/src/prompt.rs"
            }],
            "ambient_chars": 80,
            "ambient_budget": 4000,
            "indexed_concepts": ["prompts"],
            "indexed_count": 1,
            "retrieval_mode": "hybrid",
            "embedding_provider": "ollama",
            "embedding_model": "nomic-embed-text",
            "prompt_section": "[PINNED MEMORIES]\nLegacy pinned rule.\n\n[RECALLED MEMORIES]\nLegacy ambient fact.\n"
        })
        .to_string()
    }
}

fn record_context_session_event(
    headers: &BTreeMap<String, String>,
    body_str: &str,
    state: &ContextMockHubState,
) -> (&'static str, String) {
    let parsed: Value = serde_json::from_str(body_str).unwrap_or_default();
    if state.record_session_events_in_order {
        let kind = parsed
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let run_id = parsed
            .get("run_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        state
            .lifecycle_order
            .lock()
            .unwrap()
            .push((format!("session_event:{kind}"), run_id));
    }
    state
        .session_event_headers
        .lock()
        .unwrap()
        .push(headers.clone());
    state.session_event_payloads.lock().unwrap().push(parsed);
    match state.mode {
        HubContextMode::M2Hooks => (
            "200 OK",
            json!({
                "accepted": true,
                "dispatched_hooks": 1,
                "future_field": "ignored"
            })
            .to_string(),
        ),
        HubContextMode::Legacy404 => ("404 Not Found", "not found".to_string()),
        HubContextMode::Transient503 => ("503 Service Unavailable", "overloaded".to_string()),
    }
}

fn handle_context_endpoint(
    path: &str,
    headers: &BTreeMap<String, String>,
    body_str: &str,
    state: &ContextMockHubState,
) -> Option<(&'static str, String)> {
    match path {
        "/api/projects/demo/context/pre-turn" => {
            let parsed: Value = serde_json::from_str(body_str).unwrap_or_default();
            let has_known_rev = parsed
                .get("known_pinned_revision")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            state.pre_turn_payloads.lock().unwrap().push(parsed);
            Some(match state.mode {
                HubContextMode::M2Hooks => (
                    "200 OK",
                    serde_json::to_string(&build_m2_pre_turn_response(has_known_rev)).unwrap(),
                ),
                HubContextMode::Legacy404 => ("404 Not Found", "not found".to_string()),
                HubContextMode::Transient503 => {
                    ("503 Service Unavailable", "overloaded".to_string())
                }
            })
        }
        "/api/projects/demo/memories/recall" => {
            let parsed: Value = serde_json::from_str(body_str).unwrap_or_default();
            let has_known_rev = parsed
                .get("known_pinned_revision")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty());
            state.legacy_recall_payloads.lock().unwrap().push(parsed);
            Some(("200 OK", legacy_recall_body(has_known_rev)))
        }
        "/api/projects/demo/context/post-turn" => {
            let parsed: Value = serde_json::from_str(body_str).unwrap_or_default();
            let run_id = parsed
                .get("run_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            state
                .lifecycle_order
                .lock()
                .unwrap()
                .push(("post_turn".to_string(), run_id));
            state
                .post_turn_headers
                .lock()
                .unwrap()
                .push(headers.clone());
            state.post_turn_payloads.lock().unwrap().push(parsed);
            Some(match state.mode {
                HubContextMode::M2Hooks => (
                    "200 OK",
                    json!({
                        "project_slug": "demo",
                        "accepted": true,
                        "reports": [],
                        "traces": []
                    })
                    .to_string(),
                ),
                HubContextMode::Legacy404 => ("404 Not Found", "not found".to_string()),
                HubContextMode::Transient503 => {
                    ("503 Service Unavailable", "overloaded".to_string())
                }
            })
        }
        "/api/projects/demo/context/session-event" => {
            Some(record_context_session_event(headers, body_str, state))
        }
        _ => None,
    }
}

fn mock_hub_response(
    method: &str,
    path: &str,
    headers: &BTreeMap<String, String>,
    body_str: &str,
    state: &ContextMockHubState,
) -> (&'static str, String) {
    if method == "POST"
        && let Some(resp) = handle_context_endpoint(path, headers, body_str, state)
    {
        return resp;
    }
    let cwd = std::env::temp_dir().to_string_lossy().to_string();
    let now = now_rfc3339();
    let turn = state.turn.load(Ordering::SeqCst);
    let (seq, run_id, claim_sid) = match turn {
        0 => (100, "drun-ctx-1", "sid-m2-1"),
        1 => (101, "drun-ctx-2", "sid-m2-1"),
        _ => (102, "drun-ctx-3", "sid-m2-2"),
    };
    let route_working = mock_route(&cwd, seq, "working", claim_sid, &now);
    let route_idle = if turn == 1 {
        mock_route(&cwd, 100, "idle", "sid-m2-1", &now)
    } else {
        // Stale timestamp (> 4h) triggers idle rotation on Turn 3.
        mock_route(&cwd, 101, "idle", "sid-m2-1", "2020-01-01T00:00:00Z")
    };
    let run = mock_run(run_id, seq);

    match (method, path) {
        ("GET", "/api/me") => ("404 Not Found", "{}".to_string()),
        ("GET", p) if p.starts_with("/api/dispatch/status") => {
            let routes = if turn == 0 {
                json!([])
            } else {
                json!([route_idle])
            };
            (
                "200 OK",
                json!({
                    "control": {"paused": false, "cursor_seq": seq - 1, "updated_at": now},
                    "waiters": [],
                    "routes": routes,
                    "agent_settings": [],
                    "project_settings": [],
                    "teammates": []
                })
                .to_string(),
            )
        }
        ("POST", "/api/dispatch/runs/retire-stale") => ("200 OK", r#"{"retired":0}"#.to_string()),
        ("GET", p) if p.starts_with("/api/runs/drun-ctx-") => {
            ("200 OK", json!({ "run": run }).to_string())
        }
        ("GET", p) if p.starts_with("/api/runs") => ("200 OK", r#"{"runs":[]}"#.to_string()),
        ("GET", p) if p.starts_with("/api/messages") => {
            let msgs = match turn {
                0 => vec![state.turn1_msg.clone()],
                1 => vec![state.turn1_msg.clone(), state.turn2_msg.clone()],
                _ => vec![
                    state.turn1_msg.clone(),
                    state.turn2_msg.clone(),
                    state.turn3_msg.clone(),
                ],
            };
            ("200 OK", serde_json::to_string(&msgs).unwrap())
        }
        ("GET", p) if p.starts_with("/api/dispatch/daily-count") => {
            ("200 OK", r#"{"count":0}"#.to_string())
        }
        ("POST", "/api/dispatch/claim") => (
            "200 OK",
            json!({"claimed": true, "reason": null, "route": route_working, "run": run})
                .to_string(),
        ),
        ("GET", "/api/projects") => ("200 OK", "[]".to_string()),
        ("GET", p) if p.starts_with("/api/threads") => ("200 OK", "[]".to_string()),
        ("GET", p) if p.ends_with("/skills") => ("200 OK", r#"{"skills":[]}"#.to_string()),
        ("POST", p) if p.ends_with("/events") => ("200 OK", "{}".to_string()),
        ("POST", p) if p.ends_with("/complete") => {
            let completed_id = p
                .trim_end_matches("/complete")
                .rsplit('/')
                .next()
                .unwrap_or(run_id)
                .to_string();
            state
                .lifecycle_order
                .lock()
                .unwrap()
                .push(("complete".to_string(), completed_id));
            state.completed_runs.fetch_add(1, Ordering::SeqCst);
            (
                "200 OK",
                json!({ "run": run, "route": route_working }).to_string(),
            )
        }
        ("POST", "/api/typing" | "/api/dispatch/not-started") => ("200 OK", "{}".to_string()),
        ("POST", "/api/dispatch/cursor") => (
            "200 OK",
            r#"{"paused":false,"cursor_seq":101,"updated_at":"2026-12-30T17:00:01Z"}"#.to_string(),
        ),
        _ => ("404 Not Found", "{}".to_string()),
    }
}

async fn spawn_context_mock_hub(
    state: Arc<ContextMockHubState>,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let st = Arc::clone(&state);
            tokio::spawn(async move {
                let raw = read_http_request(&mut sock).await;
                if raw.is_empty() {
                    return;
                }
                let first = raw.lines().next().unwrap_or_default();
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or_default();
                let path = parts.next().unwrap_or_default();
                let headers = parse_http_headers(&raw);
                let body = raw.split("\r\n\r\n").nth(1).unwrap_or_default();
                if method == "POST"
                    && path == "/api/projects/demo/context/post-turn"
                    && let Some(delay) = st.post_turn_delay
                {
                    tokio::time::sleep(delay).await;
                }
                if method == "POST"
                    && path == "/api/projects/demo/context/session-event"
                    && let Some(delay) = st.session_event_delay
                {
                    tokio::time::sleep(delay).await;
                }
                let (status, resp_body) = mock_hub_response(method, path, &headers, body, &st);
                write_http_response(&mut sock, status, "application/json", &resp_body).await;
            });
        }
    });
    (addr, server)
}

async fn wait_for_len<T>(mutex: &Mutex<Vec<T>>, expected: usize) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while mutex.lock().unwrap().len() < expected {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("timed out waiting for mock hub requests");
}

async fn spawn_scripted_http_server(
    script: Vec<(&'static str, &'static str, String)>,
) -> (SocketAddr, tokio::task::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let handle = tokio::spawn(async move {
        let mut captured = Vec::new();
        for (status, ctype, body) in script {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let raw = read_http_request(&mut sock).await;
            captured.push(raw);
            write_http_response(&mut sock, status, ctype, &body).await;
        }
        captured
    });
    (addr, handle)
}

#[tokio::test]
async fn hub_client_pre_turn_context_contract_and_fail_open() {
    let pre_resp = serde_json::to_string(&build_m2_pre_turn_response(false)).unwrap();
    let (addr, server) = spawn_scripted_http_server(vec![
        ("200 OK", "application/json", pre_resp),
        ("404 Not Found", "text/plain", "not found".to_string()),
        ("503 Service Unavailable", "text/plain", "busy".to_string()),
        ("200 OK", "application/json", "{{{".to_string()),
    ])
    .await;

    let client = HubClient::new(format!("http://{addr}"), "agent-tok").expect("client");
    let pre_req = PreTurnContext {
        project_slug: "demo".to_string(),
        run_id: Some("run-1".to_string()),
        session_id: Some("sid-1".to_string()),
        agent_id: Some("worker-1".to_string()),
        mode: Some(SkillMode::Build),
        query: "check prompt headers".to_string(),
        touched_paths: vec!["crates/bridge-dispatch/src/prompt.rs".to_string()],
        known_pinned_revision: None,
        recently_injected_ids: Vec::new(),
        record_telemetry: true,
        total_char_budget: None,
    };

    let ok_pre = client
        .run_pre_turn_context("demo", &pre_req)
        .await
        .expect("pre-turn ok")
        .expect("expected Some(PreTurnHookResponse)");
    assert_eq!(ok_pre.project_slug, "demo");
    assert!(ok_pre.prompt_section.contains("[ACTIVE SKILLS]"));
    assert!(ok_pre.prompt_section.contains("[PROJECT MEMORY]"));
    assert_eq!(ok_pre.injections.len(), 2);

    assert_eq!(
        client.run_pre_turn_context_outcome("demo", &pre_req).await,
        PreTurnContextOutcome::NotFound
    );
    assert_eq!(
        client.run_pre_turn_context_outcome("demo", &pre_req).await,
        PreTurnContextOutcome::FailedOpen
    );
    assert_eq!(
        client.run_pre_turn_context_outcome("demo", &pre_req).await,
        PreTurnContextOutcome::FailedOpen
    );

    let captured = server.await.expect("server");
    assert!(captured[0].starts_with("POST /api/projects/demo/context/pre-turn HTTP/1.1"));
    assert!(
        captured[0]
            .to_ascii_lowercase()
            .contains("authorization: bearer agent-tok")
    );
}

fn assert_dispatched_headers_present(
    headers: &BTreeMap<String, String>,
    expected_profile: &str,
    expected_run_id: &str,
) {
    assert_eq!(
        headers.get(DISPATCHED_SESSION_HEADER).map(String::as_str),
        Some("1")
    );
    assert_eq!(
        headers.get(DISPATCHED_PROFILE_HEADER).map(String::as_str),
        Some(expected_profile)
    );
    assert_eq!(
        headers.get(DISPATCHED_RUN_HEADER).map(String::as_str),
        Some(expected_run_id)
    );
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn hub_client_post_turn_and_session_event_force_untrusted_and_fail_open() {
    let post_resp = json!({
        "project_slug": "demo",
        "accepted": true,
        "reports": [],
        "traces": []
    })
    .to_string();
    let sess_resp = json!({
        "accepted": true,
        "dispatched_hooks": 2,
        "unknown_future_field": true
    })
    .to_string();
    let (addr, server) = spawn_scripted_http_server(vec![
        ("200 OK", "application/json", post_resp),
        ("404 Not Found", "text/plain", "not found".to_string()),
        ("503 Service Unavailable", "text/plain", "busy".to_string()),
        ("200 OK", "application/json", "bad-json".to_string()),
        ("200 OK", "application/json", sess_resp),
        ("404 Not Found", "text/plain", "not found".to_string()),
        ("503 Service Unavailable", "text/plain", "busy".to_string()),
        ("200 OK", "application/json", "bad-json".to_string()),
    ])
    .await;

    let client = HubClient::new(format!("http://{addr}"), "agent-tok").expect("client");

    // Even if a caller passes trusted_origin: true, HubClient must force false on the wire.
    let post_req = PostTurnContext {
        project_slug: "demo".to_string(),
        run_id: Some("run-1".to_string()),
        session_id: Some("sid-1".to_string()),
        agent_id: Some("worker-1".to_string()),
        mode: Some(SkillMode::Build),
        trigger_summary: "fix tests".to_string(),
        response_summary: "all green".to_string(),
        touched_paths: vec!["crates/bridge-dispatch/src/prompt.rs".to_string()],
        success: true,
        trusted_origin: true,
    };
    assert!(
        client
            .run_post_turn_context(
                "demo",
                &post_req,
                Some(DispatchedHeaders {
                    profile: PermissionProfile::WorktreeEdit,
                    run_id: "run-1",
                }),
            )
            .await
            .expect("post-turn 200")
    );
    for label in ["404", "503", "malformed"] {
        assert!(
            !client
                .run_post_turn_context("demo", &post_req, None)
                .await
                .expect(label),
            "post-turn should fail open to Ok(false) on {label}"
        );
    }

    let event = SessionLifecycleEvent {
        kind: SessionLifecycleKind::Rotated,
        project_slug: "demo".to_string(),
        session_id: Some("sid-2".to_string()),
        agent_id: Some("worker-1".to_string()),
        run_id: Some("run-2".to_string()),
        reason: Some("idle_or_turn_rotation".to_string()),
        trusted_origin: true,
    };
    assert!(
        client
            .emit_session_lifecycle_event(
                "demo",
                &event,
                Some(DispatchedHeaders {
                    profile: PermissionProfile::WorktreeEdit,
                    run_id: "run-2",
                }),
            )
            .await
            .expect("session event 200")
    );
    for label in ["404", "503", "malformed"] {
        assert!(
            !client
                .emit_session_lifecycle_event("demo", &event, None)
                .await
                .expect(label),
            "session event should fail open to Ok(false) on {label}"
        );
    }

    let captured = server.await.expect("server");
    assert!(captured[0].starts_with("POST /api/projects/demo/context/post-turn HTTP/1.1"));
    assert_dispatched_headers_present(&parse_http_headers(&captured[0]), "worktree_edit", "run-1");
    assert!(
        !parse_http_headers(&captured[1]).contains_key(DISPATCHED_SESSION_HEADER),
        "dispatched headers must be omitted when DispatchedHeaders is None"
    );
    let post_body: Value =
        serde_json::from_str(captured[0].split("\r\n\r\n").nth(1).unwrap()).unwrap();
    assert_eq!(
        post_body["trusted_origin"], false,
        "client must ALWAYS send trusted_origin: false"
    );
    assert!(captured[4].starts_with("POST /api/projects/demo/context/session-event HTTP/1.1"));
    assert_dispatched_headers_present(&parse_http_headers(&captured[4]), "worktree_edit", "run-2");
    assert!(
        !parse_http_headers(&captured[5]).contains_key(DISPATCHED_SESSION_HEADER),
        "session-event dispatched headers must be omitted when DispatchedHeaders is None"
    );
    let sess_body: Value =
        serde_json::from_str(captured[4].split("\r\n\r\n").nth(1).unwrap()).unwrap();
    assert_eq!(sess_body["kind"], "rotated");
    assert_eq!(sess_body["session_id"], "sid-2");
    assert_eq!(
        sess_body["trusted_origin"], false,
        "client must ALWAYS send trusted_origin: false on session-event"
    );
}

#[test]
fn prompt_renders_multi_hook_context_injections_without_duplicate_headers() {
    let msgs = vec![sample_msg(1, "@worker-1 check prompt headers")];
    let mk_prompt = |section: Option<String>| {
        build_turn_prompt(&TurnPromptInput {
            agent_id: "worker-1",
            project: None,
            thread: None,
            project_slug: "demo",
            scope_key: "channel:general",
            reply_channel: "general",
            permission_profile: PermissionProfile::ReadReviewReply,
            cwd: None,
            worktree_branch: None,
            worktree_rotated_from: None,
            worktree_dirty_warning: None,
            allow_approval_gated_merge: false,
            merge_policy: ProjectMergePolicy::ApprovalCardRequired,
            resumed: false,
            prior_context: &[],
            new_messages: &msgs,
            lead_roster: None,
            skills_section: None,
            project_memory_section: section,
            collaborator: false,
            subagent: None,
        })
    };

    // 1. Multi-hook M2 response: [ACTIVE SKILLS] (priority 50) + [PROJECT MEMORY] (priority 100).
    let multi = build_m2_pre_turn_response(false);
    let multi_prompt = mk_prompt(Some(multi.prompt_section));
    let skills_pos = multi_prompt
        .find("[ACTIVE SKILLS]")
        .expect("[ACTIVE SKILLS] present");
    let mem_pos = multi_prompt
        .find("[PROJECT MEMORY]")
        .expect("[PROJECT MEMORY] present");
    assert!(
        skills_pos < mem_pos,
        "[ACTIVE SKILLS] must appear before [PROJECT MEMORY] without a misplaced outer header"
    );
    assert_eq!(
        multi_prompt.matches("[PROJECT MEMORY]").count(),
        1,
        "must never duplicate [PROJECT MEMORY] header"
    );

    // 2. Single-hook M2 memory response: already tagged with [PROJECT MEMORY].
    let (single_mem_section, _, _) = format_context_injections(
        &[ContextInjection {
            hook_id: "memory.recall".to_string(),
            section_tag: "PROJECT MEMORY".to_string(),
            priority: 100,
            char_budget: 8_000,
            content: "[PINNED MEMORIES]\nRule 1.".to_string(),
            trace_items: Vec::new(),
            cache_hit: false,
            meta: json!({}),
        }],
        16_000,
    );
    let single_prompt = mk_prompt(Some(single_mem_section));
    assert_eq!(single_prompt.matches("[PROJECT MEMORY]").count(), 1);
    assert!(single_prompt.contains("[PROJECT MEMORY]\n[PINNED MEMORIES]\nRule 1."));

    // 3. Non-memory hook only (e.g. memory.recall disabled): must NOT wrap in [PROJECT MEMORY].
    let (skills_only_section, _, _) = format_context_injections(
        &[ContextInjection {
            hook_id: "skills.trigger".to_string(),
            section_tag: "ACTIVE SKILLS".to_string(),
            priority: 50,
            char_budget: 4_000,
            content: "- check-tests".to_string(),
            trace_items: Vec::new(),
            cache_hit: false,
            meta: json!({}),
        }],
        16_000,
    );
    let skills_only_prompt = mk_prompt(Some(skills_only_section));
    assert!(skills_only_prompt.contains("[ACTIVE SKILLS]\n- check-tests"));
    assert_eq!(skills_only_prompt.matches("[PROJECT MEMORY]").count(), 0);

    // 4. Legacy /memories/recall unwrapped output still receives [PROJECT MEMORY] wrapper once.
    let legacy_prompt = mk_prompt(Some("[PINNED MEMORIES]\nLegacy rule.".to_string()));
    assert_eq!(legacy_prompt.matches("[PROJECT MEMORY]").count(), 1);
    assert!(legacy_prompt.contains("[PROJECT MEMORY]\n[PINNED MEMORIES]\nLegacy rule."));
}

fn assert_m2_post_turn_and_lifecycle_events(state: &ContextMockHubState) {
    let post_calls = state.post_turn_payloads.lock().unwrap().clone();
    assert_eq!(post_calls.len(), 3);
    for post in &post_calls {
        assert_eq!(post["project_slug"], "demo");
        assert_eq!(post["agent_id"], "worker-1");
        assert_eq!(post["success"], true);
        assert_eq!(post["trusted_origin"], false);
        assert_ne!(post["trigger_summary"].as_str().unwrap_or_default(), "");
    }
    assert!(post_calls.iter().any(|p| {
        p["run_id"] == "drun-ctx-1"
            && p["touched_paths"] == json!(["crates/bridge-dispatch/src/prompt.rs"])
    }));

    let post_headers = state.post_turn_headers.lock().unwrap().clone();
    assert_eq!(post_headers.len(), 3);
    for (idx, headers) in post_headers.iter().enumerate() {
        let expected_run = format!("drun-ctx-{}", idx + 1);
        assert_eq!(
            headers.get(DISPATCHED_SESSION_HEADER).map(String::as_str),
            Some("1"),
            "turn {idx} missing dispatched session header"
        );
        assert_eq!(
            headers.get(DISPATCHED_PROFILE_HEADER).map(String::as_str),
            Some("read_review_reply"),
            "turn {idx} missing dispatched profile header"
        );
        assert_eq!(
            headers.get(DISPATCHED_RUN_HEADER).map(String::as_str),
            Some(expected_run.as_str()),
            "turn {idx} missing dispatched run header"
        );
    }

    let order = state.lifecycle_order.lock().unwrap().clone();
    for expected_run in ["drun-ctx-1", "drun-ctx-2", "drun-ctx-3"] {
        let post_pos = order
            .iter()
            .position(|(kind, rid)| kind == "post_turn" && rid == expected_run)
            .expect("post_turn event recorded");
        let complete_pos = order
            .iter()
            .position(|(kind, rid)| kind == "complete" && rid == expected_run)
            .expect("complete event recorded");
        assert!(
            post_pos < complete_pos,
            "post-turn for {expected_run} must hit Hub BEFORE report_completion (order={order:?})"
        );
    }

    let events = state.session_event_payloads.lock().unwrap().clone();
    let by_run = |rid: &str| {
        events
            .iter()
            .find(|e| e["run_id"] == rid)
            .cloned()
            .expect("expected session event for run")
    };
    let ev1 = by_run("drun-ctx-1");
    assert_eq!(ev1["kind"], "started");
    assert_eq!(ev1["session_id"], "sid-m2-1");

    let ev2 = by_run("drun-ctx-2");
    assert_eq!(ev2["kind"], "resumed");
    assert_eq!(ev2["session_id"], "sid-m2-1");

    let ev3 = by_run("drun-ctx-3");
    assert_eq!(ev3["kind"], "rotated");
    assert_eq!(ev3["session_id"], "sid-m2-2");
    assert!(ev3["reason"].as_str().is_some_and(|r| {
        r.contains("idle_or_turn_rotation")
            && r.contains("scope=channel:general")
            && r.contains("previous_session=sid-m2-1")
    }));
}

#[tokio::test]
async fn runner_m2_context_hooks_pre_turn_post_turn_and_session_lifecycle() {
    let state = ContextMockHubState::new(
        HubContextMode::M2Hooks,
        "@worker-1 follow up on resumed context hooks",
    );
    let (addr, server) = spawn_context_mock_hub(Arc::clone(&state)).await;
    let mock_driver = Arc::new(MockDriver::new(true));
    let mut drivers: BTreeMap<String, Arc<dyn AgentDriver>> = BTreeMap::new();
    drivers.insert("worker-1".to_string(), mock_driver.clone());

    let runner = DispatcherRunner::with_tokens_and_drivers(
        test_runner_config(addr),
        "tok-hub",
        &BTreeMap::new(),
        &drivers,
        false,
    )
    .expect("build runner");

    // Turn 1 (fresh -> Started), Turn 2 (resumed -> Resumed), Turn 3 (idle rotation -> Rotated).
    for (turn_idx, since_seq) in [(0, 99), (1, 100), (2, 101)] {
        state.turn.store(turn_idx, Ordering::SeqCst);
        runner
            .run(RunOptions {
                dry_run: false,
                once: true,
                since_seq: Some(since_seq),
            })
            .await
            .expect("dispatch turn");
    }

    wait_for_len(&state.post_turn_payloads, 3).await;
    wait_for_len(&state.session_event_payloads, 3).await;
    server.abort();

    // Legacy /memories/recall must not be called on an M2 Hub.
    assert!(state.legacy_recall_payloads.lock().unwrap().is_empty());

    let pre_calls = state.pre_turn_payloads.lock().unwrap().clone();
    assert_eq!(
        pre_calls.len(),
        3,
        "expected 3 pre-turn calls: {pre_calls:?}"
    );
    assert!(pre_calls[0]["known_pinned_revision"].is_null());
    assert_eq!(pre_calls[0]["recently_injected_ids"], json!([]));
    assert_eq!(pre_calls[0]["run_id"], "drun-ctx-1");
    assert_eq!(pre_calls[0]["session_id"], "sid-m2-1");
    assert_eq!(pre_calls[0]["record_telemetry"], true);
    assert_eq!(
        pre_calls[0]["touched_paths"],
        json!(["crates/bridge-dispatch/src/prompt.rs"])
    );

    // Turn 2 resumes sid-m2-1 with pinned_revision + injected_memory_ids extracted from meta JSON.
    assert_eq!(pre_calls[1]["known_pinned_revision"], "sha256-m2-rev-1");
    assert_eq!(
        pre_calls[1]["recently_injected_ids"],
        json!(["mem-a1", "mem-a2"])
    );
    assert_eq!(pre_calls[1]["run_id"], "drun-ctx-2");
    assert_eq!(pre_calls[1]["session_id"], "sid-m2-1");
    assert_eq!(pre_calls[1]["record_telemetry"], true);

    // Turn 3 rotated to sid-m2-2 -> dedup inputs reset cleanly.
    assert!(pre_calls[2]["known_pinned_revision"].is_null());
    assert_eq!(pre_calls[2]["recently_injected_ids"], json!([]));
    assert_eq!(pre_calls[2]["run_id"], "drun-ctx-3");
    assert_eq!(pre_calls[2]["session_id"], "sid-m2-2");

    let recorded = mock_driver.recorded_calls();
    assert_eq!(recorded.len(), 3);
    for (idx, call) in recorded.iter().enumerate() {
        assert!(
            call.prompt.contains("[ACTIVE SKILLS]"),
            "turn {idx} missing [ACTIVE SKILLS]"
        );
        assert_eq!(
            call.prompt.matches("[PROJECT MEMORY]").count(),
            1,
            "turn {idx} duplicated [PROJECT MEMORY]"
        );
    }
    assert!(recorded[0].prompt.contains("[PINNED MEMORIES]"));
    assert!(recorded[1].prompt.contains("[MEMORY INDEX]"));
    assert!(!recorded[1].prompt.contains("[PINNED MEMORIES]"));
    assert!(recorded[2].prompt.contains("[PINNED MEMORIES]"));

    assert_m2_post_turn_and_lifecycle_events(&state);
}

#[tokio::test]
async fn runner_m2_cold_retry_on_session_missing_reruns_pre_turn_and_emits_rotated() {
    let state = ContextMockHubState::new(
        HubContextMode::M2Hooks,
        "@worker-1 follow up on cold retry hooks",
    );
    let (addr, server) = spawn_context_mock_hub(Arc::clone(&state)).await;
    let mock_driver = Arc::new(MockDriver::new(true));
    let mut drivers: BTreeMap<String, Arc<dyn AgentDriver>> = BTreeMap::new();
    drivers.insert("worker-1".to_string(), mock_driver.clone());

    let runner = DispatcherRunner::with_tokens_and_drivers(
        test_runner_config(addr),
        "tok-hub",
        &BTreeMap::new(),
        &drivers,
        false,
    )
    .expect("build runner")
    .with_retry_delays(&[Duration::from_millis(20)]);

    let (stop_tx, stop_rx) = watch::channel(false);
    let runner_task = tokio::spawn(async move {
        let opts = RunOptions {
            dry_run: false,
            once: false,
            since_seq: Some(99),
        };
        runner.run_until_shutdown(opts, stop_rx).await
    });

    tokio::time::timeout(Duration::from_secs(10), async {
        while state.completed_runs.load(Ordering::SeqCst) < 1 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("turn 1 should complete");

    mock_driver.fail_next("Error: No conversation found with session ID: sid-m2-1");
    state.turn.store(1, Ordering::SeqCst);

    tokio::time::timeout(Duration::from_secs(10), async {
        while state.completed_runs.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("turn 2 cold retry should complete");

    wait_for_len(&state.post_turn_payloads, 2).await;
    wait_for_len(&state.session_event_payloads, 3).await;

    let _ = stop_tx.send(true);
    let _ = tokio::time::timeout(Duration::from_secs(5), runner_task).await;
    server.abort();

    let pre_calls = state.pre_turn_payloads.lock().unwrap().clone();
    assert_eq!(
        pre_calls.len(),
        3,
        "expected 3 pre-turn calls: {pre_calls:?}"
    );
    // Turn 2 attempt 1: resumed with dedup metadata.
    assert_eq!(pre_calls[1]["run_id"], "drun-ctx-2");
    assert_eq!(pre_calls[1]["known_pinned_revision"], "sha256-m2-rev-1");
    assert_eq!(
        pre_calls[1]["recently_injected_ids"],
        json!(["mem-a1", "mem-a2"])
    );
    assert_eq!(pre_calls[1]["record_telemetry"], true);
    // Turn 2 attempt 2: cold retry cleared dedup metadata and kept telemetry enabled.
    assert_eq!(pre_calls[2]["run_id"], "drun-ctx-2");
    assert!(pre_calls[2]["known_pinned_revision"].is_null());
    assert_eq!(pre_calls[2]["recently_injected_ids"], json!([]));
    assert_eq!(pre_calls[2]["record_telemetry"], true);

    let recorded = mock_driver.recorded_calls();
    assert_eq!(recorded.len(), 3);
    assert!(recorded[1].resume_existing);
    assert!(!recorded[2].resume_existing);
    assert_eq!(recorded[2].prompt.matches("[PROJECT MEMORY]").count(), 1);
    assert!(recorded[2].prompt.contains("[PINNED MEMORIES]"));

    let events = state.session_event_payloads.lock().unwrap().clone();
    assert!(
        events
            .iter()
            .any(|e| e["run_id"] == "drun-ctx-1" && e["kind"] == "started")
    );
    assert!(
        events
            .iter()
            .any(|e| e["run_id"] == "drun-ctx-2" && e["kind"] == "resumed")
    );
    assert!(events.iter().any(|e| {
        e["run_id"] == "drun-ctx-2"
            && e["kind"] == "rotated"
            && e["reason"].as_str().is_some_and(|r| {
                r.contains("lost_session")
                    && r.contains("scope=channel:general")
                    && r.contains("previous_session=sid-m2-1")
            })
    }));
}

#[tokio::test]
async fn runner_pre_turn_404_falls_back_transparently_to_legacy_memories_recall() {
    let state = ContextMockHubState::new(
        HubContextMode::Legacy404,
        "@worker-1 follow up on legacy hub",
    );
    let (addr, server) = spawn_context_mock_hub(Arc::clone(&state)).await;
    let mock_driver = Arc::new(MockDriver::new(true));
    let mut drivers: BTreeMap<String, Arc<dyn AgentDriver>> = BTreeMap::new();
    drivers.insert("worker-1".to_string(), mock_driver.clone());

    let runner = DispatcherRunner::with_tokens_and_drivers(
        test_runner_config(addr),
        "tok-hub",
        &BTreeMap::new(),
        &drivers,
        false,
    )
    .expect("build runner");

    for (turn_idx, since_seq) in [(0, 99), (1, 100)] {
        state.turn.store(turn_idx, Ordering::SeqCst);
        runner
            .run(RunOptions {
                dry_run: false,
                once: true,
                since_seq: Some(since_seq),
            })
            .await
            .expect("dispatch turn on legacy hub");
    }

    wait_for_len(&state.post_turn_payloads, 2).await;
    server.abort();

    // Pre-turn endpoint was tried first and got 404, triggering legacy /memories/recall fallback.
    assert_eq!(state.pre_turn_payloads.lock().unwrap().len(), 2);
    let legacy_calls = state.legacy_recall_payloads.lock().unwrap().clone();
    assert_eq!(legacy_calls.len(), 2);
    assert!(legacy_calls[0].get("known_pinned_revision").is_none());
    assert_eq!(legacy_calls[0]["record_telemetry"], true);
    assert_eq!(
        legacy_calls[1]["known_pinned_revision"],
        "sha256-legacy-rev-1"
    );
    assert_eq!(
        legacy_calls[1]["recently_injected_ids"],
        json!(["mem-legacy-1"])
    );

    let recorded = mock_driver.recorded_calls();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[0].prompt.matches("[PROJECT MEMORY]").count(), 1);
    assert!(
        recorded[0]
            .prompt
            .contains("[PINNED MEMORIES]\nLegacy pinned rule.")
    );
    assert!(recorded[1].prompt.contains("[MEMORY INDEX]"));
}

#[tokio::test]
async fn runner_pre_turn_503_fails_open_without_calling_legacy_recall() {
    let state = ContextMockHubState::new(HubContextMode::Transient503, "@worker-1 unused");
    let (addr, server) = spawn_context_mock_hub(Arc::clone(&state)).await;
    let mock_driver = Arc::new(MockDriver::new(true));
    let mut drivers: BTreeMap<String, Arc<dyn AgentDriver>> = BTreeMap::new();
    drivers.insert("worker-1".to_string(), mock_driver.clone());

    let runner = DispatcherRunner::with_tokens_and_drivers(
        test_runner_config(addr),
        "tok-hub",
        &BTreeMap::new(),
        &drivers,
        false,
    )
    .expect("build runner");

    runner
        .run(RunOptions {
            dry_run: false,
            once: true,
            since_seq: Some(99),
        })
        .await
        .expect("dispatch turn should fail open on 503");

    wait_for_len(&state.post_turn_payloads, 1).await;
    server.abort();

    assert_eq!(state.pre_turn_payloads.lock().unwrap().len(), 1);
    assert!(
        state.legacy_recall_payloads.lock().unwrap().is_empty(),
        "503 on /context/pre-turn must fail open without issuing a legacy /memories/recall fallback"
    );
    let recorded = mock_driver.recorded_calls();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].prompt.matches("[PROJECT MEMORY]").count(), 0);
}

#[tokio::test]
async fn runner_post_turn_awaits_dispatched_headers_before_report_completion() {
    // Use an artificial 80ms delay on POST /context/post-turn so an unawaited background task
    // would race behind POST /api/dispatch/runs/{id}/complete.
    let state = ContextMockHubState::with_post_turn_delay(
        HubContextMode::M2Hooks,
        "@worker-1 unused",
        Duration::from_millis(80),
    );
    let (addr, server) = spawn_context_mock_hub(Arc::clone(&state)).await;
    let mock_driver = Arc::new(MockDriver::new(true));
    let mut drivers: BTreeMap<String, Arc<dyn AgentDriver>> = BTreeMap::new();
    drivers.insert("worker-1".to_string(), mock_driver.clone());

    // Create a minimal git repo so WorktreeEdit resolves cleanly without failing closed.
    let repo_dir = std::env::temp_dir().join(format!(
        "bridge-ctx-post-turn-order-{}",
        uuid::Uuid::new_v4()
    ));
    let worktree_root =
        std::env::temp_dir().join(format!("bridge-ctx-post-turn-wt-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&repo_dir).expect("mkdir repo");
    for args in [
        &["init", "-b", "main"][..],
        &["config", "user.email", "test@example.com"][..],
        &["config", "user.name", "Test"][..],
    ] {
        let st = std::process::Command::new("git")
            .args(args)
            .current_dir(&repo_dir)
            .status()
            .expect("git init/config");
        assert!(st.success(), "git {args:?} failed");
    }
    std::fs::write(repo_dir.join("README.md"), "# demo\n").expect("write readme");
    for args in [&["add", "."][..], &["commit", "-m", "init"][..]] {
        let st = std::process::Command::new("git")
            .args(args)
            .current_dir(&repo_dir)
            .status()
            .expect("git commit");
        assert!(st.success(), "git {args:?} failed");
    }

    let mut cfg = test_runner_config(addr);
    cfg.agents[0].permission_profile = PermissionProfile::WorktreeEdit;
    cfg.projects.get_mut("demo").unwrap().cwd = repo_dir.clone();

    let runner = DispatcherRunner::with_tokens_and_drivers(
        cfg,
        "tok-hub",
        &BTreeMap::from([("worker-1".to_string(), "tok-worker-scoped".to_string())]),
        &drivers,
        false,
    )
    .expect("build runner")
    .with_worktree_root(worktree_root.clone());

    runner
        .run(RunOptions {
            dry_run: false,
            once: true,
            since_seq: Some(99),
        })
        .await
        .expect("dispatch WorktreeEdit turn");

    server.abort();
    let _ = std::fs::remove_dir_all(&repo_dir);
    let _ = std::fs::remove_dir_all(&worktree_root);

    let order = state.lifecycle_order.lock().unwrap().clone();
    assert_eq!(
        order,
        vec![
            ("post_turn".to_string(), "drun-ctx-1".to_string()),
            ("complete".to_string(), "drun-ctx-1".to_string()),
        ],
        "POST /context/post-turn MUST complete before report_completion even with 80ms Hub latency"
    );

    let post_headers = state.post_turn_headers.lock().unwrap().clone();
    assert_eq!(post_headers.len(), 1);
    assert_eq!(
        post_headers[0].get("authorization").map(String::as_str),
        Some("Bearer tok-worker-scoped"),
        "scoped agent token must be sent on POST /context/post-turn"
    );
    assert_eq!(
        post_headers[0]
            .get(DISPATCHED_SESSION_HEADER)
            .map(String::as_str),
        Some("1")
    );
    assert_eq!(
        post_headers[0]
            .get(DISPATCHED_PROFILE_HEADER)
            .map(String::as_str),
        Some("worktree_edit")
    );
    assert_eq!(
        post_headers[0]
            .get(DISPATCHED_RUN_HEADER)
            .map(String::as_str),
        Some("drun-ctx-1")
    );
}

struct SubagentHandoffFixtures {
    sub_json: String,
    kickoff_json: String,
    claim_body: String,
    run_body: String,
    complete_body: String,
    pre_resp_body: String,
}

fn build_subagent_handoff_fixtures(sub_id: &str, parent_item_id: &str) -> SubagentHandoffFixtures {
    use bridge_core::{
        SYSTEM_AUTHOR_ID, SubagentStatus, SubagentTask, SubagentWorktreeMode, subagent_channel,
        subagent_external_ref,
    };

    let sub_channel = subagent_channel(sub_id);
    let sub_task = SubagentTask {
        id: sub_id.to_string(),
        project_slug: "demo".to_string(),
        parent_run_id: Some("drun-parent-1".to_string()),
        parent_agent_id: "lead-1".to_string(),
        parent_item_id: Some(parent_item_id.to_string()),
        target_agent_id: "worker-1".to_string(),
        role: Some("builder".to_string()),
        prompt: "Verify checkpoint continuity across handoff".to_string(),
        worktree_mode: SubagentWorktreeMode::ReadOnly,
        model_override: None,
        effort: None,
        depth: 1,
        channel: sub_channel.clone(),
        branch: None,
        child_run_id: None,
        status: SubagentStatus::Queued,
        result_summary: None,
        error: None,
        created_at: "2026-12-30T17:00:00Z".to_string(),
        updated_at: "2026-12-30T17:00:00Z".to_string(),
        finished_at: None,
    };
    let kickoff = Message {
        seq: 200,
        project_slug: "demo".to_string(),
        channel: sub_channel.clone(),
        author_id: SYSTEM_AUTHOR_ID.to_string(),
        author_display: None,
        author_role: Some(AgentRole::Agent),
        source: MessageSource::System,
        body: "@worker-1 Continue work from prior checkpoint".to_string(),
        mentions: vec!["worker-1".to_string()],
        external_ref: Some(subagent_external_ref(
            sub_id,
            SubagentWorktreeMode::ReadOnly,
        )),
        pinned: false,
        quiet: false,
        created_at: "2026-12-30T17:00:00Z".to_string(),
        reads: Vec::new(),
        not_started: Vec::new(),
    };
    let cwd = std::env::temp_dir().to_string_lossy().to_string();
    let now = now_rfc3339();
    let route = json!({
        "id": "rt-sub-m3",
        "agent_id": "worker-1",
        "project_slug": "demo",
        "scope_key": sub_channel,
        "reply_channel": sub_channel,
        "runtime": "mock",
        "session_id": "sid-sub-m3",
        "cwd": cwd,
        "worktree_branch": null,
        "state": "working",
        "permission_profile": "read_review_reply",
        "turn_count": 1,
        "consecutive_agent_turns": 1,
        "last_dispatched_seq": 200,
        "last_error": null,
        "created_at": now,
        "updated_at": now,
        "reset_at": null,
    });
    let run = json!({
        "id": "drun-sub-m3",
        "route_id": "rt-sub-m3",
        "agent_id": "worker-1",
        "project_slug": "demo",
        "scope_key": sub_channel,
        "trigger_seq": 200,
        "trigger_source": "system",
        "trigger_author_id": SYSTEM_AUTHOR_ID,
        "trigger_author_role": "agent",
        "state": "claimed",
        "worker_id": "w-test",
        "started_at": now,
        "reply_channel": sub_channel,
        "permission_profile": "read_review_reply",
        "runtime": "mock",
    });
    SubagentHandoffFixtures {
        sub_json: json!({ "subagent": sub_task }).to_string(),
        kickoff_json: serde_json::to_string(&vec![kickoff]).unwrap(),
        claim_body: json!({"claimed": true, "reason": null, "route": route, "run": run})
            .to_string(),
        run_body: json!({ "run": run }).to_string(),
        complete_body: json!({ "run": run, "route": route }).to_string(),
        pre_resp_body: serde_json::to_string(&build_m2_pre_turn_response(false)).unwrap(),
    }
}

struct SubagentHandoffCapture {
    pre_turn_payloads: Arc<Mutex<Vec<Value>>>,
    session_events: Arc<Mutex<Vec<Value>>>,
    session_event_headers: Arc<Mutex<Vec<BTreeMap<String, String>>>>,
    lifecycle_order: Arc<Mutex<Vec<(String, String)>>>,
}

fn mock_subagent_handoff_response(
    method: &str,
    path: &str,
    headers: &BTreeMap<String, String>,
    body: &str,
    sub_path: &str,
    fx: &SubagentHandoffFixtures,
    capture: &SubagentHandoffCapture,
) -> (&'static str, String) {
    match (method, path) {
        ("GET", "/api/me") => ("404 Not Found", "{}".to_string()),
        ("GET", p) if p.starts_with("/api/dispatch/status") => (
            "200 OK",
            r#"{"control":{"paused":false,"cursor_seq":199,"updated_at":"2026-12-30T17:00:00Z"},"waiters":[],"routes":[],"agent_settings":[],"project_settings":[],"teammates":[]}"#
                .to_string(),
        ),
        ("POST", "/api/dispatch/runs/retire-stale") => ("200 OK", r#"{"retired":0}"#.to_string()),
        ("GET", p) if p == sub_path => ("200 OK", fx.sub_json.clone()),
        ("GET", p) if p.starts_with("/api/runs/drun-sub-m3") => ("200 OK", fx.run_body.clone()),
        ("GET", p) if p.starts_with("/api/runs") => ("200 OK", r#"{"runs":[]}"#.to_string()),
        ("GET", p) if p.starts_with("/api/messages") => ("200 OK", fx.kickoff_json.clone()),
        ("GET", p) if p.starts_with("/api/dispatch/daily-count") => {
            ("200 OK", r#"{"count":0}"#.to_string())
        }
        ("POST", "/api/dispatch/claim") => ("200 OK", fx.claim_body.clone()),
        ("GET", "/api/projects") => ("200 OK", "[]".to_string()),
        ("GET", p) if p.ends_with("/skills") => ("200 OK", r#"{"skills":[]}"#.to_string()),
        ("POST", "/api/projects/demo/context/pre-turn") => {
            let parsed: Value = serde_json::from_str(body).unwrap_or_default();
            capture.pre_turn_payloads.lock().unwrap().push(parsed);
            ("200 OK", fx.pre_resp_body.clone())
        }
        ("POST", "/api/projects/demo/context/post-turn") => {
            let parsed: Value = serde_json::from_str(body).unwrap_or_default();
            let run_id = parsed
                .get("run_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            capture
                .lifecycle_order
                .lock()
                .unwrap()
                .push(("post_turn".to_string(), run_id));
            (
                "200 OK",
                r#"{"project_slug":"demo","accepted":true,"reports":[],"traces":[]}"#.to_string(),
            )
        }
        ("POST", "/api/projects/demo/context/session-event") => {
            let parsed: Value = serde_json::from_str(body).unwrap_or_default();
            let kind = parsed
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let run_id = parsed
                .get("run_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            capture
                .lifecycle_order
                .lock()
                .unwrap()
                .push((format!("session_event:{kind}"), run_id));
            capture
                .session_event_headers
                .lock()
                .unwrap()
                .push(headers.clone());
            capture.session_events.lock().unwrap().push(parsed);
            (
                "200 OK",
                r#"{"accepted":true,"dispatched_hooks":2}"#.to_string(),
            )
        }
        ("POST", p) if p.ends_with("/events") => ("200 OK", "{}".to_string()),
        ("POST", p) if p.ends_with("/complete") => {
            let completed_id = p
                .trim_end_matches("/complete")
                .rsplit('/')
                .next()
                .unwrap_or("drun-sub-m3")
                .to_string();
            capture
                .lifecycle_order
                .lock()
                .unwrap()
                .push(("complete".to_string(), completed_id));
            ("200 OK", fx.complete_body.clone())
        }
        ("POST", "/api/typing" | "/api/dispatch/not-started") => ("200 OK", "{}".to_string()),
        ("POST", "/api/dispatch/cursor") => (
            "200 OK",
            r#"{"paused":false,"cursor_seq":200,"updated_at":"2026-12-30T17:00:01Z"}"#.to_string(),
        ),
        _ => ("404 Not Found", "{}".to_string()),
    }
}

async fn spawn_subagent_handoff_hub(
    sub_id: &str,
    parent_item_id: &str,
    session_event_delay: Option<Duration>,
) -> (
    SocketAddr,
    Arc<SubagentHandoffCapture>,
    tokio::task::JoinHandle<()>,
) {
    let fixtures = Arc::new(build_subagent_handoff_fixtures(sub_id, parent_item_id));
    let sub_path = format!("/api/subagents/{sub_id}");
    let capture = Arc::new(SubagentHandoffCapture {
        pre_turn_payloads: Arc::new(Mutex::new(Vec::new())),
        session_events: Arc::new(Mutex::new(Vec::new())),
        session_event_headers: Arc::new(Mutex::new(Vec::new())),
        lifecycle_order: Arc::new(Mutex::new(Vec::new())),
    });
    let capture_clone = Arc::clone(&capture);

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let cap = Arc::clone(&capture_clone);
            let fx = Arc::clone(&fixtures);
            let sub_path = sub_path.clone();
            tokio::spawn(async move {
                let raw = read_http_request(&mut sock).await;
                if raw.is_empty() {
                    return;
                }
                let first = raw.lines().next().unwrap_or_default();
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or_default();
                let path = parts.next().unwrap_or_default();
                let headers = parse_http_headers(&raw);
                let body = raw.split("\r\n\r\n").nth(1).unwrap_or_default();
                if method == "POST"
                    && path == "/api/projects/demo/context/session-event"
                    && let Some(delay) = session_event_delay
                {
                    tokio::time::sleep(delay).await;
                }
                let (status, resp_body) = mock_subagent_handoff_response(
                    method, path, &headers, body, &sub_path, &fx, &cap,
                );
                write_http_response(&mut sock, status, "application/json", &resp_body).await;
            });
        }
    });
    (addr, capture, server)
}

#[tokio::test]
async fn runner_m3_subagent_enriches_recall_query_and_emits_structured_handoff() {
    let (addr, capture, server) = spawn_subagent_handoff_hub("sub-m3handoff", "itm-99", None).await;

    let mock_driver = Arc::new(MockDriver::new(true));
    let mut drivers: BTreeMap<String, Arc<dyn AgentDriver>> = BTreeMap::new();
    drivers.insert("worker-1".to_string(), mock_driver);
    let runner = DispatcherRunner::with_tokens_and_drivers(
        test_runner_config(addr),
        "tok-hub",
        &BTreeMap::new(),
        &drivers,
        false,
    )
    .expect("build runner");

    runner
        .run(RunOptions {
            dry_run: false,
            once: true,
            since_seq: Some(199),
        })
        .await
        .expect("dispatch subagent turn");

    wait_for_len(&capture.session_events, 2).await;
    server.abort();

    let pre = capture.pre_turn_payloads.lock().unwrap().clone();
    assert_eq!(pre.len(), 1);
    let query = pre[0]["query"].as_str().expect("query str");
    assert!(
        query.contains("item:itm-99") && query.contains("item-itm-99"),
        "expected subagent parent_item_id workstream enrichment in pre-turn query: {query}"
    );
    assert!(query.chars().count() <= bridge_dispatch::MAX_MEMORY_RECALL_QUERY_CHARS);

    let events = capture.session_events.lock().unwrap().clone();
    let handoff = events
        .iter()
        .find(|e| e["kind"] == "handoff")
        .expect("expected SessionLifecycleKind::Handoff on subagent completion");
    assert_eq!(handoff["run_id"], "drun-sub-m3");
    assert_eq!(handoff["agent_id"], "worker-1");
    assert_eq!(handoff["trusted_origin"], false);
    let reason = handoff["reason"].as_str().expect("handoff reason");
    assert!(
        reason.contains("subagent_handoff")
            && reason.contains("scope=subagent:sub-m3handoff")
            && reason.contains("workstream=item-itm-99")
            && reason.contains("target_agent=lead-1"),
        "unexpected handoff reason: {reason}"
    );
}

#[tokio::test]
async fn runner_completion_handoff_awaits_before_report_completion_under_delay() {
    // Completion-time `Handoff` (subagent completion) under an 80ms Hub delay on
    // `POST /context/session-event` must finish BEFORE `report_completion` transitions the run.
    let (sub_addr, sub_cap, sub_server) = spawn_subagent_handoff_hub(
        "sub-order-delay",
        "itm-order",
        Some(Duration::from_millis(80)),
    )
    .await;
    let sub_driver = Arc::new(MockDriver::new(true));
    let mut sub_drivers: BTreeMap<String, Arc<dyn AgentDriver>> = BTreeMap::new();
    sub_drivers.insert("worker-1".to_string(), sub_driver);
    let sub_runner = DispatcherRunner::with_tokens_and_drivers(
        test_runner_config(sub_addr),
        "tok-hub",
        &BTreeMap::new(),
        &sub_drivers,
        false,
    )
    .expect("build subagent runner");
    sub_runner
        .run(RunOptions {
            dry_run: false,
            once: true,
            since_seq: Some(199),
        })
        .await
        .expect("dispatch delayed subagent turn");
    sub_server.abort();

    let sub_order = sub_cap.lifecycle_order.lock().unwrap().clone();
    let handoff_pos = sub_order
        .iter()
        .position(|(kind, rid)| kind == "session_event:handoff" && rid == "drun-sub-m3")
        .expect("expected handoff session event recorded before complete");
    let sub_post_pos = sub_order
        .iter()
        .position(|(kind, rid)| kind == "post_turn" && rid == "drun-sub-m3")
        .expect("expected post_turn recorded before complete");
    let sub_complete_pos = sub_order
        .iter()
        .position(|(kind, rid)| kind == "complete" && rid == "drun-sub-m3")
        .expect("expected complete recorded");
    assert!(
        handoff_pos < sub_complete_pos && sub_post_pos < sub_complete_pos,
        "completion-time Handoff and post_turn MUST hit Hub BEFORE report_completion even with 80ms delay (order={sub_order:?})"
    );
    let sub_events = sub_cap.session_events.lock().unwrap().clone();
    let sub_headers = sub_cap.session_event_headers.lock().unwrap().clone();
    let handoff_idx = sub_events
        .iter()
        .position(|e| e["kind"] == "handoff")
        .expect("handoff payload");
    assert_eq!(sub_events[handoff_idx]["trusted_origin"], false);
    assert_dispatched_headers_present(
        &sub_headers[handoff_idx],
        "read_review_reply",
        "drun-sub-m3",
    );
}

#[tokio::test]
async fn runner_completion_rotated_awaits_before_report_completion_under_delay() {
    // Completion-time `Rotated` (session cleared on non-retryable fresh-run failure) under an
    // 80ms Hub delay on `POST /context/session-event` must finish BEFORE `report_completion`.
    let rot_state = ContextMockHubState::with_session_event_delay(
        HubContextMode::M2Hooks,
        "@worker-1 unused",
        Duration::from_millis(80),
    );
    let (rot_addr, rot_server) = spawn_context_mock_hub(Arc::clone(&rot_state)).await;
    let rot_driver = Arc::new(MockDriver::new(true));
    rot_driver.fail_next("denied actions: fatal test failure");
    let mut rot_drivers: BTreeMap<String, Arc<dyn AgentDriver>> = BTreeMap::new();
    rot_drivers.insert("worker-1".to_string(), rot_driver);
    let rot_runner = DispatcherRunner::with_tokens_and_drivers(
        test_runner_config(rot_addr),
        "tok-hub",
        &BTreeMap::new(),
        &rot_drivers,
        false,
    )
    .expect("build rotation runner")
    .with_retry_delays(&[]);
    rot_runner
        .run(RunOptions {
            dry_run: false,
            once: true,
            since_seq: Some(99),
        })
        .await
        .expect("dispatch delayed rotation turn");
    rot_server.abort();

    let rot_order = rot_state.lifecycle_order.lock().unwrap().clone();
    let rotated_pos = rot_order
        .iter()
        .position(|(kind, rid)| kind == "session_event:rotated" && rid == "drun-ctx-1")
        .expect("expected completion-time rotated session event recorded before complete");
    let rot_post_pos = rot_order
        .iter()
        .position(|(kind, rid)| kind == "post_turn" && rid == "drun-ctx-1")
        .expect("expected post_turn recorded before complete");
    let rot_complete_pos = rot_order
        .iter()
        .position(|(kind, rid)| kind == "complete" && rid == "drun-ctx-1")
        .expect("expected complete recorded");
    assert!(
        rotated_pos < rot_complete_pos && rot_post_pos < rot_complete_pos,
        "completion-time Rotated and post_turn MUST hit Hub BEFORE report_completion even with 80ms delay (order={rot_order:?})"
    );
    let rot_events = rot_state.session_event_payloads.lock().unwrap().clone();
    let rot_headers = rot_state.session_event_headers.lock().unwrap().clone();
    let rotated_idx = rot_events
        .iter()
        .position(|e| e["kind"] == "rotated")
        .expect("rotated payload");
    assert_eq!(rot_events[rotated_idx]["trusted_origin"], false);
    assert!(
        rot_events[rotated_idx]["reason"]
            .as_str()
            .is_some_and(|r| r.contains("session_cleared")),
        "expected session_cleared cause: {:?}",
        rot_events[rotated_idx]
    );
    assert_dispatched_headers_present(&rot_headers[rotated_idx], "read_review_reply", "drun-ctx-1");
}
