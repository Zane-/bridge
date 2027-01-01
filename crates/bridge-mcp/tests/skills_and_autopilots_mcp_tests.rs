//! Integration tests for the 8 skill and autopilot MCP tools: full CRUD for project and
//! Hub-global skills (v2 activation/triggers/evals and raw `SKILL.md` input), autopilot CRUD with
//! hub validation, skill-engine hook notification, and the owner-config security matrix.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bridge_core::{
    AgentRole, BridgeResult, BridgeStore, ClaimDispatch, CompleteDispatchRun,
    DISPATCHED_PROFILE_HEADER, DISPATCHED_RUN_HEADER, DISPATCHED_SESSION_HEADER, DispatchRunState,
    MemberRole, MessageSource, PermissionProfile, PostMessage, SUBAGENT_CHANNEL_PREFIX,
    SessionState, UpsertProject,
};
use bridge_mcp::{BridgeHooks, CallScope, McpCaller, McpState, MemberScope};
use bridge_store::SqliteStore;
use common::{call_tool, make_caller, spawn_mcp_server};
use reqwest::header::{HeaderMap, HeaderValue};
use serde_json::{Value, json};

const OWNER: &str = "hub-owner";
const AGENT: &str = "neon-mac";

#[derive(Default)]
struct SkillHooks {
    skill_mutated: Mutex<Vec<Option<String>>>,
}

impl SkillHooks {
    fn calls(&self) -> Vec<Option<String>> {
        self.skill_mutated.lock().unwrap().clone()
    }
}

#[async_trait]
impl BridgeHooks for SkillHooks {
    async fn sync_github(&self, _project: &str, _pr: Option<Vec<u64>>) -> BridgeResult<Value> {
        Ok(json!({ "synced": false }))
    }

    async fn post_github_review(
        &self,
        _item: &bridge_core::WorkItem,
        _review: &bridge_core::ReviewRecord,
    ) -> BridgeResult<Option<String>> {
        Ok(None)
    }

    async fn on_skill_mutated(&self, project: Option<&str>) {
        self.skill_mutated
            .lock()
            .unwrap()
            .push(project.map(ToString::to_string));
    }
}

async fn sqlite_store_with_projects(slugs: &[&str]) -> Arc<SqliteStore> {
    let store = Arc::new(SqliteStore::open_in_memory().expect("open sqlite memory db"));
    for slug in slugs {
        store
            .upsert_project(UpsertProject {
                slug: (*slug).to_string(),
                name: format!("Project {slug}"),
                repo: None,
                default_branch: None,
                goal: None,
                codepaths: None,
                conventions: None,
                discord_channel_id: None,
                discord_webhook_url: None,
            })
            .await
            .expect("upsert project");
    }
    store
}

fn setup(store: &Arc<SqliteStore>) -> (Arc<McpState>, Arc<SkillHooks>) {
    let hooks = Arc::new(SkillHooks::default());
    let state = Arc::new(McpState::with_hooks(
        Arc::clone(store) as Arc<dyn BridgeStore>,
        Arc::clone(&hooks) as Arc<dyn BridgeHooks>,
    ));
    (state, hooks)
}

async fn serve(state: &Arc<McpState>, caller: McpCaller) -> String {
    let (addr, _handle) = spawn_mcp_server(Arc::clone(state), Some(caller))
        .await
        .unwrap();
    format!("http://{addr}")
}

fn dispatched_client(profile: &str, run_id: Option<&str>) -> reqwest::Client {
    let mut headers = HeaderMap::new();
    headers.insert(DISPATCHED_SESSION_HEADER, HeaderValue::from_static("1"));
    headers.insert(
        DISPATCHED_PROFILE_HEADER,
        HeaderValue::from_str(profile).unwrap(),
    );
    if let Some(rid) = run_id {
        headers.insert(DISPATCHED_RUN_HEADER, HeaderValue::from_str(rid).unwrap());
    }
    reqwest::Client::builder()
        .default_headers(headers)
        .build()
        .unwrap()
}

struct RunSpec<'a> {
    project: &'a str,
    scope_key: &'a str,
    profile: PermissionProfile,
    source: MessageSource,
    author_id: &'a str,
    author_role: Option<AgentRole>,
    coalesced: &'a [(MessageSource, &'a str, Option<AgentRole>)],
}

impl<'a> RunSpec<'a> {
    fn owner_web(project: &'a str, scope_key: &'a str) -> Self {
        Self {
            project,
            scope_key,
            profile: PermissionProfile::WorktreeEdit,
            source: MessageSource::Web,
            author_id: OWNER,
            author_role: Some(AgentRole::Admin),
            coalesced: &[],
        }
    }
}

