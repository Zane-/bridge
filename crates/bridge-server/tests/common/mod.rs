//! Shared E2E test harness spawning the real `bridge-server` router on `127.0.0.1:0`.

#![allow(dead_code)]

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use bridge_connectors::{CommandOutput, CommandRunner, GitHubBridge};
use bridge_core::{AgentRole, BridgeError, BridgeResult, BridgeStore, CreateToken};
use bridge_server::memory::{EmbeddingConfig, MemoryEngine};
use bridge_server::skill_engine::SkillEngine;
use bridge_server::{
    AppState, AuthConfig, BridgeRuntimeStatus, BuildLeaseService, DiscordBridgeStatus,
    DispatchBaseline, GitHubBridgeHooks, GitHubBridgeStatus, build_router,
};
use bridge_store::SqliteStore;
use reqwest::{Client, Response, StatusCode};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

/// Recorded invocation made against [`FakeCommandRunner`].
#[derive(Debug, Clone)]
pub struct RecordedCommand {
    pub program: String,
    pub args: Vec<String>,
    pub stdin: Option<String>,
}

/// Deterministic [`CommandRunner`] double for testing `GitHubBridgeHooks` without spawning `gh`.
///
/// Default-branch commit-status API calls (`gh api repos/.../commits/...`) are routed through a
/// dedicated queue (`push_commit_api` / `push_default_branch_checks`) so background or post-sync
/// default-branch checks never race with or consume stubbed `gh pr ...` responses in unrelated
/// tests.
#[derive(Debug, Default)]
pub struct FakeCommandRunner {
    responses: Mutex<VecDeque<CommandOutput>>,
    calls: Mutex<Vec<RecordedCommand>>,
    commit_api_responses: Mutex<Option<VecDeque<CommandOutput>>>,
    commit_api_calls: Mutex<Vec<RecordedCommand>>,
}

fn is_default_branch_commit_api_call(program: &str, args: &[String]) -> bool {
    program == "gh"
        && args.first().map(String::as_str) == Some("api")
        && args
            .get(1)
            .is_some_and(|path| path.starts_with("repos/") && path.contains("/commits/"))
}

impl FakeCommandRunner {
    #[must_use]
    pub fn new(responses: Vec<CommandOutput>) -> Self {
        Self {
            responses: Mutex::new(responses.into()),
            calls: Mutex::new(Vec::new()),
            commit_api_responses: Mutex::new(None),
            commit_api_calls: Mutex::new(Vec::new()),
        }
    }

    /// Queues a response that could not be written before the server started.
    #[allow(dead_code)]
    pub fn push(&self, response: CommandOutput) {
        if let Ok(mut guard) = self.responses.lock() {
            guard.push_back(response);
        }
    }

    /// Queues one response for `gh api repos/<owner>/<repo>/commits/...` default-branch checks.
    #[allow(dead_code)]
    pub fn push_commit_api(&self, response: CommandOutput) {
        if let Ok(mut guard) = self.commit_api_responses.lock() {
            guard.get_or_insert_with(VecDeque::new).push_back(response);
        }
    }

    /// Queues the three REST responses (`commits/<branch>`, `check-runs`, `status`) needed by
    /// one [`GitHubBridge::default_branch_checks`] call.
    #[allow(dead_code)]
    pub fn push_default_branch_checks(
        &self,
        sha: &str,
        commit_message: &str,
        check_runs: &Value,
        statuses: &Value,
    ) {
        let ok = |stdout: String| CommandOutput {
            status_code: 0,
            stdout,
            stderr: String::new(),
        };
        self.push_commit_api(ok(json!({
            "sha": sha,
            "commit": { "message": commit_message },
        })
        .to_string()));
        self.push_commit_api(ok(json!({ "check_runs": check_runs }).to_string()));
        self.push_commit_api(ok(json!({ "statuses": statuses }).to_string()));
    }

    #[must_use]
    pub fn calls(&self) -> Vec<RecordedCommand> {
        self.calls
            .lock()
            .map_or_else(|_| Vec::new(), |guard| guard.clone())
    }

    #[must_use]
    pub fn commit_api_calls(&self) -> Vec<RecordedCommand> {
        self.commit_api_calls
            .lock()
            .map_or_else(|_| Vec::new(), |guard| guard.clone())
    }
}

