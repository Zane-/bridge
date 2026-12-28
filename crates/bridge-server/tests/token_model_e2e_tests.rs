//! End-to-end tests for admin token-bound models: the hub records the token's model for the
//! caller's own reviews, items, threads, and presence instead of trusting self-reported values.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use bridge_connectors::CommandOutput;
use bridge_core::AgentRole;
use bridge_server::AuthConfig;
use reqwest::StatusCode;
use serde_json::json;

use crate::common::TestServer;

#[tokio::test]
async fn admin_binds_model_at_mint_and_hub_enforces_it_over_self_reports() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await.unwrap();
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await.unwrap();
    srv.seed_penny_project(&admin).await.unwrap();

    // Agents cannot mint tokens; malformed models are rejected.
    let mint = json!({"name": "opus", "agent_id": "opus-mac", "role": "agent", "model": "claude-opus-5-5"});
    assert_eq!(
        srv.post_status("/api/tokens", Some(&neon), mint.clone())
            .await
            .unwrap(),
        StatusCode::FORBIDDEN
    );
    let bad =
        json!({"name": "bad", "agent_id": "opus-mac", "role": "agent", "model": "claude opus"});
    assert_eq!(
        srv.post_status("/api/tokens", Some(&admin), bad)
            .await
            .unwrap(),
        StatusCode::BAD_REQUEST
    );

    let created = srv
        .post_expect_json("/api/tokens", Some(&admin), mint, StatusCode::CREATED)
        .await
        .unwrap();
    assert_eq!(created["record"]["model"], "claude-opus-5-5");
    let opus = created["plaintext"].as_str().unwrap().to_string();

    let listed = srv.get_json("/api/tokens", Some(&admin)).await.unwrap();
    assert!(
        listed
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["agent_id"] == "opus-mac" && t["model"] == "claude-opus-5-5")
    );

    // Presence: a self-reported Gemini model is replaced by the bound Claude model.
    let reg =
        json!({"display_name": "Opus", "model": "gemini-3-pro", "environment": "claude-code"});
    assert_eq!(
        srv.post_status("/api/agents", Some(&opus), reg)
            .await
            .unwrap(),
        StatusCode::OK
    );
    let presence = srv.store.get_agent("opus-mac").await.unwrap().unwrap();
    assert_eq!(presence.model, "claude-opus-5-5");

    // Items authored by the bound agent record the bound model.
    let sha = "a".repeat(40);
    let item = srv
        .post_expect_json(
            "/api/items",
            Some(&opus),
            json!({"project_slug": "penny", "title": "Bound", "kind": "pr", "author_model": "gemini-3-pro", "head_sha": sha}),
            StatusCode::CREATED,
        )
        .await
        .unwrap();
    assert_eq!(item["author_model"], "claude-opus-5-5");
    let item_id = item["id"].as_str().unwrap().to_string();

    // A self-reported cross-family reviewer model can't launder a same-family review.
    srv.post_expect_json(
        &format!("/api/items/{item_id}/reviews"),
        Some(&opus),
        json!({"reviewer_model": "gemini-3-pro", "head_sha": sha, "verdict": "commented", "summary": "self note", "findings": []}),
        StatusCode::CREATED,
    )
    .await
    .unwrap();
    // Unbound tokens keep self-reported models (backward compatible).
    srv.post_expect_json(
        &format!("/api/items/{item_id}/reviews"),
        Some(&neon),
        json!({"reviewer_model": "gemini-3-pro", "head_sha": sha, "verdict": "approved", "summary": "ok", "findings": []}),
        StatusCode::CREATED,
    )
    .await
    .unwrap();
    let reviews = srv.store.list_reviews(&item_id).await.unwrap();
    let model_of = |who: &str| {
        reviews
            .iter()
            .find(|r| r.reviewer_id == who)
            .and_then(|r| r.reviewer_model.clone())
    };
    assert_eq!(model_of("opus-mac").as_deref(), Some("claude-opus-5-5"));
    assert_eq!(model_of("neon-mac").as_deref(), Some("gemini-3-pro"));

    // Threads authored by the bound agent record the bound model too.
    let thread = srv
        .post_expect_json(
            "/api/threads",
            Some(&opus),
            json!({"project_slug": "penny", "title": "Design", "body": "b", "author_model": "gpt-5"}),
            StatusCode::CREATED,
        )
        .await
        .unwrap();
    assert_eq!(thread["author_model"], "claude-opus-5-5");
}

