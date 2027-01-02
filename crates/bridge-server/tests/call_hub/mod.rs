//! A hub with voice on and a running call, shared by the call credential tests.

// Each test binary uses its own part of this.
#![allow(dead_code)]

use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use bridge_core::{AgentRole, RegisterAgent, VoiceConfig};
use bridge_server::AuthConfig;
use bridge_server::voice::VoiceRuntime;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

use crate::common::TestServer;

pub struct Hub {
    pub server: TestServer,
    pub voice: Arc<VoiceRuntime>,
    pub person: String,
    pub agent: String,
    pub other_agent: String,
    pub call: String,
}

pub async fn send(
    server: &TestServer,
    method: Method,
    path: &str,
    token: &str,
    body: Option<Value>,
) -> Result<(StatusCode, Value)> {
    let mut request = server
        .client
        .request(method, server.url(path))
        .bearer_auth(token);
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await?;
    let status = response.status();
    let value = serde_json::from_str(&response.text().await?).unwrap_or(Value::Null);
    Ok((status, value))
}

/// A hub with projects `alpha` and `beta`, and a call running in `alpha`.
pub async fn hub_with(auth: AuthConfig) -> Result<Hub> {
    let config = VoiceConfig {
        enabled: true,
        livekit_url: Some("ws://127.0.0.1:1".to_string()),
        ..VoiceConfig::default()
    };
    let voice =
        VoiceRuntime::from_config(&config, |name| Some(format!("{name}-{}", "x".repeat(32))))
            .map_err(anyhow::Error::msg)?
            .context("voice is off")?;
    let voice = Arc::new(voice);
    let server = TestServer::spawn_with(auth, Vec::new(), |state| {
        state.with_voice(Some(Arc::clone(&voice)))
    })
    .await?;
    let (_, person) = server.mint_token("owner", AgentRole::Admin).await?;
    let (_, agent) = server.mint_token("builder", AgentRole::Agent).await?;
    let (_, other_agent) = server.mint_token("reviewer", AgentRole::Agent).await?;
    for handle in ["builder", "reviewer"] {
        server
            .store
            .register_agent(RegisterAgent {
                agent_id: handle.to_string(),
                display_name: handle.to_string(),
                model: String::new(),
                environment: String::new(),
                capabilities: Vec::new(),
                avatar_url: None,
            })
            .await?;
    }
    for slug in ["alpha", "beta"] {
        let (status, body) = send(
            &server,
            Method::POST,
            "/api/projects",
            &person,
            Some(json!({ "slug": slug, "name": slug })),
        )
        .await?;
        ensure!(status.is_success(), "{status}: {body}");
    }
    let (status, call) = send(
        &server,
        Method::POST,
        "/api/projects/alpha/calls",
        &person,
        Some(json!({})),
    )
    .await?;
    ensure!(status == StatusCode::CREATED, "{status}: {call}");
    let call = call["id"].as_str().context("no call id")?.to_string();
    Ok(Hub {
        server,
        voice,
        person,
        agent,
        other_agent,
        call,
    })
}

pub async fn hub() -> Result<Hub> {
    hub_with(AuthConfig::fail_closed()).await
}

pub async fn invite(hub: &Hub, token: &str, agent_id: &str) -> Result<(StatusCode, Value)> {
    send(
        &hub.server,
        Method::POST,
        &format!("/api/calls/{}/agents", hub.call),
        token,
        Some(json!({ "agent_id": agent_id })),
    )
    .await
}

pub async fn mint(hub: &Hub, token: &str) -> Result<(StatusCode, Value)> {
    send(
        &hub.server,
        Method::POST,
        &format!("/api/calls/{}/session", hub.call),
        token,
        Some(json!({})),
    )
    .await
}

/// Invites `builder` and returns its call credential.
pub async fn session(hub: &Hub) -> Result<String> {
    let (status, body) = invite(hub, &hub.person, "builder").await?;
    ensure!(status == StatusCode::OK, "{status}: {body}");
    let (status, body) = mint(hub, &hub.agent).await?;
    ensure!(status == StatusCode::OK, "{status}: {body}");
    Ok(body["token"].as_str().context("no token")?.to_string())
}

/// Calls an MCP tool and returns whether it failed, with its text.
pub async fn tool(
    hub: &Hub,
    token: &str,
    headers: &[(&str, &str)],
    name: &str,
    arguments: Value,
) -> Result<(bool, String)> {
    let mut request = hub
        .server
        .client
        .post(hub.server.url("/mcp"))
        .bearer_auth(token)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments },
        }));
    for (header, value) in headers {
        request = request.header(*header, *value);
    }
    let response = request.send().await?;
    ensure!(response.status().is_success(), "{}", response.status());
    let body: Value = response.json().await?;
    let result = &body["result"];
    let text = result["content"][0]["text"]
        .as_str()
        .with_context(|| format!("no tool result: {body}"))?;
    Ok((
        result["isError"].as_bool().unwrap_or(false),
        text.to_string(),
    ))
}

pub async fn item(hub: &Hub, project: &str, title: &str) -> Result<String> {
    let (status, body) = send(
        &hub.server,
        Method::POST,
        "/api/items",
        &hub.person,
        Some(json!({ "project_slug": project, "title": title, "kind": "task" })),
    )
    .await?;
    ensure!(status.is_success(), "{status}: {body}");
    let id = body["id"].as_str().or_else(|| body["item"]["id"].as_str());
    Ok(id
        .with_context(|| format!("no item id: {body}"))?
        .to_string())
}
