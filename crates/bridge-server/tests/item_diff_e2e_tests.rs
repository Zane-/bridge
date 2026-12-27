//! End-to-end tests for `GET /api/items/{id}/diff` against a real temporary git repository.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Result, ensure};
use bridge_core::AgentRole;
use bridge_server::AuthConfig;
use reqwest::StatusCode;
use serde_json::{Value, json};

use crate::common::TestServer;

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

/// Removes the temp repo on drop.
struct TempRepo(PathBuf);

impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Builds `main` plus a `feature` branch that modifies, adds, renames and deletes files.
/// Returns `(repo, main_sha, feature_sha)`.
fn fixture_repo() -> Result<(TempRepo, String, String)> {
    let dir = std::env::temp_dir().join(format!(
        "bridge-diff-e2e-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir)?;
    let repo = TempRepo(dir.canonicalize()?);
    let r = &repo.0;
    git(r, &["init", "--quiet", "-b", "main"])?;
    std::fs::write(r.join("lib.rs"), "fn a() {}\nfn b() {}\nfn c() {}\n")?;
    std::fs::write(r.join("old.txt"), "one\ntwo\nthree\nfour\nfive\n")?;
    std::fs::write(r.join("gone.txt"), "bye\n")?;
    git(r, &["add", "-A"])?;
    git(r, &["commit", "--quiet", "-m", "base"])?;
    let main_sha = git(r, &["rev-parse", "HEAD"])?;

    git(r, &["checkout", "--quiet", "-b", "feature"])?;
    std::fs::write(
        r.join("lib.rs"),
        "fn a() {}\nfn b2() {}\nfn c() {}\nconst KEY: &str = \"ghp_abcdefghijklmnopqrstuvwxyz0123456789\";\n",
    )?;
    std::fs::write(r.join("added.md"), "hello\n")?;
    git(r, &["mv", "old.txt", "new.txt"])?;
    git(r, &["rm", "--quiet", "gone.txt"])?;
    git(r, &["add", "-A"])?;
    git(r, &["commit", "--quiet", "-m", "feature"])?;
    let feature_sha = git(r, &["rev-parse", "HEAD"])?;

    // Advance main afterwards: the diff must use the merge-base, not main's tip.
    git(r, &["checkout", "--quiet", "main"])?;
    std::fs::write(r.join("main-only.txt"), "later\n")?;
    git(r, &["add", "-A"])?;
    git(r, &["commit", "--quiet", "-m", "main moves on"])?;
    Ok((repo, main_sha, feature_sha))
}

/// Creates a work item; `pr_number` must be unique per project and is only sent for PRs.
async fn create_item(
    srv: &TestServer,
    token: &str,
    head: Option<&str>,
    kind: &str,
    pr_number: u64,
) -> String {
    let mut body = json!({"project_slug": "penny", "title": "Diff me", "kind": kind});
    if kind == "pr" {
        body["pr_number"] = json!(pr_number);
    }
    if let Some(sha) = head {
        body["head_sha"] = json!(sha);
    }
    srv.post_expect_json("/api/items", Some(token), body, StatusCode::CREATED)
        .await
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string()
}

fn file<'a>(diff: &'a Value, path: &str) -> &'a Value {
    diff["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == path)
        .expect("file missing from diff response")
}

#[tokio::test]
async fn item_diff_is_pinned_to_head_against_merge_base_and_redacted() -> Result<()> {
    let (repo, main_sha, feature_sha) = fixture_repo()?;
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![]).await?;
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await?;
    let (_, reader) = srv.mint_token("viewer", AgentRole::ReadOnly).await?;
    srv.seed_penny_project(&admin).await?;
    let resp = srv
        .post_json(
            "/api/projects",
            Some(&admin),
            json!({"slug": "penny", "name": "Penny", "repo": "acme/penny", "codepaths": [repo.0.to_string_lossy()]}),
        )
        .await?;
    ensure!(resp.status() == StatusCode::OK, "project upsert failed");

    let item_id = create_item(&srv, &admin, Some(&feature_sha), "pr", 7).await;
    // Read-only callers can view diffs.
    let diff = srv
        .get_json(&format!("/api/items/{item_id}/diff"), Some(&reader))
        .await?;

    assert_eq!(diff["item_id"], item_id.as_str());
    assert_eq!(diff["pr_number"], 7);
    assert_eq!(diff["source"], "local_git");
    assert_eq!(diff["base_ref"], "main");
    assert_eq!(diff["base_sha"], main_sha.as_str());
    assert_eq!(diff["head_sha"], feature_sha.as_str());
    assert_eq!(diff["stale"], false);
    assert_eq!(diff["truncated"], false);
    // main-only.txt (added on main after branching) must not appear.
    assert_eq!(diff["total_files"], 4);
    assert!(
        diff["files"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f["path"] != "main-only.txt")
    );

    let lib = file(&diff, "lib.rs");
    assert_eq!(lib["status"], "modified");
    assert_eq!(lib["binary"], false);
    assert_eq!(lib["additions"], 2);
    assert_eq!(lib["deletions"], 1);
    let lines = lib["hunks"][0]["lines"].as_array().unwrap();
    let added_b2 = lines.iter().find(|l| l["text"] == "fn b2() {}").unwrap();
    assert_eq!(added_b2["kind"], "add");
    assert_eq!(added_b2["new_line"], 2);
    let rendered = serde_json::to_string(&diff)?;
    assert!(
        !rendered.contains("ghp_abcdefghijklmnop"),
        "secret leaked: {rendered}"
    );

    assert_eq!(file(&diff, "added.md")["status"], "added");
    let renamed = file(&diff, "new.txt");
    assert_eq!(renamed["status"], "renamed");
    assert_eq!(renamed["old_path"], "old.txt");
    assert_eq!(file(&diff, "gone.txt")["status"], "deleted");
    Ok(())
}