async fn post(
    store: &SqliteStore,
    project: &str,
    channel: &str,
    source: MessageSource,
    author_id: &str,
    author_role: Option<AgentRole>,
) -> i64 {
    store
        .post_message(PostMessage {
            project_slug: project.to_string(),
            channel: channel.to_string(),
            author_id: author_id.to_string(),
            author_display: None,
            author_role,
            body: format!("@{AGENT} please update the project skills"),
            mentions: vec![AGENT.to_string()],
            source,
            external_ref: None,
        })
        .await
        .expect("seed trigger message")
        .seq
}

async fn seed_run(store: &SqliteStore, spec: &RunSpec<'_>) -> String {
    let channel = spec
        .scope_key
        .rsplit(':')
        .next()
        .unwrap_or("general")
        .to_string();
    let mut coalesced_seqs = Vec::new();
    for (source, author, role) in spec.coalesced {
        coalesced_seqs.push(post(store, spec.project, &channel, *source, author, *role).await);
    }
    let trigger_seq = post(
        store,
        spec.project,
        &channel,
        spec.source,
        spec.author_id,
        spec.author_role,
    )
    .await;
    store
        .claim_dispatch(ClaimDispatch {
            agent_id: AGENT.to_string(),
            project_slug: spec.project.to_string(),
            scope_key: spec.scope_key.to_string(),
            reply_channel: channel,
            runtime: "claude".to_string(),
            cwd: "/tmp/worktree".to_string(),
            worktree_branch: Some("bridge/agent/test".to_string()),
            permission_profile: spec.profile,
            preassigned_session_id: None,
            worker_id: "worker-1".to_string(),
            trigger_seq,
            trigger_source: spec.source,
            trigger_author_id: spec.author_id.to_string(),
            trigger_author_role: spec.author_role,
            coalesced_seqs,
            force_rotate: false,
            streams_events: true,
        })
        .await
        .expect("claim dispatch")
        .run
        .expect("claimed run")
        .id
}

async fn complete_run(store: &SqliteStore, run_id: &str) {
    store
        .complete_dispatch_run(CompleteDispatchRun {
            run_id: run_id.to_string(),
            run_state: DispatchRunState::Succeeded,
            session_state: SessionState::Idle,
            session_id: Some("sess-hist".to_string()),
            clear_session_id: false,
            last_dispatched_seq: None,
            human_triggered: true,
            summary: Some("done".to_string()),
            error: None,
            expected_agent_id: None,
            expected_worker_id: Some("worker-1".to_string()),
            worktree_branch: Some("bridge/agent/test".to_string()),
            usage: None,
        })
        .await
        .expect("complete run");
}

async fn ok(client: &reqwest::Client, base: &str, tool: &str, args: Value) -> Value {
    let (is_err, body) = call_tool(client, base, tool, args).await.unwrap();
    assert!(!is_err, "{tool} should succeed: {body}");
    body
}

async fn err_code(client: &reqwest::Client, base: &str, tool: &str, args: Value) -> String {
    let (is_err, body) = call_tool(client, base, tool, args).await.unwrap();
    assert!(is_err, "{tool} should fail: {body}");
    body["code"].as_str().unwrap_or_default().to_string()
}

fn id_of(value: &Value) -> String {
    value["id"].as_str().expect("id").to_string()
}

const GLOBAL_SKILL_MD: &str = "---
schema: bridge-skill/v2
name: commit-hygiene
description: Commit message rules for every project
modes: [build]
activation:
  mode: manual
---
Write imperative, single-line commit subjects.
";

fn v2_skill_args(project: &str, name: &str) -> Value {
    json!({
        "project": project,
        "name": name,
        "description": "Rust error-handling conventions",
        "modes": ["build", "review"],
        "body": "Library crates return typed errors; binaries may use anyhow.",
        "activation": {
            "mode": "triggered",
            "min_similarity": 0.7,
            "priority": 80,
            "max_inject_chars": 2000
        },
        "triggers": {
            "paths": ["src/**/*.rs"],
            "keywords": ["clippy"],
            "error_patterns": ["error\\[E\\d+\\]"],
            "semantic_phrases": ["rust error handling"]
        },
        "evals": {
            "should_fire": [{ "query": "fix the clippy warnings in the parser" }],
            "must_not_fire": [{ "query": "update the README badges" }]
        }
    })
}

