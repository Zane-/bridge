//! Voice calls: who may start and join one, what the tokens allow, what the worker's secret opens,
//! and what reaches the transcript.

mod common;

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bridge_core::{
    AgentRole, CreateInvite, DISPATCHED_SESSION_HEADER, HubEvent, MemberRole, ParticipantKind,
    RedeemInvite, VoiceConfig,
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

/// Signs `handle` in as a member of alpha and returns their token.
async fn member(hub: &Hub, handle: &str) -> Result<String> {
    let store = &hub.server.store;
    let invite = store
        .create_invite(CreateInvite {
            project_slug: "alpha".to_string(),
            role: MemberRole::Contributor,
            created_by: "owner".to_string(),
            expires_in_secs: None,
        })
        .await?;
    let redeemed = store
        .redeem_invite(RedeemInvite {
            code: invite.code,
            handle: handle.to_string(),
            display_name: None,
        })
        .await?;
    Ok(redeemed.token.plaintext)
}

#[tokio::test]
async fn a_member_ends_only_a_call_they_are_in() -> Result<()> {
    let hub = hub().await?;
    let kim = member(&hub, "kim").await?;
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
    let transcript_path = format!("/api/voice/worker/calls/{id}/transcript");
    let speech_path = format!("/api/voice/worker/calls/{id}/speech/any");
    let routes = [
        (Method::GET, "/api/voice/worker/events"),
        (Method::POST, token_path.as_str()),
        (Method::POST, left_path.as_str()),
        (Method::POST, transcript_path.as_str()),
        (Method::POST, speech_path.as_str()),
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

/// Posts the owner's speech as the worker hears it, and returns the line the hub kept.
async fn say(hub: &Hub, id: &str, utterance: &str, text: &str, done: bool) -> Result<Value> {
    let (status, body) = post(
        hub,
        &format!("/api/voice/worker/calls/{id}/transcript"),
        WORKER,
        json!({ "identity": "user:owner", "utterance_id": utterance, "text": text,
                "final": done, "started_at_ms": 1_000 }),
    )
    .await?;
    ensure!(status == StatusCode::OK, "{status}: {body}");
    Ok(body["line"].clone())
}

async fn transcript(hub: &Hub, id: &str) -> Result<Value> {
    let path = format!("/api/calls/{id}/transcript");
    let (status, body) = send(&hub.server, Method::GET, &path, Some(&hub.person), None).await?;
    ensure!(status == StatusCode::OK, "{status}: {body}");
    Ok(body)
}

async fn join(hub: &Hub, id: &str) -> Result<()> {
    let path = format!("/api/calls/{id}/join");
    let (status, body) = post(hub, &path, &hub.person, json!({})).await?;
    ensure!(status == StatusCode::OK, "{status}: {body}");
    Ok(())
}

#[tokio::test]
async fn captions_reach_the_app_and_only_finished_lines_are_stored_masked() -> Result<()> {
    let hub = hub().await?;
    let id = start(&hub).await?;
    join(&hub, &id).await?;
    let mut events = hub.server.store.subscribe();
    let secret = format!("gh{}{}", "p_", "a1B2".repeat(9));

    say(&hub, &id, "u1", "the token is", false).await?;
    let line = say(&hub, &id, "u1", &format!("the token is {secret}"), true).await?;
    assert_eq!(line["handle"], "owner");
    // A revision that arrives after the line finished changes nothing.
    assert_eq!(say(&hub, &id, "u1", "the token", false).await?, Value::Null);
    // An empty final line clears a caption and stores nothing.
    say(&hub, &id, "u2", "um", false).await?;
    say(&hub, &id, "u2", "", true).await?;

    let stored = transcript(&hub, &id).await?;
    assert_eq!(stored.as_array().map(Vec::len), Some(1), "{stored}");
    let text = stored[0]["text"].as_str().context("no text")?;
    assert!(text.starts_with("the token is "), "{text}");
    assert!(!text.contains(&secret), "{text}");
    assert_eq!(stored[0]["final"], true);

    let mut captions = Vec::new();
    while let Ok(event) = events.try_recv() {
        match event {
            HubEvent::Caption(line) => {
                assert!(!line.text.contains(&secret), "{}", line.text);
                captions.push((line.utterance_id, line.is_final));
            }
            // Speech is not a message, so it can't wake an agent or reach Discord.
            other => anyhow::bail!("unexpected event {}", other.event_name()),
        }
    }
    let seen: Vec<_> = captions.iter().map(|(u, f)| (u.as_str(), *f)).collect();
    assert_eq!(
        seen,
        [("u1", false), ("u1", true), ("u2", false), ("u2", true)]
    );

    let path = format!("/api/voice/worker/calls/{id}/transcript");
    for identity in ["agent:builder", "user:stranger", "owner"] {
        let line = json!({ "identity": identity, "utterance_id": "u3", "text": "hi",
                           "final": true, "started_at_ms": 0 });
        let (status, _) = post(&hub, &path, WORKER, line).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{identity}");
    }

    // The last person's last words arrive just after the call ends.
    let leave = format!("/api/calls/{id}/leave");
    let (status, _) = post(&hub, &leave, &hub.person, json!({})).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(say(&hub, &id, "u4", "by", false).await?, Value::Null);
    say(&hub, &id, "u4", "bye", true).await?;
    assert_eq!(transcript(&hub, &id).await?[1]["text"], "bye");
    Ok(())
}

#[tokio::test]
async fn an_interrupted_agent_line_is_stored_cut_off_where_playback_stopped() -> Result<()> {
    let hub = hub().await?;
    let id = start(&hub).await?;
    let store = &hub.server.store;
    let uninvited = store.create_speech(&id, "builder", "hi").await;
    assert!(uninvited.is_err(), "{uninvited:?}");
    store
        .join_call(&id, "builder", ParticipantKind::Agent)
        .await?;
    let report = |speech: &str| format!("/api/voice/worker/calls/{id}/speech/{speech}");

    let cut = store
        .create_speech(&id, "builder", "naïve — but it works well")
        .await?;
    let started = json!({ "state": "started" });
    let (status, _) = post(&hub, &report(&cut.id), WORKER, started).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(transcript(&hub, &id).await?, json!([]));
    let unmeasured = json!({ "state": "interrupted" });
    let (status, _) = post(&hub, &report(&cut.id), WORKER, unmeasured).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "no played_chars");
    let stopped = json!({ "state": "interrupted", "played_chars": 11 });
    let (status, speech) = post(&hub, &report(&cut.id), WORKER, stopped).await?;
    assert_eq!(status, StatusCode::OK, "{speech}");
    // A later report can't put words back.
    let finished = json!({ "state": "finished" });
    let (status, again) = post(&hub, &report(&cut.id), WORKER, finished.clone()).await?;
    assert_eq!(
        (status, &again["state"]),
        (StatusCode::OK, &json!("interrupted"))
    );

    let whole = store.create_speech(&id, "builder", "All done.").await?;
    let (status, _) = post(&hub, &report(&whole.id), WORKER, finished.clone()).await?;
    assert_eq!(status, StatusCode::OK);
    let silent = store.create_speech(&id, "builder", "Never heard.").await?;
    let failed = json!({ "state": "failed" });
    let (status, _) = post(&hub, &report(&silent.id), WORKER, failed).await?;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = post(&hub, &report("nope"), WORKER, finished).await?;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let lines = transcript(&hub, &id).await?;
    let lines: Vec<_> = lines
        .as_array()
        .context("not a list")?
        .iter()
        .map(|line| (line["text"].as_str(), line["interrupted"].as_bool()))
        .collect();
    assert_eq!(
        lines,
        [
            (Some("naïve — but"), Some(true)),
            (Some("All done."), Some(false)),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_member_hears_only_their_own_projects_captions() -> Result<()> {
    let hub = hub().await?;
    let beta = json!({ "slug": "beta", "name": "beta" });
    let project = hub
        .server
        .post_json("/api/projects", Some(&hub.person), beta)
        .await?;
    ensure!(project.status().is_success(), "{}", project.status());
    let kim = member(&hub, "kim").await?;
    let mut live = hub.server.open_sse("/api/events", &kim).await?;

    for (slug, words) in [("beta", "not for kim"), ("alpha", "for kim")] {
        let (call, _) = hub.server.store.start_call(slug, "", "owner").await?;
        join(&hub, &call.id).await?;
        say(&hub, &call.id, slug, words, true).await?;
    }

    let seen = TestServer::read_sse_until(
        &mut live,
        &["event: caption", "\"for kim\""],
        Duration::from_secs(5),
    )
    .await?;
    assert!(!seen.contains("not for kim"), "{seen}");
    Ok(())
}