#[tokio::test]
async fn item_diff_rejects_bad_items_and_reports_unavailable() -> Result<()> {
    let (repo, _, _) = fixture_repo()?;
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![]).await?;
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await?;
    srv.seed_penny_project(&admin).await?;

    let get_status = |path: String| {
        let srv = &srv;
        let admin = admin.clone();
        async move { srv.get(&path, Some(&admin)).await.unwrap().status() }
    };

    assert_eq!(
        get_status("/api/items/nope/diff".to_string()).await,
        StatusCode::NOT_FOUND
    );
    let task = create_item(&srv, &admin, Some(&"a".repeat(40)), "task", 0).await;
    assert_eq!(
        get_status(format!("/api/items/{task}/diff")).await,
        StatusCode::BAD_REQUEST
    );
    let short = create_item(&srv, &admin, Some("abc1234"), "pr", 8).await;
    assert_eq!(
        get_status(format!("/api/items/{short}/diff")).await,
        StatusCode::BAD_REQUEST
    );

    // No local checkout configured for the project -> 501 so clients fall back to GitHub.
    let unknown = create_item(&srv, &admin, Some(&"b".repeat(40)), "pr", 9).await;
    let resp = srv
        .get(&format!("/api/items/{unknown}/diff"), Some(&admin))
        .await?;
    assert_eq!(resp.status(), StatusCode::NOT_IMPLEMENTED);
    let body: Value = resp.json().await?;
    assert_eq!(body["code"], "diff_unavailable");

    // Local checkout configured, but the commit doesn't exist (no origin to fetch) -> 501.
    let resp = srv
        .post_json(
            "/api/projects",
            Some(&admin),
            json!({"slug": "penny", "name": "Penny", "repo": "acme/penny", "codepaths": [repo.0.to_string_lossy()]}),
        )
        .await?;
    ensure!(resp.status() == StatusCode::OK, "project upsert failed");
    assert_eq!(
        get_status(format!("/api/items/{unknown}/diff")).await,
        StatusCode::NOT_IMPLEMENTED
    );
    Ok(())
}
