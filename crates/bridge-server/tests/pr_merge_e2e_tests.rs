//! End-to-end tests for `bridge_pr_merge`: hub-side, approval-card-gated, head-SHA-pinned merges.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use anyhow::{Context, Result};
use bridge_connectors::CommandOutput;
use bridge_core::{
    AgentRole, CreateToken, DISPATCHED_PROFILE_HEADER, DISPATCHED_RUN_HEADER,
    DISPATCHED_SESSION_HEADER, MemberRole, MessageSource, PostMessage,
};
use bridge_server::AuthConfig;
use reqwest::StatusCode;
use serde_json::{Value, json};

use crate::common::TestServer;

const SHA: &str = "e413050aa1b2c3d4e5f60718293a4b5c6d7e8f90";

fn gh_ok(stdout: String) -> CommandOutput {
    CommandOutput {
        status_code: 0,
        stdout,
        stderr: String::new(),
    }
}

fn pr_view(head: &str) -> CommandOutput {
    gh_ok(
        json!({
            "number": 7, "state": "OPEN", "mergedAt": null, "headRefOid": head, "isDraft": false,
            "headRefName": "bridge/opus-mac/feature"
        })
        .to_string(),
    )
}

/// Calls an MCP tool and returns `(is_error, payload)` without failing on tool errors.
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

