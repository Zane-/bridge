//! The task file sync end to end: a real repository, export command, store and routes.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use bridge_core::{AgentRole, ItemFilter, ItemStatus, WorkItem};
use bridge_server::AuthConfig;
use bridge_server::task_sync::poll_task_syncs;
use reqwest::StatusCode;
use serde_json::{Value, json};

use crate::common::TestServer;

const SETTINGS: &str = "/api/dispatch/projects/penny";
const SYNC: &str = "/api/projects/penny/task-sync";

/// Prints the export of `items.json` as read at the checked-out commit. `claimed-sha`, when
/// committed, is printed in its place.
const EXPORT_SCRIPT: &str = r#"
[ -f broken ] && { echo "cannot read the task files" >&2; exit 1; }
sha=$(git rev-parse HEAD)
[ -f claimed-sha ] && sha=$(cat claimed-sha)
printf '{"format":"bridge-tasks/1","commit":"%s","milestones":[],"items":' "$sha"
cat items.json
printf '}'
"#;

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .output()?;
    ensure!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// A temp repository, removed on drop.
struct Repo(PathBuf);

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Repo {
    fn new() -> Result<Self> {
        // The clock alone isn't unique between tests running side by side.
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "bridge-task-sync-e2e-{}-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir)?;
        let repo = Self(dir.canonicalize()?);
        git(&repo.0, &["init", "--quiet", "--initial-branch=main"])?;
        std::fs::write(repo.0.join("export.sh"), EXPORT_SCRIPT)?;
        Ok(repo)
    }

    /// Writes `files`, commits everything and returns the new tip.
    fn commit(&self, files: &[(&str, &str)]) -> Result<String> {
        for (name, content) in files {
            std::fs::write(self.0.join(name), content)?;
        }
        git(&self.0, &["add", "--all"])?;
        git(
            &self.0,
            &["commit", "--quiet", "--allow-empty", "-m", "tasks"],
        )?;
        git(&self.0, &["rev-parse", "HEAD"])
    }
}

fn tasks(entries: &[(&str, &str)]) -> String {
    Value::Array(
        entries
            .iter()
            .map(|(id, status)| {
                json!({
                    "external_id": id, "title": format!("{id} — A task"), "kind": "task",
                    "status": status, "priority": "P1", "milestone": null, "blocked_by": [],
                    "create": true
                })
            })
            .collect(),
    )
    .to_string()
}

struct Hub {
    server: TestServer,
    admin: String,
    repo: Repo,
}

impl Hub {
    /// A hub whose `penny` project is checked out at a temp repository, with no sync command.
    async fn new() -> Result<Self> {
        let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
        let (_, admin) = server.mint_token("zane", AgentRole::Admin).await?;
        let repo = Repo::new()?;
        server.seed_penny_project(&admin).await?;
        let resp = server
            .post_json(
                "/api/projects",
                Some(&admin),
                json!({ "slug": "penny", "name": "Penny", "codepaths": [repo.0.to_string_lossy()] }),
            )
            .await?;
        ensure!(resp.status() == StatusCode::OK, "project upsert failed");
        Ok(Self {
            server,
            admin,
            repo,
        })
    }

    async fn configure(&self) -> Result<()> {
        let status = self
            .server
            .patch_status(
                SETTINGS,
                Some(&self.admin),
                json!({ "task_sync": { "command": ["sh", "export.sh"], "timeout_secs": 60 } }),
            )
            .await?;
        ensure!(status == StatusCode::OK, "settings -> {status}");
        Ok(())
    }

    async fn status(&self) -> Result<Value> {
        self.server.get_json(SYNC, Some(&self.admin)).await
    }