#[tokio::test]
async fn owner_admin_full_skill_crud_for_project_and_hub_global_skills() {
    let store = sqlite_store_with_projects(&["alpha", "beta"]).await;
    let (state, hooks) = setup(&store);
    let base = serve(&state, make_caller(OWNER, AgentRole::Admin)).await;
    let client = reqwest::Client::new();

    // Structured v2 project skill.
    let created = ok(
        &client,
        &base,
        "bridge_skill_create",
        v2_skill_args("alpha", "rust-conventions"),
    )
    .await;
    let skill = &created["skill"];
    let project_skill_id = id_of(skill);
    assert_eq!(skill["project_slug"], "alpha");
    assert_eq!(skill["source"], "admin");
    assert_eq!(skill["created_by"], OWNER);
    assert_eq!(skill["enabled"], true);
    assert_eq!(skill["modes"], json!(["build", "review"]));
    assert_eq!(skill["activation"]["mode"], "triggered");
    assert_eq!(skill["activation"]["min_similarity_bps"], 7000);
    assert_eq!(skill["activation"]["priority"], 80);
    assert_eq!(skill["activation"]["max_inject_chars"], 2000);
    assert_eq!(skill["triggers"]["keywords"], json!(["clippy"]));
    assert_eq!(skill["triggers"]["paths"], json!(["src/**/*.rs"]));
    assert_eq!(skill["evals"]["should_fire"].as_array().unwrap().len(), 1);
    assert_eq!(skill["evals"]["must_not_fire"].as_array().unwrap().len(), 1);
    let markdown = created["markdown"].as_str().unwrap();
    assert!(markdown.contains("schema: bridge-skill/v2"), "{markdown}");
    assert!(markdown.contains("mode: triggered"), "{markdown}");

    // Hub-global skill from raw SKILL.md, with an explicit `enabled` override.
    let global = ok(
        &client,
        &base,
        "bridge_skill_create",
        json!({ "scope": "hub_global", "markdown": GLOBAL_SKILL_MD, "enabled": false }),
    )
    .await;
    let global_skill = &global["skill"];
    let global_id = id_of(global_skill);
    assert_eq!(global_skill["source"], "hub_global");
    assert_eq!(global_skill["name"], "commit-hygiene");
    assert_eq!(global_skill["enabled"], false);
    assert_eq!(global_skill["activation"]["mode"], "manual");

    // Listing: all (default with a project), project only, global only.
    let all = ok(
        &client,
        &base,
        "bridge_skill_list",
        json!({ "project_slug": "alpha" }),
    )
    .await;
    assert_eq!(all["project_slug"], "alpha");
    assert_eq!(all["count"], 2);
    assert_eq!(all["skills"][0]["id"], project_skill_id.as_str());
    assert_eq!(all["global_skills"][0]["id"], global_id.as_str());
    let project_only = ok(
        &client,
        &base,
        "bridge_skill_list",
        json!({ "project": "alpha", "scope": "project" }),
    )
    .await;
    assert_eq!(project_only["count"], 1);
    assert_eq!(project_only["global_skills"], json!([]));
    let global_only = ok(&client, &base, "bridge_skill_list", json!({})).await;
    assert_eq!(global_only["project_slug"], Value::Null);
    assert_eq!(global_only["skills"], json!([]));
    assert_eq!(global_only["count"], 1);
    let beta = ok(
        &client,
        &base,
        "bridge_skill_list",
        json!({ "project": "beta", "scope": "project" }),
    )
    .await;
    assert_eq!(beta["count"], 0);

    // Partial update keeps untouched activation fields.
    let updated = ok(
        &client,
        &base,
        "bridge_skill_update",
        json!({
            "id": project_skill_id,
            "enabled": false,
            "activation": { "min_similarity_bps": 8000 }
        }),
    )
    .await;
    assert_eq!(updated["skill"]["enabled"], false);
    assert_eq!(updated["skill"]["activation"]["mode"], "triggered");
    assert_eq!(updated["skill"]["activation"]["min_similarity_bps"], 8000);
    assert_eq!(updated["skill"]["activation"]["priority"], 80);
    assert_eq!(updated["skill"]["name"], "rust-conventions");

    // Markdown update replaces the whole skill.
    let replaced = ok(
        &client,
        &base,
        "bridge_skill_update",
        json!({
            "id": project_skill_id,
            "markdown": "---\nname: rust-conventions-v2\nmodes: [review]\n---\nPrefer thiserror in libraries.\n"
        }),
    )
    .await;
    assert_eq!(replaced["skill"]["name"], "rust-conventions-v2");
    assert_eq!(replaced["skill"]["modes"], json!(["review"]));
    assert_eq!(replaced["skill"]["enabled"], true);
    assert_eq!(replaced["skill"]["activation"]["mode"], "always");
    assert!(
        replaced["markdown"]
            .as_str()
            .unwrap()
            .contains("rust-conventions-v2")
    );

    let global_updated = ok(
        &client,
        &base,
        "bridge_skill_update",
        json!({ "id": global_id, "enabled": true }),
    )
    .await;
    assert_eq!(global_updated["skill"]["enabled"], true);
    assert_eq!(global_updated["skill"]["source"], "hub_global");

    // Validation failures.
    for (tool, args, code) in [
        (
            "bridge_skill_create",
            json!({ "scope": "hub_global", "project": "alpha", "markdown": GLOBAL_SKILL_MD }),
            "invalid_input",
        ),
        (
            "bridge_skill_create",
            json!({ "project": "__hub__", "name": "x", "body": "y" }),
            "invalid_input",
        ),
        (
            "bridge_skill_create",
            json!({ "project": "alpha", "markdown": GLOBAL_SKILL_MD, "name": "dup" }),
            "invalid_input",
        ),
        (
            "bridge_skill_create",
            json!({ "project": "alpha", "name": "no-body" }),
            "invalid_input",
        ),
        (
            "bridge_skill_create",
            json!({ "name": "no-project", "body": "b" }),
            "invalid_input",
        ),
        (
            "bridge_skill_create",
            json!({ "project": "ghost", "name": "x", "body": "y" }),
            "not_found",
        ),
        (
            "bridge_skill_create",
            json!({
                "project": "alpha", "name": "x", "body": "y",
                "activation": { "min_similarity": 0.99 }
            }),
            "invalid_input",
        ),
        (
            "bridge_skill_create",
            json!({
                "project": "alpha", "name": "x", "body": "y",
                "activation": { "min_similarity": 0.5, "min_similarity_bps": 5000 }
            }),
            "invalid_input",
        ),
        (
            "bridge_skill_create",
            json!({ "project": "alpha", "name": "x", "body": "y", "activation": { "mode": "sometimes" } }),
            "invalid_input",
        ),
        (
            "bridge_skill_create",
            json!({ "project": "alpha", "name": "x", "body": "y", "bogus": true }),
            "invalid_input",
        ),
        (
            "bridge_skill_update",
            json!({ "id": "repo:.bridge/skills/rust/SKILL.md", "enabled": false }),
            "invalid_input",
        ),
        (
            "bridge_skill_update",
            json!({ "id": "ext:registry-1:rust", "enabled": false }),
            "invalid_input",
        ),
        (
            "bridge_skill_update",
            json!({ "id": project_skill_id }),
            "invalid_input",
        ),
        (
            "bridge_skill_update",
            json!({ "id": "missing-skill", "enabled": false }),
            "not_found",
        ),
        (
            "bridge_skill_delete",
            json!({ "id": "repo:.bridge/skills/rust/SKILL.md" }),
            "invalid_input",
        ),
        (
            "bridge_skill_delete",
            json!({ "id": "missing-skill" }),
            "not_found",
        ),
    ] {
        assert_eq!(
            err_code(&client, &base, tool, args.clone()).await,
            code,
            "{tool} {args}"
        );
    }

    // Duplicate names conflict.
    assert_eq!(
        err_code(
            &client,
            &base,
            "bridge_skill_create",
            json!({ "project": "alpha", "name": "rust-conventions-v2", "body": "again" }),
        )
        .await,
        "conflict"
    );

    // Deletes.
    let deleted = ok(
        &client,
        &base,
        "bridge_skill_delete",
        json!({ "id": project_skill_id }),
    )
    .await;
    assert_eq!(deleted["deleted"], true);
    assert_eq!(deleted["id"], project_skill_id.as_str());
    let deleted_global = ok(
        &client,
        &base,
        "bridge_skill_delete",
        json!({ "id": global_id }),
    )
    .await;
    assert_eq!(deleted_global["deleted"], true);
    let empty = ok(
        &client,
        &base,
        "bridge_skill_list",
        json!({ "project": "alpha" }),
    )
    .await;
    assert_eq!(empty["count"], 0);

    // Every successful mutation notified the skill engine with the right scope.
    let alpha = Some("alpha".to_string());
    assert_eq!(
        hooks.calls(),
        vec![
            alpha.clone(),
            None,
            alpha.clone(),
            alpha.clone(),
            None,
            alpha,
            None
        ]
    );
}

