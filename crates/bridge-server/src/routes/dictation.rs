//! In-house context-aware live dictation polishing endpoint (`POST /api/dictation/polish`).
//!
//! Combines fast Hub store context enrichment (registered agents, recent channel messages, open
//! work items, and git branches) with a zero-config deterministic local normalizer
//! ([`super::dictation_local::polish_locally`]) and an optional fast LLM polisher
//! ([`super::dictation_llm::polish_with_llm`]). LLM outages, timeouts, secrets, or guardrail
//! rejections gracefully fall back to the local normalizer and never return `5xx`.

use std::time::Instant;

use axum::extract::{Extension, State};
use axum::routing::post;
use axum::{Json, Router};
use bridge_mcp::McpCaller;
use serde::{Deserialize, Serialize};

use super::dictation_context::{enrich_context, sanitize_context};
use super::dictation_llm::{LlmConfig, polish_with_llm};
use super::dictation_local::polish_locally;
use crate::error::{ApiError, ApiResult};
use crate::routes::extract_caller;
use crate::state::AppState;

/// Maximum accepted byte length of `raw_text` (`16 KiB`).
pub const MAX_RAW_TEXT_BYTES: usize = 16_384;

/// Mounts `POST /api/dictation/polish`.
pub fn routes() -> Router<AppState> {
    Router::new().route("/api/dictation/polish", post(polish_dictation))
}

/// Recent chat message context provided by the client or enriched from the Hub store.
#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct PolishMessageContext {
    /// Optional sender handle or display name.
    #[serde(default)]
    pub sender: Option<String>,
    /// Message text body (truncated safely on ingest).
    #[serde(default)]
    pub body: String,
}

/// Agent handle and optional display name used for spoken `@agent` mention resolution.
#[derive(Debug, Default, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct PolishAgentHint {
    /// Canonical agent handle (e.g. `"neon-mac"`).
    pub agent_id: String,
    /// Optional human-readable display name.
    #[serde(default)]
    pub display_name: Option<String>,
}

/// Request payload for `POST /api/dictation/polish`.
#[derive(Debug, Default, Clone, Deserialize, Serialize)]
pub struct DictationPolishRequest {
    /// Raw dictated transcript to polish (rejected with `400` if `> 16_384` bytes).
    #[serde(default)]
    pub raw_text: String,
    /// Optional composer text preceding the dictated segment.
    #[serde(default)]
    pub draft_prefix: Option<String>,
    /// Optional active project slug used for best-effort Hub context enrichment.
    #[serde(default)]
    pub project_slug: Option<String>,
    /// Optional active channel name (e.g. `"general"`, `"reviews"`).
    #[serde(default)]
    pub channel: Option<String>,
    /// Recent channel messages (capped to last 10).
    #[serde(default)]
    pub recent_messages: Vec<PolishMessageContext>,
    /// Known agent handles/display names for `@mention` normalization.
    #[serde(default)]
    pub agents: Vec<PolishAgentHint>,
    /// Context vocabulary hints: filenames, branches, symbols (capped to 120).
    #[serde(default)]
    pub candidates: Vec<String>,
    /// Optional speech recognizer N-best alternatives (capped to 6).
    #[serde(default)]
    pub alternatives: Vec<String>,
}

/// Response payload for `POST /api/dictation/polish`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DictationPolishResponse {
    /// Polished (or unchanged passthrough) transcript text.
    pub polished: String,
    /// `true` when `polished` differs from the trimmed `raw_text`.
    pub changed: bool,
    /// Which stage produced `polished`: `"llm"`, `"local"`, or `"passthrough"`.
    pub source: &'static str,
    /// End-to-end processing time in milliseconds.
    pub latency_ms: u64,
}

/// Test-only request extension allowing hermetic `LlmConfig` injection without mutating env vars.
#[cfg(test)]
#[derive(Clone)]
struct DictationLlmOverride(Option<LlmConfig>);

