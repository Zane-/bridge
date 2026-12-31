//! End-to-end HTTP + RBAC + hot-reload tests for `/api/dispatch/config*` endpoints.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::Result;
use bridge_core::AgentRole;
use bridge_dispatch::{DispatchConfig, DispatchReloader, DispatcherRunner};
use bridge_server::AuthConfig;
use reqwest::StatusCode;
use serde_json::{Value, json};

use crate::common::TestServer;

struct ConfigFixture {
    dir: PathBuf,
    initial_toml: String,
    server: TestServer,
    reloader: DispatchReloader,
    admin_tok: String,
    agent_tok: String,
}

async fn setup_fixture() -> Result<ConfigFixture> {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let unique = format!(
        "{}-{}-{}",
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let dir = std::env::temp_dir().join(format!("bridge-dispatch-cfg-e2e-{unique}"));
    std::fs::create_dir_all(&dir)?;
    let token_path = dir.join("agent.token");
    std::fs::write(&token_path, "test-bearer-token\n")?;
    let config_path = dir.join("dispatch.toml");

    let initial_toml = format!(
        r#"enabled = true
hub_url = "http://127.0.0.1:7777"
token_file = "{tok}"
poll_interval_secs = 5
waiter_grace_secs = 20

[projects.penny]
enabled = true
cwd = "{cwd}"
allow_agent_worktree_edit = false
allow_approval_gated_merge = false

[[agents]]
agent_id = "neon-mac"
display_name = "Neon"
runtime = "agy"
enabled = true
token_file = "{tok}"
allowed_projects = ["penny"]
permission_profile = "worktree_edit"
"#,
        tok = token_path.display(),
        cwd = dir.display()
    );
    std::fs::write(&config_path, &initial_toml)?;

    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let initial_cfg = DispatchConfig::from_toml_str(&initial_toml)?;
    let runner = DispatcherRunner::from_config(initial_cfg.clone(), false, &BTreeMap::new())?;
    let reloader = runner.reloader();
    server.dispatch_baseline.set_config_path(config_path);
    server.dispatch_baseline.apply_dispatch_config(&initial_cfg);
    server.dispatch_baseline.set_reloader(reloader.clone());

    let (_, admin_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, agent_tok) = server.mint_token("neon-mac", AgentRole::Agent).await?;

    Ok(ConfigFixture {
        dir,
        initial_toml,
        server,
        reloader,
        admin_tok,
        agent_tok,
    })
}

#[tokio::test]
async fn dispatch_config_enforces_admin_rbac_and_validation() -> Result<()> {
    let f = setup_fixture().await?;

    // Non-admin agents are strictly forbidden from reading or writing dispatch.toml.
    let res_get = f
        .server
        .client
        .get(format!("{}/api/dispatch/config", f.server.base_url))
        .bearer_auth(&f.agent_tok)
        .send()
        .await?;
    assert_eq!(res_get.status(), StatusCode::FORBIDDEN);

    let res_put = f
        .server
        .client
        .put(format!("{}/api/dispatch/config", f.server.base_url))
        .bearer_auth(&f.agent_tok)
        .json(&json!({ "content": f.initial_toml }))
        .send()
        .await?;
    assert_eq!(res_put.status(), StatusCode::FORBIDDEN);

    // Admin read returns parsed summary and live validation.
    let doc: Value = f
        .server
        .get_json("/api/dispatch/config", Some(&f.admin_tok))
        .await?;
    assert_eq!(doc["exists"], true);
    assert_eq!(doc["dispatcher_active"], true);
    assert_eq!(doc["validation"]["valid"], true);
    assert_eq!(doc["validation"]["summary"]["projects"][0]["slug"], "penny");
    assert_eq!(
        doc["validation"]["summary"]["projects"][0]["allow_agent_worktree_edit"],
        false
    );

    // Validate reports exact line/col for invalid TOML without writing disk.
    let bad_val = f
        .server
        .post_expect_json(
            "/api/dispatch/config/validate",
            Some(&f.admin_tok),
            json!({ "content": "enabled = true\n[projects.penny\n" }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(bad_val["valid"], false);
    assert!(bad_val["line"].as_u64().is_some());
    assert!(bad_val["error"].as_str().unwrap().contains("Line"));

    // PUT rejects invalid semantic config with 400.
    let bad_put = f
        .server
        .client
        .put(format!("{}/api/dispatch/config", f.server.base_url))
        .bearer_auth(&f.admin_tok)
        .json(&json!({
            "content": "enabled = true\n[projects.penny]\ncwd = \"/tmp\"\n[[agents]]\nagent_id = \"\"\nruntime = \"agy\"\n",
            "expected_sha256": doc["sha256"],
        }))
        .send()
        .await?;
    assert_eq!(bad_put.status(), StatusCode::BAD_REQUEST);

    let _ = std::fs::remove_dir_all(&f.dir);
    Ok(())
}

#[tokio::test]
async fn dispatch_config_enforces_optimistic_lock_and_hot_reloads() -> Result<()> {
    let f = setup_fixture().await?;
    let doc: Value = f
        .server
        .get_json("/api/dispatch/config", Some(&f.admin_tok))
        .await?;
    let sha1 = doc["sha256"].as_str().unwrap().to_string();

    // Stale expected_sha256 fails closed with 409 Conflict.
    let stale_put = f
        .server
        .client
        .put(format!("{}/api/dispatch/config", f.server.base_url))
        .bearer_auth(&f.admin_tok)
        .json(&json!({
            "content": f.initial_toml,
            "expected_sha256": "0000000000000000000000000000000000000000000000000000000000000000",
        }))
        .send()
        .await?;
    assert_eq!(stale_put.status(), StatusCode::CONFLICT);

    // Valid save writes atomically + backup, updates baseline, and hot-reloads runner live.
    let updated_toml = f.initial_toml.replace(
        "allow_agent_worktree_edit = false",
        "allow_agent_worktree_edit = true",
    );
    let save_resp = f
        .server
        .client
        .put(format!("{}/api/dispatch/config", f.server.base_url))
        .bearer_auth(&f.admin_tok)
        .json(&json!({
            "content": updated_toml,
            "expected_sha256": sha1,
        }))
        .send()
        .await?;
    assert_eq!(save_resp.status(), StatusCode::OK);
    let saved: Value = save_resp.json().await?;
    assert_eq!(saved["reloaded"], true);
    assert_eq!(saved["restart_required"], false);
    assert!(f.dir.join("dispatch.toml.bak").exists());
    assert!(f.reloader.current_config().projects["penny"].allow_agent_worktree_edit);

    // Project dispatch baseline reflects the hot-reloaded config immediately.
    let projects_cfg: Value = f
        .server
        .get_json("/api/dispatch/projects", Some(&f.admin_tok))
        .await?;
    let penny_row = projects_cfg
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["project_slug"] == "penny")
        .unwrap();
    assert_eq!(penny_row["local"]["allow_agent_worktree_edit"], true);

    let _ = std::fs::remove_dir_all(&f.dir);
    Ok(())
}

fn leftover_temp_files(dir: &std::path::Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".tmp."))
        .collect()
}

