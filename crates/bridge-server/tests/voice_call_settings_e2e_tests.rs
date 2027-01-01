//! Settings for voice calls: actions across every call, each agent's call model, and what an agent
//! is told about the project as it joins.

mod call_hub;
mod common;

use anyhow::{Context, Result, ensure};
use bridge_core::DISPATCHED_SESSION_HEADER;
use call_hub::{Hub, hub, invite, item, mint, send, tool};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

const SETTINGS: &str = "/api/voice/settings";

async fn change(hub: &Hub, patch: Value) -> Result<Value> {
    let (status, body) = send(&hub.server, Method::PUT, SETTINGS, &hub.person, Some(patch)).await?;
    ensure!(status == StatusCode::OK, "{status}: {body}");
    Ok(body)
}

/// Invites `builder` and takes what its runner is given to start the session.
async fn credential(hub: &Hub) -> Result<Value> {
    let (status, body) = invite(hub, &hub.person, "builder").await?;
    ensure!(status == StatusCode::OK, "{status}: {body}");
    let (status, body) = mint(hub, &hub.agent).await?;
    ensure!(status == StatusCode::OK, "{status}: {body}");
    Ok(body)
}

async fn call(hub: &Hub) -> Result<Value> {
    let path = format!("/api/calls/{}", hub.call);
    let (status, body) = send(&hub.server, Method::GET, &path, &hub.person, None).await?;
    ensure!(status == StatusCode::OK, "{status}: {body}");
    Ok(body)
}

#[tokio::test]
async fn settings_decide_actions_in_every_call() -> Result<()> {
    let hub = hub().await?;
    let token = credential(&hub).await?["token"]
        .as_str()
        .context("no token")?
        .to_string();
    for path in ["join", "agents/builder/call-on"] {
        let path = format!("/api/calls/{}/{path}", hub.call);
        let (status, body) = send(
            &hub.server,
            Method::POST,
            &path,
            &hub.person,
            Some(json!({})),
        )
        .await?;
        ensure!(status.is_success(), "{status}: {body}");
    }
    let post = || json!({ "project_slug": "alpha", "channel": "general", "body": "from the call" });
    let actions = format!("/api/calls/{}/actions", hub.call);

    for (setting, on) in [("always", true), ("never", false)] {
        change(&hub, json!({ "agent_actions": setting })).await?;
        let seen = call(&hub).await?;
        assert_eq!(seen["agents_can_act"], on, "{setting}: {seen}");
        assert_eq!(seen["actions_fixed"], true, "{setting}: {seen}");
        let (failed, text) = tool(&hub, &token, &[], "bridge_post", post()).await?;
        assert_eq!(failed, !on, "{setting}: {text}");
        // The call's own switch is overruled, both ways.
        for enabled in [true, false] {
            let body = Some(json!({ "enabled": enabled }));
            let (status, body) =
                send(&hub.server, Method::POST, &actions, &hub.person, body).await?;
            assert_eq!(status, StatusCode::CONFLICT, "{setting}: {body}");
        }
    }

    change(&hub, json!({ "agent_actions": "per_call" })).await?;
    let seen = call(&hub).await?;
    assert_eq!(seen["agents_can_act"], false, "{seen}");
    assert_eq!(seen["actions_fixed"], false, "{seen}");
    Ok(())
}

#[tokio::test]
async fn only_the_owner_as_a_person_changes_settings() -> Result<()> {
    let hub = hub().await?;
    let token = credential(&hub).await?["token"]
        .as_str()
        .context("no token")?
        .to_string();
    for bearer in [&hub.agent, &token] {
        let patch = Some(json!({ "agent_actions": "always" }));
        let (status, _) = send(&hub.server, Method::PUT, SETTINGS, bearer, patch).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let dispatched = hub
        .server
        .client
        .put(hub.server.url(SETTINGS))
        .bearer_auth(&hub.person)
        .header(DISPATCHED_SESSION_HEADER, "1")
        .json(&json!({ "agent_actions": "always" }))
        .send()
        .await?;
    assert_eq!(dispatched.status(), StatusCode::FORBIDDEN);
    let (status, body) = send(&hub.server, Method::GET, SETTINGS, &hub.person, None).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["agent_actions"], "per_call", "{body}");
    Ok(())
}

#[tokio::test]
async fn an_agent_joins_with_its_call_model_and_a_briefing() -> Result<()> {
    let hub = hub().await?;
    item(&hub, "alpha", "Wire up the speaker test").await?;
    item(&hub, "beta", "Another project's work").await?;
    let shelved = item(&hub, "alpha", "Shelved idea").await?;
    let path = format!("/api/items/{shelved}");
    let archive = Some(json!({ "archived": true }));
    let (status, body) = send(&hub.server, Method::PATCH, &path, &hub.person, archive).await?;
    ensure!(status == StatusCode::OK, "{status}: {body}");

    let plain = credential(&hub).await?;
    assert_eq!(plain.get("model"), None, "{plain}");

    let saved = change(
        &hub,
        json!({
            "instructions": "  Lead with what is blocked.  ",
            "models": { "Builder": { "model": " haiku ", "effort": "low" } },
        }),
    )
    .await?;
    assert_eq!(saved["instructions"], "Lead with what is blocked.");
    assert_eq!(saved["models"]["builder"]["model"], "haiku", "{saved}");

    let joined = credential(&hub).await?;
    assert_eq!(
        joined["model"],
        json!({ "model": "haiku", "effort": "low" })
    );
    let briefing = joined["briefing"].as_str().context("no briefing")?;
    assert!(briefing.contains("Wire up the speaker test"), "{briefing}");
    assert!(
        briefing.contains("Lead with what is blocked."),
        "{briefing}"
    );
    assert!(!briefing.contains("Another project"), "{briefing}");
    assert!(!briefing.contains("Shelved idea"), "{briefing}");

    // Clearing goes back to the agent's usual model, and leaves the rest.
    let cleared = change(&hub, json!({ "models": { "builder": null } })).await?;
    assert_eq!(cleared["models"], json!({}), "{cleared}");
    assert_eq!(cleared["instructions"], "Lead with what is blocked.");
    assert_eq!(credential(&hub).await?.get("model"), None);

    for (patch, expected) in [
        (
            json!({ "models": { "nobody": { "model": "haiku" } } }),
            StatusCode::NOT_FOUND,
        ),
        (
            json!({ "models": { "builder": { "model": "haiku --dangerous" } } }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({ "instructions": "x".repeat(4_001) }),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let (status, body) = send(
            &hub.server,
            Method::PUT,
            SETTINGS,
            &hub.person,
            Some(patch.clone()),
        )
        .await?;
        assert_eq!(status, expected, "{patch}: {body}");
    }
    Ok(())
}
