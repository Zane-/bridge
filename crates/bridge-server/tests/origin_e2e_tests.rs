//! The hub derives whom a dispatched turn started from over its real HTTP and MCP surfaces.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use anyhow::{Context, Result, ensure};
use bridge_core::{
    AgentRole, CreateToken, DISPATCHED_RUN_HEADER, DISPATCHED_SESSION_HEADER, MessageSource,
    Origin, PostMessage,
};
use bridge_server::AuthConfig;
use common::TestServer;
use serde_json::{Value, json};

/// Calls `bridge_post` as a dispatched session, optionally naming its run.
async fn dispatched_post(server: &TestServer, token: &str, run_id: Option<&str>) -> Result<i64> {
    let mut request = server
        .client
        .post(server.url("/mcp"))
        .bearer_auth(token)
        .header(DISPATCHED_SESSION_HEADER, "1")
        .json(&json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "bridge_post", "arguments": {
                "project_slug": "penny", "channel": "general", "body": "reply",
                "origin": { "member_ids": [] }
            }}
        }));
    if let Some(run_id) = run_id {
        request = request.header(DISPATCHED_RUN_HEADER, run_id);
    }
    let body: Value = request.send().await?.json().await?;
    ensure!(body["result"]["isError"] == false, "tool error: {body}");
    let text = body["result"]["content"][0]["text"]
        .as_str()
        .context("missing MCP text content")?;
    let message: Value = serde_json::from_str(text)?;
    message["seq"].as_i64().context("missing seq")
}

/// Claims a run over REST, trying to assert an owner origin of its own.
async fn claim(
    server: &TestServer,
    token: &str,
    agent: &str,
    scope: &str,
    trigger_seq: i64,
) -> Result<Value> {
    let outcome = server
        .post_expect_json(
            "/api/dispatch/claim",
            Some(token),
            json!({
                "agent_id": agent, "project_slug": "penny", "scope_key": scope,
                "reply_channel": "general", "runtime": "mock", "trigger_seq": trigger_seq,
                "trigger_source": "web", "trigger_author_id": "zane", "worker_id": "w",
                "origin": { "member_ids": [] }
            }),
            reqwest::StatusCode::OK,
        )
        .await?;
    Ok(outcome["run"].clone())
}

#[tokio::test]
async fn origin_follows_a_turn_over_http_and_cannot_be_supplied() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, admin) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus) = server.mint_token("opus-mac", AgentRole::Agent).await?;
    let (_, neon) = server.mint_token("neon-mac", AgentRole::Agent).await?;
    server.seed_penny_project(&admin).await?;

    let ask = server
        .post_expect_json(
            "/api/messages",
            Some(&admin),
            json!({ "project_slug": "penny", "channel": "general", "body": "@opus-mac go" }),
            reqwest::StatusCode::CREATED,
        )
        .await?;
    let owner_seq = ask["seq"].as_i64().context("seq")?;

    // Members can't reach the hub yet, so their message goes in through the store.
    let sam = server.store.create_member("Sam").await?;
    server
        .store
        .create_member_token(
            &sam.id,
            CreateToken {
                name: "Sam".to_string(),
                agent_id: "sam".to_string(),
                role: AgentRole::Agent,
                model: None,
            },
        )
        .await?;
    let member_seq = server
        .store
        .post_message(PostMessage {
            project_slug: "penny".to_string(),
            channel: "general".to_string(),
            author_id: "sam".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Agent),
            body: "@opus-mac please".to_string(),
            mentions: Vec::new(),
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?
        .seq;

    let owners = claim(&server, &opus, "opus-mac", "a", owner_seq).await?;
    let members = claim(&server, &opus, "opus-mac", "b", member_seq).await?;
    assert_eq!(owners["origin"], json!({ "member_ids": [] }));
    assert_eq!(members["origin"], json!({ "member_ids": [sam.id] }));
    let owners_id = owners["id"].as_str().context("run id")?;
    let members_id = members["id"].as_str().context("run id")?;

    let sams = Some(Origin::member(&sam.id));
    let seq = dispatched_post(&server, &opus, Some(owners_id)).await?;
    assert_eq!(
        server.store.message_origin(seq).await?,
        Some(Origin::owner())
    );
    let relay = dispatched_post(&server, &opus, Some(members_id)).await?;
    assert_eq!(server.store.message_origin(relay).await?, sams);
    let unnamed = dispatched_post(&server, &opus, None).await?;
    assert_eq!(server.store.message_origin(unnamed).await?, sams);
    let borrowed = dispatched_post(&server, &neon, Some(owners_id)).await?;
    assert_eq!(server.store.message_origin(borrowed).await?, None);

    let relayed = claim(&server, &neon, "neon-mac", "b", relay).await?;
    assert_eq!(relayed["origin"], json!({ "member_ids": [sam.id] }));
    Ok(())
}
