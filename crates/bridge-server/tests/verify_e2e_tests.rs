//! End-to-end tests for hub verification runs (`bridge_verify`) and the auto-merge verify gate.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use bridge_connectors::CommandOutput;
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

/// Creates a git repo with one commit containing `marker.txt` and returns `(repo, sha)`.
fn temp_repo(tag: &str) -> Result<(TempRepo, String)> {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "bridge-verify-e2e-{tag}-{}-{}-{}",
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir)?;
    let repo = TempRepo(dir.canonicalize()?);
    git(&repo.0, &["init", "--quiet"])?;
    std::fs::write(repo.0.join("marker.txt"), "verified-content\n")?;
    git(&repo.0, &["add", "marker.txt"])?;
    git(&repo.0, &["commit", "--quiet", "-m", "init"])?;
    let sha = git(&repo.0, &["rev-parse", "HEAD"])?;
    Ok((repo, sha))
}

/// Calls an MCP tool and returns `(is_error, payload)`.
async fn call(
    srv: &TestServer,
    token: &str,
    sid: &str,
    name: &str,
    args: Value,
) -> Result<(bool, Value)> {
    let resp = srv
        .mcp_raw(
            Some(token),
            Some(sid),
            json!({
                "jsonrpc": "2.0", "id": 9, "method": "tools/call",
                "params": { "name": name, "arguments": args }
            }),
        )
        .await?;
    let body: Value = resp.json().await?;
    let is_error = body["result"]["isError"].as_bool().unwrap_or(false);
    let text = body["result"]["content"][0]["text"]
        .as_str()
        .context("missing MCP text content")?;
    Ok((is_error, serde_json::from_str(text)?))
}

/// Polls `GET /api/verifications` until every run at `sha` is terminal.
async fn wait_terminal(srv: &TestServer, token: &str, sha: &str) -> Result<Vec<Value>> {
    for _ in 0..200 {
        let runs: Value = srv
            .get_json(
                &format!("/api/verifications?project_slug=penny&sha={sha}"),
                Some(token),
            )
            .await?;
        let runs = runs.as_array().cloned().unwrap_or_default();
        if !runs.is_empty()
            && runs
                .iter()
                .all(|r| !matches!(r["state"].as_str(), Some("queued" | "running")))
        {
            return Ok(runs);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    anyhow::bail!("verification runs at {sha} did not finish in time")
}

fn run_for<'a>(runs: &'a [Value], suite: &str) -> &'a Value {
    runs.iter()
        .find(|r| r["suite"] == suite)
        .expect("missing run for suite")
}

