//! The dispatcher in a call: it starts a session for an invited agent, feeds it what was said and
//! has the reply spoken. A shell script stands in for `claude`, except in the ignored test, which
//! is run by hand against the real CLI.

#![cfg(unix)]

mod common;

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
        let claude = dir.join("claude");
        std::fs::write(&claude, FAKE_CLAUDE)?;
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755))?;
        let config: DispatchConfig = serde_json::from_value(json!({
            "enabled": true,
            "hub_url": self.server.base_url,
            "projects": { "alpha": { "enabled": true, "cwd": dir } },
            "agents": [{
                "agent_id": "builder-mac",
                "runtime": "claude",
                "enabled": true,
                "binary": claude,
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

async fn spoken(speech: &mut broadcast::Receiver<SpeechCommand>) -> Result<(String, String)> {
    match timeout(WAIT, speech.recv()).await?? {
        SpeechCommand::Speak(speech) => Ok((speech.agent_id, speech.text)),
        other @ SpeechCommand::Stop { .. } => anyhow::bail!("expected speech, got {other:?}"),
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
        spoken(&mut speech).await?,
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
    spoken(&mut speech).await?;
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
        .request_speech(&call.id, "builder-mac", "It is.")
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
    spoken(&mut speech).await?;
    let turns = std::fs::read_to_string(dir.join("turns.jsonl"))?;
    assert_eq!(turns.lines().count(), 1, "{turns}");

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
    spoken(&mut speech).await?;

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
    let (status, body) = say(&call.agent).await?;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["agent_id"], "builder-mac");
    Ok(())
}