/// `POST /api/dictation/polish`
async fn polish_dictation(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    #[cfg(test)] llm_override: Option<Extension<DictationLlmOverride>>,
    Json(req): Json<DictationPolishRequest>,
) -> ApiResult<Json<DictationPolishResponse>> {
    let caller = extract_caller(caller_ext)?;

    if req.raw_text.len() > MAX_RAW_TEXT_BYTES {
        return Err(ApiError::bad_request(format!(
            "raw_text exceeds maximum length of {MAX_RAW_TEXT_BYTES} bytes"
        )));
    }

    let raw_trimmed = req.raw_text.trim();
    if raw_trimmed.is_empty() {
        return Ok(Json(DictationPolishResponse {
            polished: String::new(),
            changed: false,
            source: "passthrough",
            latency_ms: 0,
        }));
    }

    let started = Instant::now();
    let mut ctx = sanitize_context(&req);
    enrich_context(&state, &caller, &mut ctx).await;

    #[cfg(test)]
    let llm_cfg = match llm_override {
        Some(Extension(DictationLlmOverride(cfg))) => cfg,
        None => LlmConfig::from_env(),
    };
    #[cfg(not(test))]
    let llm_cfg = LlmConfig::from_env();

    let (polished, source) = if let Some(cfg) = llm_cfg
        && let Some(llm_polished) = polish_with_llm(raw_trimmed, &ctx, &cfg).await
    {
        (llm_polished, "llm")
    } else {
        let local = polish_locally(raw_trimmed, &ctx);
        let src = if local == raw_trimmed {
            "passthrough"
        } else {
            "local"
        };
        (local, src)
    };

    let changed = polished != raw_trimmed;
    let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    Ok(Json(DictationPolishResponse {
        polished,
        changed,
        source,
        latency_ms,
    }))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use bridge_core::{
        BridgeStore, CreateItem, MessageSource, PostMessage, RegisterAgent, UpsertProject,
    };
    use bridge_mcp::NoopBridgeHooks;
    use bridge_store::SqliteStore;
    use reqwest::StatusCode;
    use serde_json::{Value, json};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;
    use crate::auth::AuthConfig;
    use crate::hooks::BridgeRuntimeStatus;
    use crate::http::build_router;
    use crate::routes::dictation_context::PolishContext;
    use crate::routes::dictation_llm::LlmProviderKind;

    fn test_state() -> (AppState, Arc<SqliteStore>) {
        let store = Arc::new(SqliteStore::open_in_memory().unwrap());
        let dyn_store: Arc<dyn BridgeStore> = store.clone();
        let state = AppState::new(
            dyn_store,
            Arc::new(NoopBridgeHooks),
            AuthConfig::dev_no_auth(),
            BridgeRuntimeStatus::default(),
            "http://127.0.0.1:0",
        );
        (state, store)
    }

    async fn post_polish(
        state: AppState,
        llm_override: Option<LlmConfig>,
        payload: Value,
    ) -> (StatusCode, Value) {
        let app = build_router(state).layer(Extension(DictationLlmOverride(llm_override)));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let resp = reqwest::Client::new()
            .post(format!("http://{addr}/api/dictation/polish"))
            .json(&payload)
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let body: Value = resp.json().await.unwrap();
        srv.abort();
        (status, body)
    }

    async fn spawn_mock_llm(
        response_body: String,
        delay: Duration,
    ) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&hits);
        let handle = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                hits_bg.fetch_add(1, Ordering::SeqCst);
                let body = response_body.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let _ = stream.read(&mut buf).await;
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        (format!("http://{addr}"), hits, handle)
    }

    #[test]
    fn polish_locally_fixes_homophones_mentions_compounds_and_symbols() {
        let ctx = PolishContext {
            agents: vec![PolishAgentHint {
                agent_id: "neon-mac".into(),
                display_name: Some("Neon".into()),
            }],
            candidates: vec![
                "main".into(),
                "BridgeStore".into(),
                "Cargo.toml".into(),
                "polish_locally".into(),
            ],
            ..Default::default()
        };
        assert_eq!(
            polish_locally("talking about the Maine branch", &ctx),
            "talking about the main branch"
        );
        assert_eq!(
            polish_locally("merge into Maine and push to Maine", &ctx),
            "merge into main and push to main"
        );
        assert_eq!(
            polish_locally("re base on Maine in the work tree with auto merge", &ctx),
            "rebase on main in the worktree with auto-merge"
        );
        assert_eq!(
            polish_locally("visiting Portland, Maine", &ctx),
            "visiting Portland, Maine"
        );
        assert_eq!(
            polish_locally("hey at neon mac, check bridgestore and cargo.toml.", &ctx),
            "hey @neon-mac, check BridgeStore and Cargo.toml."
        );
        assert_eq!(
            polish_locally("clear the cash and run a sequel query in sequel lite", &ctx),
            "clear the cache and run a SQL query in SQLite"
        );
        assert_eq!(
            polish_locally("keep the dependency deck in sink with origin/Maine", &ctx),
            "keep the dependency DAG in sync with origin/main"
        );
        assert_eq!(
            polish_locally(
                "paid in cash for the movie sequel, left the pitch deck by the kitchen sink",
                &ctx
            ),
            "paid in cash for the movie sequel, left the pitch deck by the kitchen sink"
        );
    }

    #[tokio::test]
    async fn empty_oversized_and_hub_enriched_local_polish_routes() {
        let (state, store) = test_state();
        store
            .upsert_project(UpsertProject {
                slug: "demo".into(),
                name: "Demo".into(),
                repo: None,
                default_branch: Some("main".into()),
                goal: None,
                codepaths: Some(vec!["crates/bridge-server/src/routes/dictation.rs".into()]),
                conventions: None,
                discord_channel_id: None,
                discord_webhook_url: None,
            })
            .await
            .unwrap();
        store
            .register_agent(RegisterAgent {
                agent_id: "neon-mac".into(),
                display_name: "Neon".into(),
                model: String::new(),
                environment: String::new(),
                capabilities: Vec::new(),
                avatar_url: None,
            })
            .await
            .unwrap();
        store
            .post_message(PostMessage {
                project_slug: "demo".into(),
                channel: "general".into(),
                author_id: "owner".into(),
                author_display: None,
                author_role: None,
                body: "Please inspect DictationPolishRequest before merge".into(),
                mentions: Vec::new(),
                source: MessageSource::Web,
                external_ref: None,
            })
            .await
            .unwrap();
        let item: CreateItem = serde_json::from_value(json!({
            "project_slug": "demo", "external_id": "BR-42", "title": "Fix SqliteStore lock",
            "kind": "task", "author_id": "owner", "branch": "bridge/neon-mac/dictation"
        }))
        .unwrap();
        store.create_item(item).await.unwrap();

        let (st, body) = post_polish(state.clone(), None, json!({ "raw_text": "   " })).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(
            body,
            json!({ "polished": "", "changed": false, "source": "passthrough", "latency_ms": 0 })
        );

        let (st, _) = post_polish(
            state.clone(),
            None,
            json!({ "raw_text": "a".repeat(MAX_RAW_TEXT_BYTES + 1) }),
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        let (st, body) = post_polish(
            state,
            None,
            json!({
                "raw_text": "at neon mac check dictationpolishrequest and sqlitestore on Maine",
                "project_slug": "demo",
                "channel": "general"
            }),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(
            body["polished"],
            "@neon-mac check DictationPolishRequest and SqliteStore on main"
        );
        assert_eq!(
            (body["changed"].as_bool(), body["source"].as_str()),
            (Some(true), Some("local"))
        );
    }

    #[tokio::test]
    async fn mock_llm_happy_gemini_timeout_divergence_and_secret_skip() {
        let (state, _store) = test_state();
        let make_oai = |base: String, timeout_ms| LlmConfig {
            kind: LlmProviderKind::OpenAiCompat,
            base_url: format!("{base}/v1"),
            model: "local-fast".into(),
            api_key: None,
            timeout: Duration::from_millis(timeout_ms),
        };

        // 1. OpenAI-compatible happy path -> source: "llm".
        let ok = json!({"choices":[{"message":{"content":"{\"polished\":\"@neon-mac rebase onto main\"}"}}]}).to_string();
        let (base, hits, h1) = spawn_mock_llm(ok, Duration::ZERO).await;
        let (st, body) = post_polish(
            state.clone(),
            Some(make_oai(base, 1_500)),
            json!({"raw_text":"at neon mac re base onto Maine","agents":[{"agent_id":"neon-mac"}]}),
        )
        .await;
        h1.abort();
        assert_eq!((st, hits.load(Ordering::SeqCst)), (StatusCode::OK, 1));
        assert_eq!(body["polished"], "@neon-mac rebase onto main");
        assert_eq!(
            (body["changed"].as_bool(), body["source"].as_str()),
            (Some(true), Some("llm"))
        );

        // 2. Gemini happy path -> source: "llm".
        let gem_ok = json!({"candidates":[{"content":{"parts":[{"text":"{\"polished\":\"check the main branch\"}"}]}}]}).to_string();
        let (base, hits, h_gem) = spawn_mock_llm(gem_ok, Duration::ZERO).await;
        let gem_cfg = LlmConfig {
            kind: LlmProviderKind::Gemini,
            base_url: base,
            model: "gemini-2.5-flash-lite".into(),
            api_key: Some("test-key".into()),
            timeout: Duration::from_millis(1_500),
        };
        let (st, body) = post_polish(
            state.clone(),
            Some(gem_cfg),
            json!({ "raw_text": "check the Maine branch" }),
        )
        .await;
        h_gem.abort();
        assert_eq!((st, hits.load(Ordering::SeqCst)), (StatusCode::OK, 1));
        assert_eq!(
            (body["polished"].as_str(), body["source"].as_str()),
            (Some("check the main branch"), Some("llm"))
        );

        // 3. Timeout fallback -> source: "local".
        let (base, hits, h2) = spawn_mock_llm("{}".into(), Duration::from_millis(300)).await;
        let (st, body) = post_polish(
            state.clone(),
            Some(make_oai(base, 60)),
            json!({ "raw_text": "talking about the Maine branch" }),
        )
        .await;
        h2.abort();
        assert_eq!((st, hits.load(Ordering::SeqCst)), (StatusCode::OK, 1));
        assert_eq!(
            (body["polished"].as_str(), body["source"].as_str()),
            (Some("talking about the main branch"), Some("local"))
        );

        // 4. Hallucination / length-divergence rejection -> source: "local".
        let wild = json!({"choices":[{"message":{"content":"{\"polished\":\"Sure! Here is a long explanation about git branching, workflows, rebasing, and merge strategies.\"}"}}]}).to_string();
        let (base, hits, h3) = spawn_mock_llm(wild, Duration::ZERO).await;
        let (st, body) = post_polish(
            state.clone(),
            Some(make_oai(base, 1_500)),
            json!({ "raw_text": "talking about the Maine branch" }),
        )
        .await;
        h3.abort();
        assert_eq!((st, hits.load(Ordering::SeqCst)), (StatusCode::OK, 1));
        assert_eq!(
            (body["polished"].as_str(), body["source"].as_str()),
            (Some("talking about the main branch"), Some("local"))
        );

        // 5. Secret detected in raw_text -> skip LLM (0 hits) and fall back to local.
        let (base, hits, h4) = spawn_mock_llm("{}".into(), Duration::ZERO).await;
        let fake_tok = format!("ghp_{}", "a1B2".repeat(9));
        let (st, body) = post_polish(
            state,
            Some(make_oai(base, 1_500)),
            json!({ "raw_text": format!("rotate {fake_tok} on the Maine branch") }),
        )
        .await;
        h4.abort();
        assert_eq!((st, hits.load(Ordering::SeqCst)), (StatusCode::OK, 0));
        assert_eq!(
            body["polished"],
            format!("rotate {fake_tok} on the main branch")
        );
        assert_eq!(body["source"], "local");
    }
}