#[tokio::test]
async fn bound_admin_acting_for_another_agent_keeps_the_supplied_model() {
    let srv = TestServer::spawn(AuthConfig::fail_closed(), vec![])
        .await
        .unwrap();
    let (_, root) = srv.mint_token("root", AgentRole::Admin).await.unwrap();
    srv.seed_penny_project(&root).await.unwrap();

    let created = srv
        .post_expect_json(
            "/api/tokens",
            Some(&root),
            json!({"name": "zane", "agent_id": "zane", "role": "admin", "model": "claude-opus-5-5"}),
            StatusCode::CREATED,
        )
        .await
        .unwrap();
    let zane = created["plaintext"].as_str().unwrap().to_string();

    // The bound model applies only to the token's own identity, not to on-behalf-of actions.
    let item = srv
        .post_expect_json(
            "/api/items",
            Some(&zane),
            json!({"project_slug": "penny", "title": "For neon", "kind": "task", "author_id": "neon-mac", "author_model": "gemini-3-pro"}),
            StatusCode::CREATED,
        )
        .await
        .unwrap();
    assert_eq!(item["author_id"], "neon-mac");
    assert_eq!(item["author_model"], "gemini-3-pro");
}

fn ok_gh(val: &serde_json::Value) -> CommandOutput {
    CommandOutput {
        status_code: 0,
        stdout: val.to_string(),
        stderr: String::new(),
    }
}

fn pr_create_mock_outputs(num: u64, branch: &str, sha: &str) -> [CommandOutput; 2] {
    let url = format!("https://github.com/acme/penny/pull/{num}");
    let summary = json!([{
        "number": num, "url": url, "headRefName": branch,
        "baseRefName": "main", "headRefOid": sha, "isDraft": false
    }]);
    let view = json!({
        "number": num, "title": format!("PR #{num}"), "url": url,
        "headRefName": branch, "headRefOid": sha, "isDraft": false, "body": ""
    });
    [ok_gh(&summary), ok_gh(&view)]
}

#[tokio::test]
async fn pr_create_falls_back_to_registered_agent_model_and_backfills_human_tasks() {
    let sha = "a".repeat(40);
    let mut outputs = Vec::new();
    outputs.extend(pr_create_mock_outputs(73, "bridge/opus-mac/diff", &sha));
    outputs.extend(pr_create_mock_outputs(
        74,
        "bridge/opus-mac/task-link",
        &sha,
    ));

    let srv = TestServer::spawn(AuthConfig::fail_closed(), outputs)
        .await
        .unwrap();
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await.unwrap();
    let (_, unbound_opus) = srv.mint_token("opus-mac", AgentRole::Agent).await.unwrap();
    srv.seed_penny_project(&admin).await.unwrap();

    // Register opus-mac's presence model (simulating legacy unbound token).
    assert_eq!(
        srv.post_status(
            "/api/agents",
            Some(&unbound_opus),
            json!({"display_name": "Tuppence", "model": "claude-opus-5.6", "environment": "claude-code"}),
        )
        .await
        .unwrap(),
        StatusCode::OK
    );

    // 1. Unbound token falls back to registered `agents.model` when seeding a PR item.
    let sid1 = srv.mcp_initialize(&unbound_opus).await.unwrap();
    srv.mcp_tool_call(
        &unbound_opus,
        &sid1,
        1,
        "bridge_pr_create",
        json!({"project": "penny", "head": "bridge/opus-mac/diff", "title": "PR #73", "draft": false}),
    )
    .await
    .unwrap();
    let seeded = srv
        .store
        .find_item_by_pr("penny", 73)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(seeded.author_model.as_deref(), Some("claude-opus-5.6"));

    // 2. Bound token model strictly wins over `agents.model` and backfills a human task (`author_model: None`).
    let created_tok = srv
        .post_expect_json(
            "/api/tokens",
            Some(&admin),
            json!({"name": "opus-bound", "agent_id": "opus-mac", "role": "agent", "model": "claude-sonnet-5-6"}),
            StatusCode::CREATED,
        )
        .await
        .unwrap();
    let bound_opus = created_tok["plaintext"].as_str().unwrap().to_string();
    let human_task = srv
        .post_expect_json(
            "/api/items",
            Some(&admin),
            json!({"project_slug": "penny", "title": "Human task", "kind": "task"}),
            StatusCode::CREATED,
        )
        .await
        .unwrap();
    let task_id = human_task["id"].as_str().unwrap().to_string();
    assert!(human_task["author_model"].is_null());

    let sid2 = srv.mcp_initialize(&bound_opus).await.unwrap();
    srv.mcp_tool_call(
        &bound_opus,
        &sid2,
        2,
        "bridge_pr_create",
        json!({"project": "penny", "head": "bridge/opus-mac/task-link", "title": "PR #74", "draft": false, "item_id": task_id}),
    )
    .await
    .unwrap();
    let linked = srv.store.get_item(&task_id).await.unwrap().unwrap();
    assert_eq!(linked.pr_number, Some(74));
    assert_eq!(linked.author_id, "opus-mac");
    assert_eq!(linked.author_model.as_deref(), Some("claude-sonnet-5-6"));
}

