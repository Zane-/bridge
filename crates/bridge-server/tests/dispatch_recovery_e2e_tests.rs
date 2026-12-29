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
    AgentRole, CreateThread, DispatchRouteFilter, DispatchRun, DispatchRunState, Message,
    MessageSource, PermissionProfile, PostMessage, SessionRoute, SessionState,
};
use bridge_dispatch::{
    AgentDispatchConfig, DispatchConfig, DispatchStats, DispatcherRunner, DriverRuntime,
    ProjectDispatchConfig, RunOptions,
};
use bridge_server::AuthConfig;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::common::TestServer;

const AGENT: &str = "opus-mac";

/// What the fake CLI does on one call, as shell.
const SUCCEED: &str = r#"echo '{"type":"result","subtype":"success","is_error":false,"result":"done","session_id":"'"$sid"'"}'"#;
const CRASH: &str = "echo 'API Error: 529 overloaded' >&2; exit 1";
const NOT_SIGNED_IN: &str = "echo 'Not logged in. Please run /login' >&2; exit 1";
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
        .with_retry_delays(&[Duration::from_millis(50), Duration::from_millis(100)]))
    }

    /// Runs a dispatcher that picks up every message from the first.
    fn start(runner: DispatcherRunner) -> Live {
        let (stop, stop_rx) = watch::channel(false);
        let options = RunOptions {
            since_seq: Some(0),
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

/// A TCP link to the hub that can be cut.
struct Link {
    url: String,
    cut: watch::Sender<bool>,
}

impl Link {
    async fn open(hub: std::net::SocketAddr) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let (cut, cut_rx) = watch::channel(false);
        tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                let mut cut = cut_rx.clone();
                if *cut.borrow() {
                    continue;
                }
                tokio::spawn(async move {
                    let mut upstream = TcpStream::connect(hub).await?;
                    tokio::select! {
                        res = tokio::io::copy_bidirectional(&mut client, &mut upstream) => {
                            res.map(|_| ())
                        }
                        _ = cut.wait_for(|cut| *cut) => Ok(()),
                    }
                });
            }
        });
        Ok(Self { url, cut })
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
    assert_eq!(
        states,
        [DispatchRunState::Failed, DispatchRunState::Succeeded]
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
