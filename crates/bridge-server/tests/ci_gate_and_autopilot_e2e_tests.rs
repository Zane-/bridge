//! End-to-end tests for fail-closed live CI auto-merge gating, `ChecksFailed`/`ChecksPassed`
//! autopilot triggers, `AutopilotAction::AutoMerge`, built-in `[CI Failed]` / `[Ready to Merge]`
//! wakeups, and `pr_checks_changed` SSE isolation.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use std::future::Future;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use bridge_connectors::CommandOutput;
use bridge_core::{
    AUTOPILOT_WORK_EXTERNAL_REF_PREFIX, AgentRole, CreateToken, HubEvent, MemberRole, Message,
    MessageSource, ReadMessagesFilter, SYSTEM_AUTHOR_ID,
};
use bridge_dispatch::is_bridge_system_work_wakeup;
use bridge_server::AuthConfig;
use bridge_server::autopilots::run_autopilot_worker;
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::common::TestServer;

const SHA_A: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";
const SHA_B: &str = "b2c3d4e5f60718293a4b5c6d7e8f901234567890";
const SHA_C: &str = "c3d4e5f60718293a4b5c6d7e8f901234567890ab";

fn gh_ok(stdout: String) -> CommandOutput {
    CommandOutput {
        status_code: 0,
        stdout,
        stderr: String::new(),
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

fn pr_sync_view(pr_number: u64, title: &str, head_sha: &str, rollup: &Value) -> CommandOutput {
    gh_ok(
        json!({
            "number": pr_number,
            "title": title,
            "url": format!("https://github.com/acme/demo/pull/{pr_number}"),
            "headRefName": format!("bridge/neon-mac/pr-{pr_number}"),
            "headRefOid": head_sha,
            "isDraft": false,
            "isCrossRepository": false,
            "state": "OPEN",
            "mergedAt": null,
            "body": "Author: Antigravity (gemini-3-pro)",
            "statusCheckRollup": rollup,
            "comments": [],
            "reviews": [],
        })
        .to_string(),
    )
}

fn pr_sync_view_with_fork(
    pr_number: u64,
    title: &str,
    head_branch: &str,
    head_sha: &str,
    rollup: &Value,
    is_cross_repo: Option<bool>,
) -> CommandOutput {
    let mut obj = json!({
        "number": pr_number,
        "title": title,
        "url": format!("https://github.com/acme/demo/pull/{pr_number}"),
        "headRefName": head_branch,
        "headRefOid": head_sha,
        "isDraft": false,
        "state": "OPEN",
        "mergedAt": null,
        "body": "Author: Antigravity (gemini-3-pro)",
        "statusCheckRollup": rollup,
        "comments": [],
        "reviews": [],
    });
    if let Some(cross) = is_cross_repo {
        obj["isCrossRepository"] = json!(cross);
    }
    gh_ok(obj.to_string())
}

fn pr_merged_sync_view(pr_number: u64, title: &str, head_sha: &str) -> CommandOutput {
    gh_ok(
        json!({
            "number": pr_number,
            "title": title,
            "url": format!("https://github.com/acme/demo/pull/{pr_number}"),
            "headRefName": format!("bridge/neon-mac/pr-{pr_number}"),
            "headRefOid": head_sha,
            "isDraft": false,
            "isCrossRepository": false,
            "state": "MERGED",
            "mergedAt": "2026-12-30T14:00:00Z",
            "body": "Author: Antigravity (gemini-3-pro)",
            "statusCheckRollup": [
                {"__typename": "CheckRun", "name": "ci", "status": "COMPLETED", "conclusion": "SUCCESS"}
            ],
            "comments": [],
            "reviews": [],
        })
        .to_string(),
    )
}

async fn seed_project(srv: &TestServer, admin: &str, slug: &str, repo: &str) -> Result<()> {
    srv.post_expect_json(
        "/api/projects",
        Some(admin),
        json!({
            "slug": slug,
            "name": slug,
            "repo": repo,
            "default_branch": "main",
            "goal": "Demo workspace",
        }),
        StatusCode::OK,
    )
    .await?;
    Ok(())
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

async fn poll_until<T, F, Fut>(label: &str, mut f: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<Option<T>>>,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if let Some(val) = f().await? {
            return Ok(val);
        }
        if tokio::time::Instant::now() >= deadline {
            bail!("timed out waiting for {label}");
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

async fn read_channel_messages(
    srv: &TestServer,
    project: &str,
    channel: &str,
) -> Result<Vec<Message>> {
    Ok(srv
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some(project.to_string()),
            channel: Some(channel.to_string()),
            limit: Some(50),
            ..Default::default()
        })
        .await?)
}

fn spawn_autopilots(srv: &TestServer) -> (watch::Sender<bool>, tokio::task::JoinHandle<()>) {
    let (tx, rx) = watch::channel(false);
    let handle = tokio::spawn(run_autopilot_worker(srv.state.clone(), rx));
    (tx, handle)
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn bridge_pr_merge_enforces_fail_closed_live_ci_checks() -> Result<()> {
    let srv = TestServer::spawn(AuthConfig::default(), Vec::new()).await?;
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await?;
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    seed_project(&srv, &admin, "demo", "acme/demo").await?;
    let neon_sid = srv.mcp_initialize(&neon).await?;
    let opus_sid = srv.mcp_initialize(&opus).await?;

    // Turn on project auto-merge.
    let patched = srv
        .patch_json(
            "/api/dispatch/projects/demo",
            Some(&admin),
            json!({ "auto_merge": true }),
        )
        .await?;
    assert_eq!(patched.status(), StatusCode::OK);

    // Seed an earlier PR with observed CI checks so `project_has_observed_ci_checks("demo")` is true.
    let (err, observed) = call_mcp(
        &srv,
        &neon,
        &neon_sid,
        "bridge_item_create",
        json!({
            "project_slug": "demo",
            "title": "Earlier CI PR",
            "kind": "pr",
            "status": "in_review",
            "pr_number": 9,
            "head_sha": SHA_B,
            "checks_status": "passing",
            "author_model": "gemini-3-pro",
        }),
    )
    .await?;
    assert!(!err, "seed observed PR: {observed}");

    // Create target PR #10 (cached `checks_status` omitted / unknown) and approve cross-model.
    let (err, item) = call_mcp(
        &srv,
        &neon,
        &neon_sid,
        "bridge_item_create",
        json!({
            "project_slug": "demo",
            "title": "Live CI gated PR",
            "kind": "pr",
            "status": "in_review",
            "pr_number": 10,
            "head_sha": SHA_A,
            "author_model": "gemini-3-pro",
        }),
    )
    .await?;
    assert!(!err, "create PR #10: {item}");
    let item_id = item["id"].as_str().context("item id")?.to_string();

    let (err, rev) = call_mcp(
        &srv,
        &opus,
        &opus_sid,
        "bridge_review_submit",
        json!({
            "item_id": item_id,
            "head_sha": SHA_A,
            "verdict": "approved",
            "summary": "LGTM",
            "reviewer_model": "claude-opus-5-5",
        }),
    )
    .await?;
    assert!(!err, "approve PR #10: {rev}");

    let merge_args = json!({ "project_slug": "demo", "pr_number": 10, "head_sha": SHA_A });

    // 1. Live PENDING check -> rejected before merge.
    srv.gh_runner.push(pr_state_view(
        10,
        SHA_A,
        &json!([{"__typename": "CheckRun", "name": "ci", "status": "IN_PROGRESS", "conclusion": null}]),
    ));
    let (err, body) = call_mcp(
        &srv,
        &neon,
        &neon_sid,
        "bridge_pr_merge",
        merge_args.clone(),
    )
    .await?;
    assert!(
        err && body
            .to_string()
            .contains("live GitHub checks are still running"),
        "expected pending rejection: {body}"
    );

    // 2. Live FAILURE check -> rejected before merge.
    srv.gh_runner.push(pr_state_view(
        10,
        SHA_A,
        &json!([{"__typename": "CheckRun", "name": "ci", "status": "COMPLETED", "conclusion": "FAILURE"}]),
    ));
    let (err, body) = call_mcp(
        &srv,
        &neon,
        &neon_sid,
        "bridge_pr_merge",
        merge_args.clone(),
    )
    .await?;
    assert!(
        err && body
            .to_string()
            .contains("live GitHub checks are not green"),
        "expected failure rejection: {body}"
    );

    // 3. Empty `statusCheckRollup` on a repo with observed CI checks -> fail closed!
    srv.gh_runner.push(pr_state_view(10, SHA_A, &json!([])));
    let (err, body) = call_mcp(
        &srv,
        &neon,
        &neon_sid,
        "bridge_pr_merge",
        merge_args.clone(),
    )
    .await?;
    assert!(
        err && body.to_string().contains("have not reported green yet"),
        "expected fail-closed empty rollup rejection: {body}"
    );
    assert!(
        !srv.gh_runner
            .calls()
            .iter()
            .any(|c| c.args.get(1).map(String::as_str) == Some("merge")),
        "gh pr merge must never run while live CI is not green"
    );

    // 4. Live SUCCESS check -> succeeds, runs pinned merge, posts audit in `#merges`.
    let green_rollup = json!([
        {"__typename": "CheckRun", "name": "ci", "status": "COMPLETED", "conclusion": "SUCCESS"}
    ]);
    srv.gh_runner.push(pr_state_view(10, SHA_A, &green_rollup));
    srv.gh_runner.push(pr_state_view(10, SHA_A, &green_rollup));
    srv.gh_runner.push(gh_ok(String::new()));
    let (err, merged) = call_mcp(&srv, &neon, &neon_sid, "bridge_pr_merge", merge_args).await?;
    assert!(!err, "expected live green auto-merge to succeed: {merged}");
    assert_eq!(merged["merged"], true);
    assert_eq!(merged["auto_merge"], true);

    let merge_call = srv
        .gh_runner
        .calls()
        .into_iter()
        .find(|c| c.args.get(1).map(String::as_str) == Some("merge"))
        .context("gh pr merge was not called")?;
    assert!(
        merge_call
            .args
            .windows(2)
            .any(|w| w[0] == "--match-head-commit" && w[1] == SHA_A)
    );
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn github_sync_ci_failure_fires_builtin_wakeup_and_custom_rule_with_check_details()
-> Result<()> {
    let srv = TestServer::spawn(AuthConfig::default(), Vec::new()).await?;
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await?;
    seed_project(&srv, &admin, "demo", "acme/demo").await?;

    let (shutdown_tx, worker) = spawn_autopilots(&srv);

    // Part A: No `ChecksFailed` autopilot rule -> built-in deduped `[CI Failed]` wakeup.
    let pending_rollup = json!([
        {"__typename": "CheckRun", "name": "unit-tests", "status": "IN_PROGRESS", "conclusion": null}
    ]);
    srv.gh_runner
        .push(pr_sync_view(11, "Fix parser", SHA_A, &pending_rollup));
    let sync1 = srv
        .post_expect_json(
            "/api/github/sync",
            Some(&admin),
            json!({ "project_slug": "demo", "pr_numbers": [11] }),
            StatusCode::OK,
        )
        .await?;
    let item11_id = sync1["item_ids"][0]
        .as_str()
        .context("item 11 id")?
        .to_string();

    // Pending checks must not wake the author.
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        read_channel_messages(&srv, "demo", &format!("item:{item11_id}")).await?,
        Vec::new()
    );

    // Transition to failing: stub sync view + failed_checks view + job log.
    let failed_rollup = json!([
        {
            "__typename": "CheckRun",
            "name": "unit-tests",
            "status": "COMPLETED",
            "conclusion": "FAILURE",
            "detailsUrl": "https://github.com/acme/demo/actions/runs/55/job/99"
        }
    ]);
    let failed_checks_view = json!({
        "headRefOid": SHA_A,
        "statusCheckRollup": failed_rollup.clone(),
    });
    let job_log = "2026-12-30T10:00:00.0000000Z running tests\n\
                   2026-12-30T10:00:01.0000000Z leaked ghp_abcdefghijklmnopqrstuvwxyz0123456789\n\
                   2026-12-30T10:00:02.0000000Z ping @all assertion failed: 2 != 3\n\
                   2026-12-30T10:00:03.0000000Z ##[error]Process completed with exit code 101.\n";
    srv.gh_runner
        .push(pr_sync_view(11, "Fix parser", SHA_A, &failed_rollup));
    srv.gh_runner.push(gh_ok(failed_checks_view.to_string()));
    srv.gh_runner.push(gh_ok(job_log.to_string()));

    srv.post_expect_json(
        "/api/github/sync",
        Some(&admin),
        json!({ "project_slug": "demo", "pr_numbers": [11] }),
        StatusCode::OK,
    )
    .await?;

    let item11_ch = format!("item:{item11_id}");
    let msgs = poll_until("built-in [CI Failed] wakeup", || async {
        let msgs = read_channel_messages(&srv, "demo", &item11_ch).await?;
        Ok((!msgs.is_empty()).then_some(msgs))
    })
    .await?;
    assert_eq!(msgs.len(), 1);
    let wake = &msgs[0];
    assert_eq!(wake.source, MessageSource::System);
    assert_eq!(wake.author_id, SYSTEM_AUTHOR_ID);
    assert_eq!(wake.mentions, vec!["neon-mac".to_string()]);
    assert!(wake.body.contains("[CI Failed] PR #11"), "{}", wake.body);
    assert!(wake.body.contains("unit-tests (FAILURE)"), "{}", wake.body);
    assert!(
        wake.body
            .contains("https://github.com/acme/demo/actions/runs/55/job/99"),
        "{}",
        wake.body
    );
    assert!(wake.body.contains("exit code 101"), "{}", wake.body);
    assert!(
        !wake.body.contains("ghp_abcdefghij"),
        "secret must be redacted"
    );
    assert!(
        !wake.mentions.contains(&"all".to_string()),
        "@all must be defanged"
    );
    assert_eq!(
        wake.external_ref.as_deref(),
        Some(
            format!("{AUTOPILOT_WORK_EXTERNAL_REF_PREFIX}builtin:cfail:{item11_id}:{SHA_A}")
                .as_str()
        )
    );
    assert!(is_bridge_system_work_wakeup(wake));

    // Repeated sync with the same failure must NOT duplicate the wakeup or re-fetch logs.
    let calls_before = srv.gh_runner.calls().len();
    srv.gh_runner
        .push(pr_sync_view(11, "Fix parser", SHA_A, &failed_rollup));
    srv.post_expect_json(
        "/api/github/sync",
        Some(&admin),
        json!({ "project_slug": "demo", "pr_numbers": [11] }),
        StatusCode::OK,
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        read_channel_messages(&srv, "demo", &item11_ch).await?.len(),
        1
    );
    assert_eq!(srv.gh_runner.calls().len(), calls_before + 1);

    // Part B: Enabled `ChecksFailed` autopilot rule fires with failed check details and suppresses built-in wakeup.
    let rule = srv
        .post_expect_json(
            "/api/autopilots",
            Some(&admin),
            json!({
                "project_slug": "demo",
                "name": "Wake author on CI failure",
                "trigger": "checks_failed",
                "action": "post_wakeup",
                "target_agent": "author",
                "channel": "item",
                "cooldown_secs": 30,
            }),
            StatusCode::CREATED,
        )
        .await?;
    let rule_id = rule["id"].as_str().context("rule id")?.to_string();

    let failed_checks_view_12 = json!({
        "headRefOid": SHA_B,
        "statusCheckRollup": failed_rollup.clone(),
    });
    srv.gh_runner
        .push(pr_sync_view(12, "Rule failure test", SHA_B, &failed_rollup));
    srv.gh_runner.push(gh_ok(failed_checks_view_12.to_string()));
    srv.gh_runner
        .push(gh_ok("##[error]clippy failed on src/lib.rs\n".to_string()));

    let sync12 = srv
        .post_expect_json(
            "/api/github/sync",
            Some(&admin),
            json!({ "project_slug": "demo", "pr_numbers": [12] }),
            StatusCode::OK,
        )
        .await?;
    let item12_id = sync12["item_ids"][0]
        .as_str()
        .context("item 12 id")?
        .to_string();
    let item12_ch = format!("item:{item12_id}");

    let msgs12 = poll_until("ChecksFailed rule wakeup", || async {
        let msgs = read_channel_messages(&srv, "demo", &item12_ch).await?;
        Ok((!msgs.is_empty()).then_some(msgs))
    })
    .await?;
    assert_eq!(msgs12.len(), 1);
    assert!(
        msgs12[0]
            .body
            .contains("[Autopilot: Wake author on CI failure]")
    );
    assert!(msgs12[0].body.contains("unit-tests (FAILURE)"));
    assert!(msgs12[0].body.contains("clippy failed on src/lib.rs"));
    assert_eq!(
        msgs12[0].external_ref.as_deref(),
        Some(
            format!("{AUTOPILOT_WORK_EXTERNAL_REF_PREFIX}{rule_id}:cfail:{item12_id}:{SHA_B}")
                .as_str()
        )
    );
    assert!(is_bridge_system_work_wakeup(&msgs12[0]));

    let runs = srv
        .get_json(&format!("/api/autopilots/{rule_id}/runs"), Some(&admin))
        .await?;
    let runs_arr = runs.as_array().context("runs array")?;
    assert_eq!(runs_arr.len(), 1);
    assert_eq!(runs_arr[0]["outcome"], "fired");

    let _ = shutdown_tx.send(true);
    let _ = worker.await;
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn checks_passed_auto_merge_rule_obeys_all_gates_in_both_orderings() -> Result<()> {
    let srv = TestServer::spawn(AuthConfig::default(), Vec::new()).await?;
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    seed_project(&srv, &admin, "demo", "acme/demo").await?;
    let opus_sid = srv.mcp_initialize(&opus).await?;

    let rule = srv
        .post_expect_json(
            "/api/autopilots",
            Some(&admin),
            json!({
                "project_slug": "demo",
                "name": "Auto-merge on green CI",
                "trigger": "checks_passed",
                "action": "auto_merge",
                "cooldown_secs": 30,
            }),
            StatusCode::CREATED,
        )
        .await?;
    let rule_id = rule["id"].as_str().context("rule id")?.to_string();

    let (shutdown_tx, worker) = spawn_autopilots(&srv);

    let pending_rollup = json!([
        {"__typename": "CheckRun", "name": "ci", "status": "IN_PROGRESS", "conclusion": null}
    ]);
    let green_rollup = json!([
        {"__typename": "CheckRun", "name": "ci", "status": "COMPLETED", "conclusion": "SUCCESS"}
    ]);

    // Case A: project `auto_merge` is OFF -> AutoMerge rule records SkippedUnconfigured and falls
    // back to built-in `[Ready to Merge]` wakeup.
    srv.gh_runner.push(pr_sync_view(
        20,
        "Auto-merge off PR",
        SHA_A,
        &pending_rollup,
    ));
    let sync20 = srv
        .post_expect_json(
            "/api/github/sync",
            Some(&admin),
            json!({ "project_slug": "demo", "pr_numbers": [20] }),
            StatusCode::OK,
        )
        .await?;
    let item20_id = sync20["item_ids"][0]
        .as_str()
        .context("item 20 id")?
        .to_string();
    let (err, rev20) = call_mcp(
        &srv,
        &opus,
        &opus_sid,
        "bridge_review_submit",
        json!({
            "item_id": item20_id,
            "head_sha": SHA_A,
            "verdict": "approved",
            "summary": "LGTM",
            "reviewer_model": "claude-opus-5-5",
        }),
    )
    .await?;
    assert!(!err, "review PR #20: {rev20}");

    srv.gh_runner
        .push(pr_sync_view(20, "Auto-merge off PR", SHA_A, &green_rollup));
    srv.post_expect_json(
        "/api/github/sync",
        Some(&admin),
        json!({ "project_slug": "demo", "pr_numbers": [20] }),
        StatusCode::OK,
    )
    .await?;

    let item20_ch = format!("item:{item20_id}");
    let ready_msgs = poll_until(
        "fallback [Ready to Merge] wakeup when auto_merge is off",
        || async {
            let msgs = read_channel_messages(&srv, "demo", &item20_ch).await?;
            Ok((!msgs.is_empty()).then_some(msgs))
        },
    )
    .await?;
    assert_eq!(ready_msgs.len(), 1);
    assert!(ready_msgs[0].body.contains("[Ready to Merge] PR #20"));
    assert_eq!(ready_msgs[0].mentions, vec!["neon-mac".to_string()]);
    assert!(
        !srv.gh_runner
            .calls()
            .iter()
            .any(|c| c.args.get(1).map(String::as_str) == Some("merge")),
        "gh pr merge must not run when project auto_merge is off"
    );

    let runs_after_a = srv
        .get_json(&format!("/api/autopilots/{rule_id}/runs"), Some(&admin))
        .await?;
    assert_eq!(runs_after_a[0]["outcome"], "skipped_unconfigured");

    // Turn project `auto_merge` ON for Cases B and C.
    let patched = srv
        .patch_json(
            "/api/dispatch/projects/demo",
            Some(&admin),
            json!({ "auto_merge": true }),
        )
        .await?;
    assert_eq!(patched.status(), StatusCode::OK);

    // Case B (green-then-approve): PR #21 syncs green first (no approval -> SkippedUnconfigured),
    // then cross-model approval arrives -> AutoMerge fires and merges PR #21!
    srv.gh_runner.push(pr_sync_view(
        21,
        "Green then approve auto-merge",
        SHA_B,
        &green_rollup,
    ));
    let sync21 = srv
        .post_expect_json(
            "/api/github/sync",
            Some(&admin),
            json!({ "project_slug": "demo", "pr_numbers": [21] }),
            StatusCode::OK,
        )
        .await?;
    let item21_id = sync21["item_ids"][0]
        .as_str()
        .context("item 21 id")?
        .to_string();

    poll_until("PR #21 skip before approval", || async {
        let runs = srv
            .get_json(&format!("/api/autopilots/{rule_id}/runs"), Some(&admin))
            .await?;
        let found = runs.as_array().is_some_and(|arr| {
            arr.iter()
                .any(|r| r["trigger_ref"] == format!("cpass:{item21_id}:{SHA_B}"))
        });
        Ok(found.then_some(()))
    })
    .await?;
    assert_eq!(
        read_channel_messages(&srv, "demo", &format!("item:{item21_id}")).await?,
        Vec::new()
    );

    // Queue live checks + merge + post-merge sync responses for PR #21, then submit cross-model approval.
    srv.gh_runner.push(pr_state_view(21, SHA_B, &green_rollup));
    srv.gh_runner.push(pr_state_view(21, SHA_B, &green_rollup));
    srv.gh_runner.push(gh_ok(String::new()));
    srv.gh_runner.push(pr_merged_sync_view(
        21,
        "Green then approve auto-merge",
        SHA_B,
    ));

    let (err, rev21) = call_mcp(
        &srv,
        &opus,
        &opus_sid,
        "bridge_review_submit",
        json!({
            "item_id": item21_id,
            "head_sha": SHA_B,
            "verdict": "approved",
            "summary": "LGTM",
            "reviewer_model": "claude-opus-5-5",
        }),
    )
    .await?;
    assert!(!err, "approve PR #21: {rev21}");

    let merges_b = poll_until("PR #21 auto-merge audit", || async {
        let msgs = read_channel_messages(&srv, "demo", "merges").await?;
        let found = msgs
            .iter()
            .any(|m| m.body.contains("[PR Auto-Merged] acme/demo#21"));
        Ok(found.then_some(msgs))
    })
    .await?;
    assert_eq!(merges_b.last().unwrap().author_id, SYSTEM_AUTHOR_ID);
    assert_eq!(merges_b.last().unwrap().source, MessageSource::System);
    // Successful AutoMerge must suppress any `[Ready to Merge]` wakeup on PR #21.
    assert_eq!(
        read_channel_messages(&srv, "demo", &format!("item:{item21_id}")).await?,
        Vec::new()
    );

    // Case C (approve-then-green): PR #22 approved while pending, then green CI triggers AutoMerge!
    srv.gh_runner.push(pr_sync_view(
        22,
        "Approve then green auto-merge",
        SHA_C,
        &pending_rollup,
    ));
    let sync22 = srv
        .post_expect_json(
            "/api/github/sync",
            Some(&admin),
            json!({ "project_slug": "demo", "pr_numbers": [22] }),
            StatusCode::OK,
        )
        .await?;
    let item22_id = sync22["item_ids"][0]
        .as_str()
        .context("item 22 id")?
        .to_string();
    let (err, rev22) = call_mcp(
        &srv,
        &opus,
        &opus_sid,
        "bridge_review_submit",
        json!({
            "item_id": item22_id,
            "head_sha": SHA_C,
            "verdict": "approved",
            "summary": "LGTM",
            "reviewer_model": "claude-opus-5-5",
        }),
    )
    .await?;
    assert!(!err, "approve PR #22: {rev22}");

    srv.gh_runner.push(pr_sync_view(
        22,
        "Approve then green auto-merge",
        SHA_C,
        &green_rollup,
    ));
    srv.gh_runner.push(pr_state_view(22, SHA_C, &green_rollup));
    srv.gh_runner.push(pr_state_view(22, SHA_C, &green_rollup));
    srv.gh_runner.push(gh_ok(String::new()));
    srv.gh_runner.push(pr_merged_sync_view(
        22,
        "Approve then green auto-merge",
        SHA_C,
    ));

    srv.post_expect_json(
        "/api/github/sync",
        Some(&admin),
        json!({ "project_slug": "demo", "pr_numbers": [22] }),
        StatusCode::OK,
    )
    .await?;

    poll_until("PR #22 auto-merge audit", || async {
        let msgs = read_channel_messages(&srv, "demo", "merges").await?;
        let found = msgs
            .iter()
            .any(|m| m.body.contains("[PR Auto-Merged] acme/demo#22"));
        Ok(found.then_some(()))
    })
    .await?;
    assert_eq!(
        read_channel_messages(&srv, "demo", &format!("item:{item22_id}")).await?,
        Vec::new()
    );

    let _ = shutdown_tx.send(true);
    let _ = worker.await;
    Ok(())
}

#[tokio::test]
async fn checks_passed_post_wakeup_rule_fires_with_worktree_prefix_and_suppresses_builtin()
-> Result<()> {
    let srv = TestServer::spawn(AuthConfig::default(), Vec::new()).await?;
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    seed_project(&srv, &admin, "demo", "acme/demo").await?;
    let opus_sid = srv.mcp_initialize(&opus).await?;

    let rule = srv
        .post_expect_json(
            "/api/autopilots",
            Some(&admin),
            json!({
                "project_slug": "demo",
                "name": "Wake author on green CI",
                "trigger": "checks_passed",
                "action": "post_wakeup",
                "target_agent": "author",
                "channel": "item",
                "cooldown_secs": 30,
            }),
            StatusCode::CREATED,
        )
        .await?;
    let rule_id = rule["id"].as_str().context("rule id")?.to_string();

    let (shutdown_tx, worker) = spawn_autopilots(&srv);

    let pending_rollup = json!([
        {"__typename": "CheckRun", "name": "ci", "status": "IN_PROGRESS", "conclusion": null}
    ]);
    let green_rollup = json!([
        {"__typename": "CheckRun", "name": "ci", "status": "COMPLETED", "conclusion": "SUCCESS"}
    ]);

    // PR #25: approved while pending -> CI turns green -> ChecksPassed PostWakeup fires once
    // with `autopilot-work:` and suppresses the built-in `[Ready to Merge]` wakeup.
    srv.gh_runner.push(pr_sync_view(
        25,
        "Green wakeup rule PR",
        SHA_A,
        &pending_rollup,
    ));
    let sync25 = srv
        .post_expect_json(
            "/api/github/sync",
            Some(&admin),
            json!({ "project_slug": "demo", "pr_numbers": [25] }),
            StatusCode::OK,
        )
        .await?;
    let item25_id = sync25["item_ids"][0]
        .as_str()
        .context("item 25 id")?
        .to_string();
    let item25_ch = format!("item:{item25_id}");

    let (err, _) = call_mcp(
        &srv,
        &opus,
        &opus_sid,
        "bridge_review_submit",
        json!({
            "item_id": item25_id,
            "head_sha": SHA_A,
            "verdict": "approved",
            "summary": "LGTM",
            "reviewer_model": "claude-opus-5-5",
        }),
    )
    .await?;
    assert!(!err);

    srv.gh_runner.push(pr_sync_view(
        25,
        "Green wakeup rule PR",
        SHA_A,
        &green_rollup,
    ));
    srv.post_expect_json(
        "/api/github/sync",
        Some(&admin),
        json!({ "project_slug": "demo", "pr_numbers": [25] }),
        StatusCode::OK,
    )
    .await?;

    let msgs25 = poll_until("ChecksPassed PostWakeup message", || async {
        let msgs = read_channel_messages(&srv, "demo", &item25_ch).await?;
        Ok((!msgs.is_empty()).then_some(msgs))
    })
    .await?;
    assert_eq!(msgs25.len(), 1);
    assert!(
        msgs25[0]
            .body
            .contains("[Autopilot: Wake author on green CI]")
    );
    assert_eq!(msgs25[0].mentions, vec!["neon-mac".to_string()]);
    assert_eq!(
        msgs25[0].external_ref.as_deref(),
        Some(
            format!("{AUTOPILOT_WORK_EXTERNAL_REF_PREFIX}{rule_id}:cpass:{item25_id}:{SHA_A}")
                .as_str()
        )
    );
    assert!(is_bridge_system_work_wakeup(&msgs25[0]));

    let _ = shutdown_tx.send(true);
    let _ = worker.await;
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn ready_to_merge_builtin_wakeup_fires_once_in_both_orderings() -> Result<()> {
    let srv = TestServer::spawn(AuthConfig::default(), Vec::new()).await?;
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    let (_, sonnet) = srv.mint_token("sonnet-backup", AgentRole::Agent).await?;
    let (_, gem_peer) = srv.mint_token("gem-peer", AgentRole::Agent).await?;
    seed_project(&srv, &admin, "demo", "acme/demo").await?;
    let opus_sid = srv.mcp_initialize(&opus).await?;
    let sonnet_sid = srv.mcp_initialize(&sonnet).await?;
    let gem_peer_sid = srv.mcp_initialize(&gem_peer).await?;

    let (shutdown_tx, worker) = spawn_autopilots(&srv);

    let pending_rollup = json!([
        {"__typename": "CheckRun", "name": "ci", "status": "IN_PROGRESS", "conclusion": null}
    ]);
    let green_rollup = json!([
        {"__typename": "CheckRun", "name": "ci", "status": "COMPLETED", "conclusion": "SUCCESS"}
    ]);

    // Ordering 1: Approve first -> then CI turns green -> ONE `[Ready to Merge]` wakeup.
    srv.gh_runner
        .push(pr_sync_view(30, "Order A", SHA_A, &pending_rollup));
    let sync30 = srv
        .post_expect_json(
            "/api/github/sync",
            Some(&admin),
            json!({ "project_slug": "demo", "pr_numbers": [30] }),
            StatusCode::OK,
        )
        .await?;
    let item30_id = sync30["item_ids"][0]
        .as_str()
        .context("item 30 id")?
        .to_string();
    let item30_ch = format!("item:{item30_id}");

    let (err, _) = call_mcp(
        &srv,
        &opus,
        &opus_sid,
        "bridge_review_submit",
        json!({
            "item_id": item30_id,
            "head_sha": SHA_A,
            "verdict": "approved",
            "summary": "LGTM",
            "reviewer_model": "claude-opus-5-5",
        }),
    )
    .await?;
    assert!(!err);
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        read_channel_messages(&srv, "demo", &item30_ch).await?,
        Vec::new()
    );

    srv.gh_runner
        .push(pr_sync_view(30, "Order A", SHA_A, &green_rollup));
    srv.post_expect_json(
        "/api/github/sync",
        Some(&admin),
        json!({ "project_slug": "demo", "pr_numbers": [30] }),
        StatusCode::OK,
    )
    .await?;

    let msgs30 = poll_until("PR #30 ready-to-merge wakeup", || async {
        let msgs = read_channel_messages(&srv, "demo", &item30_ch).await?;
        Ok((!msgs.is_empty()).then_some(msgs))
    })
    .await?;
    assert_eq!(msgs30.len(), 1);
    assert!(msgs30[0].body.contains("[Ready to Merge] PR #30"));
    assert_eq!(msgs30[0].mentions, vec!["neon-mac".to_string()]);
    assert_eq!(
        msgs30[0].external_ref.as_deref(),
        Some(
            format!("{AUTOPILOT_WORK_EXTERNAL_REF_PREFIX}builtin:ready-merge:{item30_id}:{SHA_A}")
                .as_str()
        )
    );
    assert!(is_bridge_system_work_wakeup(&msgs30[0]));

    // Second cross-model approval must NOT post a duplicate wakeup.
    let (err, _) = call_mcp(
        &srv,
        &sonnet,
        &sonnet_sid,
        "bridge_review_submit",
        json!({
            "item_id": item30_id,
            "head_sha": SHA_A,
            "verdict": "approved",
            "summary": "Also LGTM",
            "reviewer_model": "claude-sonnet-4-5",
        }),
    )
    .await?;
    assert!(!err);
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        read_channel_messages(&srv, "demo", &item30_ch).await?.len(),
        1
    );

    // Ordering 2: CI turns green first -> same-model approval ignored -> cross-model approval posts ONE wakeup.
    srv.gh_runner
        .push(pr_sync_view(31, "Order B", SHA_B, &green_rollup));
    let sync31 = srv
        .post_expect_json(
            "/api/github/sync",
            Some(&admin),
            json!({ "project_slug": "demo", "pr_numbers": [31] }),
            StatusCode::OK,
        )
        .await?;
    let item31_id = sync31["item_ids"][0]
        .as_str()
        .context("item 31 id")?
        .to_string();
    let item31_ch = format!("item:{item31_id}");

    // Same-model approval does not qualify.
    let (err, _) = call_mcp(
        &srv,
        &gem_peer,
        &gem_peer_sid,
        "bridge_review_submit",
        json!({
            "item_id": item31_id,
            "head_sha": SHA_B,
            "verdict": "approved",
            "summary": "Same family",
            "reviewer_model": "gemini-3-pro",
        }),
    )
    .await?;
    assert!(!err);
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        read_channel_messages(&srv, "demo", &item31_ch).await?,
        Vec::new()
    );

    // Cross-model approval triggers ONE `[Ready to Merge]` wakeup.
    let (err, _) = call_mcp(
        &srv,
        &opus,
        &opus_sid,
        "bridge_review_submit",
        json!({
            "item_id": item31_id,
            "head_sha": SHA_B,
            "verdict": "approved",
            "summary": "Cross-model LGTM",
            "reviewer_model": "claude-opus-5-5",
        }),
    )
    .await?;
    assert!(!err);

    let msgs31 = poll_until("PR #31 ready-to-merge wakeup", || async {
        let msgs = read_channel_messages(&srv, "demo", &item31_ch).await?;
        Ok((!msgs.is_empty()).then_some(msgs))
    })
    .await?;
    assert_eq!(msgs31.len(), 1);
    assert!(msgs31[0].body.contains("[Ready to Merge] PR #31"));
    assert_eq!(
        msgs31[0].external_ref.as_deref(),
        Some(
            format!("{AUTOPILOT_WORK_EXTERNAL_REF_PREFIX}builtin:ready-merge:{item31_id}:{SHA_B}")
                .as_str()
        )
    );

    // Subsequent sync with green checks does NOT duplicate the wakeup.
    srv.gh_runner
        .push(pr_sync_view(31, "Order B", SHA_B, &green_rollup));
    srv.post_expect_json(
        "/api/github/sync",
        Some(&admin),
        json!({ "project_slug": "demo", "pr_numbers": [31] }),
        StatusCode::OK,
    )
    .await?;
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        read_channel_messages(&srv, "demo", &item31_ch).await?.len(),
        1
    );

    let _ = shutdown_tx.send(true);
    let _ = worker.await;
    Ok(())
}

#[tokio::test]
async fn sse_streams_pr_checks_changed_with_project_and_member_isolation() -> Result<()> {
    let srv = TestServer::spawn(AuthConfig::default(), Vec::new()).await?;
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await?;
    seed_project(&srv, &admin, "alpha", "acme/alpha").await?;
    seed_project(&srv, &admin, "beta", "acme/beta").await?;

    let sam = srv.store.create_member("Sam").await?;
    srv.store
        .set_project_membership(&sam.id, "alpha", MemberRole::Viewer)
        .await?;
    let sam_tok = srv
        .store
        .create_member_token(
            &sam.id,
            CreateToken {
                name: "sam".to_string(),
                agent_id: "sam".to_string(),
                role: AgentRole::Agent,
                model: None,
            },
        )
        .await?
        .plaintext;

    let mut member_sse = srv.open_sse("/api/events", &sam_tok).await?;
    let mut project_sse = srv.open_sse("/api/events?project=alpha", &admin).await?;

    // Create a PR in `beta` (hidden from both streams) first, then `alpha` (visible to both).
    srv.post_expect_json(
        "/api/items",
        Some(&admin),
        json!({
            "project_slug": "beta",
            "title": "Hidden beta PR",
            "kind": "pr",
            "pr_number": 91,
            "head_sha": SHA_B,
            "checks_status": "failing",
        }),
        StatusCode::CREATED,
    )
    .await?;

    srv.post_expect_json(
        "/api/items",
        Some(&admin),
        json!({
            "project_slug": "alpha",
            "title": "Visible alpha PR",
            "kind": "pr",
            "pr_number": 92,
            "head_sha": SHA_A,
            "checks_status": "passing",
        }),
        StatusCode::CREATED,
    )
    .await?;

    let member_payload = TestServer::read_sse_until(
        &mut member_sse,
        &[
            "event: pr_checks_changed",
            "\"pr_number\":92",
            "\"new_status\":\"passing\"",
        ],
        Duration::from_secs(3),
    )
    .await?;
    assert!(
        !member_payload.contains("\"beta\"") && !member_payload.contains("\"pr_number\":91"),
        "member SSE must not leak unauthorized project checks event: {member_payload}"
    );

    let project_payload = TestServer::read_sse_until(
        &mut project_sse,
        &[
            "event: pr_checks_changed",
            "\"pr_number\":92",
            "\"new_status\":\"passing\"",
        ],
        Duration::from_secs(3),
    )
    .await?;
    assert!(
        !project_payload.contains("\"beta\"") && !project_payload.contains("\"pr_number\":91"),
        "project-filtered SSE must not leak other project checks event: {project_payload}"
    );
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn fork_pr_with_failing_checks_does_not_emit_event_or_post_wakeups() -> Result<()> {
    let srv = TestServer::spawn(AuthConfig::default(), Vec::new()).await?;
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await?;
    seed_project(&srv, &admin, "demo", "acme/demo").await?;

    let (shutdown_tx, worker) = spawn_autopilots(&srv);
    let mut events_rx = srv.store.subscribe();

    let pending_rollup = json!([
        {"__typename": "CheckRun", "name": "unit-tests", "status": "IN_PROGRESS", "conclusion": null}
    ]);
    let failed_rollup = json!([
        {"__typename": "CheckRun", "name": "unit-tests", "status": "COMPLETED", "conclusion": "FAILURE"}
    ]);

    // 1. Fork PR (`isCrossRepository: true`) created already failing with zero rules (built-in
    //    `[CI Failed]` path) must emit ZERO `PrChecksChanged` events and post ZERO wakeups.
    srv.gh_runner.push(pr_sync_view_with_fork(
        401,
        "Untrusted fork PR",
        "bridge/neon-mac/pwn",
        SHA_A,
        &failed_rollup,
        Some(true),
    ));
    let sync401 = srv
        .post_expect_json(
            "/api/github/sync",
            Some(&admin),
            json!({ "project_slug": "demo", "pr_numbers": [401] }),
            StatusCode::OK,
        )
        .await?;
    let item401_id = sync401["item_ids"][0]
        .as_str()
        .context("item 401 id")?
        .to_string();

    // 2. Fork PR transitioning pending -> failed on update with an enabled `ChecksFailed` rule
    //    must ALSO emit ZERO `PrChecksChanged` events and post ZERO wakeups.
    let rule = srv
        .post_expect_json(
            "/api/autopilots",
            Some(&admin),
            json!({
                "project_slug": "demo",
                "name": "Wake on CI failure",
                "trigger": "checks_failed",
                "action": "post_wakeup",
                "target_agent": "author",
                "channel": "item",
                "cooldown_secs": 30,
            }),
            StatusCode::CREATED,
        )
        .await?;
    let rule_id = rule["id"].as_str().context("rule id")?.to_string();

    srv.gh_runner.push(pr_sync_view_with_fork(
        402,
        "Fork PR transition",
        "bridge/neon-mac/pwn-2",
        SHA_B,
        &pending_rollup,
        Some(true),
    ));
    let sync402 = srv
        .post_expect_json(
            "/api/github/sync",
            Some(&admin),
            json!({ "project_slug": "demo", "pr_numbers": [402] }),
            StatusCode::OK,
        )
        .await?;
    let item402_id = sync402["item_ids"][0]
        .as_str()
        .context("item 402 id")?
        .to_string();

    srv.gh_runner.push(pr_sync_view_with_fork(
        402,
        "Fork PR transition",
        "bridge/neon-mac/pwn-2",
        SHA_B,
        &failed_rollup,
        Some(true),
    ));
    srv.post_expect_json(
        "/api/github/sync",
        Some(&admin),
        json!({ "project_slug": "demo", "pr_numbers": [402] }),
        StatusCode::OK,
    )
    .await?;

    // 3. Unknown `isCrossRepository` (absent/null) must also fail closed.
    srv.gh_runner.push(pr_sync_view_with_fork(
        403,
        "Unknown cross-repo PR",
        "bridge/neon-mac/pwn-3",
        SHA_C,
        &failed_rollup,
        None,
    ));
    let sync403 = srv
        .post_expect_json(
            "/api/github/sync",
            Some(&admin),
            json!({ "project_slug": "demo", "pr_numbers": [403] }),
            StatusCode::OK,
        )
        .await?;
    let item403_id = sync403["item_ids"][0]
        .as_str()
        .context("item 403 id")?
        .to_string();

    tokio::time::sleep(Duration::from_millis(120)).await;

    let mut emitted_checks_events = Vec::new();
    while let Ok(ev) = events_rx.try_recv() {
        if matches!(ev, HubEvent::PrChecksChanged { .. }) {
            emitted_checks_events.push(ev);
        }
    }
    assert!(
        emitted_checks_events.is_empty(),
        "fork/unknown PRs must never emit PrChecksChanged: {emitted_checks_events:?}"
    );

    for item_id in [&item401_id, &item402_id, &item403_id] {
        assert_eq!(
            read_channel_messages(&srv, "demo", &format!("item:{item_id}")).await?,
            Vec::new(),
            "fork PR {item_id} must post zero wakeups"
        );
    }

    let runs = srv
        .get_json(&format!("/api/autopilots/{rule_id}/runs"), Some(&admin))
        .await?;
    assert_eq!(runs.as_array().context("runs array")?.len(), 0);

    // Status is still recorded on the work item for display/gating.
    let stored401 = srv.store.get_item(&item401_id).await?.context("item 401")?;
    assert_eq!(stored401.checks_status.as_deref(), Some("failed"));

    let _ = shutdown_tx.send(true);
    let _ = worker.await;
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn checks_passed_post_wakeup_rule_dedupes_green_then_approve_and_second_approval()
-> Result<()> {
    let srv = TestServer::spawn(AuthConfig::default(), Vec::new()).await?;
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    let (_, sonnet) = srv.mint_token("sonnet-backup", AgentRole::Agent).await?;
    seed_project(&srv, &admin, "demo", "acme/demo").await?;
    let opus_sid = srv.mcp_initialize(&opus).await?;
    let sonnet_sid = srv.mcp_initialize(&sonnet).await?;

    let rule = srv
        .post_expect_json(
            "/api/autopilots",
            Some(&admin),
            json!({
                "project_slug": "demo",
                "name": "Wake author on green CI",
                "trigger": "checks_passed",
                "action": "post_wakeup",
                "target_agent": "author",
                "channel": "item",
                "cooldown_secs": 300,
            }),
            StatusCode::CREATED,
        )
        .await?;
    let rule_id = rule["id"].as_str().context("rule id")?.to_string();

    let (shutdown_tx, worker) = spawn_autopilots(&srv);

    let green_rollup = json!([
        {"__typename": "CheckRun", "name": "ci", "status": "COMPLETED", "conclusion": "SUCCESS"}
    ]);

    // (a) Green-then-approve on SHA_A: green sync fires the ChecksPassed PostWakeup rule ONCE.
    srv.gh_runner.push(pr_sync_view(
        50,
        "Green then approve rule PR",
        SHA_A,
        &green_rollup,
    ));
    let sync50 = srv
        .post_expect_json(
            "/api/github/sync",
            Some(&admin),
            json!({ "project_slug": "demo", "pr_numbers": [50] }),
            StatusCode::OK,
        )
        .await?;
    let item50_id = sync50["item_ids"][0]
        .as_str()
        .context("item 50 id")?
        .to_string();
    let item50_ch = format!("item:{item50_id}");

    let msgs_after_green = poll_until("initial ChecksPassed PostWakeup", || async {
        let msgs = read_channel_messages(&srv, "demo", &item50_ch).await?;
        Ok((!msgs.is_empty()).then_some(msgs))
    })
    .await?;
    assert_eq!(msgs_after_green.len(), 1);
    assert!(
        msgs_after_green[0]
            .body
            .contains("[Autopilot: Wake author on green CI]")
    );
    assert_eq!(
        msgs_after_green[0].external_ref.as_deref(),
        Some(
            format!("{AUTOPILOT_WORK_EXTERNAL_REF_PREFIX}{rule_id}:cpass:{item50_id}:{SHA_A}")
                .as_str()
        )
    );

    // Cross-model approval #1 on SHA_A must NOT re-fire the rule AND must NOT fall through to
    // built-in `[Ready to Merge]`.
    let (err, rev1) = call_mcp(
        &srv,
        &opus,
        &opus_sid,
        "bridge_review_submit",
        json!({
            "item_id": item50_id,
            "head_sha": SHA_A,
            "verdict": "approved",
            "summary": "LGTM 1",
            "reviewer_model": "claude-opus-5-5",
        }),
    )
    .await?;
    assert!(!err, "rev1 failed: {rev1}");

    // (b) Second cross-model approval #2 on the SAME SHA_A must ALSO not double-fire or post
    //     built-in `[Ready to Merge]`.
    let (err, rev2) = call_mcp(
        &srv,
        &sonnet,
        &sonnet_sid,
        "bridge_review_submit",
        json!({
            "item_id": item50_id,
            "head_sha": SHA_A,
            "verdict": "approved",
            "summary": "LGTM 2",
            "reviewer_model": "claude-sonnet-4-5",
        }),
    )
    .await?;
    assert!(!err, "rev2 failed: {rev2}");

    tokio::time::sleep(Duration::from_millis(120)).await;
    let msgs_after_approvals = read_channel_messages(&srv, "demo", &item50_ch).await?;
    assert_eq!(
        msgs_after_approvals.len(),
        1,
        "expected exactly 1 wakeup (no double-fire or duplicate [Ready to Merge]): {msgs_after_approvals:?}"
    );
    assert!(
        !msgs_after_approvals
            .iter()
            .any(|m| m.body.contains("[Ready to Merge]"))
    );

    let runs_a = srv
        .get_json(&format!("/api/autopilots/{rule_id}/runs"), Some(&admin))
        .await?;
    assert_eq!(runs_a.as_array().context("runs array")?.len(), 1);
    assert_eq!(runs_a[0]["outcome"], "fired");

    // (c) Advance to SHA_B within the 300s cooldown: rule records SkippedCooldown and neither
    //     green sync nor subsequent approval falls through to built-in `[Ready to Merge]`.
    srv.gh_runner.push(pr_sync_view(
        50,
        "Green then approve rule PR",
        SHA_B,
        &green_rollup,
    ));
    srv.post_expect_json(
        "/api/github/sync",
        Some(&admin),
        json!({ "project_slug": "demo", "pr_numbers": [50] }),
        StatusCode::OK,
    )
    .await?;
    poll_until("SHA_B cooldown skip recorded", || async {
        let runs = srv
            .get_json(&format!("/api/autopilots/{rule_id}/runs"), Some(&admin))
            .await?;
        let found = runs.as_array().is_some_and(|arr| {
            arr.iter().any(|r| {
                r["trigger_ref"] == format!("cpass:{item50_id}:{SHA_B}")
                    && r["outcome"] == "skipped_cooldown"
            })
        });
        Ok(found.then_some(()))
    })
    .await?;

    let (err, rev_b) = call_mcp(
        &srv,
        &opus,
        &opus_sid,
        "bridge_review_submit",
        json!({
            "item_id": item50_id,
            "head_sha": SHA_B,
            "verdict": "approved",
            "summary": "LGTM B",
            "reviewer_model": "claude-opus-5-5",
        }),
    )
    .await?;
    assert!(!err, "rev_b failed: {rev_b}");

    tokio::time::sleep(Duration::from_millis(120)).await;
    let msgs_final = read_channel_messages(&srv, "demo", &item50_ch).await?;
    assert_eq!(
        msgs_final.len(),
        1,
        "cooldown-skipped PostWakeup rule must not fall through to built-in [Ready to Merge]: {msgs_final:?}"
    );

    let _ = shutdown_tx.send(true);
    let _ = worker.await;
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn green_then_approve_works_on_task_items_with_attached_pr_number() -> Result<()> {
    let srv = TestServer::spawn(AuthConfig::default(), Vec::new()).await?;
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await?;
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    seed_project(&srv, &admin, "demo", "acme/demo").await?;
    let neon_sid = srv.mcp_initialize(&neon).await?;
    let opus_sid = srv.mcp_initialize(&opus).await?;

    let (shutdown_tx, worker) = spawn_autopilots(&srv);

    // Part A: Task with attached PR #60 and already-green checks -> cross-model approval posts
    // built-in `[Ready to Merge]` wakeup.
    let (err, task60) = call_mcp(
        &srv,
        &neon,
        &neon_sid,
        "bridge_item_create",
        json!({
            "project_slug": "demo",
            "title": "Task backed by PR #60",
            "kind": "task",
            "status": "in_review",
            "pr_number": 60,
            "head_sha": SHA_A,
            "checks_status": "green",
            "author_model": "gemini-3-pro",
        }),
    )
    .await?;
    assert!(!err, "create task60: {task60}");
    let task60_id = task60["id"].as_str().context("task60 id")?.to_string();
    let task60_ch = format!("item:{task60_id}");

    let (err, rev60) = call_mcp(
        &srv,
        &opus,
        &opus_sid,
        "bridge_review_submit",
        json!({
            "item_id": task60_id,
            "head_sha": SHA_A,
            "verdict": "approved",
            "summary": "LGTM",
            "reviewer_model": "claude-opus-5-5",
        }),
    )
    .await?;
    assert!(!err, "approve task60: {rev60}");

    let msgs60 = poll_until("task60 [Ready to Merge] wakeup", || async {
        let msgs = read_channel_messages(&srv, "demo", &task60_ch).await?;
        Ok((!msgs.is_empty()).then_some(msgs))
    })
    .await?;
    assert_eq!(msgs60.len(), 1);
    assert!(msgs60[0].body.contains("[Ready to Merge] PR #60"));
    assert_eq!(msgs60[0].mentions, vec!["neon-mac".to_string()]);

    // Part B: Task with attached PR #61, green checks, project `auto_merge: true`, and an enabled
    // `ChecksPassed` + `AutoMerge` rule -> cross-model approval triggers AutoMerge!
    let patched = srv
        .patch_json(
            "/api/dispatch/projects/demo",
            Some(&admin),
            json!({ "auto_merge": true }),
        )
        .await?;
    assert_eq!(patched.status(), StatusCode::OK);

    srv.post_expect_json(
        "/api/autopilots",
        Some(&admin),
        json!({
            "project_slug": "demo",
            "name": "Auto-merge green PRs",
            "trigger": "checks_passed",
            "action": "auto_merge",
            "cooldown_secs": 30,
        }),
        StatusCode::CREATED,
    )
    .await?;

    let (err, task61) = call_mcp(
        &srv,
        &neon,
        &neon_sid,
        "bridge_item_create",
        json!({
            "project_slug": "demo",
            "title": "Task auto-merged via PR #61",
            "kind": "task",
            "status": "in_review",
            "pr_number": 61,
            "head_sha": SHA_B,
            "checks_status": "green",
            "author_model": "gemini-3-pro",
        }),
    )
    .await?;
    assert!(!err, "create task61: {task61}");
    let task61_id = task61["id"].as_str().context("task61 id")?.to_string();

    let green_rollup = json!([
        {"__typename": "CheckRun", "name": "ci", "status": "COMPLETED", "conclusion": "SUCCESS"}
    ]);
    srv.gh_runner.push(pr_state_view(61, SHA_B, &green_rollup));
    srv.gh_runner.push(pr_state_view(61, SHA_B, &green_rollup));
    srv.gh_runner.push(gh_ok(String::new()));
    srv.gh_runner.push(pr_merged_sync_view(
        61,
        "Task auto-merged via PR #61",
        SHA_B,
    ));

    let (err, rev61) = call_mcp(
        &srv,
        &opus,
        &opus_sid,
        "bridge_review_submit",
        json!({
            "item_id": task61_id,
            "head_sha": SHA_B,
            "verdict": "approved",
            "summary": "LGTM",
            "reviewer_model": "claude-opus-5-5",
        }),
    )
    .await?;
    assert!(!err, "approve task61: {rev61}");

    poll_until("task61 auto-merge audit", || async {
        let msgs = read_channel_messages(&srv, "demo", "merges").await?;
        let found = msgs
            .iter()
            .any(|m| m.body.contains("[PR Auto-Merged] acme/demo#61"));
        Ok(found.then_some(()))
    })
    .await?;
    assert_eq!(
        read_channel_messages(&srv, "demo", &format!("item:{task61_id}")).await?,
        Vec::new()
    );

    let _ = shutdown_tx.send(true);
    let _ = worker.await;
    Ok(())
}
