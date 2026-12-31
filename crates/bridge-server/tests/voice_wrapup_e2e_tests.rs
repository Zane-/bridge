//! Screenshots shared in a call, and the summary written after it: who may do each, and that
//! nothing is filed until a person says so.

mod common;

use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use bridge_core::{AgentRole, RegisterAgent, VoiceConfig};
use bridge_server::AuthConfig;
use bridge_server::voice::VoiceRuntime;
use common::TestServer;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

/// A hub with a call running in `alpha`, its owner and `builder` in it.
struct Hub {
    server: TestServer,
    person: String,
    agent: String,
    other_agent: String,
    call: String,
}

impl Hub {
    async fn send(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<Value>,
    ) -> Result<(StatusCode, Value)> {
        let mut request = self
            .server
            .client
            .request(method, self.server.url(path))
            .bearer_auth(token);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await?;
        let status = response.status();
        let value = serde_json::from_str(&response.text().await?).unwrap_or(Value::Null);
        Ok((status, value))
    }

    async fn post(&self, path: &str, token: &str, body: Value) -> Result<(StatusCode, Value)> {
        self.send(Method::POST, path, token, Some(body)).await
    }

    async fn get(&self, path: &str, token: &str) -> Result<Value> {
        let (status, body) = self.send(Method::GET, path, token, None).await?;
        ensure!(status == StatusCode::OK, "{status}: {body}");
        Ok(body)
    }

    fn path(&self, rest: &str) -> String {
        format!("/api/calls/{}{rest}", self.call)
    }

    /// Uploads a file to `project` and returns its ID.
    async fn upload(&self, project: &str, filename: &str) -> Result<String> {
        let body =
            json!({ "project_slug": project, "filename": filename, "data_base64": "aGVsbG8=" });
        let (status, meta) = self.post("/api/attachments", &self.person, body).await?;
        ensure!(status == StatusCode::CREATED, "{status}: {meta}");
        Ok(meta["id"].as_str().context("no attachment id")?.to_string())
    }

    async fn share(
        &self,
        token: &str,
        attachment: &str,
        caption: &str,
    ) -> Result<(StatusCode, Value)> {
        let body = json!({ "attachment_id": attachment, "caption": caption });
        self.post(&self.path("/screenshots"), token, body).await
    }

    async fn end(&self) -> Result<()> {
        let (status, body) = self
            .post(&self.path("/end"), &self.person, json!({}))
            .await?;
        ensure!(status == StatusCode::OK, "{status}: {body}");
        Ok(())
    }

    async fn claim(&self, token: &str) -> Result<(StatusCode, Value)> {
        self.post(&self.path("/summary/claim"), token, json!({}))
            .await
    }

    async fn items(&self) -> Result<Vec<Value>> {
        let body = self
            .get("/api/items?project_slug=alpha", &self.person)
            .await?;
        let items = body.get("items").cloned().unwrap_or(body);
        Ok(serde_json::from_value(items)?)
    }

    async fn proposals(&self) -> Result<Vec<Value>> {
        let body = self.get(&self.path("/proposals"), &self.person).await?;
        Ok(serde_json::from_value(body)?)
    }
}