    /// "Sync now", then waits for it to finish.
    async fn sync_now(&self) -> Result<Value> {
        self.server
            .post_expect_json(SYNC, Some(&self.admin), json!({}), StatusCode::ACCEPTED)
            .await?;
        for _ in 0..600 {
            let status = self.status().await?;
            if status["running"] == false {
                return Ok(status);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        anyhow::bail!("the sync did not finish")
    }

    async fn item(&self, external_id: &str) -> Result<WorkItem> {
        self.server
            .store
            .list_items(ItemFilter::default())
            .await?
            .into_iter()
            .find(|i| i.external_id.as_deref() == Some(external_id))
            .with_context(|| format!("item {external_id}"))
    }
}

#[tokio::test]
async fn only_the_admin_can_set_read_or_start_a_sync() -> Result<()> {
    let hub = Hub::new().await?;
    let (_, agent) = hub.server.mint_token("neon-mac", AgentRole::Agent).await?;
    let command = json!({ "task_sync": { "command": ["sh", "export.sh"] } });

    assert_eq!(
        hub.server
            .patch_status(SETTINGS, Some(&agent), command)
            .await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        hub.server.get_status(SYNC, Some(&agent)).await?,
        StatusCode::FORBIDDEN
    );
    for path in [SYNC.to_string(), format!("{SYNC}/reset")] {
        assert_eq!(
            hub.server
                .post_status(&path, Some(&agent), json!({}))
                .await?,
            StatusCode::FORBIDDEN,
            "{path}"
        );
    }

    // Nothing to run yet, and a command has to be one.
    assert_eq!(hub.status().await?["configured"], false);
    assert_eq!(
        hub.server
            .post_status(SYNC, Some(&hub.admin), json!({}))
            .await?,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        hub.server
            .patch_status(
                SETTINGS,
                Some(&hub.admin),
                json!({ "task_sync": { "command": [] } })
            )
            .await?,
        StatusCode::BAD_REQUEST
    );

    hub.configure().await?;
    assert_eq!(hub.status().await?["configured"], true);
    // The owner's other tokens read the project's settings, but not the command or its env.
    let (_, viewer) = hub.server.mint_token("viewer", AgentRole::ReadOnly).await?;
    for (token, sees_it) in [(&hub.admin, true), (&agent, false), (&viewer, false)] {
        for (path, pointer) in [
            ("/api/dispatch/projects", "/0"),
            ("/api/dispatch/status", "/project_settings/0"),
            ("/api/bootstrap", "/dispatch/project_settings/0"),
        ] {
            let body = hub.server.get_json(path, Some(token)).await?;
            let settings = body.pointer(pointer).context("project settings")?;
            assert_eq!(settings["project_slug"], "penny", "{path}");
            assert_eq!(!settings["task_sync"].is_null(), sees_it, "{path}: {body}");
        }
    }
    assert_eq!(
        hub.server
            .patch_status(SETTINGS, Some(&hub.admin), json!({ "task_sync": null }))
            .await?,
        StatusCode::OK
    );
    assert_eq!(hub.status().await?["configured"], false);
    Ok(())
}

#[tokio::test]
async fn only_the_admin_reads_a_verify_suites_environment() -> Result<()> {
    let hub = Hub::new().await?;
    let (_, agent) = hub.server.mint_token("neon-mac", AgentRole::Agent).await?;
    let (_, viewer) = hub.server.mint_token("viewer", AgentRole::ReadOnly).await?;
    let suite = json!({ "verify_suites": [{
        "name": "rust",
        "command": ["cargo", "test"],
        "env": { "API_KEY": "s3cret" },
    }] });
    assert_eq!(
        hub.server
            .patch_status(SETTINGS, Some(&hub.admin), suite)
            .await?,
        StatusCode::OK
    );

    for (token, sees_it) in [(&hub.admin, true), (&agent, false), (&viewer, false)] {
        for (path, pointer) in [
            ("/api/dispatch/projects", "/0"),
            ("/api/dispatch/status", "/project_settings/0"),
            ("/api/bootstrap", "/dispatch/project_settings/0"),
        ] {
            let body = hub.server.get_json(path, Some(token)).await?;
            let settings = body.pointer(pointer).context("project settings")?;
            // Everyone still sees which checks run, so the app can list them.
            assert_eq!(settings["verify_suites"][0]["name"], "rust", "{path}");
            assert_eq!(body.to_string().contains("s3cret"), sees_it, "{path}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn the_poll_follows_the_default_branch_and_failures_change_nothing() -> Result<()> {
    let hub = Hub::new().await?;
    let first = hub
        .repo
        .commit(&[("items.json", &tasks(&[("P1.1", "ready")]))])?;

    // Without a command the poll does nothing.
    poll_task_syncs(&hub.server.state).await?;
    assert_eq!(hub.status().await?["state"], Value::Null);

    hub.configure().await?;
    poll_task_syncs(&hub.server.state).await?;
    let state = hub.status().await?["state"].clone();
    assert_eq!(state["commit"], first.as_str(), "{state}");
    assert_eq!(state["report"]["created"], 1);
    let item = hub.item("P1.1").await?;
    assert!(item.external_readonly);
    assert_eq!(item.status, ItemStatus::Ready);

    // The branch hasn't moved, so nothing runs again.
    poll_task_syncs(&hub.server.state).await?;
    assert_eq!(hub.status().await?["state"], state);

    let second = hub
        .repo
        .commit(&[("items.json", &tasks(&[("P1.1", "closed")]))])?;
    poll_task_syncs(&hub.server.state).await?;
    assert_eq!(hub.status().await?["state"]["commit"], second.as_str());
    assert_eq!(hub.item("P1.1").await?.status, ItemStatus::Closed);

    // A failing command is recorded, and not rerun by the poll until something changes.
    hub.repo
        .commit(&[("items.json", &tasks(&[("P1.1", "ready")])), ("broken", "")])?;
    poll_task_syncs(&hub.server.state).await?;
    let failed = hub.status().await?["state"].clone();
    assert_eq!(failed["commit"], second.as_str());
    assert!(
        failed["last_error"]
            .as_str()
            .is_some_and(|e| e.contains("cannot read the task files")),
        "{failed}"
    );
    poll_task_syncs(&hub.server.state).await?;
    assert_eq!(hub.status().await?["state"], failed);
    assert_eq!(hub.item("P1.1").await?.status, ItemStatus::Closed);

    // So is an export that says it was read somewhere else.
    std::fs::remove_file(hub.repo.0.join("broken"))?;
    hub.repo.commit(&[("claimed-sha", &first)])?;
    let status = hub.sync_now().await?;
    assert!(
        status["state"]["last_error"]
            .as_str()
            .is_some_and(|e| e.contains("not the")),
        "{status}"
    );
    assert_eq!(hub.item("P1.1").await?.status, ItemStatus::Closed);

    // A good commit clears the error.
    std::fs::remove_file(hub.repo.0.join("claimed-sha"))?;
    let fixed = hub.repo.commit(&[])?;
    let status = hub.sync_now().await?;
    assert_eq!(status["state"]["commit"], fixed.as_str(), "{status}");
    assert_eq!(status["state"]["last_error"], Value::Null);
    assert_eq!(hub.item("P1.1").await?.status, ItemStatus::Ready);
    Ok(())
}

#[tokio::test]
async fn sync_now_and_the_poll_share_what_was_tried() -> Result<()> {
    let hub = Hub::new().await?;
    let tip = hub
        .repo
        .commit(&[("items.json", &tasks(&[("P1.1", "ready")]))])?;
    hub.configure().await?;
    poll_task_syncs(&hub.server.state).await?;

    // The tip can't be found for a moment: the poll clears the error without a new commit.
    git(&hub.repo.0, &["branch", "--move", "main", "away"])?;
    let status = hub.sync_now().await?;
    assert!(status["state"]["last_error"].is_string(), "{status}");
    git(&hub.repo.0, &["branch", "--move", "away", "main"])?;
    poll_task_syncs(&hub.server.state).await?;
    let state = hub.status().await?["state"].clone();
    assert_eq!(state["last_error"], Value::Null, "{state}");
    assert_eq!(state["commit"], tip.as_str());

    // An export "Sync now" saw fail isn't run a second time by the poll.
    hub.repo.commit(&[("broken", "")])?;
    let failed = hub.sync_now().await?["state"].clone();
    assert!(failed["last_error"].is_string(), "{failed}");
    poll_task_syncs(&hub.server.state).await?;
    assert_eq!(hub.status().await?["state"], failed);
    Ok(())
}

#[tokio::test]
async fn a_rewritten_branch_is_refused_until_the_admin_resets() -> Result<()> {
    let hub = Hub::new().await?;
    let base = hub
        .repo
        .commit(&[("items.json", &tasks(&[("P1.1", "ready")]))])?;
    let newer = hub
        .repo
        .commit(&[("items.json", &tasks(&[("P1.1", "closed")]))])?;
    hub.configure().await?;
    assert_eq!(hub.sync_now().await?["state"]["commit"], newer.as_str());

    git(&hub.repo.0, &["reset", "--quiet", "--hard", &base])?;
    let status = hub.sync_now().await?;
    assert!(
        status["state"]["last_error"]
            .as_str()
            .is_some_and(|e| e.contains("does not descend")),
        "{status}"
    );
    assert_eq!(status["state"]["commit"], newer.as_str());
    assert_eq!(hub.item("P1.1").await?.status, ItemStatus::Closed);

    let reset = hub
        .server
        .post_expect_json(
            &format!("{SYNC}/reset"),
            Some(&hub.admin),
            json!({}),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(reset["state"]["commit"], Value::Null);
    assert_eq!(hub.sync_now().await?["state"]["commit"], base.as_str());
    assert_eq!(hub.item("P1.1").await?.status, ItemStatus::Ready);
    Ok(())
}