#[tokio::test]
async fn dispatch_config_serializes_concurrent_optimistic_lock_saves() -> Result<()> {
    let f = setup_fixture().await?;
    let doc: Value = f
        .server
        .get_json("/api/dispatch/config", Some(&f.admin_tok))
        .await?;
    let sha1 = doc["sha256"].as_str().unwrap().to_string();

    let mut tasks = tokio::task::JoinSet::new();
    for idx in 0..8u64 {
        let client = f.server.client.clone();
        let url = format!("{}/api/dispatch/config", f.server.base_url);
        let token = f.admin_tok.clone();
        let expected_sha = sha1.clone();
        let content = f.initial_toml.replace(
            "poll_interval_secs = 5",
            &format!("poll_interval_secs = {}", 10 + idx),
        );
        tasks.spawn(async move {
            let resp = client
                .put(url)
                .bearer_auth(token)
                .json(&json!({
                    "content": content,
                    "expected_sha256": expected_sha,
                }))
                .send()
                .await
                .unwrap();
            let status = resp.status();
            let body = resp.text().await.unwrap();
            (status, body)
        });
    }

    let mut winners = Vec::new();
    let mut conflicts = 0usize;
    while let Some(joined) = tasks.join_next().await {
        let (status, body) = joined?;
        match status {
            StatusCode::OK => winners.push(serde_json::from_str::<Value>(&body)?),
            StatusCode::CONFLICT => conflicts += 1,
            other => anyhow::bail!("unexpected status {other}: {body}"),
        }
    }

    assert_eq!(winners.len(), 1);
    assert_eq!(conflicts, 7);

    let winner = &winners[0];
    let winner_content = winner["content"].as_str().unwrap();
    let winner_poll = winner["validation"]["summary"]["poll_interval_secs"]
        .as_u64()
        .unwrap();
    let disk_content = std::fs::read_to_string(f.dir.join("dispatch.toml"))?;
    assert_eq!(disk_content, winner_content);
    assert_eq!(f.reloader.current_config().poll_interval_secs, winner_poll);
    assert_eq!(
        std::fs::read_to_string(f.dir.join("dispatch.toml.bak"))?,
        f.initial_toml
    );
    assert_eq!(leftover_temp_files(&f.dir), Vec::<String>::new());

    let _ = std::fs::remove_dir_all(&f.dir);
    Ok(())
}

