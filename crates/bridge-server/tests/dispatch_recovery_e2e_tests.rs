//! End-to-end tests for how the dispatcher recovers when a turn goes wrong, driving the real
//! Claude driver with a fake CLI against an in-process hub.

#![cfg(unix)]
#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Result, bail};
use bridge_core::{
    AgentRole, ClaimDispatch, ClaimItem, CompleteDispatchRun, CreateItem, CreateThread,
    DispatchRouteFilter, DispatchRun, DispatchRunState, ItemKind, ItemStatus, Message,
    MessageSource, NotStarted, PermissionProfile, PostMessage, Priority, ReadMessagesFilter,
    RunEventData, RunEventInput, SessionRoute, SessionState, UpdateDispatchRunWorkspace,
    UsageLimit, format_timestamp,
};
use bridge_dispatch::{
    AgentDispatchConfig, DispatchConfig, DispatchStats, DispatcherRunner, DriverRuntime, HubClient,
    ProjectDispatchConfig, RunOptions,
};
use bridge_server::AuthConfig;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::common::TestServer;

const AGENT: &str = "opus-mac";

/// What the fake CLI does on one call, as shell.
const SUCCEED: &str = r#"echo '{"type":"result","subtype":"success","is_error":false,"result":"done","session_id":"'"$sid"'"}'"#;
const CRASH: &str = "echo 'API Error: 529 overloaded' >&2; exit 1";
const NOT_SIGNED_IN: &str = "echo 'Not logged in. Please run /login' >&2; exit 1";
const NO_SUCH_SESSION: &str = "echo \"No conversation found with session ID: $sid\" >&2; exit 1";
/// Prints a line, as a session that has started does, then hangs.
const HANG: &str = r#"echo '{"type":"system","subtype":"init"}'; exec sleep 60"#;
/// Waits for the test to give the word, then finishes.
const SUCCEED_WHEN_TOLD: &str = r#"while [ ! -e finish ]; do sleep 0.02; done
echo '{"type":"result","subtype":"success","is_error":false,"result":"done","session_id":"'"$sid"'"}'"#;
/// Waits for the test to post as the agent, then crashes.
const CRASH_AFTER_POST: &str =
    "while [ ! -e posted ]; do sleep 0.02; done; echo 'API Error: 529 overloaded' >&2; exit 1";

/// A hub, and a directory holding a CLI that acts out a script and records its calls.
struct Rig {
    server: TestServer,
    dir: PathBuf,
    admin_token: String,
    agent_token: String,
}

/// A dispatcher running until it is stopped.
struct Live {
    stop: watch::Sender<bool>,
    handle: JoinHandle<Result<DispatchStats>>,
}

impl Live {
    async fn stop(self) -> Result<()> {
        self.stop.send_replace(true);
        self.handle.await??;
        Ok(())
    }
}