#[tokio::test]
async fn interactive_owner_agent_full_autopilot_crud_with_hub_validation() {
    let store = sqlite_store_with_projects(&["alpha"]).await;
    let (state, _hooks) = setup(&store);
    // An interactive (non-dispatched) owner-trusted local agent session.
    let base = serve(&state, make_caller(AGENT, AgentRole::Agent)).await;
    let client = reqwest::Client::new();

    let created = ok(
        &client,
        &base,
        "bridge_autopilot_create",
        json!({
            "project": "alpha",
            "name": "Auto-merge when green",
            "description": "Gated auto-merge on green CI",
            "trigger": "checks_passed",
            "action": "auto_merge"
        }),
    )
    .await;
    let rule = &created["rule"];
    let rule_id = id_of(rule);
    assert_eq!(rule["project_slug"], "alpha");
    assert_eq!(rule["enabled"], true);
    assert_eq!(rule["trigger"], "checks_passed");
    assert_eq!(rule["action"], "auto_merge");
    assert_eq!(rule["cooldown_secs"], 300);
    assert_eq!(rule["created_by"], AGENT);

    let scheduled = ok(
        &client,
        &base,
        "bridge_autopilot_create",
        json!({
            "project_slug": "alpha",
            "name": "Nightly health",
            "trigger": "schedule",
            "action": "health_check",
            "schedule_interval_mins": 60,
            "enabled": false,
            "cooldown_secs": 600
        }),
    )
    .await;
    let scheduled_id = id_of(&scheduled["rule"]);
    assert_eq!(scheduled["rule"]["schedule_interval_mins"], 60);
    assert_eq!(scheduled["rule"]["enabled"], false);
    assert_eq!(scheduled["rule"]["cooldown_secs"], 600);

    // Invalid combinations and values are rejected by the hub's validation.
    for args in [
        json!({ "project": "alpha", "name": "bad", "trigger": "schedule", "action": "auto_merge", "schedule_interval_mins": 60 }),
        json!({ "project": "alpha", "name": "bad", "trigger": "checks_failed", "action": "auto_merge" }),
        json!({ "project": "alpha", "name": "bad", "trigger": "schedule", "action": "health_check" }),
        json!({ "project": "alpha", "name": "bad", "trigger": "on_push", "action": "post_wakeup" }),
        json!({ "project": "alpha", "name": "bad", "trigger": "checks_passed", "action": "rm_rf" }),
        json!({ "project": "alpha", "name": "bad", "trigger": "checks_passed", "action": "post_wakeup", "cooldown_secs": 0 }),
        json!({ "project": "alpha", "name": "  ", "trigger": "checks_passed", "action": "post_wakeup" }),
        json!({ "name": "no project", "trigger": "checks_passed", "action": "post_wakeup" }),
    ] {
        assert_eq!(
            err_code(&client, &base, "bridge_autopilot_create", args.clone()).await,
            "invalid_input",
            "{args}"
        );
    }
    assert_eq!(
        err_code(
            &client,
            &base,
            "bridge_autopilot_create",
            json!({ "project": "ghost", "name": "x", "trigger": "checks_passed", "action": "post_wakeup" }),
        )
        .await,
        "not_found"
    );

    let listed = ok(
        &client,
        &base,
        "bridge_autopilot_list",
        json!({ "project": "alpha" }),
    )
    .await;
    assert_eq!(listed["project_slug"], "alpha");
    assert_eq!(listed["count"], 2);
    assert!(listed.get("recipes").is_none());
    let with_recipes = ok(
        &client,
        &base,
        "bridge_autopilot_list",
        json!({ "project": "alpha", "include_recipes": true }),
    )
    .await;
    let recipes = with_recipes["recipes"].as_array().unwrap();
    assert!(recipes.iter().any(|r| r["key"].is_string()), "{recipes:?}");

    // Patch: pause, retune, and an invalid pair are all checked by the hub.
    let paused = ok(
        &client,
        &base,
        "bridge_autopilot_update",
        json!({ "id": rule_id, "enabled": false, "cooldown_secs": 900 }),
    )
    .await;
    assert_eq!(paused["rule"]["enabled"], false);
    assert_eq!(paused["rule"]["cooldown_secs"], 900);
    assert_eq!(paused["rule"]["action"], "auto_merge");
    assert_eq!(
        err_code(
            &client,
            &base,
            "bridge_autopilot_update",
            json!({ "id": rule_id, "trigger": "changes_requested" }),
        )
        .await,
        "invalid_input"
    );
    let rescheduled = ok(
        &client,
        &base,
        "bridge_autopilot_update",
        json!({ "id": scheduled_id, "schedule_interval_mins": 120, "target_agent": "author" }),
    )
    .await;
    assert_eq!(rescheduled["rule"]["schedule_interval_mins"], 120);
    assert_eq!(rescheduled["rule"]["target_agent"], "author");
    let cleared = ok(
        &client,
        &base,
        "bridge_autopilot_update",
        json!({ "id": scheduled_id, "target_agent": null }),
    )
    .await;
    assert_eq!(cleared["rule"]["target_agent"], Value::Null);
    for (args, code) in [
        (json!({ "id": rule_id }), "invalid_input"),
        (json!({ "id": "missing", "enabled": true }), "not_found"),
    ] {
        assert_eq!(
            err_code(&client, &base, "bridge_autopilot_update", args).await,
            code
        );
    }

    for id in [&rule_id, &scheduled_id] {
        let deleted = ok(
            &client,
            &base,
            "bridge_autopilot_delete",
            json!({ "id": id }),
        )
        .await;
        assert_eq!(deleted["deleted"], true);
        assert_eq!(deleted["id"], id.as_str());
        assert_eq!(deleted["project_slug"], "alpha");
    }
    assert_eq!(
        err_code(
            &client,
            &base,
            "bridge_autopilot_delete",
            json!({ "id": rule_id })
        )
        .await,
        "not_found"
    );
    let empty = ok(
        &client,
        &base,
        "bridge_autopilot_list",
        json!({ "project": "alpha" }),
    )
    .await;
    assert_eq!(empty["count"], 0);
}

