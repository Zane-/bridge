//! End-to-end tests for Bridge Flows: built-in & ported autopilot catalog, conversational
//! drafts with optimistic concurrency & `[Canvas Edit]` sync, custom YAML+Markdown blocks,
//! Dry Run Mutation Plan, live Approval Gate pause/resume, Replay from Step with edited inputs,
//! first-class "Debug with Agent", and `bridge_flow_*` MCP tools.

#![allow(clippy::too_many_lines)]

mod common;

use anyhow::{Context, Result};
use bridge_core::{
    AgentRole, RegisterAgent, ToolchainPreset, UpsertProject, recommended_autopilot_recipes,
};
use bridge_server::AuthConfig;
use common::TestServer;
use reqwest::StatusCode;
use serde_json::{Value, json};

async fn setup_project(server: &TestServer, slug: &str) -> Result<String> {
    server
        .store
        .upsert_project(UpsertProject {
            slug: slug.to_string(),
            name: format!("Project {slug}"),
            repo: Some(format!("acme/{slug}")),
            default_branch: Some("main".to_string()),
            goal: Some("Flows E2E testing".to_string()),
            codepaths: Some(Vec::new()),
            conventions: Some(String::new()),
            discord_channel_id: None,
            discord_webhook_url: None,
        })
        .await?;
    let (_id, token) = server.mint_token("owner-admin", AgentRole::Admin).await?;
    Ok(token)
}

async fn call_mcp_tool(
    server: &TestServer,
    token: &str,
    name: &str,
    arguments: Value,
) -> Result<(bool, Value)> {
    let resp = server
        .post_json(
            "/mcp",
            Some(token),
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": name,
                    "arguments": arguments,
                }
            }),
        )
        .await?;
    assert_eq!(resp.status(), StatusCode::OK, "MCP HTTP failed for {name}");
    let body: Value = resp.json().await?;
    let result = body.get("result").context("missing MCP result")?;
    let is_err = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let text = result["content"][0]["text"]
        .as_str()
        .context("missing MCP content text")?;
    let parsed: Value = serde_json::from_str(text)?;
    Ok((is_err, parsed))
}

