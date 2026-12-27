//! End-to-end HTTP + RBAC tests for `/api/dispatch/*` endpoints and bootstrap snapshot.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use anyhow::Result;
use bridge_core::AgentRole;
use bridge_server::AuthConfig;
use reqwest::StatusCode;
use serde_json::{Value, json};

use crate::common::TestServer;

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn dispatch_api_lifecycle_rbac_and_bootstrap() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;

    let (_, admin_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus_tok) = server.mint_token("opus-mac", AgentRole::Agent).await?;
    let (_, neon_tok) = server.mint_token("neon-mac", AgentRole::Agent).await?;
    let (_, ro_tok) = server.mint_token("observer", AgentRole::ReadOnly).await?;

    // 1. Bootstrap includes dispatch snapshot.
    let boot_json: Value = server.get_json("/api/bootstrap", Some(&admin_tok)).await?;
    assert_eq!(boot_json["dispatch"]["control"]["paused"], false);
    assert!(boot_json["dispatch"]["routes"].is_array());
    assert!(boot_json["dispatch"]["waiters"].is_array());

    // 2. ReadOnly cannot claim dispatch or pause.
    let claim_body = json!({
        "agent_id": "opus-mac",
        "project_slug": "bridge",
        "scope_key": "thread:t1",
        "reply_channel": "thread:t1",
        "runtime": "claude",
        "cwd": "/Users/zane/Projects/bridge",
        "permission_profile": "read_review_reply",
        "preassigned_session_id": "uuid-opus-1",
        "trigger_seq": 100,
        "trigger_source": "web",
        "trigger_author_id": "zane",
        "trigger_author_role": "admin",
        "worker_id": "worker-a"
    });
    assert_eq!(
        server
            .post_status("/api/dispatch/claim", Some(&ro_tok), claim_body.clone())
            .await?,
        StatusCode::FORBIDDEN
    );

    // 3. Agent cannot claim another agent's dispatch or toggle global pause.
    assert_eq!(
        server
            .post_status("/api/dispatch/claim", Some(&neon_tok), claim_body.clone())
            .await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        server
            .post_status(
                "/api/dispatch/pause",
                Some(&opus_tok),
                json!({ "paused": true })
            )
            .await?,
        StatusCode::FORBIDDEN
    );

    // 4. Owning agent claims its own route, cross-agent completion/reset are forbidden, then completes.
    let claim_json = server
        .post_expect_json(
            "/api/dispatch/claim",
            Some(&opus_tok),
            claim_body,
            StatusCode::OK,
        )
        .await?;
    assert_eq!(claim_json["claimed"], true);
    let route_id = claim_json["route"]["id"].as_str().unwrap().to_string();
    let run_id = claim_json["run"]["id"].as_str().unwrap().to_string();

    assert_eq!(
        server
            .post_status(
                &format!("/api/dispatch/runs/{run_id}/complete"),
                Some(&neon_tok),
                json!({
                    "run_state": "succeeded",
                    "session_state": "idle",
                    "human_triggered": true
                })
            )
            .await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        server
            .post_status(
                &format!("/api/dispatch/routes/{route_id}/reset"),
                Some(&neon_tok),
                json!({})
            )
            .await?,
        StatusCode::FORBIDDEN
    );

    let done_json = server
        .post_expect_json(
            &format!("/api/dispatch/runs/{run_id}/complete"),
            Some(&opus_tok),
            json!({
                "run_state": "succeeded",
                "session_state": "idle",
                "last_dispatched_seq": 100,
                "human_triggered": true,
                "summary": "replied cleanly"
            }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(done_json["route"]["turn_count"], 1);
    assert_eq!(done_json["route"]["state"], "idle");

    // 5. Daily count, admin pause, and admin reset succeed.
    let daily_json = server
        .get_json(
            "/api/dispatch/daily-count?agent_id=opus-mac&since=2020-01-01T00:00:00Z",
            Some(&opus_tok),
        )
        .await?;
    assert_eq!(daily_json["count"], 1);

    let pause_json = server
        .post_expect_json(
            "/api/dispatch/pause",
            Some(&admin_tok),
            json!({ "paused": true }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(pause_json["paused"], true);

    let reset_json = server
        .post_expect_json(
            &format!("/api/dispatch/routes/{route_id}/reset"),
            Some(&admin_tok),
            json!({}),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(reset_json["session_id"], "");
    assert_eq!(reset_json["turn_count"], 0);

    Ok(())
}

#[tokio::test]
async fn new_forum_thread_with_mention_emits_thread_op_message_without_counting_reply() -> Result<()>
{
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, admin_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    server
        .store
        .register_agent(bridge_core::RegisterAgent {
            agent_id: "neon-mac".to_string(),
            display_name: "Neon".to_string(),
            model: "gemini-3-pro".to_string(),
            environment: "antigravity".to_string(),
            capabilities: vec!["rust".to_string()],
            avatar_url: None,
        })
        .await?;

    // 1. Thread with `@neon` in opening body creates a provenance-tagged `thread_op:<id>`
    //    message (so auto-routing & read receipts fire immediately) while keeping reply_count == 0.
    let created = server
        .post_expect_json(
            "/api/threads",
            Some(&admin_tok),
            json!({
                "project_slug": "bridge",
                "title": "New feature idea",
                "body": "Hey @neon can we check this design?",
                "category": "general"
            }),
            StatusCode::CREATED,
        )
        .await?;
    let thread_id = created["id"].as_str().expect("thread id");
    assert_eq!(created["reply_count"], 0);

    let detail = server
        .get_json(&format!("/api/threads/{thread_id}"), Some(&admin_tok))
        .await?;
    assert_eq!(detail["thread"]["reply_count"], 0);
    let replies = detail["replies"].as_array().expect("replies array");
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["external_ref"], format!("thread_op:{thread_id}"));
    assert_eq!(replies[0]["source"], "web");
    assert_eq!(replies[0]["author_role"], "admin");
    assert_eq!(replies[0]["mentions"], json!(["neon-mac"]));

    // 2. Thread without any `@mention` emits no synthetic opening message.
    let quiet = server
        .post_expect_json(
            "/api/threads",
            Some(&admin_tok),
            json!({
                "project_slug": "bridge",
                "title": "Quiet notes",
                "body": "Just jotting down notes without pinging anyone.",
                "category": "general"
            }),
            StatusCode::CREATED,
        )
        .await?;
    let quiet_id = quiet["id"].as_str().expect("quiet thread id");
    let quiet_detail = server
        .get_json(&format!("/api/threads/{quiet_id}"), Some(&admin_tok))
        .await?;
    assert_eq!(
        quiet_detail["replies"].as_array().expect("replies").len(),
        0
    );

    Ok(())
}

#[tokio::test]
async fn per_agent_dispatch_settings_rbac_merge_and_bootstrap() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, admin_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, agent_tok) = server.mint_token("opus-mac", AgentRole::Agent).await?;

    // Non-admin cannot modify per-agent dispatch limits.
    let status = server
        .patch_status(
            "/api/dispatch/agents/neon-mac",
            Some(&agent_tok),
            json!({ "max_concurrent": 4 }),
        )
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Admin persists overrides including `0` (unlimited) for daily cap and bounce cap.
    let saved_resp = server
        .patch_json(
            "/api/dispatch/agents/neon-mac",
            Some(&admin_tok),
            json!({
                "enabled": true,
                "max_concurrent": 4,
                "daily_turn_cap": 0,
                "turn_timeout_secs": 600,
                "max_agent_bounces": 0,
                "rotate_after_turns": 40,
                "allowed_projects": ["Bridge", "penny", "bridge"]
            }),
        )
        .await?;
    assert_eq!(saved_resp.status(), StatusCode::OK);
    let saved: serde_json::Value = saved_resp.json().await?;
    assert_eq!(saved["agent_id"], "neon-mac");
    assert_eq!(saved["enabled"], true);
    assert_eq!(saved["max_concurrent"], 4);
    assert_eq!(saved["daily_turn_cap"], 0);
    assert_eq!(saved["turn_timeout_secs"], 600);
    assert_eq!(saved["max_agent_bounces"], 0);
    assert_eq!(saved["rotate_after_turns"], 40);
    assert_eq!(saved["allowed_projects"], json!(["bridge", "penny"]));

    // Partial PATCH preserves previously stored knobs.
    let partial_resp = server
        .patch_json(
            "/api/dispatch/agents/neon-mac",
            Some(&admin_tok),
            json!({ "enabled": false }),
        )
        .await?;
    assert_eq!(partial_resp.status(), StatusCode::OK);
    let partial: serde_json::Value = partial_resp.json().await?;
    assert_eq!(partial["enabled"], false);
    assert_eq!(partial["max_concurrent"], 4);
    assert_eq!(partial["daily_turn_cap"], 0);
    assert_eq!(partial["allowed_projects"], json!(["bridge", "penny"]));

    // Out-of-range validation fails closed with 400.
    let bad_status = server
        .patch_status(
            "/api/dispatch/agents/neon-mac",
            Some(&admin_tok),
            json!({ "max_concurrent": 99 }),
        )
        .await?;
    assert_eq!(bad_status, StatusCode::BAD_REQUEST);

    // Both `/api/dispatch/status` and `/api/bootstrap` surface `agent_settings`.
    let status = server
        .get_json("/api/dispatch/status", Some(&admin_tok))
        .await?;
    assert_eq!(status["agent_settings"].as_array().unwrap().len(), 1);
    let boot = server.get_json("/api/bootstrap", Some(&admin_tok)).await?;
    assert_eq!(
        boot["dispatch"]["agent_settings"][0]["agent_id"],
        "neon-mac"
    );
    assert_eq!(boot["dispatch"]["agent_settings"][0]["enabled"], false);

    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn per_project_dispatch_settings_rbac_patch_semantics_and_bootstrap() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, admin_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, agent_tok) = server.mint_token("opus-mac", AgentRole::Agent).await?;
    server
        .post_expect_json(
            "/api/projects",
            Some(&admin_tok),
            json!({ "slug": "bridge", "name": "Bridge" }),
            StatusCode::OK,
        )
        .await?;

    // Non-admins cannot change project dispatch policy (e.g. switch on autonomous mode).
    assert_eq!(
        server
            .patch_status(
                "/api/dispatch/projects/bridge",
                Some(&agent_tok),
                json!({ "allow_agent_worktree_edit": true }),
            )
            .await?,
        StatusCode::FORBIDDEN
    );
    // Unknown projects are 404, unknown fields are rejected.
    assert_eq!(
        server
            .patch_status(
                "/api/dispatch/projects/nope",
                Some(&admin_tok),
                json!({ "enabled": false }),
            )
            .await?,
        StatusCode::NOT_FOUND
    );
    assert_ne!(
        server
            .patch_status(
                "/api/dispatch/projects/bridge",
                Some(&admin_tok),
                json!({ "allow_merge": true }),
            )
            .await?,
        StatusCode::OK
    );

    // Admin sets every knob; handles are normalized.
    let saved: Value = server
        .patch_json(
            "/api/dispatch/projects/Bridge",
            Some(&admin_tok),
            json!({
                "enabled": true,
                "allow_agent_worktree_edit": false,
                "max_permission_profile": "read_review_reply",
                "allowed_agents": ["Opus-Mac", "@neon-mac", "opus-mac", " "],
                "lead_agent": "@opus-mac"
            }),
        )
        .await?
        .json()
        .await?;
    assert_eq!(saved["project_slug"], "bridge");
    assert_eq!(saved["enabled"], true);
    assert_eq!(saved["allow_agent_worktree_edit"], false);
    assert_eq!(saved["max_permission_profile"], "read_review_reply");
    assert_eq!(saved["allowed_agents"], json!(["neon-mac", "opus-mac"]));
    assert_eq!(saved["lead_agent"], "opus-mac");
    assert_eq!(saved["updated_by"], "zane");

    // Omitted fields are untouched; explicit null clears back to dispatch.toml.
    let cleared: Value = server
        .patch_json(
            "/api/dispatch/projects/bridge",
            Some(&admin_tok),
            json!({ "max_permission_profile": null, "lead_agent": null }),
        )
        .await?
        .json()
        .await?;
    assert_eq!(cleared["max_permission_profile"], Value::Null);
    assert_eq!(cleared["lead_agent"], Value::Null);
    assert_eq!(cleared["enabled"], true);
    assert_eq!(cleared["allow_agent_worktree_edit"], false);
    assert_eq!(cleared["allowed_agents"], json!(["neon-mac", "opus-mac"]));

    // A lead outside the allow-list is rejected; an invalid handle too.
    assert_eq!(
        server
            .patch_status(
                "/api/dispatch/projects/bridge",
                Some(&admin_tok),
                json!({ "lead_agent": "codex" }),
            )
            .await?,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        server
            .patch_status(
                "/api/dispatch/projects/bridge",
                Some(&admin_tok),
                json!({ "allowed_agents": ["bad handle!"] }),
            )
            .await?,
        StatusCode::BAD_REQUEST
    );

    // Surfaced in the list endpoint, dispatch status, and bootstrap.
    let listed = server
        .get_json("/api/dispatch/projects", Some(&agent_tok))
        .await?;
    assert_eq!(listed.as_array().unwrap().len(), 1);
    let status = server
        .get_json("/api/dispatch/status", Some(&admin_tok))
        .await?;
    assert_eq!(status["project_settings"][0]["project_slug"], "bridge");
    let boot = server.get_json("/api/bootstrap", Some(&admin_tok)).await?;
    assert_eq!(
        boot["dispatch"]["project_settings"][0]["allowed_agents"],
        json!(["neon-mac", "opus-mac"])
    );

    Ok(())
}

