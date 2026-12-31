//! A voice per agent: what the worker offers, what each agent is given, the owner's choice, what
//! the worker is told to say and the samples Settings plays.

mod common;

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use bridge_core::{AgentRole, CreateToken, VoiceConfig};
use bridge_server::AuthConfig;
use bridge_server::voice::VoiceRuntime;
use common::TestServer;
use reqwest::{Method, Response, StatusCode};
use serde_json::{Value, json};

const WORKER: &str = "worker-secret-for-tests-0123456789abcdef";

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
        } else {
            "livekit-value-for-tests".to_string()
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
    for handle in ["claude-dev", "gemini-dev"] {
        let (_, token) = server.mint_token(handle, AgentRole::Agent).await?;
        let registered = server
            .post_json("/api/agents", Some(&token), json!({ "agent_id": handle }))
            .await?;
        ensure!(registered.status().is_success(), "{}", registered.status());
    }
    Ok(Hub {
        server,
        person,
        agent,
    })
}

impl Hub {
    async fn send(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<Value>,
    ) -> Result<Response> {
        let mut request = self
            .server
            .client
            .request(method, self.server.url(path))
            .bearer_auth(token);
        if let Some(body) = body {
            request = request.json(&body);
        }
        Ok(request.send().await?)
    }

    async fn voices(&self) -> Result<Value> {
        let response = self
            .send(Method::GET, "/api/voice/agents", &self.person, None)
            .await?;
        ensure!(response.status().is_success(), "{}", response.status());
        Ok(response.json().await?)
    }

    async fn offer(&self, catalog: Value) -> Result<StatusCode> {
        Ok(self
            .send(
                Method::POST,
                "/api/voice/worker/voices",
                WORKER,
                Some(catalog),
            )
            .await?
            .status())
    }

    async fn choose(&self, agent: &str, voice: Value) -> Result<StatusCode> {
        let path = format!("/api/voice/agents/{agent}");
        Ok(self
            .send(
                Method::PUT,
                &path,
                &self.person,
                Some(json!({ "voice_id": voice })),
            )
            .await?
            .status())
    }
}

/// The worker's events stream, read one named event at a time.
struct Events {
    response: Response,
    buffered: String,
}

impl Events {
    async fn open(hub: &Hub) -> Result<Self> {
        let response = hub
            .send(Method::GET, "/api/voice/worker/events", WORKER, None)
            .await?;
        ensure!(response.status().is_success(), "{}", response.status());
        let mut events = Self {
            response,
            buffered: String::new(),
        };
        events.next("snapshot").await?;
        Ok(events)
    }

    async fn next(&mut self, wanted: &str) -> Result<Value> {
        loop {
            while let Some(end) = self.buffered.find("\n\n") {
                let frame: String = self.buffered.drain(..end + 2).collect();
                let field = |name: &str| frame.lines().find_map(|line| line.strip_prefix(name));
                if field("event:").map(str::trim) == Some(wanted) {
                    let data = field("data:").context("an event with no data")?;
                    return Ok(serde_json::from_str(data.trim())?);
                }
            }
            let chunk = tokio::time::timeout(Duration::from_secs(10), self.response.chunk())
                .await
                .with_context(|| format!("no '{wanted}' event"))??
                .context("the stream ended")?;
            self.buffered.push_str(std::str::from_utf8(&chunk)?);
        }
    }
}

fn agent<'a>(voices: &'a Value, id: &str) -> Result<&'a Value> {
    voices["agents"]
        .as_array()
        .and_then(|agents| agents.iter().find(|agent| agent["agent_id"] == id))
        .with_context(|| format!("no {id} in {voices}"))
}

#[tokio::test]
async fn each_agent_gets_its_own_voice_and_the_owner_can_change_it() -> Result<()> {
    let hub = hub().await?;
    let before = hub.voices().await?;
    assert_eq!(before["voices"], json!([]));
    assert_eq!(before["worker_connected"], false);
    assert_eq!(agent(&before, "claude-dev")?["source"], "unknown");

    let offered = json!({ "voices": ["af_heart", "am_michael", "bf_emma"] });
    assert_eq!(hub.offer(offered.clone()).await?, StatusCode::NO_CONTENT);
    let first = hub.voices().await?;
    let claude = agent(&first, "claude-dev")?["voice_id"].clone();
    let gemini = agent(&first, "gemini-dev")?["voice_id"].clone();
    assert_ne!(claude, gemini);
    assert_eq!(agent(&first, "claude-dev")?["source"], "assigned");

    // The owner gives one agent the other's voice: the other moves, and the choice stays.
    assert_eq!(
        hub.choose("claude-dev", gemini.clone()).await?,
        StatusCode::OK
    );
    let after = hub.voices().await?;
    assert_eq!(agent(&after, "claude-dev")?["voice_id"], gemini);
    assert_eq!(agent(&after, "claude-dev")?["source"], "chosen");
    assert_ne!(agent(&after, "gemini-dev")?["voice_id"], gemini);

    // A worker that no longer has the chosen voice says so rather than losing the choice.
    hub.offer(json!({ "voices": ["bm_george"] })).await?;
    let changed = hub.voices().await?;
    assert_eq!(agent(&changed, "claude-dev")?["voice_id"], "bm_george");
    assert_eq!(agent(&changed, "claude-dev")?["unavailable"], gemini);
    hub.offer(offered).await?;
    assert_eq!(
        agent(&hub.voices().await?, "claude-dev")?["voice_id"],
        gemini
    );

    assert_eq!(hub.choose("claude-dev", Value::Null).await?, StatusCode::OK);
    assert_eq!(
        agent(&hub.voices().await?, "claude-dev")?["source"],
        "assigned"
    );
    Ok(())
}