#[tokio::test]
async fn dispatch_config_serializes_concurrent_force_saves() -> Result<()> {
    let f = setup_fixture().await?;
    let candidates: Vec<String> = (0..6u64)
        .map(|idx| {
            f.initial_toml.replace(
                "poll_interval_secs = 5",
                &format!("poll_interval_secs = {}", 20 + idx),
            )
        })
        .collect();

    let mut tasks = tokio::task::JoinSet::new();
    for content in candidates.clone() {
        let client = f.server.client.clone();
        let url = format!("{}/api/dispatch/config", f.server.base_url);
        let token = f.admin_tok.clone();
        tasks.spawn(async move {
            let resp = client
                .put(url)
                .bearer_auth(token)
                .json(&json!({
                    "content": content,
                    "force": true,
                }))
                .send()
                .await
                .unwrap();
            let status = resp.status();
            let body = resp.text().await.unwrap();
            (status, body)
        });
    }

    while let Some(joined) = tasks.join_next().await {
        let (status, body) = joined?;
        assert_eq!(status, StatusCode::OK, "unexpected response body: {body}");
    }

    let disk_content = std::fs::read_to_string(f.dir.join("dispatch.toml"))?;
    assert!(
        candidates
            .iter()
            .any(|candidate| candidate == &disk_content),
        "final dispatch.toml did not match any complete candidate"
    );
    let disk_cfg = DispatchConfig::from_toml_str(&disk_content)?;
    assert_eq!(
        f.reloader.current_config().poll_interval_secs,
        disk_cfg.poll_interval_secs
    );
    assert_eq!(leftover_temp_files(&f.dir), Vec::<String>::new());

    let _ = std::fs::remove_dir_all(&f.dir);
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn creating_project_auto_enrolls_dispatch_config_and_reloads_live() -> Result<()> {
    let f = setup_fixture().await?;
    let checkout_dir = f.dir.join("atlas-checkout");
    std::fs::create_dir_all(&checkout_dir)?;

    // 1. Dispatched sessions (even with admin token) never mutate dispatch.toml.
    let resp = f
        .server
        .client
        .post(format!("{}/api/projects", f.server.base_url))
        .bearer_auth(&f.admin_tok)
        .header(bridge_core::DISPATCHED_SESSION_HEADER, "1")
        .json(&json!({
            "slug": "dispatched-proj",
            "name": "Dispatched Proj",
            "codepaths": [checkout_dir.display().to_string()],
        }))
        .send()
        .await?;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        !f.reloader
            .current_config()
            .projects
            .contains_key("dispatched-proj")
    );

    // 2. Non-admin agent creating a project never mutates dispatch.toml.
    let resp = f
        .server
        .post_json(
            "/api/projects",
            Some(&f.agent_tok),
            json!({
                "slug": "agent-proj",
                "name": "Agent Proj",
            }),
        )
        .await?;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        !f.reloader
            .current_config()
            .projects
            .contains_key("agent-proj")
    );

    // Seed a pre-existing DB agent override (mimicking an existing Hub) so we prove enrollment
    // updates stale dispatch_agent_settings rows alongside dispatch.toml.
    let seeded = f
        .server
        .patch_json(
            "/api/dispatch/agents/neon-mac",
            Some(&f.admin_tok),
            json!({ "allowed_projects": ["penny"] }),
        )
        .await?;
    assert_eq!(seeded.status(), StatusCode::OK);

    // 3. Human admin creating a brand-new project with a local checkout dir enrolls it live.
    let resp = f
        .server
        .post_json(
            "/api/projects",
            Some(&f.admin_tok),
            json!({
                "slug": "atlas",
                "name": "Atlas",
                "codepaths": [checkout_dir.display().to_string()],
            }),
        )
        .await?;
    assert_eq!(resp.status(), StatusCode::OK);

    let live_cfg = f.reloader.current_config();
    let enrolled = live_cfg.projects.get("atlas").expect("atlas enrolled live");
    assert!(enrolled.enabled);
    assert_eq!(enrolled.cwd, checkout_dir);
    assert!(enrolled.allow_agent_worktree_edit);
    assert!(!enrolled.allow_approval_gated_merge);
    assert!(
        live_cfg.agents.iter().all(|a| a.allows_project("atlas")),
        "every configured agent must allow the newly created project"
    );
    let agent_rows = f
        .server
        .get_json("/api/dispatch/agents", Some(&f.admin_tok))
        .await?;
    let neon_projects: Vec<&str> = agent_rows
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["agent_id"] == "neon-mac")
        .unwrap()["allowed_projects"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        neon_projects.contains(&"atlas"),
        "stale dispatch_agent_settings override must be updated on enroll: {neon_projects:?}"
    );
    let disk_cfg =
        DispatchConfig::from_toml_str(&std::fs::read_to_string(f.dir.join("dispatch.toml"))?)?;
    assert!(disk_cfg.projects.contains_key("atlas"));

    // 4. Updating dispatch.toml via PUT /api/dispatch/config syncs changed allowed_projects to DB,
    // and updating an existing project after manually removing it does NOT re-enroll it.
    let reset = f
        .server
        .client
        .put(format!("{}/api/dispatch/config", f.server.base_url))
        .bearer_auth(&f.admin_tok)
        .json(&json!({ "content": f.initial_toml, "force": true }))
        .send()
        .await?;
    assert_eq!(reset.status(), StatusCode::OK);
    assert!(!f.reloader.current_config().projects.contains_key("atlas"));
    let agent_rows_after_reset = f
        .server
        .get_json("/api/dispatch/agents", Some(&f.admin_tok))
        .await?;
    let neon_after_reset = &agent_rows_after_reset
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["agent_id"] == "neon-mac")
        .unwrap()["allowed_projects"];
    assert_eq!(neon_after_reset, &json!(["penny"]));

    // 5. Explicitly allowing an agent in PATCH /api/dispatch/projects/{slug} adds slug to its
    // agent-level allowed_projects so both layers stay consistent.
    let proj_allow = f
        .server
        .patch_json(
            "/api/dispatch/projects/atlas",
            Some(&f.admin_tok),
            json!({ "allowed_agents": ["neon-mac"] }),
        )
        .await?;
    assert_eq!(proj_allow.status(), StatusCode::OK);
    let agent_rows_after_proj = f
        .server
        .get_json("/api/dispatch/agents", Some(&f.admin_tok))
        .await?;
    let neon_after_proj: Vec<&str> = agent_rows_after_proj
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["agent_id"] == "neon-mac")
        .unwrap()["allowed_projects"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        neon_after_proj.contains(&"atlas"),
        "project allowed_agents must sync agent allowed_projects: {neon_after_proj:?}"
    );

    let resp = f
        .server
        .post_json(
            "/api/projects",
            Some(&f.admin_tok),
            json!({
                "slug": "atlas",
                "name": "Atlas Renamed",
                "codepaths": [checkout_dir.display().to_string()],
            }),
        )
        .await?;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(!f.reloader.current_config().projects.contains_key("atlas"));

    let _ = std::fs::remove_dir_all(&f.dir);
    Ok(())
}