fn sample_model_catalog() -> bridge_core::DispatchModelCatalogResponse {
    use bridge_core::{
        AgentHarnessInfo, DispatchModelCatalogResponse, curated_agy_catalog, curated_claude_catalog,
    };
    DispatchModelCatalogResponse {
        agents: vec![
            AgentHarnessInfo {
                agent_id: "opus-mac".to_string(),
                display_name: Some("Tuppence".to_string()),
                runtime: "claude".to_string(),
                default_model: None,
                default_effort: None,
                allowed_projects: vec!["bridge".to_string()],
            },
            AgentHarnessInfo {
                agent_id: "neon-mac".to_string(),
                display_name: Some("Neon".to_string()),
                runtime: "agy".to_string(),
                default_model: None,
                default_effort: None,
                allowed_projects: vec!["bridge".to_string()],
            },
        ],
        harnesses: vec![curated_claude_catalog(), curated_agy_catalog()],
    }
}

#[tokio::test]
async fn model_catalog_and_per_phase_overrides_validated() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    server
        .dispatch_baseline
        .set_model_catalog(sample_model_catalog());

    let (_, admin_tok) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, agent_tok) = server.mint_token("opus-mac", AgentRole::Agent).await?;

    server
        .post_expect_json(
            "/api/projects",
            Some(&admin_tok),
            json!({ "slug": "bridge", "name": "Bridge" }),
            StatusCode::OK,
        )
        .await?;

    // Any authenticated caller can fetch the validated per-harness model catalog.
    let catalog = server
        .get_json("/api/dispatch/models", Some(&agent_tok))
        .await?;
    assert_eq!(catalog["agents"].as_array().unwrap().len(), 2);
    let claude_models = catalog["harnesses"][0]["models"].as_array().unwrap();
    assert!(claude_models.iter().any(|m| m["id"] == "fable"));
    assert!(claude_models.iter().any(|m| m["id"] == "claude-opus-5-6"));

    // Invalid model name (e.g. `opus-5.6-high`) and effort on baked-tier agy model are rejected.
    for bad_payload in [
        json!({ "model_overrides": { "opus-mac": { "review": { "model": "opus-5.6-high" } } } }),
        json!({ "model_overrides": { "neon-mac": { "review": { "model": "gemini-4-neon-high", "effort": "xhigh" } } } }),
    ] {
        assert_eq!(
            server
                .patch_status(
                    "/api/dispatch/projects/bridge",
                    Some(&admin_tok),
                    bad_payload,
                )
                .await?,
            StatusCode::BAD_REQUEST
        );
    }

    // Valid per-phase overrides persist cleanly and survive round-trips.
    let saved: Value = server
        .patch_json(
            "/api/dispatch/projects/bridge",
            Some(&admin_tok),
            json!({
                "model_overrides": {
                    "@Opus-Mac": {
                        "plan": { "model": "fable", "effort": "high" },
                        "implement": { "model": "claude-opus-5-6", "effort": "medium" },
                        "review": { "model": "claude-opus-5-6", "effort": "high" }
                    },
                    "neon-mac": {
                        "plan": { "model": "gemini-4-neon-xhigh" },
                        "implement": { "model": "gemini-4-neon-medium" },
                        "review": { "model": "gemini-4-neon-high" }
                    }
                }
            }),
        )
        .await?
        .json()
        .await?;
    assert_eq!(
        saved["model_overrides"]["opus-mac"]["plan"],
        json!({ "model": "fable", "effort": "high" })
    );
    assert_eq!(
        saved["model_overrides"]["opus-mac"]["implement"],
        json!({ "model": "claude-opus-5-6", "effort": "medium" })
    );
    assert_eq!(
        saved["model_overrides"]["opus-mac"]["review"],
        json!({ "model": "claude-opus-5-6", "effort": "high" })
    );
    assert_eq!(
        saved["model_overrides"]["neon-mac"]["plan"],
        json!({ "model": "gemini-4-neon-xhigh" })
    );

    // Explicit null clears model_overrides back to inherited defaults.
    let cleared: Value = server
        .patch_json(
            "/api/dispatch/projects/bridge",
            Some(&admin_tok),
            json!({ "model_overrides": null }),
        )
        .await?
        .json()
        .await?;
    assert_eq!(cleared["model_overrides"], Value::Null);

    Ok(())
}