#[tokio::test]
async fn dispatched_owner_turn_security_matrix() {
    let store = sqlite_store_with_projects(&["alpha", "beta"]).await;
    let (state, hooks) = setup(&store);
    let owner_base = serve(&state, make_caller(OWNER, AgentRole::Admin)).await;
    let owner = reqwest::Client::new();
    let base = serve(&state, make_caller(AGENT, AgentRole::Agent)).await;

    // Owner-created targets on both projects.
    let beta_skill = id_of(
        &ok(
            &owner,
            &owner_base,
            "bridge_skill_create",
            json!({ "project": "beta", "name": "beta-skill", "body": "Beta rules." }),
        )
        .await["skill"],
    );
    let beta_rule = id_of(
        &ok(
            &owner,
            &owner_base,
            "bridge_autopilot_create",
            json!({ "project": "beta", "name": "beta rule", "trigger": "checks_passed", "action": "post_wakeup" }),
        )
        .await["rule"],
    );
    let alpha_skill = id_of(
        &ok(
            &owner,
            &owner_base,
            "bridge_skill_create",
            json!({ "project": "alpha", "name": "alpha-skill", "body": "Alpha rules." }),
        )
        .await["skill"],
    );
    let alpha_rule = id_of(
        &ok(
            &owner,
            &owner_base,
            "bridge_autopilot_create",
            json!({ "project": "alpha", "name": "alpha rule", "trigger": "checks_passed", "action": "post_wakeup" }),
        )
        .await["rule"],
    );

    let legit = seed_run(&store, &RunSpec::owner_web("alpha", "channel:general")).await;
    let completed = seed_run(&store, &RunSpec::owner_web("alpha", "channel:history")).await;
    complete_run(&store, &completed).await;
    let read_only = seed_run(
        &store,
        &RunSpec {
            profile: PermissionProfile::ReadReviewReply,
            ..RunSpec::owner_web("alpha", "channel:readonly")
        },
    )
    .await;
    let subagent_scope = format!("{SUBAGENT_CHANNEL_PREFIX}sub-1");
    let subagent = seed_run(&store, &RunSpec::owner_web("alpha", &subagent_scope)).await;
    let discord = seed_run(
        &store,
        &RunSpec {
            source: MessageSource::Discord,
            author_id: "discord-user",
            author_role: None,
            ..RunSpec::owner_web("alpha", "channel:discord")
        },
    )
    .await;
    let github = seed_run(
        &store,
        &RunSpec {
            source: MessageSource::GitHub,
            author_id: "github-user",
            author_role: None,
            ..RunSpec::owner_web("alpha", "channel:github")
        },
    )
    .await;
    let tainted_coalesced = seed_run(
        &store,
        &RunSpec {
            coalesced: &[(MessageSource::Discord, "discord-user", None)],
            ..RunSpec::owner_web("alpha", "channel:tainted")
        },
    )
    .await;
    let peer_agent = seed_run(
        &store,
        &RunSpec {
            source: MessageSource::Mcp,
            author_id: "other-agent",
            author_role: Some(AgentRole::Agent),
            ..RunSpec::owner_web("alpha", "channel:peer")
        },
    )
    .await;

    let hooks_before = hooks.calls().len();
    let skill_create = json!({ "project": "alpha", "name": "blocked", "body": "Must not land." });
    let global_create =
        json!({ "scope": "hub_global", "name": "blocked-global", "body": "Must not land." });
    let rule_create = json!({
        "project": "alpha", "name": "blocked", "trigger": "checks_passed", "action": "auto_merge"
    });

    // Every non-qualifying dispatched session is refused on every write tool.
    let refused: Vec<(&str, reqwest::Client)> = vec![
        ("missing run id", dispatched_client("worktree_edit", None)),
        (
            "unknown run id",
            dispatched_client("worktree_edit", Some("drun-nonexistent-999")),
        ),
        (
            "replayed terminal run",
            dispatched_client("worktree_edit", Some(&completed)),
        ),
        (
            "read_review_reply run spoofing worktree_edit",
            dispatched_client("worktree_edit", Some(&read_only)),
        ),
        (
            "read_review_reply profile",
            dispatched_client("read_review_reply", Some(&legit)),
        ),
        (
            "subagent run",
            dispatched_client("worktree_edit", Some(&subagent)),
        ),
        (
            "discord-triggered run",
            dispatched_client("worktree_edit", Some(&discord)),
        ),
        (
            "github-triggered run",
            dispatched_client("worktree_edit", Some(&github)),
        ),
        (
            "coalesced discord batch",
            dispatched_client("worktree_edit", Some(&tainted_coalesced)),
        ),
        (
            "peer-agent-triggered run",
            dispatched_client("worktree_edit", Some(&peer_agent)),
        ),
    ];
    for (label, client) in &refused {
        for (tool, args) in [
            ("bridge_skill_create", skill_create.clone()),
            ("bridge_skill_create", global_create.clone()),
            (
                "bridge_skill_update",
                json!({ "id": alpha_skill, "enabled": false }),
            ),
            ("bridge_skill_delete", json!({ "id": alpha_skill })),
            ("bridge_autopilot_create", rule_create.clone()),
            (
                "bridge_autopilot_update",
                json!({ "id": alpha_rule, "enabled": false }),
            ),
            ("bridge_autopilot_delete", json!({ "id": alpha_rule })),
        ] {
            assert_eq!(
                err_code(client, &base, tool, args).await,
                "forbidden",
                "{label}: {tool}"
            );
        }
    }
    // Probing unknown IDs from a refused session looks the same as a refusal.
    assert_eq!(
        err_code(
            &refused[2].1,
            &base,
            "bridge_skill_delete",
            json!({ "id": "missing-skill" })
        )
        .await,
        "forbidden"
    );
    assert_eq!(
        hooks.calls().len(),
        hooks_before,
        "a refused write notified"
    );

    // Reads stay open in both profiles.
    for client in [
        dispatched_client("read_review_reply", Some(&legit)),
        dispatched_client("worktree_edit", Some(&legit)),
    ] {
        let listed = ok(
            &client,
            &base,
            "bridge_skill_list",
            json!({ "project": "alpha" }),
        )
        .await;
        assert_eq!(listed["count"], 1);
        let rules = ok(
            &client,
            &base,
            "bridge_autopilot_list",
            json!({ "project": "alpha" }),
        )
        .await;
        assert_eq!(rules["count"], 1);
    }

    // The live, untainted, owner-started worktree_edit run on alpha succeeds on alpha...
    let legit_client = dispatched_client("worktree_edit", Some(&legit));
    let created = ok(
        &legit_client,
        &base,
        "bridge_skill_create",
        json!({ "name": "owner-asked", "body": "Inferred from the run's project." }),
    )
    .await;
    assert_eq!(created["skill"]["project_slug"], "alpha");
    assert_eq!(created["skill"]["created_by"], AGENT);
    let global = ok(&legit_client, &base, "bridge_skill_create", global_create).await;
    assert_eq!(global["skill"]["source"], "hub_global");
    ok(
        &legit_client,
        &base,
        "bridge_skill_update",
        json!({ "id": alpha_skill, "enabled": false }),
    )
    .await;
    ok(
        &legit_client,
        &base,
        "bridge_skill_delete",
        json!({ "id": id_of(&created["skill"]) }),
    )
    .await;
    let rule = ok(
        &legit_client,
        &base,
        "bridge_autopilot_create",
        json!({ "name": "owner rule", "trigger": "verification_passed", "action": "auto_merge" }),
    )
    .await;
    assert_eq!(rule["rule"]["project_slug"], "alpha");
    ok(
        &legit_client,
        &base,
        "bridge_autopilot_update",
        json!({ "id": alpha_rule, "enabled": false }),
    )
    .await;
    ok(
        &legit_client,
        &base,
        "bridge_autopilot_delete",
        json!({ "id": id_of(&rule["rule"]) }),
    )
    .await;

    // ...but never reaches across to beta.
    for (tool, args) in [
        (
            "bridge_skill_create",
            json!({ "project": "beta", "name": "cross", "body": "No." }),
        ),
        (
            "bridge_skill_update",
            json!({ "id": beta_skill, "enabled": false }),
        ),
        ("bridge_skill_delete", json!({ "id": beta_skill })),
        (
            "bridge_autopilot_create",
            json!({ "project": "beta", "name": "cross", "trigger": "checks_passed", "action": "auto_merge" }),
        ),
        (
            "bridge_autopilot_update",
            json!({ "id": beta_rule, "enabled": false }),
        ),
        ("bridge_autopilot_delete", json!({ "id": beta_rule })),
    ] {
        assert_eq!(
            err_code(&legit_client, &base, tool, args).await,
            "forbidden",
            "cross-project {tool}"
        );
    }
    assert!(
        store
            .get_project_skill(&beta_skill)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        store
            .get_autopilot_rule(&beta_rule)
            .await
            .unwrap()
            .is_some()
    );

    let alpha = Some("alpha".to_string());
    assert_eq!(
        hooks.calls()[hooks_before..].to_vec(),
        vec![alpha.clone(), None, alpha.clone(), alpha]
    );
}