#[tokio::test]
async fn only_the_owner_chooses_and_only_the_worker_offers() -> Result<()> {
    let hub = hub().await?;
    hub.offer(json!({ "voices": ["af_heart"] })).await?;
    for (method, path, body) in [
        (Method::GET, "/api/voice/agents", None),
        (
            Method::PUT,
            "/api/voice/agents/claude-dev",
            Some(json!({ "voice_id": "af_heart" })),
        ),
        (
            Method::POST,
            "/api/voice/agents/claude-dev/preview",
            Some(json!({})),
        ),
    ] {
        let response = hub.send(method, path, &hub.agent, body).await?;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{path}");
    }
    assert_eq!(
        hub.choose("claude-dev", json!("not-offered")).await?,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        hub.choose("nobody", json!("af_heart")).await?,
        StatusCode::NOT_FOUND
    );
    let bad = json!({ "voices": ["../etc/passwd"] });
    assert_eq!(hub.offer(bad).await?, StatusCode::BAD_REQUEST);
    let refused = hub
        .send(
            Method::POST,
            "/api/voice/worker/voices",
            &hub.person,
            Some(json!({ "voices": [] })),
        )
        .await?;
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
    Ok(())
}

#[tokio::test]
async fn a_members_agent_has_no_voice() -> Result<()> {
    let hub = hub().await?;
    let store = &hub.server.store;
    let member = store.create_member("Sam").await?;
    let token = store
        .create_member_token(
            &member.id,
            CreateToken {
                name: "sam-dev".to_string(),
                agent_id: "sam-dev".to_string(),
                role: AgentRole::Agent,
                model: None,
            },
        )
        .await?
        .plaintext;
    let registered = hub
        .server
        .post_json(
            "/api/agents",
            Some(&token),
            json!({ "agent_id": "sam-dev" }),
        )
        .await?;
    ensure!(registered.status().is_success(), "{}", registered.status());
    hub.offer(json!({ "voices": ["af_heart"] })).await?;

    let listed = hub.voices().await?;
    assert!(agent(&listed, "claude-dev").is_ok(), "{listed}");
    assert!(agent(&listed, "sam-dev").is_err(), "{listed}");
    assert_eq!(
        hub.choose("sam-dev", json!("af_heart")).await?,
        StatusCode::NOT_FOUND
    );
    Ok(())
}

#[tokio::test]
async fn the_worker_is_told_which_voice_to_speak_in() -> Result<()> {
    let hub = hub().await?;
    let mut worker = Events::open(&hub).await?;
    hub.offer(json!({ "voices": ["af_heart", "am_michael"] }))
        .await?;
    assert_eq!(
        hub.choose("claude-dev", json!("am_michael")).await?,
        StatusCode::OK
    );
    let project = json!({ "slug": "alpha", "name": "alpha" });
    let created = hub
        .server
        .post_json("/api/projects", Some(&hub.person), project)
        .await?;
    ensure!(created.status().is_success(), "{}", created.status());
    let call: Value = hub
        .send(
            Method::POST,
            "/api/projects/alpha/calls",
            &hub.person,
            Some(json!({})),
        )
        .await?
        .json()
        .await?;
    let id = call["id"].as_str().context("no call id")?;
    let invited = hub
        .send(
            Method::POST,
            &format!("/api/calls/{id}/agents"),
            &hub.person,
            Some(json!({ "agent_id": "claude-dev" })),
        )
        .await?;
    ensure!(invited.status().is_success(), "{}", invited.status());

    hub.server.store.call_on_agent(id, "claude-dev").await?;
    hub.server
        .store
        .request_speech(id, "claude-dev", "The build passed.", None)
        .await?;
    let speak = worker.next("speak").await?;
    assert_eq!(speak["voice_id"], "am_michael");
    assert_eq!(speak["text"], "The build passed.");
    Ok(())
}

#[tokio::test]
async fn a_sample_is_made_by_the_worker_and_played_to_the_owner() -> Result<()> {
    let hub = hub().await?;
    let path = "/api/voice/agents/claude-dev/preview";
    hub.offer(json!({ "voices": ["af_heart"] })).await?;
    let without_worker = hub
        .send(Method::POST, path, &hub.person, Some(json!({})))
        .await?;
    assert_eq!(without_worker.status(), StatusCode::CONFLICT);

    let mut worker = Events::open(&hub).await?;
    for (audio, expected) in [
        (b"RIFF-sample".to_vec(), StatusCode::OK),
        (Vec::new(), StatusCode::CONFLICT),
    ] {
        let asked = hub.send(Method::POST, path, &hub.person, Some(json!({})));
        let made = async {
            let request = worker.next("preview_voice").await?;
            assert_eq!(request["voice_id"], "af_heart");
            assert!(
                request["text"]
                    .as_str()
                    .is_some_and(|text| text.contains("claude-dev"))
            );
            let id = request["preview_id"].as_str().context("no preview id")?;
            let url = hub.server.url(&format!("/api/voice/worker/previews/{id}"));
            let sent = hub
                .server
                .client
                .post(url)
                .bearer_auth(WORKER)
                .body(audio.clone())
                .send()
                .await?;
            ensure!(sent.status() == StatusCode::NO_CONTENT, "{}", sent.status());
            Ok::<_, anyhow::Error>(())
        };
        let (response, made) = tokio::join!(asked, made);
        made?;
        let response = response?;
        assert_eq!(response.status(), expected);
        if expected == StatusCode::OK {
            assert_eq!(response.headers()["content-type"], "audio/wav");
            assert_eq!(response.bytes().await?.as_ref(), audio);
        }
    }
    Ok(())
}