async fn setup_project(srv: &TestServer, admin: &str, repo: &Path) -> Result<()> {
    srv.seed_penny_project(admin).await?;
    let resp = srv
        .post_json(
            "/api/projects",
            Some(admin),
            json!({
                "slug": "penny", "name": "Penny", "repo": "acme/penny",
                "codepaths": [repo.to_string_lossy()],
            }),
        )
        .await?;
    ensure!(resp.status() == StatusCode::OK, "project upsert failed");
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn verify_runs_admin_suites_at_exact_sha_and_gates_auto_merge() -> Result<()> {
    let (repo, sha) = temp_repo("gate")?;
    let pr_view = CommandOutput {
        status_code: 0,
        stdout: json!({
            "number": 7, "state": "OPEN", "mergedAt": null, "headRefOid": sha, "isDraft": false
        })
        .to_string(),
        stderr: String::new(),
    };
    let srv = TestServer::spawn(
        AuthConfig::default(),
        vec![
            pr_view.clone(),
            pr_view,
            CommandOutput {
                status_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            },
        ],
    )
    .await?;
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await?;
    setup_project(&srv, &admin, &repo.0).await?;
    let opus_sid = srv.mcp_initialize(&opus).await?;
    let neon_sid = srv.mcp_initialize(&neon).await?;

    // No suites configured yet -> bridge_verify refuses.
    let (err, body) = call(
        &srv,
        &opus,
        &opus_sid,
        "bridge_verify",
        json!({ "project_slug": "penny", "sha": sha }),
    )
    .await?;
    assert!(err, "verify without suites must fail: {body}");

    // Agents cannot define suites; invalid suites are rejected for admins too.
    let suites = json!({ "verify_suites": [
        { "name": "content", "command": ["grep", "-q", "verified-content", "marker.txt"] },
        { "name": "lint", "command": ["sh", "-c", "echo lint-broke token=ghp_abcdefghijklmnopqrstuvwxyz0123456789; exit 1"] },
        { "name": "advisory", "command": ["false"], "required": false }
    ]});
    assert_eq!(
        srv.patch_status("/api/dispatch/projects/penny", Some(&neon), suites.clone())
            .await?,
        StatusCode::FORBIDDEN
    );
    let bad = srv
        .patch_json(
            "/api/dispatch/projects/penny",
            Some(&admin),
            json!({ "verify_suites": [{ "name": "Bad Name", "command": ["true"] }] }),
        )
        .await?;
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    let set = srv
        .patch_json("/api/dispatch/projects/penny", Some(&admin), suites)
        .await?;
    assert_eq!(set.status(), StatusCode::OK);
    let set: Value = set.json().await?;
    assert_eq!(set["verify_suites"].as_array().map(Vec::len), Some(3));
    let on = srv
        .patch_json(
            "/api/dispatch/projects/penny",
            Some(&admin),
            json!({ "auto_merge": true }),
        )
        .await?;
    assert_eq!(on.status(), StatusCode::OK);

    // Short SHAs are rejected.
    let (err, _) = call(
        &srv,
        &opus,
        &opus_sid,
        "bridge_verify",
        json!({ "project_slug": "penny", "sha": &sha[..12] }),
    )
    .await?;
    assert!(err, "short sha must be rejected");

    let (err, started) = call(
        &srv,
        &opus,
        &opus_sid,
        "bridge_verify",
        json!({ "project_slug": "penny", "sha": sha }),
    )
    .await?;
    assert!(!err, "verify: {started}");
    assert_eq!(started["started"].as_array().map(Vec::len), Some(3));
    let runs = wait_terminal(&srv, &opus, &sha).await?;
    assert_eq!(run_for(&runs, "content")["state"], "passed");
    assert_eq!(run_for(&runs, "lint")["state"], "failed");
    assert_eq!(run_for(&runs, "lint")["exit_code"], 1);
    assert!(
        run_for(&runs, "lint")["log_tail"]
            .as_str()
            .is_some_and(|l| l.contains("lint-broke") && !l.contains("ghp_abcdefghijklmnop"))
    );
    assert_eq!(run_for(&runs, "advisory")["state"], "failed");
    assert_eq!(run_for(&runs, "content")["requested_by"], "opus-mac");

    // The throwaway worktree is removed (cleanup runs right after the last suite finishes).
    // `git worktree list` can transiently fail with `Invalid path '.../.git/worktrees'` while
    // concurrent `git worktree remove --force` deletes the last entry and prunes `.git/worktrees`,
    // so retry transient errors inside the bounded cleanup poll loop.
    let mut worktrees = String::new();
    for _ in 0..100 {
        if let Ok(list) = git(&repo.0, &["worktree", "list"]) {
            worktrees = list;
            if worktrees.lines().count() == 1 {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(worktrees.lines().count(), 1, "worktree leaked: {worktrees}");

    // A cross-model-approved PR still cannot auto-merge while a required suite fails.
    let (err, item) = call(
        &srv,
        &neon,
        &neon_sid,
        "bridge_item_create",
        json!({
            "project_slug": "penny", "title": "Feature PR", "kind": "pr", "status": "in_review",
            "pr_number": 7, "head_sha": sha, "author_model": "gemini-3-pro"
        }),
    )
    .await?;
    assert!(!err, "item create: {item}");
    let item_id = item["id"].as_str().context("item id")?;
    let (err, body) = call(
        &srv,
        &opus,
        &opus_sid,
        "bridge_review_submit",
        json!({ "item_id": item_id, "head_sha": sha, "verdict": "approved",
                "summary": "lgtm", "reviewer_model": "claude-opus-5-5" }),
    )
    .await?;
    assert!(!err, "review: {body}");
    let merge_args = json!({ "project_slug": "penny", "pr_number": 7, "head_sha": sha });
    let (err, body) = call(
        &srv,
        &neon,
        &neon_sid,
        "bridge_pr_merge",
        merge_args.clone(),
    )
    .await?;
    assert!(err, "failing required suite must block auto-merge: {body}");
    assert!(
        body.to_string().contains("lint"),
        "error should name the failing suite: {body}"
    );
    assert!(
        srv.gh_runner.calls().is_empty(),
        "no GitHub calls when gated"
    );

    // Re-running without force reuses the passed run; the fixed suite then passes.
    srv.patch_json(
        "/api/dispatch/projects/penny",
        Some(&admin),
        json!({ "verify_suites": [
            { "name": "content", "command": ["grep", "-q", "verified-content", "marker.txt"] },
            { "name": "lint", "command": ["sh", "-c", "test -z \"$SECRET_FROM_HUB\""] },
            { "name": "advisory", "command": ["false"], "required": false }
        ]}),
    )
    .await?;
    let (err, again) = call(
        &srv,
        &opus,
        &opus_sid,
        "bridge_verify",
        json!({ "project_slug": "penny", "sha": sha, "suites": ["content", "lint"] }),
    )
    .await?;
    assert!(!err, "verify again: {again}");
    assert_eq!(again["reused"].as_array().map(Vec::len), Some(1));
    assert_eq!(again["started"].as_array().map(Vec::len), Some(1));
    let runs = wait_terminal(&srv, &opus, &sha).await?;
    let latest_lint = runs
        .iter()
        .find(|r| r["suite"] == "lint")
        .context("lint run")?;
    assert_eq!(latest_lint["state"], "passed", "{latest_lint}");

    // Advisory (non-required) failure does not block; required suites passed -> merged.
    let (err, merged) = call(&srv, &neon, &neon_sid, "bridge_pr_merge", merge_args).await?;
    assert!(
        !err,
        "auto-merge should pass once required suites pass: {merged}"
    );
    let verified: Vec<&str> = merged["verified_suites"]
        .as_array()
        .context("verified_suites")?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(verified, ["content", "lint"]);

    // Single-run REST fetch works.
    let id = latest_lint["id"].as_str().context("run id")?;
    let one: Value = srv
        .get_json(&format!("/api/verifications/{id}"), Some(&opus))
        .await?;
    assert_eq!(one["state"], "passed");
    Ok(())
}

/// Commits `path` on the current branch and returns the new SHA.
fn commit_file(repo: &Path, path: &str) -> Result<String> {
    let file = repo.join(path);
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(file, "change\n")?;
    git(repo, &["add", path])?;
    git(repo, &["commit", "--quiet", "-m", path])?;
    git(repo, &["rev-parse", "HEAD"])
}

#[tokio::test]
async fn path_filtered_suites_skip_unrelated_commits_and_still_gate_merges() -> Result<()> {
    let (repo, base) = temp_repo("paths")?;
    git(&repo.0, &["branch", "-M", "main"])?;
    git(&repo.0, &["checkout", "--quiet", "-b", "feature"])?;
    let docs_only = commit_file(&repo.0, "docs/readme.md")?;
    let touches_app = commit_file(&repo.0, "app/src/screen.ts")?;

    let srv = TestServer::spawn(AuthConfig::default(), Vec::new()).await?;
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    setup_project(&srv, &admin, &repo.0).await?;
    let set = srv
        .patch_json(
            "/api/dispatch/projects/penny",
            Some(&admin),
            json!({ "verify_suites": [
                { "name": "app", "command": ["false"], "paths": ["app/**"] }
            ]}),
        )
        .await?;
    assert_eq!(set.status(), StatusCode::OK);

    for (sha, expected) in [
        (&docs_only, "skipped"),
        (&touches_app, "failed"),
        // Already on the default branch: nothing to compare against, so the suite runs.
        (&base, "failed"),
    ] {
        let started = srv
            .post_json(
                "/api/verifications",
                Some(&opus),
                json!({ "project_slug": "penny", "sha": sha }),
            )
            .await?;
        assert_eq!(started.status(), StatusCode::ACCEPTED);
        let runs = wait_terminal(&srv, &opus, sha).await?;
        assert_eq!(runs[0]["state"], expected, "{}", runs[0]);
    }
    Ok(())
}

#[tokio::test]
async fn running_suite_publishes_live_log_before_it_finishes() -> Result<()> {
    let (repo, sha) = temp_repo("live")?;
    let srv = TestServer::spawn(AuthConfig::default(), Vec::new()).await?;
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    setup_project(&srv, &admin, &repo.0).await?;
    let set = srv
        .patch_json(
            "/api/dispatch/projects/penny",
            Some(&admin),
            json!({ "verify_suites": [{ "name": "slow", "command":
                ["sh", "-c", "echo early-progress; sleep 4; echo late-done"] }] }),
        )
        .await?;
    assert_eq!(set.status(), StatusCode::OK);
    let started = srv
        .post_json(
            "/api/verifications",
            Some(&opus),
            json!({ "project_slug": "penny", "sha": sha }),
        )
        .await?;
    assert_eq!(started.status(), StatusCode::ACCEPTED);

    // While still running, the stored log tail already shows the early output.
    let mut saw_live = false;
    for _ in 0..80 {
        let runs: Value = srv
            .get_json(
                &format!("/api/verifications?project_slug=penny&sha={sha}"),
                Some(&opus),
            )
            .await?;
        let run = &runs[0];
        if run["state"] == "running"
            && run["log_tail"]
                .as_str()
                .is_some_and(|l| l.contains("early-progress") && !l.contains("late-done"))
        {
            saw_live = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        saw_live,
        "no live log snapshot observed while the suite ran"
    );

    let runs = wait_terminal(&srv, &opus, &sha).await?;
    assert_eq!(runs[0]["state"], "passed");
    assert!(
        runs[0]["log_tail"]
            .as_str()
            .is_some_and(|l| l.contains("early-progress") && l.contains("late-done"))
    );
    Ok(())
}

#[tokio::test]
async fn verify_errors_cleanly_for_unknown_commit_and_rest_start() -> Result<()> {
    let (repo, _sha) = temp_repo("missing")?;
    let srv = TestServer::spawn(AuthConfig::default(), Vec::new()).await?;
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    setup_project(&srv, &admin, &repo.0).await?;
    let set = srv
        .patch_json(
            "/api/dispatch/projects/penny",
            Some(&admin),
            json!({ "verify_suites": [{ "name": "ok", "command": ["true"] }] }),
        )
        .await?;
    assert_eq!(set.status(), StatusCode::OK);

    // A commit that doesn't exist (and has no origin to fetch from) ends in `error`.
    let ghost = "0123456789abcdef0123456789abcdef01234567";
    let started = srv
        .post_json(
            "/api/verifications",
            Some(&opus),
            json!({ "project_slug": "penny", "sha": ghost }),
        )
        .await?;
    assert_eq!(started.status(), StatusCode::ACCEPTED);
    let runs = wait_terminal(&srv, &opus, ghost).await?;
    assert_eq!(runs[0]["state"], "error");
    assert!(
        runs[0]["log_tail"]
            .as_str()
            .is_some_and(|l| l.contains("not available")),
        "{}",
        runs[0]
    );
    Ok(())
}