impl Rig {
    /// `script` is what the CLI does on its first call, its second and so on.
    async fn new(script: &[&str]) -> Result<Self> {
        let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
        // A dispatcher's first start saves where it began.
        server.store.set_dispatch_cursor(0).await?;
        let (_, admin_token) = server.mint_token("zane", AgentRole::Admin).await?;
        let (_, agent_token) = server.mint_token(AGENT, AgentRole::Agent).await?;
        // The hub's ephemeral port sets apart rigs in one process.
        let dir = std::env::temp_dir().join(format!(
            "bridge-recovery-{}-{}",
            std::process::id(),
            server.addr.port()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        for (index, step) in script.iter().enumerate() {
            std::fs::write(dir.join(format!("step-{}", index + 1)), step)?;
        }
        let cli = dir.join("fake-claude");
        std::fs::write(
            &cli,
            r#"#!/bin/sh
n=1
while [ -e "args-$n" ]; do n=$((n + 1)); done
cat > "stdin-$n"
sid=""
mode=""
prev=""
for arg in "$@"; do
  case "$prev" in --session-id|--resume) sid="$arg"; mode="$prev" ;; esac
  prev="$arg"
done
echo "$mode $sid" > "args-$n.tmp"
mv "args-$n.tmp" "args-$n"
. "./step-$n"
"#,
        )?;
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755))?;
        Ok(Self {
            server,
            dir,
            admin_token,
            agent_token,
        })
    }

    fn config(&self) -> DispatchConfig {
        DispatchConfig {
            enabled: true,
            hub_url: self.server.base_url.clone(),
            worker_id: None,
            token_file: None,
            poll_interval_secs: 3,
            waiter_grace_secs: 20,
            projects: BTreeMap::from([(
                "penny".to_string(),
                ProjectDispatchConfig {
                    enabled: true,
                    cwd: self.dir.clone(),
                    allow_agent_worktree_edit: false,
                    allow_approval_gated_merge: false,
                    lead_agent: None,
                    ..ProjectDispatchConfig::default()
                },
            )]),
            agents: vec![AgentDispatchConfig {
                agent_id: AGENT.to_string(),
                display_name: None,
                runtime: DriverRuntime::Claude,
                enabled: true,
                binary: Some(self.dir.join("fake-claude")),
                token_file: None,
                allowed_projects: vec!["penny".to_string()],
                permission_profile: PermissionProfile::ReadReviewReply,
                model: None,
                max_concurrent: 1,
                turn_timeout_secs: 30,
                daily_turn_cap: 0,
                rotate_after_turns: 25,
                rotate_after_idle_secs: 14_400,
                max_agent_bounces: 1,
                allowed_tools: vec![],
                extra_args: vec![],
            }],
        }
    }

    fn runner(&self, config: DispatchConfig) -> Result<DispatcherRunner> {
        Ok(DispatcherRunner::with_tokens_and_drivers(
            config,
            &self.admin_token,
            &BTreeMap::from([(AGENT.to_string(), self.agent_token.clone())]),
            &BTreeMap::new(),
            false,
        )?
        .with_worktree_root(self.dir.join("worktrees"))
        .with_retry_delays(&[Duration::from_millis(50), Duration::from_millis(100)])
        .with_drain_grace(Duration::from_millis(500)))
    }

    /// Runs a dispatcher that picks up every message from the first.
    fn start(runner: DispatcherRunner) -> Live {
        Self::start_from(runner, Some(0))
    }

    /// Starts where the hub says the last dispatcher left off, unless `since_seq` says otherwise.
    fn start_from(runner: DispatcherRunner, since_seq: Option<i64>) -> Live {
        let (stop, stop_rx) = watch::channel(false);
        let options = RunOptions {
            since_seq,
            ..RunOptions::default()
        };
        let handle = tokio::spawn(async move { runner.run_until_shutdown(options, stop_rx).await });
        Live { stop, handle }
    }

    async fn post(
        &self,
        channel: &str,
        author: &str,
        role: AgentRole,
        body: &str,
    ) -> Result<Message> {
        let mentions = body
            .contains("@opus-mac")
            .then(|| AGENT.to_string())
            .into_iter()
            .collect();
        Ok(self
            .server
            .store
            .post_message(PostMessage {
                project_slug: "penny".to_string(),
                channel: channel.to_string(),
                author_id: author.to_string(),
                author_display: None,
                author_role: Some(role),
                body: body.to_string(),
                mentions,
                source: MessageSource::Web,
                external_ref: None,
            })
            .await?)
    }

    async fn ask(&self) -> Result<Message> {
        self.post("general", "zane", AgentRole::Admin, "@opus-mac go")
            .await
    }

    /// The arguments of every call so far: `--session-id <id>` or `--resume <id>`.
    fn calls(&self) -> Vec<(String, String)> {
        (1..)
            .map_while(|n| std::fs::read_to_string(self.dir.join(format!("args-{n}"))).ok())
            .map(|line| {
                let (mode, session) = line.trim().split_once(' ').unwrap();
                (mode.to_string(), session.to_string())
            })
            .collect()
    }

    fn prompt(&self, call: usize) -> String {
        std::fs::read_to_string(self.dir.join(format!("stdin-{call}"))).unwrap()
    }

    async fn runs(&self) -> Result<Vec<DispatchRun>> {
        Ok(self.server.store.list_dispatch_runs(None, None, 20).await?)
    }

    async fn route(&self) -> Result<SessionRoute> {
        let routes = self
            .server
            .store
            .list_session_routes(DispatchRouteFilter::default())
            .await?;
        assert_eq!(routes.len(), 1);
        Ok(routes.into_iter().next().unwrap())
    }

    /// Waits for `count` runs to have ended, and returns them newest first.
    async fn ended(&self, count: usize) -> Result<Vec<DispatchRun>> {
        for _ in 0..600 {
            let runs = self.runs().await?;
            if runs.len() == count && runs.iter().all(|r| r.state.is_terminal()) {
                return Ok(runs);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        bail!("expected {count} ended runs, got {:?}", self.runs().await?)
    }

    async fn called(&self, count: usize) -> Result<()> {
        for _ in 0..600 {
            if self.calls().len() >= count {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        bail!("expected {count} CLI calls, got {:?}", self.calls())
    }
}

/// Drops every request that adds events to a run, such as the one that marks it running.
const NO_EVENTS: (&str, &str) = ("/events ", "");

/// A TCP link to the hub that can be cut.
struct Link {
    url: String,
    cut: watch::Sender<bool>,
    /// Requests whose first line contains the first string get the second as their whole answer.
    blocked: watch::Sender<Option<(&'static str, &'static str)>>,
}

impl Link {
    async fn open(hub: std::net::SocketAddr) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let (cut, cut_rx) = watch::channel(false);
        let (blocked, blocked_rx) = watch::channel(None::<(&'static str, &'static str)>);
        tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                let mut cut = cut_rx.clone();
                let blocked = blocked_rx.clone();
                if *cut.borrow() {
                    continue;
                }
                tokio::spawn(async move {
                    let mut upstream = TcpStream::connect(hub).await?;
                    let (mut from_client, mut to_client) = client.split();
                    let (mut from_hub, mut to_hub) = upstream.split();
                    let requests = async {
                        let mut buf = vec![0; 64 * 1024];
                        loop {
                            let n = from_client.read(&mut buf).await?;
                            let line = buf[..n].split(|b| *b == b'\r').next().unwrap();
                            let line = String::from_utf8_lossy(line);
                            if n == 0 {
                                return std::io::Result::Ok("");
                            }
                            if let Some((request, answer)) = *blocked.borrow()
                                && line.contains(request)
                            {
                                return Ok(answer);
                            }
                            to_hub.write_all(&buf[..n]).await?;
                        }
                    };
                    let answer = tokio::select! {
                        res = requests => res,
                        res = tokio::io::copy(&mut from_hub, &mut to_client) => res.map(|_| ""),
                        _ = cut.wait_for(|cut| *cut) => Ok(""),
                    }?;
                    client.write_all(answer.as_bytes()).await
                });
            }
        });
        Ok(Self { url, cut, blocked })
    }

    fn cut(&self, cut: bool) {
        self.cut.send_replace(cut);
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[tokio::test]
async fn a_crashed_turn_is_retried_as_the_same_run_until_it_succeeds() -> Result<()> {
    let rig = Rig::new(&[CRASH, CRASH, SUCCEED]).await?;
    rig.ask().await?;
    let live = Rig::start(rig.runner(rig.config())?);
    let runs = rig.ended(1).await?;
    live.stop().await?;

    assert_eq!(runs[0].state, DispatchRunState::Succeeded);
    let calls = rig.calls();
    assert_eq!(calls.len(), 3);
    // The crashed cold starts may have left no session, so each attempt starts its own.
    assert!(calls.iter().all(|(mode, _)| mode == "--session-id"));
    assert_ne!(calls[0].1, calls[1].1);
    assert_ne!(calls[1].1, calls[2].1);
    assert!(!rig.prompt(1).contains("[RETRY]"));
    assert_eq!(rig.prompt(3).matches("[RETRY]").count(), 1);
    let (events, _) = rig
        .server
        .store
        .list_run_events(&runs[0].id, 0, 100)
        .await?;
    let events = serde_json::to_string(&events)?;
    assert!(
        events.contains("Attempt 1 of 3 failed, trying again in 0s"),
        "{events}"
    );
    assert!(events.contains("Starting attempt 3 of 3."), "{events}");
    let route = rig.route().await?;
    assert_eq!(route.state, SessionState::Idle);
    assert_eq!(route.session_id, calls[2].1);
    Ok(())
}

#[tokio::test]
async fn retries_stop_at_the_cap() -> Result<()> {
    let rig = Rig::new(&[CRASH, CRASH, CRASH, SUCCEED]).await?;
    rig.ask().await?;
    let live = Rig::start(rig.runner(rig.config())?);
    let runs = rig.ended(1).await?;
    live.stop().await?;

    assert_eq!(runs[0].state, DispatchRunState::Failed);
    assert_eq!(rig.calls().len(), 3);
    assert_eq!(rig.route().await?.state, SessionState::Failed);
    Ok(())
}

#[tokio::test]
async fn a_sign_in_failure_is_not_retried() -> Result<()> {
    let rig = Rig::new(&[NOT_SIGNED_IN, SUCCEED]).await?;
    rig.ask().await?;
    let live = Rig::start(rig.runner(rig.config())?);
    let runs = rig.ended(1).await?;
    live.stop().await?;

    assert_eq!(runs[0].state, DispatchRunState::Failed);
    assert_eq!(rig.calls().len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_timed_out_turn_is_resumed() -> Result<()> {
    let rig = Rig::new(&[HANG, SUCCEED]).await?;
    rig.ask().await?;
    let mut config = rig.config();
    config.agents[0].turn_timeout_secs = 10;
    let live = Rig::start(rig.runner(config)?);
    let runs = rig.ended(1).await?;
    live.stop().await?;

    assert_eq!(runs[0].state, DispatchRunState::Succeeded);
    let calls = rig.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].0, "--session-id");
    assert_eq!(calls[1], ("--resume".to_string(), calls[0].1.clone()));
    Ok(())
}

const SEEN: &str = "[RECENT CONTEXT (ALREADY SEEN / BACKGROUND)]";

#[tokio::test]
async fn a_resumed_session_is_not_sent_what_it_has_seen_and_a_new_one_is() -> Result<()> {
    let rig = Rig::new(&[SUCCEED, SUCCEED, NO_SUCH_SESSION, SUCCEED]).await?;
    let ask = |body| rig.post("general", "zane", AgentRole::Admin, body);
    ask("@opus-mac the code word is plum").await?;
    let live = Rig::start(rig.runner(rig.config())?);
    rig.ended(1).await?;
    ask("@opus-mac what was it?").await?;
    rig.ended(2).await?;
    ask("@opus-mac and now?").await?;
    let runs = rig.ended(3).await?;
    live.stop().await?;
    assert_eq!(runs[0].state, DispatchRunState::Succeeded);

    let calls = rig.calls();
    let modes: Vec<&str> = calls.iter().map(|(mode, _)| mode.as_str()).collect();
    assert_eq!(
        modes,
        ["--session-id", "--resume", "--resume", "--session-id"]
    );
    for (call, question) in [(2, "what was it?"), (3, "and now?")] {
        let prompt = rig.prompt(call);
        assert!(prompt.contains(question));
        assert!(!prompt.contains(SEEN) && !prompt.contains("plum"));
        assert!(prompt.contains("are not repeated here"));
    }
    // The session was gone, so the one that replaced it is told everything.
    let prompt = rig.prompt(4);
    assert!(prompt.contains(SEEN) && prompt.contains("plum") && prompt.contains("what was it?"));
    assert!(prompt.contains("fresh scoped session") && !prompt.contains("are not repeated here"));
    Ok(())
}

#[tokio::test]
async fn a_session_whose_last_turn_was_cancelled_is_sent_the_context_again() -> Result<()> {
    let rig = Rig::new(&[SUCCEED, HANG, SUCCEED]).await?;
    rig.ask().await?;
    let live = Rig::start(rig.runner(rig.config())?);
    rig.ended(1).await?;
    rig.post("general", "zane", AgentRole::Admin, "@opus-mac plum")
        .await?;
    rig.called(2).await?;
    let runs = rig.runs().await?;
    rig.server
        .store
        .request_run_cancel(&runs[0].id, "zane")
        .await?;
    let runs = rig.ended(2).await?;
    assert_eq!(runs[0].state, DispatchRunState::Cancelled);
    rig.ask().await?;
    rig.ended(3).await?;
    live.stop().await?;

    assert_eq!(rig.calls()[2].0, "--resume");
    let prompt = rig.prompt(3);
    assert!(prompt.contains(SEEN) && prompt.contains("plum"));
    Ok(())
}

#[tokio::test]
async fn messages_a_turn_could_not_read_reach_the_next_one() -> Result<()> {
    let rig = Rig::new(&[SUCCEED, SUCCEED, SUCCEED]).await?;
    let link = Link::open(rig.server.addr).await?;
    let mut config = rig.config();
    config.hub_url.clone_from(&link.url);
    let ask = |body| rig.post("general", "zane", AgentRole::Admin, body);
    ask("@opus-mac first").await?;
    let live = Rig::start(rig.runner(config)?);
    rig.ended(1).await?;

    // Only the read that gathers a turn's context asks for 40 messages.
    link.blocked.send_replace(Some(("limit=40", "")));
    ask("the code word is plum").await?;
    ask("@opus-mac second").await?;
    rig.ended(2).await?;
    link.blocked.send_replace(None);
    ask("@opus-mac third").await?;
    let runs = rig.ended(3).await?;
    live.stop().await?;

    assert!(runs.iter().all(|r| r.state == DispatchRunState::Succeeded));
    let second = rig.prompt(2);
    assert!(second.contains("second") && !second.contains("plum"));
    let third = rig.prompt(3);
    assert!(third.contains(SEEN) && third.contains("plum") && third.contains("second"));
    assert_eq!(rig.calls()[2].0, "--session-id");
    Ok(())
}

#[tokio::test]
async fn a_quiet_post_starts_no_turn() -> Result<()> {
    let rig = Rig::new(&[SUCCEED]).await?;
    let (_, neon) = rig.server.mint_token("neon-mac", AgentRole::Agent).await?;
    let post = |wake: Option<bool>| {
        let mut body = serde_json::json!({
            "project_slug": "penny", "channel": "general", "source": "mcp",
            "body": "@opus-mac thanks", "mentions": [AGENT],
        });
        if let Some(wake) = wake {
            body["wake"] = wake.into();
        }
        reqwest::Client::new()
            .post(format!("{}/api/messages", rig.server.base_url))
            .bearer_auth(&neon)
            .json(&body)
            .send()
    };
    let quiet: Message = post(Some(false)).await?.error_for_status()?.json().await?;
    let loud: Message = post(None).await?.error_for_status()?.json().await?;
    assert_eq!(quiet.mentions, [] as [String; 0]);
    assert_eq!(loud.mentions, [AGENT]);
    let live = Rig::start(rig.runner(rig.config())?);
    let runs = rig.ended(1).await?;
    live.stop().await?;
    assert_eq!(runs[0].trigger_seq, loud.seq);
    Ok(())
}

#[tokio::test]
async fn a_turn_that_posted_before_it_failed_is_not_retried() -> Result<()> {
    let rig = Rig::new(&[CRASH_AFTER_POST, SUCCEED]).await?;
    rig.ask().await?;
    let live = Rig::start(rig.runner(rig.config())?);
    rig.called(1).await?;
    rig.post("general", AGENT, AgentRole::Agent, "Here is my answer.")
        .await?;
    std::fs::write(rig.dir.join("posted"), "")?;
    let runs = rig.ended(1).await?;
    live.stop().await?;

    assert_eq!(runs[0].state, DispatchRunState::Failed);
    assert_eq!(rig.calls().len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_turn_that_opened_a_thread_before_it_failed_is_not_retried() -> Result<()> {
    let rig = Rig::new(&[CRASH_AFTER_POST, SUCCEED]).await?;
    rig.ask().await?;
    let live = Rig::start(rig.runner(rig.config())?);
    rig.called(1).await?;
    rig.server
        .store
        .create_thread(CreateThread {
            project_slug: "penny".to_string(),
            title: "Findings".to_string(),
            body: "Here they are.".to_string(),
            category: None,
            author_id: AGENT.to_string(),
            author_model: None,
            tags: vec![],
            pinned: false,
        })
        .await?;
    std::fs::write(rig.dir.join("posted"), "")?;
    let runs = rig.ended(1).await?;
    live.stop().await?;

    assert_eq!(runs[0].state, DispatchRunState::Failed);
    assert_eq!(rig.calls().len(), 1);
    Ok(())
}

#[tokio::test]
async fn an_opening_post_the_hub_adds_is_not_taken_for_the_agents_reply() -> Result<()> {
    let rig = Rig::new(&[CRASH_AFTER_POST, SUCCEED]).await?;
    rig.server
        .mint_token("sonnet-mac", AgentRole::Agent)
        .await?;
    let thread = rig
        .server
        .store
        .create_thread(CreateThread {
            project_slug: "penny".to_string(),
            title: "Findings".to_string(),
            body: "Here they are.".to_string(),
            category: None,
            author_id: AGENT.to_string(),
            author_model: None,
            tags: vec![],
            pinned: false,
        })
        .await?;
    rig.ask().await?;
    let live = Rig::start(rig.runner(rig.config())?);
    rig.called(1).await?;
    reqwest::Client::new()
        .post(format!(
            "{}/api/threads/{}/send-to",
            rig.server.base_url, thread.id
        ))
        .bearer_auth(&rig.admin_token)
        .json(&serde_json::json!({ "targets": ["sonnet-mac"] }))
        .send()
        .await?
        .error_for_status()?;
    std::fs::write(rig.dir.join("posted"), "")?;
    let runs = rig.ended(1).await?;
    live.stop().await?;

    assert_eq!(runs[0].state, DispatchRunState::Succeeded);
    assert_eq!(rig.calls().len(), 2);
    Ok(())
}

#[tokio::test]
async fn a_retry_waits_out_a_pause_and_a_hub_outage() -> Result<()> {
    let rig = Rig::new(&[CRASH, SUCCEED]).await?;
    rig.ask().await?;
    let mut config = rig.config();
    let link = Link::open(rig.server.addr).await?;
    config.hub_url = link.url.clone();
    let runner = rig
        .runner(config)?
        .with_retry_delays(&[Duration::from_secs(2)]);
    let live = Rig::start(runner);
    rig.called(1).await?;
    rig.server.store.set_dispatch_paused(true, "zane").await?;
    link.cut(true);
    tokio::time::sleep(Duration::from_secs(4)).await;
    link.cut(false);
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert_eq!(rig.calls().len(), 1, "retried while paused");

    rig.server.store.set_dispatch_paused(false, "zane").await?;
    let runs = rig.ended(1).await?;
    live.stop().await?;
    assert_eq!(runs[0].state, DispatchRunState::Succeeded);
    assert_eq!(rig.calls().len(), 2);
    Ok(())
}

#[tokio::test]
async fn a_turn_that_ends_during_a_hub_outage_is_reported_once_the_hub_is_back() -> Result<()> {
    let rig = Rig::new(&[SUCCEED_WHEN_TOLD, SUCCEED]).await?;
    rig.ask().await?;
    let mut config = rig.config();
    let link = Link::open(rig.server.addr).await?;
    config.hub_url = link.url.clone();
    let live = Rig::start(rig.runner(config)?);
    rig.called(1).await?;
    link.cut(true);
    std::fs::write(rig.dir.join("finish"), "")?;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(rig.route().await?.state, SessionState::Working);

    link.cut(false);
    let runs = rig.ended(1).await?;
    assert_eq!(runs[0].state, DispatchRunState::Succeeded);
    let route = rig.route().await?;
    assert_eq!(route.state, SessionState::Idle);
    assert_eq!(route.turn_count, 1);

    // The route takes the next message.
    rig.ask().await?;
    rig.ended(2).await?;
    live.stop().await?;
    assert_eq!(rig.calls().len(), 2);
    Ok(())
}

#[tokio::test]
async fn a_dispatcher_shuts_down_even_if_the_hub_is_gone() -> Result<()> {
    let rig = Rig::new(&[SUCCEED_WHEN_TOLD]).await?;
    rig.ask().await?;
    let mut config = rig.config();
    let link = Link::open(rig.server.addr).await?;
    config.hub_url = link.url.clone();
    let live = Rig::start(rig.runner(config)?);
    rig.called(1).await?;
    link.cut(true);
    std::fs::write(rig.dir.join("finish"), "")?;
    tokio::time::timeout(Duration::from_secs(40), live.stop()).await??;
    Ok(())
}

#[tokio::test]
async fn a_run_retired_while_it_waits_is_left_alone() -> Result<()> {
    let rig = Rig::new(&[CRASH, SUCCEED]).await?;
    rig.ask().await?;
    let runner = rig
        .runner(rig.config())?
        .with_retry_delays(&[Duration::from_secs(2)]);
    let live = Rig::start(runner);
    rig.called(1).await?;
    rig.server
        .store
        .retire_stale_dispatch_runs(None, None)
        .await?;
    tokio::time::sleep(Duration::from_secs(4)).await;
    live.stop().await?;

    assert_eq!(rig.runs().await?[0].state, DispatchRunState::Retired);
    assert_eq!(rig.calls().len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_waiting_retry_gives_its_slot_to_other_work_and_does_not_hold_up_a_stop() -> Result<()> {
    let rig = Rig::new(&[CRASH, SUCCEED]).await?;
    rig.ask().await?;
    let runner = rig
        .runner(rig.config())?
        .with_retry_delays(&[Duration::from_secs(600)]);
    let live = Rig::start(runner);
    rig.called(1).await?;
    // The agent may run one turn at a time, and this one is in another scope.
    rig.post("reviews", "zane", AgentRole::Admin, "@opus-mac look at #7")
        .await?;
    rig.called(2).await?;
    tokio::time::timeout(Duration::from_secs(30), live.stop()).await??;

    let mut states: Vec<_> = rig.runs().await?.into_iter().map(|r| r.state).collect();
    states.sort_by_key(|s| s.as_str());
    // The next start may run the waiting one again.
    assert_eq!(
        states,
        [DispatchRunState::Retired, DispatchRunState::Succeeded]
    );
    Ok(())
}

#[tokio::test]
async fn a_turn_cancelled_while_it_waits_to_be_retried_stays_cancelled() -> Result<()> {
    let rig = Rig::new(&[CRASH, SUCCEED]).await?;
    rig.ask().await?;
    let runner = rig
        .runner(rig.config())?
        .with_retry_delays(&[Duration::from_secs(8)]);
    let live = Rig::start(runner);
    rig.called(1).await?;
    let run = rig.runs().await?.remove(0);
    rig.server.store.request_run_cancel(&run.id, "zane").await?;
    let runs = rig.ended(1).await?;
    live.stop().await?;

    assert_eq!(runs[0].state, DispatchRunState::Cancelled);
    assert_eq!(rig.calls().len(), 1);
    assert_eq!(rig.route().await?.session_id, "");
    Ok(())
}

#[tokio::test]
async fn a_turn_cut_off_by_a_stop_is_run_again_once_by_the_next_dispatcher() -> Result<()> {
    let rig = Rig::new(&[HANG, HANG, SUCCEED]).await?;
    let asked = rig.ask().await?;
    let live = Rig::start(rig.runner(rig.config())?);
    rig.called(1).await?;
    // Agents acknowledge a message as they start on it.
    rig.server.store.ack_messages(AGENT, &[asked.seq]).await?;
    // Long enough for the CLI's first line to be read.
    tokio::time::sleep(Duration::from_millis(500)).await;
    tokio::time::timeout(Duration::from_secs(18), live.stop()).await??;
    let runs = rig.runs().await?;
    assert_eq!(runs[0].state, DispatchRunState::Retired);
    assert_eq!(rig.route().await?.state, SessionState::Idle);

    let live = Rig::start_from(rig.runner(rig.config())?, None);
    rig.called(2).await?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let calls = rig.calls();
    assert_eq!(calls[1], ("--resume".to_string(), calls[0].1.clone()));
    assert!(rig.prompt(2).contains("was cut off by a restart"));
    live.stop().await?;

    // Cut off a second time, it stays down, and the next message still runs.
    let live = Rig::start_from(rig.runner(rig.config())?, None);
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(rig.calls().len(), 2);
    rig.ask().await?;
    let runs = rig.ended(2).await?;
    live.stop().await?;
    assert_eq!(runs[0].state, DispatchRunState::Succeeded);
    assert_eq!(runs[1].state, DispatchRunState::Retired);
    assert_eq!(rig.calls().len(), 3);
    Ok(())
}

#[tokio::test]
async fn a_turn_may_finish_while_the_dispatcher_drains_but_no_other_starts() -> Result<()> {
    let rig = Rig::new(&[SUCCEED_WHEN_TOLD, SUCCEED]).await?;
    rig.ask().await?;
    let runner = rig
        .runner(rig.config())?
        .with_drain_grace(Duration::from_secs(20));
    let live = Rig::start(runner);
    rig.called(1).await?;
    rig.ask().await?;
    tokio::time::sleep(Duration::from_secs(1)).await;
    live.stop.send_replace(true);
    tokio::time::sleep(Duration::from_millis(500)).await;
    std::fs::write(rig.dir.join("finish"), "")?;
    live.stop().await?;
    let runs = rig.runs().await?;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].state, DispatchRunState::Succeeded);

    let live = Rig::start_from(rig.runner(rig.config())?, None);
    let runs = rig.ended(2).await?;
    live.stop().await?;
    assert_eq!(runs[0].state, DispatchRunState::Succeeded);
    assert_eq!(rig.calls().len(), 2);
    Ok(())
}

#[tokio::test]
async fn a_turn_left_running_by_a_crash_is_run_again_in_a_new_session() -> Result<()> {
    let rig = Rig::new(&[HANG, NO_SUCH_SESSION, SUCCEED]).await?;
    rig.ask().await?;
    let mut config = rig.config();
    // The same name both times, as a dispatcher set up with one has.
    config.worker_id = Some(" mac ".to_string());
    let live = Rig::start(rig.runner(config.clone())?);
    rig.called(1).await?;
    live.handle.abort();
    assert!(live.handle.await.is_err());
    assert!(!rig.runs().await?[0].state.is_terminal());

    let live = Rig::start_from(rig.runner(config)?, Some(0));
    let runs = rig.ended(1).await?;
    // It was retired for a moment first.
    let runs = if runs[0].state == DispatchRunState::Retired {
        rig.called(3).await?;
        rig.ended(1).await?
    } else {
        runs
    };
    live.stop().await?;
    assert_eq!(runs[0].state, DispatchRunState::Succeeded);
    let calls = rig.calls();
    assert_eq!(calls[1], ("--resume".to_string(), calls[0].1.clone()));
    assert_eq!(calls[2].0, "--session-id");
    assert_eq!(rig.route().await?.session_id, calls[2].1);
    Ok(())
}

#[tokio::test]
async fn a_cut_off_turn_that_posted_is_not_run_again() -> Result<()> {
    let rig = Rig::new(&[HANG, SUCCEED]).await?;
    rig.ask().await?;
    let live = Rig::start(rig.runner(rig.config())?);
    rig.called(1).await?;
    rig.post("general", AGENT, AgentRole::Agent, "Here is my answer.")
        .await?;
    live.stop().await?;
    let live = Rig::start_from(rig.runner(rig.config())?, None);
    tokio::time::sleep(Duration::from_secs(5)).await;
    live.stop().await?;
    assert_eq!(rig.runs().await?[0].state, DispatchRunState::Retired);
    assert_eq!(rig.calls().len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_turn_another_dispatcher_took_over_stops_without_touching_its_run() -> Result<()> {
    let rig = Rig::new(&[HANG, SUCCEED_WHEN_TOLD]).await?;
    rig.ask().await?;
    let first = Rig::start(rig.runner(rig.config())?);
    rig.called(1).await?;
    let second = Rig::start_from(rig.runner(rig.config())?, Some(0));
    rig.called(2).await?;
    // Long enough for the first to notice and stop its CLI.
    tokio::time::sleep(Duration::from_secs(4)).await;
    first.stop().await?;
    assert_eq!(rig.runs().await?[0].state, DispatchRunState::Running);
    std::fs::write(rig.dir.join("finish"), "")?;
    let runs = rig.ended(1).await?;
    second.stop().await?;
    assert_eq!(runs[0].state, DispatchRunState::Succeeded);
    assert_eq!(rig.calls().len(), 2);
    Ok(())
}

#[tokio::test]
async fn an_agent_starts_only_once_the_hub_has_recorded_its_run_as_running() -> Result<()> {
    for retired_meanwhile in [false, true] {
        let rig = Rig::new(&[SUCCEED]).await?;
        rig.ask().await?;
        let mut config = rig.config();
        let link = Link::open(rig.server.addr).await?;
        config.hub_url = link.url.clone();
        link.blocked.send_replace(Some(NO_EVENTS));
        let live = Rig::start(rig.runner(config)?);
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(rig.runs().await?[0].state, DispatchRunState::Claimed);
        assert_eq!(rig.calls().len(), 0);

        if retired_meanwhile {
            rig.server
                .store
                .retire_stale_dispatch_runs(None, None)
                .await?;
        }
        link.blocked.send_replace(None);
        let (state, calls) = if retired_meanwhile {
            tokio::time::sleep(Duration::from_secs(4)).await;
            (DispatchRunState::Retired, 0)
        } else {
            (DispatchRunState::Succeeded, 1)
        };
        let runs = rig.ended(1).await?;
        live.stop().await?;
        assert_eq!(runs[0].state, state);
        assert_eq!(rig.calls().len(), calls);
    }
    Ok(())
}

#[tokio::test]
async fn a_run_that_cannot_be_recorded_as_running_is_requeued_by_a_stop() -> Result<()> {
    // Whether or not the hub answers again once the stop has begun.
    for back_in_time in [false, true] {
        let rig = Rig::new(&[SUCCEED]).await?;
        rig.ask().await?;
        let mut config = rig.config();
        let link = Link::open(rig.server.addr).await?;
        config.hub_url = link.url.clone();
        link.blocked.send_replace(Some(NO_EVENTS));
        let runner = rig
            .runner(config.clone())?
            .with_drain_grace(Duration::from_secs(8));
        let live = Rig::start(runner);
        tokio::time::sleep(Duration::from_secs(1)).await;
        live.stop.send_replace(true);
        tokio::time::sleep(Duration::from_millis(100)).await;
        if back_in_time {
            link.blocked.send_replace(None);
        }
        live.stop().await?;
        assert_eq!(rig.runs().await?[0].state, DispatchRunState::Retired);
        assert_eq!(rig.route().await?.session_id, "");
        assert_eq!(rig.calls().len(), 0);

        link.blocked.send_replace(None);
        let live = Rig::start_from(rig.runner(config)?, None);
        rig.called(1).await?;
        let runs = rig.ended(1).await?;
        live.stop().await?;
        assert_eq!(runs[0].state, DispatchRunState::Succeeded);
        assert_eq!(rig.calls()[0].0, "--session-id");
    }
    Ok(())
}

#[tokio::test]
async fn an_agent_does_not_start_on_a_run_the_hub_refuses_or_an_operator_cancelled() -> Result<()> {
    const REFUSED: (&str, &str) = (
        "/events ",
        "HTTP/1.1 400 Bad Request\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
    );
    for (block, state) in [
        (REFUSED, DispatchRunState::Failed),
        (NO_EVENTS, DispatchRunState::Cancelled),
    ] {
        let rig = Rig::new(&[SUCCEED]).await?;
        rig.ask().await?;
        let mut config = rig.config();
        let link = Link::open(rig.server.addr).await?;
        config.hub_url = link.url.clone();
        link.blocked.send_replace(Some(block));
        let live = Rig::start(rig.runner(config)?);
        if state == DispatchRunState::Cancelled {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let run = rig.runs().await?.remove(0);
            rig.server.store.request_run_cancel(&run.id, "zane").await?;
        }
        let runs = rig.ended(1).await?;
        live.stop().await?;
        assert_eq!(runs[0].state, state);
        assert_eq!(rig.calls().len(), 0);
        assert_ne!(rig.route().await?.state, SessionState::Working);
    }
    Ok(())
}

#[tokio::test]
async fn a_hub_that_is_still_starting_does_not_lose_a_cut_off_turn() -> Result<()> {
    let rig = Rig::new(&[HANG, SUCCEED]).await?;
    rig.ask().await?;
    let live = Rig::start(rig.runner(rig.config())?);
    rig.called(1).await?;
    live.stop().await?;

    let mut config = rig.config();
    let link = Link::open(rig.server.addr).await?;
    config.hub_url = link.url.clone();
    link.blocked.send_replace(Some(("GET /api/dispatch", "")));
    let live = Rig::start_from(rig.runner(config)?, None);
    tokio::time::sleep(Duration::from_millis(500)).await;
    link.blocked.send_replace(None);
    rig.called(2).await?;
    let runs = rig.ended(1).await?;
    live.stop().await?;
    assert_eq!(runs[0].state, DispatchRunState::Succeeded);
    Ok(())
}

#[tokio::test]
async fn one_note_says_that_the_bounce_cap_stopped_a_conversation() -> Result<()> {
    let rig = Rig::new(&[SUCCEED; 5]).await?;
    // The other agent is one this dispatcher runs too, so a note that woke it would show.
    let other = "sonnet-mac";
    let (_, other_token) = rig.server.mint_token(other, AgentRole::Agent).await?;
    let mut config = rig.config();
    let mut second = config.agents[0].clone();
    second.agent_id = other.to_string();
    config.agents.push(second);
    let runner = |config: DispatchConfig| -> Result<DispatcherRunner> {
        Ok(DispatcherRunner::with_tokens_and_drivers(
            config,
            &rig.admin_token,
            &BTreeMap::from([
                (AGENT.to_string(), rig.agent_token.clone()),
                (other.to_string(), other_token.clone()),
            ]),
            &BTreeMap::new(),
            false,
        )?
        .with_worktree_root(rig.dir.join("worktrees")))
    };
    let notes = async || -> Result<Vec<Message>> {
        Ok(rig
            .server
            .store
            .read_messages(bridge_core::ReadMessagesFilter {
                channel: Some("general".to_string()),
                ..Default::default()
            })
            .await?
            .into_iter()
            .filter(|m| m.body.starts_with("Paused after 1 turn here"))
            .collect())
    };
    let settle = || tokio::time::sleep(Duration::from_millis(1500));
    let bounce = || rig.post("general", other, AgentRole::Agent, "@opus-mac your turn");

    // The cap is one turn. A cut link on the way must not lose the note.
    let link = Link::open(rig.server.addr).await?;
    config.hub_url = link.url.clone();
    let live = Rig::start(runner(config.clone())?);
    bounce().await?;
    rig.ended(1).await?;
    assert_eq!(notes().await?.len(), 0);
    link.blocked.send_replace(Some(("POST /api/messages ", "")));
    bounce().await?;
    settle().await;
    assert_eq!(notes().await?.len(), 0);
    link.blocked.send_replace(None);
    // A dispatcher catches up every three seconds.
    tokio::time::sleep(Duration::from_secs(4)).await;
    for _ in 0..3 {
        bounce().await?;
        settle().await;
    }
    live.stop().await?;
    let live = Rig::start_from(runner(config)?, None);
    settle().await;
    bounce().await?;
    settle().await;
    let posted = notes().await?;
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].author_id, AGENT);
    assert_eq!(posted[0].mentions, Vec::<String>::new());
    assert_eq!(rig.runs().await?.len(), 1, "the note started a turn");
    assert_eq!(rig.route().await?.state, SessionState::NeedsInput);

    // A person sets it going again, and the next stop gets its own note.
    rig.ask().await?;
    rig.ended(2).await?;
    bounce().await?;
    rig.ended(3).await?;
    bounce().await?;
    settle().await;
    bounce().await?;
    settle().await;
    live.stop().await?;
    assert_eq!(notes().await?.len(), 2);
    assert_eq!(rig.runs().await?.len(), 3);
    Ok(())
}

#[tokio::test]
async fn a_dispatcher_cannot_report_on_a_run_another_one_has_claimed_since() -> Result<()> {
    let rig = Rig::new(&[]).await?;
    let asked = rig.ask().await?;
    let store = &rig.server.store;
    let claim = |worker: &str| ClaimDispatch {
        agent_id: AGENT.to_string(),
        project_slug: "penny".to_string(),
        scope_key: "channel:general".to_string(),
        reply_channel: "general".to_string(),
        runtime: "claude".to_string(),
        cwd: "/tmp".to_string(),
        worktree_branch: None,
        permission_profile: PermissionProfile::ReadReviewReply,
        preassigned_session_id: Some("s-1".to_string()),
        trigger_seq: asked.seq,
        trigger_source: MessageSource::Web,
        trigger_author_id: "zane".to_string(),
        trigger_author_role: Some(AgentRole::Admin),
        coalesced_seqs: vec![],
        worker_id: worker.to_string(),
        force_rotate: false,
        streams_events: false,
    };
    store.claim_dispatch(claim("first büro")).await?;
    store.retire_stale_dispatch_runs(None, None).await?;
    let run = store
        .claim_dispatch(claim("second büro"))
        .await?
        .run
        .unwrap();

    let hub = HubClient::new(&rig.server.base_url, &rig.agent_token)?;
    let running = [RunEventInput {
        ts: None,
        data: RunEventData::State {
            state: DispatchRunState::Running,
            reason: None,
        },
    }];
    let report = async |report: usize, worker: &str| -> Result<()> {
        match report {
            0 => {
                let workspace = UpdateDispatchRunWorkspace {
                    run_id: run.id.clone(),
                    cwd: "/tmp/x".to_string(),
                    worktree_branch: None,
                    permission_profile: PermissionProfile::ReadReviewReply,
                    clear_session_id: false,
                    session_id: None,
                    expected_agent_id: None,
                    expected_worker_id: Some(worker.to_string()),
                };
                hub.update_dispatch_run_workspace(&workspace).await?;
            }
            1 => hub.append_run_events(&run.id, worker, &running).await?,
            _ => {
                let completion = CompleteDispatchRun {
                    run_id: run.id.clone(),
                    run_state: DispatchRunState::Succeeded,
                    session_state: SessionState::Idle,
                    session_id: None,
                    clear_session_id: false,
                    last_dispatched_seq: None,
                    human_triggered: true,
                    summary: None,
                    error: None,
                    expected_agent_id: None,
                    expected_worker_id: Some(worker.to_string()),
                    worktree_branch: None,
                    usage: None,
                };
                hub.complete_dispatch_run(&completion).await?;
            }
        }
        Ok(())
    };
    for step in 0..3 {
        let before = rig.runs().await?;
        let late = report(step, "first büro").await.unwrap_err().to_string();
        assert!(late.contains("409"), "{step}: {late}");
        assert_eq!(rig.runs().await?, before, "{step}");
        report(step, "second büro").await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_report_that_names_no_dispatcher_is_still_taken() -> Result<()> {
    let rig = Rig::new(&[HANG]).await?;
    rig.ask().await?;
    let live = Rig::start(rig.runner(rig.config())?);
    rig.called(1).await?;
    let run = rig.runs().await?.remove(0);
    // As an older runner sends it.
    let status = reqwest::Client::new()
        .post(format!(
            "{}/api/dispatch/runs/{}/complete",
            rig.server.base_url, run.id
        ))
        .bearer_auth(&rig.agent_token)
        .json(&serde_json::json!({ "run_state": "succeeded", "session_state": "idle" }))
        .send()
        .await?
        .status();
    assert!(status.is_success(), "{status}");
    assert_eq!(rig.runs().await?[0].state, DispatchRunState::Succeeded);
    live.handle.abort();
    Ok(())
}

/// Refuses the turn over the five-hour limit, as Claude Code 2.1.358 does, which resets in
/// `$reset` seconds.
fn refused(reset: u32) -> String {
    let limited = format!(
        r#"at=$(($(date +%s) + {reset}))
echo '{{"type":"rate_limit_event","rate_limit_info":{{"status":"rejected","resetsAt":'$at',"rateLimitType":"five_hour","overageStatus":"rejected","isUsingOverage":false}}}}'
"#
    );
    limited
        + r#"echo '{"type":"result","subtype":"success","is_error":true,"api_error_status":429,"result":"You have hit your 5-hour limit"}'; exit 1"#
}

impl Rig {
    /// A dispatcher that looks at held turns often.
    fn start_checking(&self, since_seq: Option<i64>) -> Result<Live> {
        let runner = self
            .runner(self.config())?
            .with_capped_retry(Duration::from_millis(100));
        Ok(Self::start_from(runner, since_seq))
    }

    /// Why agents have not started on `message`.
    async fn why(&self, message: &Message) -> Result<Vec<NotStarted>> {
        let read = self.server.store.read_messages(ReadMessagesFilter {
            since: Some(message.seq - 1),
            limit: Some(1),
            ..Default::default()
        });
        Ok(read.await?.remove(0).not_started)
    }

    /// Waits until `message` gives `reason` for an agent that has not started.
    async fn shows(&self, message: &Message, reason: &str) -> Result<()> {
        for _ in 0..300 {
            if self.why(message).await?.iter().any(|n| n.reason == reason) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        bail!("expected {reason}, got {:?}", self.why(message).await?)
    }
}

#[tokio::test]
async fn a_usage_limit_holds_the_agents_turns_and_runs_each_once_after_the_reset() -> Result<()> {
    let rig = Rig::new(&[&refused(3), SUCCEED, SUCCEED]).await?;
    rig.post("general", "zane", AgentRole::Admin, "The build is red.")
        .await?;
    let refused = rig.ask().await?;
    let live = rig.start_checking(Some(0))?;
    let runs = rig.ended(1).await?;
    assert_eq!(runs[0].state, DispatchRunState::Retired);
    assert!(UsageLimit::of_run(&runs[0]).is_some());
    assert_eq!(rig.route().await?.state, SessionState::Idle);

    // Another conversation waits too, without its agent being started.
    let held = rig
        .post("ideas", "zane", AgentRole::Admin, "@opus-mac hi")
        .await?;
    // What the agent says from an interactive session is not this turn's.
    rig.post("elsewhere", AGENT, AgentRole::Agent, "Unrelated.")
        .await?;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(rig.calls().len(), 1);
    let resets_at = UsageLimit::of_run(&runs[0]).unwrap().resets_at;
    for message in [&refused, &held] {
        let shown = rig.why(message).await?;
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].reason, "usage_limit");
        assert_eq!(shown[0].until, Some(format_timestamp(resets_at)));
    }

    rig.called(3).await?;
    let runs = rig.ended(2).await?;
    for message in [&refused, &held] {
        assert_eq!(rig.why(message).await?, Vec::new());
    }
    live.stop().await?;
    assert!(runs.iter().all(|r| r.state == DispatchRunState::Succeeded));
    let again = "was stopped by a usage limit";
    // The resumed session never got as far as reading what it was sent.
    let retry = (2..=3).find(|n| rig.prompt(*n).contains(again)).unwrap();
    assert_eq!(rig.calls()[retry - 1].0, "--resume");
    for sent in ["The build is red.", "@opus-mac go"] {
        assert!(rig.prompt(retry).contains(sent), "{sent}");
    }
    assert_eq!(
        (2..=3).filter(|n| rig.prompt(*n).contains(again)).count(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn a_turn_refused_again_after_the_reset_fails() -> Result<()> {
    let rig = Rig::new(&[&refused(2), &refused(60)]).await?;
    rig.ask().await?;
    let live = rig.start_checking(Some(0))?;
    rig.called(2).await?;
    let runs = rig.ended(1).await?;
    live.stop().await?;
    assert_eq!(runs[0].state, DispatchRunState::Failed);
    assert!(UsageLimit::of_run(&runs[0]).is_some());
    assert_eq!(rig.calls().len(), 2);
    Ok(())
}

#[tokio::test]
async fn a_restart_does_not_use_up_the_retry_after_a_usage_limit() -> Result<()> {
    let rig = Rig::new(&[&refused(6), SUCCEED]).await?;
    rig.ask().await?;
    let live = rig.start_checking(Some(0))?;
    rig.ended(1).await?;
    live.stop().await?;

    let live = rig.start_checking(None)?;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(rig.calls().len(), 1);
    rig.called(2).await?;
    let runs = rig.ended(1).await?;
    live.stop().await?;
    assert_eq!(runs[0].state, DispatchRunState::Succeeded);
    assert!(rig.prompt(2).contains("was stopped by a usage limit"));
    Ok(())
}

#[tokio::test]
async fn a_batch_held_over_a_restart_says_so_until_it_starts() -> Result<()> {
    let rig = Rig::new(&[SUCCEED_WHEN_TOLD, &refused(6), SUCCEED]).await?;
    rig.ask().await?;
    let live = rig.start_checking(Some(0))?;
    rig.called(1).await?;
    // Both wait for the first turn, then share the next one.
    let batch = [rig.ask().await?, rig.ask().await?];
    for message in &batch {
        rig.shows(message, "scope_busy").await?;
    }
    std::fs::write(rig.dir.join("finish"), "")?;
    rig.called(2).await?;
    rig.ended(2).await?;
    for message in &batch {
        rig.shows(message, "usage_limit").await?;
    }
    live.stop().await?;

    // The next dispatcher finds only the message that the cut-off run was started for.
    let live = rig.start_checking(Some(batch[0].seq))?;
    rig.called(3).await?;
    rig.ended(2).await?;
    live.stop().await?;
    for message in &batch {
        assert_eq!(rig.why(message).await?, Vec::new());
    }
    Ok(())
}

#[tokio::test]
async fn a_turn_whose_usage_limit_has_reset_says_that_the_agent_is_busy() -> Result<()> {
    let busy = "while [ ! -e refused ]; do sleep 0.02; done";
    let other = format!("{busy}\n{SUCCEED}");
    let rig = Rig::new(&[&other, &refused(3), SUCCEED]).await?;
    let mut config = rig.config();
    config.agents[0].max_concurrent = 2;
    let runner = rig
        .runner(config)?
        .with_capped_retry(Duration::from_millis(100));
    rig.post("ideas", "zane", AgentRole::Admin, "@opus-mac hi")
        .await?;
    let live = Rig::start(runner);
    rig.called(1).await?;
    let held = rig.ask().await?;
    rig.called(2).await?;
    rig.shows(&held, "usage_limit").await?;
    // The other turn keeps the only slot that is left.
    let settings = serde_json::json!({ "max_concurrent": 1 });
    rig.server
        .patch_json(
            &format!("/api/dispatch/agents/{AGENT}"),
            Some(&rig.admin_token),
            settings,
        )
        .await?;
    rig.shows(&held, "at_capacity").await?;
    std::fs::write(rig.dir.join("refused"), "")?;
    rig.called(3).await?;
    rig.ended(2).await?;
    live.stop().await?;
    assert_eq!(rig.why(&held).await?, Vec::new());
    Ok(())
}

#[tokio::test]
async fn a_turn_that_posted_before_a_usage_limit_is_not_run_again() -> Result<()> {
    let refused = format!("while [ ! -e posted ]; do sleep 0.02; done\n{}", refused(2));
    let rig = Rig::new(&[&refused, SUCCEED]).await?;
    rig.ask().await?;
    let live = rig.start_checking(Some(0))?;
    rig.called(1).await?;
    rig.post("general", AGENT, AgentRole::Agent, "Here is my answer.")
        .await?;
    std::fs::write(rig.dir.join("posted"), "")?;
    let runs = rig.ended(1).await?;
    tokio::time::sleep(Duration::from_secs(7)).await;
    live.stop().await?;
    assert_eq!(runs[0].state, DispatchRunState::Failed);
    assert_eq!(rig.calls().len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_post_from_another_turn_does_not_stop_the_retry_after_a_usage_limit() -> Result<()> {
    let refuse_when_told = format!("while [ ! -e posted ]; do sleep 0.02; done\n{}", refused(2));
    let busy = "while [ ! -e refused ]; do sleep 0.02; done";
    let other = format!("{busy}\n{SUCCEED}");
    let rig = Rig::new(&[&refuse_when_told, &other, SUCCEED]).await?;
    let mut config = rig.config();
    config.agents[0].max_concurrent = 2;
    rig.ask().await?;
    let runner = rig
        .runner(config)?
        .with_capped_retry(Duration::from_millis(100));
    let live = Rig::start(runner);
    rig.called(1).await?;
    rig.post("ideas", "zane", AgentRole::Admin, "@opus-mac hi")
        .await?;
    rig.called(2).await?;
    rig.post("ideas", AGENT, AgentRole::Agent, "An idea.")
        .await?;
    std::fs::write(rig.dir.join("posted"), "")?;
    tokio::time::sleep(Duration::from_secs(1)).await;
    std::fs::write(rig.dir.join("refused"), "")?;
    rig.called(3).await?;
    let runs = rig.ended(2).await?;
    live.stop().await?;
    assert!(runs.iter().all(|r| r.state == DispatchRunState::Succeeded));
    Ok(())
}

#[tokio::test]
async fn resuming_the_dispatcher_ends_a_usage_limit_hold_early() -> Result<()> {
    let rig = Rig::new(&[&refused(3600), SUCCEED]).await?;
    rig.ask().await?;
    let live = rig.start_checking(Some(0))?;
    rig.ended(1).await?;
    for paused in [true, false] {
        rig.server.store.set_dispatch_paused(paused, "zane").await?;
    }
    rig.called(2).await?;
    let runs = rig.ended(1).await?;
    live.stop().await?;
    assert_eq!(runs[0].state, DispatchRunState::Succeeded);
    Ok(())
}

#[tokio::test]
async fn a_second_worktree_turn_waits_for_the_first_to_release_its_lock() -> Result<()> {
    use bridge_dispatch::try_acquire_worktree_lock;
    use std::process::Command;

    let rig = Rig::new(&[SUCCEED]).await?;
    let init_git = |args: &[&str]| -> Result<()> {
        let ok = Command::new("git")
            .arg("-C")
            .arg(&rig.dir)
            .args(args)
            .status()?
            .success();
        anyhow::ensure!(ok, "git {args:?} failed");
        Ok(())
    };
    init_git(&["init", "-b", "main"])?;
    init_git(&["config", "user.email", "test@example.com"])?;
    init_git(&["config", "user.name", "Test"])?;
    std::fs::write(rig.dir.join("README.md"), "# test\n")?;
    init_git(&["add", "."])?;
    init_git(&["commit", "-q", "-m", "init"])?;

    let wt_root = rig.dir.join("worktrees");
    let thread = rig
        .server
        .store
        .create_thread(CreateThread {
            project_slug: "penny".to_string(),
            title: "Worktree lock check".to_string(),
            body: "Check single-writer exclusion.".to_string(),
            category: None,
            author_id: "zane".to_string(),
            author_model: None,
            tags: vec![],
            pinned: false,
        })
        .await?;
    let scope = format!("thread:{}", thread.id);
    let wt_loc = bridge_dispatch::resolve_worktree_location(&wt_root, "penny", AGENT, &scope);
    let holder = try_acquire_worktree_lock(
        &wt_root,
        "penny",
        AGENT,
        &scope,
        true,
        Some("pid=999 worker=old-turn\n"),
    )?
    .expect("acquire initial worktree lock");

    let call_log = rig.dir.join("wt-call-cwd");
    let wt_cli = rig.dir.join("wt-fake-claude");
    std::fs::write(
        &wt_cli,
        format!("#!/bin/sh\npwd > '{}'\n{}\n", call_log.display(), SUCCEED),
    )?;
    std::fs::set_permissions(&wt_cli, std::fs::Permissions::from_mode(0o755))?;

    let mut config = rig.config();
    config
        .projects
        .get_mut("penny")
        .unwrap()
        .allow_agent_worktree_edit = true;
    config.agents[0].permission_profile = PermissionProfile::WorktreeEdit;
    config.agents[0].binary = Some(wt_cli);
    rig.post(&scope, "zane", AgentRole::Admin, "@opus-mac fix it")
        .await?;

    let live = Rig::start(rig.runner(config)?);
    // While the previous writer still holds the OS lock, the new dispatcher must neither claim
    // the route nor invoke the CLI or create the worktree.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(
        rig.runs().await?.is_empty(),
        "must not claim route while worktree lock is held"
    );
    assert!(
        !call_log.exists(),
        "must not spawn CLI while worktree lock is held"
    );
    assert!(
        !wt_loc.path.exists(),
        "must not create worktree while lock is held"
    );

    // Once the previous writer releases the lock, the waiting turn proceeds promptly in the
    // isolated worktree.
    drop(holder);
    let runs = rig.ended(1).await?;
    live.stop().await?;
    assert_eq!(runs[0].state, DispatchRunState::Succeeded);
    let recorded_cwd = std::fs::canonicalize(std::fs::read_to_string(&call_log)?.trim())?;
    let expected_cwd = std::fs::canonicalize(&wt_loc.path)?;
    assert_eq!(recorded_cwd, expected_cwd);
    Ok(())
}

#[tokio::test]
async fn a_cross_channel_post_from_a_sibling_run_does_not_block_restart_recovery() -> Result<()> {
    let rig = Rig::new(&[HANG, HANG, SUCCEED]).await?;
    let mut config = rig.config();
    config.agents[0].max_concurrent = 2;

    // Stagger the two triggers so `fake-claude` writes `args-1` before the second CLI starts.
    rig.post("item:task-a", "zane", AgentRole::Admin, "@opus-mac start A")
        .await?;
    let live = Rig::start(rig.runner(config.clone())?);
    rig.called(1).await?;
    rig.post("item:task-b", "zane", AgentRole::Admin, "@opus-mac start B")
        .await?;
    rig.called(2).await?;

    let runs = rig.runs().await?;
    let run_a = runs
        .iter()
        .find(|r| r.scope_key == "item:task-a")
        .expect("run A")
        .clone();
    let run_b = runs
        .iter()
        .find(|r| r.scope_key == "item:task-b")
        .expect("run B")
        .clone();

    // Sibling run B posts a coordination note INTO run A's own channel (`item:task-a`).
    rig.server
        .store
        .post_session_message(
            PostMessage {
                project_slug: "penny".to_string(),
                channel: "item:task-a".to_string(),
                author_id: AGENT.to_string(),
                author_display: None,
                author_role: Some(AgentRole::Agent),
                body: "Heads up from task B".to_string(),
                mentions: vec![],
                source: MessageSource::Mcp,
                external_ref: None,
            },
            &run_b.id,
        )
        .await?;
    live.stop().await?;

    let live = Rig::start_from(rig.runner(config)?, None);
    rig.called(3).await?;
    let ended = rig.ended(2).await?;
    live.stop().await?;

    let final_a = ended.iter().find(|r| r.id == run_a.id).expect("final A");
    let final_b = ended.iter().find(|r| r.id == run_b.id).expect("final B");
    assert_eq!(
        final_a.state,
        DispatchRunState::Succeeded,
        "sibling cross-channel post must not block restart recovery for run A"
    );
    assert_eq!(
        final_b.state,
        DispatchRunState::Retired,
        "run B posted on a read-only turn and should not double-reply"
    );
    Ok(())
}

fn init_git_repo(dir: &std::path::Path) -> Result<()> {
    use std::process::Command;

    let run_git = |args: &[&str]| -> Result<()> {
        let ok = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()?
            .success();
        anyhow::ensure!(ok, "git {args:?} failed");
        Ok(())
    };
    run_git(&["init", "-b", "main"])?;
    run_git(&["config", "user.email", "test@example.com"])?;
    run_git(&["config", "user.name", "Test"])?;
    std::fs::write(dir.join("README.md"), "# test\n")?;
    run_git(&["add", "."])?;
    run_git(&["commit", "-q", "-m", "init"])?;
    Ok(())
}

#[tokio::test]
async fn a_claimed_in_progress_worktree_task_requeues_after_restart_despite_interim_post()
-> Result<()> {
    let rig = Rig::new(&[HANG, SUCCEED]).await?;
    init_git_repo(&rig.dir)?;

    let task = rig
        .server
        .store
        .create_item(CreateItem {
            project_slug: "penny".to_string(),
            external_id: None,
            title: "Finish implementation".to_string(),
            kind: ItemKind::Task,
            status: Some(ItemStatus::Ready),
            priority: Priority::P1,
            description: String::new(),
            author_id: "zane".to_string(),
            author_model: None,
            pr_number: None,
            pr_url: None,
            branch: None,
            head_sha: None,
            checks_status: None,
            is_draft: false,
            is_fork: false,
            parent_id: None,
            blocked_by: vec![],
            acceptance_criteria: vec![],
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await?;
    rig.server
        .store
        .claim_item(ClaimItem {
            item_id: task.id.clone(),
            agent_id: AGENT.to_string(),
            lease_secs: Some(3600),
            note: None,
            force: false,
            claim_scope: None,
            claim_session: None,
            actor: None,
            stale_claim_session: None,
        })
        .await?;

    // Ephemeral worktrees run in a subdirectory, so wrap `fake-claude` to run from `rig.dir`.
    let wt_cli = rig.dir.join("wt-fake-claude");
    std::fs::write(
        &wt_cli,
        format!(
            "#!/bin/sh\ncd '{}'\nexec '{}' \"$@\"\n",
            rig.dir.display(),
            rig.dir.join("fake-claude").display()
        ),
    )?;
    std::fs::set_permissions(&wt_cli, std::fs::Permissions::from_mode(0o755))?;

    let mut config = rig.config();
    config
        .projects
        .get_mut("penny")
        .unwrap()
        .allow_agent_worktree_edit = true;
    config.agents[0].permission_profile = PermissionProfile::WorktreeEdit;
    config.agents[0].binary = Some(wt_cli);

    let scope = format!("item:{}", task.id);
    rig.post(&scope, "zane", AgentRole::Admin, "@opus-mac implement it")
        .await?;
    let live = Rig::start(rig.runner(config.clone())?);
    rig.called(1).await?;

    let run = rig.runs().await?.remove(0);
    rig.server
        .store
        .post_session_message(
            PostMessage {
                project_slug: "penny".to_string(),
                channel: scope.clone(),
                author_id: AGENT.to_string(),
                author_display: None,
                author_role: Some(AgentRole::Agent),
                body: "Picked up task, reading the codebase first.".to_string(),
                mentions: vec![],
                source: MessageSource::Mcp,
                external_ref: None,
            },
            &run.id,
        )
        .await?;
    live.stop().await?;
    assert_eq!(rig.runs().await?[0].state, DispatchRunState::Retired);

    // Next dispatcher restarts and automatically requeues the unfinished claimed task.
    let live = Rig::start_from(rig.runner(config)?, None);
    rig.called(2).await?;
    let ended = rig.ended(1).await?;
    live.stop().await?;
    assert_eq!(ended[0].id, run.id);
    assert_eq!(ended[0].state, DispatchRunState::Succeeded);
    assert!(rig.prompt(2).contains("was cut off by a restart"));
    Ok(())
}
