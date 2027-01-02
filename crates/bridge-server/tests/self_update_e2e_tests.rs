//! End-to-end tests for `/api/update`, with every command faked.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use async_trait::async_trait;
use bridge_core::{AgentRole, DISPATCHED_SESSION_HEADER};
use bridge_server::AuthConfig;
use bridge_server::self_update::{Cmd, LineSink, Restart, Runner, UpdateConfig, Updater};
use reqwest::StatusCode;
use serde_json::{Value, json};

use crate::common::TestServer;

const SHA: &str = "e413050aa1b2c3d4e5f60718293a4b5c6d7e8f90";

/// Answers git as a clean checkout on `main`, and records every command.
struct FakeRunner {
    calls: Mutex<Vec<String>>,
    /// Output of `git status`: non-empty means local changes.
    changes: &'static str,
    /// The binary `cargo build` "produces".
    built: PathBuf,
    /// Held by a test to keep an update inside `cargo build`.
    build: tokio::sync::Mutex<()>,
}

#[async_trait]
impl Runner for FakeRunner {
    async fn run(&self, cmd: Cmd, _sink: LineSink) -> Result<String, String> {
        let line = format!("{} {}", cmd.program, cmd.args.join(" "));
        self.calls.lock().expect("calls").push(line.clone());
        if line.starts_with("cargo build") {
            let _building = self.build.lock().await;
            std::fs::create_dir_all(self.built.parent().expect("target dir"))
                .map_err(|e| e.to_string())?;
            std::fs::write(&self.built, "new build").map_err(|e| e.to_string())?;
        }
        Ok(match line.as_str() {
            "git rev-parse --abbrev-ref HEAD" => "main\n".to_string(),
            "git rev-parse HEAD" => format!("{SHA}\n"),
            "git status --porcelain --untracked-files=no" => self.changes.to_string(),
            _ if line.starts_with("git log ") => "e413050\tfeat: something new\n".to_string(),
            _ => String::new(),
        })
    }
}

struct Hub {
    srv: TestServer,
    runner: Arc<FakeRunner>,
    dir: PathBuf,
    owner: String,
    agent: String,
}

impl Drop for Hub {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn hub(changes: &'static str) -> Result<Hub> {
    let dir = std::env::temp_dir().join(format!("bridge-update-e2e-{}", uuid::Uuid::new_v4()));
    let source = dir.join("source");
    std::fs::create_dir_all(&source)?;
    let binary = dir.join("bridge");
    std::fs::write(&binary, "old build")?;
    let runner = Arc::new(FakeRunner {
        calls: Mutex::new(Vec::new()),
        changes,
        built: source.join("target/release/bridge"),
        build: tokio::sync::Mutex::new(()),
    });
    let config = UpdateConfig {
        source: Some(source),
        binary: Some(binary),
        running_sha: Some("0000000".to_string()),
        restart: Restart::Manual,
        team_id: None,
        state_dir: dir.join("update"),
    };
    let updater = Arc::new(Updater::new(config, runner.clone()));
    let srv = TestServer::spawn_with(AuthConfig::default(), Vec::new(), |state| {
        state.with_updater(updater)
    })
    .await?;
    let (_, owner) = srv.mint_token("zane", AgentRole::Admin).await?;
    let (_, agent) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    Ok(Hub {
        srv,
        runner,
        dir,
        owner,
        agent,
    })
}

impl Hub {
    async fn status(&self, token: &str) -> Result<(StatusCode, Value)> {
        let resp = self
            .srv
            .client
            .get(format!("{}/api/update", self.srv.base_url))
            .bearer_auth(token)
            .send()
            .await?;
        Ok((resp.status(), resp.json().await.unwrap_or_default()))
    }

    async fn start(&self, token: &str, body: Value) -> Result<(StatusCode, Value)> {
        let resp = self.srv.post_json("/api/update", Some(token), body).await?;
        Ok((resp.status(), resp.json().await.unwrap_or_default()))
    }