#[async_trait]
impl CommandRunner for FakeCommandRunner {
    async fn run(
        &self,
        program: &str,
        args: &[String],
        stdin: Option<&str>,
    ) -> BridgeResult<CommandOutput> {
        let recorded = RecordedCommand {
            program: program.to_string(),
            args: args.to_vec(),
            stdin: stdin.map(ToString::to_string),
        };
        if is_default_branch_commit_api_call(program, args) {
            if let Ok(mut guard) = self.commit_api_calls.lock() {
                guard.push(recorded);
            }
            let next = self
                .commit_api_responses
                .lock()
                .map_err(|_| BridgeError::Connector("fake runner mutex poisoned".to_string()))?
                .as_mut()
                .and_then(VecDeque::pop_front);
            return next.ok_or_else(|| {
                BridgeError::Connector("no stubbed default-branch commit API response".to_string())
            });
        }
        if let Ok(mut guard) = self.calls.lock() {
            guard.push(recorded);
        }
        let next = self
            .responses
            .lock()
            .map_err(|_| BridgeError::Connector("fake runner mutex poisoned".to_string()))?
            .pop_front();
        next.ok_or_else(|| BridgeError::Connector("no stubbed gh response remaining".to_string()))
    }
}

/// Live in-process Bridge server bound to an ephemeral loopback port (`127.0.0.1:0`).
pub struct TestServer {
    pub addr: SocketAddr,
    pub base_url: String,
    pub store: Arc<dyn BridgeStore>,
    pub client: Client,
    pub gh_runner: Arc<FakeCommandRunner>,
    pub dispatch_baseline: DispatchBaseline,
    /// The served router's state, for driving background workers by hand.
    pub state: AppState,
    handle: JoinHandle<()>,
}

impl TestServer {
    pub async fn spawn(auth: AuthConfig, gh_responses: Vec<CommandOutput>) -> Result<Self> {
        Self::spawn_with(auth, gh_responses, |state| state).await
    }

    /// Like [`Self::spawn`], with the state changed before the router is built.
    pub async fn spawn_with(
        auth: AuthConfig,
        gh_responses: Vec<CommandOutput>,
        configure: impl FnOnce(AppState) -> AppState,
    ) -> Result<Self> {
        let store: Arc<dyn BridgeStore> = Arc::new(SqliteStore::open_in_memory()?);
        let gh_runner = Arc::new(FakeCommandRunner::new(gh_responses));
        let gh_bridge = Arc::new(GitHubBridge::new(
            Arc::clone(&store),
            Arc::clone(&gh_runner) as Arc<dyn CommandRunner>,
        ));
        let bridges = BridgeRuntimeStatus::new(
            GitHubBridgeStatus {
                enabled: true,
                connected: true,
                repo: Some("acme/penny".to_string()),
                last_sync_at: None,
                error: None,
                main_checks: None,
            },
            DiscordBridgeStatus::default(),
        );
        // Hermetic tests must never depend on live host `vm.loadavg` spikes.
        let build_leases = Arc::new(BuildLeaseService::new_for_test(8, 15.0, 0.0));
        let dispatch_baseline = DispatchBaseline::default();
        let baseline_for_memory = dispatch_baseline.clone();
        let memory_engine = Arc::new(
            MemoryEngine::new(
                Arc::clone(&store),
                EmbeddingConfig::lexical_only(),
                std::env::temp_dir().join(format!("bridge-test-memory-{}", uuid::Uuid::new_v4())),
            )
            .with_repo_root_resolver(move |slug| baseline_for_memory.repo_path_for(slug)),
        );
        let make_hooks = |baseline: DispatchBaseline,
                          leases: Arc<BuildLeaseService>,
                          runtime_bridges: BridgeRuntimeStatus,
                          engine: Arc<MemoryEngine>,
                          skill_engine: Option<Arc<SkillEngine>>| {
            let default_repo = runtime_bridges.snapshot().github.repo;
            let mut hooks = GitHubBridgeHooks::new(
                Arc::clone(&store),
                Arc::clone(&gh_bridge),
                default_repo,
                runtime_bridges,
            )
            .with_dispatch_baseline(baseline)
            .with_build_leases(leases)
            .with_memory_engine(engine);
            if let Some(se) = skill_engine {
                hooks = hooks.with_skill_engine(se);
            }
            Arc::new(hooks)
        };
        let hooks = make_hooks(
            dispatch_baseline.clone(),
            Arc::clone(&build_leases),
            bridges.clone(),
            Arc::clone(&memory_engine),
            None,
        );

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let base_url = format!("http://{addr}");

        let mut state = configure(
            AppState::new(
                Arc::clone(&store),
                hooks,
                auth,
                bridges.clone(),
                base_url.clone(),
            )
            .with_dispatch_baseline(dispatch_baseline)
            .with_build_leases(build_leases)
            .with_memory_engine(memory_engine),
        );
        state.hooks = make_hooks(
            state.dispatch_baseline.clone(),
            Arc::clone(&state.build_leases),
            state.bridges.clone(),
            Arc::clone(&state.memory_engine),
            Some(Arc::clone(&state.skill_engine)),
        );
        let dispatch_baseline = state.dispatch_baseline.clone();
        let router = build_router(state.clone());
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let client = Client::builder().build()?;
        Ok(Self {
            addr,
            base_url,
            store,
            client,
            gh_runner,
            dispatch_baseline,
            state,
            handle,
        })
    }