async fn approved_merge_card(
    srv: &TestServer,
    requester: &str,
    admin: &str,
    target: &str,
) -> Result<String> {
    let created = srv
        .post_expect_json(
            "/api/approvals",
            Some(requester),
            json!({
                "project_slug": "penny",
                "channel": "general",
                "action_kind": "merge_pr",
                "title": "Merge PR #7",
                "target": target,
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
#[allow(clippy::too_many_lines)]
async fn pr_merge_requires_requesters_approved_card_for_exact_pr_and_live_head() -> Result<()> {
    let moved = "0".repeat(40);
    let srv = TestServer::spawn(
        AuthConfig::default(),
        vec![
            // Card B: live head moved -> refused before consuming.
            pr_view(&moved),
            // Card A: hub pre-check, connector re-check, then the pinned merge.
            pr_view(SHA),
            pr_view(SHA),
            gh_ok(String::new()),
        ],
    )
    .await?;
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await?;
    srv.seed_penny_project(&admin).await?;
    let opus_sid = srv.mcp_initialize(&opus).await?;
    let neon_sid = srv.mcp_initialize(&neon).await?;

    let target = format!("acme/penny PR #7 @ {}", &SHA[..12]);
    let card_a = approved_merge_card(&srv, &opus, &admin, &target).await?;
    let merge_args =
        |card: &str, pr: u64| json!({ "approval_id": card, "pr_number": pr, "head_sha": SHA });

    // Another agent cannot spend opus-mac's card.
    let (err, body) = call(
        &srv,
        &neon,
        &neon_sid,
        "bridge_pr_merge",
        merge_args(&card_a, 7),
    )
    .await?;
    assert!(err, "neon must not use opus's card: {body}");
    // The card does not authorize a different PR.
    let (err, body) = call(
        &srv,
        &opus,
        &opus_sid,
        "bridge_pr_merge",
        merge_args(&card_a, 8),
    )
    .await?;
    assert!(err, "card for #7 must not merge #8: {body}");
    // A pending (undecided) card authorizes nothing.
    let pending = srv
        .post_expect_json(
            "/api/approvals",
            Some(&opus),
            json!({"project_slug": "penny", "action_kind": "merge_pr", "title": "t", "target": target}),
            StatusCode::OK,
        )
        .await?;
    let (err, _) = call(
        &srv,
        &opus,
        &opus_sid,
        "bridge_pr_merge",
        merge_args(pending["id"].as_str().unwrap(), 7),
    )
    .await?;
    assert!(err);
    assert!(
        srv.gh_runner.calls().is_empty(),
        "no GitHub calls before the card checks pass"
    );

    // Card B: live head moved after approval -> refused, and the card is NOT consumed.
    let card_b = approved_merge_card(&srv, &opus, &admin, &target).await?;
    let (err, body) = call(
        &srv,
        &opus,
        &opus_sid,
        "bridge_pr_merge",
        merge_args(&card_b, 7),
    )
    .await?;
    assert!(err, "moved head must be refused: {body}");
    let b: Value = srv
        .get_json(&format!("/api/approvals/{card_b}"), Some(&opus))
        .await?;
    assert!(b["used_at"].is_null(), "stale head must not burn the card");

    // Card A: happy path.
    let (err, merged) = call(
        &srv,
        &opus,
        &opus_sid,
        "bridge_pr_merge",
        merge_args(&card_a, 7),
    )
    .await?;
    assert!(!err, "merge should succeed: {merged}");
    assert_eq!(merged["merged"], true);
    assert_eq!(merged["approval"]["used_by"], "opus-mac");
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
            .any(|w| w[0] == "--match-head-commit" && w[1] == SHA)
    );
    assert!(!merge_call.args.iter().any(|a| a == "--admin"));

    // Replay of the same card is refused.
    let (err, _) = call(
        &srv,
        &opus,
        &opus_sid,
        "bridge_pr_merge",
        merge_args(&card_a, 7),
    )
    .await?;
    assert!(err, "a consumed card must not merge twice");

    // Audit message lands in the card's channel.
    let msgs: Value = srv
        .get_json(
            "/api/messages?project=penny&channel=general&limit=100",
            Some(&opus),
        )
        .await?;
    let bodies: Vec<&str> = msgs
        .as_array()
        .or_else(|| msgs["messages"].as_array())
        .context("messages array")?
        .iter()
        .filter_map(|m| m["body"].as_str())
        .collect();
    assert!(
        bodies
            .iter()
            .any(|b| b.starts_with("[PR Merged] acme/penny#7") && b.contains(&card_a)),
        "missing [PR Merged] audit message: {bodies:?}"
    );
    Ok(())
}

#[tokio::test]
async fn approvals_list_filters_by_channel_across_all_states() -> Result<()> {
    let srv = TestServer::spawn(AuthConfig::default(), Vec::new()).await?;
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    srv.seed_penny_project(&admin).await?;
    let thread = "reviews";
    let mut ids = Vec::new();
    for channel in [thread, thread, "general"] {
        let created = srv
            .post_expect_json(
                "/api/approvals",
                Some(&opus),
                json!({ "project_slug": "penny", "channel": channel, "kind": "decision",
                        "title": "Pick one", "options": ["A", "B"] }),
                StatusCode::OK,
            )
            .await?;
        ids.push(created["id"].as_str().context("id")?.to_string());
    }
    // Decide one thread card so the channel listing must include non-pending states too.
    srv.post_expect_json(
        &format!("/api/approvals/{}/decide", ids[0]),
        Some(&admin),
        json!({ "decision": "A" }),
        StatusCode::OK,
    )
    .await?;

    let listed: Value = srv
        .get_json(
            "/api/approvals?project=penny&channel=reviews&limit=200",
            Some(&opus),
        )
        .await?;
    let listed = listed.as_array().context("approvals array")?;
    let mut got: Vec<&str> = listed.iter().filter_map(|a| a["id"].as_str()).collect();
    got.sort_unstable();
    let mut want = vec![ids[0].as_str(), ids[1].as_str()];
    want.sort_unstable();
    assert_eq!(got, want, "only the thread's cards, in every state");
    assert!(listed.iter().all(|a| a["channel"] == thread));
    assert!(listed.iter().any(|a| a["state"] == "decided"));
    assert!(listed.iter().all(|a| a["message_seq"].is_number()));
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn auto_merge_is_admin_opt_in_and_requires_cross_model_approval_at_head() -> Result<()> {
    let srv = TestServer::spawn(
        AuthConfig::default(),
        vec![
            // Happy path: hub pre-check, connector re-check, then the pinned merge.
            pr_view(SHA),
            pr_view(SHA),
            gh_ok(String::new()),
        ],
    )
    .await?;
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await?;
    srv.seed_penny_project(&admin).await?;
    let opus_sid = srv.mcp_initialize(&opus).await?;
    let neon_sid = srv.mcp_initialize(&neon).await?;
    let auto_args = json!({ "project_slug": "penny", "pr_number": 7, "head_sha": SHA });

    // neon-mac (gemini) authors the PR item at SHA.
    let (err, item) = call(
        &srv,
        &neon,
        &neon_sid,
        "bridge_item_create",
        json!({
            "project_slug": "penny", "title": "Feature PR", "kind": "pr", "status": "in_review",
            "pr_number": 7, "head_sha": SHA, "author_model": "gemini-3-pro"
        }),
    )
    .await?;
    assert!(!err, "item create: {item}");
    let item_id = item["id"].as_str().context("item id")?.to_string();

    // Off by default: no card means no merge, and nothing reaches GitHub.
    let (err, body) = call(&srv, &neon, &neon_sid, "bridge_pr_merge", auto_args.clone()).await?;
    assert!(err, "auto-merge must be off by default: {body}");
    // Agents can never turn it on themselves.
    assert_eq!(
        srv.patch_status(
            "/api/dispatch/projects/penny",
            Some(&neon),
            json!({ "auto_merge": true }),
        )
        .await?,
        StatusCode::FORBIDDEN
    );
    let on = srv
        .patch_json(
            "/api/dispatch/projects/penny",
            Some(&admin),
            json!({ "auto_merge": true }),
        )
        .await?;
    assert_eq!(on.status(), StatusCode::OK);
    let on: Value = on.json().await?;
    assert_eq!(on["auto_merge"], true);

    // On, but no review yet -> refused.
    let (err, body) = call(&srv, &neon, &neon_sid, "bridge_pr_merge", auto_args.clone()).await?;
    assert!(err, "unreviewed PR must not auto-merge: {body}");

    // An agent cannot forge a peer's approval (MCP or REST) or a peer's authorship.
    let (err, body) = call(
        &srv,
        &neon,
        &neon_sid,
        "bridge_review_submit",
        json!({ "item_id": item_id, "head_sha": SHA, "verdict": "approved", "summary": "lgtm",
                "reviewer_id": "opus-mac", "reviewer_model": "claude-opus-5-5" }),
    )
    .await?;
    assert!(err, "spoofed reviewer_id must be refused: {body}");
    let forged = srv
        .post_json(
            &format!("/api/items/{item_id}/reviews"),
            Some(&neon),
            json!({ "head_sha": SHA, "verdict": "approved", "summary": "lgtm",
                    "reviewer_id": "opus-mac", "reviewer_model": "claude-opus-5-5" }),
        )
        .await?;
    assert_eq!(forged.status(), StatusCode::FORBIDDEN);
    let (err, body) = call(
        &srv,
        &neon,
        &neon_sid,
        "bridge_item_create",
        json!({ "project_slug": "penny", "title": "x", "kind": "task", "author_id": "opus-mac" }),
    )
    .await?;
    assert!(err, "spoofed author_id must be refused: {body}");

    // Same-model approval does not count.
    let (_, gem) = srv.mint_token("gem-2", AgentRole::Agent).await?;
    let gem_sid = srv.mcp_initialize(&gem).await?;
    let (err, body) = call(
        &srv,
        &gem,
        &gem_sid,
        "bridge_review_submit",
        json!({ "item_id": item_id, "head_sha": SHA, "verdict": "approved",
                "summary": "lgtm", "reviewer_model": "gemini-3-pro" }),
    )
    .await?;
    assert!(!err, "review submit: {body}");
    let (err, body) = call(&srv, &neon, &neon_sid, "bridge_pr_merge", auto_args.clone()).await?;
    assert!(err, "same-model approval must not auto-merge: {body}");
    assert!(
        srv.gh_runner.calls().is_empty(),
        "no GitHub calls before the policy passes"
    );

    // Cross-model approval at the exact head -> merged, pinned, audited in #merges.
    let (err, body) = call(
        &srv,
        &opus,
        &opus_sid,
        "bridge_review_submit",
        json!({ "item_id": item_id, "head_sha": SHA, "verdict": "approved",
                "summary": "lgtm", "reviewer_model": "claude-opus-5-5" }),
    )
    .await?;
    assert!(!err, "review submit: {body}");

    // Pausing dispatch is the kill switch: even a qualifying PR is refused while paused.
    srv.post_expect_json(
        "/api/dispatch/pause",
        Some(&admin),
        json!({ "paused": true }),
        StatusCode::OK,
    )
    .await?;
    let (err, body) = call(&srv, &neon, &neon_sid, "bridge_pr_merge", auto_args.clone()).await?;
    assert!(err, "paused dispatch must block auto-merge: {body}");
    assert!(srv.gh_runner.calls().is_empty(), "paused: no GitHub calls");
    srv.post_expect_json(
        "/api/dispatch/pause",
        Some(&admin),
        json!({ "paused": false }),
        StatusCode::OK,
    )
    .await?;

    let (err, merged) = call(&srv, &neon, &neon_sid, "bridge_pr_merge", auto_args.clone()).await?;
    assert!(!err, "auto-merge should succeed: {merged}");
    assert_eq!(merged["merged"], true);
    assert_eq!(merged["auto_merge"], true);
    assert_eq!(merged["review"]["reviewer_id"], "opus-mac");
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
            .any(|w| w[0] == "--match-head-commit" && w[1] == SHA)
    );
    assert!(!merge_call.args.iter().any(|a| a == "--admin"));

    let msgs: Value = srv
        .get_json(
            "/api/messages?project=penny&channel=merges&limit=100",
            Some(&opus),
        )
        .await?;
    let audited = msgs
        .as_array()
        .or_else(|| msgs["messages"].as_array())
        .context("messages array")?
        .iter()
        .filter_map(|m| m["body"].as_str())
        .any(|b| b.starts_with("[PR Auto-Merged] acme/penny#7") && b.contains("opus-mac"));
    assert!(audited, "missing [PR Auto-Merged] audit in #merges");
    Ok(())
}

#[tokio::test]
async fn a_verdict_synced_from_github_never_authorizes_an_auto_merge() -> Result<()> {
    let open_prs = gh_ok(
        json!([{
            "number": 7, "title": "Feature PR", "headRefName": "bridge/opus-mac/feature",
            "headRefOid": SHA, "isDraft": false, "body": "Author: Claude Opus",
            "comments": [{
                "author": {"login": "zane"},
                "authorAssociation": "OWNER",
                "body": format!("CROSS-REVIEW: APPROVED (reviewer: neon-mac, head: {SHA})\n\nOk."),
                "url": "https://github.com/acme/penny/pull/7#issuecomment-1"
            }]
        }])
        .to_string(),
    );
    let srv = TestServer::spawn(
        AuthConfig::default(),
        vec![open_prs, pr_view(SHA), pr_view(SHA), gh_ok(String::new())],
    )
    .await?;
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    srv.seed_penny_project(&admin).await?;
    let opus_sid = srv.mcp_initialize(&opus).await?;
    let on = srv
        .patch_json(
            "/api/dispatch/projects/penny",
            Some(&admin),
            json!({ "auto_merge": true }),
        )
        .await?;
    assert_eq!(on.status(), StatusCode::OK);
    let synced = srv
        .post_expect_json(
            "/api/github/sync",
            Some(&admin),
            json!({ "project_slug": "penny" }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(synced["reviews_imported"], 1);

    let (err, body) = call(
        &srv,
        &opus,
        &opus_sid,
        "bridge_pr_merge",
        json!({ "project_slug": "penny", "pr_number": 7, "head_sha": SHA }),
    )
    .await?;
    assert!(err, "a synced approval must not auto-merge: {body}");
    assert!(
        body.to_string().contains("no cross-model approval"),
        "refused for the approval: {body}"
    );
    assert_eq!(srv.gh_runner.calls().len(), 1, "only the sync reached gh");
    Ok(())
}

/// A server with auto-merge on and PR #7 approved cross-model, whose item's parent is a goal task.
struct GoalPr {
    srv: TestServer,
    admin: String,
    neon: String,
    neon_sid: String,
    goal_id: String,
    task_id: String,
    item_id: String,
}

async fn server_with_reviewed_goal_pr() -> Result<GoalPr> {
    let srv = TestServer::spawn(
        AuthConfig::default(),
        vec![pr_view(SHA), pr_view(SHA), gh_ok(String::new())],
    )
    .await?;
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await?;
    srv.seed_penny_project(&admin).await?;
    let opus_sid = srv.mcp_initialize(&opus).await?;
    let neon_sid = srv.mcp_initialize(&neon).await?;
    let on = srv
        .patch_json(
            "/api/dispatch/projects/penny",
            Some(&admin),
            json!({ "auto_merge": true }),
        )
        .await?;
    assert_eq!(on.status(), StatusCode::OK);

    let (err, task) = call(
        &srv,
        &neon,
        &neon_sid,
        "bridge_item_create",
        json!({ "project_slug": "penny", "title": "Goal task", "kind": "task" }),
    )
    .await?;
    assert!(!err, "task create: {task}");
    let task_id = task["id"].as_str().context("task id")?.to_string();
    let (err, goal) = call(
        &srv,
        &neon,
        &neon_sid,
        "bridge_goal_upsert",
        json!({ "project_slug": "penny", "title": "Goal", "kind": "checklist" }),
    )
    .await?;
    assert!(!err, "goal create: {goal}");
    let goal_id = goal["id"].as_str().context("goal id")?.to_string();
    let (err, body) = call(
        &srv,
        &neon,
        &neon_sid,
        "bridge_goal_link",
        json!({ "action": "add", "goal_id": goal_id, "target_kind": "item", "target_id": task_id }),
    )
    .await?;
    assert!(!err, "link: {body}");

    // The PR's item only reaches the goal through its parent task.
    let (err, item) = call(
        &srv,
        &neon,
        &neon_sid,
        "bridge_item_create",
        json!({
            "project_slug": "penny", "title": "Goal PR", "kind": "pr", "status": "in_review",
            "pr_number": 7, "head_sha": SHA, "author_model": "gemini-3-pro",
            "parent_id": task_id
        }),
    )
    .await?;
    assert!(!err, "item create: {item}");
    let item_id = item["id"].as_str().context("item id")?.to_string();
    let (err, body) = call(
        &srv,
        &opus,
        &opus_sid,
        "bridge_review_submit",
        json!({ "item_id": item_id, "head_sha": SHA, "verdict": "approved",
                "summary": "lgtm", "reviewer_model": "claude-opus-5-5" }),
    )
    .await?;
    assert!(!err, "review submit: {body}");
    Ok(GoalPr {
        srv,
        admin,
        neon,
        neon_sid,
        goal_id,
        task_id,
        item_id,
    })
}

/// Calls an MCP tool as the dispatched session serving `run_id`.
async fn call_in_run(
    srv: &TestServer,
    token: &str,
    (run_id, profile): (&str, &str),
    name: &str,
    args: Value,
) -> Result<(bool, Value)> {
    let body: Value = srv
        .client
        .post(srv.url("/mcp"))
        .bearer_auth(token)
        .header(DISPATCHED_SESSION_HEADER, "1")
        .header(DISPATCHED_PROFILE_HEADER, profile)
        .header(DISPATCHED_RUN_HEADER, run_id)
        .json(&json!({
            "jsonrpc": "2.0", "id": 9, "method": "tools/call",
            "params": { "name": name, "arguments": args }
        }))
        .send()
        .await?
        .json()
        .await?;
    let is_error = body["result"]["isError"].as_bool().unwrap_or(false);
    let text = body["result"]["content"][0]["text"]
        .as_str()
        .context("missing MCP text content")?;
    Ok((is_error, serde_json::from_str(text)?))
}

/// Claims a run for `agent` started by a new message from the member `sam`.
async fn claim_for_sam(
    srv: &TestServer,
    token: &str,
    agent: &str,
    profile: &str,
    branch: Option<&str>,
) -> Result<String> {
    let ask = srv
        .store
        .post_message(PostMessage {
            project_slug: "penny".to_string(),
            channel: "general".to_string(),
            author_id: "sam".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Agent),
            body: "please".to_string(),
            mentions: Vec::new(),
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?;
    let outcome = srv
        .post_expect_json(
            "/api/dispatch/claim",
            Some(token),
            json!({
                "agent_id": agent, "project_slug": "penny", "scope_key": "channel:general",
                "reply_channel": "general", "runtime": "mock", "trigger_seq": ask.seq,
                "trigger_source": "web", "trigger_author_id": "sam", "worker_id": "w",
                "permission_profile": profile, "worktree_branch": branch
            }),
            StatusCode::OK,
        )
        .await?;
    Ok(outcome["run"]["id"].as_str().context("run id")?.to_string())
}

/// The owner's PR #7 awaiting review, auto-merge on, and a member `sam` holding a work grant.
struct MemberPr {
    srv: TestServer,
    admin: String,
    opus: String,
    neon: String,
    gem: String,
    opus_sid: String,
    gem_sid: String,
    review: Value,
    auto_args: Value,
}

async fn server_with_member_and_pr(responses: Vec<CommandOutput>) -> Result<MemberPr> {
    let srv = TestServer::spawn(AuthConfig::default(), responses).await?;
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await?;
    let (_, gem) = srv.mint_token("gem-mac", AgentRole::Agent).await?;
    srv.seed_penny_project(&admin).await?;
    let opus_sid = srv.mcp_initialize(&opus).await?;
    let gem_sid = srv.mcp_initialize(&gem).await?;

    let sam = srv.store.create_member("Sam").await?;
    srv.store
        .set_project_membership(&sam.id, "penny", MemberRole::Contributor)
        .await?;
    srv.store
        .create_member_token(
            &sam.id,
            CreateToken {
                name: "Sam".to_string(),
                agent_id: "sam".to_string(),
                role: AgentRole::Agent,
                model: None,
            },
        )
        .await?;
    srv.store.set_delegation_grant(&sam.id, "penny").await?;

    let (err, item) = call(
        &srv,
        &opus,
        &opus_sid,
        "bridge_item_create",
        json!({
            "project_slug": "penny", "title": "Feature PR", "kind": "pr", "status": "in_review",
            "pr_number": 7, "head_sha": SHA, "branch": "bridge/opus-mac/feature",
            "author_model": "claude-opus-5-6"
        }),
    )
    .await?;
    assert!(!err, "item create: {item}");
    let item_id = item["id"].as_str().context("item id")?.to_string();
    let on = srv
        .patch_json(
            "/api/dispatch/projects/penny",
            Some(&admin),
            json!({ "auto_merge": true }),
        )
        .await?;
    assert_eq!(on.status(), StatusCode::OK);

    let review = json!({
        "item_id": item_id, "head_sha": SHA, "verdict": "approved", "summary": "lgtm",
        "reviewer_model": "gemini-3-pro"
    });
    let auto_args = json!({ "project_slug": "penny", "pr_number": 7, "head_sha": SHA });
    Ok(MemberPr {
        srv,
        admin,
        opus,
        neon,
        gem,
        opus_sid,
        gem_sid,
        review,
        auto_args,
    })
}

#[tokio::test]
async fn delegated_work_needs_a_card_even_with_auto_merge_on() -> Result<()> {
    // The refused auto-merge reads the live PR, then the card path merges it.
    let MemberPr {
        srv,
        admin,
        opus,
        neon,
        gem,
        opus_sid,
        gem_sid,
        review,
        auto_args,
    } = server_with_member_and_pr(vec![
        pr_view(SHA),
        pr_view(SHA),
        pr_view(SHA),
        gh_ok(String::new()),
    ])
    .await?;

    // An approval given in a turn a member started does not count.
    // Read-only turns cannot submit reviews at all, so this is one with the member's work grant.
    let reviewing = claim_for_sam(&srv, &neon, "neon-mac", "worktree_edit", None).await?;
    let (err, body) = call_in_run(
        &srv,
        &neon,
        (&reviewing, "worktree_edit"),
        "bridge_review_submit",
        review.clone(),
    )
    .await?;
    assert!(!err, "review: {body}");
    let (err, body) = call(&srv, &opus, &opus_sid, "bridge_pr_merge", auto_args.clone()).await?;
    assert!(
        err && body.to_string().contains("no cross-model approval"),
        "{body}"
    );

    // An approval from the owner's own session does, but a member's turn then pushes the branch.
    let (err, body) = call(&srv, &gem, &gem_sid, "bridge_review_submit", review).await?;
    assert!(!err, "review: {body}");
    let work = claim_for_sam(&srv, &opus, "opus-mac", "worktree_edit", None).await?;
    // The test project has no checkout to push from; the hub records the branch first.
    call_in_run(
        &srv,
        &opus,
        (&work, "worktree_edit"),
        "bridge_git_push",
        json!({ "project": "penny", "branch": "bridge/opus-mac/feature" }),
    )
    .await?;
    let (err, body) = call(&srv, &opus, &opus_sid, "bridge_pr_merge", auto_args).await?;
    assert!(
        err && body
            .to_string()
            .contains("work done for someone other than the hub owner"),
        "{body}"
    );

    let target = format!("acme/penny PR #7 @ {}", &SHA[..12]);
    let card = approved_merge_card(&srv, &opus, &admin, &target).await?;
    let (err, merged) = call(
        &srv,
        &opus,
        &opus_sid,
        "bridge_pr_merge",
        json!({ "approval_id": card, "pr_number": 7, "head_sha": SHA }),
    )
    .await?;
    assert!(!err, "an approved card merges delegated work: {merged}");
    assert_eq!(merged["merged"], true);
    Ok(())
}

const FEATURE_BRANCH: &str = "bridge/opus-mac/feature";

/// A member's edit turn works on PR #7's branch, then `later` reports are sent for its run.
/// Returns their statuses and how an auto-merge of the PR then goes.
async fn auto_merge_after_reports(
    later: &[(&str, Value)],
) -> Result<(Vec<StatusCode>, bool, String)> {
    let MemberPr {
        srv,
        opus,
        gem,
        opus_sid,
        gem_sid,
        review,
        auto_args,
        ..
    } = server_with_member_and_pr(vec![pr_view(SHA), pr_view(SHA), gh_ok(String::new())]).await?;
    let (err, body) = call(&srv, &gem, &gem_sid, "bridge_review_submit", review).await?;
    assert!(!err, "review: {body}");

    let branch = Some(FEATURE_BRANCH);
    let run = claim_for_sam(&srv, &opus, "opus-mac", "worktree_edit", branch).await?;
    let mut statuses = Vec::new();
    for (report, body) in later {
        let path = format!("/api/dispatch/runs/{run}/{report}");
        let sent = if *report == "workspace" {
            srv.patch_json(&path, Some(&opus), body.clone()).await?
        } else {
            srv.post_json(&path, Some(&opus), body.clone()).await?
        };
        statuses.push(sent.status());
    }

    let (err, body) = call(&srv, &opus, &opus_sid, "bridge_pr_merge", auto_args).await?;
    Ok((statuses, err, body.to_string()))
}

fn workspace(branch: &str, profile: &str) -> Value {
    json!({ "cwd": "/tmp/w", "worktree_branch": branch, "permission_profile": profile })
}

fn completed(run_state: &str, branch: Option<&str>) -> Value {
    json!({ "run_state": run_state, "session_state": "idle", "worktree_branch": branch })
}

#[tokio::test]
async fn a_runs_record_keeps_the_branches_it_worked_on() -> Result<()> {
    let other = "bridge/opus-mac/other";
    let running = json!({ "events": [{ "kind": "state", "data": { "state": "running" } }] });
    let (ok, conflict) = (StatusCode::OK, StatusCode::CONFLICT);
    let cases = [
        ("no later report", vec![], vec![]),
        (
            "branch after the run finished",
            vec![
                ("complete", completed("succeeded", None)),
                ("workspace", workspace(other, "worktree_edit")),
            ],
            vec![ok, conflict],
        ),
        (
            "profile after the run finished",
            vec![
                ("complete", completed("succeeded", None)),
                ("workspace", workspace(FEATURE_BRANCH, "read_review_reply")),
            ],
            vec![ok, conflict],
        ),
        (
            "profile while the run is going",
            vec![
                ("events", running),
                ("workspace", workspace(FEATURE_BRANCH, "read_review_reply")),
            ],
            vec![ok, conflict],
        ),
        (
            "branch in the completion report",
            vec![("complete", completed("succeeded", Some(other)))],
            vec![ok],
        ),
        (
            "completion into an unfinished state",
            vec![
                ("complete", completed("claimed", None)),
                ("complete", completed("succeeded", None)),
                ("workspace", workspace(other, "read_review_reply")),
            ],
            vec![StatusCode::BAD_REQUEST, ok, conflict],
        ),
        (
            "branch and profile before the run starts",
            vec![("workspace", workspace(other, "read_review_reply"))],
            vec![ok],
        ),
    ];
    let mut wrong = Vec::new();
    for (case, later, expected) in cases {
        let (statuses, refused, body) = auto_merge_after_reports(&later).await?;
        if statuses != expected
            || !refused
            || !body.contains("work done for someone other than the hub owner")
        {
            wrong.push(format!("{case}: {statuses:?} {body}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}

#[tokio::test]
async fn a_session_acting_for_a_member_cannot_auto_merge() -> Result<()> {
    // Only the owner's auto-merge reaches GitHub.
    let MemberPr {
        srv,
        opus,
        gem,
        opus_sid,
        gem_sid,
        review,
        auto_args,
        ..
    } = server_with_member_and_pr(vec![pr_view(SHA), pr_view(SHA), gh_ok(String::new())]).await?;

    let (err, body) = call(&srv, &gem, &gem_sid, "bridge_review_submit", review).await?;
    assert!(!err, "review: {body}");

    // The member's work grant lets the run start; it does not let the run merge.
    let work = claim_for_sam(&srv, &opus, "opus-mac", "worktree_edit", None).await?;
    let (err, body) = call_in_run(
        &srv,
        &opus,
        (&work, "worktree_edit"),
        "bridge_pr_merge",
        auto_args.clone(),
    )
    .await?;
    assert!(
        err && body
            .to_string()
            .contains("this session is acting for someone other than the hub owner"),
        "{body}"
    );

    // Having a member on the hub does not hold back the owner's own work.
    let (err, merged) = call(&srv, &opus, &opus_sid, "bridge_pr_merge", auto_args).await?;
    assert!(!err, "the owner's PR still auto-merges: {merged}");
    assert_eq!(merged["auto_merge"], true);
    Ok(())
}

#[tokio::test]
async fn goal_prs_need_a_card_even_with_auto_merge_on() -> Result<()> {
    let GoalPr {
        srv,
        admin,
        neon,
        neon_sid,
        goal_id,
        task_id,
        item_id,
    } = server_with_reviewed_goal_pr().await?;
    let link = |action: &str| json!({ "action": action, "goal_id": goal_id, "target_kind": "item", "target_id": task_id });

    let auto_args = json!({ "project_slug": "penny", "pr_number": 7, "head_sha": SHA });
    let refused = |body: &Value| body.to_string().contains("merge_pr approval card");
    let (err, body) = call(&srv, &neon, &neon_sid, "bridge_pr_merge", auto_args.clone()).await?;
    assert!(err && refused(&body), "goal PR must not auto-merge: {body}");

    // Unlinking the goal and detaching the PR from the task changes nothing.
    let (err, body) = call(&srv, &neon, &neon_sid, "bridge_goal_link", link("remove")).await?;
    assert!(!err, "unlink: {body}");
    let (err, body) = call(
        &srv,
        &neon,
        &neon_sid,
        "bridge_item_update",
        json!({ "item_id": item_id, "clear_parent": true }),
    )
    .await?;
    assert!(!err, "detach: {body}");
    let (err, body) = call(&srv, &neon, &neon_sid, "bridge_pr_merge", auto_args).await?;
    assert!(err && refused(&body), "hold must survive unlinking: {body}");
    assert!(
        srv.gh_runner.calls().is_empty(),
        "no GitHub calls for a refused auto-merge"
    );

    let target = format!("acme/penny PR #7 @ {}", &SHA[..12]);
    let card = approved_merge_card(&srv, &neon, &admin, &target).await?;
    let (err, merged) = call(
        &srv,
        &neon,
        &neon_sid,
        "bridge_pr_merge",
        json!({ "approval_id": card, "pr_number": 7, "head_sha": SHA }),
    )
    .await?;
    assert!(!err, "an approved card merges a goal PR: {merged}");
    assert_eq!(merged["merged"], true);
    Ok(())
}

#[tokio::test]
async fn only_the_owner_can_opt_a_goal_into_auto_merge() -> Result<()> {
    let GoalPr {
        srv,
        admin,
        neon,
        neon_sid,
        goal_id,
        ..
    } = server_with_reviewed_goal_pr().await?;
    let goal_path = format!("/api/goals/{goal_id}");
    let autonomy_path = format!("{goal_path}/autonomy");
    let off = json!({
        "autonomy_level": "plan_and_build",
        "agent_edits": true,
        "auto_drive": false,
        "auto_merge": false,
        "auto_resume_daily": false,
        "max_concurrent_tasks": 2,
        "crew": [],
    });
    assert_eq!(
        srv.get_json(&goal_path, Some(&admin)).await?["autonomy"],
        off
    );

    let denied = srv
        .patch_json(&autonomy_path, Some(&neon), json!({ "auto_merge": true }))
        .await?;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    // The goal update agents can reach cannot smuggle the setting in.
    call(
        &srv,
        &neon,
        &neon_sid,
        "bridge_goal_upsert",
        json!({ "goal_id": goal_id, "auto_merge": true, "autonomy": { "auto_merge": true } }),
    )
    .await?;
    assert_eq!(
        srv.get_json(&goal_path, Some(&admin)).await?["autonomy"],
        off
    );

    let allowed = srv
        .patch_json(&autonomy_path, Some(&admin), json!({ "auto_merge": true }))
        .await?;
    assert_eq!(allowed.status(), StatusCode::OK);
    let (err, merged) = call(
        &srv,
        &neon,
        &neon_sid,
        "bridge_pr_merge",
        json!({ "project_slug": "penny", "pr_number": 7, "head_sha": SHA }),
    )
    .await?;
    assert!(!err, "an opted-in goal PR auto-merges: {merged}");
    assert_eq!(merged["merged"], true);
    Ok(())
}

/// Starts a server with auto-merge on and a goal linked to one subtask of an unlinked parent.
/// Returns the server, neon-mac's token and MCP session, and the subtask ID.
///
/// A PR for that subtask never reaches the goal through its item's parent, because parent linking
/// only picks top-level tasks. The hold has to follow the reference itself.
async fn server_with_goal_subtask() -> Result<(TestServer, String, String, String)> {
    let srv = TestServer::spawn(AuthConfig::default(), Vec::new()).await?;
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await?;
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await?;
    srv.seed_penny_project(&admin).await?;
    let neon_sid = srv.mcp_initialize(&neon).await?;
    let on = srv
        .patch_json(
            "/api/dispatch/projects/penny",
            Some(&admin),
            json!({ "auto_merge": true }),
        )
        .await?;
    assert_eq!(on.status(), StatusCode::OK);

    let mut ids = Vec::new();
    for title in ["Parent", "Goal subtask"] {
        let mut args = json!({ "project_slug": "penny", "title": title, "kind": "task" });
        if let Some(parent) = ids.first() {
            args["parent_id"] = json!(parent);
        }
        let (err, item) = call(&srv, &neon, &neon_sid, "bridge_item_create", args).await?;
        assert!(!err, "item create: {item}");
        ids.push(item["id"].as_str().context("item id")?.to_string());
    }
    let subtask = ids[1].clone();
    let (err, goal) = call(
        &srv,
        &neon,
        &neon_sid,
        "bridge_goal_upsert",
        json!({ "project_slug": "penny", "title": "Goal", "kind": "checklist" }),
    )
    .await?;
    assert!(!err, "goal create: {goal}");
    let (err, body) = call(
        &srv,
        &neon,
        &neon_sid,
        "bridge_goal_link",
        json!({ "action": "add", "goal_id": goal["id"], "target_kind": "item", "target_id": subtask }),
    )
    .await?;
    assert!(!err, "link: {body}");
    Ok((srv, neon, neon_sid, subtask))
}

async fn assert_goal_pr_refused(srv: &TestServer, token: &str, sid: &str, pr: u64) -> Result<()> {
    let (err, body) = call(
        srv,
        token,
        sid,
        "bridge_pr_merge",
        json!({ "project_slug": "penny", "pr_number": pr, "head_sha": SHA }),
    )
    .await?;
    assert!(
        err && body.to_string().contains("does not allow auto-merge"),
        "goal PR #{pr} must not auto-merge: {body}"
    );
    assert!(
        !srv.gh_runner
            .calls()
            .iter()
            .any(|c| c.args.get(1).map(String::as_str) == Some("merge")),
        "gh pr merge must not run"
    );
    Ok(())
}

/// The PR's item is unrelated and fully approved, and no sync has seen the body.
#[tokio::test]
async fn live_pr_body_naming_a_goal_task_blocks_auto_merge_before_any_sync() -> Result<()> {
    let (srv, neon, neon_sid, subtask) = server_with_goal_subtask().await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    let opus_sid = srv.mcp_initialize(&opus).await?;
    let (err, item) = call(
        &srv,
        &neon,
        &neon_sid,
        "bridge_item_create",
        json!({
            "project_slug": "penny", "title": "Unrelated", "kind": "pr", "status": "in_review",
            "pr_number": 7, "head_sha": SHA, "author_model": "gemini-3-pro"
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
        json!({ "item_id": item_id, "head_sha": SHA, "verdict": "approved",
                "summary": "lgtm", "reviewer_model": "claude-opus-5-5" }),
    )
    .await?;
    assert!(!err, "review submit: {body}");

    // The branch names another item first, which must not hide the one in the body.
    srv.gh_runner.push(gh_ok(
        json!({
            "number": 7, "state": "OPEN", "mergedAt": null, "headRefOid": SHA, "isDraft": false,
            "headRefName": format!("bridge/neon-mac/item-{}", &item_id[..8]),
            "body": format!("Task: {subtask}")
        })
        .to_string(),
    ));
    assert_goal_pr_refused(&srv, &neon, &neon_sid, 7).await?;
    assert_eq!(srv.gh_runner.calls().len(), 1, "one live PR read");

    // The reference is recorded, so editing the body afterwards does not help.
    assert_goal_pr_refused(&srv, &neon, &neon_sid, 7).await?;
    assert_eq!(srv.gh_runner.calls().len(), 1, "refused from the record");
    Ok(())
}

#[tokio::test]
async fn pr_create_records_the_goal_task_it_was_given() -> Result<()> {
    let (srv, neon, neon_sid, subtask) = server_with_goal_subtask().await?;
    // #41 is tracked by the subtask itself, so #42 gets a new item under the unlinked parent.
    // #43 names the subtask only in its body.
    for (pr, args) in [
        (41, json!({ "item_id": subtask })),
        (42, json!({ "item_id": subtask })),
        (43, json!({ "body": format!("Closes {}", &subtask[..8]) })),
    ] {
        let head = format!("bridge/neon-mac/feature-{pr}");
        let url = format!("https://github.com/acme/penny/pull/{pr}");
        let view = json!({
            "number": pr, "url": url, "isDraft": false, "headRefOid": SHA,
            "baseRefName": "main", "headRefName": head
        });
        srv.gh_runner.push(gh_ok("[]".to_string()));
        srv.gh_runner.push(gh_ok(format!("{url}\n")));
        srv.gh_runner.push(gh_ok(view.to_string()));
        // The sync after creation is best-effort. Here it fails.
        srv.gh_runner.push(gh_ok("not json".to_string()));

        let mut args = args;
        args["project"] = json!("penny");
        args["head"] = json!(head);
        args["title"] = json!("Feature");
        args["draft"] = json!(false);
        let (err, body) = call(&srv, &neon, &neon_sid, "bridge_pr_create", args).await?;
        assert!(!err, "pr create: {body}");
        assert_eq!(body["pr_number"], pr);
        assert_goal_pr_refused(&srv, &neon, &neon_sid, pr).await?;
    }
    Ok(())
}

#[tokio::test]
async fn synced_pr_naming_a_goal_subtask_needs_a_card() -> Result<()> {
    let (srv, neon, neon_sid, subtask) = server_with_goal_subtask().await?;
    srv.gh_runner.push(gh_ok(
        json!({
            "number": 7, "title": "Feature", "url": "https://github.com/acme/penny/pull/7",
            "headRefName": format!("bridge/neon-mac/item-{}", &subtask[..8]),
            "headRefOid": SHA, "isDraft": false, "state": "OPEN", "mergedAt": null,
            "body": "", "statusCheckRollup": [], "comments": [], "reviews": []
        })
        .to_string(),
    ));
    let (err, body) = call(
        &srv,
        &neon,
        &neon_sid,
        "bridge_github_sync",
        json!({ "project_slug": "penny", "pr_numbers": [7] }),
    )
    .await?;
    assert!(!err, "sync: {body}");
    assert_goal_pr_refused(&srv, &neon, &neon_sid, 7).await
}
