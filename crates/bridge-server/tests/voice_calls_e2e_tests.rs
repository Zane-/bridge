//! Voice calls: who may start and join one, what the tokens allow, and what the worker's secret
//! opens.

mod common;

use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bridge_core::{
    AgentRole, CreateInvite, DISPATCHED_SESSION_HEADER, HubEvent, MemberRole, RedeemInvite,
    VoiceConfig,
};
use bridge_server::AuthConfig;
use bridge_server::voice::VoiceRuntime;
use common::TestServer;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

const WORKER: &str = "worker-secret-for-tests-0123456789abcdef";
const API_SECRET: &str = "livekit-api-secret-for-tests";

struct Hub {
    server: TestServer,
    person: String,
    agent: String,
}

async fn hub() -> Result<Hub> {
    let config = VoiceConfig {
        enabled: true,
        // Nothing listens here: closing a room fails and is only logged.
        livekit_url: Some("ws://127.0.0.1:1".to_string()),
        ..VoiceConfig::default()
    };
    let voice = VoiceRuntime::from_config(&config, |name| {
        Some(if name == config.worker_token_env {
            WORKER.to_string()
        } else if name == config.api_secret_env {
            API_SECRET.to_string()
        } else {
            "api-key".to_string()
        })
    })
    .map_err(anyhow::Error::msg)?
    .context("voice is off")?;
    let server = TestServer::spawn_with(AuthConfig::fail_closed(), Vec::new(), |state| {
        state.with_voice(Some(Arc::new(voice)))
    })
    .await?;
    let (_, person) = server.mint_token("owner", AgentRole::Admin).await?;
    let (_, agent) = server.mint_token("builder", AgentRole::Agent).await?;
    let project = server
        .post_json(
            "/api/projects",
            Some(&person),
            json!({ "slug": "alpha", "name": "alpha" }),
        )
        .await?;
    ensure!(project.status().is_success(), "{}", project.status());
    Ok(Hub {
        server,
        person,
        agent,
    })
}

async fn send(
    server: &TestServer,
    method: Method,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> Result<(StatusCode, Value)> {
    let mut request = server.client.request(method, server.url(path));
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await?;
    let status = response.status();
    let value = serde_json::from_str(&response.text().await?).unwrap_or(Value::Null);
    Ok((status, value))
}

async fn post(hub: &Hub, path: &str, token: &str, body: Value) -> Result<(StatusCode, Value)> {
    send(&hub.server, Method::POST, path, Some(token), Some(body)).await
}

async fn start(hub: &Hub) -> Result<String> {
    let (status, call) = post(hub, "/api/projects/alpha/calls", &hub.person, json!({})).await?;
    ensure!(status == StatusCode::CREATED, "{status}: {call}");
    Ok(call["id"].as_str().context("no id")?.to_string())
}

fn claims(token: &Value) -> Result<Value> {
    let payload = token
        .as_str()
        .and_then(|token| token.split('.').nth(1))
        .context("not a JWT")?;
    Ok(serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload)?)?)
}

