//! End-to-end tests for language-aware deterministic Autopilot onboarding
//! (`GET /api/autopilots/recipes`, `POST /api/autopilots/onboard`, new-project auto-onboarding)
//! and on-disk worktree & language cache cleanup execution (`cleanup_worktrees`, `cleanup_caches`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use bridge_core::{
    AgentRole, AutopilotAction, AutopilotRecipeCatalog, OnboardAutopilotsResponse, ToolchainPreset,
    UpsertProject,
};
use bridge_dispatch::try_acquire_worktree_lock_at;
use bridge_server::AuthConfig;
use bridge_server::autopilot_maintenance::cleanup_worktrees_on_disk;
use bridge_server::autopilot_maintenance_caches::cleanup_language_caches_on_disk;
use reqwest::StatusCode;
use serde_json::{Value, json};

use common::TestServer;

fn run_git(cwd: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn init_test_repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    run_git(dir, &["init", "-b", "main"]);
    run_git(dir, &["config", "user.email", "test@example.com"]);
    run_git(dir, &["config", "user.name", "Test"]);
    std::fs::write(dir.join("README.md"), "# Test Repo\n").unwrap();
    run_git(dir, &["add", "."]);
    run_git(dir, &["commit", "-m", "initial"]);
    run_git(dir, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
}

async fn seed_project(srv: &TestServer, slug: &str, name: &str, dir: &Path) {
    srv.state
        .store
        .upsert_project(UpsertProject {
            slug: slug.to_string(),
            name: name.to_string(),
            repo: None,
            default_branch: None,
            goal: None,
            codepaths: Some(vec![dir.to_string_lossy().to_string()]),
            conventions: None,
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await
        .unwrap();
}

fn onboarding_keys(catalog: &AutopilotRecipeCatalog) -> Vec<String> {
    catalog
        .recipes
        .iter()
        .filter(|r| r.recommended_for_onboarding)
        .map(|r| r.key.clone())
        .collect()
}

#[tokio::test]
async fn recipe_catalog_adapts_to_project_languages_and_docs_only() {
    let srv = TestServer::spawn(AuthConfig::default(), vec![])
        .await
        .unwrap();
    let (_, admin) = srv.mint_token("admin-a", AgentRole::Admin).await.unwrap();
    let tmp = std::env::temp_dir().join(format!("bridge-recipes-e2e-{}", uuid::Uuid::new_v4()));
    let rust_node_repo = tmp.join("rust-node");
    let swift_repo = tmp.join("swift-app");
    let docs_repo = tmp.join("docs-only");
    std::fs::create_dir_all(&rust_node_repo).unwrap();
    std::fs::write(
        rust_node_repo.join("Cargo.toml"),
        "[package]\nname = \"a\"\n",
    )
    .unwrap();
    std::fs::write(rust_node_repo.join("package.json"), "{}\n").unwrap();
    std::fs::create_dir_all(&swift_repo).unwrap();
    std::fs::write(
        swift_repo.join("Package.swift"),
        "// swift-tools-version: 5.9\n",
    )
    .unwrap();
    std::fs::create_dir_all(&docs_repo).unwrap();
    std::fs::write(docs_repo.join("README.md"), "# Docs\n").unwrap();

    seed_project(&srv, "web-rs", "Web RS", &rust_node_repo).await;
    seed_project(&srv, "ios-app", "iOS App", &swift_repo).await;
    seed_project(&srv, "docs-hub", "Docs Hub", &docs_repo).await;

    let rust_cat: AutopilotRecipeCatalog = serde_json::from_value(
        srv.get_json("/api/autopilots/recipes?project=web-rs", Some(&admin))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        rust_cat.toolchains,
        vec![ToolchainPreset::Rust, ToolchainPreset::Node]
    );
    assert_eq!(
        onboarding_keys(&rust_cat),
        vec![
            "cleanup-worktrees",
            "rust-cleanup-caches",
            "node-cleanup-caches"
        ]
    );

    let swift_cat: AutopilotRecipeCatalog = serde_json::from_value(
        srv.get_json("/api/autopilots/recipes?project=ios-app", Some(&admin))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(swift_cat.toolchains, vec![ToolchainPreset::SwiftIos]);
    assert_eq!(
        onboarding_keys(&swift_cat),
        vec!["cleanup-worktrees", "swift-cleanup-caches"]
    );

    let docs_cat: AutopilotRecipeCatalog = serde_json::from_value(
        srv.get_json("/api/autopilots/recipes?project=docs-hub", Some(&admin))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(docs_cat.toolchains, Vec::<ToolchainPreset>::new());
    assert_eq!(onboarding_keys(&docs_cat), vec!["cleanup-worktrees"]);

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn onboarding_is_idempotent_fires_manually_and_auto_onboards_new_projects() {
    let srv = TestServer::spawn(AuthConfig::default(), vec![])
        .await
        .unwrap();
    let (_, admin) = srv.mint_token("admin-a", AgentRole::Admin).await.unwrap();
    let tmp = std::env::temp_dir().join(format!("bridge-onboard-e2e-{}", uuid::Uuid::new_v4()));
    let rust_node_repo = tmp.join("rust-node");
    std::fs::create_dir_all(&rust_node_repo).unwrap();
    std::fs::write(
        rust_node_repo.join("Cargo.toml"),
        "[package]\nname = \"a\"\n",
    )
    .unwrap();
    std::fs::write(rust_node_repo.join("package.json"), "{}\n").unwrap();

    seed_project(&srv, "web-rs", "Web RS", &rust_node_repo).await;

    let first: OnboardAutopilotsResponse = serde_json::from_value(
        srv.post_expect_json(
            "/api/autopilots/onboard",
            Some(&admin),
            json!({ "project_slug": "web-rs" }),
            StatusCode::OK,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(first.created.len(), 3);
    assert_eq!(first.skipped_existing, Vec::<String>::new());
    assert!(
        first
            .created
            .iter()
            .any(|r| r.action == AutopilotAction::CleanupWorktrees)
    );
    assert_eq!(
        first
            .created
            .iter()
            .filter(|r| r.action == AutopilotAction::CleanupCaches)
            .count(),
        2
    );

    let second: OnboardAutopilotsResponse = serde_json::from_value(
        srv.post_expect_json(
            "/api/autopilots/onboard",
            Some(&admin),
            json!({ "project_slug": "web-rs" }),
            StatusCode::OK,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(second.created.len(), 0);
    assert_eq!(second.skipped_existing.len(), 3);

    let wt_rule = first
        .created
        .iter()
        .find(|r| r.action == AutopilotAction::CleanupWorktrees)
        .unwrap();
    let run_res: Value = srv
        .post_expect_json(
            &format!("/api/autopilots/{}/run", wt_rule.id),
            Some(&admin),
            json!({}),
            StatusCode::OK,
        )
        .await
        .unwrap();
    assert_eq!(run_res["run"]["outcome"], "fired");

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn creating_new_project_auto_onboards_language_maintenance_autopilots() {
    let srv = TestServer::spawn(AuthConfig::default(), vec![])
        .await
        .unwrap();
    let (_, admin) = srv.mint_token("admin-a", AgentRole::Admin).await.unwrap();
    let tmp = std::env::temp_dir().join(format!("bridge-newproj-e2e-{}", uuid::Uuid::new_v4()));
    let py_repo = tmp.join("py-svc");
    std::fs::create_dir_all(&py_repo).unwrap();
    std::fs::write(
        py_repo.join("pyproject.toml"),
        "[project]\nname = \"svc\"\n",
    )
    .unwrap();

    let _created_proj = srv
        .post_expect_json(
            "/api/projects",
            Some(&admin),
            json!({
                "slug": "py-svc",
                "name": "Python Service",
                "codepaths": [py_repo.to_string_lossy()],
            }),
            StatusCode::OK,
        )
        .await
        .unwrap();
    let py_rules = srv
        .state
        .store
        .list_autopilot_rules(Some("py-svc"))
        .await
        .unwrap();
    let py_names: Vec<&str> = py_rules.iter().map(|r| r.name.as_str()).collect();
    assert!(
        py_names.contains(&"Auto-Clean Stale Worktrees"),
        "{py_names:?}"
    );
    assert!(
        py_names.contains(&"Python Test & Lint Cache Cleanup"),
        "{py_names:?}"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn cleanup_worktrees_removes_squash_merged_and_detached_review_while_keeping_dirty() {
    let tmp = std::env::temp_dir().join(format!("bridge-wt-clean-e2e-{}", uuid::Uuid::new_v4()));
    let repo = tmp.join("repo");
    let wt_root = tmp.join("worktrees");
    init_test_repo(&repo);

    let review_clean = repo.join(".claude").join("worktrees").join("review-pr1");
    std::fs::create_dir_all(review_clean.parent().unwrap()).unwrap();
    run_git(
        &repo,
        &[
            "worktree",
            "add",
            "--detach",
            &review_clean.to_string_lossy(),
            "HEAD",
        ],
    );

    let review_dirty = repo.join(".claude").join("worktrees").join("review-dirty");
    run_git(
        &repo,
        &[
            "worktree",
            "add",
            "--detach",
            &review_dirty.to_string_lossy(),
            "HEAD",
        ],
    );
    std::fs::write(review_dirty.join("untracked.txt"), "keep me\n").unwrap();

    let closed_wt = wt_root.join("demo").join("agent-a").join("item-deadbeef");
    std::fs::create_dir_all(closed_wt.parent().unwrap()).unwrap();
    run_git(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "bridge/agent-a/item-deadbeef",
            &closed_wt.to_string_lossy(),
            "HEAD",
        ],
    );
    std::fs::write(closed_wt.join("feature.txt"), "squashed\n").unwrap();
    run_git(&closed_wt, &["add", "feature.txt"]);
    run_git(&closed_wt, &["commit", "-m", "squash-merged commit"]);

    let closed_scopes = BTreeSet::from(["item-deadbeef".to_string()]);
    let report = cleanup_worktrees_on_disk(
        &wt_root,
        &repo,
        "demo",
        "main",
        &BTreeSet::new(),
        &closed_scopes,
        Duration::ZERO,
    );
    assert_eq!(report.pruned_detached_review, 1);
    assert_eq!(report.pruned_bridge_closed, 1);
    assert!(!review_clean.exists());
    assert!(!closed_wt.exists());
    assert!(review_dirty.exists());

    let _ = std::fs::remove_dir_all(&tmp);
}

fn seed_artifact_dirs(dirs: &[PathBuf]) {
    for dir in dirs {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("artifact.bin"), vec![42u8; 4096]).unwrap();
    }
}

#[tokio::test]
async fn cleanup_caches_cleans_each_language_and_skips_active_or_locked_scopes() {
    let tmp = std::env::temp_dir().join(format!("bridge-cache-clean-e2e-{}", uuid::Uuid::new_v4()));
    let repo = tmp.join("repo");
    let wt_root = tmp.join("bridge-data").join("worktrees");
    let temp_root = tmp.join("tmp");
    let idle_wt = wt_root.join("demo").join("agent-a").join("item-11111111");
    let active_wt = wt_root.join("demo").join("agent-a").join("item-22222222");
    let locked_wt = wt_root.join("demo").join("agent-a").join("item-33333333");
    for d in [&repo, &temp_root, &idle_wt, &active_wt, &locked_wt] {
        std::fs::create_dir_all(d).unwrap();
    }

    let cargo_root = tmp.join("bridge-data").join("cargo-target").join("demo");
    let legacy_rust = cargo_root.join("debug");
    let per_wt_rust = cargo_root
        .join("worktrees")
        .join("agent-a")
        .join("item-11111111");
    let active_rust = cargo_root
        .join("worktrees")
        .join("agent-a")
        .join("item-22222222");
    let locked_rust = cargo_root
        .join("worktrees")
        .join("agent-a")
        .join("item-33333333");
    seed_artifact_dirs(&[
        legacy_rust.clone(),
        per_wt_rust.clone(),
        active_rust.clone(),
        locked_rust.clone(),
        idle_wt.join("target"),
        active_wt.join("target"),
        locked_wt.join("target"),
        idle_wt.join(".vite"),
        idle_wt.join("node_modules").join(".cache"),
        idle_wt.join("node_modules").join("real-pkg"),
        idle_wt.join(".pytest_cache"),
        idle_wt.join("pkg").join("__pycache__"),
        idle_wt.join(".build"),
        temp_root.join("demo-sim-dd"),
        idle_wt.join(".gocache"),
    ]);
    std::fs::write(idle_wt.join("cover.out"), b"mode: set\n").unwrap();

    let mut active_paths: BTreeSet<PathBuf> = BTreeSet::from([active_wt.clone()]);
    if let Ok(canon) = std::fs::canonicalize(&active_wt) {
        active_paths.insert(canon);
    }

    let canon_root = std::fs::canonicalize(&wt_root).unwrap();
    let canon_locked = std::fs::canonicalize(&locked_wt).unwrap();
    let live_lock = try_acquire_worktree_lock_at(&canon_root, &canon_locked, true, Some("test"))
        .unwrap()
        .expect("acquire live lock");

    let rust_report = cleanup_language_caches_on_disk(
        &wt_root,
        Some(&repo),
        &temp_root,
        "demo",
        &[ToolchainPreset::Rust],
        &active_paths,
        Duration::ZERO,
    );
    assert_eq!(rust_report.removed_dirs, 3);
    assert!(!legacy_rust.exists() && !per_wt_rust.exists() && !idle_wt.join("target").exists());
    assert!(active_rust.exists() && active_wt.join("target").exists());
    assert!(locked_rust.exists() && locked_wt.join("target").exists());
    assert!(idle_wt.join(".vite").exists());

    let other_lang_report = cleanup_language_caches_on_disk(
        &wt_root,
        Some(&repo),
        &temp_root,
        "demo",
        &[
            ToolchainPreset::Node,
            ToolchainPreset::Python,
            ToolchainPreset::SwiftIos,
            ToolchainPreset::Go,
        ],
        &active_paths,
        Duration::ZERO,
    );
    assert!(other_lang_report.removed_dirs >= 6);
    assert_eq!(other_lang_report.removed_files, 1);
    assert!(!idle_wt.join(".vite").exists());
    assert!(!idle_wt.join("node_modules").join(".cache").exists());
    assert!(idle_wt.join("node_modules").join("real-pkg").exists());
    assert!(!idle_wt.join(".pytest_cache").exists());
    assert!(!idle_wt.join("pkg").join("__pycache__").exists());
    assert!(!idle_wt.join(".build").exists());
    assert!(!temp_root.join("demo-sim-dd").exists());
    assert!(!idle_wt.join(".gocache").exists());
    assert!(!idle_wt.join("cover.out").exists());

    drop(live_lock);
    let _ = std::fs::remove_dir_all(&tmp);
}
