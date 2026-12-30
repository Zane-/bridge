//! End-to-end tests for what a message says about the agents it has not started, driving the
//! dispatcher with a mock CLI against an in-process hub.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, bail};
use bridge_core::{
    AgentRole, HubEvent, Message, MessageSource, PermissionProfile, PostMessage, ReadMessagesFilter,
};
use bridge_dispatch::{
    AgentDispatchConfig, AgentDriver, DispatchConfig, DispatcherRunner, DriverRuntime, MockDriver,
    ProjectDispatchConfig, RunOptions,
};
use bridge_server::AuthConfig;
use reqwest::StatusCode;
use serde_json::json;
use tokio::sync::watch;

use crate::common::TestServer;

const AGENT: &str = "opus-mac";
const OTHER: &str = "neon-mac";

struct Rig {
    server: TestServer,
    admin: String,
    tokens: BTreeMap<String, String>,
    driver: Arc<MockDriver>,
    config: DispatchConfig,
}

impl Rig {
    /// A hub whose `penny` project has two agents, each of which may do anything.
    async fn new() -> Result<Self> {
        let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
        server.store.set_dispatch_cursor(0).await?;
        let (_, admin) = server.mint_token("zane", AgentRole::Admin).await?;
        server.seed_penny_project(&admin).await?;
        let mut tokens = BTreeMap::new();
        for agent in [AGENT, OTHER] {
            let (_, token) = server.mint_token(agent, AgentRole::Agent).await?;
            tokens.insert(agent.to_string(), token);
        }
        let agent = |id: &str| AgentDispatchConfig {
            agent_id: id.to_string(),
            display_name: None,
            runtime: DriverRuntime::Mock,
            enabled: true,
            binary: None,
            token_file: None,
            allowed_projects: vec!["penny".to_string()],
            permission_profile: PermissionProfile::ReadReviewReply,
            model: None,
            max_concurrent: 1,
            turn_timeout_secs: 60,
            daily_turn_cap: 0,
            rotate_after_turns: 25,
            rotate_after_idle_secs: 0,
            max_agent_bounces: 1,
            allowed_tools: vec![],
            extra_args: vec![],
        };
        let config = DispatchConfig {
            enabled: true,
            hub_url: server.base_url.clone(),
            worker_id: None,
            token_file: None,
            poll_interval_secs: 3,
            waiter_grace_secs: 20,
            projects: BTreeMap::from([(
                "penny".to_string(),
                ProjectDispatchConfig {
                    enabled: true,
                    cwd: PathBuf::from("/tmp"),
                    allow_agent_worktree_edit: false,
                    allow_approval_gated_merge: false,
                    lead_agent: None,
                    ..ProjectDispatchConfig::default()
                },
            )]),
            agents: vec![agent(AGENT), agent(OTHER)],
        };
        Ok(Self {
            server,
            admin,
            tokens,
            driver: Arc::new(MockDriver::new(true)),
            config,
        })
    }

    /// Runs a dispatcher until the sender is dropped with the test.
    fn start(&self) -> Result<watch::Sender<bool>> {
        let driver = Arc::clone(&self.driver) as Arc<dyn AgentDriver>;
        let drivers = [AGENT, OTHER].map(|id| (id.to_string(), Arc::clone(&driver)));
        let runner = DispatcherRunner::with_tokens_and_drivers(
            self.config.clone(),
            &self.admin,
            &self.tokens,
            &BTreeMap::from(drivers),
            false,
        )?
        .with_capped_retry(Duration::from_millis(50));
        let (stop, stop_rx) = watch::channel(false);
        tokio::spawn(async move {
            runner
                .run_until_shutdown(RunOptions::default(), stop_rx)
                .await
        });
        Ok(stop)
    }

    async fn post_as(
        &self,
        (author, role, source): (&str, AgentRole, MessageSource),
        channel: &str,
        body: &str,
    ) -> Result<i64> {
        let posted = self
            .server
            .store
            .post_message(PostMessage {
                project_slug: "penny".to_string(),
                channel: channel.to_string(),
                author_id: author.to_string(),
                author_display: None,
                author_role: Some(role),
                body: body.to_string(),
                mentions: vec![],
                source,
                external_ref: None,
            })
            .await?;
        Ok(posted.seq)
    }

    async fn ask(&self, channel: &str, body: &str) -> Result<i64> {
        let zane = ("zane", AgentRole::Admin, MessageSource::Web);
        self.post_as(zane, channel, body).await
    }