#[tokio::test]
async fn a_hub_without_voice_settings_has_no_calls() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, person) = server.mint_token("owner", AgentRole::Admin).await?;
    let (status, body) = send(&server, Method::GET, "/api/voice", Some(&person), None).await?;
    assert_eq!(
        (status, body),
        (StatusCode::OK, json!({ "enabled": false }))
    );
    let (status, _) = send(
        &server,
        Method::POST,
        "/api/projects/alpha/calls",
        Some(&person),
        Some(json!({})),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = send(
        &server,
        Method::GET,
        "/api/voice/worker/events",
        Some(WORKER),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn a_person_starts_joins_and_leaves_a_call() -> Result<()> {
    let hub = hub().await?;
    let mut events = hub.server.store.subscribe();
    let id = start(&hub).await?;

    let (status, again) = post(&hub, "/api/projects/alpha/calls", &hub.person, json!({})).await?;
    assert_eq!(
        (status, again["id"].as_str()),
        (StatusCode::OK, Some(id.as_str()))
    );
    let (status, _) = post(&hub, "/api/projects/nope/calls", &hub.person, json!({})).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, joined) = post(
        &hub,
        &format!("/api/calls/{id}/join"),
        &hub.person,
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{joined}");
    assert_eq!(joined["identity"], "user:owner");
    assert_eq!(joined["call"]["participants"][0]["handle"], "owner");
    assert!(!joined.to_string().contains(API_SECRET));
    let claims = claims(&joined["token"])?;
    assert_eq!(claims["sub"], "user:owner");
    assert_eq!(claims["video"]["room"], format!("bridge-call-{id}"));
    assert_eq!(claims["video"]["canPublish"], true);
    assert!(claims["video"].get("roomCreate").is_none());

    let (status, left) = post(
        &hub,
        &format!("/api/calls/{id}/leave"),
        &hub.person,
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(left["ended_by"], "owner", "the last person left: {left}");
    let (status, _) = post(
        &hub,
        &format!("/api/calls/{id}/join"),
        &hub.person,
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT);

    let mut seen = 0;
    while let Ok(event) = events.try_recv() {
        if let HubEvent::CallUpdated(call) = event {
            assert_eq!(call.id, id);
            seen += 1;
        }
    }
    assert_eq!(seen, 3, "started, joined, left");

    // An ended call does not stand in the way of the next one.
    assert_ne!(start(&hub).await?, id);
    Ok(())
}

#[tokio::test]
async fn agents_and_dispatched_sessions_cannot_change_calls() -> Result<()> {
    let hub = hub().await?;
    let id = start(&hub).await?;
    let paths = [
        "/api/projects/alpha/calls".to_string(),
        format!("/api/calls/{id}/join"),
        format!("/api/calls/{id}/leave"),
        format!("/api/calls/{id}/end"),
    ];
    for path in &paths {
        let (status, _) = post(&hub, path, &hub.agent, json!({})).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "agent: {path}");

        let dispatched = hub
            .server
            .client
            .post(hub.server.url(path))
            .bearer_auth(&hub.person)
            .header(DISPATCHED_SESSION_HEADER, "1")
            .json(&json!({}))
            .send()
            .await?;
        assert_eq!(
            dispatched.status(),
            StatusCode::FORBIDDEN,
            "dispatched: {path}"
        );
    }
    let call = hub.server.store.get_call(&id).await?.context("no call")?;
    assert!(call.is_active() && call.participants.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_member_ends_only_a_call_they_are_in() -> Result<()> {
    let hub = hub().await?;
    let store = &hub.server.store;
    let invite = store
        .create_invite(CreateInvite {
            project_slug: "alpha".to_string(),
            role: MemberRole::Contributor,
            created_by: "owner".to_string(),
            expires_in_secs: None,
        })
        .await?;
    let kim = store
        .redeem_invite(RedeemInvite {
            code: invite.code,
            handle: "kim".to_string(),
            display_name: None,
        })
        .await?
        .token
        .plaintext;
    let id = start(&hub).await?;
    let end = format!("/api/calls/{id}/end");

    let (status, _) = post(&hub, &end, &kim, json!({})).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, joined) = post(&hub, &format!("/api/calls/{id}/join"), &kim, json!({})).await?;
    assert_eq!(status, StatusCode::OK, "{joined}");
    let (status, call) = post(&hub, &end, &kim, json!({})).await?;
    assert_eq!(status, StatusCode::OK, "{call}");
    assert_eq!(call["ended_by"], "kim");
    Ok(())
}

#[tokio::test]
async fn the_worker_secret_opens_the_worker_routes_and_nothing_else() -> Result<()> {
    let hub = hub().await?;
    let id = start(&hub).await?;
    let token_path = format!("/api/voice/worker/calls/{id}/token");
    let left_path = format!("/api/voice/worker/calls/{id}/participants/owner/left");
    let routes = [
        (Method::GET, "/api/voice/worker/events"),
        (Method::POST, token_path.as_str()),
        (Method::POST, left_path.as_str()),
    ];
    for (method, path) in &routes {
        for credential in [None, Some(hub.person.as_str()), Some("wrong")] {
            let (status, _) = send(
                &hub.server,
                method.clone(),
                path,
                credential,
                Some(json!({ "identity": "worker" })),
            )
            .await?;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}");
        }
    }
    for path in ["/api/projects", "/api/voice", "/api/projects/alpha/calls"] {
        let (status, _) = send(&hub.server, Method::GET, path, Some(WORKER), None).await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
    }

    let mut stream = hub
        .server
        .client
        .get(hub.server.url("/api/voice/worker/events"))
        .bearer_auth(WORKER)
        .send()
        .await?;
    let first = stream.chunk().await?.context("stream ended")?;
    let first = String::from_utf8_lossy(&first);
    assert!(
        first.contains("event: snapshot") && first.contains(&id),
        "{first}"
    );

    let (status, ear) = post(&hub, &token_path, WORKER, json!({ "identity": "worker" })).await?;
    assert_eq!(status, StatusCode::OK, "{ear}");
    assert_eq!(claims(&ear["token"])?["video"]["canPublish"], false);
    for identity in ["agent:builder", "user:owner"] {
        let (status, _) = post(&hub, &token_path, WORKER, json!({ "identity": identity })).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{identity}");
    }

    let (status, joined) = post(
        &hub,
        &format!("/api/calls/{id}/join"),
        &hub.person,
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{joined}");
    let (status, call) = post(&hub, &left_path, WORKER, json!({})).await?;
    assert_eq!(status, StatusCode::OK);
    assert!(call["ended_at"].is_string(), "{call}");
    let (status, _) = post(&hub, &token_path, WORKER, json!({ "identity": "worker" })).await?;
    assert_eq!(status, StatusCode::CONFLICT);
    Ok(())
}