async fn hub() -> Result<Hub> {
    let config = VoiceConfig {
        enabled: true,
        livekit_url: Some("ws://127.0.0.1:1".to_string()),
        ..VoiceConfig::default()
    };
    let voice =
        VoiceRuntime::from_config(&config, |name| Some(format!("{name}-{}", "x".repeat(32))))
            .map_err(anyhow::Error::msg)?
            .context("voice is off")?;
    let server = TestServer::spawn_with(AuthConfig::fail_closed(), Vec::new(), |state| {
        state.with_voice(Some(Arc::new(voice)))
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
    let mut hub = Hub {
        server,
        person,
        agent,
        other_agent,
        call: String::new(),
    };
    for slug in ["alpha", "beta"] {
        let body = json!({ "slug": slug, "name": slug });
        let (status, body) = hub.post("/api/projects", &hub.person, body).await?;
        ensure!(status.is_success(), "{status}: {body}");
    }
    let (status, call) = hub
        .post("/api/projects/alpha/calls", &hub.person, json!({}))
        .await?;
    ensure!(status == StatusCode::CREATED, "{status}: {call}");
    hub.call = call["id"].as_str().context("no call id")?.to_string();
    let (status, body) = hub.post(&hub.path("/join"), &hub.person, json!({})).await?;
    ensure!(status == StatusCode::OK, "{status}: {body}");
    let invite = json!({ "agent_id": "builder" });
    let (status, body) = hub.post(&hub.path("/agents"), &hub.person, invite).await?;
    ensure!(status == StatusCode::OK, "{status}: {body}");
    Ok(hub)
}

#[tokio::test]
async fn a_screenshot_calls_on_the_agent_its_caption_names() -> Result<()> {
    let hub = hub().await?;
    let hands = async || -> Result<Vec<Value>> {
        let call = hub.get(&hub.path(""), &hub.person).await?;
        Ok(call["hands"].as_array().cloned().unwrap_or_default())
    };
    // Nothing said to anyone, or only about someone, is no call on an agent.
    for caption in ["", "The log builder printed"] {
        let shot = hub.upload("alpha", "shot.png").await?;
        let (status, line) = hub.share(&hub.person, &shot, caption).await?;
        assert_eq!(status, StatusCode::CREATED, "{line}");
        assert_eq!(hands().await?, Vec::<Value>::new(), "{caption}");
    }

    let shot = hub.upload("alpha", "shot.png").await?;
    let (status, line) = hub
        .share(&hub.person, &shot, "Builder, what broke here?")
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{line}");
    let asked = hands().await?;
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0]["agent_id"], "builder");
    assert_eq!(asked[0]["state"], "called");
    assert_eq!(asked[0]["reason"], "addressed");

    // Sharing the same image again asks nothing new.
    hub.share(&hub.person, &shot, "Builder, what broke here?")
        .await?;
    assert_eq!(hands().await?, asked);
    Ok(())
}

#[tokio::test]
async fn a_screenshot_reaches_the_transcript_and_the_task_it_is_attached_to() -> Result<()> {
    let hub = hub().await?;
    let shot = hub.upload("alpha", "shot.png").await?;
    let notes = hub.upload("alpha", "notes.txt").await?;
    let elsewhere = hub.upload("beta", "shot.png").await?;
    // Only an image of the call's own project, and only from a person.
    for refused in [&notes, &elsewhere, "missing"] {
        let (status, body) = hub.share(&hub.person, refused, "").await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}: {body}");
    }
    let (status, _) = hub.share(&hub.agent, &shot, "").await?;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, line) = hub.share(&hub.person, &shot, "").await?;
    assert_eq!(status, StatusCode::CREATED, "{line}");
    assert_eq!(line["attachment_id"], shot.as_str());
    assert_eq!(line["text"], "Shared a screenshot");
    // Sharing it again adds no second line.
    let (status, again) = hub.share(&hub.person, &shot, "Once more").await?;
    assert_eq!(status, StatusCode::CREATED, "{again}");
    assert_eq!(again["seq"], line["seq"]);
    let lines = hub.get(&hub.path("/transcript"), &hub.person).await?;
    assert_eq!(lines.as_array().context("lines")?.len(), 1, "{lines}");
    assert_eq!(lines[0]["attachment_id"], shot.as_str());

    // A proposal carries only screenshots that were shared in the call.
    let unshared = hub.upload("alpha", "other.png").await?;
    let proposal = json!({ "kind": "bug", "title": "Button overlaps", "description": "Seen live.",
                           "screenshots": [unshared] });
    let (status, body) = hub
        .post(&hub.path("/proposals"), &hub.person, proposal)
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let proposal = json!({ "kind": "bug", "title": "Button overlaps", "description": "Seen live.",
                           "screenshots": [shot] });
    let (status, added) = hub
        .post(&hub.path("/proposals"), &hub.person, proposal)
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{added}");
    assert_eq!(added["screenshots"], json!([shot]));

    let id = added["id"].as_str().context("id")?;
    let approve = hub.path(&format!("/proposals/{id}/approve"));
    let (status, approved) = hub
        .post(
            &approve,
            &hub.person,
            json!({ "version": added["version"] }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{approved}");
    let items = hub.items().await?;
    assert_eq!(items.len(), 1, "{items:?}");
    let description = items[0]["description"].as_str().context("description")?;
    assert!(
        description.contains(&format!("![screenshot](/api/attachments/{shot})")),
        "{description}"
    );
    Ok(())
}

#[tokio::test]
async fn an_agent_in_the_call_opens_a_shared_screenshot() -> Result<()> {
    let hub = hub().await?;
    let shot = hub.upload("alpha", "shot.png").await?;
    let elsewhere = hub.upload("beta", "shot.png").await?;
    let (status, line) = hub.share(&hub.person, &shot, "").await?;
    assert_eq!(status, StatusCode::CREATED, "{line}");
    let (status, session) = hub
        .post(&hub.path("/session"), &hub.agent, json!({}))
        .await?;
    ensure!(status == StatusCode::OK, "{status}: {session}");
    let token = session["token"].as_str().context("no token")?;

    let read = async |id: &str| -> Result<Value> {
        let call = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "bridge_attachment_read", "arguments": { "attachment_id": id } } });
        let (status, body) = hub.post("/mcp", token, call).await?;
        ensure!(status == StatusCode::OK, "{status}: {body}");
        Ok(body["result"].clone())
    };
    let opened = read(&shot).await?;
    let image = opened["content"]
        .as_array()
        .and_then(|content| content.iter().find(|block| block["type"] == "image"))
        .with_context(|| format!("no image: {opened}"))?;
    assert_eq!(image["data"], "aGVsbG8=");

    let refused = read(&elsewhere).await?;
    assert_eq!(refused["isError"], true, "{refused}");
    Ok(())
}

