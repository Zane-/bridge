//! End-to-end tests for hub-side `bridge_git_push` and `bridge_pr_create`.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use anyhow::{Context, Result};
use bridge_connectors::CommandOutput;
use bridge_core::{AgentRole, DISPATCHED_PROFILE_HEADER, DISPATCHED_SESSION_HEADER};
use bridge_mcp::MCP_SESSION_HEADER;
use bridge_server::AuthConfig;
use reqwest::StatusCode;
use serde_json::{Value, json};

use crate::common::TestServer;

const HEAD_SHA: &str = "11223344556677889900aabbccddeeff11223344";

struct TempRepoDir(std::path::PathBuf);

impl TempRepoDir {
    fn new() -> Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "bridge-git-push-test-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(dir.join(".git"))?;
        Ok(Self(dir))
    }
}

impl Drop for TempRepoDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn ok_out(stdout: impl Into<String>) -> CommandOutput {
    CommandOutput {
        status_code: 0,
        stdout: stdout.into(),
        stderr: String::new(),
    }
}

async fn call_mcp(
    srv: &TestServer,
    token: &str,
    sid: &str,
    profile_header: Option<&str>,
    name: &str,
    args: Value,
) -> Result<(bool, Value)> {
    let mut req = srv
        .client
        .post(srv.url("/mcp"))
        .bearer_auth(token)
        .header(MCP_SESSION_HEADER, sid);
    if let Some(profile) = profile_header {
        req = req
            .header(DISPATCHED_SESSION_HEADER, "1")
            .header(DISPATCHED_PROFILE_HEADER, profile);
    }
    let resp = req
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": { "name": name, "arguments": args }
        }))
        .send()
        .await?;
    let body: Value = resp.json().await?;
    let is_error = body["result"]["isError"].as_bool().unwrap_or(false);
    let text = body["result"]["content"][0]["text"]
        .as_str()
        .context("missing MCP text content")?;
    Ok((is_error, serde_json::from_str(text)?))
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn git_push_enforces_ownership_refspec_safety_and_profile_gate() -> Result<()> {
    let repo_tmp = TempRepoDir::new()?;
    let repo_dir_str = repo_tmp.0.to_string_lossy().to_string();

    let srv = TestServer::spawn(
        AuthConfig::default(),
        vec![
            // 1. Expected-head mismatch check: rev-parse returns HEAD_SHA
            ok_out(format!("{HEAD_SHA}\n")),
            // 2. Successful neon-mac worktree_edit push: rev-parse + git push
            ok_out(format!("{HEAD_SHA}\n")),
            ok_out(String::new()),
            // 3. Admin pushing opus-mac's bridge branch: rev-parse + git push
            ok_out(format!("{HEAD_SHA}\n")),
            ok_out(String::new()),
        ],
    )
    .await?;

    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await?;
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await?;
    srv.post_expect_json(
        "/api/projects",
        Some(&admin),
        json!({
            "slug": "bridge",
            "name": "Bridge",
            "repo": "Zane-/bridge",
            "default_branch": "main",
            "codepaths": [repo_dir_str]
        }),
        StatusCode::OK,
    )
    .await?;

    let neon_sid = srv.mcp_initialize(&neon).await?;
    let admin_sid = srv.mcp_initialize(&admin).await?;

    // Read-only dispatched session MUST be blocked from bridge_git_push.
    let (err, payload) = call_mcp(
        &srv,
        &neon,
        &neon_sid,
        Some("read_review_reply"),
        "bridge_git_push",
        json!({ "project": "bridge", "branch": "bridge/neon-mac/feat" }),
    )
    .await?;
    assert!(err);
    assert_eq!(payload["code"], "forbidden");

    // Non-bridge / main / refspec smuggling must be rejected before invoking git.
    for bad in [
        "main",
        "master",
        "bridge/neon-mac/feat:main",
        "bridge/neon-mac/feat:refs/heads/main",
        "--force",
        "bridge/neon-mac/..bad",
        "bridge/only-two",
    ] {
        let (err, _) = call_mcp(
            &srv,
            &neon,
            &neon_sid,
            Some("worktree_edit"),
            "bridge_git_push",
            json!({ "project": "bridge", "branch": bad }),
        )
        .await?;
        assert!(err, "branch '{bad}' should have been rejected");
    }

    // Cross-agent branch hijack MUST be forbidden for non-admin agents.
    let (err, payload) = call_mcp(
        &srv,
        &neon,
        &neon_sid,
        Some("worktree_edit"),
        "bridge_git_push",
        json!({ "project": "bridge", "branch": "bridge/opus-mac/other" }),
    )
    .await?;
    assert!(err);
    assert_eq!(payload["code"], "forbidden");

    // Wrong expected_head_sha must conflict BEFORE pushing.
    let (err, payload) = call_mcp(
        &srv,
        &neon,
        &neon_sid,
        Some("worktree_edit"),
        "bridge_git_push",
        json!({
            "project": "bridge",
            "branch": "bridge/neon-mac/feat",
            "expected_head_sha": "0".repeat(40),
        }),
    )
    .await?;
    assert!(err);
    assert_eq!(payload["code"], "conflict");

    // Valid worktree_edit push of caller's own branch succeeds with exact non-force refspec.
    let (err, payload) = call_mcp(
        &srv,
        &neon,
        &neon_sid,
        Some("worktree_edit"),
        "bridge_git_push",
        json!({
            "project": "bridge",
            "branch": "bridge/neon-mac/feat",
            "expected_head_sha": HEAD_SHA,
        }),
    )
    .await?;
    assert!(!err, "unexpected push error: {payload}");
    assert_eq!(payload["pushed"], true);
    assert_eq!(payload["branch"], "bridge/neon-mac/feat");
    assert_eq!(payload["head_sha"], HEAD_SHA);
    assert_eq!(payload["remote"], "origin");

    // Admin may push any bridge/<owner>/<name> branch.
    let (err, payload) = call_mcp(
        &srv,
        &admin,
        &admin_sid,
        None,
        "bridge_git_push",
        json!({ "project": "bridge", "branch": "bridge/opus-mac/other" }),
    )
    .await?;
    assert!(!err, "admin push failed: {payload}");
    assert_eq!(payload["branch"], "bridge/opus-mac/other");

    // Verify exact argv recorded by fake runner: no --force, no --no-verify, explicit refspec.
    let calls = srv.gh_runner.calls();
    let push_calls: Vec<_> = calls
        .iter()
        .filter(|c| c.program == "git" && c.args.iter().any(|a| a == "push"))
        .collect();
    assert_eq!(push_calls.len(), 2);
    for cmd in &push_calls {
        assert!(!cmd.args.iter().any(|a| a.contains("force") || a == "-f"));
        assert!(!cmd.args.iter().any(|a| a == "--no-verify"));
        assert!(cmd.args.iter().any(|a| a == "--set-upstream"));
        assert!(cmd.args.iter().any(|a| a == "origin"));
    }
    assert!(
        push_calls[0]
            .args
            .iter()
            .any(|a| a == "refs/heads/bridge/neon-mac/feat:refs/heads/bridge/neon-mac/feat")
    );
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn pr_create_creates_links_item_and_is_idempotent() -> Result<()> {
    let srv = TestServer::spawn(
        AuthConfig::default(),
        vec![
            // Call 1: no open PR yet -> gh pr list []
            ok_out("[]"),
            // gh pr create -> URL
            ok_out("https://github.com/Zane-/bridge/pull/42\n"),
            // gh pr view -> summary JSON
            ok_out(
                json!({
                    "number": 42,
                    "url": "https://github.com/Zane-/bridge/pull/42",
                    "isDraft": false,
                    "headRefOid": HEAD_SHA,
                    "baseRefName": "main",
                    "headRefName": "bridge/neon-mac/search"
                })
                .to_string(),
            ),
            // best-effort sync_github (pr view 42)
            ok_out("not-needed"),
            // Call 2 (idempotent retry): gh pr list returns existing PR #42
            ok_out(
                json!([{
                    "number": 42,
                    "url": "https://github.com/Zane-/bridge/pull/42",
                    "isDraft": false,
                    "headRefOid": HEAD_SHA,
                    "baseRefName": "main",
                    "headRefName": "bridge/neon-mac/search"
                }])
                .to_string(),
            ),
            // best-effort sync_github
            ok_out("not-needed"),
        ],
    )
    .await?;

    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await?;
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await?;
    srv.post_expect_json(
        "/api/projects",
        Some(&admin),
        json!({
            "slug": "bridge",
            "name": "Bridge",
            "repo": "Zane-/bridge",
            "default_branch": "main"
        }),
        StatusCode::OK,
    )
    .await?;

    let item = srv
        .post_expect_json(
            "/api/items",
            Some(&neon),
            json!({
                "project_slug": "bridge",
                "title": "Add search",
                "kind": "task",
                "status": "in_progress"
            }),
            StatusCode::CREATED,
        )
        .await?;
    let item_id = item["id"].as_str().context("item id")?.to_string();
    let neon_sid = srv.mcp_initialize(&neon).await?;

    // Cross-agent head branch must be rejected.
    let (err, payload) = call_mcp(
        &srv,
        &neon,
        &neon_sid,
        Some("worktree_edit"),
        "bridge_pr_create",
        json!({
            "project": "bridge",
            "head": "bridge/opus-mac/stolen",
            "title": "Nope"
        }),
    )
    .await?;
    assert!(err);
    assert_eq!(payload["code"], "forbidden");

    // Read-only dispatched session must be rejected.
    let (err, payload) = call_mcp(
        &srv,
        &neon,
        &neon_sid,
        Some("read_review_reply"),
        "bridge_pr_create",
        json!({
            "project": "bridge",
            "head": "bridge/neon-mac/search",
            "title": "Nope"
        }),
    )
    .await?;
    assert!(err);
    assert_eq!(payload["code"], "forbidden");

    // Create non-draft PR and link it to `item_id`.
    let (err, payload) = call_mcp(
        &srv,
        &neon,
        &neon_sid,
        Some("worktree_edit"),
        "bridge_pr_create",
        json!({
            "project": "bridge",
            "head": "bridge/neon-mac/search",
            "title": "feat(search): global fuzzy search",
            "body": "Author: Antigravity",
            "draft": false,
            "item_id": item_id
        }),
    )
    .await?;
    assert!(!err, "pr create failed: {payload}");
    assert_eq!(payload["pr_number"], 42);
    assert_eq!(payload["created"], true);
    assert_eq!(payload["item_updated"], true);
    assert_eq!(payload["head_sha"], HEAD_SHA);

    // Item should now carry PR #42 and have moved to in_review.
    let updated = srv
        .get_json(&format!("/api/items/{item_id}"), Some(&neon))
        .await?;
    assert_eq!(updated["pr_number"], 42);
    assert_eq!(updated["status"], "in_review");
    assert_eq!(updated["branch"], "bridge/neon-mac/search");
    assert_eq!(updated["head_sha"], HEAD_SHA);

    // Idempotent retry returns existing PR with created=false.
    let (err, retry) = call_mcp(
        &srv,
        &neon,
        &neon_sid,
        Some("worktree_edit"),
        "bridge_pr_create",
        json!({
            "project": "bridge",
            "head": "bridge/neon-mac/search",
            "title": "feat(search): global fuzzy search",
            "draft": false
        }),
    )
    .await?;
    assert!(!err, "idempotent pr create failed: {retry}");
    assert_eq!(retry["pr_number"], 42);
    assert_eq!(retry["created"], false);
    Ok(())
}
