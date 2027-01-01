//! The dispatcher in a call: it starts a session for an invited agent, feeds it what was said and
//! has the reply spoken. A shell script stands in for `claude`, except in the ignored test, which
//! is run by hand against the real CLI.

#![cfg(unix)]

mod common;
#[path = "voice_call_runner/delivery.rs"]
mod delivery;

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use bridge_core::{
    AgentRole, HeardLine, RegisterAgent, SpeechCommand, SpeechReport, SpeechState, VoiceConfig,
};
use bridge_dispatch::call_session::{CallSessionConfig, ClaudeCallSession};
use bridge_dispatch::{DispatchConfig, DispatcherRunner, RunOptions};
use bridge_server::AuthConfig;
use bridge_server::voice::VoiceRuntime;
use common::TestServer;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use tokio::sync::{broadcast, watch};
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(30);

/// Keeps its process id and every turn it is given, and answers each the same way.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
echo $$ > pid
printf '%s\n' '{"type":"system","subtype":"init","tools":["Read","Grep","Glob"]}'
while IFS= read -r line; do
  printf '%s\n' "$line" >> turns.jsonl
  printf '%s\n' '{"type":"result","is_error":false,"result":"The build is green."}'
done
"#;

async fn send(
    server: &TestServer,
    method: Method,
    path: &str,
    token: &str,
    body: Value,
) -> Result<(StatusCode, Value)> {
    let response = server
        .client
        .request(method, server.url(path))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await?;
    let status = response.status();
    let value = serde_json::from_str(&response.text().await?).unwrap_or(Value::Null);
    Ok((status, value))
}

struct Call {
    server: TestServer,
    worker: String,
    person: String,
    agent: String,
    id: String,
}

/// A running call in `alpha` with `builder-mac` invited to it.
async fn call_with_an_agent() -> Result<Call> {
    let config = VoiceConfig {
        enabled: true,
        livekit_url: Some("ws://127.0.0.1:1".to_string()),
        ..VoiceConfig::default()
    };
    let worker = "w".repeat(40);
    let token = worker.clone();
    let voice = VoiceRuntime::from_config(&config, move |name| {
        Some(if name.contains("WORKER") {
            token.clone()
        } else {
            format!("{name}-{}", "x".repeat(32))
        })
    })
    .map_err(anyhow::Error::msg)?
    .context("voice is off")?;
    let server = TestServer::spawn_with(AuthConfig::fail_closed(), Vec::new(), |state| {
        state.with_voice(Some(Arc::new(voice)))
    })
    .await?;
    let (_, person) = server.mint_token("owner", AgentRole::Admin).await?;
    let (_, agent) = server.mint_token("builder-mac", AgentRole::Agent).await?;
    server
        .store
        .register_agent(RegisterAgent {
            agent_id: "builder-mac".to_string(),
            display_name: "Builder".to_string(),
            model: String::new(),
            environment: String::new(),
            capabilities: Vec::new(),
            avatar_url: None,
        })
        .await?;
    let post = |path: &'static str, body: Value| send(&server, Method::POST, path, &person, body);
    let (status, body) = post("/api/projects", json!({ "slug": "alpha", "name": "alpha" })).await?;
    ensure!(status.is_success(), "{status}: {body}");
    let (status, call) = post("/api/projects/alpha/calls", json!({})).await?;
    ensure!(status == StatusCode::CREATED, "{status}: {call}");
    let id = call["id"].as_str().context("no call id")?.to_string();
    let join = format!("/api/calls/{id}/join");
    let (status, body) = send(&server, Method::POST, &join, &person, json!({})).await?;
    ensure!(status == StatusCode::OK, "{status}: {body}");
    let (status, body) = send(
        &server,
        Method::POST,
        &format!("/api/calls/{id}/agents"),
        &person,
        json!({ "agent_id": "builder-mac" }),
    )
    .await?;
    ensure!(status == StatusCode::OK, "{status}: {body}");
    Ok(Call {
        server,
        worker,
        person,
        agent,
        id,
    })
}

impl Call {
    /// What the voice worker posts when a person says something.
    async fn hear(&self, utterance: &str, text: &str) -> Result<()> {
        let (status, body) = send(
            &self.server,
            Method::POST,
            &format!("/api/voice/worker/calls/{}/transcript", self.id),
            &self.worker,
            json!({
                "identity": "user:owner",
                "utterance_id": utterance,
                "text": text,
                "final": true,
                // Well after the agent joined.
                "started_at_ms": 600_000,
            }),
        )
        .await?;
        ensure!(status == StatusCode::NO_CONTENT, "{status}: {body}");
        Ok(())
    }

    async fn pause(&self, paused: bool) -> Result<()> {
        let body = json!({ "paused": paused });
        let path = "/api/dispatch/pause";
        let (status, body) = send(&self.server, Method::POST, path, &self.person, body).await?;
        ensure!(status == StatusCode::OK, "{status}: {body}");
        Ok(())
    }

    fn dispatcher(&self, dir: &Path) -> Result<DispatcherRunner> {
        self.dispatcher_with(dir, "claude", FAKE_CLAUDE)
    }

    fn dispatcher_with(&self, dir: &Path, runtime: &str, script: &str) -> Result<DispatcherRunner> {
        self.dispatcher_at(&self.server.base_url, dir, runtime, script)
    }

    fn dispatcher_at(
        &self,
        hub_url: &str,
        dir: &Path,
        runtime: &str,
        script: &str,
    ) -> Result<DispatcherRunner> {
        let bin = dir.join(runtime);
        std::fs::write(&bin, script)?;
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))?;
        let config: DispatchConfig = serde_json::from_value(json!({
            "enabled": true,
            "hub_url": hub_url,
            "projects": { "alpha": { "enabled": true, "cwd": dir } },
            "agents": [{
                "agent_id": "builder-mac",
                "runtime": runtime,
                "enabled": true,
                "binary": bin,
                "allowed_projects": ["alpha"],
                "daily_turn_cap": 0,
            }],
        }))?;
        Ok(DispatcherRunner::with_tokens_and_drivers(
            config,
            &self.person,
            &BTreeMap::from([("builder-mac".to_string(), self.agent.clone())]),
            &BTreeMap::new(),
            false,
        )?
        .with_worktree_root(dir.join("worktrees")))
    }
}