#[tokio::test]
async fn members_call_sessions_and_read_only_roles_cannot_write() {
    let store = sqlite_store_with_projects(&["alpha", "beta"]).await;
    let (state, _hooks) = setup(&store);
    let owner_base = serve(&state, make_caller(OWNER, AgentRole::Admin)).await;
    let client = reqwest::Client::new();
    let skill_id = id_of(
        &ok(
            &client,
            &owner_base,
            "bridge_skill_create",
            json!({ "project": "alpha", "name": "alpha-skill", "body": "Alpha rules." }),
        )
        .await["skill"],
    );
    let rule_id = id_of(
        &ok(
            &client,
            &owner_base,
            "bridge_autopilot_create",
            json!({ "project": "alpha", "name": "alpha rule", "trigger": "checks_passed", "action": "post_wakeup" }),
        )
        .await["rule"],
    );
    ok(
        &client,
        &owner_base,
        "bridge_autopilot_create",
        json!({ "project": "beta", "name": "beta rule", "trigger": "checks_passed", "action": "post_wakeup" }),
    )
    .await;

    let writes = [
        (
            "bridge_skill_create",
            json!({ "project": "alpha", "name": "member", "body": "No." }),
        ),
        (
            "bridge_skill_create",
            json!({ "scope": "hub_global", "name": "member", "body": "No." }),
        ),
        (
            "bridge_skill_update",
            json!({ "id": skill_id, "enabled": false }),
        ),
        ("bridge_skill_delete", json!({ "id": skill_id })),
        (
            "bridge_autopilot_create",
            json!({ "project": "alpha", "name": "m", "trigger": "checks_passed", "action": "auto_merge" }),
        ),
        (
            "bridge_autopilot_update",
            json!({ "id": rule_id, "enabled": false }),
        ),
        ("bridge_autopilot_delete", json!({ "id": rule_id })),
    ];

    for (label, role) in [
        ("contributor", MemberRole::Contributor),
        ("viewer", MemberRole::Viewer),
    ] {
        let member =
            make_caller(&format!("member-{label}"), AgentRole::Agent).with_member(MemberScope {
                member_id: format!("mem-{label}"),
                display_name: format!("Member {label}"),
                roles: BTreeMap::from([("alpha".to_string(), role)]),
            });
        let base = serve(&state, member).await;
        for (tool, args) in &writes {
            assert_eq!(
                err_code(&client, &base, tool, args.clone()).await,
                "forbidden",
                "{label}: {tool}"
            );
        }
        // Reads follow the member's reach: their project only, named explicitly.
        let skills = ok(
            &client,
            &base,
            "bridge_skill_list",
            json!({ "project": "alpha" }),
        )
        .await;
        assert_eq!(skills["count"], 1);
        let rules = ok(
            &client,
            &base,
            "bridge_autopilot_list",
            json!({ "project": "alpha" }),
        )
        .await;
        assert_eq!(rules["count"], 1);
        for (tool, args) in [
            ("bridge_skill_list", json!({ "project": "beta" })),
            ("bridge_autopilot_list", json!({ "project": "beta" })),
            ("bridge_skill_list", json!({})),
            ("bridge_autopilot_list", json!({})),
        ] {
            assert_eq!(
                err_code(&client, &base, tool, args.clone()).await,
                "forbidden",
                "{label}: {tool} {args}"
            );
        }
    }

    // A voice call session is closed to every skill/autopilot tool.
    let call = McpCaller::call_session(
        AGENT,
        CallScope {
            call_id: "call-1".to_string(),
            project_slug: "alpha".to_string(),
            may_act: true,
        },
    );
    let call_base = serve(&state, call).await;
    for (tool, args) in writes.iter().cloned().chain([
        ("bridge_skill_list", json!({ "project": "alpha" })),
        ("bridge_autopilot_list", json!({ "project": "alpha" })),
    ]) {
        let (is_err, body) = call_tool(&client, &call_base, tool, args).await.unwrap();
        assert!(is_err, "call session {tool}: {body}");
        assert_eq!(body["code"], "forbidden", "{tool}");
    }

    // A read-only token never writes.
    let read_only_base = serve(&state, make_caller("observer", AgentRole::ReadOnly)).await;
    for (tool, args) in &writes {
        assert_eq!(
            err_code(&client, &read_only_base, tool, args.clone()).await,
            "forbidden",
            "read-only: {tool}"
        );
    }
    assert!(store.get_project_skill(&skill_id).await.unwrap().is_some());
    assert!(store.get_autopilot_rule(&rule_id).await.unwrap().is_some());
}