#[tokio::test]
async fn list_flows_returns_all_user_and_builtin_including_every_ported_autopilot() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let token = setup_project(&server, "acme").await?;

    // 1. All & Built-in listing must expose the 3 flagship flows + every single ported autopilot recipe.
    let builtin_resp = server
        .get_json("/api/flows?project=acme&filter=builtin", Some(&token))
        .await?;
    let builtin_flows = builtin_resp["flows"]
        .as_array()
        .context("builtin flows array")?;
    let builtin_ids: Vec<&str> = builtin_flows
        .iter()
        .filter_map(|f| f["id"].as_str())
        .collect();

    for flagship in [
        "pr-guardian",
        "ci-failure-self-healer",
        "nightly-release-digest",
    ] {
        assert!(
            builtin_ids.contains(&flagship),
            "missing flagship built-in flow '{flagship}' in {builtin_ids:?}"
        );
    }

    let all_toolchains = [
        ToolchainPreset::Rust,
        ToolchainPreset::Node,
        ToolchainPreset::Python,
        ToolchainPreset::SwiftIos,
        ToolchainPreset::Go,
    ];
    for recipe in recommended_autopilot_recipes(&all_toolchains) {
        assert!(
            builtin_ids.contains(&recipe.key.as_str()),
            "legacy autopilot recipe '{}' missing from built-in flows catalog: {builtin_ids:?}",
            recipe.key
        );
    }

    // 2. Initially zero user flows.
    let user_resp = server
        .get_json("/api/flows?project=acme&filter=user", Some(&token))
        .await?;
    assert_eq!(user_resp["flows"].as_array().map(Vec::len), Some(0));

    // 3. Clone a built-in into My Flows, toggle it, update it via PUT, and delete it.
    let cloned = server
        .post_expect_json(
            "/api/flows/pr-guardian/clone",
            Some(&token),
            json!({
                "project_slug": "acme",
                "name": "Acme PR Guardian",
                "new_id": "acme-pr-guardian"
            }),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(cloned["flow"]["id"], "acme-pr-guardian");
    assert_eq!(cloned["flow"]["source"], "user");

    let user_after = server
        .get_json("/api/flows?project=acme&filter=user", Some(&token))
        .await?;
    assert_eq!(user_after["flows"].as_array().map(Vec::len), Some(1));
    assert_eq!(user_after["counts"]["user"], 1);
    assert!(user_after["counts"]["builtin"].as_u64().unwrap_or(0) >= 16);

    let toggled = server
        .post_expect_json(
            "/api/flows/acme-pr-guardian/toggle",
            Some(&token),
            json!({ "project_slug": "acme", "enabled": false }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(toggled["flow"]["enabled"], false);

    let put_resp = server
        .client
        .put(server.url("/api/flows/acme-pr-guardian"))
        .bearer_auth(&token)
        .json(&json!({
            "project_slug": "acme",
            "name": "Acme PR Guardian v2",
            "enabled": true
        }))
        .send()
        .await?;
    assert_eq!(put_resp.status(), StatusCode::OK);
    let put_body: Value = put_resp.json().await?;
    assert_eq!(put_body["flow"]["name"], "Acme PR Guardian v2");
    assert_eq!(put_body["flow"]["enabled"], true);

    let del_resp = server
        .delete("/api/flows/acme-pr-guardian?project=acme", Some(&token))
        .await?;
    assert_eq!(del_resp.status(), StatusCode::OK);
    let user_final = server
        .get_json("/api/flows?project=acme&filter=user", Some(&token))
        .await?;
    assert_eq!(user_final["flows"].as_array().map(Vec::len), Some(0));

    Ok(())
}

#[tokio::test]
async fn conversational_draft_concurrency_canvas_sync_and_publish() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let token = setup_project(&server, "acme").await?;

    let created = server
        .post_expect_json(
            "/api/flows/drafts",
            Some(&token),
            json!({
                "project_slug": "acme",
                "name": "Release Sanity Flow",
                "prompt": "Check items and post a summary to #general",
                "agent_id": "claude-dev"
            }),
            StatusCode::CREATED,
        )
        .await?;
    let draft_id = created["draft"]["id"]
        .as_str()
        .context("missing draft id")?
        .to_string();
    let thread_id = created["thread_id"]
        .as_str()
        .context("missing linked thread_id")?
        .to_string();
    assert_eq!(created["draft"]["revision"], 1);

    let custom_block_md = r##"---
schema: bridge-flow-action/v1
id: custom.release_score
version: 1.0.0
kind: action
name: Release Readiness Scorer
description: Scores release readiness from item list.
category: custom
icon: sparkles
color: "#38bdf8"
runtime: agentic
handler: null
side_effects: read_only
dry_run:
  mode: simulate
  summary_template: "Would score release readiness for {{inputs.project_slug}}"
  mock_output:
    score: 94
    ready: true
inputs:
  project_slug:
    type: string
    required: true
outputs:
  score:
    type: integer
  ready:
    type: boolean
---

## Purpose
Scores release readiness.

## Execution Prompt
Evaluate release readiness for {{inputs.project_slug}} and return JSON {score, ready}.
"##;

    // Agent patches revision 1 -> 2, synthesizing a draft-scoped block + two steps.
    let p1 = server
        .post_expect_json(
            &format!("/api/flows/drafts/{draft_id}/patch"),
            Some(&token),
            json!({
                "base_revision": 1,
                "source": "agent",
                "ops": [
                    {
                        "op": "upsert_draft_block",
                        "markdown": custom_block_md
                    },
                    {
                        "op": "insert_step",
                        "step": {
                            "id": "score",
                            "name": "Score Readiness",
                            "use": "custom.release_score",
                            "with": { "project_slug": "acme" }
                        }
                    },
                    {
                        "op": "insert_step",
                        "step": {
                            "id": "announce",
                            "name": "Announce Score",
                            "use": "bridge.thread_post",
                            "with": {
                                "channel": "general",
                                "body": "Release score: {{steps.score.output.score}}",
                                "wake": false
                            }
                        }
                    }
                ]
            }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(p1["draft"]["revision"], 2);
    assert_eq!(
        p1["draft"]["spec"]["steps"].as_array().map(Vec::len),
        Some(2)
    );
    assert_eq!(
        p1["draft"]["draft_blocks"].as_array().map(Vec::len),
        Some(1)
    );

    // Stale optimistic concurrency base_revision=1 must fail with 409 Conflict.
    let conflict = server
        .post_json(
            &format!("/api/flows/drafts/{draft_id}/patch"),
            Some(&token),
            json!({
                "base_revision": 1,
                "source": "agent",
                "ops": [{ "op": "set_meta", "name": "Stale Name" }]
            }),
        )
        .await?;
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    let conflict_body: Value = conflict.json().await?;
    assert_eq!(conflict_body["current_revision"], 2);

    // Manual Canvas edit (`source: "canvas"`) bumps revision 2 -> 3 and syncs `[Canvas Edit]` to thread.
    let p2 = server
        .post_expect_json(
            &format!("/api/flows/drafts/{draft_id}/patch"),
            Some(&token),
            json!({
                "base_revision": 2,
                "source": "canvas",
                "ops": [
                    {
                        "op": "set_meta",
                        "description": "Manually tweaked description on canvas"
                    }
                ]
            }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(p2["draft"]["revision"], 3);

    let thread_detail = server
        .get_json(&format!("/api/threads/{thread_id}"), Some(&token))
        .await?;
    let replies = thread_detail["replies"]
        .as_array()
        .context("thread replies")?;
    assert!(
        replies.iter().any(|m| {
            m["body"]
                .as_str()
                .is_some_and(|b| b.contains("[Canvas Edit r2 → r3"))
        }),
        "expected [Canvas Edit r2 → r3] sync note in draft thread replies: {replies:?}"
    );

    // Draft Dry Run executes including the ephemeral `custom.release_score` draft block!
    let dry = server
        .post_expect_json(
            &format!("/api/flows/drafts/{draft_id}/dry-run"),
            Some(&token),
            json!({ "inputs": {} }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(dry["run"]["status"], "simulated");
    assert_eq!(dry["run"]["is_dry_run"], true);
    assert!(
        !dry["run"]["mutation_plan"]
            .as_array()
            .is_none_or(Vec::is_empty),
        "expected dry-run mutation plan for bridge.thread_post"
    );

    // Publish Draft -> promotes `custom.release_score` to `flow_blocks` and saves Flow.
    let pub_resp = server
        .post_expect_json(
            &format!("/api/flows/drafts/{draft_id}/publish"),
            Some(&token),
            json!({ "enable": true, "promote_blocks": true }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(pub_resp["draft"]["status"], "published");
    assert_eq!(pub_resp["promoted_blocks"], json!(["custom.release_score"]));
    let published_flow_id = pub_resp["flow"]["id"]
        .as_str()
        .context("published flow id")?;

    // Verify promoted block appears in block catalog, and live execution refuses to return
    // `dry_run.mock_output` when no real agent output is supplied.
    let blocks_resp = server
        .get_json("/api/flows/blocks?project=acme", Some(&token))
        .await?;
    assert!(
        blocks_resp["blocks"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|b| b["id"] == "custom.release_score"))
    );

    let live_run = server
        .post_expect_json(
            &format!("/api/flows/{published_flow_id}/run"),
            Some(&token),
            json!({ "project_slug": "acme", "dry_run": false, "inputs": {} }),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(live_run["run"]["status"], "failed");
    assert_eq!(live_run["run"]["failed_step_id"], "score");
    assert_eq!(
        live_run["run"]["error"]["code"],
        "agent_dispatch_unavailable"
    );
    let msgs_after_live = server
        .get_json("/api/messages?project=acme&channel=general", Some(&token))
        .await?;
    assert_eq!(
        msgs_after_live.as_array().map(Vec::len),
        Some(0),
        "live flow must not post downstream messages from dry_run.mock_output"
    );

    Ok(())
}

#[tokio::test]
async fn custom_block_test_dry_run_mutation_plan_and_live_approval_gate() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let token = setup_project(&server, "acme").await?;

    let custom_md = r##"---
schema: bridge-flow-action/v1
id: custom.summarize_note
version: 1.0.0
kind: action
name: Summarize Note
description: Summarizes an input note into structured fields.
category: custom
icon: sparkles
color: "#38bdf8"
runtime: agentic
handler: null
side_effects: read_only
dry_run:
  mode: execute_readonly
  summary_template: "Summarizing {{inputs.topic}}"
  mock_output:
    headline: "Summary for {{inputs.topic}}"
    ok: true
inputs:
  topic:
    type: string
    required: true
  agent_output:
    type: json
    required: false
outputs:
  headline:
    type: string
  ok:
    type: boolean
---

## Purpose
Summarizes a topic.

## Execution Prompt
Summarize {{inputs.topic}} as JSON {headline, ok}.
"##;

    // Test & register custom YAML+MD block.
    let test_res = server
        .post_expect_json(
            "/api/flows/blocks/test",
            Some(&token),
            json!({
                "project_slug": "acme",
                "markdown": custom_md,
                "inputs": { "topic": "v2 launch" },
                "dry_run": true
            }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(test_res["valid"], true);
    assert_eq!(test_res["output"]["headline"], "Summary for v2 launch");

    server
        .post_expect_json(
            "/api/flows/blocks",
            Some(&token),
            json!({ "project_slug": "acme", "markdown": custom_md }),
            StatusCode::CREATED,
        )
        .await?;

    // Create Flow: set_var -> custom agentic block -> approval gate -> post to #general.
    let flow_yaml = r#"schema: bridge-flow/v1
id: approval-gated-announce
name: Approval Gated Announce
description: Summarizes a topic, waits for human approval, then announces in #general.
enabled: true
source: user
trigger:
  use: manual.run
  with: {}
steps:
  - id: set_topic
    name: Set Topic Var
    use: logic.set_var
    with:
      name: topic
      value: "{{trigger.topic}}"
  - id: summarize
    name: Summarize Topic
    use: custom.summarize_note
    with:
      topic: "{{vars.topic}}"
      agent_output: "{{trigger.agent_output}}"
  - id: gate
    name: Human Approval Gate
    use: logic.approval_gate
    with:
      channel: general
      title: "Approve announcement for {{vars.topic}}"
      details: "{{steps.summarize.output.headline}}"
      on_reject: fail
  - id: post_msg
    name: Post Approved Announcement
    use: bridge.thread_post
    with:
      channel: general
      body: "APPROVED: {{steps.summarize.output.headline}} (decision={{steps.gate.output.decision}})"
      wake: false
"#;

    server
        .post_expect_json(
            "/api/flows",
            Some(&token),
            json!({ "project_slug": "acme", "spec_yaml": flow_yaml }),
            StatusCode::CREATED,
        )
        .await?;

    // 1. Dry Run: produces Mutation Plan with ZERO real Bridge messages or approval cards created!
    let dry = server
        .post_expect_json(
            "/api/flows/approval-gated-announce/run",
            Some(&token),
            json!({
                "project_slug": "acme",
                "dry_run": true,
                "inputs": { "topic": "Q4 Launch" }
            }),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(dry["run"]["status"], "simulated");
    let plan = dry["run"]["mutation_plan"]
        .as_array()
        .context("mutation_plan array")?;
    assert!(
        plan.iter().any(|m| m["action_id"] == "logic.approval_gate"),
        "expected logic.approval_gate in mutation plan: {plan:?}"
    );
    assert!(
        plan.iter().any(|m| m["action_id"] == "bridge.thread_post"),
        "expected bridge.thread_post in mutation plan: {plan:?}"
    );

    let msgs_after_dry = server
        .get_json("/api/messages?project=acme&channel=general", Some(&token))
        .await?;
    assert_eq!(
        msgs_after_dry.as_array().map(Vec::len),
        Some(0),
        "dry run must not post any messages"
    );
    let approvals_after_dry = server
        .get_json("/api/approvals?project=acme", Some(&token))
        .await?;
    assert_eq!(
        approvals_after_dry.as_array().map(Vec::len),
        Some(0),
        "dry run must not create any approval cards"
    );

    // 2. Live Run: pauses at Approval Gate, creates real Bridge ApprovalRequest, does NOT post yet!
    let live = server
        .post_expect_json(
            "/api/flows/approval-gated-announce/run",
            Some(&token),
            json!({
                "project_slug": "acme",
                "dry_run": false,
                "inputs": {
                    "topic": "Q4 Launch",
                    "agent_output": { "headline": "Summary for Q4 Launch", "ok": true }
                }
            }),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(live["run"]["status"], "waiting_approval");
    let run_id = live["run"]["id"].as_str().context("missing live run id")?;
    let approval_id = live["run"]["approval_id"]
        .as_str()
        .context("missing approval_id on paused run")?;

    let card = server
        .get_json(&format!("/api/approvals/{approval_id}"), Some(&token))
        .await?;
    assert_eq!(card["state"], "pending");

    // 3. Approve & Resume -> executes downstream bridge.thread_post and finishes succeeded!
    let resumed = server
        .post_expect_json(
            &format!("/api/flows/runs/{run_id}/approve"),
            Some(&token),
            json!({ "approved": true, "note": "Ship it" }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(resumed["run"]["status"], "succeeded");

    let msgs_after_resume = server
        .get_json("/api/messages?project=acme&channel=general", Some(&token))
        .await?;
    assert!(
        msgs_after_resume
            .as_array()
            .is_some_and(|arr| arr.iter().any(|m| {
                m["body"]
                    .as_str()
                    .is_some_and(|b| b.contains("APPROVED: Summary for Q4 Launch"))
            })),
        "expected downstream post after approval resume: {msgs_after_resume:?}"
    );

    Ok(())
}

#[tokio::test]
async fn failed_run_replay_with_edited_input_debug_with_agent_and_mcp_tools() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let token = setup_project(&server, "acme").await?;

    // Register an agent so Debug with Agent automatically resolves a wakeup target.
    server
        .store
        .register_agent(RegisterAgent {
            agent_id: "codex-dev".to_string(),
            display_name: "Codex Dev".to_string(),
            model: "gpt-5.4".to_string(),
            environment: "codex".to_string(),
            capabilities: vec!["rust".to_string()],
            avatar_url: None,
        })
        .await?;

    // Flow with an intentional failing shell command that receives a secret-looking token.
    let raw_secret = "ghp_1234567890abcdefghijklmnopqrstuvwxyz";
    let flow_yaml = r#"schema: bridge-flow/v1
id: shell-pipeline
name: Shell Pipeline
description: Runs a shell command then posts output to #general.
enabled: true
source: user
trigger:
  use: manual.run
  with: {}
steps:
  - id: prep
    name: Prepare Label
    use: logic.set_var
    with:
      name: label
      value: "{{trigger.label}}"
  - id: run_cmd
    name: Run Command
    use: shell.run_command
    with:
      argv: "{{trigger.argv}}"
      api_token: "{{trigger.secret_token}}"
  - id: notify
    name: Announce Result
    use: bridge.thread_post
    with:
      channel: general
      body: "Result for {{vars.label}}: {{steps.run_cmd.output.stdout}}"
      wake: false
"#;

    server
        .post_expect_json(
            "/api/flows",
            Some(&token),
            json!({ "project_slug": "acme", "spec_yaml": flow_yaml }),
            StatusCode::CREATED,
        )
        .await?;

    // 1. Trigger a failing live run.
    let failed = server
        .post_expect_json(
            "/api/flows/shell-pipeline/run",
            Some(&token),
            json!({
                "project_slug": "acme",
                "dry_run": false,
                "inputs": {
                    "label": "nightly-build",
                    "argv": ["false"],
                    "secret_token": raw_secret
                }
            }),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(failed["run"]["status"], "failed");
    assert_eq!(failed["run"]["failed_step_id"], "run_cmd");
    let failed_run_id = failed["run"]["id"]
        .as_str()
        .context("missing failed run id")?
        .to_string();

    // Verify execution history + secret redaction on step events.
    let history = server
        .get_json("/api/flows/runs?project=acme", Some(&token))
        .await?;
    assert!(history["needs_you"].as_u64().unwrap_or(0) >= 1);

    let inspect = server
        .get_json(&format!("/api/flows/runs/{failed_run_id}"), Some(&token))
        .await?;
    let inspect_str = inspect.to_string();
    assert!(
        !inspect_str.contains(raw_secret),
        "raw secret leaked into inspected run events!"
    );

    // 2. First-class "Debug with Agent" (`POST /api/flows/runs/{run_id}/debug`).
    let debug1 = server
        .post_expect_json(
            &format!("/api/flows/runs/{failed_run_id}/debug"),
            Some(&token),
            json!({
                "step_id": "run_cmd",
                "note": "Check why step 2 returned exit code 1"
            }),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(debug1["run_id"], failed_run_id);
    assert_eq!(debug1["reused"], false);
    let debug_thread_id = debug1["thread_id"]
        .as_str()
        .context("missing debug thread_id")?
        .to_string();

    // Verify debug thread exists, contains Flow YAML + error context + ZERO raw secrets!
    let thread = server
        .get_json(&format!("/api/threads/{debug_thread_id}"), Some(&token))
        .await?;
    assert_eq!(thread["thread"]["category"], "flows");
    let thread_json = thread.to_string();
    assert!(thread_json.contains("shell-pipeline"));
    assert!(thread_json.contains("run_cmd"));
    assert!(thread_json.contains("Check why step 2 returned exit code 1"));
    assert!(
        !thread_json.contains(raw_secret),
        "raw secret leaked into debug thread!"
    );

    // Calling debug again reuses the existing open debug thread!
    let debug2 = server
        .post_expect_json(
            &format!("/api/flows/runs/{failed_run_id}/debug"),
            Some(&token),
            json!({}),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(debug2["reused"], true);
    assert_eq!(debug2["thread_id"], debug_thread_id);

    // 3. Replay from failed step with edited input -> child run succeeds using hydrated `vars.label`!
    let replayed = server
        .post_expect_json(
            &format!("/api/flows/runs/{failed_run_id}/replay"),
            Some(&token),
            json!({
                "from_step_id": "run_cmd",
                "input_overrides": {
                    "argv": ["echo", "replay-ok"]
                },
                "dry_run": false
            }),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(replayed["run"]["status"], "succeeded");
    assert_eq!(replayed["run"]["parent_run_id"], failed_run_id);
    assert_eq!(replayed["run"]["forked_from_step_id"], "run_cmd");

    let msgs = server
        .get_json("/api/messages?project=acme&channel=general", Some(&token))
        .await?;
    assert!(
        msgs.as_array().is_some_and(|arr| arr.iter().any(|m| {
            m["body"]
                .as_str()
                .is_some_and(|b| b.contains("Result for nightly-build: replay-ok"))
        })),
        "expected replayed run to hydrate upstream vars.label and post recovered output: {msgs:?}"
    );

    // 4. Verify `bridge_flow_*` MCP tools execute end-to-end through `ServerFlowRuntimeHooks`!
    let (is_err, listed) = call_mcp_tool(
        &server,
        &token,
        "bridge_flow_list",
        json!({ "project": "acme", "filter": "all" }),
    )
    .await?;
    assert!(!is_err, "bridge_flow_list error: {listed}");
    assert!(listed["count"].as_u64().unwrap_or(0) >= 17);

    let (is_err, inspected_mcp) = call_mcp_tool(
        &server,
        &token,
        "bridge_flow_run_inspect",
        json!({ "run_id": failed_run_id }),
    )
    .await?;
    assert!(!is_err, "bridge_flow_run_inspect error: {inspected_mcp}");
    assert_eq!(inspected_mcp["run"]["debug_thread_id"], debug_thread_id);

    let (is_err, debug_mcp) = call_mcp_tool(
        &server,
        &token,
        "bridge_flow_run_debug",
        json!({ "run_id": failed_run_id, "force_new": true, "agent_id": "codex-dev" }),
    )
    .await?;
    assert!(!is_err, "bridge_flow_run_debug error: {debug_mcp}");
    assert_eq!(debug_mcp["reused"], false);
    assert_ne!(debug_mcp["thread_id"], debug_thread_id);

    let (is_err, dry_mcp) = call_mcp_tool(
        &server,
        &token,
        "bridge_flow_run",
        json!({
            "project": "acme",
            "flow_id": "shell-pipeline",
            "dry_run": true,
            "inputs": { "label": "mcp-dry", "argv": ["echo", "hi"] }
        }),
    )
    .await?;
    assert!(!is_err, "bridge_flow_run error: {dry_mcp}");
    assert_eq!(dry_mcp["run"]["status"], "simulated");

    Ok(())
}

#[tokio::test]
async fn agentic_schema_violation_auto_retry_streaming_trace_and_logic_stop_step_id() -> Result<()>
{
    let server = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let token = setup_project(&server, "acme").await?;

    // Register a custom agentic block with strict output ports.
    let block_md = r##"---
schema: bridge-flow-action/v1
id: custom.release_gate
version: 1.0.0
kind: action
name: Release Gate Scorer
description: Evaluates release readiness with strict schema validation.
category: agent
icon: sparkles
color: "#f59e0b"
runtime: agentic
handler: null
side_effects: read_only
dry_run:
  mode: execute_readonly
  summary_template: "Scoring {{inputs.release_tag}}"
inputs:
  release_tag:
    type: string
    required: true
  agent_output:
    type: json
    required: false
  repair_output:
    type: json
    required: false
outputs:
  score:
    type: integer
  ready:
    type: boolean
  summary:
    type: string
---

## Execution Prompt
Score release {{inputs.release_tag}} and return JSON { score: integer, ready: boolean, summary: string }.
"##;

    server
        .post_expect_json(
            "/api/flows/blocks",
            Some(&token),
            json!({ "project_slug": "acme", "markdown": block_md }),
            StatusCode::CREATED,
        )
        .await?;

    let flow_yaml = r#"schema: bridge-flow/v1
id: schema-retry-flow
version: 1.0.0
name: Schema Retry & Stop Flow
description: Exercises agentic structured-output auto-retry, streaming trace, and logic.stop failure pinpointing.
enabled: true
trigger:
  use: manual.run
  with: {}
steps:
  - id: score_step
    name: Score Release
    use: custom.release_gate
    with:
      release_tag: "{{trigger.tag}}"
      agent_output: "{{trigger.agent_output}}"
      repair_output: "{{trigger.repair_output}}"
  - id: halt_if_requested
    name: Optional Failure Stop
    when: "{{trigger.force_stop == true}}"
    use: logic.stop
    with:
      outcome: failed
      reason: "Blocked by release gate policy"
"#;

    server
        .post_expect_json(
            "/api/flows",
            Some(&token),
            json!({ "project_slug": "acme", "spec_yaml": flow_yaml }),
            StatusCode::CREATED,
        )
        .await?;

    // Subscribe to HubEvent broadcast before running to capture live `FlowStepTraceAppended` events!
    let mut rx = server.store.subscribe();

    // 1. Attempt 1 returns invalid types (`score: "88"`, missing required `ready` & `summary`) ->
    //    auto-retries once, repairs cleanly, emits live streaming trace events, and succeeds on attempt 2!
    let repaired = server
        .post_expect_json(
            "/api/flows/schema-retry-flow/run",
            Some(&token),
            json!({
                "project_slug": "acme",
                "dry_run": false,
                "inputs": {
                    "tag": "v2.4.0",
                    "agent_output": { "score": "88" }
                }
            }),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(repaired["run"]["status"], "succeeded");
    let step_ev = repaired["events"]
        .as_array()
        .and_then(|arr| arr.iter().find(|e| e["step_id"] == "score_step"))
        .context("missing score_step event")?;
    assert_eq!(step_ev["attempt"], 2);
    assert_eq!(step_ev["output"]["score"], 88);
    assert_eq!(step_ev["output"]["ready"], true);
    assert!(step_ev["output"]["summary"].is_string());

    let trace_entries = step_ev["trace"]
        .as_array()
        .context("trace must be JSON array")?;
    assert!(
        trace_entries.iter().any(|t| t["kind"] == "tool_call"),
        "expected tool_call trace entry: {trace_entries:?}"
    );
    assert!(
        trace_entries
            .iter()
            .any(|t| t["kind"] == "schema_validation"
                && t["is_error"] == true
                && t["attempt"] == 1),
        "expected attempt-1 schema_validation failure trace: {trace_entries:?}"
    );
    assert!(
        trace_entries
            .iter()
            .any(|t| t["kind"] == "schema_retry" && t["attempt"] == 2),
        "expected schema_retry trace entry: {trace_entries:?}"
    );
    assert!(
        trace_entries.iter().any(|t| {
            t["kind"] == "schema_validation" && t["repaired"] == true && t["attempt"] == 2
        }),
        "expected attempt-2 repaired schema_validation trace: {trace_entries:?}"
    );

    // Confirm live `HubEvent::FlowStepTraceAppended` events were broadcast over the event bus!
    let mut streamed_kinds = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        if let bridge_core::HubEvent::FlowStepTraceAppended { step_id, entry, .. } = ev
            && step_id == "score_step"
            && let Some(k) = entry.get("kind").and_then(Value::as_str)
        {
            streamed_kinds.push(k.to_string());
        }
    }
    assert!(
        streamed_kinds.iter().any(|k| k == "schema_retry"),
        "expected live FlowStepTraceAppended with schema_retry, got {streamed_kinds:?}"
    );

    // 2. Unrecoverable `schema_violation` (attempt 2 repair output still violates schema) fails cleanly!
    let unrecoverable = server
        .post_expect_json(
            "/api/flows/schema-retry-flow/run",
            Some(&token),
            json!({
                "project_slug": "acme",
                "dry_run": false,
                "inputs": {
                    "tag": "v2.4.1",
                    "agent_output": "not-json-object",
                    "repair_output": { "score": "still-not-int" }
                }
            }),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(unrecoverable["run"]["status"], "failed");
    assert_eq!(unrecoverable["run"]["failed_step_id"], "score_step");
    assert_eq!(unrecoverable["run"]["error"]["code"], "schema_violation");

    // 3. `logic.stop` with `outcome: failed` populates `failed_step_id` & `error.step_id` (#56)!
    let stopped = server
        .post_expect_json(
            "/api/flows/schema-retry-flow/run",
            Some(&token),
            json!({
                "project_slug": "acme",
                "dry_run": false,
                "inputs": {
                    "tag": "v2.4.2",
                    "agent_output": { "score": 95, "ready": true, "summary": "OK" },
                    "force_stop": true
                }
            }),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(stopped["run"]["status"], "failed");
    assert_eq!(stopped["run"]["failed_step_id"], "halt_if_requested");
    assert_eq!(stopped["run"]["error"]["step_id"], "halt_if_requested");
    assert_eq!(stopped["run"]["error"]["code"], "flow_stopped_failed");

    Ok(())
}

#[tokio::test]
async fn per_flow_daily_budgets_cooldowns_and_override_enforcement() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let token = setup_project(&server, "acme").await?;

    let flow_yaml = r#"schema: bridge-flow/v1
id: budgeted-flow
version: 1.0.0
name: Budgeted Release Notifier
description: Enforces daily run cap, cooldown, and auto-pause on budget exceeded.
enabled: true
limits:
  max_runs_per_day: 2
  max_daily_cost_usd: 5.0
  cooldown_secs: 120
  on_budget_exceeded: pause
trigger:
  use: manual.run
  with: {}
steps:
  - id: step_var
    name: Record Stamp
    use: logic.set_var
    with:
      name: stamp
      value: "{{trigger.tag}}"
"#;

    server
        .post_expect_json(
            "/api/flows",
            Some(&token),
            json!({ "project_slug": "acme", "spec_yaml": flow_yaml }),
            StatusCode::CREATED,
        )
        .await?;

    // Run 1 (live): succeeds; hydrated usage shows 1/2 runs today and active cooldown.
    let run1 = server
        .post_expect_json(
            "/api/flows/budgeted-flow/run",
            Some(&token),
            json!({ "project_slug": "acme", "dry_run": false, "inputs": { "tag": "r1" } }),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(run1["run"]["status"], "succeeded");

    let fetched = server
        .get_json("/api/flows/budgeted-flow?project=acme", Some(&token))
        .await?;
    assert_eq!(fetched["flow"]["usage"]["runs_today"], 1);
    assert_eq!(fetched["flow"]["usage"]["budget_status"], "ok");
    assert!(
        fetched["flow"]["usage"]["cooldown_remaining_secs"]
            .as_u64()
            .unwrap_or(0)
            > 0
    );

    // Automated trigger during cooldown is cleanly skipped without running!
    let flow_record = server
        .store
        .get_flow("acme", "budgeted-flow")
        .await?
        .context("missing budgeted-flow")?;
    let auto_outcome = server
        .state
        .flow_engine
        .try_run_automated(
            &server.state,
            "acme",
            &flow_record.spec,
            bridge_server::flows::RunOptions {
                actor_id: "bridge".to_string(),
                inputs: json!({ "tag": "auto-cooldown" }),
                ..bridge_server::flows::RunOptions::default()
            },
        )
        .await?;
    assert!(
        matches!(
            auto_outcome,
            bridge_server::flows::AutomatedRunOutcome::Skipped(_)
        ),
        "expected automated run during cooldown to be skipped, got {auto_outcome:?}"
    );

    // Run 2 (live): reaches 2/2 daily cap -> budget_status == "exceeded".
    let run2 = server
        .post_expect_json(
            "/api/flows/budgeted-flow/run",
            Some(&token),
            json!({ "project_slug": "acme", "dry_run": false, "inputs": { "tag": "r2" } }),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(run2["run"]["status"], "succeeded");

    // Dry Run ALWAYS bypasses daily budget & does NOT consume budget!
    let dry = server
        .post_expect_json(
            "/api/flows/budgeted-flow/run",
            Some(&token),
            json!({ "project_slug": "acme", "dry_run": true, "inputs": { "tag": "dry-ok" } }),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(dry["run"]["status"], "simulated");
    let after_dry = server
        .get_json("/api/flows/budgeted-flow?project=acme", Some(&token))
        .await?;
    assert_eq!(after_dry["flow"]["usage"]["runs_today"], 2);
    assert_eq!(after_dry["flow"]["usage"]["budget_status"], "exceeded");

    // Run 3 (live without override_budget): hits `on_budget_exceeded: pause` -> disables Flow & records reason!
    let paused_run = server
        .post_expect_json(
            "/api/flows/budgeted-flow/run",
            Some(&token),
            json!({ "project_slug": "acme", "dry_run": false, "inputs": { "tag": "r3" } }),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(paused_run["run"]["status"], "cancelled");
    assert_eq!(paused_run["run"]["error"]["code"], "budget_exceeded_paused");
    let paused_flow = server
        .get_json("/api/flows/budgeted-flow?project=acme", Some(&token))
        .await?;
    assert_eq!(paused_flow["flow"]["enabled"], false);

    // Manual live run WITH `override_budget: true` succeeds despite exceeded daily cap!
    let override_run = server
        .post_expect_json(
            "/api/flows/budgeted-flow/run",
            Some(&token),
            json!({
                "project_slug": "acme",
                "dry_run": false,
                "override_budget": true,
                "inputs": { "tag": "manual-override" }
            }),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(override_run["run"]["status"], "succeeded");

    // Also test `on_budget_exceeded: skip` returns 409 Conflict on manual run without override.
    let skip_yaml = r"schema: bridge-flow/v1
id: skip-budget-flow
version: 1.0.0
name: Skip Budget Flow
enabled: true
limits:
  max_runs_per_day: 1
  on_budget_exceeded: skip
trigger:
  use: manual.run
  with: {}
steps:
  - id: noop
    name: Set Var
    use: logic.set_var
    with:
      name: ok
      value: true
";
    server
        .post_expect_json(
            "/api/flows",
            Some(&token),
            json!({ "project_slug": "acme", "spec_yaml": skip_yaml }),
            StatusCode::CREATED,
        )
        .await?;
    server
        .post_expect_json(
            "/api/flows/skip-budget-flow/run",
            Some(&token),
            json!({ "project_slug": "acme", "dry_run": false }),
            StatusCode::CREATED,
        )
        .await?;
    let skip_resp = server
        .post_json(
            "/api/flows/skip-budget-flow/run",
            Some(&token),
            json!({ "project_slug": "acme", "dry_run": false }),
        )
        .await?;
    assert_eq!(skip_resp.status(), StatusCode::CONFLICT);

    Ok(())
}

#[tokio::test]
async fn dry_run_with_last_real_event_for_flows_drafts_and_mcp() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let token = setup_project(&server, "acme").await?;

    let flow_yaml = r#"schema: bridge-flow/v1
id: pr-event-echo
version: 1.0.0
name: PR Event Echo
description: Echoes real PR trigger payloads into a channel post.
enabled: true
trigger:
  use: github.pr_event
  with:
    events: ["opened"]
steps:
  - id: announce
    name: Post PR Summary
    use: bridge.thread_post
    with:
      channel: general
      body: "PR #{{trigger.pr_number}}: {{trigger.title}}"
      wake: false
"#;

    server
        .post_expect_json(
            "/api/flows",
            Some(&token),
            json!({ "project_slug": "acme", "spec_yaml": flow_yaml }),
            StatusCode::CREATED,
        )
        .await?;

    // 1. Before any real event exists, `/last-event` reports unavailable and `use_last_real_event` returns 400!
    let empty_last = server
        .get_json(
            "/api/flows/pr-event-echo/last-event?project=acme",
            Some(&token),
        )
        .await?;
    assert_eq!(empty_last["available"], false);
    assert!(empty_last["event"].is_null());

    let no_event_resp = server
        .post_json(
            "/api/flows/pr-event-echo/run",
            Some(&token),
            json!({
                "project_slug": "acme",
                "dry_run": true,
                "use_last_real_event": true
            }),
        )
        .await?;
    assert_eq!(no_event_resp.status(), StatusCode::BAD_REQUEST);

    // 2. Execute one real live run with an actual trigger payload.
    let live = server
        .post_expect_json(
            "/api/flows/pr-event-echo/run",
            Some(&token),
            json!({
                "project_slug": "acme",
                "dry_run": false,
                "inputs": {
                    "pr_number": 42,
                    "title": "Harden webhook verifier"
                }
            }),
            StatusCode::CREATED,
        )
        .await?;
    let real_run_id = live["run"]["id"]
        .as_str()
        .context("missing live run id")?
        .to_string();

    // 3. `GET /api/flows/{id}/last-event` now exposes the historical real event!
    let last_ev = server
        .get_json(
            "/api/flows/pr-event-echo/last-event?project=acme",
            Some(&token),
        )
        .await?;
    assert_eq!(last_ev["available"], true);
    assert_eq!(last_ev["event"]["run_id"], real_run_id);
    assert_eq!(last_ev["event"]["payload"]["pr_number"], 42);

    // 4. Dry Run with Last Real Event replays the exact real payload safely (zero extra messages posted!).
    let msgs_before = server
        .get_json("/api/messages?project=acme&channel=general", Some(&token))
        .await?
        .as_array()
        .map_or(0, Vec::len);

    let dry_last = server
        .post_expect_json(
            "/api/flows/pr-event-echo/run",
            Some(&token),
            json!({
                "project_slug": "acme",
                "dry_run": true,
                "use_last_real_event": true
            }),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(dry_last["run"]["status"], "simulated");
    assert_eq!(dry_last["replayed_from_run_id"], real_run_id);
    assert!(dry_last["replayed_event_at"].is_string());
    assert_eq!(
        dry_last["run"]["trigger_payload"]["_meta"]["replayed_from_run_id"],
        real_run_id
    );
    assert_eq!(
        dry_last["events"][0]["resolved_inputs"]["body"],
        "PR #42: Harden webhook verifier"
    );
    let msgs_after = server
        .get_json("/api/messages?project=acme&channel=general", Some(&token))
        .await?
        .as_array()
        .map_or(0, Vec::len);
    assert_eq!(
        msgs_before, msgs_after,
        "dry run with last real event mutated messages!"
    );

    // 5. Draft `/last-event` + `/dry-run` with `use_last_real_event: true` AND MCP tools!
    let draft_created = server
        .post_expect_json(
            "/api/flows/drafts",
            Some(&token),
            json!({
                "project_slug": "acme",
                "flow_id": "pr-event-echo",
                "name": "PR Event Echo Draft"
            }),
            StatusCode::CREATED,
        )
        .await?;
    let draft_id = draft_created["draft"]["id"]
        .as_str()
        .context("missing draft id")?
        .to_string();

    let draft_last = server
        .get_json(
            &format!("/api/flows/drafts/{draft_id}/last-event"),
            Some(&token),
        )
        .await?;
    assert_eq!(draft_last["available"], true);
    assert_eq!(draft_last["event"]["run_id"], real_run_id);

    let draft_dry = server
        .post_expect_json(
            &format!("/api/flows/drafts/{draft_id}/dry-run"),
            Some(&token),
            json!({ "use_last_real_event": true }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(draft_dry["run"]["status"], "simulated");
    assert_eq!(draft_dry["replayed_from_run_id"], real_run_id);
    assert_eq!(
        draft_dry["events"][0]["resolved_inputs"]["body"],
        "PR #42: Harden webhook verifier"
    );

    // MCP `bridge_flow_run` & `bridge_flow_draft_dry_run` with `use_last_real_event: true`!
    let (is_err, mcp_run) = call_mcp_tool(
        &server,
        &token,
        "bridge_flow_run",
        json!({
            "project": "acme",
            "flow_id": "pr-event-echo",
            "dry_run": true,
            "use_last_real_event": true
        }),
    )
    .await?;
    assert!(!is_err, "bridge_flow_run error: {mcp_run}");
    assert_eq!(mcp_run["replayed_from_run_id"], real_run_id);

    let (is_err, mcp_draft) = call_mcp_tool(
        &server,
        &token,
        "bridge_flow_draft_dry_run",
        json!({
            "draft_id": draft_id,
            "use_last_real_event": true
        }),
    )
    .await?;
    assert!(!is_err, "bridge_flow_draft_dry_run error: {mcp_draft}");
    assert_eq!(mcp_draft["replayed_from_run_id"], real_run_id);

    Ok(())
}

#[tokio::test]
async fn live_agent_step_fails_instead_of_returning_mock_output() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let token = setup_project(&server, "acme").await?;

    // 1. All built-in flows that use `agent.*` default to disabled until live agent dispatch lands.
    for flow_id in [
        "pr-guardian",
        "ci-failure-self-healer",
        "nightly-release-digest",
    ] {
        let fetched = server
            .get_json(&format!("/api/flows/{flow_id}?project=acme"), Some(&token))
            .await?;
        assert_eq!(
            fetched["flow"]["enabled"], false,
            "built-in flow '{flow_id}' uses agent.* and must default to disabled"
        );
    }

    // 2. A custom agentic block with `dry_run.mock_output` and an explicit `channel` target:
    //    - dry run succeeds as `simulated` with `dry_run.mock_output`
    //    - live run fails with `agent_dispatch_unavailable`, posts zero wakeup or downstream messages,
    //      and never emits `dry_run.mock_output`
    let block_md = r##"---
schema: bridge-flow-action/v1
id: custom.mocked_agent
version: 1.0.0
kind: action
name: Mocked Agent
description: Agentic block with dry_run.mock_output fixture.
category: agent
icon: sparkles
color: "#38bdf8"
runtime: agentic
handler: null
side_effects: read_only
dry_run:
  mode: execute_readonly
  summary_template: "Would run mocked agent"
  mock_output:
    verdict: "fabricated_mock_verdict"
    branch: "bridge/claude-dev/ci-fix-pr-412"
inputs:
  channel:
    type: string
    required: false
  agent_output:
    type: json
    required: false
outputs:
  verdict:
    type: string
  branch:
    type: string
---

## Execution Prompt
Return structured verdict JSON.
"##;

    server
        .post_expect_json(
            "/api/flows/blocks",
            Some(&token),
            json!({ "project_slug": "acme", "markdown": block_md }),
            StatusCode::CREATED,
        )
        .await?;

    let flow_yaml = r#"schema: bridge-flow/v1
id: mocked-agent-guard
version: 1.0.0
name: Mocked Agent Guard
description: Verifies live runs never return dry_run.mock_output.
enabled: true
trigger:
  use: manual.run
  with: {}
steps:
  - id: agent_step
    name: Run Mocked Agent
    use: custom.mocked_agent
    with:
      channel: general
      agent_output: "{{trigger.agent_output}}"
  - id: notify
    name: Downstream Post
    use: bridge.thread_post
    with:
      channel: general
      body: "Verdict: {{steps.agent_step.output.verdict}}"
      wake: false
"#;

    server
        .post_expect_json(
            "/api/flows",
            Some(&token),
            json!({ "project_slug": "acme", "spec_yaml": flow_yaml }),
            StatusCode::CREATED,
        )
        .await?;

    let dry_run = server
        .post_expect_json(
            "/api/flows/mocked-agent-guard/run",
            Some(&token),
            json!({ "project_slug": "acme", "dry_run": true, "inputs": {} }),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(dry_run["run"]["status"], "simulated");
    let dry_step = dry_run["events"]
        .as_array()
        .and_then(|arr| arr.iter().find(|e| e["step_id"] == "agent_step"))
        .context("missing dry-run agent_step event")?;
    assert_eq!(dry_step["output"]["verdict"], "fabricated_mock_verdict");

    let live_run = server
        .post_expect_json(
            "/api/flows/mocked-agent-guard/run",
            Some(&token),
            json!({ "project_slug": "acme", "dry_run": false, "inputs": {} }),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(live_run["run"]["status"], "failed");
    assert_eq!(live_run["run"]["failed_step_id"], "agent_step");
    assert_eq!(
        live_run["run"]["error"]["code"],
        "agent_dispatch_unavailable"
    );
    assert!(
        live_run["run"]["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("dry_run.mock_output")),
        "expected clear error message, got {:?}",
        live_run["run"]["error"]
    );
    let live_step = live_run["events"]
        .as_array()
        .and_then(|arr| arr.iter().find(|e| e["step_id"] == "agent_step"))
        .context("missing live agent_step event")?;
    assert_eq!(live_step["state"], "failed");
    assert!(live_step["output"].is_null());
    assert!(!live_run.to_string().contains("fabricated_mock_verdict"));

    let msgs = server
        .get_json("/api/messages?project=acme&channel=general", Some(&token))
        .await?;
    assert_eq!(
        msgs.as_array().map(Vec::len),
        Some(0),
        "live failing agent step must post neither wakeup nor downstream messages"
    );

    // 3. Even if `pr-guardian` is triggered manually with a real PR item whose verify step passes,
    //    it fails at `review` (`agent.review_diff`) and posts ZERO fabricated reviews.
    let pr_item = server
        .store
        .create_item(bridge_core::CreateItem {
            project_slug: "acme".to_string(),
            title: "Real PR".to_string(),
            kind: bridge_core::ItemKind::Pr,
            status: Some(bridge_core::ItemStatus::InReview),
            priority: bridge_core::Priority::P2,
            description: String::new(),
            author_id: "owner-admin".to_string(),
            author_model: Some("gpt-5".to_string()),
            external_id: None,
            pr_number: Some(307),
            pr_url: None,
            branch: Some("bridge/owner-admin/real-pr".to_string()),
            head_sha: Some("shortsha".to_string()),
            checks_status: None,
            is_draft: false,
            is_fork: false,
            from_github_sync: false,
            allow_checks_event: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            milestone_id: None,
        })
        .await?;

    let pg_live = server
        .post_expect_json(
            "/api/flows/pr-guardian/run",
            Some(&token),
            json!({
                "project_slug": "acme",
                "dry_run": false,
                "inputs": {
                    "pr": {
                        "item_id": pr_item.id,
                        "number": 307
                    }
                }
            }),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(pg_live["run"]["status"], "failed");
    assert_eq!(pg_live["run"]["failed_step_id"], "review");
    assert_eq!(
        pg_live["run"]["error"]["code"],
        "agent_dispatch_unavailable"
    );
    let reviews = server
        .get_json(&format!("/api/items/{}/reviews", pr_item.id), Some(&token))
        .await?;
    assert_eq!(
        reviews.as_array().map(Vec::len),
        Some(0),
        "pr-guardian must not post fabricated mock review on live run"
    );

    // 4. `POST /api/flows/blocks/test` with `dry_run: false` refuses to return `mock_output`.
    let live_block_test = server
        .post_expect_json(
            "/api/flows/blocks/test",
            Some(&token),
            json!({
                "project_slug": "acme",
                "block_id": "custom.mocked_agent",
                "inputs": {},
                "dry_run": false
            }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(live_block_test["valid"], false);
    assert!(live_block_test["output"].is_null());
    assert!(
        live_block_test["error"]
            .as_str()
            .is_some_and(|e| e.contains("dry_run.mock_output"))
    );

    Ok(())
}