#[tokio::test]
async fn an_agent_that_was_there_writes_the_summary_and_nothing_is_filed() -> Result<()> {
    let hub = hub().await?;
    let shot = hub.upload("alpha", "shot.png").await?;
    let (status, body) = hub.share(&hub.person, &shot, "Look at this").await?;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let proposal = json!({ "kind": "task", "title": "Already proposed", "description": "Live." });
    let (status, body) = hub
        .post(&hub.path("/proposals"), &hub.person, proposal)
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    // Not while the call runs.
    let (status, body) = hub.claim(&hub.agent).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    hub.end().await?;
    // Neither a person nor an agent that was not in the call.
    let (status, body) = hub.claim(&hub.other_agent).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let (status, job) = hub.claim(&hub.agent).await?;
    assert_eq!(status, StatusCode::OK, "{job}");
    let session = job["token"].as_str().context("token")?.to_string();
    // The session that writes it may open what was shared, though the call is over.
    let mcp = hub.server.mcp_initialize(&session).await?;
    let read = json!({
        "jsonrpc": "2.0", "id": 2, "method": "tools/call",
        "params": { "name": "bridge_attachment_read", "arguments": { "attachment_id": shot } }
    });
    let response = hub
        .server
        .mcp_raw(Some(&session), Some(&mcp), read.clone())
        .await?;
    let opened: Value = response.json().await?;
    assert_eq!(opened["result"]["isError"], false, "{opened}");

    let secret = format!("ghp_{}", "a1B2".repeat(9));
    let summary = json!({
        "text": format!("We agreed to fix the button. Token {secret}."),
        "session_id": "sess-1",
        "session_cost_usd": 0.25,
        "proposals": [
            { "kind": "task", "title": "already proposed", "description": "Again." },
            { "kind": "bug", "title": "Button overlaps", "description": "Missed live.",
              "screenshots": [shot] },
        ],
    });
    let (status, _) = hub
        .post(&hub.path("/summary"), &hub.other_agent, summary.clone())
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, call) = hub
        .post(&hub.path("/summary"), &hub.agent, summary.clone())
        .await?;
    assert_eq!(status, StatusCode::OK, "{call}");
    assert_eq!(call["summary"]["author"], "builder", "{call}");
    assert!(!call.to_string().contains(&secret), "{call}");
    assert_eq!(call["usage"]["agent_turns"], 1, "{call}");

    // Once only, and the credential stops with the job.
    let (status, _) = hub.post(&hub.path("/summary"), &hub.agent, summary).await?;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = hub.claim(&hub.agent).await?;
    assert_eq!(status, StatusCode::CONFLICT);
    let response = hub.server.mcp_raw(Some(&session), Some(&mcp), read).await?;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    let proposals = hub.proposals().await?;
    let titles: Vec<&str> = proposals
        .iter()
        .filter_map(|p| p["title"].as_str())
        .collect();
    assert_eq!(
        titles,
        ["Already proposed", "Button overlaps"],
        "{titles:?}"
    );
    assert!(proposals.iter().all(|p| p["state"] == "proposed"));
    assert_eq!(hub.items().await?, Vec::<Value>::new());
    let again = hub.get(&hub.path(""), &hub.person).await?;
    assert_eq!(again["summary"], call["summary"]);
    Ok(())
}
