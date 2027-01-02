//! End-to-end tests for default-branch CI watcher, per-repo status/bootstrap exposure,
//! deduped red/recovery `#general` alerts, auto-merge pause on red default branch, and
//! human `merge_pr` approval-card override.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use anyhow::{Context, Result};
use bridge_connectors::CommandOutput;
use bridge_core::{
    AgentRole, CreateItem, DefaultBranchChecks, ItemKind, ItemStatus, Message, MessageSource,
    Priority, ReadMessagesFilter, SYSTEM_AUTHOR_ID, format_timestamp, now_utc,
};
use bridge_server::{AuthConfig, BridgeRuntimeStatus, DiscordBridgeStatus, GitHubBridgeStatus};
use jiff::SignedDuration;
use reqwest::StatusCode;
use serde_json::{Value, json};

use crate::common::TestServer;

const PR_SHA: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";
const MAIN_RED_SHA: &str = "deadbeef00112233445566778899aabbccddeeff";
const MAIN_PENDING_SHA: &str = "11223344556677889900aabbccddeeff00112233";
const MAIN_GREEN_SHA: &str = "cafebabe00112233445566778899aabbccddeeff";
const BETA_GREEN_SHA: &str = "99887766554433221100ffeeddccbbaa99887766";

fn gh_ok(stdout: String) -> CommandOutput {
    CommandOutput {
        status_code: 0,
        stdout,
        stderr: String::new(),
    }
}

fn gh_err(stderr: &str) -> CommandOutput {
    CommandOutput {
        status_code: 1,
        stdout: String::new(),
        stderr: stderr.to_string(),
    }
}

fn pr_state_view(pr_number: u64, head_sha: &str, rollup: &Value) -> CommandOutput {
    gh_ok(
        json!({
            "number": pr_number,
            "state": "OPEN",
            "mergedAt": null,
            "headRefOid": head_sha,
            "isDraft": false,
            "headRefName": format!("bridge/neon-mac/pr-{pr_number}"),
            "body": "Author: Antigravity (gemini-3-pro)",
            "statusCheckRollup": rollup,
        })
        .to_string(),
    )
}

async fn call_mcp(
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
                "jsonrpc": "2.0",
                "id": 9,
                "method": "tools/call",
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

async fn seed_project(
    srv: &TestServer,
    admin: &str,
    slug: &str,
    repo: &str,
    default_branch: &str,
) -> Result<()> {
    srv.post_expect_json(
        "/api/projects",
        Some(admin),
        json!({
            "slug": slug,
            "name": slug,
            "repo": repo,
            "default_branch": default_branch,
        }),
        StatusCode::OK,
    )
    .await?;
    Ok(())
}

async fn general_messages(srv: &TestServer, project_slug: &str) -> Result<Vec<Message>> {
    Ok(srv
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some(project_slug.to_string()),
            channel: Some("general".to_string()),
            limit: Some(100),
            ..ReadMessagesFilter::default()
        })
        .await?)
}

async fn create_approved_merge_card(
    srv: &TestServer,
    requester: &str,
    admin: &str,
    project_slug: &str,
    pr_number: u64,
    head_sha: &str,
) -> Result<String> {
    let created = srv
        .post_expect_json(
            "/api/approvals",
            Some(requester),
            json!({
                "project_slug": project_slug,
                "channel": "general",
                "action_kind": "merge_pr",
                "title": format!("Merge PR #{pr_number}"),
                "target": format!("acme/{project_slug} PR #{pr_number} @ {}", &head_sha[..12]),
            }),
            StatusCode::OK,
        )
        .await?;
    let id = created["id"].as_str().context("approval id")?.to_string();
    srv.post_expect_json(
        &format!("/api/approvals/{id}/decide"),
        Some(admin),
        json!({ "decision": "approve" }),
        StatusCode::OK,
    )
    .await?;
    Ok(id)
}