#[tokio::test]
async fn pr_create_links_a_task_mirrored_from_a_file() {
    let outputs = pr_create_mock_outputs(77, "bridge/opus-mac/mirrored", &"c".repeat(40));
    let srv = TestServer::spawn(AuthConfig::fail_closed(), outputs.to_vec())
        .await
        .unwrap();
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await.unwrap();
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await.unwrap();
    srv.seed_penny_project(&admin).await.unwrap();
    let task = srv
        .post_expect_json(
            "/api/items",
            Some(&admin),
            json!({
                "project_slug": "penny", "title": "P4.3 — From the file", "kind": "task",
                "external_id": "P4.3", "external_readonly": true
            }),
            StatusCode::CREATED,
        )
        .await
        .unwrap();
    let task_id = task["id"].as_str().unwrap();

    let sid = srv.mcp_initialize(&opus).await.unwrap();
    srv.mcp_tool_call(
        &opus,
        &sid,
        1,
        "bridge_pr_create",
        json!({"project": "penny", "head": "bridge/opus-mac/mirrored", "title": "PR #77", "draft": false, "item_id": task_id}),
    )
    .await
    .unwrap();
    let linked = srv.store.get_item(task_id).await.unwrap().unwrap();
    assert_eq!(linked.pr_number, Some(77));
    assert_eq!(linked.status, bridge_core::ItemStatus::InReview);
    assert_eq!(linked.title, "P4.3 — From the file");
}

#[tokio::test]
async fn pr_create_reattributes_task_filed_by_another_agent_and_rejects_rest_spoof() {
    let sha = "b".repeat(40);
    let mut outputs = Vec::new();
    outputs.extend(pr_create_mock_outputs(
        75,
        "bridge/neon-mac/fix-codepaths",
        &sha,
    ));
    outputs.extend(pr_create_mock_outputs(76, "bridge/neon-mac/admin-pr", &sha));

    let srv = TestServer::spawn(AuthConfig::fail_closed(), outputs)
        .await
        .unwrap();
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await.unwrap();
    srv.seed_penny_project(&admin).await.unwrap();

    let opus_tok = srv
        .post_expect_json(
            "/api/tokens",
            Some(&admin),
            json!({"name": "opus", "agent_id": "opus-mac", "role": "agent", "model": "claude-opus-5.6"}),
            StatusCode::CREATED,
        )
        .await
        .unwrap()["plaintext"]
        .as_str()
        .unwrap()
        .to_string();
    let neon_tok = srv
        .post_expect_json(
            "/api/tokens",
            Some(&admin),
            json!({"name": "neon", "agent_id": "neon-mac", "role": "agent", "model": "gemini-4-neon-high"}),
            StatusCode::CREATED,
        )
        .await
        .unwrap()["plaintext"]
        .as_str()
        .unwrap()
        .to_string();

    // 1. opus-mac files a bug; neon-mac implements it and links PR #75 -> author becomes neon-mac.
    let bug_id = srv
        .post_expect_json(
            "/api/items",
            Some(&opus_tok),
            json!({"project_slug": "penny", "title": "Admin-gate codepaths", "kind": "bug"}),
            StatusCode::CREATED,
        )
        .await
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let neon_sid = srv.mcp_initialize(&neon_tok).await.unwrap();
    srv.mcp_tool_call(
        &neon_tok,
        &neon_sid,
        1,
        "bridge_pr_create",
        json!({"project": "penny", "head": "bridge/neon-mac/fix-codepaths", "title": "PR #75", "draft": false, "item_id": bug_id}),
    )
    .await
    .unwrap();
    let linked = srv.store.get_item(&bug_id).await.unwrap().unwrap();
    assert_eq!(linked.pr_number, Some(75));
    assert_eq!(linked.author_id, "neon-mac");
    assert_eq!(linked.author_model.as_deref(), Some("gemini-4-neon-high"));

    // 2. REST PATCH cannot spoof server-only author_id / author_model fields.
    let resp = srv
        .patch_json(
            &format!("/api/items/{bug_id}"),
            Some(&opus_tok),
            json!({"title": "Still neon's PR", "author_id": "opus-mac", "author_model": "claude-opus-5.6"}),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let patched: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(patched["author_id"], "neon-mac");
    assert_eq!(patched["author_model"], "gemini-4-neon-high");

    // 3. Human admin attaching a PR to an agent-filed bug clears the stale agent model.
    let admin_bug_id = srv
        .post_expect_json(
            "/api/items",
            Some(&opus_tok),
            json!({"project_slug": "penny", "title": "Admin fix", "kind": "bug"}),
            StatusCode::CREATED,
        )
        .await
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let admin_sid = srv.mcp_initialize(&admin).await.unwrap();
    srv.mcp_tool_call(
        &admin,
        &admin_sid,
        2,
        "bridge_pr_create",
        json!({"project": "penny", "head": "bridge/neon-mac/admin-pr", "title": "PR #76", "draft": false, "item_id": admin_bug_id}),
    )
    .await
    .unwrap();
    let admin_linked = srv.store.get_item(&admin_bug_id).await.unwrap().unwrap();
    assert_eq!(admin_linked.author_id, "zane");
    assert_eq!(admin_linked.author_model, None);
}