/// The next reply the worker is sent, reported as played to the end as the worker would, so that
/// the floor is free again.
async fn spoken(
    call: &Call,
    speech: &mut broadcast::Receiver<SpeechCommand>,
) -> Result<(String, String)> {
    match timeout(WAIT, speech.recv()).await?? {
        SpeechCommand::Speak(speech) => {
            let report = SpeechReport {
                state: SpeechState::Finished,
                played_chars: None,
            };
            call.server
                .store
                .report_speech(&call.id, &speech.speech_id, report)
                .await?;
            Ok((speech.agent_id, speech.text))
        }
        other => anyhow::bail!("expected speech, got {other:?}"),
    }
}

#[tokio::test]
async fn an_invited_agent_answers_when_it_is_named() -> Result<()> {
    let call = call_with_an_agent().await?;
    let dir = std::env::temp_dir().join(format!("bridge-call-runner-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    let mut speech = call.server.store.subscribe_speech();
    let runner = call.dispatcher(&dir)?;
    let (stop, stopped) = watch::channel(false);
    let running = tokio::spawn(async move {
        runner
            .run_until_shutdown(RunOptions::default(), stopped)
            .await
    });

    call.hear("u1", "Let us look at the release.").await?;
    call.hear("u2", "Builder, is the build green?").await?;
    assert_eq!(
        spoken(&call, &mut speech).await?,
        ("builder-mac".to_string(), "The build is green.".to_string())
    );

    let turns = std::fs::read_to_string(dir.join("turns.jsonl"))?;
    let turns: Vec<&str> = turns.lines().collect();
    assert_eq!(turns.len(), 1, "only the line naming it starts a turn");
    let turn: Value = serde_json::from_str(turns[0])?;
    let prompt = turn["message"]["content"]
        .as_str()
        .context("no prompt in the turn")?;
    // It hears what came before it was named, with who said it.
    for said in [
        "Let us look at the release.",
        "Builder, is the build green?",
    ] {
        let line = prompt
            .lines()
            .find(|line| line.contains(said))
            .with_context(|| format!("'{said}' is not in {prompt}"))?;
        let line: Value = serde_json::from_str(line)?;
        assert_eq!(line["speaker"], "owner");
        assert_eq!(line["role"], "person");
    }

    // Paused, it hears but does not answer. Resumed, it is told what it missed.
    call.pause(true).await?;
    call.hear("u3", "Builder, and the tests?").await?;
    assert!(
        timeout(Duration::from_secs(2), speech.recv())
            .await
            .is_err(),
        "a paused dispatcher answered"
    );
    call.pause(false).await?;
    call.hear("u4", "Builder?").await?;
    spoken(&call, &mut speech).await?;
    let turns = std::fs::read_to_string(dir.join("turns.jsonl"))?;
    let second = turns.lines().nth(1).context("no second turn")?;
    assert!(second.contains("and the tests?"), "{second}");

    // Ending the call ends the process.
    let pid = std::fs::read_to_string(dir.join("pid"))?.trim().to_string();
    assert!(alive(&pid)?, "the session is not running");
    let end = format!("/api/calls/{}/end", call.id);
    let (status, body) = send(&call.server, Method::POST, &end, &call.person, json!({})).await?;
    ensure!(status == StatusCode::OK, "{status}: {body}");
    timeout(WAIT, async {
        while alive(&pid)? {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        anyhow::Ok(())
    })
    .await??;

    stop.send(true)?;
    timeout(WAIT, running).await???;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// A dispatcher that starts part way through a call reads all of it before it answers anything.
#[tokio::test]
async fn what_was_answered_before_a_restart_is_not_answered_again() -> Result<()> {
    let call = call_with_an_agent().await?;
    let dir = std::env::temp_dir().join(format!("bridge-call-runner-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    let store = &call.server.store;

    // The question and its answer are more than a page of the transcript apart.
    call.hear("q1", "Builder, is the build green?").await?;
    for n in 0..600 {
        let line = HeardLine {
            speaker: "owner".to_string(),
            utterance_id: format!("filler-{n}"),
            text: format!("Line {n}."),
            is_final: true,
            started_at_ms: 600_000,
        };
        store.heard_call_line(&call.id, line).await?;
    }
    let answer = store
        .request_speech(&call.id, "builder-mac", "It is.", None)
        .await?;
    let report = SpeechReport {
        state: SpeechState::Finished,
        played_chars: None,
    };
    store
        .report_speech(&call.id, &answer.speech_id, report)
        .await?;

    let mut speech = store.subscribe_speech();
    let runner = call.dispatcher(&dir)?;
    let (stop, stopped) = watch::channel(false);
    let running = tokio::spawn(async move {
        runner
            .run_until_shutdown(RunOptions::default(), stopped)
            .await
    });
    timeout(WAIT, async {
        while !dir.join("pid").exists() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await?;
    assert!(
        timeout(Duration::from_secs(3), speech.recv())
            .await
            .is_err(),
        "it answered a question from before the restart again"
    );
    call.hear("q2", "Builder, and the tests?").await?;
    spoken(&call, &mut speech).await?;
    let turns = std::fs::read_to_string(dir.join("turns.jsonl"))?;
    assert_eq!(turns.lines().count(), 1, "{turns}");

    stop.send(true)?;
    timeout(WAIT, running).await???;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Stands in for the session that writes a call's summary.
const SUMMARIZING_CLAUDE: &str = r#"#!/bin/sh
printf '%s\n' '{"type":"system","subtype":"init","tools":["Read","Grep","Glob"]}'
while IFS= read -r line; do
  printf '%s\n' "$line" >> turns.jsonl
  printf '%s\n' '{"type":"result","is_error":false,"total_cost_usd":0.02,"result":"We agreed to ship Friday.\n<bridge-proposal>{\"action\":\"propose\",\"kind\":\"task\",\"title\":\"Write the release notes\",\"description\":\"Nobody proposed it.\"}</bridge-proposal>"}'
done
"#;

/// Once a call ends, an agent that was in it writes the summary and puts what was missed in front
/// of a person.
#[tokio::test]
async fn the_summary_is_written_when_the_call_ends() -> Result<()> {
    let call = call_with_an_agent().await?;
    let dir = std::env::temp_dir().join(format!("bridge-call-runner-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    call.hear("u1", "We ship on Friday, and someone owes release notes.")
        .await?;
    let upload =
        json!({ "project_slug": "alpha", "filename": "shot.png", "data_base64": "aGVsbG8=" });
    let path = "/api/attachments";
    let (status, shot) = send(&call.server, Method::POST, path, &call.person, upload).await?;
    ensure!(status == StatusCode::CREATED, "{status}: {shot}");
    let shot = shot["id"].as_str().context("no attachment id")?;
    let path = format!("/api/calls/{}/screenshots", call.id);
    let body = json!({ "attachment_id": shot });
    let (status, body) = send(&call.server, Method::POST, &path, &call.person, body).await?;
    ensure!(status == StatusCode::CREATED, "{status}: {body}");
    let end = format!("/api/calls/{}/end", call.id);
    let (status, body) = send(&call.server, Method::POST, &end, &call.person, json!({})).await?;
    ensure!(status == StatusCode::OK, "{status}: {body}");

    let runner = call.dispatcher_with(&dir, "claude", SUMMARIZING_CLAUDE)?;
    let (stop, stopped) = watch::channel(false);
    let running = tokio::spawn(async move {
        runner
            .run_until_shutdown(RunOptions::default(), stopped)
            .await
    });
    let store = &call.server.store;
    let written = timeout(WAIT, async {
        loop {
            let found = store.get_call(&call.id).await?.context("no call")?;
            if found.summary.is_some() {
                return anyhow::Ok(found);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await??;

    let summary = written.summary.context("no summary")?;
    assert_eq!(summary.text, "We agreed to ship Friday.");
    assert_eq!(summary.author, "builder-mac");
    let proposals = store.list_call_proposals(&call.id).await?;
    assert_eq!(proposals.len(), 1, "{proposals:?}");
    assert_eq!(proposals[0].title, "Write the release notes");
    assert_eq!(proposals[0].item_id, None, "nothing is filed by itself");
    let turns = std::fs::read_to_string(dir.join("turns.jsonl"))?;
    assert_eq!(turns.lines().count(), 1, "{turns}");
    assert!(turns.contains("someone owes release notes"), "{turns}");
    // The agent is told which image was shared, so that it can open it.
    let turn: Value = serde_json::from_str(turns.lines().next().context("no turn")?)?;
    let prompt = turn["message"]["content"].as_str().context("no prompt")?;
    assert!(
        prompt.contains(&format!("\"screenshot\":\"{shot}\"")),
        "{prompt}"
    );

    stop.send(true)?;
    timeout(WAIT, running).await???;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Being taken out and invited again gives an agent a new session, and the cap set in the hub
/// while it is in the call holds.
#[tokio::test]
async fn an_agent_invited_again_answers_until_the_cap_is_lowered() -> Result<()> {
    let call = call_with_an_agent().await?;
    let dir = std::env::temp_dir().join(format!("bridge-call-runner-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    let mut speech = call.server.store.subscribe_speech();
    let runner = call.dispatcher(&dir)?;
    let (stop, stopped) = watch::channel(false);
    let running = tokio::spawn(async move {
        runner
            .run_until_shutdown(RunOptions::default(), stopped)
            .await
    });
    call.hear("u1", "Builder, is the build green?").await?;
    // Played to the end, so the new session reads it as answered.
    let SpeechCommand::Speak(answer) = timeout(WAIT, speech.recv()).await?? else {
        anyhow::bail!("expected speech");
    };
    let report = SpeechReport {
        state: SpeechState::Finished,
        played_chars: None,
    };
    let store = &call.server.store;
    store
        .report_speech(&call.id, &answer.speech_id, report)
        .await?;
    let first = std::fs::read_to_string(dir.join("pid"))?.trim().to_string();

    // Both between two looks at the call, as a quick change of mind would be.
    let agents = format!("/api/calls/{}/agents", call.id);
    let out = format!("{agents}/builder-mac");
    for (method, path, body) in [
        (Method::DELETE, &out, json!({})),
        (Method::POST, &agents, json!({ "agent_id": "builder-mac" })),
    ] {
        let (status, body) = send(&call.server, method, path, &call.person, body).await?;
        ensure!(status == StatusCode::OK, "{status}: {body}");
    }
    timeout(WAIT, async {
        while std::fs::read_to_string(dir.join("pid"))?.trim() == first || alive(&first)? {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        anyhow::Ok(())
    })
    .await??;
    call.hear("u2", "Builder, are you back?").await?;
    spoken(&call, &mut speech).await?;

    // One run today, and a cap of one set after the agent joined.
    store
        .claim_dispatch(serde_json::from_value(json!({
            "agent_id": "builder-mac",
            "project_slug": "alpha",
            "scope_key": "channel:general",
            "reply_channel": "general",
            "runtime": "mock",
            "cwd": dir,
            "trigger_seq": 1,
            "trigger_source": "web",
            "trigger_author_id": "owner",
            "worker_id": "test",
        }))?)
        .await?;
    let (status, body) = send(
        &call.server,
        Method::PATCH,
        "/api/dispatch/agents/builder-mac",
        &call.person,
        json!({ "daily_turn_cap": 1 }),
    )
    .await?;
    ensure!(status == StatusCode::OK, "{status}: {body}");
    call.hear("u3", "Builder, one more thing?").await?;
    assert!(
        timeout(Duration::from_secs(3), speech.recv())
            .await
            .is_err(),
        "it answered over its daily cap"
    );

    stop.send(true)?;
    timeout(WAIT, running).await???;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// What a stand-in can't show: that the real CLI starts with only the allowed tools, reads the hub
/// with the call credential, takes an interrupt and resumes. It costs a little, so it is run by
/// hand, signed in to `claude`:
///
/// `cargo test -p bridge-server --test voice_call_runner_e2e_tests -- --ignored --nocapture`
///
/// `BRIDGE_LIVE_CLAUDE` names a binary other than `claude`.
#[tokio::test]
#[ignore = "runs the real claude CLI, which costs money"]
async fn a_real_claude_session_reads_the_hub_takes_an_interrupt_and_resumes() -> Result<()> {
    const PATIENCE: Duration = Duration::from_mins(2);
    let call = call_with_an_agent().await?;
    // Only the hub holds it, so saying it shows the hub's tools were used.
    let codeword = format!("heron-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let item = json!({
        "project_slug": "alpha",
        "title": format!("The codeword is {codeword}"),
        "kind": "task",
    });
    let (status, body) = send(&call.server, Method::POST, "/api/items", &call.person, item).await?;
    ensure!(status.is_success(), "{status}: {body}");
    let path = format!("/api/calls/{}/session", call.id);
    let (status, body) = send(&call.server, Method::POST, &path, &call.agent, json!({})).await?;
    ensure!(status == StatusCode::OK, "{status}: {body}");
    let dir = std::env::temp_dir().join(format!("bridge-call-live-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    let mut config = CallSessionConfig {
        binary: std::env::var_os("BRIDGE_LIVE_CLAUDE")
            .map_or_else(|| PathBuf::from("claude"), PathBuf::from),
        cwd: dir.clone(),
        hub_url: call.server.base_url.clone(),
        call_token: body["token"].as_str().context("no token")?.to_string(),
        session_id: uuid::Uuid::new_v4().to_string(),
        resume: false,
        model: None,
        effort: None,
    };

    let mut session = ClaudeCallSession::start(&config)?;
    let first = "Remember the word 'juniper'. Then use your Bridge tools to list the work items \
                 of project 'alpha', and reply with the codeword in the title and nothing else.";
    let reply = session.ask(first, PATIENCE, None).await?;
    println!("hub read: {reply:?}");
    assert!(reply.text.contains(&codeword), "{}", reply.text);

    let (stop, interrupt) = watch::channel(false);
    let long = "Count from one to five hundred in words, one number per line.";
    let (reply, ()) = tokio::join!(session.ask(long, PATIENCE, Some(interrupt)), async {
        tokio::time::sleep(Duration::from_secs(5)).await;
        stop.send_replace(true);
    });
    let reply = reply?;
    println!("interrupted: {reply:?}");
    assert!(reply.interrupted, "it finished before the interrupt");
    assert!(
        !reply.text.to_lowercase().contains("five hundred"),
        "the interrupt did not stop it"
    );
    let next = "What was the codeword? Reply with it and nothing else.";
    let reply = session.ask(next, PATIENCE, None).await?;
    println!("after the interrupt: {reply:?}");
    assert!(!reply.interrupted);
    assert!(reply.text.contains(&codeword), "{}", reply.text);

    // A new process, so only the resumed conversation holds the word.
    session.close().await;
    config.resume = true;
    let mut session = ClaudeCallSession::start(&config)?;
    let asked = "What word did I ask you to remember? Reply with the word only.";
    let reply = session.ask(asked, PATIENCE, None).await?;
    println!("resumed: {reply:?}");
    assert!(
        reply.text.to_lowercase().contains("juniper"),
        "{}",
        reply.text
    );
    session.close().await;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

fn alive(pid: &str) -> Result<bool> {
    Ok(std::process::Command::new("/bin/kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()?
        .success())
}

#[tokio::test]
async fn only_an_invited_agents_own_token_speaks_for_it() -> Result<()> {
    let call = call_with_an_agent().await?;
    let path = format!("/api/calls/{}/speech", call.id);
    let say = |token| {
        send(
            &call.server,
            Method::POST,
            &path,
            token,
            json!({ "text": "hi" }),
        )
    };
    // The owner is in no call as an agent.
    assert_eq!(say(&call.person).await?.0, StatusCode::FORBIDDEN);
    let (status, body) = send(
        &call.server,
        Method::POST,
        &format!("/api/calls/{}/session", call.id),
        &call.agent,
        json!({}),
    )
    .await?;
    ensure!(status == StatusCode::OK, "{status}: {body}");
    let session = body["token"].as_str().context("no token")?.to_string();
    // A call session only reads.
    let status = say(&session).await?.0;
    assert!(
        status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN,
        "{status}"
    );
    // Nor does the agent's own token until a person calls on it.
    assert_eq!(say(&call.agent).await?.0, StatusCode::CONFLICT);
    let call_on = format!("/api/calls/{}/agents/builder-mac/call-on", call.id);
    for token in [&call.agent, &session] {
        let (status, _) = send(&call.server, Method::POST, &call_on, token, json!({})).await?;
        assert!(
            status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN,
            "{status}"
        );
    }
    let (status, body) = send(
        &call.server,
        Method::POST,
        &call_on,
        &call.person,
        json!({}),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["hands"][0]["state"], "called");
    let (status, body) = say(&call.agent).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["agent_id"], "builder-mac");
    Ok(())
}

async fn agent_entry(call: &Call) -> Result<Value> {
    let (status, body) = send(
        &call.server,
        Method::GET,
        &format!("/api/calls/{}", call.id),
        &call.person,
        json!({}),
    )
    .await?;
    ensure!(status == StatusCode::OK, "{status}: {body}");
    body["participants"]
        .as_array()
        .and_then(|arr| arr.iter().find(|p| p["handle"] == "builder-mac"))
        .cloned()
        .context("missing builder-mac participant")
}

async fn wait_for_agent_state(call: &Call, expected: &str) -> Result<()> {
    let path = format!("/api/calls/{}", call.id);
    timeout(WAIT, async {
        loop {
            let (_, body) = send(&call.server, Method::GET, &path, &call.person, json!({})).await?;
            let state = body["participants"]
                .as_array()
                .and_then(|arr| arr.iter().find(|p| p["handle"] == "builder-mac"))
                .and_then(|p| p["state"].as_str());
            if state == Some(expected) {
                assert!(body["ended_at"].is_null());
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        anyhow::Ok(())
    })
    .await??;
    Ok(())
}

async fn wait_for_agent_turns(call: &Call, expected: i64) -> Result<Value> {
    let path = format!("/api/calls/{}", call.id);
    timeout(WAIT, async {
        loop {
            let (_, body) = send(&call.server, Method::GET, &path, &call.person, json!({})).await?;
            if body["usage"]["agent_turns"].as_i64() == Some(expected) {
                return anyhow::Ok(body);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await?
}

async fn wait_for_replies_used(call: &Call, expected: i64) -> Result<Value> {
    timeout(WAIT, async {
        loop {
            let entry = agent_entry(call).await?;
            if entry["replies_used"].as_i64() == Some(expected) {
                return anyhow::Ok(entry);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await?
}

async fn assert_worker_usage_validation(call: &Call, path: &str) -> Result<()> {
    for token in [&call.person, &call.agent] {
        let (status, _) = send(
            &call.server,
            Method::POST,
            path,
            token,
            json!({ "kind": "stt", "audio_seconds": 1.0 }),
        )
        .await?;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    for bad in [
        json!({ "kind": "stt", "audio_seconds": -1.0 }),
        json!({ "kind": "stt", "audio_seconds": 90000.0 }),
        json!({ "kind": "tts", "characters": -5 }),
        json!({ "kind": "router", "input_tokens": -1 }),
        json!({ "kind": "tts", "characters": 10, "cost_usd": -0.1 }),
    ] {
        let (status, _) = send(&call.server, Method::POST, path, &call.worker, bad).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    Ok(())
}

async fn assert_runner_usage_auth(call: &Call, agent_usage: &str, agent_state: &str) -> Result<()> {
    let payload = json!({ "session_id": "s1", "session_cost_usd": 0.01, "replies_used": 1, "reply_budget": 40 });
    assert_eq!(
        send(
            &call.server,
            Method::POST,
            agent_usage,
            &call.person,
            payload
        )
        .await?
        .0,
        StatusCode::FORBIDDEN
    );
    let dispatched = call
        .server
        .client
        .post(call.server.url(agent_state))
        .bearer_auth(&call.agent)
        .header(bridge_core::DISPATCHED_SESSION_HEADER, "1")
        .json(&json!({ "state": "paused" }))
        .send()
        .await?;
    assert_eq!(dispatched.status(), StatusCode::FORBIDDEN);
    Ok(())
}

#[tokio::test]
async fn worker_and_agent_usage_record_cost_without_double_counting_resumes() -> Result<()> {
    let call = call_with_an_agent().await?;
    let worker_usage = format!("/api/voice/worker/calls/{}/usage", call.id);
    let agent_usage = format!("/api/calls/{}/usage", call.id);
    let agent_state = format!("/api/calls/{}/agent-state", call.id);
    assert_worker_usage_validation(&call, &worker_usage).await?;
    assert_runner_usage_auth(&call, &agent_usage, &agent_state).await?;
    for payload in [
        json!({ "kind": "stt", "audio_seconds": 12.5, "cost_usd": 0.01 }),
        json!({ "kind": "tts", "characters": 200, "cost_usd": 0.003 }),
        json!({ "kind": "router", "input_tokens": 150, "output_tokens": 20, "cost_usd": 0.0005 }),
    ] {
        let (status, body) = send(
            &call.server,
            Method::POST,
            &worker_usage,
            &call.worker,
            payload,
        )
        .await?;
        ensure!(status == StatusCode::NO_CONTENT, "{status}: {body}");
    }
    for payload in [
        json!({ "session_id": "s1", "session_cost_usd": 0.02, "replies_used": 1, "reply_budget": 40 }),
        json!({ "session_id": "s1", "session_cost_usd": 0.02, "replies_used": 1, "reply_budget": 999 }),
        json!({ "session_id": "s1", "session_cost_usd": 0.05, "replies_used": 2, "reply_budget": 40 }),
        json!({ "session_id": "s2", "session_cost_usd": 0.015, "replies_used": 3, "reply_budget": 40 }),
    ] {
        let (status, body) = send(
            &call.server,
            Method::POST,
            &agent_usage,
            &call.agent,
            payload,
        )
        .await?;
        ensure!(status == StatusCode::OK, "{status}: {body}");
    }
    let path = format!("/api/calls/{}", call.id);
    let (_, body) = send(&call.server, Method::GET, &path, &call.person, json!({})).await?;
    assert_eq!(body["usage"]["stt_audio_ms"], 12_500);
    assert_eq!(body["usage"]["tts_characters"], 200);
    assert_eq!(body["usage"]["router_input_tokens"], 150);
    assert_eq!(body["usage"]["router_output_tokens"], 20);
    assert_eq!(body["usage"]["agent_turns"], 3);
    let total = body["usage"]["total_cost_usd"].as_f64().unwrap_or(0.0);
    assert!((total - 0.0785).abs() < 1e-6, "unexpected total: {total}");
    let agent = agent_entry(&call).await?;
    assert_eq!(agent["replies_used"], 3);
    assert_eq!(agent["reply_budget"], 40);
    let cap = json!({ "session_id": "s2", "replies_used": 3, "reply_budget": 3 });
    assert_eq!(
        send(&call.server, Method::POST, &agent_usage, &call.agent, cap)
            .await?
            .0,
        StatusCode::OK
    );
    let speech = format!("/api/calls/{}/speech", call.id);
    assert_eq!(
        send(
            &call.server,
            Method::POST,
            &speech,
            &call.agent,
            json!({ "text": "over" }),
        )
        .await?
        .0,
        StatusCode::CONFLICT
    );
    // Late usage reports remain accepted briefly after the agent leaves and the call ends.
    let remove = format!("/api/calls/{}/agents/builder-mac", call.id);
    let (status, body) = send(
        &call.server,
        Method::DELETE,
        &remove,
        &call.person,
        json!({}),
    )
    .await?;
    ensure!(status == StatusCode::OK, "{status}: {body}");
    let end = format!("/api/calls/{}/end", call.id);
    let (status, body) = send(&call.server, Method::POST, &end, &call.person, json!({})).await?;
    ensure!(status == StatusCode::OK, "{status}: {body}");
    let late = json!({ "session_id": "s2", "session_cost_usd": 0.025, "replies_used": 3, "reply_budget": 3 });
    let (status, body) = send(&call.server, Method::POST, &agent_usage, &call.agent, late).await?;
    ensure!(status == StatusCode::OK, "{status}: {body}");
    let final_total = body["usage"]["total_cost_usd"].as_f64().unwrap_or(0.0);
    assert!(
        (final_total - 0.0885).abs() < 1e-6,
        "unexpected final total: {final_total}"
    );
    Ok(())
}

#[tokio::test]
async fn an_agent_proposes_receives_feedback_and_revises_without_being_renamed() -> Result<()> {
    const SCRIPT: &str = r#"#!/bin/sh
printf '%s\n' '{"type":"system","subtype":"init","tools":["Read","Grep","Glob"]}'
n=0
while IFS= read -r line; do
  n=$((n + 1))
  printf '%s\n' "$line" >> turns.jsonl
  if [ "$n" -eq 1 ]; then
    printf '%s\n' '{"type":"result","is_error":false,"total_cost_usd":0.02,"result":"I saw commit 3517a00.\n```rust\nfn x() {}\n```\nI proposed a bug for it.<bridge-proposal>{\"action\":\"propose\",\"kind\":\"bug\",\"title\":\"Fix idle drop\",\"description\":\"Initial\"}</bridge-proposal>"}'
  else
    pid=$(printf '%s\n' "$line" | sed -n 's/.*\\"id\\":\\"\([^\\]*\)\\".*/\1/p')
    printf '%s\n' "{\"type\":\"result\",\"is_error\":false,\"total_cost_usd\":0.05,\"result\":\"Updated the proposal with the timeout.<bridge-proposal>{\\\"action\\\":\\\"revise\\\",\\\"proposal_id\\\":\\\"$pid\\\",\\\"version\\\":2,\\\"description\\\":\\\"Use 30s timeout\\\"}</bridge-proposal>\"}"
  fi
done
"#;
    let call = call_with_an_agent().await?;
    let dir = std::env::temp_dir().join(format!("bridge-call-runner-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    let mut speech = call.server.store.subscribe_speech();
    let runner = call.dispatcher_with(&dir, "claude", SCRIPT)?;
    let (stop, stopped) = watch::channel(false);
    let running = tokio::spawn(async move {
        runner
            .run_until_shutdown(RunOptions::default(), stopped)
            .await
    });
    call.hear("u1", "Builder, check the idle drop.").await?;
    let (_, first_spoken) = spoken(&call, &mut speech).await?;
    assert!(
        !first_spoken.contains("3517a00") && !first_spoken.contains("fn x()"),
        "{first_spoken}"
    );
    assert!(!first_spoken.contains("bridge-proposal"), "{first_spoken}");
    assert!(
        first_spoken.contains("I proposed a bug for it."),
        "{first_spoken}"
    );
    let proposals_path = format!("/api/calls/{}/proposals", call.id);
    let proposal = wait_for_proposal(&call, |p| p["version"] == 1).await?;
    let pid = proposal["id"]
        .as_str()
        .context("no proposal id")?
        .to_string();
    assert_eq!(proposal["proposed_by"], "builder-mac");
    let fb_path = format!("{proposals_path}/{pid}/feedback");
    let fb = json!({ "version": 1, "feedback": "Include the 30s timeout" });
    let (status, res) = send(&call.server, Method::POST, &fb_path, &call.person, fb).await?;
    ensure!(status == StatusCode::OK, "{status}: {res}");
    let (_, revised_spoken) = spoken(&call, &mut speech).await?;
    assert!(
        revised_spoken.contains("Updated the proposal"),
        "{revised_spoken}"
    );
    let turns = std::fs::read_to_string(dir.join("turns.jsonl"))?;
    assert!(
        turns
            .lines()
            .nth(1)
            .context("no feedback turn")?
            .contains("Include the 30s timeout")
    );
    let updated = wait_for_proposal(&call, |p| p["version"] == 3).await?;
    assert_eq!(updated["id"].as_str(), Some(pid.as_str()));
    assert_eq!(
        (updated["state"].as_str(), updated["description"].as_str()),
        (Some("proposed"), Some("Use 30s timeout"))
    );
    let call_json = wait_for_agent_turns(&call, 2).await?;
    let cost = call_json["usage"]["agent_cost_usd"].as_f64().unwrap_or(0.0);
    assert!(
        (cost - 0.05).abs() < 1e-6,
        "resumed cost should not double-count: {cost}"
    );
    assert_eq!(call_json["usage"]["agent_turns"], 2);
    stop.send(true)?;
    timeout(WAIT, running).await???;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[tokio::test]
async fn an_interrupted_reply_marks_cut_off_and_limits_show_on_the_call() -> Result<()> {
    let call = call_with_an_agent().await?;
    let dir = std::env::temp_dir().join(format!("bridge-call-runner-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    let mut speech = call.server.store.subscribe_speech();
    let runner = call.dispatcher(&dir)?;
    let (stop, stopped) = watch::channel(false);
    let running = tokio::spawn(async move {
        runner
            .run_until_shutdown(RunOptions::default(), stopped)
            .await
    });
    call.hear("u1", "Builder, status?").await?;
    let SpeechCommand::Speak(first) = timeout(WAIT, speech.recv()).await?? else {
        anyhow::bail!("expected speech");
    };
    let cut = SpeechReport {
        state: SpeechState::Interrupted,
        played_chars: Some(4),
    };
    call.server
        .store
        .report_speech(&call.id, &first.speech_id, cut)
        .await?;
    call.pause(true).await?;
    call.hear("u2", "Builder, still there?").await?;
    wait_for_agent_state(&call, "paused").await?;
    call.pause(false).await?;
    call.hear("u3", "Builder, go on.").await?;
    spoken(&call, &mut speech).await?;
    let turns = std::fs::read_to_string(dir.join("turns.jsonl"))?;
    let second_val: Value =
        serde_json::from_str(turns.lines().nth(1).context("missing second turn")?)?;
    let prompt = second_val["message"]["content"]
        .as_str()
        .context("missing prompt")?;
    let cut_line = prompt
        .lines()
        .find(|line| line.contains("\"cut_off\":true"))
        .with_context(|| format!("missing cut_off line in {prompt}"))?;
    let cut_json: Value = serde_json::from_str(cut_line)?;
    assert_eq!(cut_json["role"], "you");
    assert_eq!(cut_json["text"], "The ");
    let agent = wait_for_replies_used(&call, 2).await?;
    assert_eq!(
        (agent["state"].as_str(), agent["replies_used"].as_i64()),
        (Some("active"), Some(2))
    );
    assert_eq!(agent["reply_budget"], 40);
    let run = serde_json::from_value(json!({
        "agent_id": "builder-mac", "project_slug": "alpha", "scope_key": "channel:general",
        "reply_channel": "general", "runtime": "mock", "cwd": dir, "trigger_seq": 1,
        "trigger_source": "web", "trigger_author_id": "owner", "worker_id": "test",
    }))?;
    call.server.store.claim_dispatch(run).await?;
    let cap = json!({ "daily_turn_cap": 1 });
    let (status, body) = send(
        &call.server,
        Method::PATCH,
        "/api/dispatch/agents/builder-mac",
        &call.person,
        cap,
    )
    .await?;
    ensure!(status == StatusCode::OK, "{status}: {body}");
    call.hear("u4", "Builder, one more?").await?;
    wait_for_agent_state(&call, "daily_cap").await?;
    stop.send(true)?;
    timeout(WAIT, running).await???;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// The call's first proposal, once `wanted` accepts it. It is filed just after the hub takes the
/// reply it came with.
async fn wait_for_proposal(call: &Call, wanted: impl Fn(&Value) -> bool) -> Result<Value> {
    let path = format!("/api/calls/{}/proposals", call.id);
    timeout(WAIT, async {
        loop {
            let (_, body) = send(&call.server, Method::GET, &path, &call.person, json!({})).await?;
            if wanted(&body[0]) {
                return anyhow::Ok(body[0].clone());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await?
}

/// The first hand on the call's floor, once `wanted` accepts it.
async fn wait_for_hand(call: &Call, wanted: impl Fn(&Value) -> bool) -> Result<Value> {
    let path = format!("/api/calls/{}", call.id);
    timeout(WAIT, async {
        loop {
            let (_, body) = send(&call.server, Method::GET, &path, &call.person, json!({})).await?;
            if wanted(&body["hands"][0]) {
                return anyhow::Ok(body["hands"][0].clone());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await?
}

#[tokio::test]
async fn a_draft_the_router_asked_for_is_heard_only_when_called_on() -> Result<()> {
    const SCRIPT: &str = r#"#!/bin/sh
printf '%s\n' '{"type":"system","subtype":"init","tools":["Read","Grep","Glob"]}'
while IFS= read -r line; do
  printf '%s\n' "$line" >> turns.jsonl
  printf '%s\n' '{"type":"result","is_error":false,"result":"PREVIEW: About the nightly release\nThe mac runner is out of disk.<bridge-proposal>{\"action\":\"propose\",\"kind\":\"task\",\"title\":\"Free disk\",\"description\":\"D\"}</bridge-proposal>"}'
done
"#;
    let call = call_with_an_agent().await?;
    let dir = std::env::temp_dir().join(format!("bridge-call-draft-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    let store = &call.server.store;
    let _worker = store.connect_voice_worker(None);
    store.set_voice_router(Some("acme".to_string()));
    let mut speech = store.subscribe_speech();
    let runner = call.dispatcher_with(&dir, "claude", SCRIPT)?;
    let (stop, stopped) = watch::channel(false);
    let running = tokio::spawn(async move {
        runner
            .run_until_shutdown(RunOptions::default(), stopped)
            .await
    });

    let line = "We need to work out why the nightly release keeps failing on us.";
    call.hear("u1", line).await?;
    // The hub asks only once people have paused, which the tick notices.
    let ask = timeout(WAIT, async {
        loop {
            store.tick_voice_floors().await?;
            if let Ok(command) = speech.try_recv() {
                return anyhow::Ok(command);
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await??;
    let SpeechCommand::Route(ask) = ask else {
        anyhow::bail!("expected a router question, got {ask:?}");
    };
    assert!(!dir.join("turns.jsonl").exists(), "no turn before the pick");

    let path = format!(
        "/api/voice/worker/calls/{}/routes/{}",
        call.id, ask.route_id
    );
    let answer = json!({
        "wake": ["builder-mac"],
        "usage": { "input_tokens": 40, "output_tokens": 5 },
    });
    let (status, body) = send(&call.server, Method::POST, &path, &call.worker, answer).await?;
    ensure!(status == StatusCode::NO_CONTENT, "{status}: {body}");

    let hand = wait_for_hand(&call, |hand| hand["state"] == "raised").await?;
    assert_eq!(hand["preview"], "About the nightly release");
    assert_eq!(hand["ready"], true);
    assert!(
        speech.try_recv().is_err(),
        "it spoke without being called on"
    );
    let proposals = format!("/api/calls/{}/proposals", call.id);
    let (_, filed) = send(
        &call.server,
        Method::GET,
        &proposals,
        &call.person,
        json!({}),
    )
    .await?;
    assert_eq!(filed, json!([]), "a draft filed a proposal");

    let call_on = format!("/api/calls/{}/agents/builder-mac/call-on", call.id);
    let (status, body) = send(
        &call.server,
        Method::POST,
        &call_on,
        &call.person,
        json!({}),
    )
    .await?;
    ensure!(status == StatusCode::OK, "{status}: {body}");
    assert_eq!(body["usage"]["router_input_tokens"], 40);
    assert_eq!(
        spoken(&call, &mut speech).await?,
        (
            "builder-mac".to_string(),
            "The mac runner is out of disk.".to_string()
        )
    );
    let turns = std::fs::read_to_string(dir.join("turns.jsonl"))?;
    assert_eq!(turns.lines().count(), 1, "the draft is what it says");

    stop.send(true)?;
    timeout(WAIT, running).await???;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[tokio::test]
async fn dismissing_a_hand_stops_the_agent_writing_its_reply() -> Result<()> {
    const SCRIPT: &str = r#"#!/bin/sh
printf '%s\n' '{"type":"system","subtype":"init","tools":["Read","Grep","Glob"]}'
while IFS= read -r line; do
  case "$line" in
    *'"subtype":"interrupt"'*)
      echo yes > interrupted
      printf '%s\n' '{"type":"result","subtype":"error_during_execution","is_error":true,"result":"aborted"}' ;;
    *) printf '%s\n' "$line" >> turns.jsonl ;;
  esac
done
"#;
    let call = call_with_an_agent().await?;
    let dir = std::env::temp_dir().join(format!("bridge-call-dismiss-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    let mut speech = call.server.store.subscribe_speech();
    let runner = call.dispatcher_with(&dir, "claude", SCRIPT)?;
    let (stop, stopped) = watch::channel(false);
    let running = tokio::spawn(async move {
        runner
            .run_until_shutdown(RunOptions::default(), stopped)
            .await
    });

    call.hear("u1", "Builder, is the build green?").await?;
    timeout(WAIT, async {
        while !dir.join("turns.jsonl").exists() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await?;
    let dismiss = format!("/api/calls/{}/agents/builder-mac/dismiss", call.id);
    let (status, body) = send(
        &call.server,
        Method::POST,
        &dismiss,
        &call.person,
        json!({}),
    )
    .await?;
    ensure!(status == StatusCode::OK, "{status}: {body}");
    assert!(body["hands"].is_null(), "{body}");
    wait_for_replies_used(&call, 1).await?;
    assert!(dir.join("interrupted").exists());
    assert!(speech.try_recv().is_err(), "a dismissed reply was spoken");

    stop.send(true)?;
    timeout(WAIT, running).await???;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[tokio::test]
async fn an_invited_agy_agent_runs_an_isolated_acp_session() -> Result<()> {
    const FAKE_AGY: &str = r#"#!/bin/sh
printf '%s\n' "$*" > args.txt
while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '%s\n' "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"protocolVersion\":1}}" ;;
    *'"method":"session/new"'*)
      printf '%s\n' "$line" > new.json
      printf '%s\n' "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"sessionId\":\"agy-1\"}}" ;;
    *'"method":"session/prompt"'*)
      printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"agy-1","update":{"sessionUpdate":"agent_message_chunk","content":{"text":"Antigravity is ready."}}}}'
      printf '%s\n' "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"stopReason\":\"end_turn\"}}" ;;
  esac
done
"#;
    let call = call_with_an_agent().await?;
    let dir = std::env::temp_dir().join(format!("bridge-call-runner-agy-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    let mut speech = call.server.store.subscribe_speech();
    let runner = call.dispatcher_with(&dir, "agy", FAKE_AGY)?;
    let (stop, stopped) = watch::channel(false);
    let running = tokio::spawn(async move {
        runner
            .run_until_shutdown(RunOptions::default(), stopped)
            .await
    });

    call.hear("u1", "Builder, are you connected?").await?;
    assert_eq!(
        spoken(&call, &mut speech).await?,
        (
            "builder-mac".to_string(),
            "Antigravity is ready.".to_string()
        )
    );

    stop.send(true)?;
    timeout(WAIT, running).await???;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[tokio::test]
async fn failing_proposal_feedback_backs_off_and_stops_retrying() -> Result<()> {
    const SCRIPT: &str = r#"#!/bin/sh
printf '%s\n' '{"type":"system","subtype":"init","tools":["Read","Grep","Glob"]}'
while IFS= read -r line; do
  printf '%s\n' "$line" >> turns.jsonl
  count=$(wc -l < turns.jsonl | tr -d ' ')
  if [ "$count" -eq 1 ]; then
    printf '%s\n' '{"type":"result","is_error":false,"total_cost_usd":0.01,"result":"Proposed it.<bridge-proposal>{\"action\":\"propose\",\"kind\":\"task\",\"title\":\"Cap retries\",\"description\":\"Initial\"}</bridge-proposal>"}'
  else
    printf '%s\n' '{"type":"result","subtype":"error","is_error":true,"result":"boom"}'
    exit 1
  fi
done
"#;
    let call = call_with_an_agent().await?;
    let dir = std::env::temp_dir().join(format!("bridge-call-retry-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    let mut speech = call.server.store.subscribe_speech();
    let runner = call.dispatcher_with(&dir, "claude", SCRIPT)?;
    let (stop, stopped) = watch::channel(false);
    let running = tokio::spawn(async move {
        runner
            .run_until_shutdown(RunOptions::default(), stopped)
            .await
    });
    call.hear("u1", "Builder, propose a retry fix.").await?;
    spoken(&call, &mut speech).await?;
    let proposals_path = format!("/api/calls/{}/proposals", call.id);
    let proposal = wait_for_proposal(&call, |p| p["version"] == 1).await?;
    let pid = proposal["id"].as_str().context("no proposal id")?;
    let fb_path = format!("{proposals_path}/{pid}/feedback");
    let fb = json!({ "version": 1, "feedback": "Tighten the wording" });
    let (status, body) = send(&call.server, Method::POST, &fb_path, &call.person, fb).await?;
    ensure!(status == StatusCode::OK, "{status}: {body}");

    // 1 initial proposal turn + MAX_FAILURES (2) failed feedback turns.
    timeout(WAIT, async {
        loop {
            let count =
                std::fs::read_to_string(dir.join("turns.jsonl")).map_or(0, |s| s.lines().count());
            if count >= 3 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await?;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let final_count = std::fs::read_to_string(dir.join("turns.jsonl"))?
        .lines()
        .count();
    assert_eq!(final_count, 3, "feedback loop should stop after 2 failures");

    stop.send(true)?;
    timeout(WAIT, running).await???;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[tokio::test]
async fn the_last_reply_in_the_budget_is_spoken_and_survives_restart() -> Result<()> {
    let call = call_with_an_agent().await?;
    let usage_path = format!("/api/calls/{}/usage", call.id);
    let cap = json!({ "session_id": "init", "replies_used": 0, "reply_budget": 1 });
    let (status, body) = send(&call.server, Method::POST, &usage_path, &call.agent, cap).await?;
    ensure!(status == StatusCode::OK, "{status}: {body}");

    let dir = std::env::temp_dir().join(format!("bridge-call-budget-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    let mut speech = call.server.store.subscribe_speech();
    let runner = call.dispatcher(&dir)?;
    let (stop, stopped) = watch::channel(false);
    let running = tokio::spawn(async move {
        runner
            .run_until_shutdown(RunOptions::default(), stopped)
            .await
    });

    call.hear("u1", "Builder, give me one reply.").await?;
    assert_eq!(
        spoken(&call, &mut speech).await?,
        ("builder-mac".to_string(), "The build is green.".to_string())
    );
    wait_for_agent_state(&call, "turn_budget").await?;
    assert_eq!(agent_entry(&call).await?["replies_used"], 1);
    stop.send(true)?;
    timeout(WAIT, running).await???;

    // A restarted dispatcher sees replies_used == reply_budget and takes no extra turn.
    let dir2 = std::env::temp_dir().join(format!("bridge-call-budget-r2-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir2)?;
    let runner2 = call.dispatcher(&dir2)?;
    let (stop2, stopped2) = watch::channel(false);
    let running2 = tokio::spawn(async move {
        runner2
            .run_until_shutdown(RunOptions::default(), stopped2)
            .await
    });
    call.hear("u2", "Builder, one more after restart?").await?;
    assert!(
        timeout(Duration::from_secs(3), speech.recv())
            .await
            .is_err(),
        "restarted dispatcher spoke past budget"
    );
    assert!(
        !dir2.join("turns.jsonl").exists(),
        "restarted dispatcher should not start a turn once budget is spent"
    );
    assert_eq!(agent_entry(&call).await?["state"], "turn_budget");

    stop2.send(true)?;
    timeout(WAIT, running2).await???;
    std::fs::remove_dir_all(&dir)?;
    std::fs::remove_dir_all(&dir2)?;
    Ok(())
}

#[tokio::test]
async fn pause_and_resume_update_agent_state_without_naming() -> Result<()> {
    let call = call_with_an_agent().await?;
    let dir = std::env::temp_dir().join(format!("bridge-call-state-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    let runner = call.dispatcher(&dir)?;
    let (stop, stopped) = watch::channel(false);
    let running = tokio::spawn(async move {
        runner
            .run_until_shutdown(RunOptions::default(), stopped)
            .await
    });

    wait_for_agent_state(&call, "active").await?;
    call.pause(true).await?;
    wait_for_agent_state(&call, "paused").await?;
    call.pause(false).await?;
    wait_for_agent_state(&call, "active").await?;
    assert!(!dir.join("turns.jsonl").exists());

    stop.send(true)?;
    timeout(WAIT, running).await???;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}
