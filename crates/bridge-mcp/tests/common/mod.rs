//! Shared test helpers, `RecordingHooks`, and loopback server launcher.

#![allow(dead_code, unused_imports)]

mod mock_store;
mod mock_store_ops;
mod mock_store_orchestrator;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::Router;
use axum::extract::Extension;
use bridge_core::{AgentRole, BridgeError, BridgeResult, ReviewRecord, WorkItem};
use bridge_mcp::{BridgeHooks, McpCaller, McpState, mcp_router};
use serde_json::{Value, json};
use tokio::net::TcpListener;

pub use mock_store::MockStore;

/// Recording [`BridgeHooks`] double verifying GitHub sync & review mirror calls.
#[derive(Default)]
pub struct RecordingHooks {
    pub sync_calls: Mutex<Vec<(String, Option<Vec<u64>>)>>,
    pub review_calls: Mutex<Vec<(String, String)>>,
}

#[async_trait]
impl BridgeHooks for RecordingHooks {
    async fn sync_github(
        &self,
        project: &str,
        pr_numbers: Option<Vec<u64>>,
    ) -> BridgeResult<Value> {
        self.sync_calls
            .lock()
            .map_err(|err| BridgeError::Connector(err.to_string()))?
            .push((project.to_string(), pr_numbers.clone()));
        Ok(json!({
            "synced": true,
            "project": project,
            "pr_numbers": pr_numbers,
        }))
    }

    async fn post_github_review(
        &self,
        item: &WorkItem,
        review: &ReviewRecord,
    ) -> BridgeResult<Option<String>> {
        self.review_calls
            .lock()
            .map_err(|err| BridgeError::Connector(err.to_string()))?
            .push((item.id.clone(), review.id.clone()));
        Ok(Some(format!(
            "https://github.com/org/repo/pull/{}#issuecomment-1",
            item.pr_number.unwrap_or(1)
        )))
    }
}

/// Spawns `mcp_router` on an ephemeral loopback port, optionally injecting a fixed [`McpCaller`].
pub async fn spawn_mcp_server(
    state: Arc<McpState>,
    caller: Option<McpCaller>,
) -> BridgeResult<(SocketAddr, tokio::task::JoinHandle<()>)> {
    let mut app: Router = mcp_router(state);
    if let Some(c) = caller {
        app = app.layer(Extension(c));
    }
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|err| BridgeError::Connector(err.to_string()))?;
    let addr = listener
        .local_addr()
        .map_err(|err| BridgeError::Connector(err.to_string()))?;
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((addr, handle))
}

/// Sends a JSON-RPC `tools/call` request and returns `(is_error, parsed_payload_json)`.
pub async fn call_tool(
    client: &reqwest::Client,
    base_url: &str,
    name: &str,
    arguments: Value,
) -> BridgeResult<(bool, Value)> {
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": name,
            "arguments": arguments,
        }
    });
    let resp: Value = client
        .post(format!("{base_url}/mcp"))
        .json(&body)
        .send()
        .await
        .map_err(|err| BridgeError::Connector(err.to_string()))?
        .json()
        .await
        .map_err(|err| BridgeError::Connector(err.to_string()))?;
    if let Some(err) = resp.get("error") {
        return Err(BridgeError::Connector(format!(
            "unexpected jsonrpc protocol error for {name}: {err}"
        )));
    }
    let result = resp
        .get("result")
        .ok_or_else(|| BridgeError::Connector("result missing".to_string()))?;
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let text = result["content"][0]["text"]
        .as_str()
        .ok_or_else(|| BridgeError::Connector("content text missing".to_string()))?;
    let parsed: Value = serde_json::from_str(text)
        .map_err(|err| BridgeError::Connector(format!("invalid JSON tool content: {err}")))?;
    Ok((is_error, parsed))
}

pub fn make_caller(agent_id: &str, role: AgentRole) -> McpCaller {
    McpCaller::new(agent_id, role)
}