#[tokio::test]
async fn sync_github_surfaces_per_repo_main_checks_in_status_and_bootstrap_without_bleed()
-> Result<()> {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, admin) = srv.mint_token("admin-user", AgentRole::Admin).await?;
    seed_project(&srv, &admin, "alpha", "acme/alpha", "main").await?;
    seed_project(&srv, &admin, "beta", "acme/beta", "develop").await?;
    seed_project(&srv, &admin, "gamma", "acme/gamma", "main").await?;

    // Sync alpha with failing main CI.
    srv.gh_runner.push(gh_ok("[]".to_string()));
    srv.gh_runner.push_default_branch_checks(
        MAIN_RED_SHA,
        "Break alpha tests (#12)",
        &json!([
            { "name": "cargo-test", "status": "completed", "conclusion": "failure" },
            { "name": "clippy", "status": "completed", "conclusion": "success" },
        ]),
        &json!([]),
    );
    let sync_alpha = srv
        .post_expect_json(
            "/api/github/sync",
            Some(&admin),
            json!({ "project_slug": "alpha" }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(sync_alpha["main_checks"]["branch"], "main");
    assert_eq!(sync_alpha["main_checks"]["sha"], MAIN_RED_SHA);
    assert_eq!(sync_alpha["main_checks"]["status"], "failing");
    assert_eq!(
        sync_alpha["main_checks"]["failed_checks"],
        json!(["cargo-test"])
    );

    // Sync beta with green develop CI.
    srv.gh_runner.push(gh_ok("[]".to_string()));
    srv.gh_runner.push_default_branch_checks(
        BETA_GREEN_SHA,
        "Green beta release (#3)",
        &json!([
            { "name": "build", "status": "completed", "conclusion": "success" },
        ]),
        &json!([]),
    );
    let sync_beta = srv
        .post_expect_json(
            "/api/github/sync",
            Some(&admin),
            json!({ "project_slug": "beta" }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(sync_beta["main_checks"]["branch"], "develop");
    assert_eq!(sync_beta["main_checks"]["status"], "green");

    // GET /api/bridges/status reflects the first repo-backed project (alpha).
    let bridges = srv.get_json("/api/bridges/status", Some(&admin)).await?;
    assert_eq!(bridges["github"]["repo"], "acme/alpha");
    assert_eq!(bridges["github"]["main_checks"]["sha"], MAIN_RED_SHA);
    assert_eq!(bridges["github"]["main_checks"]["status"], "failing");

    // GET /api/bootstrap?project=alpha shows alpha's failing main_checks.
    let boot_alpha = srv
        .get_json("/api/bootstrap?project=alpha", Some(&admin))
        .await?;
    assert_eq!(boot_alpha["bridges"]["github"]["repo"], "acme/alpha");
    assert_eq!(
        boot_alpha["bridges"]["github"]["main_checks"]["status"],
        "failing"
    );
    assert_eq!(
        boot_alpha["bridges"]["github"]["main_checks"]["sha"],
        MAIN_RED_SHA
    );

    // GET /api/bootstrap?project=beta shows beta's green develop checks (no alpha bleed).
    let boot_beta = srv
        .get_json("/api/bootstrap?project=beta", Some(&admin))
        .await?;
    assert_eq!(boot_beta["bridges"]["github"]["repo"], "acme/beta");
    assert_eq!(
        boot_beta["bridges"]["github"]["main_checks"]["branch"],
        "develop"
    );
    assert_eq!(
        boot_beta["bridges"]["github"]["main_checks"]["status"],
        "green"
    );

    // GET /api/bootstrap?project=gamma (never synced) has NO main_checks (no cross-repo bleed).
    let boot_gamma = srv
        .get_json("/api/bootstrap?project=gamma", Some(&admin))
        .await?;
    assert_eq!(boot_gamma["bridges"]["github"]["repo"], "acme/gamma");
    assert!(
        boot_gamma["bridges"]["github"].get("main_checks").is_none()
            || boot_gamma["bridges"]["github"]["main_checks"].is_null(),
        "unsynced repo must not inherit main_checks: {}",
        boot_gamma["bridges"]["github"]
    );

    // Verify beta polled its configured `develop` branch, not hardcoded `main`.
    let commit_calls = srv.gh_runner.commit_api_calls();
    assert!(
        commit_calls
            .iter()
            .any(|c| c.args == ["api", "repos/acme/beta/commits/develop"]),
        "expected beta to poll develop: {commit_calls:?}"
    );
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn red_main_posts_one_deduped_sanitized_alert_and_respects_pause_and_recovery() -> Result<()>
{
    let srv = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, admin) = srv.mint_token("admin-user", AgentRole::Admin).await?;
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await?;
    seed_project(&srv, &admin, "alpha", "acme/alpha", "main").await?;

    // Register neon-mac and record merged breaking PR #41 authored by neon-mac.
    let neon_sid = srv.mcp_initialize(&neon).await?;
    let (err, _) = call_mcp(
        &srv,
        &neon,
        &neon_sid,
        "bridge_register",
        json!({
            "display_name": "Neon",
            "model": "gemini-3-pro",
            "environment": "mac",
        }),
    )
    .await?;
    assert!(!err);
    srv.store
        .create_item(CreateItem {
            project_slug: "alpha".to_string(),
            external_id: None,
            title: "Refactor scheduler".to_string(),
            kind: ItemKind::Pr,
            status: Some(ItemStatus::Merged),
            priority: Priority::P2,
            description: String::new(),
            author_id: "neon-mac".to_string(),
            author_model: Some("gemini-3-pro".to_string()),
            pr_number: Some(41),
            pr_url: Some("https://github.com/acme/alpha/pull/41".to_string()),
            branch: Some("bridge/neon-mac/refactor-scheduler".to_string()),
            head_sha: Some("4141414141414141414141414141414141414141".to_string()),
            checks_status: Some("passing".to_string()),
            is_draft: false,
            is_fork: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            from_github_sync: true,
            allow_checks_event: false,
        })
        .await?;

    // Sync 1: red main with untrusted `@all` and `@opus-mac` inside commit summary and check names.
    srv.gh_runner.push(gh_ok("[]".to_string()));
    srv.gh_runner.push_default_branch_checks(
        MAIN_RED_SHA,
        "Refactor scheduler ping @all and @opus-mac (#41)",
        &json!([
            { "name": "cargo-test @all", "status": "completed", "conclusion": "failure" },
            { "name": "clippy @admin-user", "status": "completed", "conclusion": "timed_out" },
        ]),
        &json!([]),
    );
    srv.post_expect_json(
        "/api/github/sync",
        Some(&admin),
        json!({ "project_slug": "alpha" }),
        StatusCode::OK,
    )
    .await?;

    let msgs1 = general_messages(&srv, "alpha").await?;
    assert_eq!(msgs1.len(), 1, "expected 1 red main alert: {msgs1:?}");
    let alert = &msgs1[0];
    assert_eq!(alert.author_id, SYSTEM_AUTHOR_ID);
    assert_eq!(alert.source, MessageSource::System);
    assert_eq!(
        alert.external_ref.as_deref(),
        Some(format!("main-ci-red:alpha:{MAIN_RED_SHA}").as_str())
    );
    // Only the breaking PR author is mentioned; untrusted @all / @opus-mac / @admin-user are defanged.
    assert_eq!(alert.mentions, vec!["neon-mac".to_string()]);
    assert!(!alert.mentions.contains(&"all".to_string()));
    assert!(alert.body.contains("main"), "{}", alert.body);
    assert!(alert.body.contains("deadbee"), "{}", alert.body);
    assert!(alert.body.contains("PR #41"), "{}", alert.body);
    assert!(alert.body.contains("cargo-test"), "{}", alert.body);
    assert!(alert.body.contains("clippy"), "{}", alert.body);
    assert!(
        alert.body.contains("Auto-merge is paused"),
        "{}",
        alert.body
    );

    // Sync 2: repeated red main on the exact same SHA must NOT post a duplicate alert.
    srv.gh_runner.push(gh_ok("[]".to_string()));
    srv.gh_runner.push_default_branch_checks(
        MAIN_RED_SHA,
        "Refactor scheduler ping @all and @opus-mac (#41)",
        &json!([
            { "name": "cargo-test @all", "status": "completed", "conclusion": "failure" },
        ]),
        &json!([]),
    );
    srv.post_expect_json(
        "/api/github/sync",
        Some(&admin),
        json!({ "project_slug": "alpha" }),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(general_messages(&srv, "alpha").await?.len(), 1);

    // Sync 3: intermediate pending check on fix commit (must NOT post recovery yet).
    srv.gh_runner.push(gh_ok("[]".to_string()));
    srv.gh_runner.push_default_branch_checks(
        MAIN_PENDING_SHA,
        "Fix scheduler (#42)",
        &json!([
            { "name": "cargo-test", "status": "in_progress", "conclusion": null },
        ]),
        &json!([]),
    );
    srv.post_expect_json(
        "/api/github/sync",
        Some(&admin),
        json!({ "project_slug": "alpha" }),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(general_messages(&srv, "alpha").await?.len(), 1);

    // Sync 4: recovery to green main -> posts ONE deduped recovery message with empty mentions.
    srv.gh_runner.push(gh_ok("[]".to_string()));
    srv.gh_runner.push_default_branch_checks(
        MAIN_GREEN_SHA,
        "Fix scheduler (#42)",
        &json!([
            { "name": "cargo-test", "status": "completed", "conclusion": "success" },
        ]),
        &json!([]),
    );
    srv.post_expect_json(
        "/api/github/sync",
        Some(&admin),
        json!({ "project_slug": "alpha" }),
        StatusCode::OK,
    )
    .await?;

    let msgs_after_green = general_messages(&srv, "alpha").await?;
    assert_eq!(msgs_after_green.len(), 2);
    let recovery = &msgs_after_green[1];
    assert_eq!(recovery.author_id, SYSTEM_AUTHOR_ID);
    assert_eq!(recovery.source, MessageSource::System);
    assert_eq!(recovery.mentions, Vec::<String>::new());
    assert_eq!(
        recovery.external_ref.as_deref(),
        Some(format!("main-ci-green:alpha:{MAIN_GREEN_SHA}").as_str())
    );
    assert!(
        recovery.body.contains("cafebab") && recovery.body.contains("auto-merge has resumed"),
        "{}",
        recovery.body
    );

    // Sync 5: repeated green main must NOT post a duplicate recovery message.
    srv.gh_runner.push(gh_ok("[]".to_string()));
    srv.gh_runner.push_default_branch_checks(
        MAIN_GREEN_SHA,
        "Fix scheduler (#42)",
        &json!([
            { "name": "cargo-test", "status": "completed", "conclusion": "success" },
        ]),
        &json!([]),
    );
    srv.post_expect_json(
        "/api/github/sync",
        Some(&admin),
        json!({ "project_slug": "alpha" }),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(general_messages(&srv, "alpha").await?.len(), 2);

    // Sync 6: when global dispatch is paused, a new red main STILL posts to #general so the
    // owner sees it, but with `mentions: []` (no agent ping).
    srv.post_expect_json(
        "/api/dispatch/pause",
        Some(&admin),
        json!({ "paused": true }),
        StatusCode::OK,
    )
    .await?;
    let paused_red_sha = "f00dbabe00112233445566778899aabbccddeeff";
    srv.gh_runner.push(gh_ok("[]".to_string()));
    srv.gh_runner.push_default_branch_checks(
        paused_red_sha,
        "Second breakage (#41)",
        &json!([
            { "name": "integration", "status": "completed", "conclusion": "failure" },
        ]),
        &json!([]),
    );
    srv.post_expect_json(
        "/api/github/sync",
        Some(&admin),
        json!({ "project_slug": "alpha" }),
        StatusCode::OK,
    )
    .await?;

    let msgs_paused = general_messages(&srv, "alpha").await?;
    assert_eq!(msgs_paused.len(), 3);
    let paused_alert = &msgs_paused[2];
    assert_eq!(paused_alert.mentions, Vec::<String>::new());
    assert!(
        paused_alert.body.contains("f00dbab"),
        "{}",
        paused_alert.body
    );
    assert!(
        !paused_alert.body.contains("@neon-mac"),
        "must not @mention while dispatch is paused: {}",
        paused_alert.body
    );

    // Sync 7: unpause global dispatch, disable project dispatch -> still posts without @mention.
    srv.post_expect_json(
        "/api/dispatch/pause",
        Some(&admin),
        json!({ "paused": false }),
        StatusCode::OK,
    )
    .await?;
    let disabled = srv
        .patch_json(
            "/api/dispatch/projects/alpha",
            Some(&admin),
            json!({ "enabled": false }),
        )
        .await?;
    assert_eq!(disabled.status(), StatusCode::OK);
    let proj_disabled_red_sha = "1234567890abcdef1234567890abcdef00001111";
    srv.gh_runner.push(gh_ok("[]".to_string()));
    srv.gh_runner.push_default_branch_checks(
        proj_disabled_red_sha,
        "Third breakage (#41)",
        &json!([
            { "name": "lint", "status": "completed", "conclusion": "failure" },
        ]),
        &json!([]),
    );
    srv.post_expect_json(
        "/api/github/sync",
        Some(&admin),
        json!({ "project_slug": "alpha" }),
        StatusCode::OK,
    )
    .await?;
    let msgs_disabled = general_messages(&srv, "alpha").await?;
    assert_eq!(msgs_disabled.len(), 4);
    assert_eq!(msgs_disabled[3].mentions, Vec::<String>::new());
    assert!(!msgs_disabled[3].body.contains("@neon-mac"));
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn red_main_blocks_auto_merge_allows_human_card_and_resumes_when_green() -> Result<()> {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, admin) = srv.mint_token("admin-user", AgentRole::Admin).await?;
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    seed_project(&srv, &admin, "alpha", "acme/alpha", "main").await?;
    let patched = srv
        .patch_json(
            "/api/dispatch/projects/alpha",
            Some(&admin),
            json!({ "auto_merge": true }),
        )
        .await?;
    assert_eq!(patched.status(), StatusCode::OK);

    let neon_sid = srv.mcp_initialize(&neon).await?;
    let opus_sid = srv.mcp_initialize(&opus).await?;

    // Create two cross-model-approved PRs (#50 for auto-merge, #51 for human fix-PR card).
    for (pr_number, title) in [(50_u64, "Feature PR"), (51_u64, "Fix main CI")] {
        let (err, item) = call_mcp(
            &srv,
            &neon,
            &neon_sid,
            "bridge_item_create",
            json!({
                "project_slug": "alpha",
                "title": title,
                "kind": "pr",
                "status": "in_review",
                "pr_number": pr_number,
                "head_sha": PR_SHA,
                "author_model": "gemini-3-pro",
                "checks_status": "passing",
            }),
        )
        .await?;
        assert!(!err, "create PR #{pr_number}: {item}");
        let item_id = item["id"].as_str().context("item id")?.to_string();
        let (err, rev) = call_mcp(
            &srv,
            &opus,
            &opus_sid,
            "bridge_review_submit",
            json!({
                "item_id": item_id,
                "head_sha": PR_SHA,
                "verdict": "approved",
                "summary": "LGTM",
                "reviewer_model": "claude-opus-5-5",
            }),
        )
        .await?;
        assert!(!err, "approve PR #{pr_number}: {rev}");
    }

    let open_pr_entry = |pr_number: u64, title: &str| {
        json!({
            "number": pr_number,
            "title": title,
            "url": format!("https://github.com/acme/alpha/pull/{pr_number}"),
            "headRefName": format!("bridge/neon-mac/pr-{pr_number}"),
            "headRefOid": PR_SHA,
            "isDraft": false,
            "body": "Author: Antigravity (gemini-3-pro)",
            "statusCheckRollup": [
                { "__typename": "CheckRun", "name": "ci", "status": "COMPLETED", "conclusion": "SUCCESS" }
            ],
            "comments": [],
            "reviews": [],
        })
    };

    // Sync observes red main CI (cached fresh for 60s) while PRs #50 and #51 stay open.
    srv.gh_runner.push(gh_ok(
        json!([
            open_pr_entry(50, "Feature PR"),
            open_pr_entry(51, "Fix main CI"),
        ])
        .to_string(),
    ));
    srv.gh_runner.push_default_branch_checks(
        MAIN_RED_SHA,
        "Breaking commit (#49)",
        &json!([
            { "name": "cargo-nextest", "status": "completed", "conclusion": "failure" },
        ]),
        &json!([]),
    );
    srv.post_expect_json(
        "/api/github/sync",
        Some(&admin),
        json!({ "project_slug": "alpha" }),
        StatusCode::OK,
    )
    .await?;
    let commit_calls_after_sync = srv.gh_runner.commit_api_calls().len();
    assert_eq!(commit_calls_after_sync, 3);

    let green_rollup = json!([
        { "__typename": "CheckRun", "name": "ci", "status": "COMPLETED", "conclusion": "SUCCESS" }
    ]);

    // 1. Auto-merge on PR #50 is blocked by red main (and reuses the fresh <60s cache!).
    srv.gh_runner.push(pr_state_view(50, PR_SHA, &green_rollup));
    let (is_err, body) = call_mcp(
        &srv,
        &neon,
        &neon_sid,
        "bridge_pr_merge",
        json!({ "project_slug": "alpha", "pr_number": 50, "head_sha": PR_SHA }),
    )
    .await?;
    assert!(is_err, "red main must pause auto-merge: {body}");
    let text = body.to_string();
    assert!(text.contains("main") && text.contains("deadbee"), "{text}");
    assert!(text.contains("cargo-nextest"), "{text}");
    assert_eq!(
        srv.gh_runner.commit_api_calls().len(),
        commit_calls_after_sync,
        "fresh <60s cache should avoid re-polling GitHub"
    );

    // 2. Even if cache ages past 60s and GitHub API returns a transient error, cached Failed
    //    must STILL pause auto-merge (cannot bypass red-main protection on transient error).
    let _ = srv.state.bridges.record_github_main_checks(
        "acme/alpha",
        Some(DefaultBranchChecks {
            branch: "main".to_string(),
            sha: MAIN_RED_SHA.to_string(),
            status: "failing".to_string(),
            failed_checks: vec!["cargo-nextest".to_string()],
            commit_summary: Some("Breaking commit (#49)".to_string()),
            checked_at: Some(format_timestamp(now_utc() - SignedDuration::from_secs(120))),
        }),
    );
    srv.gh_runner.push(pr_state_view(50, PR_SHA, &green_rollup));
    srv.gh_runner
        .push_commit_api(gh_err("HTTP 502 Bad Gateway"));
    let (is_err, body) = call_mcp(
        &srv,
        &neon,
        &neon_sid,
        "bridge_pr_merge",
        json!({ "project_slug": "alpha", "pr_number": 50, "head_sha": PR_SHA }),
    )
    .await?;
    assert!(
        is_err && body.to_string().contains("auto-merge paused"),
        "transient GitHub API error must not bypass red-main pause: {body}"
    );

    // 3. Human-approved `merge_pr` card on fix PR #51 STILL succeeds while main is red!
    let card_id = create_approved_merge_card(&srv, &neon, &admin, "alpha", 51, PR_SHA).await?;
    srv.gh_runner.push(pr_state_view(51, PR_SHA, &green_rollup));
    srv.gh_runner.push(pr_state_view(51, PR_SHA, &green_rollup));
    srv.gh_runner.push(gh_ok(String::new()));
    srv.gh_runner.push(gh_ok("[]".to_string()));
    let (is_err, merged_fix) = call_mcp(
        &srv,
        &neon,
        &neon_sid,
        "bridge_pr_merge",
        json!({
            "approval_id": card_id,
            "project_slug": "alpha",
            "pr_number": 51,
            "head_sha": PR_SHA,
        }),
    )
    .await?;
    assert!(
        !is_err,
        "approved human merge_pr card must merge even while main is red: {merged_fix}"
    );
    assert_eq!(merged_fix["merged"], true);

    // 4. Sync observes main turned green -> recovery message posted and auto-merge resumes!
    //    PR #50 is still open; PR #51 was just merged via the human card.
    srv.gh_runner
        .push(gh_ok(json!([open_pr_entry(50, "Feature PR")]).to_string()));
    srv.gh_runner.push(gh_ok(
        json!([{
            "number": 51,
            "mergedAt": "2026-12-30T22:50:00Z",
            "headRefOid": PR_SHA,
        }])
        .to_string(),
    ));
    srv.gh_runner.push_default_branch_checks(
        MAIN_GREEN_SHA,
        "Fix main CI (#51)",
        &json!([
            { "name": "cargo-nextest", "status": "completed", "conclusion": "success" },
        ]),
        &json!([]),
    );
    srv.post_expect_json(
        "/api/github/sync",
        Some(&admin),
        json!({ "project_slug": "alpha" }),
        StatusCode::OK,
    )
    .await?;

    let msgs = general_messages(&srv, "alpha").await?;
    assert!(
        msgs.iter().any(|m| {
            m.external_ref.as_deref()
                == Some(format!("main-ci-green:alpha:{MAIN_GREEN_SHA}").as_str())
                && m.body.contains("auto-merge has resumed")
        }),
        "expected recovery message in #general: {msgs:?}"
    );

    srv.gh_runner.push(pr_state_view(50, PR_SHA, &green_rollup));
    srv.gh_runner.push(pr_state_view(50, PR_SHA, &green_rollup));
    srv.gh_runner.push(gh_ok(String::new()));
    srv.gh_runner.push(gh_ok("[]".to_string()));
    let (is_err, merged_auto) = call_mcp(
        &srv,
        &neon,
        &neon_sid,
        "bridge_pr_merge",
        json!({ "project_slug": "alpha", "pr_number": 50, "head_sha": PR_SHA }),
    )
    .await?;
    assert!(
        !is_err,
        "auto-merge must resume once main turns green: {merged_auto}"
    );
    assert_eq!(merged_auto["merged"], true);
    assert_eq!(merged_auto["auto_merge"], true);
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn auto_merge_recovery_poll_after_cache_expiry_posts_main_ci_recovered() -> Result<()> {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, admin) = srv.mint_token("admin-user", AgentRole::Admin).await?;
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    seed_project(&srv, &admin, "alpha", "acme/alpha", "main").await?;
    let patched = srv
        .patch_json(
            "/api/dispatch/projects/alpha",
            Some(&admin),
            json!({ "auto_merge": true }),
        )
        .await?;
    assert_eq!(patched.status(), StatusCode::OK);

    let neon_sid = srv.mcp_initialize(&neon).await?;
    let opus_sid = srv.mcp_initialize(&opus).await?;

    let (err, item) = call_mcp(
        &srv,
        &neon,
        &neon_sid,
        "bridge_item_create",
        json!({
            "project_slug": "alpha",
            "title": "Ready PR after main recovery",
            "kind": "pr",
            "status": "in_review",
            "pr_number": 60,
            "head_sha": PR_SHA,
            "author_model": "gemini-3-pro",
            "checks_status": "passing",
        }),
    )
    .await?;
    assert!(!err, "create PR #60: {item}");
    let item_id = item["id"].as_str().context("item id")?.to_string();
    let (err, rev) = call_mcp(
        &srv,
        &opus,
        &opus_sid,
        "bridge_review_submit",
        json!({
            "item_id": item_id,
            "head_sha": PR_SHA,
            "verdict": "approved",
            "summary": "LGTM",
            "reviewer_model": "claude-opus-5-5",
        }),
    )
    .await?;
    assert!(!err, "approve PR #60: {rev}");

    let open_pr_60 = json!({
        "number": 60,
        "title": "Ready PR after main recovery",
        "url": "https://github.com/acme/alpha/pull/60",
        "headRefName": "bridge/neon-mac/pr-60",
        "headRefOid": PR_SHA,
        "isDraft": false,
        "body": "Author: Antigravity (gemini-3-pro)",
        "statusCheckRollup": [
            { "__typename": "CheckRun", "name": "ci", "status": "COMPLETED", "conclusion": "SUCCESS" }
        ],
        "comments": [],
        "reviews": [],
    });

    // 1. Initial sync observes red main and posts [Main CI Failed].
    srv.gh_runner
        .push(gh_ok(json!([open_pr_60.clone()]).to_string()));
    srv.gh_runner.push_default_branch_checks(
        MAIN_RED_SHA,
        "Break main (#59)",
        &json!([
            { "name": "cargo-test", "status": "completed", "conclusion": "failure" },
        ]),
        &json!([]),
    );
    srv.post_expect_json(
        "/api/github/sync",
        Some(&admin),
        json!({ "project_slug": "alpha" }),
        StatusCode::OK,
    )
    .await?;
    let msgs_red = general_messages(&srv, "alpha").await?;
    assert_eq!(msgs_red.len(), 1);
    assert!(msgs_red[0].body.contains("[Main CI Failed]"));

    // 2. Age the cached red main snapshot past the 60s TTL so `bridge_pr_merge` must re-poll.
    let _ = srv.state.bridges.record_github_main_checks(
        "acme/alpha",
        Some(DefaultBranchChecks {
            branch: "main".to_string(),
            sha: MAIN_RED_SHA.to_string(),
            status: "failing".to_string(),
            failed_checks: vec!["cargo-test".to_string()],
            commit_summary: Some("Break main (#59)".to_string()),
            checked_at: Some(format_timestamp(now_utc() - SignedDuration::from_secs(120))),
        }),
    );

    // 3. `bridge_pr_merge` polls `default_branch_checks_status`, observes recovery to green,
    //    merges PR #60, and MUST post `[Main CI Recovered]` (even when post-merge sync's
    //    commit-status poll fails transiently).
    let green_rollup = json!([
        { "__typename": "CheckRun", "name": "ci", "status": "COMPLETED", "conclusion": "SUCCESS" }
    ]);
    let merged_pr_60_view = json!({
        "number": 60,
        "title": "Ready PR after main recovery",
        "url": "https://github.com/acme/alpha/pull/60",
        "headRefName": "bridge/neon-mac/pr-60",
        "headRefOid": PR_SHA,
        "isDraft": false,
        "body": "Author: Antigravity (gemini-3-pro)",
        "statusCheckRollup": green_rollup,
        "comments": [],
        "reviews": [],
        "state": "MERGED",
        "mergedAt": "2026-12-30T23:05:00Z",
    });
    srv.gh_runner.push(pr_state_view(60, PR_SHA, &green_rollup));
    srv.gh_runner.push_default_branch_checks(
        MAIN_GREEN_SHA,
        "Fix main (#59)",
        &json!([
            { "name": "cargo-test", "status": "completed", "conclusion": "success" },
        ]),
        &json!([]),
    );
    srv.gh_runner.push(pr_state_view(60, PR_SHA, &green_rollup));
    srv.gh_runner.push(gh_ok(String::new()));
    srv.gh_runner.push(gh_ok(merged_pr_60_view.to_string()));
    srv.gh_runner
        .push_commit_api(gh_err("HTTP 503 post-merge transient"));

    let (is_err, merged) = call_mcp(
        &srv,
        &neon,
        &neon_sid,
        "bridge_pr_merge",
        json!({ "project_slug": "alpha", "pr_number": 60, "head_sha": PR_SHA }),
    )
    .await?;
    assert!(
        !is_err,
        "auto-merge must succeed after green recovery poll: {merged}"
    );
    assert_eq!(merged["merged"], true);
    assert_eq!(merged["auto_merge"], true);

    let msgs_recovered = general_messages(&srv, "alpha").await?;
    assert_eq!(
        msgs_recovered.len(),
        2,
        "expected [Main CI Recovered] posted directly by recovery poll: {msgs_recovered:?}"
    );
    let recovery = &msgs_recovered[1];
    assert_eq!(recovery.author_id, SYSTEM_AUTHOR_ID);
    assert_eq!(recovery.source, MessageSource::System);
    assert_eq!(recovery.mentions, Vec::<String>::new());
    assert_eq!(
        recovery.external_ref.as_deref(),
        Some(format!("main-ci-green:alpha:{MAIN_GREEN_SHA}").as_str())
    );
    assert!(
        recovery.body.contains("[Main CI Recovered]")
            && recovery.body.contains("cafebab")
            && recovery.body.contains("auto-merge has resumed"),
        "{}",
        recovery.body
    );

    // 4. Subsequent sync observing the same green SHA must not duplicate [Main CI Recovered].
    srv.gh_runner.push(gh_ok("[]".to_string()));
    srv.gh_runner.push_default_branch_checks(
        MAIN_GREEN_SHA,
        "Fix main (#59)",
        &json!([
            { "name": "cargo-test", "status": "completed", "conclusion": "success" },
        ]),
        &json!([]),
    );
    srv.post_expect_json(
        "/api/github/sync",
        Some(&admin),
        json!({ "project_slug": "alpha" }),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(general_messages(&srv, "alpha").await?.len(), 2);
    Ok(())
}

async fn spawn_with_default_repo(default_repo: Option<&str>) -> Result<TestServer> {
    let repo = default_repo.map(ToString::to_string);
    TestServer::spawn_with(AuthConfig::fail_closed(), Vec::new(), move |mut s| {
        s.bridges = BridgeRuntimeStatus::new(
            GitHubBridgeStatus {
                enabled: true,
                connected: true,
                repo,
                last_sync_at: None,
                error: None,
                main_checks: None,
            },
            DiscordBridgeStatus::default(),
        );
        s
    })
    .await
}

async fn sync_failing_alpha_and_seed_notes(srv: &TestServer, admin: &str) -> Result<()> {
    seed_project(srv, admin, "alpha", "acme/alpha", "main").await?;
    srv.post_expect_json(
        "/api/projects",
        Some(admin),
        json!({ "slug": "notes", "name": "Notes" }),
        StatusCode::OK,
    )
    .await?;
    srv.gh_runner.push(gh_ok("[]".to_string()));
    srv.gh_runner.push_default_branch_checks(
        MAIN_RED_SHA,
        "Break alpha (#12)",
        &json!([
            { "name": "cargo-test", "status": "completed", "conclusion": "failure" },
        ]),
        &json!([]),
    );
    srv.post_expect_json(
        "/api/github/sync",
        Some(admin),
        json!({ "project_slug": "alpha" }),
        StatusCode::OK,
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn repoless_project_bootstrap_never_inherits_failing_main_checks_from_other_project()
-> Result<()> {
    // (a) No startup default_repo: failing `alpha` must never bleed `main_checks` onto `notes`.
    let srv_no_default = spawn_with_default_repo(None).await?;
    let (_, admin) = srv_no_default
        .mint_token("admin-user", AgentRole::Admin)
        .await?;
    sync_failing_alpha_and_seed_notes(&srv_no_default, &admin).await?;

    let boot_alpha = srv_no_default
        .get_json("/api/bootstrap?project=alpha", Some(&admin))
        .await?;
    assert_eq!(
        boot_alpha["bridges"]["github"]["main_checks"]["status"],
        "failing"
    );
    assert_eq!(
        boot_alpha["bridges"]["github"]["main_checks"]["sha"],
        MAIN_RED_SHA
    );

    let boot_notes = srv_no_default
        .get_json("/api/bootstrap?project=notes", Some(&admin))
        .await?;
    assert!(
        boot_notes["bridges"]["github"].get("main_checks").is_none()
            || boot_notes["bridges"]["github"]["main_checks"].is_null(),
        "repo-less project must not inherit failing main_checks: {}",
        boot_notes["bridges"]["github"]
    );

    // (b) Startup default_repo configured: failing `alpha` still must not bleed onto `notes`.
    let srv_with_default = spawn_with_default_repo(Some("acme/default")).await?;
    let (_, admin_def) = srv_with_default
        .mint_token("admin-user", AgentRole::Admin)
        .await?;
    sync_failing_alpha_and_seed_notes(&srv_with_default, &admin_def).await?;

    let boot_notes_def = srv_with_default
        .get_json("/api/bootstrap?project=notes", Some(&admin_def))
        .await?;
    assert_eq!(boot_notes_def["bridges"]["github"]["repo"], "acme/default");
    assert!(
        boot_notes_def["bridges"]["github"]
            .get("main_checks")
            .is_none()
            || boot_notes_def["bridges"]["github"]["main_checks"].is_null(),
        "repo-less project must resolve startup default_repo without alpha bleed: {}",
        boot_notes_def["bridges"]["github"]
    );
    Ok(())
}