    async fn finished_job(&self) -> Result<Value> {
        for _ in 0..200 {
            let (_, status) = self.status(&self.owner).await?;
            if status["job"]["state"] != "running" {
                return Ok(status["job"].clone());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        anyhow::bail!("the update did not finish")
    }

    fn ran(&self, prefix: &str) -> bool {
        self.times(prefix) > 0
    }

    fn times(&self, prefix: &str) -> usize {
        let calls = self.runner.calls.lock().expect("calls");
        calls.iter().filter(|call| call.starts_with(prefix)).count()
    }
}

#[tokio::test]
async fn only_the_owner_signed_in_as_a_person_can_update() -> Result<()> {
    let hub = hub("").await?;
    let body = json!({ "server": true });

    let (status, _) = hub.status(&hub.agent).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = hub.start(&hub.agent, body.clone()).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // A dispatched session holding the owner's token is still not a person.
    let resp = hub
        .srv
        .client
        .post(format!("{}/api/update", hub.srv.base_url))
        .bearer_auth(&hub.owner)
        .header(DISPATCHED_SESSION_HEADER, "1")
        .json(&body)
        .send()
        .await?;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // Nor may it look: that runs git and asks Xcode about the devices.
    let resp = hub
        .srv
        .client
        .get(format!("{}/api/update?check=true", hub.srv.base_url))
        .bearer_auth(&hub.owner)
        .header(DISPATCHED_SESSION_HEADER, "1")
        .send()
        .await?;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert!(!hub.ran("git "));
    Ok(())
}

#[tokio::test]
async fn a_second_update_is_refused_without_touching_the_checkout() -> Result<()> {
    let hub = hub("").await?;
    let building = hub.runner.build.lock().await;
    let body = json!({ "server": true });
    let (first, second) = tokio::join!(
        hub.start(&hub.owner, body.clone()),
        hub.start(&hub.owner, body.clone())
    );
    let mut statuses = [first?.0, second?.0];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::ACCEPTED, StatusCode::CONFLICT]);

    for _ in 0..200 {
        if hub.ran("cargo build") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let git = hub.times("git ");
    let (status, refused) = hub.start(&hub.owner, body).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    let (_, seen) = hub.status(&hub.owner).await?;
    assert_eq!(seen["job"]["state"], "running");
    assert_eq!(
        hub.times("git "),
        git,
        "the running update has the checkout"
    );

    drop(building);
    assert_eq!(hub.finished_job().await?["state"], "succeeded");
    Ok(())
}

#[tokio::test]
async fn an_update_pulls_builds_and_replaces_the_hub_binary() -> Result<()> {
    let hub = hub("").await?;
    let (status, seen) = hub.status(&hub.owner).await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(seen["supported"], true);
    assert_eq!(seen["incoming"][0]["subject"], "feat: something new");
    assert_eq!(seen["blocker"], Value::Null);

    let (status, _) = hub.start(&hub.owner, json!({ "server": true })).await?;
    assert_eq!(status, StatusCode::ACCEPTED);
    let job = hub.finished_job().await?;
    assert_eq!(job["state"], "succeeded", "{job}");
    assert_eq!(job["target_sha"], SHA);
    assert!(hub.ran("git merge --ff-only --quiet origin/main"));
    assert!(hub.ran("python3 scripts/web_bundle.py"));
    assert!(!hub.ran("xcodebuild"), "no device was chosen");
    let installed = std::fs::read_to_string(hub.dir.join("bridge")).context("binary")?;
    assert_eq!(installed, "new build");
    Ok(())
}

#[tokio::test]
async fn a_changed_checkout_and_an_unknown_device_are_refused() -> Result<()> {
    let dirty = hub(" M crates/lib.rs\n").await?;
    let (status, body) = dirty.start(&dirty.owner, json!({ "server": true })).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(!dirty.ran("git merge"));

    let clean = hub("").await?;
    let (status, _) = clean
        .start(&clean.owner, json!({ "server": false }))
        .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = clean
        .start(
            &clean.owner,
            json!({ "server": true, "devices": ["not-paired"] }),
        )
        .await?;
    // Off a Mac there are no devices to choose from at all.
    assert!(status.is_client_error(), "{status}");
    assert!(!clean.ran("git merge"));
    Ok(())
}