    pub async fn mint_token(&self, agent_id: &str, role: AgentRole) -> Result<(String, String)> {
        let created = self
            .store
            .create_token(CreateToken {
                name: format!("{agent_id}-{role}"),
                agent_id: agent_id.to_string(),
                role,
                model: None,
            })
            .await?;
        Ok((created.record.id, created.plaintext))
    }

    #[must_use]
    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base_url)
    }

    pub async fn get(&self, path: &str, token: Option<&str>) -> Result<Response> {
        let mut req = self.client.get(self.url(path));
        if let Some(tok) = token {
            req = req.bearer_auth(tok);
        }
        Ok(req.send().await?)
    }

    pub async fn post_json(
        &self,
        path: &str,
        token: Option<&str>,
        body: Value,
    ) -> Result<Response> {
        let mut req = self.client.post(self.url(path)).json(&body);
        if let Some(tok) = token {
            req = req.bearer_auth(tok);
        }
        Ok(req.send().await?)
    }

    pub async fn patch_json(
        &self,
        path: &str,
        token: Option<&str>,
        body: Value,
    ) -> Result<Response> {
        let mut req = self.client.patch(self.url(path)).json(&body);
        if let Some(tok) = token {
            req = req.bearer_auth(tok);
        }
        Ok(req.send().await?)
    }

    pub async fn delete(&self, path: &str, token: Option<&str>) -> Result<Response> {
        let mut req = self.client.delete(self.url(path));
        if let Some(tok) = token {
            req = req.bearer_auth(tok);
        }
        Ok(req.send().await?)
    }

    pub async fn get_json(&self, path: &str, token: Option<&str>) -> Result<Value> {
        let resp = self.get(path, token).await?;
        ensure!(
            resp.status() == StatusCode::OK,
            "GET {path} -> {}",
            resp.status()
        );
        Ok(resp.json().await?)
    }

    pub async fn post_expect_json(
        &self,
        path: &str,
        token: Option<&str>,
        body: Value,
        expected: StatusCode,
    ) -> Result<Value> {
        let resp = self.post_json(path, token, body).await?;
        ensure!(
            resp.status() == expected,
            "POST {path} expected {expected}, got {}",
            resp.status()
        );
        Ok(resp.json().await?)
    }

    pub async fn post_status(
        &self,
        path: &str,
        token: Option<&str>,
        body: Value,
    ) -> Result<StatusCode> {
        Ok(self.post_json(path, token, body).await?.status())
    }

    pub async fn patch_status(
        &self,
        path: &str,
        token: Option<&str>,
        body: Value,
    ) -> Result<StatusCode> {
        Ok(self.patch_json(path, token, body).await?.status())
    }

    pub async fn get_status(&self, path: &str, token: Option<&str>) -> Result<StatusCode> {
        Ok(self.get(path, token).await?.status())
    }

    pub async fn delete_status(&self, path: &str, token: Option<&str>) -> Result<StatusCode> {
        Ok(self.delete(path, token).await?.status())
    }

    pub async fn open_sse(&self, path: &str, token: &str) -> Result<Response> {
        let resp = self
            .client
            .get(self.url(path))
            .bearer_auth(token)
            .header("Accept", "text/event-stream")
            .send()
            .await?;
        ensure!(
            resp.status() == StatusCode::OK,
            "SSE {path} -> {}",
            resp.status()
        );
        Ok(resp)
    }

    #[must_use]
    pub fn spawn_mcp_wait(
        &self,
        token: &str,
        session_id: &str,
        arguments: Value,
    ) -> JoinHandle<Result<Value>> {
        let client = self.client.clone();
        let url = self.url("/mcp");
        let tok = token.to_string();
        let sid = session_id.to_string();
        tokio::spawn(async move {
            let resp = client
                .post(url)
                .bearer_auth(tok)
                .header("Mcp-Session-Id", sid)
                .json(&json!({
                    "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                    "params": {"name": "bridge_wait", "arguments": arguments}
                }))
                .send()
                .await?;
            ensure!(resp.status() == StatusCode::OK);
            let body: Value = resp.json().await?;
            let text = body["result"]["content"][0]["text"]
                .as_str()
                .context("missing bridge_wait text")?;
            Ok(serde_json::from_str::<Value>(text)?)
        })
    }

    pub async fn delete_json(&self, path: &str, token: Option<&str>) -> Result<Value> {
        let resp = self.delete(path, token).await?;
        ensure!(
            resp.status() == StatusCode::OK,
            "DELETE {path} -> {}",
            resp.status()
        );
        Ok(resp.json().await?)
    }

    pub async fn mcp_raw(
        &self,
        token: Option<&str>,
        session_id: Option<&str>,
        payload: Value,
    ) -> Result<Response> {
        let mut req = self.client.post(self.url("/mcp")).json(&payload);
        if let Some(tok) = token {
            req = req.bearer_auth(tok);
        }
        if let Some(sid) = session_id {
            req = req.header("Mcp-Session-Id", sid);
        }
        Ok(req.send().await?)
    }

    pub async fn mcp_initialize(&self, token: &str) -> Result<String> {
        let init_resp = self
            .mcp_raw(
                Some(token),
                None,
                json!({
                    "jsonrpc": "2.0", "id": 1, "method": "initialize",
                    "params": {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "e2e", "version": "1.0"}}
                }),
            )
            .await?;
        ensure!(init_resp.status() == StatusCode::OK);
        let sid = init_resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .context("missing Mcp-Session-Id header")?
            .to_string();
        let body: Value = init_resp.json().await?;
        ensure!(body["result"]["serverInfo"]["name"] == "bridge");

        let notif = self
            .mcp_raw(
                Some(token),
                Some(&sid),
                json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            )
            .await?;
        ensure!(notif.status() == StatusCode::ACCEPTED);
        Ok(sid)
    }

    pub async fn mcp_tool_call(
        &self,
        token: &str,
        session_id: &str,
        id: i64,
        name: &str,
        arguments: Value,
    ) -> Result<Value> {
        let resp = self
            .mcp_raw(
                Some(token),
                Some(session_id),
                json!({
                    "jsonrpc": "2.0", "id": id, "method": "tools/call",
                    "params": { "name": name, "arguments": arguments }
                }),
            )
            .await?;
        ensure!(resp.status() == StatusCode::OK);
        let body: Value = resp.json().await?;
        ensure!(
            body["result"]["isError"] == false,
            "unexpected MCP tool error: {body}"
        );
        let text = body["result"]["content"][0]["text"]
            .as_str()
            .context("missing MCP text content")?;
        Ok(serde_json::from_str(text)?)
    }

    pub async fn read_sse_until(
        resp: &mut Response,
        needles: &[&str],
        timeout: Duration,
    ) -> Result<String> {
        let mut buffer = String::new();
        let matched = tokio::time::timeout(timeout, async {
            while let Some(chunk) = resp.chunk().await? {
                buffer.push_str(&String::from_utf8_lossy(&chunk));
                if needles.iter().all(|needle| buffer.contains(needle)) {
                    return Ok::<bool, anyhow::Error>(true);
                }
            }
            Ok(false)
        })
        .await
        .context("SSE read timed out")??;
        ensure!(
            matched,
            "SSE stream did not yield expected needles {needles:?}; got:\n{buffer}"
        );
        Ok(buffer)
    }

    /// Seeds the project for tests that only hold agent tokens, which may not set `repo`.
    pub async fn seed_penny_project_as_admin(&self) -> Result<()> {
        let (_, admin) = self.mint_token("seed-admin", AgentRole::Admin).await?;
        self.seed_penny_project(&admin).await
    }

    pub async fn seed_penny_project(&self, token: &str) -> Result<()> {
        let resp = self
            .post_json(
                "/api/projects",
                Some(token),
                json!({
                    "slug": "penny", "name": "Penny", "repo": "acme/penny", "default_branch": "main",
                    "goal": "Real-time analytics and billing workspace",
                    "codepaths": ["/path/to/my-app", "https://github.com/acme/my-app"],
                    "conventions": "No unsafe; run cargo nextest",
                    "discord_channel_id": "111222333444"
                }),
            )
            .await?;
        ensure!(resp.status() == StatusCode::OK);
        Ok(())
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}
