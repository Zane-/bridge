//! Voice calls: who may start and join one, what the tokens allow, and what the worker's secret
//! opens.

mod common;

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bridge_core::{
    AgentRole, CreateInvite, DISPATCHED_SESSION_HEADER, HeardLine, HubEvent, MemberRole,
    ParticipantKind, RedeemInvite, Speech, VoiceConfig,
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

/// Calls on `builder` and hands in its reply, as a tap and then its runner would.
async fn say(hub: &Hub, id: &str, text: &str) -> Result<Speech> {
    hub.server.store.call_on_agent(id, "builder").await?;
    Ok(hub
        .server
        .store
        .request_speech(id, "builder", text, None)
        .await?)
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

/// Opens a server-sent event stream.
async fn listen(hub: &Hub, path: &str, token: &str) -> Result<reqwest::Response> {
    let stream = hub
        .server
        .client
        .get(hub.server.url(path))
        .bearer_auth(token)
        .send()
        .await?;
    ensure!(stream.status().is_success(), "{}", stream.status());
    Ok(stream)
}

/// The `data` of each frame named `event`, up to and including the first one holding `last`.
async fn frames(stream: &mut reqwest::Response, event: &str, last: &str) -> Result<Vec<Value>> {
    let read = async {
        let mut text = String::new();
        let mut found = Vec::new();
        loop {
            let chunk = stream.chunk().await?.context("stream ended")?;
            text.push_str(&String::from_utf8_lossy(&chunk));
            while let Some(end) = text.find("\n\n") {
                let frame: String = text.drain(..end + 2).collect();
                if !frame.lines().any(|l| l == format!("event: {event}")) {
                    continue;
                }
                let data = frame
                    .lines()
                    .find_map(|l| l.strip_prefix("data: "))
                    .context("a frame without data")?;
                found.push(serde_json::from_str(data)?);
                if data.contains(last) {
                    return Ok::<_, anyhow::Error>(found);
                }
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(10), read)
        .await
        .with_context(|| format!("no '{event}' frame holding '{last}'"))?
}

/// What the worker posts for something `handle` said.
fn said(handle: &str, utterance: &str, text: &str, is_final: bool) -> Value {
    json!({
        "identity": format!("user:{handle}"),
        "utterance_id": utterance,
        "text": text,
        "final": is_final,
        "started_at_ms": 1200,
    })
}

async fn join(hub: &Hub, id: &str, token: &str) -> Result<()> {
    let (status, joined) = post(hub, &format!("/api/calls/{id}/join"), token, json!({})).await?;
    ensure!(status == StatusCode::OK, "{status}: {joined}");
    Ok(())
}

async fn transcript(hub: &Hub, id: &str, query: &str) -> Result<Vec<Value>> {
    let path = format!("/api/calls/{id}/transcript{query}");
    let (status, lines) = send(&hub.server, Method::GET, &path, Some(&hub.person), None).await?;
    ensure!(status == StatusCode::OK, "{status}: {lines}");
    lines.as_array().cloned().context("not a list")
}

/// A member of `project` with its own token.
async fn member(hub: &Hub, project: &str, handle: &str) -> Result<String> {
    let store = &hub.server.store;
    let invite = store
        .create_invite(CreateInvite {
            project_slug: project.to_string(),
            role: MemberRole::Viewer,
            created_by: "owner".to_string(),
            expires_in_secs: None,
        })
        .await?;
    Ok(store
        .redeem_invite(RedeemInvite {
            code: invite.code,
            handle: handle.to_string(),
            display_name: None,
        })
        .await?
        .token
        .plaintext)
}

#[tokio::test]
async fn captions_arrive_in_order_and_the_final_lines_are_saved() -> Result<()> {
    let hub = hub().await?;
    let id = start(&hub).await?;
    join(&hub, &id, &hub.person).await?;
    let viewer = member(&hub, "alpha", "kim").await?;
    let project = post(
        &hub,
        "/api/projects",
        &hub.person,
        json!({ "slug": "beta", "name": "beta" }),
    )
    .await?;
    ensure!(project.0.is_success(), "{}", project.0);
    let outsider = member(&hub, "beta", "lee").await?;

    let mut kim = listen(&hub, "/api/events", &viewer).await?;
    let mut lee = listen(&hub, "/api/events", &outsider).await?;
    let mut events = hub.server.store.subscribe();
    let path = format!("/api/voice/worker/calls/{id}/transcript");
    // Put together here so the file holds nothing that looks like a real credential.
    let credential = format!("ghp_{}", "a1B2c3".repeat(6));
    let last = format!("ship it with {credential}");
    for body in [
        said("owner", "u1", "ship", false),
        said("owner", "u1", "ship it with", false),
        said("owner", "u1", &last, true),
        // A partial that arrives late does not reopen the line.
        said("owner", "u1", "ship", false),
        said("owner", "u2", "done", true),
    ] {
        let (status, reply) = post(&hub, &path, WORKER, body).await?;
        assert_eq!(status, StatusCode::NO_CONTENT, "{reply}");
    }

    let captions = frames(&mut kim, "caption", "done").await?;
    let seen: Vec<_> = captions
        .iter()
        .map(|c| {
            assert_eq!(c["type"], "caption");
            assert_eq!(c["data"]["speaker"], "owner");
            (c["data"]["text"].as_str(), c["data"]["final"].as_bool())
        })
        .collect();
    assert_eq!(
        seen,
        [
            (Some("ship"), Some(false)),
            (Some("ship it with"), Some(false)),
            (Some("ship it with ghp_***"), Some(true)),
            (Some("done"), Some(true)),
        ]
    );

    let lines = transcript(&hub, &id, "").await?;
    let texts: Vec<_> = lines.iter().map(|l| l["text"].as_str()).collect();
    assert_eq!(texts, [Some("ship it with ghp_***"), Some("done")]);
    let first = lines[0]["seq"].as_i64().context("no seq")?;
    let rest = transcript(&hub, &id, &format!("?after={first}")).await?;
    assert_eq!(rest.len(), 1);

    // Nothing that starts agents' turns or mirrors messages hears a transcript line.
    assert!(events.try_recv().is_err());

    // Someone outside the project hears none of it: their first caption is their own call's.
    let (status, other) = post(&hub, "/api/projects/beta/calls", &hub.person, json!({})).await?;
    assert_eq!(status, StatusCode::CREATED, "{other}");
    let other = other["id"].as_str().context("no id")?;
    join(&hub, other, &hub.person).await?;
    let (status, _) = post(
        &hub,
        &format!("/api/voice/worker/calls/{other}/transcript"),
        WORKER,
        said("owner", "u1", "beta words", true),
    )
    .await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let captions = frames(&mut lee, "caption", "beta words").await?;
    assert_eq!(captions.len(), 1, "{captions:?}");
    Ok(())
}

#[tokio::test]
async fn only_people_in_the_call_are_transcribed() -> Result<()> {
    let hub = hub().await?;
    let id = start(&hub).await?;
    join(&hub, &id, &hub.person).await?;
    let path = format!("/api/voice/worker/calls/{id}/transcript");
    let mut agent = said("owner", "u1", "hello", true);
    agent["identity"] = json!("agent:builder");
    for body in [
        agent,
        said("stranger", "u1", "hello", true),
        said("owner", " ", "hello", true),
        said("owner", "u1", &"a".repeat(4_001), true),
    ] {
        let (status, _) = post(&hub, &path, WORKER, body).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    // The last words of an ended call are taken, but no new partial ones.
    let (status, _) = post(
        &hub,
        &format!("/api/calls/{id}/end"),
        &hub.person,
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = post(&hub, &path, WORKER, said("owner", "u2", "bye", false)).await?;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = post(&hub, &path, WORKER, said("owner", "u2", "bye", true)).await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(transcript(&hub, &id, "").await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn an_interrupted_reply_is_saved_as_far_as_it_was_played() -> Result<()> {
    let hub = hub().await?;
    let store = &hub.server.store;
    let id = start(&hub).await?;
    join(&hub, &id, &hub.person).await?;
    assert!(
        store
            .request_speech(&id, "builder", "hi", None)
            .await
            .is_err(),
        "the agent is not in the call"
    );
    store
        .join_call(&id, "builder", ParticipantKind::Agent)
        .await?;

    let mut worker = listen(&hub, "/api/voice/worker/events", WORKER).await?;
    let mut app = listen(&hub, "/api/events", &hub.person).await?;
    let credential = format!("ghp_{}", "a1B2c3".repeat(6));
    let speech = say(&hub, &id, &format!("Héllo wörld {credential}")).await?;
    assert_eq!(speech.text, "Héllo wörld ghp_***");
    let asked = frames(&mut worker, "speak", &speech.speech_id).await?;
    assert_eq!(asked[0]["text"], "Héllo wörld ghp_***");
    assert_eq!(asked[0]["agent_id"], "builder");

    let report = |speech_id: &str| format!("/api/voice/worker/calls/{id}/speech/{speech_id}");
    let path = report(&speech.speech_id);
    let (status, _) = post(&hub, &path, WORKER, json!({ "state": "started" })).await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(transcript(&hub, &id, "").await?.is_empty(), "still playing");
    let (status, _) = post(&hub, &path, WORKER, json!({ "state": "interrupted" })).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "played_chars is required");
    // Seven characters, though more than seven bytes. A repeat changes nothing.
    for played in [7, 11] {
        let body = json!({ "state": "interrupted", "played_chars": played });
        let (status, _) = post(&hub, &path, WORKER, body).await?;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }

    let lines = transcript(&hub, &id, "").await?;
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["text"], "Héllo w");
    assert_eq!(lines[0]["interrupted"], true);
    assert_eq!(lines[0]["speaker"], "builder");
    assert_eq!(lines[0]["kind"], "agent");

    // A reply that could not be spoken is not part of the transcript.
    let failed = say(&hub, &id, "never heard").await?;
    let (status, _) = post(
        &hub,
        &report(&failed.speech_id),
        WORKER,
        json!({ "state": "failed" }),
    )
    .await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let done = say(&hub, &id, "all of it").await?;
    let (status, _) = post(
        &hub,
        &report(&done.speech_id),
        WORKER,
        json!({ "state": "finished" }),
    )
    .await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let lines = transcript(&hub, &id, "").await?;
    let texts: Vec<_> = lines.iter().map(|l| l["text"].as_str()).collect();
    assert_eq!(texts, [Some("Héllo w"), Some("all of it")]);

    let captions = frames(&mut app, "caption", "all of it").await?;
    let seen: Vec<_> = captions
        .iter()
        .map(|c| (c["data"]["text"].as_str(), c["data"]["final"].as_bool()))
        .collect();
    assert_eq!(
        seen,
        [
            (Some("Héllo wörld ghp_***"), Some(false)),
            (Some("Héllo w"), Some(true)),
            // Clears nothing shown, and says the reply is over.
            (Some(""), Some(true)),
            (Some("all of it"), Some(true)),
        ]
    );

    let (status, _) = post(
        &hub,
        &report("nope"),
        WORKER,
        json!({ "state": "finished" }),
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    Ok(())
}

/// A stand-in `LiveKit` that answers its root and refuses every key.
async fn livekit_refusing_keys() -> Result<String> {
    let router = axum::Router::new()
        .route("/", axum::routing::get(|| async { "OK" }))
        .route(
            "/twirp/livekit.RoomService/ListRooms",
            axum::routing::post(|| async { StatusCode::UNAUTHORIZED }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("ws://{}", listener.local_addr()?);
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Ok(url)
}

#[tokio::test]
async fn only_the_hub_owner_sees_the_voice_setup_and_it_holds_no_secret() -> Result<()> {
    let hub = hub().await?;
    let store = &hub.server.store;
    let invite = store
        .create_invite(CreateInvite {
            project_slug: "alpha".to_string(),
            role: MemberRole::Admin,
            created_by: "owner".to_string(),
            expires_in_secs: None,
        })
        .await?;
    let member = store
        .redeem_invite(RedeemInvite {
            code: invite.code,
            handle: "kim".to_string(),
            display_name: None,
        })
        .await?
        .token
        .plaintext;
    let routes = [
        (Method::GET, "/api/voice/setup"),
        (Method::POST, "/api/voice/setup/check"),
    ];
    for (method, path) in &routes {
        for (token, expected) in [
            (None, StatusCode::UNAUTHORIZED),
            (Some(WORKER), StatusCode::UNAUTHORIZED),
            (Some(hub.agent.as_str()), StatusCode::FORBIDDEN),
            // Even a project Admin: this is the hub machine's setup.
            (Some(member.as_str()), StatusCode::FORBIDDEN),
        ] {
            let (status, _) = send(&hub.server, method.clone(), path, token, None).await?;
            assert_eq!(status, expected, "{method} {path}");
        }
    }

    let (status, setup) = send(
        &hub.server,
        Method::GET,
        "/api/voice/setup",
        Some(&hub.person),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{setup}");
    assert_eq!(setup["enabled"], true);
    assert_eq!(setup["livekit_url"], "ws://127.0.0.1:1");
    let shown = setup.to_string();
    assert!(
        !shown.contains(WORKER) && !shown.contains(API_SECRET),
        "{shown}"
    );
    Ok(())
}

#[tokio::test]
async fn the_setup_shows_the_worker_only_while_it_is_listening() -> Result<()> {
    let hub = hub().await?;
    let connected = async || -> Result<bool> {
        let (status, setup) = send(
            &hub.server,
            Method::GET,
            "/api/voice/setup",
            Some(&hub.person),
            None,
        )
        .await?;
        ensure!(status == StatusCode::OK, "{status}: {setup}");
        setup["worker_connected"].as_bool().context("no flag")
    };
    assert!(!connected().await?);
    let mut stream = hub
        .server
        .client
        .get(hub.server.url("/api/voice/worker/events"))
        .bearer_auth(WORKER)
        .send()
        .await?;
    stream.chunk().await?.context("stream ended")?;
    assert!(connected().await?);

    drop(stream);
    // The hub notices the closed connection shortly after.
    for _ in 0..100 {
        if !connected().await? {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    anyhow::bail!("the worker still counts as connected")
}

#[tokio::test]
async fn the_check_says_when_livekit_refuses_the_key() -> Result<()> {
    let config = VoiceConfig {
        enabled: true,
        livekit_url: Some(livekit_refusing_keys().await?),
        ..VoiceConfig::default()
    };
    let voice = VoiceRuntime::from_config(&config, |name| {
        Some(format!("{name}-value-long-enough-to-be-a-secret"))
    })
    .map_err(anyhow::Error::msg)?
    .context("voice is off")?;
    let server = TestServer::spawn_with(AuthConfig::fail_closed(), Vec::new(), |state| {
        state.with_voice(Some(Arc::new(voice)))
    })
    .await?;
    let (_, owner) = server.mint_token("owner", AgentRole::Admin).await?;
    let (status, report) = send(
        &server,
        Method::POST,
        "/api/voice/setup/check",
        Some(&owner),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["server"]["ok"], false, "{report}");
    let detail = report["server"]["detail"].as_str().context("no detail")?;
    assert!(detail.contains("refused"), "{detail}");
    assert_eq!(report["address"]["ok"], true, "{report}");
    Ok(())
}

#[tokio::test]
async fn played_chars_past_the_end_of_a_reply_is_refused() -> Result<()> {
    let hub = hub().await?;
    let store = &hub.server.store;
    let id = start(&hub).await?;
    store
        .join_call(&id, "builder", ParticipantKind::Agent)
        .await?;
    // Three characters in five bytes.
    let speech = say(&hub, &id, "né€").await?;
    let path = format!("/api/voice/worker/calls/{id}/speech/{}", speech.speech_id);
    for (state, played) in [("interrupted", json!(4)), ("failed", json!(4))] {
        let body = json!({ "state": state, "played_chars": played });
        let (status, _) = post(&hub, &path, WORKER, body).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{state}");
    }
    let negative = json!({ "state": "interrupted", "played_chars": -1 });
    let (status, _) = post(&hub, &path, WORKER, negative).await?;
    assert!(status.is_client_error(), "{status}");
    assert_eq!(transcript(&hub, &id, "").await?, Vec::<Value>::new());

    // A reply cut off before a word was heard was never said.
    let none = json!({ "state": "interrupted", "played_chars": 0 });
    let (status, _) = post(&hub, &path, WORKER, none).await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(transcript(&hub, &id, "").await?, Vec::<Value>::new());
    Ok(())
}

#[tokio::test]
async fn taking_an_agent_out_stops_what_it_has_not_finished_saying() -> Result<()> {
    let hub = hub().await?;
    let store = &hub.server.store;
    let id = start(&hub).await?;
    store
        .join_call(&id, "builder", ParticipantKind::Agent)
        .await?;
    let mut worker = listen(&hub, "/api/voice/worker/events", WORKER).await?;

    let finished = say(&hub, &id, "said already").await?;
    let (status, _) = post(
        &hub,
        &format!("/api/voice/worker/calls/{id}/speech/{}", finished.speech_id),
        WORKER,
        json!({ "state": "finished" }),
    )
    .await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let pending = say(&hub, &id, "still going").await?;
    let (status, call) = send(
        &hub.server,
        Method::DELETE,
        &format!("/api/calls/{id}/agents/BUILDER"),
        Some(&hub.person),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{call}");

    let stopped = frames(&mut worker, "stop_speech", &pending.speech_id).await?;
    assert_eq!(stopped, [json!({ "speech_id": pending.speech_id })]);
    Ok(())
}

#[tokio::test]
async fn captions_cannot_crowd_out_a_reply_to_speak() -> Result<()> {
    let hub = hub().await?;
    let store = &hub.server.store;
    let id = start(&hub).await?;
    join(&hub, &id, &hub.person).await?;
    store
        .join_call(&id, "builder", ParticipantKind::Agent)
        .await?;
    // Not read until everything has been sent.
    let mut worker = listen(&hub, "/api/voice/worker/events", WORKER).await?;
    let speech = say(&hub, &id, "before").await?;
    for n in 0..bridge_store::EVENT_CHANNEL_CAPACITY + 100 {
        store
            .heard_call_line(
                &id,
                HeardLine {
                    speaker: "owner".to_string(),
                    utterance_id: "u1".to_string(),
                    text: format!("word {n}"),
                    is_final: false,
                    started_at_ms: 0,
                },
            )
            .await?;
    }
    let asked = frames(&mut worker, "speak", &speech.speech_id).await?;
    assert_eq!(asked[0]["text"], "before");
    // The floor is free once the worker has settled the first.
    let settled = format!("/api/voice/worker/calls/{id}/speech/{}", speech.speech_id);
    let (status, _) = post(&hub, &settled, WORKER, json!({ "state": "finished" })).await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let after = say(&hub, &id, "after").await?;
    frames(&mut worker, "speak", &after.speech_id).await?;
    Ok(())
}

#[tokio::test]
async fn only_a_person_in_the_call_directs_the_floor() -> Result<()> {
    let hub = hub().await?;
    let id = start(&hub).await?;
    hub.server
        .store
        .join_call(&id, "builder", ParticipantKind::Agent)
        .await?;
    let routes = [
        format!("/api/calls/{id}/agents/builder/call-on"),
        format!("/api/calls/{id}/agents/builder/dismiss"),
        format!("/api/calls/{id}/interrupt"),
    ];
    // The owner has not joined yet.
    for path in &routes {
        for token in [&hub.person, &hub.agent] {
            let (status, body) = post(&hub, path, token, json!({})).await?;
            assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {body}");
        }
    }
    join(&hub, &id, &hub.person).await?;
    for path in &routes {
        let (status, body) = post(&hub, path, &hub.person, json!({})).await?;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
    }
    // Only the agent's own runner answers for it, and only an open request.
    let hand = format!("/api/calls/{id}/hand");
    let reply = json!({ "request_id": "nothing", "preview": "p", "text": "t" });
    for (token, expected) in [
        (&hub.person, StatusCode::FORBIDDEN),
        (&hub.agent, StatusCode::CONFLICT),
    ] {
        let (status, body) = post(&hub, &hand, token, reply.clone()).await?;
        assert_eq!(status, expected, "{body}");
    }
    Ok(())
}

/// Waits until the call shows `health`, which follows the worker's stream a moment later.
async fn shows(hub: &Hub, id: &str, health: Value) -> Result<()> {
    let path = format!("/api/calls/{id}");
    let mut last = Value::Null;
    for _ in 0..500 {
        let (status, call) = send(&hub.server, Method::GET, &path, Some(&hub.person), None).await?;
        ensure!(status == StatusCode::OK, "{status}: {call}");
        last = call["health"].clone();
        if last == health {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    anyhow::bail!("the call shows {last}, not {health}")
}

#[tokio::test]
async fn a_call_shows_a_missing_worker_and_vendor_outages() -> Result<()> {
    let hub = hub().await?;
    let id = start(&hub).await?;
    let gone = json!({ "worker": "down", "stt": "down", "tts": "down" });
    let fine = json!({ "worker": "ok", "stt": "ok", "tts": "ok" });
    let deaf = json!({ "worker": "ok", "stt": "down", "tts": "ok" });
    let path = format!("/api/voice/worker/calls/{id}/status");
    shows(&hub, &id, gone.clone()).await?;

    let mut app = listen(&hub, "/api/events", &hub.person).await?;
    let worker = listen(&hub, "/api/voice/worker/events", WORKER).await?;
    shows(&hub, &id, fine.clone()).await?;

    for (stt, expected) in [("down", &deaf), ("ok", &fine)] {
        let (status, body) = post(&hub, &path, WORKER, json!({ "stt": stt, "tts": "ok" })).await?;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        shows(&hub, &id, expected.clone()).await?;
    }
    let (status, _) = post(&hub, &path, WORKER, json!({ "stt": "down", "tts": "ok" })).await?;
    assert_eq!(status, StatusCode::NO_CONTENT);

    drop(worker);
    shows(&hub, &id, gone).await?;
    // The app is told of each change, ending with the worker gone.
    let updates = frames(&mut app, "call_updated", r#""worker":"down""#).await?;
    let seen: Vec<_> = updates
        .iter()
        .map(|u| u["data"]["health"].clone())
        .collect();
    assert_eq!(seen.len(), 5, "{seen:?}");
    assert_eq!(seen[..4], [fine.clone(), deaf.clone(), fine.clone(), deaf]);

    // What a worker said before it left no longer holds, even if it only arrives now.
    let (status, _) = post(&hub, &path, WORKER, json!({ "stt": "down", "tts": "ok" })).await?;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let _worker = listen(&hub, "/api/voice/worker/events", WORKER).await?;
    shows(&hub, &id, fine).await?;

    for bad in [
        json!({ "stt": "ok" }),
        json!({ "stt": "ok", "tts": "maybe" }),
    ] {
        let (status, _) = post(&hub, &path, WORKER, bad).await?;
        assert!(status.is_client_error(), "{status}");
    }
    let (status, ended) = post(
        &hub,
        &format!("/api/calls/{id}/end"),
        &hub.person,
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert!(ended.get("health").is_none(), "{ended}");
    let (status, _) = post(&hub, &path, WORKER, json!({ "stt": "ok", "tts": "ok" })).await?;
    assert_eq!(status, StatusCode::CONFLICT);
    Ok(())
}

#[tokio::test]
async fn the_setup_says_what_speech_the_worker_runs_and_what_is_down() -> Result<()> {
    let hub = hub().await?;
    let id = start(&hub).await?;
    let speech = async || -> Result<Value> {
        let (status, setup) = send(
            &hub.server,
            Method::GET,
            "/api/voice/setup",
            Some(&hub.person),
            None,
        )
        .await?;
        ensure!(status == StatusCode::OK, "{status}: {setup}");
        Ok(setup["speech"].clone())
    };
    assert_eq!(speech().await?, Value::Null);

    let local = listen(&hub, "/api/voice/worker/events?speech=local", WORKER).await?;
    let fine = json!({ "engine": "local", "stt": "ok", "tts": "ok" });
    assert_eq!(speech().await?, fine);

    let path = format!("/api/voice/worker/calls/{id}/status");
    let (status, body) = post(&hub, &path, WORKER, json!({ "stt": "ok", "tts": "down" })).await?;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    let mute = json!({ "engine": "local", "stt": "ok", "tts": "down" });
    assert_eq!(speech().await?, mute);

    // An ended call's outage is no longer reported.
    let (status, _) = post(
        &hub,
        &format!("/api/calls/{id}/end"),
        &hub.person,
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(speech().await?, fine);

    // One stand-in among the workers is enough to say so.
    let _stand_in = listen(&hub, "/api/voice/worker/events?speech=stand_ins", WORKER).await?;
    assert_eq!(speech().await?["engine"], "stand_ins");

    // A worker that does not say is taken, and leaves the engines unknown.
    let hub_of_old = self::hub().await?;
    let _old = listen(&hub_of_old, "/api/voice/worker/events?speech=other", WORKER).await?;
    let (_, setup) = send(
        &hub_of_old.server,
        Method::GET,
        "/api/voice/setup",
        Some(&hub_of_old.person),
        None,
    )
    .await?;
    assert_eq!(setup["speech"]["engine"], Value::Null, "{setup}");
    assert_eq!(setup["worker_connected"], true);
    drop(local);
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
    let status_path = format!("/api/voice/worker/calls/{id}/status");
    let routes = [
        (Method::POST, status_path.as_str()),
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