    async fn message(&self, seq: i64) -> Result<Message> {
        let mut found = self
            .server
            .store
            .read_messages(ReadMessagesFilter {
                since: Some(seq - 1),
                limit: Some(1),
                ..Default::default()
            })
            .await?;
        Ok(found.remove(0))
    }

    /// Waits until message `seq` gives exactly these agents and reasons.
    async fn says(&self, seq: i64, expected: &[(&str, &str)]) -> Result<()> {
        let mut last = Vec::new();
        for _ in 0..300 {
            let message = self.message(seq).await?;
            last = message
                .not_started
                .into_iter()
                .map(|n| (n.agent_id, n.reason))
                .collect();
            if last
                .iter()
                .map(|(a, r)| (a.as_str(), r.as_str()))
                .eq(expected.iter().copied())
            {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        bail!("message {seq}: expected {expected:?}, got {last:?}")
    }

    async fn called(&self, count: usize) -> Result<()> {
        for _ in 0..300 {
            if self.driver.recorded_calls().len() >= count {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        bail!(
            "expected {count} turns, got {}",
            self.driver.recorded_calls().len()
        )
    }
}

#[tokio::test]
async fn a_busy_agents_next_messages_say_what_they_wait_for_until_they_start() -> Result<()> {
    let rig = Rig::new().await?;
    rig.driver.set_delay(Some(Duration::from_secs(2)));
    let mut events = rig.server.store.subscribe();
    let _stop = rig.start()?;
    let first = rig.ask("general", "@opus-mac one").await?;
    rig.called(1).await?;

    let same_place = rig.ask("general", "@opus-mac two").await?;
    let elsewhere = rig.ask("ideas", "@opus-mac three").await?;
    rig.says(same_place, &[(AGENT, "scope_busy")]).await?;
    rig.says(elsewhere, &[(AGENT, "at_capacity")]).await?;
    rig.says(first, &[]).await?;
    assert!(rig.message(elsewhere).await?.not_started[0].waiting);

    rig.driver.set_delay(None);
    rig.called(3).await?;
    rig.says(same_place, &[]).await?;
    rig.says(elsewhere, &[]).await?;

    // Open apps hear of it. In between, it may have waited for the turn elsewhere.
    let mut heard = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let HubEvent::MessageUpdated(message) = event
            && message.seq == same_place
        {
            heard.push(message.not_started.len());
        }
    }
    assert_eq!((heard.first(), heard.last()), (Some(&1), Some(&0)));
    Ok(())
}

#[tokio::test]
async fn a_message_over_the_daily_cap_says_so_and_later_ones_wait_behind_it() -> Result<()> {
    let mut rig = Rig::new().await?;
    rig.config.agents[0].daily_turn_cap = 1;
    let _stop = rig.start()?;
    rig.ask("general", "@opus-mac one").await?;
    rig.called(1).await?;
    let held = rig.ask("general", "@opus-mac two").await?;
    rig.says(held, &[(AGENT, "daily_cap")]).await?;
    let joined = rig.ask("general", "@opus-mac three").await?;
    rig.says(joined, &[(AGENT, "scope_busy")]).await?;

    rig.server
        .patch_status(
            "/api/dispatch/agents/opus-mac",
            Some(&rig.admin),
            json!({ "daily_turn_cap": 5 }),
        )
        .await?;
    rig.called(3).await?;
    rig.says(held, &[]).await?;
    rig.says(joined, &[]).await?;
    Ok(())
}

#[tokio::test]
async fn messages_sent_during_a_pause_say_so_until_it_is_lifted() -> Result<()> {
    let rig = Rig::new().await?;
    rig.server.store.set_dispatch_paused(true, "zane").await?;
    let _stop = rig.start()?;
    // The dispatcher only hears of what is posted once it is connected.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let all = rig.ask("general", "@all hello").await?;
    rig.says(all, &[(OTHER, "paused"), (AGENT, "paused")])
        .await?;
    assert_eq!(rig.driver.recorded_calls().len(), 0);

    rig.server.store.set_dispatch_paused(false, "zane").await?;
    rig.called(2).await?;
    rig.says(all, &[]).await?;
    Ok(())
}

#[tokio::test]
async fn an_agent_switched_off_during_a_pause_no_longer_waits_on_an_at_all() -> Result<()> {
    let rig = Rig::new().await?;
    rig.server.store.set_dispatch_paused(true, "zane").await?;
    let _stop = rig.start()?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let all = rig.ask("general", "@all hello").await?;
    rig.says(all, &[(OTHER, "paused"), (AGENT, "paused")])
        .await?;
    rig.server
        .patch_status(
            "/api/dispatch/agents/opus-mac",
            Some(&rig.admin),
            json!({ "enabled": false }),
        )
        .await?;
    rig.server.store.set_dispatch_paused(false, "zane").await?;
    rig.says(all, &[]).await?;
    rig.called(1).await?;
    assert_eq!(rig.driver.recorded_calls().len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_capped_message_keeps_its_reason_while_another_turn_runs() -> Result<()> {
    let mut rig = Rig::new().await?;
    rig.config.agents[0].daily_turn_cap = 1;
    rig.config.agents[0].max_concurrent = 2;
    rig.driver.set_delay(Some(Duration::from_secs(2)));
    let _stop = rig.start()?;
    rig.ask("general", "@opus-mac one").await?;
    rig.called(1).await?;
    let held = rig.ask("ideas", "@opus-mac two").await?;
    rig.says(held, &[(AGENT, "daily_cap")]).await?;
    // Now the running turn takes the only slot.
    rig.server
        .patch_status(
            "/api/dispatch/agents/opus-mac",
            Some(&rig.admin),
            json!({ "max_concurrent": 1 }),
        )
        .await?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    rig.says(held, &[(AGENT, "daily_cap")]).await?;
    assert_eq!(
        rig.server
            .store
            .list_dispatch_runs(None, None, 5)
            .await?
            .len(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn acknowledging_a_message_sent_on_updates_the_original_in_open_apps() -> Result<()> {
    let rig = Rig::new().await?;
    let _stop = rig.start()?;
    let _listener = rig.server.store.register_waiter(AGENT, Some("penny"), None);
    // The dispatcher has to see the original before it names the agent, or it takes both.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let original = rig.ask("general", "no agent named").await?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let sent = rig
        .server
        .post_expect_json(
            &format!("/api/messages/{original}/send-to"),
            Some(&rig.admin),
            json!({ "targets": [AGENT] }),
            StatusCode::OK,
        )
        .await?;
    rig.says(original, &[(AGENT, "listening")]).await?;
    let mut events = rig.server.store.subscribe();
    let copy = sent["wakeup_seq"].as_i64().unwrap();
    rig.server.store.ack_messages(AGENT, &[copy]).await?;
    let mut cleared = false;
    while let Ok(event) = events.try_recv() {
        cleared |= matches!(event, HubEvent::MessageUpdated(m)
            if m.seq == original && m.not_started.is_empty());
    }
    assert!(cleared);
    Ok(())
}

#[tokio::test]
async fn a_message_that_cannot_start_an_agent_says_why_if_it_names_it() -> Result<()> {
    let mut rig = Rig::new().await?;
    rig.config.agents[1].enabled = false;
    let mut unlisted = rig.config.agents[0].clone();
    unlisted.agent_id = "sonnet-mac".to_string();
    unlisted.allowed_projects = vec!["elsewhere".to_string()];
    rig.config.agents.push(unlisted);
    let (_, token) = rig
        .server
        .mint_token("sonnet-mac", AgentRole::Agent)
        .await?;
    rig.tokens.insert("sonnet-mac".to_string(), token);
    let _stop = rig.start()?;

    let off = rig.ask("general", "@neon-mac hi").await?;
    rig.says(off, &[(OTHER, "agent_off")]).await?;
    assert!(!rig.message(off).await?.not_started[0].waiting);
    let not_allowed = rig.ask("general", "@sonnet-mac hi").await?;
    rig.says(not_allowed, &[("sonnet-mac", "not_allowed")])
        .await?;
    let discord = ("someone", AgentRole::Agent, MessageSource::Discord);
    let outside = rig.post_as(discord, "general", "@opus-mac hi").await?;
    rig.says(outside, &[(AGENT, "untrusted_source")]).await?;

    // Nobody expects `@all` to reach the ones that are off.
    let all = rig.ask("general", "@all hi").await?;
    rig.called(1).await?;
    rig.says(all, &[]).await?;
    Ok(())
}

#[tokio::test]
async fn a_project_without_auto_routing_says_so() -> Result<()> {
    let mut rig = Rig::new().await?;
    rig.config.projects.get_mut("penny").unwrap().enabled = false;
    let _stop = rig.start()?;
    let asked = rig.ask("general", "@opus-mac hi").await?;
    rig.says(asked, &[(AGENT, "project_off")]).await
}

#[tokio::test]
async fn a_stopped_conversation_and_an_open_session_are_named() -> Result<()> {
    let rig = Rig::new().await?;
    let _stop = rig.start()?;
    let neon = (OTHER, AgentRole::Agent, MessageSource::Mcp);
    rig.post_as(neon, "general", "@opus-mac your turn").await?;
    rig.called(1).await?;
    let bounced = rig.post_as(neon, "general", "@opus-mac again").await?;
    rig.says(bounced, &[(AGENT, "bounce_cap")]).await?;

    let _listener = rig
        .server
        .store
        .register_waiter(AGENT, Some("penny"), Some("ideas"));
    let heard = rig.ask("ideas", "@opus-mac hi").await?;
    rig.says(heard, &[(AGENT, "listening")]).await?;
    // Once the session acknowledges it, there is nothing to explain.
    rig.server.store.ack_messages(AGENT, &[heard]).await?;
    rig.says(heard, &[]).await?;
    assert_eq!(rig.driver.recorded_calls().len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_message_sent_on_and_a_new_thread_show_it_where_people_look() -> Result<()> {
    let mut rig = Rig::new().await?;
    rig.config.agents[0].enabled = false;
    let _stop = rig.start()?;
    let original = rig.ask("general", "no agent named").await?;
    rig.server
        .post_expect_json(
            &format!("/api/messages/{original}/send-to"),
            Some(&rig.admin),
            json!({ "targets": [AGENT] }),
            StatusCode::OK,
        )
        .await?;
    rig.says(original, &[(AGENT, "agent_off")]).await?;

    let thread = rig
        .server
        .post_expect_json(
            "/api/threads",
            Some(&rig.admin),
            json!({ "project_slug": "penny", "title": "Plan", "body": "@opus-mac please plan" }),
            StatusCode::CREATED,
        )
        .await?;
    let reference = format!("thread_op:{}", thread["id"].as_str().unwrap());
    let opening = rig
        .server
        .store
        .message_by_external_ref(&reference)
        .await?
        .expect("opening post");
    rig.says(opening.seq, &[(AGENT, "agent_off")]).await
}

#[tokio::test]
async fn the_hub_takes_a_reason_only_from_the_agent_and_never_after_the_turn_started() -> Result<()>
{
    let rig = Rig::new().await?;
    let seq = rig.ask("general", "@opus-mac hi").await?;
    let report = |agent: &str, project: &str, reason: &str| json!({ "agent_id": agent, "project_slug": project, "seqs": [seq], "reason": reason });
    let send = async |token: &str, body: serde_json::Value| {
        let sent = rig
            .server
            .post_status("/api/dispatch/not-started", Some(token), body);
        sent.await
    };
    let (opus, neon) = (&rig.tokens[AGENT], &rig.tokens[OTHER]);
    let forged = send(neon, report(AGENT, "penny", "paused")).await?;
    assert_eq!(forged, StatusCode::FORBIDDEN);
    // A message in another project is left alone, and says nothing about it.
    let astray = send(opus, report(AGENT, "secret", "paused")).await?;
    assert_eq!(astray, StatusCode::NO_CONTENT);
    let unknown = send(opus, report(AGENT, "penny", "nonsense")).await?;
    assert_eq!(unknown, StatusCode::UNPROCESSABLE_ENTITY);
    rig.says(seq, &[]).await?;

    let held = send(opus, report(AGENT, "penny", "daily_cap")).await?;
    assert_eq!(held, StatusCode::NO_CONTENT);
    rig.says(seq, &[(AGENT, "daily_cap")]).await?;
    let newer = rig.ask("general", "@opus-mac hi again").await?;
    let claim = json!({
        "agent_id": AGENT, "project_slug": "penny", "scope_key": "channel:general",
        "reply_channel": "general", "runtime": "mock", "trigger_seq": newer,
        "coalesced_seqs": [seq], "trigger_source": "web", "trigger_author_id": "zane",
        "worker_id": "w"
    });
    rig.server
        .post_expect_json("/api/dispatch/claim", Some(opus), claim, StatusCode::OK)
        .await?;
    rig.says(seq, &[]).await?;
    // A report that arrives late does not bring it back.
    send(opus, report(AGENT, "penny", "scope_busy")).await?;
    rig.says(seq, &[]).await
}
