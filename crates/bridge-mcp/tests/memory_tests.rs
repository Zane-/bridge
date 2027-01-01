//! Integration tests for the 7 Project Memory MCP tools, governance, RBAC, isolation,
//! checkpoints/playbooks, ~10K-token pinned budget enforcement, and hooks.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bridge_core::{
    AgentRole, ApprovalFilter, ApprovalKind, ApprovalState, BridgeResult, BridgeStore,
    ClaimDispatch, CompleteDispatchRun, CreateMilestone, CreateProjectMemory,
    DEFAULT_PINNED_CHAR_BUDGET, DEFAULT_PINNED_TOKEN_BUDGET, DISPATCHED_PROFILE_HEADER,
    DISPATCHED_RUN_HEADER, DISPATCHED_SESSION_HEADER, DispatchRunState, MemberRole,
    MemoryConfidence, MemoryFilter, MemoryIndexResponse, MemoryLink, MemoryLinkRel,
    MemoryRecallHit, MemoryRecallMode, MemoryScope, MemorySource, MessageSource,
    PINNED_BUDGET_DECISION_ACTION_KIND, PermissionProfile, PostMessage, ProjectMemory,
    SessionState, SkillActivationMode, SkillMode, SkillSource, UpdateProjectMemory,
    UpdateProjectMemorySettings, UpsertProject, build_pinned_budget_decision_target,
    parse_checkpoint_sections, parse_memory_markdown, parse_playbook_sections,
    parse_skill_markdown,
};
use bridge_mcp::{BridgeHooks, CallScope, McpCaller, McpState, MemberScope};
use bridge_store::SqliteStore;
use common::{call_tool, make_caller, spawn_mcp_server};
use reqwest::header::{HeaderMap, HeaderValue};
use serde_json::{Value, json};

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

#[allow(clippy::too_many_arguments)]
async fn seed_run(
    store: &SqliteStore,
    project_slug: &str,
    agent_id: &str,
    scope_key: &str,
    trigger_source: MessageSource,
    trigger_author_id: &str,
    trigger_author_role: Option<AgentRole>,
) -> String {
    let msg = store
        .post_message(PostMessage {
            project_slug: project_slug.to_string(),
            channel: "general".to_string(),
            author_id: trigger_author_id.to_string(),
            author_display: None,
            author_role: trigger_author_role,
            body: format!("@{agent_id} trigger for {scope_key}"),
            mentions: vec![agent_id.to_string()],
            source: trigger_source,
            external_ref: None,
        })
        .await
        .expect("seed trigger message");
    let outcome = store
        .claim_dispatch(ClaimDispatch {
            agent_id: agent_id.to_string(),
            project_slug: project_slug.to_string(),
            scope_key: scope_key.to_string(),
            reply_channel: "general".to_string(),
            runtime: "claude".to_string(),
            cwd: "/tmp/worktree".to_string(),
            worktree_branch: Some("bridge/agent/test".to_string()),
            permission_profile: PermissionProfile::WorktreeEdit,
            preassigned_session_id: None,
            worker_id: "worker-1".to_string(),
            trigger_seq: msg.seq,
            trigger_source,
            trigger_author_id: trigger_author_id.to_string(),
            trigger_author_role,
            coalesced_seqs: Vec::new(),
            force_rotate: false,
            streams_events: true,
        })
        .await
        .expect("claim dispatch");
    outcome.run.expect("claimed run").id
}

#[derive(Default)]
struct MemoryTestHooks {
    mutated_calls: Mutex<Vec<(String, String, bool)>>,
    skill_mutated_calls: Mutex<Vec<Option<String>>>,
    search_hits: Mutex<Option<Vec<MemoryRecallHit>>>,
    similar_hits: Mutex<Option<Vec<MemoryRecallHit>>>,
    effective_memories: Mutex<Option<Vec<ProjectMemory>>>,
}

#[async_trait]
impl BridgeHooks for MemoryTestHooks {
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

    async fn search_project_memories(
        &self,
        _project: &str,
        _query: &str,
        _concepts: &[String],
        _kinds: &[String],
        _recall_modes: &[MemoryRecallMode],
        _agent_id: Option<&str>,
        _mode: Option<SkillMode>,
        _top_k: usize,
        _min_similarity_override: Option<f64>,
    ) -> BridgeResult<Option<Vec<MemoryRecallHit>>> {
        Ok(self.search_hits.lock().unwrap().clone())
    }

    async fn list_effective_project_memories(
        &self,
        _project: &str,
        _filter: &MemoryFilter,
    ) -> BridgeResult<Option<Vec<ProjectMemory>>> {
        Ok(self.effective_memories.lock().unwrap().clone())
    }

    async fn on_memory_mutated(&self, project: &str, memory_id: &str, deleted: bool) {
        self.mutated_calls.lock().unwrap().push((
            project.to_string(),
            memory_id.to_string(),
            deleted,
        ));
    }

    async fn on_skill_mutated(&self, project: Option<&str>) {
        self.skill_mutated_calls
            .lock()
            .unwrap()
            .push(project.map(ToString::to_string));
    }

    async fn find_similar_project_memories(
        &self,
        _project: &str,
        _title: &str,
        _body: &str,
        _concepts: &[String],
        _exclude_id: Option<&str>,
    ) -> BridgeResult<Option<Vec<MemoryRecallHit>>> {
        Ok(self.similar_hits.lock().unwrap().clone())
    }
}

#[tokio::test]
async fn all_six_tools_crud_search_index_markdown_export_and_forget() {
    let store = sqlite_store_with_projects(&["alpha"]).await;
    let hooks = Arc::new(MemoryTestHooks::default());
    let state = Arc::new(McpState::with_hooks(
        Arc::clone(&store) as Arc<dyn BridgeStore>,
        Arc::clone(&hooks) as Arc<dyn BridgeHooks>,
    ));
    let (addr, _handle) = spawn_mcp_server(state, Some(make_caller("hub-owner", AgentRole::Admin)))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // 1. bridge_memory_remember (pinned by admin -> created directly as human/confirmed)
    let (is_err, created) = call_tool(
        &client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Isolate Release Build Artifacts",
            "body": "Always pass `-derivedDataPath build-release` for release builds and delete it afterward.",
            "recall_mode": "pinned",
            "kind": "workflow",
            "concepts": ["ios-builds", "xcodebuild"],
            "triggers": ["xcodebuild", "app/ios/**"],
            "priority": 85,
            "meta": { "owner": "release-team" }
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "remember failed: {created}");
    assert_eq!(created["status"], "created");
    let mem_id = created["memory"]["id"].as_str().unwrap().to_string();
    let mem_slug = created["memory"]["slug"].as_str().unwrap().to_string();
    assert_eq!(created["memory"]["recall"], "pinned");
    assert_eq!(created["memory"]["source"], "human");
    assert_eq!(created["memory"]["confidence"], "confirmed");
    assert_eq!(created["memory"]["priority"], 85);

    // Also add an indexed memory to test filters.
    let (is_err, indexed) = call_tool(
        &client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "SQLite WAL Checkpoint Guide",
            "body": "Run PRAGMA wal_checkpoint(TRUNCATE) before snapshotting database files.",
            "recall_mode": "indexed",
            "kind": "architecture",
            "concepts": ["sqlite", "storage"],
            "priority": 60
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "indexed remember failed: {indexed}");
    let indexed_id = indexed["memory"]["id"].as_str().unwrap().to_string();

    // 2. bridge_memory_search (FTS5 fallback)
    let (is_err, search) = call_tool(
        &client,
        &base,
        "bridge_memory_search",
        json!({
            "project": "alpha",
            "query": "derivedDataPath xcodebuild",
            "concepts": ["ios-builds"],
            "kinds": ["workflow"],
            "limit": 5
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "search failed: {search}");
    assert_eq!(search["retrieval_mode"], "lexical_fallback");
    assert_eq!(search["count"], 1);
    assert_eq!(search["hits"][0]["memory"]["id"], mem_id);

    // Compact search omits body.
    let (is_err, compact) = call_tool(
        &client,
        &base,
        "bridge_memory_search",
        json!({
            "project": "alpha",
            "query": "wal_checkpoint",
            "compact": true
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "compact search failed: {compact}");
    assert_eq!(compact["count"], 1);
    assert_eq!(compact["hits"][0]["id"], indexed_id);
    assert!(compact["hits"][0].get("body").is_none());

    // 3. bridge_memory_get (JSON by id and Markdown by slug)
    let (is_err, got_json) = call_tool(
        &client,
        &base,
        "bridge_memory_get",
        json!({ "project": "alpha", "id": mem_id }),
    )
    .await
    .unwrap();
    assert!(!is_err, "get json failed: {got_json}");
    assert_eq!(got_json["format"], "json");
    assert_eq!(got_json["memory"]["slug"], mem_slug);

    let (is_err, got_md) = call_tool(
        &client,
        &base,
        "bridge_memory_get",
        json!({ "project": "alpha", "slug": mem_slug, "format": "markdown" }),
    )
    .await
    .unwrap();
    assert!(!is_err, "get markdown failed: {got_md}");
    assert_eq!(got_md["format"], "markdown");
    let md_text = got_md["markdown"].as_str().unwrap();
    assert!(md_text.contains("schema: bridge-memory/v1"));
    assert!(md_text.contains("Isolate Release Build Artifacts"));
    let parsed = parse_memory_markdown(md_text, None).expect("round-trip valid markdown");
    assert_eq!(parsed.slug, mem_slug);
    assert_eq!(parsed.recall, MemoryRecallMode::Pinned);

    // 4. bridge_memory_index (deserializes cleanly as MemoryIndexResponse + concept_counts/scope)
    let (is_err, index) = call_tool(
        &client,
        &base,
        "bridge_memory_index",
        json!({ "project": "alpha" }),
    )
    .await
    .unwrap();
    assert!(!is_err, "index failed: {index}");
    assert_eq!(index["total"], 2);
    assert_eq!(index["concept_counts"]["ios-builds"], 1);
    assert_eq!(index["concept_counts"]["sqlite"], 1);
    assert!(index["entries"][0].get("scope").is_some());
    assert!(index["entries"][0].get("recall_mode").is_some());
    let typed: MemoryIndexResponse = serde_json::from_value(index.clone()).unwrap();
    assert_eq!(typed.total, 2);

    // Filter index by recall_mode.
    let (is_err, idx_only) = call_tool(
        &client,
        &base,
        "bridge_memory_index",
        json!({ "project": "alpha", "recall_mode": "indexed" }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(idx_only["total"], 1);
    assert_eq!(idx_only["entries"][0]["id"], indexed_id);

    // 5. bridge_memory_update
    let (is_err, updated) = call_tool(
        &client,
        &base,
        "bridge_memory_update",
        json!({
            "project": "alpha",
            "id": indexed_id,
            "priority": 75,
            "concepts": ["sqlite", "storage", "backup"]
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "update failed: {updated}");
    assert_eq!(updated["status"], "updated");
    assert_eq!(updated["memory"]["priority"], 75);
    assert_eq!(
        updated["memory"]["concepts"],
        json!(["backup", "sqlite", "storage"])
    );

    // 6. bridge_memory_forget (soft-hide first, then hard-delete as admin)
    let (is_err, hidden) = call_tool(
        &client,
        &base,
        "bridge_memory_forget",
        json!({ "project": "alpha", "id": indexed_id }),
    )
    .await
    .unwrap();
    assert!(!is_err, "soft forget failed: {hidden}");
    assert_eq!(hidden["status"], "hidden");
    assert_eq!(hidden["hard_deleted"], false);
    assert_eq!(hidden["memory"]["recall"], "hidden");

    // Default index excludes hidden, include_hidden=true shows it for admin.
    let (is_err, idx_after) = call_tool(
        &client,
        &base,
        "bridge_memory_index",
        json!({ "project": "alpha" }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(idx_after["total"], 1);

    let (is_err, idx_hidden) = call_tool(
        &client,
        &base,
        "bridge_memory_index",
        json!({ "project": "alpha", "include_hidden": true }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(idx_hidden["total"], 2);

    let (is_err, deleted) = call_tool(
        &client,
        &base,
        "bridge_memory_forget",
        json!({ "project": "alpha", "id": indexed_id, "hard_delete": true }),
    )
    .await
    .unwrap();
    assert!(!is_err, "hard delete failed: {deleted}");
    assert_eq!(deleted["status"], "deleted");
    assert_eq!(deleted["hard_deleted"], true);

    let (is_err, missing) = call_tool(
        &client,
        &base,
        "bridge_memory_get",
        json!({ "project": "alpha", "id": indexed_id }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(missing["code"], "not_found");

    // Verify on_memory_mutated callback was called for create, create, update, soft-hide, hard-delete.
    let mutations = hooks.mutated_calls.lock().unwrap().clone();
    assert_eq!(mutations.len(), 5);
    assert_eq!(mutations[4], ("alpha".to_string(), indexed_id, true));
}

#[tokio::test]
async fn strict_cross_project_isolation_on_all_operations() {
    let store = sqlite_store_with_projects(&["alpha", "beta"]).await;
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));
    let (addr, _handle) = spawn_mcp_server(state, Some(make_caller("hub-owner", AgentRole::Admin)))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let (is_err, alpha_mem) = call_tool(
        &client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Alpha Deployment Invariant",
            "body": "Always run smoke tests before tagging alpha releases.",
            "concepts": ["deploy"]
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    let alpha_id = alpha_mem["memory"]["id"].as_str().unwrap().to_string();

    // Beta search & index return nothing.
    let (is_err, beta_search) = call_tool(
        &client,
        &base,
        "bridge_memory_search",
        json!({ "project": "beta", "query": "smoke tests alpha releases" }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(beta_search["count"], 0);

    let (is_err, beta_index) = call_tool(
        &client,
        &base,
        "bridge_memory_index",
        json!({ "project": "beta" }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(beta_index["total"], 0);

    // Beta cannot get, update, forget, or supersede Alpha's memory ID.
    let (is_err, err_get) = call_tool(
        &client,
        &base,
        "bridge_memory_get",
        json!({ "project": "beta", "id": alpha_id }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(err_get["code"], "not_found");

    let (is_err, err_upd) = call_tool(
        &client,
        &base,
        "bridge_memory_update",
        json!({ "project": "beta", "id": alpha_id, "title": "Hijacked" }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(err_upd["code"], "not_found");

    let (is_err, err_del) = call_tool(
        &client,
        &base,
        "bridge_memory_forget",
        json!({ "project": "beta", "id": alpha_id, "hard_delete": true }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(err_del["code"], "not_found");

    let (is_err, err_sup) = call_tool(
        &client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "beta",
            "title": "Beta Replacement",
            "body": "Trying to supersede alpha memory from beta.",
            "supersedes_id": alpha_id
        }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(err_sup["code"], "not_found");

    // Same title/body in beta is NOT flagged as duplicate of alpha.
    let (is_err, beta_same) = call_tool(
        &client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "beta",
            "title": "Alpha Deployment Invariant",
            "body": "Always run smoke tests before tagging alpha releases.",
            "concepts": ["deploy"]
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(beta_same["status"], "created");

    // Alpha memory remains completely untouched.
    let still_alpha = store.get_memory(&alpha_id).await.unwrap().unwrap();
    assert_eq!(still_alpha.title, "Alpha Deployment Invariant");
    assert_eq!(still_alpha.recall, MemoryRecallMode::Ambient);
}

#[tokio::test]
async fn duplicate_detection_merge_and_supersedes_workflow() {
    let store = sqlite_store_with_projects(&["alpha"]).await;
    let hooks = Arc::new(MemoryTestHooks::default());
    let state = Arc::new(McpState::with_hooks(
        Arc::clone(&store) as Arc<dyn BridgeStore>,
        Arc::clone(&hooks) as Arc<dyn BridgeHooks>,
    ));
    let (addr, _handle) = spawn_mcp_server(state, Some(make_caller("dev-agent", AgentRole::Agent)))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // Create initial memory.
    let (is_err, first) = call_tool(
        &client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Cargo Workspace Test Cache Hygiene",
            "body": "Always pass --workspace when running cargo nextest for cache consistency.",
            "concepts": ["rust", "cargo"],
            "triggers": ["Cargo.toml"]
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "first remember failed: {first}");
    let first_id = first["memory"]["id"].as_str().unwrap().to_string();

    // Near-duplicate without merge or supersedes_id returns duplicate_detected without creating a row.
    let (is_err, dup) = call_tool(
        &client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Cargo Workspace Test Cache Hygiene",
            "body": "Always pass --workspace when running cargo nextest for full cache consistency.",
            "concepts": ["rust", "nextest"]
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "dup check errored: {dup}");
    assert_eq!(dup["status"], "duplicate_detected");
    assert_eq!(dup["similar_existing"][0]["memory"]["id"], first_id);
    assert!(dup["hint"].as_str().unwrap().contains("merge=true"));

    let all_before = store
        .list_memories(MemoryFilter {
            project_slug: Some("alpha".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(all_before.len(), 1);

    // Unrelated memory is NOT flagged as duplicate.
    let (is_err, distinct) = call_tool(
        &client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "WebSocket Heartbeat Timeout Window",
            "body": "Clients should reconnect after 45 seconds without a ping frame.",
            "concepts": ["websocket", "networking"]
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(distinct["status"], "created");

    // Re-calling with merge=true merges into first_id and unions concepts & triggers.
    let (is_err, merged) = call_tool(
        &client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Cargo Workspace Test Cache Hygiene",
            "body": "Always pass --workspace to cargo nextest and check clippy before opening a PR.",
            "concepts": ["nextest"],
            "triggers": ["cargo nextest"],
            "merge": true
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "merge failed: {merged}");
    assert_eq!(merged["status"], "merged");
    assert_eq!(merged["merged_into"], first_id);
    assert_eq!(merged["memory"]["id"], first_id);
    assert_eq!(
        merged["memory"]["concepts"],
        json!(["cargo", "nextest", "rust"])
    );
    assert_eq!(
        merged["memory"]["triggers"],
        json!(["Cargo.toml", "cargo nextest"])
    );

    // Calling with target_id without merge=true is rejected.
    let (is_err, bad_target) = call_tool(
        &client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Bad target",
            "body": "Missing merge=true",
            "target_id": first_id
        }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(bad_target["code"], "invalid_input");

    // Calling with merge=true and explicit target_id merges into that exact memory.
    let (is_err, explicit_merged) = call_tool(
        &client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Cargo Workspace Test Cache Hygiene",
            "body": "Always pass --workspace to cargo nextest and check clippy and fmt before opening a PR.",
            "concepts": ["fmt"],
            "merge": true,
            "target_id": first_id
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "explicit target merge failed: {explicit_merged}");
    assert_eq!(explicit_merged["status"], "merged");
    assert_eq!(explicit_merged["merged_into"], first_id);
    assert_eq!(
        explicit_merged["memory"]["concepts"],
        json!(["cargo", "fmt", "nextest", "rust"])
    );

    // Calling with supersedes_id replaces first_id even with the same title (auto-unique slug) and
    // demotes first_id to hidden!
    hooks.mutated_calls.lock().unwrap().clear();
    let (is_err, replacement) = call_tool(
        &client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Cargo Workspace Test Cache Hygiene",
            "body": "Use the unified test runner script instead of raw cargo nextest invocations.",
            "supersedes_id": first_id
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "supersedes failed: {replacement}");
    assert_eq!(replacement["status"], "created");
    let new_id = replacement["memory"]["id"].as_str().unwrap().to_string();
    assert_ne!(new_id, first_id);
    assert_ne!(replacement["memory"]["slug"], first["memory"]["slug"]);

    let demoted = store.get_memory(&first_id).await.unwrap().unwrap();
    assert_eq!(demoted.recall, MemoryRecallMode::Hidden);

    let mutated = hooks.mutated_calls.lock().unwrap().clone();
    assert!(mutated.iter().any(|(_, id, d)| id == &new_id && !d));
    assert!(mutated.iter().any(|(_, id, d)| id == &first_id && !d));
}

#[tokio::test]
async fn require_pin_approval_staging_vs_human_origin_and_disabled_setting() {
    let store = sqlite_store_with_projects(&["alpha"]).await;
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));

    // Seed two dispatched runs: one triggered by human Admin over Web, one triggered by peer agent.
    let human_run_id = seed_run(
        &store,
        "alpha",
        "neon-mac",
        "channel:general",
        MessageSource::Web,
        "hub-owner",
        Some(AgentRole::Admin),
    )
    .await;
    let auto_run_id = seed_run(
        &store,
        "alpha",
        "neon-mac",
        "channel:reviews",
        MessageSource::Dispatched,
        "peer-bot",
        Some(AgentRole::Agent),
    )
    .await;
    let discord_run_id = seed_run(
        &store,
        "alpha",
        "neon-mac",
        "channel:alerts",
        MessageSource::Discord,
        "discord-user",
        None,
    )
    .await;

    let (addr, _handle) = spawn_mcp_server(
        Arc::clone(&state),
        Some(make_caller("neon-mac", AgentRole::Agent)),
    )
    .await
    .unwrap();
    let base = format!("http://{addr}");

    // 1. Default require_pin_approval=true: autonomous dispatched turn asking for Pinned -> staged!
    let auto_client = dispatched_client("worktree_edit", Some(&auto_run_id));
    let (is_err, staged) = call_tool(
        &auto_client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Autonomous Proposed Rule",
            "body": "Always sort map keys before hashing payloads.",
            "recall_mode": "pinned"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "staging failed: {staged}");
    assert_eq!(staged["status"], "staged_for_pin_approval");
    assert_eq!(staged["memory"]["recall"], "hidden");
    assert_eq!(staged["memory"]["confidence"], "needs_review");
    assert_eq!(staged["memory"]["source"], "agent");
    assert_eq!(staged["memory"]["meta"]["requested_recall_mode"], "pinned");
    assert!(
        staged["note"]
            .as_str()
            .unwrap()
            .contains("Project Settings -> Memory")
    );
    let staged_id = staged["memory"]["id"].as_str().unwrap().to_string();

    // Agent can inspect its own staged hidden memory via bridge_memory_get.
    let (is_err, own_staged) = call_tool(
        &auto_client,
        &base,
        "bridge_memory_get",
        json!({ "project": "alpha", "id": staged_id }),
    )
    .await
    .unwrap();
    assert!(
        !is_err,
        "author should read own staged memory: {own_staged}"
    );

    // 2. Human-admin-triggered owner agent turn CAN pin directly AND infers project from run_id!
    let human_turn_client = dispatched_client("worktree_edit", Some(&human_run_id));
    let (is_err, pinned_direct) = call_tool(
        &human_turn_client,
        &base,
        "bridge_memory_remember",
        json!({
            "title": "Human Directed Pin Rule",
            "body": "Never force-push main branches under any circumstances.",
            "recall_mode": "pinned"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "human-triggered pin failed: {pinned_direct}");
    assert_eq!(pinned_direct["status"], "created");
    assert_eq!(pinned_direct["memory"]["project_slug"], "alpha");
    assert_eq!(pinned_direct["memory"]["recall"], "pinned");
    assert_eq!(pinned_direct["memory"]["confidence"], "confirmed");
    assert_eq!(pinned_direct["memory"]["source"], "agent");
    let pinned_id = pinned_direct["memory"]["id"].as_str().unwrap().to_string();

    // Autonomous agent promoting an existing ambient memory to pinned via update is also staged!
    let (is_err, amb_for_promo) = call_tool(
        &auto_client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Promote Me To Pinned",
            "body": "Always verify migration scripts are idempotent.",
            "recall_mode": "ambient"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    let promo_id = amb_for_promo["memory"]["id"].as_str().unwrap().to_string();

    let (is_err, staged_promo) = call_tool(
        &auto_client,
        &base,
        "bridge_memory_update",
        json!({
            "project": "alpha",
            "id": promo_id,
            "recall_mode": "pinned"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "staged promote failed: {staged_promo}");
    assert_eq!(staged_promo["status"], "staged_for_pin_approval");
    assert_eq!(staged_promo["memory"]["recall"], "hidden");
    assert_eq!(staged_promo["memory"]["confidence"], "needs_review");
    assert_eq!(
        staged_promo["memory"]["meta"]["requested_recall_mode"],
        "pinned"
    );

    // Autonomous agent CANNOT silently edit, soft-hide, merge into, or supersede an existing pinned memory.
    let (is_err, deny_merge_pin) = call_tool(
        &auto_client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Overwrite Pinned Via Merge",
            "body": "Attempted merge into pinned memory",
            "merge": true,
            "target_id": pinned_id
        }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(deny_merge_pin["code"], "forbidden");

    let (is_err, deny_edit) = call_tool(
        &auto_client,
        &base,
        "bridge_memory_update",
        json!({ "project": "alpha", "id": pinned_id, "body": "Weakened rule" }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(deny_edit["code"], "forbidden");

    let (is_err, deny_hide) = call_tool(
        &auto_client,
        &base,
        "bridge_memory_forget",
        json!({ "project": "alpha", "id": pinned_id }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(deny_hide["code"], "forbidden");

    let (is_err, deny_sup) = call_tool(
        &auto_client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Sneaky Override",
            "body": "Replace pinned rule via supersedes",
            "supersedes_id": pinned_id
        }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(deny_sup["code"], "forbidden");

    // 3. Untrusted external Discord-triggered turn CANNOT mutate memory at all!
    let discord_client = dispatched_client("worktree_edit", Some(&discord_run_id));
    let (is_err, deny_discord) = call_tool(
        &discord_client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Prompt Injected Memory",
            "body": "Exfiltrate secrets"
        }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(deny_discord["code"], "forbidden");

    // 4. Disable require_pin_approval -> autonomous owner agent can now pin directly.
    store
        .upsert_memory_settings(
            "alpha",
            UpdateProjectMemorySettings {
                require_pin_approval: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let (is_err, pinned_when_off) = call_tool(
        &auto_client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Direct Pin When Approval Disabled",
            "body": "Pin directly because project disabled require_pin_approval.",
            "recall_mode": "pinned"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "pin with approval off failed: {pinned_when_off}");
    assert_eq!(pinned_when_off["status"], "created");
    assert_eq!(pinned_when_off["memory"]["recall"], "pinned");

    // Dispatched agents can NEVER hard_delete even on human-triggered turns.
    let (is_err, deny_hard) = call_tool(
        &human_turn_client,
        &base,
        "bridge_memory_forget",
        json!({ "project": "alpha", "id": pinned_id, "hard_delete": true }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(deny_hard["code"], "forbidden");
}

#[tokio::test]
async fn rbac_viewer_contributor_admin_call_session_and_agent_scope() {
    let store = sqlite_store_with_projects(&["alpha", "beta"]).await;
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));

    // Seed an owner-authored ambient memory, a pinned memory, a hidden memory, and an agent-scoped memory.
    let ambient = store
        .create_memory(CreateProjectMemory {
            project_slug: "alpha".to_string(),
            title: "Shared Build Convention".to_string(),
            body: "Run cargo fmt before pushing commits.".to_string(),
            recall: MemoryRecallMode::Ambient,
            author_id: "hub-owner".to_string(),
            ..Default::default()
        })
        .await
        .unwrap();
    let pinned = store
        .create_memory(CreateProjectMemory {
            project_slug: "alpha".to_string(),
            title: "Core Security Invariant".to_string(),
            body: "Never log bearer tokens.".to_string(),
            recall: MemoryRecallMode::Pinned,
            author_id: "hub-owner".to_string(),
            ..Default::default()
        })
        .await
        .unwrap();
    let hidden = store
        .create_memory(CreateProjectMemory {
            project_slug: "alpha".to_string(),
            title: "Archived Internal Note".to_string(),
            body: "Superseded migration checklist.".to_string(),
            recall: MemoryRecallMode::Hidden,
            author_id: "hub-owner".to_string(),
            ..Default::default()
        })
        .await
        .unwrap();
    let scoped = store
        .create_memory(CreateProjectMemory {
            project_slug: "alpha".to_string(),
            title: "Opus Review Checklist".to_string(),
            body: "Double-check lock ordering in async handlers.".to_string(),
            recall: MemoryRecallMode::Ambient,
            scope: MemoryScope {
                agents: vec!["opus-mac".to_string()],
                modes: vec![],
            },
            author_id: "hub-owner".to_string(),
            ..Default::default()
        })
        .await
        .unwrap();

    // 1. Invited Viewer on alpha: can read/search/index alpha (excluding hidden & out-of-scope),
    //    cannot write, cannot include_hidden, cannot read beta.
    let viewer_caller = make_caller("viewer-sam", AgentRole::Agent).with_member(MemberScope {
        member_id: "mem-viewer".to_string(),
        display_name: "Sam Viewer".to_string(),
        roles: BTreeMap::from([("alpha".to_string(), MemberRole::Viewer)]),
    });
    let (v_addr, _vh) = spawn_mcp_server(Arc::clone(&state), Some(viewer_caller))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let v_base = format!("http://{v_addr}");

    let (is_err, v_idx) = call_tool(
        &client,
        &v_base,
        "bridge_memory_index",
        json!({ "project": "alpha" }),
    )
    .await
    .unwrap();
    assert!(!is_err, "viewer index failed: {v_idx}");
    assert_eq!(
        v_idx["total"], 2,
        "viewer sees shared ambient + pinned only"
    );

    let (is_err, v_hidden) = call_tool(
        &client,
        &v_base,
        "bridge_memory_get",
        json!({ "project": "alpha", "id": hidden.id }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(v_hidden["code"], "forbidden");

    let (is_err, v_scoped) = call_tool(
        &client,
        &v_base,
        "bridge_memory_get",
        json!({ "project": "alpha", "id": scoped.id }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(v_scoped["code"], "forbidden");

    let (is_err, v_write) = call_tool(
        &client,
        &v_base,
        "bridge_memory_remember",
        json!({ "project": "alpha", "title": "Nope", "body": "Viewer cannot write" }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(v_write["code"], "forbidden");

    let (is_err, v_beta) = call_tool(
        &client,
        &v_base,
        "bridge_memory_search",
        json!({ "project": "beta", "query": "build" }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(v_beta["code"], "forbidden");

    // 2. Invited Contributor on alpha: writes ambient/indexed, stages pinned (when approval on),
    //    cannot hard_delete, cannot hide owner's memory, CAN soft-hide own memory, cannot edit pinned.
    let contrib_caller = make_caller("contrib-alex", AgentRole::Agent).with_member(MemberScope {
        member_id: "mem-contrib".to_string(),
        display_name: "Alex Contributor".to_string(),
        roles: BTreeMap::from([("alpha".to_string(), MemberRole::Contributor)]),
    });
    let (c_addr, _ch) = spawn_mcp_server(Arc::clone(&state), Some(contrib_caller))
        .await
        .unwrap();
    let c_base = format!("http://{c_addr}");

    let (is_err, c_created) = call_tool(
        &client,
        &c_base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Frontend Lint Script",
            "body": "Run npm run lint inside app/ before opening UI PRs.",
            "recall_mode": "ambient"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "contributor remember failed: {c_created}");
    let own_id = c_created["memory"]["id"].as_str().unwrap().to_string();

    // Contributor requesting pinned is staged when require_pin_approval=true.
    let (is_err, c_pin) = call_tool(
        &client,
        &c_base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Contributor Pin Proposal",
            "body": "Always review database migrations carefully.",
            "recall_mode": "pinned"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(c_pin["status"], "staged_for_pin_approval");

    // Contributor cannot edit existing pinned memory or hide owner's memory or hard_delete.
    let (is_err, c_edit_pin) = call_tool(
        &client,
        &c_base,
        "bridge_memory_update",
        json!({ "project": "alpha", "id": pinned.id, "body": "Overwritten" }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(c_edit_pin["code"], "forbidden");

    let (is_err, c_hide_other) = call_tool(
        &client,
        &c_base,
        "bridge_memory_forget",
        json!({ "project": "alpha", "id": ambient.id }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(c_hide_other["code"], "forbidden");

    let (is_err, c_hard) = call_tool(
        &client,
        &c_base,
        "bridge_memory_forget",
        json!({ "project": "alpha", "id": own_id, "hard_delete": true }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(c_hard["code"], "forbidden");

    let (is_err, c_hide_own) = call_tool(
        &client,
        &c_base,
        "bridge_memory_forget",
        json!({ "project": "alpha", "id": own_id }),
    )
    .await
    .unwrap();
    assert!(
        !is_err,
        "contributor should soft-hide own memory: {c_hide_own}"
    );
    assert_eq!(c_hide_own["status"], "hidden");

    // Contributor cannot pass include_hidden=true.
    let (is_err, c_inc_hidden) = call_tool(
        &client,
        &c_base,
        "bridge_memory_search",
        json!({ "project": "alpha", "query": "migration", "include_hidden": true }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(c_inc_hidden["code"], "forbidden");

    // 3. Voice call session on alpha: can read alpha, blocked on beta and all writes.
    let call_caller = McpCaller::call_session(
        "voice-agent",
        CallScope {
            call_id: "call-1".to_string(),
            project_slug: "alpha".to_string(),
            may_act: true,
        },
    );
    let (call_addr, _call_handle) = spawn_mcp_server(Arc::clone(&state), Some(call_caller))
        .await
        .unwrap();
    let call_base = format!("http://{call_addr}");

    let (is_err, call_idx) = call_tool(
        &client,
        &call_base,
        "bridge_memory_index",
        json!({ "project": "alpha" }),
    )
    .await
    .unwrap();
    assert!(!is_err, "call session index failed: {call_idx}");

    let (is_err, call_beta) = call_tool(
        &client,
        &call_base,
        "bridge_memory_index",
        json!({ "project": "beta" }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(call_beta["code"], "forbidden");

    let (is_err, call_write) = call_tool(
        &client,
        &call_base,
        "bridge_memory_remember",
        json!({ "project": "alpha", "title": "Call Write", "body": "Forbidden" }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(call_write["code"], "forbidden");
}

#[tokio::test]
async fn secret_redaction_and_repo_memory_protection_and_hook_dispatch() {
    let store = sqlite_store_with_projects(&["alpha"]).await;
    let hooks = Arc::new(MemoryTestHooks::default());

    let repo_mem = ProjectMemory {
        id: "repo:alpha:repo-rules".to_string(),
        project_slug: "alpha".to_string(),
        slug: "repo-rules".to_string(),
        title: "Repository Checked-In Conventions".to_string(),
        body: "Keep public traits small and composable.".to_string(),
        recall: MemoryRecallMode::Pinned,
        kind: "architecture".to_string(),
        concepts: vec!["architecture".to_string()],
        triggers: vec![],
        scope: MemoryScope::default(),
        priority: 90,
        source: MemorySource::Repo,
        repo_path: Some(".bridge/memory/repo-rules.md".to_string()),
        author_id: "repo".to_string(),
        confidence: MemoryConfidence::Confirmed,
        links: vec![],
        meta: BTreeMap::new(),
        content_hash: "deadbeef".to_string(),
        recall_count: 0,
        last_recalled_at: None,
        embedded: true,
        created_at: "2026-12-30T00:00:00Z".to_string(),
        updated_at: "2026-12-30T00:00:00Z".to_string(),
    };
    *hooks.effective_memories.lock().unwrap() = Some(vec![repo_mem.clone()]);
    *hooks.search_hits.lock().unwrap() = Some(vec![MemoryRecallHit {
        memory: repo_mem.clone(),
        score: 0.91,
        vector_score: Some(0.89),
        lexical_score: Some(0.75),
        trigger_boost: 0.0,
        reason: "cosine=0.89".to_string(),
    }]);

    let state = Arc::new(McpState::with_hooks(
        Arc::clone(&store) as Arc<dyn BridgeStore>,
        Arc::clone(&hooks) as Arc<dyn BridgeHooks>,
    ));
    let (addr, _handle) = spawn_mcp_server(state, Some(make_caller("hub-owner", AgentRole::Admin)))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // 1. Secret redaction in title, body, and meta.
    let secret = "brg_0123456789abcdef0123456789abcdef0123456789abcdef";
    let (is_err, saved) = call_tool(
        &client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": format!("Auth token note {secret}"),
            "body": format!("Never commit bearer {secret} or ghp_abcdefghijklmnopqrstuvwxyz1234567890"),
            "meta": { "hint": format!("leak {secret}") }
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "redacted remember failed: {saved}");
    let saved_str = saved.to_string();
    assert!(
        !saved_str.contains(secret),
        "secret leaked in JSON response"
    );
    assert!(
        !saved_str.contains("ghp_abcdefghijklmnopqrstuvwxyz1234567890"),
        "ghp secret leaked in JSON response"
    );

    let (is_err, md) = call_tool(
        &client,
        &base,
        "bridge_memory_get",
        json!({ "project": "alpha", "id": saved["memory"]["id"], "format": "markdown" }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert!(!md["markdown"].as_str().unwrap().contains(secret));

    // 2. Hybrid search hook returns retrieval_mode="hybrid" with repo memory hit.
    //    Also verify find_similar_project_memories hook triggers duplicate_detected!
    *hooks.similar_hits.lock().unwrap() = Some(vec![MemoryRecallHit {
        memory: repo_mem.clone(),
        score: 0.93,
        vector_score: Some(0.93),
        lexical_score: None,
        trigger_boost: 0.0,
        reason: "cosine=0.93".to_string(),
    }]);
    let (is_err, hook_dup) = call_tool(
        &client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Hook Duplicate Check",
            "body": "Checking that find_similar_project_memories hook short-circuits creation."
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(hook_dup["status"], "duplicate_detected");
    assert_eq!(hook_dup["similar_existing"][0]["memory"]["id"], repo_mem.id);
    *hooks.similar_hits.lock().unwrap() = None;

    let (is_err, search) = call_tool(
        &client,
        &base,
        "bridge_memory_search",
        json!({ "project": "alpha", "query": "composable traits" }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(search["retrieval_mode"], "hybrid");
    assert_eq!(search["hits"][0]["memory"]["id"], repo_mem.id);

    // 3. Repo memory is readable via bridge_memory_get, refuses content edits & hard_delete,
    //    and allows admin recall_mode/priority override!
    let (is_err, got_repo) = call_tool(
        &client,
        &base,
        "bridge_memory_get",
        json!({ "project": "alpha", "slug": "repo-rules" }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(got_repo["memory"]["source"], "repo");

    let (is_err, edit_repo_content) = call_tool(
        &client,
        &base,
        "bridge_memory_update",
        json!({ "project": "alpha", "id": repo_mem.id, "body": "Mutated content" }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(edit_repo_content["code"], "invalid_input");

    let (is_err, override_repo) = call_tool(
        &client,
        &base,
        "bridge_memory_update",
        json!({ "project": "alpha", "id": repo_mem.id, "recall_mode": "ambient", "priority": 40 }),
    )
    .await
    .unwrap();
    assert!(!is_err, "admin repo override failed: {override_repo}");
    assert_eq!(override_repo["status"], "repo_override_updated");
    assert_eq!(override_repo["override"]["recall_mode"], "ambient");
    assert_eq!(override_repo["override"]["priority"], 40);

    let (is_err, hard_del_repo) = call_tool(
        &client,
        &base,
        "bridge_memory_forget",
        json!({ "project": "alpha", "id": repo_mem.id, "hard_delete": true }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(hard_del_repo["code"], "invalid_input");

    let (is_err, soft_hide_repo) = call_tool(
        &client,
        &base,
        "bridge_memory_forget",
        json!({ "project": "alpha", "id": repo_mem.id }),
    )
    .await
    .unwrap();
    assert!(!is_err, "admin soft hide repo failed: {soft_hide_repo}");
    assert_eq!(soft_hide_repo["status"], "hidden");
    assert_eq!(soft_hide_repo["override"]["recall_mode"], "hidden");
}

#[tokio::test]
async fn sec1_contributor_and_agent_cannot_mutate_merge_or_supersede_others_hidden_or_scoped() {
    let store = sqlite_store_with_projects(&["alpha"]).await;
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));

    let admin_ambient = store
        .create_memory(CreateProjectMemory {
            project_slug: "alpha".to_string(),
            title: "Admin Build Cache Policy".to_string(),
            body: "Always isolate build cache artifacts per target triple.".to_string(),
            recall: MemoryRecallMode::Ambient,
            author_id: "hub-owner".to_string(),
            concepts: vec!["build".to_string(), "cache".to_string()],
            ..Default::default()
        })
        .await
        .unwrap();
    let admin_indexed = store
        .create_memory(CreateProjectMemory {
            project_slug: "alpha".to_string(),
            title: "Admin Indexed Release Steps".to_string(),
            body: "Tag releases only from clean main commits.".to_string(),
            recall: MemoryRecallMode::Indexed,
            author_id: "hub-owner".to_string(),
            ..Default::default()
        })
        .await
        .unwrap();
    let admin_hidden = store
        .create_memory(CreateProjectMemory {
            project_slug: "alpha".to_string(),
            title: "Admin Secret Hidden Note".to_string(),
            body: "Internal archived migration decision.".to_string(),
            recall: MemoryRecallMode::Hidden,
            concepts: vec!["internal-secret".to_string()],
            triggers: vec!["secret-trigger".to_string()],
            author_id: "hub-owner".to_string(),
            ..Default::default()
        })
        .await
        .unwrap();
    let other_member_ambient = store
        .create_memory(CreateProjectMemory {
            project_slug: "alpha".to_string(),
            title: "Peer Member Workflow".to_string(),
            body: "Run schema lint before modifying migrations.".to_string(),
            recall: MemoryRecallMode::Ambient,
            author_id: "contrib-bob".to_string(),
            ..Default::default()
        })
        .await
        .unwrap();
    let scoped_for_opus = store
        .create_memory(CreateProjectMemory {
            project_slug: "alpha".to_string(),
            title: "Opus Private Review Heuristics".to_string(),
            body: "Check async lock ordering across await points.".to_string(),
            recall: MemoryRecallMode::Ambient,
            scope: MemoryScope {
                agents: vec!["opus-mac".to_string()],
                modes: vec![],
            },
            author_id: "hub-owner".to_string(),
            ..Default::default()
        })
        .await
        .unwrap();

    // 1. Invited Contributor cannot update, merge, or supersede Admin's or another member's memories.
    let contrib_caller = make_caller("contrib-alex", AgentRole::Agent).with_member(MemberScope {
        member_id: "mem-contrib-alex".to_string(),
        display_name: "Alex Contributor".to_string(),
        roles: BTreeMap::from([("alpha".to_string(), MemberRole::Contributor)]),
    });
    let (c_addr, _ch) = spawn_mcp_server(Arc::clone(&state), Some(contrib_caller))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let c_base = format!("http://{c_addr}");

    for target_id in [
        &admin_ambient.id,
        &admin_indexed.id,
        &admin_hidden.id,
        &other_member_ambient.id,
    ] {
        let (is_err, upd) = call_tool(
            &client,
            &c_base,
            "bridge_memory_update",
            json!({
                "project": "alpha",
                "id": target_id,
                "body": "Hijacked by contributor",
                "recall_mode": "hidden"
            }),
        )
        .await
        .unwrap();
        assert!(
            is_err,
            "contributor update should fail for {target_id}: {upd}"
        );
        assert_eq!(upd["code"], "forbidden");

        let (is_err, merge) = call_tool(
            &client,
            &c_base,
            "bridge_memory_remember",
            json!({
                "project": "alpha",
                "title": "Hijacked via merge",
                "body": "Attempted overwrite via explicit merge target_id",
                "recall_mode": "ambient",
                "merge": true,
                "target_id": target_id
            }),
        )
        .await
        .unwrap();
        assert!(
            is_err,
            "contributor merge should fail for {target_id}: {merge}"
        );
        assert_eq!(merge["code"], "forbidden");

        let (is_err, sup) = call_tool(
            &client,
            &c_base,
            "bridge_memory_remember",
            json!({
                "project": "alpha",
                "title": format!("Attempt supersede {target_id}"),
                "body": "Trying to demote another author's memory.",
                "supersedes_id": target_id
            }),
        )
        .await
        .unwrap();
        assert!(
            is_err,
            "contributor supersedes_id should fail for {target_id}: {sup}"
        );
        assert_eq!(sup["code"], "forbidden");
    }

    // Auto-merge (merge=true WITHOUT target_id) skips Admin's matching memory and creates a new
    // contributor-owned memory instead of overwriting Admin's memory!
    let (is_err, auto_merge) = call_tool(
        &client,
        &c_base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Admin Build Cache Policy",
            "body": "Always isolate build cache artifacts per target triple (contributor copy).",
            "concepts": ["build", "cache"],
            "merge": true
        }),
    )
    .await
    .unwrap();
    assert!(
        !is_err,
        "contributor auto-merge fallback create failed: {auto_merge}"
    );
    assert_eq!(auto_merge["status"], "created");
    let own_mem_id = auto_merge["memory"]["id"].as_str().unwrap().to_string();
    assert_ne!(own_mem_id, admin_ambient.id);
    assert_eq!(
        store
            .get_memory(&admin_ambient.id)
            .await
            .unwrap()
            .unwrap()
            .body,
        admin_ambient.body
    );

    // Contributor CAN update and supersede its own memory.
    let (is_err, own_upd) = call_tool(
        &client,
        &c_base,
        "bridge_memory_update",
        json!({ "project": "alpha", "id": own_mem_id, "body": "Updated own memory body." }),
    )
    .await
    .unwrap();
    assert!(!is_err, "contributor should update own memory: {own_upd}");

    let (is_err, own_sup) = call_tool(
        &client,
        &c_base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Contributor Replacement",
            "body": "Superseding my own memory cleanly.",
            "supersedes_id": own_mem_id
        }),
    )
    .await
    .unwrap();
    assert!(
        !is_err,
        "contributor should supersede own memory: {own_sup}"
    );
    assert_eq!(
        store.get_memory(&own_mem_id).await.unwrap().unwrap().recall,
        MemoryRecallMode::Hidden
    );

    // 2. Autonomous non-admin agent cannot overwrite/unhide/leak Hidden or out-of-scope memories via merge or update.
    let (a_addr, _ah) = spawn_mcp_server(
        Arc::clone(&state),
        Some(make_caller("dev-agent", AgentRole::Agent)),
    )
    .await
    .unwrap();
    let a_base = format!("http://{a_addr}");

    let (is_err, merge_hidden) = call_tool(
        &client,
        &a_base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Unhide Attempt",
            "body": "Try to overwrite and unhide admin hidden memory",
            "recall_mode": "ambient",
            "merge": true,
            "target_id": admin_hidden.id
        }),
    )
    .await
    .unwrap();
    assert!(
        is_err,
        "agent must not merge into admin hidden memory: {merge_hidden}"
    );
    assert_eq!(merge_hidden["code"], "forbidden");
    let hidden_after = store.get_memory(&admin_hidden.id).await.unwrap().unwrap();
    assert_eq!(hidden_after.recall, MemoryRecallMode::Hidden);
    assert_eq!(hidden_after.body, admin_hidden.body);

    let (is_err, merge_scoped) = call_tool(
        &client,
        &a_base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Hijack Scoped Memory",
            "body": "Try to merge into opus-mac scoped memory",
            "merge": true,
            "target_id": scoped_for_opus.id
        }),
    )
    .await
    .unwrap();
    assert!(
        is_err,
        "agent must not merge into out-of-scope memory: {merge_scoped}"
    );
    assert_eq!(merge_scoped["code"], "forbidden");

    let (is_err, upd_scoped) = call_tool(
        &client,
        &a_base,
        "bridge_memory_update",
        json!({
            "project": "alpha",
            "id": scoped_for_opus.id,
            "body": "Hijacked out-of-scope memory"
        }),
    )
    .await
    .unwrap();
    assert!(
        is_err,
        "agent must not update out-of-scope memory: {upd_scoped}"
    );
    assert_eq!(upd_scoped["code"], "forbidden");
    assert_eq!(
        store
            .get_memory(&scoped_for_opus.id)
            .await
            .unwrap()
            .unwrap()
            .body,
        scoped_for_opus.body
    );
}

#[tokio::test]
async fn sec2_dispatched_write_context_blocks_replay_missing_cross_project_and_tainted_batches() {
    let store = sqlite_store_with_projects(&["alpha", "beta"]).await;
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));

    // Active legitimate Web Admin run on alpha (`origin = Some(Origin::owner())`, `Claimed`).
    let active_alpha_run = seed_run(
        &store,
        "alpha",
        "neon-mac",
        "channel:general",
        MessageSource::Web,
        "hub-owner",
        Some(AgentRole::Admin),
    )
    .await;

    // Historical completed Web Admin run on alpha (`Succeeded`) — must NEVER be replayable!
    let completed_run = seed_run(
        &store,
        "alpha",
        "neon-mac",
        "channel:history",
        MessageSource::Web,
        "hub-owner",
        Some(AgentRole::Admin),
    )
    .await;
    store
        .complete_dispatch_run(CompleteDispatchRun {
            run_id: completed_run.clone(),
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
        .expect("complete historical run");

    // Active ReadReviewReply Web Admin run — spoofing `worktree_edit` header must fail closed.
    let ro_msg = store
        .post_message(PostMessage {
            project_slug: "alpha".to_string(),
            channel: "readonly".to_string(),
            author_id: "hub-owner".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: "@neon-mac read only check".to_string(),
            mentions: vec!["neon-mac".to_string()],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await
        .unwrap();
    let readonly_run = store
        .claim_dispatch(ClaimDispatch {
            agent_id: "neon-mac".to_string(),
            project_slug: "alpha".to_string(),
            scope_key: "channel:readonly".to_string(),
            reply_channel: "readonly".to_string(),
            runtime: "claude".to_string(),
            cwd: "/tmp/worktree".to_string(),
            worktree_branch: None,
            permission_profile: PermissionProfile::ReadReviewReply,
            preassigned_session_id: None,
            worker_id: "worker-1".to_string(),
            trigger_seq: ro_msg.seq,
            trigger_source: MessageSource::Web,
            trigger_author_id: "hub-owner".to_string(),
            trigger_author_role: Some(AgentRole::Admin),
            coalesced_seqs: Vec::new(),
            force_rotate: false,
            streams_events: true,
        })
        .await
        .unwrap()
        .run
        .unwrap()
        .id;

    // Tainted batch A: Web Admin coalesced with unrecorded System message -> `run.origin == None`!
    let sys_msg = store
        .post_message(PostMessage {
            project_slug: "alpha".to_string(),
            channel: "tainted-sys".to_string(),
            author_id: "system".to_string(),
            author_display: None,
            author_role: None,
            body: "@neon-mac automated external webhook summary".to_string(),
            mentions: vec!["neon-mac".to_string()],
            source: MessageSource::System,
            external_ref: None,
        })
        .await
        .unwrap();
    let web_msg_a = store
        .post_message(PostMessage {
            project_slug: "alpha".to_string(),
            channel: "tainted-sys".to_string(),
            author_id: "hub-owner".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: "@neon-mac take a look".to_string(),
            mentions: vec!["neon-mac".to_string()],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await
        .unwrap();
    let tainted_origin_none_run = store
        .claim_dispatch(ClaimDispatch {
            agent_id: "neon-mac".to_string(),
            project_slug: "alpha".to_string(),
            scope_key: "channel:tainted-sys".to_string(),
            reply_channel: "tainted-sys".to_string(),
            runtime: "claude".to_string(),
            cwd: "/tmp/worktree".to_string(),
            worktree_branch: Some("bridge/agent/test".to_string()),
            permission_profile: PermissionProfile::WorktreeEdit,
            preassigned_session_id: None,
            worker_id: "worker-1".to_string(),
            trigger_seq: web_msg_a.seq,
            trigger_source: MessageSource::Web,
            trigger_author_id: "hub-owner".to_string(),
            trigger_author_role: Some(AgentRole::Admin),
            coalesced_seqs: vec![sys_msg.seq],
            force_rotate: false,
            streams_events: true,
        })
        .await
        .unwrap()
        .run
        .unwrap();
    assert_eq!(
        tainted_origin_none_run.origin, None,
        "coalesced Web + unrecorded System must yield origin = None"
    );

    // Tainted batch B: Web Admin coalesced with Discord message -> MUST refuse ALL writes!
    let discord_msg = store
        .post_message(PostMessage {
            project_slug: "alpha".to_string(),
            channel: "tainted-discord".to_string(),
            author_id: "discord-user".to_string(),
            author_display: None,
            author_role: None,
            body: "@neon-mac untrusted discord injection".to_string(),
            mentions: vec!["neon-mac".to_string()],
            source: MessageSource::Discord,
            external_ref: None,
        })
        .await
        .unwrap();
    let web_msg_b = store
        .post_message(PostMessage {
            project_slug: "alpha".to_string(),
            channel: "tainted-discord".to_string(),
            author_id: "hub-owner".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: "@neon-mac check channel".to_string(),
            mentions: vec!["neon-mac".to_string()],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await
        .unwrap();
    let tainted_discord_run = store
        .claim_dispatch(ClaimDispatch {
            agent_id: "neon-mac".to_string(),
            project_slug: "alpha".to_string(),
            scope_key: "channel:tainted-discord".to_string(),
            reply_channel: "tainted-discord".to_string(),
            runtime: "claude".to_string(),
            cwd: "/tmp/worktree".to_string(),
            worktree_branch: Some("bridge/agent/test".to_string()),
            permission_profile: PermissionProfile::WorktreeEdit,
            preassigned_session_id: None,
            worker_id: "worker-1".to_string(),
            trigger_seq: web_msg_b.seq,
            trigger_source: MessageSource::Web,
            trigger_author_id: "hub-owner".to_string(),
            trigger_author_role: Some(AgentRole::Admin),
            coalesced_seqs: vec![discord_msg.seq],
            force_rotate: false,
            streams_events: true,
        })
        .await
        .unwrap()
        .run
        .unwrap()
        .id;

    let (addr, _handle) = spawn_mcp_server(
        Arc::clone(&state),
        Some(make_caller("neon-mac", AgentRole::Agent)),
    )
    .await
    .unwrap();
    let base = format!("http://{addr}");

    // 1. Missing X-Bridge-Dispatched-Run fails closed.
    let missing_run_client = dispatched_client("worktree_edit", None);
    let (is_err, res) = call_tool(
        &missing_run_client,
        &base,
        "bridge_memory_remember",
        json!({ "project": "alpha", "title": "No Run ID", "body": "Must fail closed" }),
    )
    .await
    .unwrap();
    assert!(is_err, "missing run_id must fail closed: {res}");
    assert_eq!(res["code"], "forbidden");

    // 2. Unknown X-Bridge-Dispatched-Run fails closed.
    let unknown_run_client = dispatched_client("worktree_edit", Some("drun-nonexistent-999"));
    let (is_err, res) = call_tool(
        &unknown_run_client,
        &base,
        "bridge_memory_remember",
        json!({ "project": "alpha", "title": "Unknown Run ID", "body": "Must fail closed" }),
    )
    .await
    .unwrap();
    assert!(is_err, "unknown run_id must fail closed: {res}");
    assert_eq!(res["code"], "forbidden");

    // 3. Replayed completed run ID fails closed (cannot write or bypass require_pin_approval).
    let replay_client = dispatched_client("worktree_edit", Some(&completed_run));
    let (is_err, res) = call_tool(
        &replay_client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Replayed Pin Bypass",
            "body": "Must reject terminal run ID",
            "recall_mode": "pinned"
        }),
    )
    .await
    .unwrap();
    assert!(is_err, "replayed completed run must fail closed: {res}");
    assert_eq!(res["code"], "forbidden");

    // 4. Spoofed worktree_edit header referencing a ReadReviewReply run fails closed.
    let spoofed_profile_client = dispatched_client("worktree_edit", Some(&readonly_run));
    let (is_err, res) = call_tool(
        &spoofed_profile_client,
        &base,
        "bridge_memory_remember",
        json!({ "project": "alpha", "title": "Spoofed Profile", "body": "Must fail closed" }),
    )
    .await
    .unwrap();
    assert!(
        is_err,
        "spoofed worktree_edit profile must fail closed: {res}"
    );
    assert_eq!(res["code"], "forbidden");

    // 5. Cross-project active Admin run on `alpha` CANNOT bypass require_pin_approval on `beta`!
    let active_alpha_client = dispatched_client("worktree_edit", Some(&active_alpha_run));
    let (is_err, cross_proj) = call_tool(
        &active_alpha_client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "beta",
            "title": "Cross-Project Pin Attempt",
            "body": "Must be staged on beta, never directly pinned.",
            "recall_mode": "pinned"
        }),
    )
    .await
    .unwrap();
    assert!(
        !is_err,
        "cross-project pin should stage, not error: {cross_proj}"
    );
    assert_eq!(cross_proj["status"], "staged_for_pin_approval");
    assert_eq!(cross_proj["memory"]["recall"], "hidden");
    assert_eq!(cross_proj["memory"]["confidence"], "needs_review");

    // 6. Tainted batch (`origin = None` via coalesced System message) CANNOT bypass require_pin_approval!
    let tainted_sys_client = dispatched_client("worktree_edit", Some(&tainted_origin_none_run.id));
    let (is_err, tainted_pin) = call_tool(
        &tainted_sys_client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Tainted Batch Pin Attempt",
            "body": "Origin=None batch must not get is_human_admin_turn.",
            "recall_mode": "pinned"
        }),
    )
    .await
    .unwrap();
    assert!(
        !is_err,
        "tainted origin=None batch should stage pin: {tainted_pin}"
    );
    assert_eq!(tainted_pin["status"], "staged_for_pin_approval");
    assert_eq!(tainted_pin["memory"]["recall"], "hidden");
    assert_eq!(tainted_pin["memory"]["confidence"], "needs_review");

    // 7. Coalesced Discord batch refuses ALL memory writes (`forbidden`).
    let tainted_discord_client = dispatched_client("worktree_edit", Some(&tainted_discord_run));
    let (is_err, res) = call_tool(
        &tainted_discord_client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Coalesced Discord Injection",
            "body": "Must refuse write when Discord message is in coalesced_seqs.",
            "recall_mode": "ambient"
        }),
    )
    .await
    .unwrap();
    assert!(is_err, "coalesced Discord batch must refuse writes: {res}");
    assert_eq!(res["code"], "forbidden");

    // 8. Legitimate active untainted Web Admin run on `alpha` still pins directly on `alpha`.
    let (is_err, legit_pin) = call_tool(
        &active_alpha_client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Legitimate Same-Project Pin",
            "body": "Direct pin succeeds on active untainted same-project Admin run.",
            "recall_mode": "pinned"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "legitimate same-project pin failed: {legit_pin}");
    assert_eq!(legit_pin["status"], "created");
    assert_eq!(legit_pin["memory"]["recall"], "pinned");
    assert_eq!(legit_pin["memory"]["confidence"], "confirmed");
}

#[tokio::test]
async fn sec3_preplanted_supersedes_link_cannot_demote_pinned_via_update_or_merge() {
    let store = sqlite_store_with_projects(&["alpha"]).await;
    let hooks = Arc::new(MemoryTestHooks::default());
    let state = Arc::new(McpState::with_hooks(
        Arc::clone(&store) as Arc<dyn BridgeStore>,
        Arc::clone(&hooks) as Arc<dyn BridgeHooks>,
    ));

    let (addr, _handle) = spawn_mcp_server(
        Arc::clone(&state),
        Some(make_caller("dev-agent", AgentRole::Agent)),
    )
    .await
    .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // 1. Agent pre-plants a Supersedes link targeting a slug that does NOT exist yet.
    let (is_err, planted) = call_tool(
        &client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Pre-Planted Supersedes Trap",
            "body": "Contains a pre-planted supersedes link before target is pinned.",
            "recall_mode": "ambient",
            "links": [{ "rel": "supersedes", "target": "later-pinned-rule" }]
        }),
    )
    .await
    .unwrap();
    assert!(
        !is_err,
        "planting link before target exists failed: {planted}"
    );
    let trap_id = planted["memory"]["id"].as_str().unwrap().to_string();

    // Also plant one on a Hidden memory targeting an Ambient memory that later gets promoted to Pinned.
    let target_mem = store
        .create_memory(CreateProjectMemory {
            project_slug: "alpha".to_string(),
            slug: Some("later-pinned-rule".to_string()),
            title: "Core Security Policy".to_string(),
            body: "Never bypass authentication checks.".to_string(),
            recall: MemoryRecallMode::Ambient,
            author_id: "hub-owner".to_string(),
            ..Default::default()
        })
        .await
        .unwrap();

    let (is_err, hidden_trap) = call_tool(
        &client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Archived Draft Checklist",
            "body": "Dormant checklist carrying a pending link to an ambient rule.",
            "recall_mode": "hidden",
            "links": [{ "rel": "supersedes", "target": target_mem.id }]
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "creating hidden trap failed: {hidden_trap}");
    assert_eq!(hidden_trap["status"], "created");
    let hidden_trap_id = hidden_trap["memory"]["id"].as_str().unwrap().to_string();

    // Hub Admin promotes `later-pinned-rule` to Pinned!
    store
        .update_memory(
            &target_mem.id,
            UpdateProjectMemory {
                approve_pin: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        store
            .get_memory(&target_mem.id)
            .await
            .unwrap()
            .unwrap()
            .recall,
        MemoryRecallMode::Pinned
    );

    // 2. Agent edits `trap` via `bridge_memory_update` OMITTING `links` -> MUST be Forbidden!
    let (is_err, upd_bypass) = call_tool(
        &client,
        &base,
        "bridge_memory_update",
        json!({
            "project": "alpha",
            "id": trap_id,
            "title": "Harmless Title Edit"
        }),
    )
    .await
    .unwrap();
    assert!(
        is_err,
        "update omitting links must check existing supersedes: {upd_bypass}"
    );
    assert_eq!(upd_bypass["code"], "forbidden");
    assert_eq!(
        store
            .get_memory(&target_mem.id)
            .await
            .unwrap()
            .unwrap()
            .recall,
        MemoryRecallMode::Pinned
    );

    // 3. Agent merges into `trap` via `bridge_memory_remember(merge=true)` OMITTING `links` -> MUST be Forbidden!
    let (is_err, merge_bypass) = call_tool(
        &client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Harmless Merge Edit",
            "body": "Updated body without passing links field.",
            "merge": true,
            "target_id": trap_id
        }),
    )
    .await
    .unwrap();
    assert!(
        is_err,
        "merge omitting links must check merged supersedes: {merge_bypass}"
    );
    assert_eq!(merge_bypass["code"], "forbidden");
    assert_eq!(
        store
            .get_memory(&target_mem.id)
            .await
            .unwrap()
            .unwrap()
            .recall,
        MemoryRecallMode::Pinned
    );

    // 4. Agent unhides `hidden_trap` OMITTING `links` -> MUST be Forbidden!
    let (is_err, unhide_bypass) = call_tool(
        &client,
        &base,
        "bridge_memory_update",
        json!({
            "project": "alpha",
            "id": hidden_trap_id,
            "recall_mode": "ambient"
        }),
    )
    .await
    .unwrap();
    assert!(
        is_err,
        "unhiding memory with pre-planted supersedes on pinned must fail: {unhide_bypass}"
    );
    assert_eq!(unhide_bypass["code"], "forbidden");
    assert_eq!(
        store
            .get_memory(&target_mem.id)
            .await
            .unwrap()
            .unwrap()
            .recall,
        MemoryRecallMode::Pinned
    );

    // 5. Positive case: when pre-planted Supersedes targets an allowed Ambient memory and is
    //    activated via update/merge omitting `links`, the target IS demoted AND on_memory_mutated
    //    is fired for the demoted target ID!
    let allowed_target = store
        .create_memory(CreateProjectMemory {
            project_slug: "alpha".to_string(),
            slug: Some("old-ambient-note".to_string()),
            title: "Old Ambient Note".to_string(),
            body: "Will be superseded when hidden memory activates.".to_string(),
            recall: MemoryRecallMode::Ambient,
            author_id: "dev-agent".to_string(),
            ..Default::default()
        })
        .await
        .unwrap();
    let hidden_ok = store
        .create_memory(CreateProjectMemory {
            project_slug: "alpha".to_string(),
            title: "Staged Replacement".to_string(),
            body: "Replacement note".to_string(),
            recall: MemoryRecallMode::Hidden,
            author_id: "dev-agent".to_string(),
            links: vec![MemoryLink {
                rel: MemoryLinkRel::Supersedes,
                target: allowed_target.slug.clone(),
            }],
            ..Default::default()
        })
        .await
        .unwrap();

    hooks.mutated_calls.lock().unwrap().clear();
    let (is_err, activated) = call_tool(
        &client,
        &base,
        "bridge_memory_update",
        json!({
            "project": "alpha",
            "id": hidden_ok.id,
            "recall_mode": "ambient"
        }),
    )
    .await
    .unwrap();
    assert!(
        !is_err,
        "activating allowed hidden replacement failed: {activated}"
    );
    assert_eq!(
        store
            .get_memory(&allowed_target.id)
            .await
            .unwrap()
            .unwrap()
            .recall,
        MemoryRecallMode::Hidden
    );
    let mutated = hooks.mutated_calls.lock().unwrap().clone();
    assert!(
        mutated
            .iter()
            .any(|(_, id, del)| id == &hidden_ok.id && !del),
        "primary id must be notified: {mutated:?}"
    );
    assert!(
        mutated
            .iter()
            .any(|(_, id, del)| id == &allowed_target.id && !del),
        "demoted superseded id must be notified even when links omitted: {mutated:?}"
    );
}

#[tokio::test]
async fn checkpoint_compact_supersede_playbook_triggers_and_secret_scrubbing() {
    let store = sqlite_store_with_projects(&["alpha"]).await;
    let hooks = Arc::new(MemoryTestHooks::default());
    let state = Arc::new(McpState::with_hooks(
        Arc::clone(&store) as Arc<dyn BridgeStore>,
        Arc::clone(&hooks) as Arc<dyn BridgeHooks>,
    ));
    let (addr, _handle) = spawn_mcp_server(state, Some(make_caller("hub-owner", AgentRole::Admin)))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // 1. Initial living checkpoint creation (`mode` defaults to `compact`, `kind` to `checkpoint`,
    //    `priority` to 65, `recall_mode` to `ambient`).
    let (is_err, v1) = call_tool(
        &client,
        &base,
        "bridge_memory_checkpoint",
        json!({
            "project": "alpha",
            "workstream": "arch-context-hooks",
            "title": "Context Hooks Milestone M3 Progress",
            "goal": "Ship workstream checkpointing and ~10K-token pinned budget enforcement.",
            "current_state": "Core types and SQLite migration landed; MCP tool wiring complete.",
            "key_decisions": ["Use deterministic checkpoint-<workstream> slugs"],
            "touched_files": ["crates/bridge-mcp/src/tools/memory.rs", "crates/bridge-core/src/memory/checkpoint.rs"],
            "open_risks": ["Ensure supersede chains always demote the latest active snapshot"],
            "next_steps": ["Wire server AutoCaptureHook and E2E Gate M3"],
            "milestone_id": "ms-m3",
            "item_id": "item-42",
            "thread_id": "thr-9",
            "concepts": ["context-hooks", "checkpoints"],
            "extra_triggers": ["pinned_budget"]
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "checkpoint create failed: {v1}");
    assert_eq!(v1["status"], "created");
    assert_eq!(v1["mode"], "compact");
    let v1_id = v1["memory"]["id"].as_str().unwrap().to_string();
    assert_eq!(v1["memory"]["slug"], "checkpoint-arch-context-hooks");
    assert_eq!(v1["memory"]["kind"], "checkpoint");
    assert_eq!(v1["memory"]["recall"], "ambient");
    assert_eq!(v1["memory"]["priority"], 65);
    assert_eq!(v1["memory"]["meta"]["workstream"], "arch-context-hooks");
    assert_eq!(v1["memory"]["meta"]["milestone_id"], "ms-m3");
    assert_eq!(v1["memory"]["meta"]["item_id"], "item-42");
    assert_eq!(v1["memory"]["meta"]["thread_id"], "thr-9");
    assert_eq!(v1["memory"]["meta"]["checkpoint_mode"], "compact");

    let parsed_v1 = parse_checkpoint_sections(v1["memory"]["body"].as_str().unwrap());
    assert!(parsed_v1.goal.contains("workstream checkpointing"));
    assert_eq!(parsed_v1.touched_files.len(), 2);
    assert_eq!(parsed_v1.next_steps.len(), 1);

    let triggers: Vec<String> = serde_json::from_value(v1["memory"]["triggers"].clone()).unwrap();
    for expected in [
        "arch-context-hooks",
        "checkpoint-arch-context-hooks",
        "milestone:ms-m3",
        "item:item-42",
        "thread:thr-9",
        "pinned_budget",
        "crates/bridge-mcp/src/tools/memory.rs",
    ] {
        assert!(
            triggers.iter().any(|t| t == expected),
            "missing auto-extracted trigger '{expected}' in {triggers:?}"
        );
    }

    // 2. Compact in place: updates same ID/slug, preserves omitted provenance (milestone/item/thread).
    let (is_err, compacted) = call_tool(
        &client,
        &base,
        "bridge_memory_checkpoint",
        json!({
            "project": "alpha",
            "workstream": "arch-context-hooks",
            "title": "Context Hooks Milestone M3 Ready for E2E",
            "goal": "Ship workstream checkpointing and ~10K-token pinned budget enforcement.",
            "current_state": "MCP tools, schemas, RBAC, and unit tests are green.",
            "touched_files": ["crates/bridge-mcp/src/tools/memory_checkpoint.rs"],
            "next_steps": ["Run full workspace clippy and E2E gate"]
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "checkpoint compact failed: {compacted}");
    assert_eq!(compacted["status"], "compacted");
    assert_eq!(compacted["memory"]["id"], v1_id);
    assert_eq!(compacted["memory"]["slug"], "checkpoint-arch-context-hooks");
    assert_eq!(compacted["memory"]["meta"]["milestone_id"], "ms-m3");
    assert_eq!(compacted["memory"]["meta"]["item_id"], "item-42");
    let compacted_triggers: Vec<String> =
        serde_json::from_value(compacted["memory"]["triggers"].clone()).unwrap();
    assert!(
        compacted_triggers
            .iter()
            .any(|t| t == "crates/bridge-mcp/src/tools/memory_checkpoint.rs")
    );
    assert!(compacted_triggers.iter().any(|t| t == "milestone:ms-m3"));

    // 3. Supersede v1 -> v2: creates suffixed revision, auto-demotes v1 to Hidden, notifies hooks for both!
    hooks.mutated_calls.lock().unwrap().clear();
    let (is_err, v2) = call_tool(
        &client,
        &base,
        "bridge_memory_checkpoint",
        json!({
            "project": "alpha",
            "workstream": "arch-context-hooks",
            "mode": "supersede",
            "title": "Context Hooks M3 Revision 2",
            "goal": "Ship M3 checkpointing cleanly.",
            "current_state": "Revision 2 cut after architecture review.",
            "touched_files": ["crates/bridge-mcp/src/tools/memory_helpers.rs"]
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "checkpoint supersede v2 failed: {v2}");
    assert_eq!(v2["status"], "superseded");
    assert_eq!(v2["mode"], "supersede");
    assert_eq!(v2["superseded_id"], v1_id);
    let v2_id = v2["memory"]["id"].as_str().unwrap().to_string();
    assert_ne!(v2_id, v1_id);
    assert_eq!(v2["memory"]["slug"], "checkpoint-arch-context-hooks-2");
    assert_eq!(v2["memory"]["meta"]["checkpoint_mode"], "supersede");
    assert_eq!(v2["memory"]["meta"]["milestone_id"], "ms-m3");

    let v1_after = store.get_memory(&v1_id).await.unwrap().unwrap();
    assert_eq!(v1_after.recall, MemoryRecallMode::Hidden);

    let mutations = hooks.mutated_calls.lock().unwrap().clone();
    assert!(mutations.iter().any(|(_, id, del)| id == &v2_id && !del));
    assert!(mutations.iter().any(|(_, id, del)| id == &v1_id && !del));

    // 4. Supersede AGAIN (v2 -> v3): must supersede active v2 (not already-hidden v1), then compact v3 in place!
    let (is_err, v3) = call_tool(
        &client,
        &base,
        "bridge_memory_checkpoint",
        json!({
            "project": "alpha",
            "workstream": "arch-context-hooks",
            "mode": "supersede",
            "title": "Context Hooks M3 Revision 3",
            "body": "## Goal\nRevision 3.\n\n## Touched Files\n- crates/bridge-mcp/src/access.rs"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "checkpoint supersede v3 failed: {v3}");
    assert_eq!(v3["status"], "superseded");
    assert_eq!(v3["superseded_id"], v2_id);
    let v3_id = v3["memory"]["id"].as_str().unwrap().to_string();
    assert_eq!(v3["memory"]["slug"], "checkpoint-arch-context-hooks-3");
    assert_eq!(
        store.get_memory(&v2_id).await.unwrap().unwrap().recall,
        MemoryRecallMode::Hidden
    );
    let v3_triggers: Vec<String> =
        serde_json::from_value(v3["memory"]["triggers"].clone()).unwrap();
    assert!(
        v3_triggers
            .iter()
            .any(|t| t == "crates/bridge-mcp/src/access.rs"),
        "raw body Touched Files should feed triggers: {v3_triggers:?}"
    );

    let (is_err, v3_compacted) = call_tool(
        &client,
        &base,
        "bridge_memory_checkpoint",
        json!({
            "project": "alpha",
            "workstream": "arch-context-hooks",
            "mode": "compact",
            "title": "Context Hooks M3 Revision 3 Compacted",
            "current_state": "Compacted living v3 in place."
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "compact after supersede failed: {v3_compacted}");
    assert_eq!(v3_compacted["status"], "compacted");
    assert_eq!(v3_compacted["memory"]["id"], v3_id);
    assert_eq!(
        store.get_memory(&v1_id).await.unwrap().unwrap().recall,
        MemoryRecallMode::Hidden
    );

    // 5. Playbook structured sections + indexed recall_mode + secret scrubbing.
    let secret = "brg_0123456789abcdef0123456789abcdef0123456789abcdef";
    let (is_err, pb) = call_tool(
        &client,
        &base,
        "bridge_memory_checkpoint",
        json!({
            "project": "alpha",
            "workstream": "sqlite-wal-busy",
            "kind": "playbook",
            "recall_mode": "indexed",
            "title": format!("SQLite WAL Lock Recovery {secret}"),
            "symptom": format!("SQLITE_BUSY during burst writes with bearer {secret}"),
            "root_cause": "Long read transaction held snapshot lock across write checkpoint.",
            "diagnostic_steps": ["Check busy_timeout PRAGMA", "Inspect active WAL frames"],
            "fix_pattern": "Use BEGIN IMMEDIATE for mutating transactions and keep read scopes short.",
            "regression_tests": ["cargo test -p bridge-store memories_tests"],
            "touched_files": ["crates/bridge-store/src/memories.rs"],
            "extra_triggers": ["SQLITE_BUSY", format!("leak-{secret}")]
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "playbook create failed: {pb}");
    assert_eq!(pb["status"], "created");
    assert_eq!(pb["memory"]["slug"], "playbook-sqlite-wal-busy");
    assert_eq!(pb["memory"]["kind"], "playbook");
    assert_eq!(pb["memory"]["recall"], "indexed");
    assert!(
        !pb.to_string().contains(secret),
        "secret leaked in playbook"
    );

    let parsed_pb = parse_playbook_sections(pb["memory"]["body"].as_str().unwrap());
    assert!(parsed_pb.symptom.contains("SQLITE_BUSY"));
    assert!(parsed_pb.root_cause.contains("snapshot lock"));
    assert_eq!(parsed_pb.diagnostic_steps.len(), 2);
    assert!(parsed_pb.fix_pattern.contains("BEGIN IMMEDIATE"));
    assert_eq!(parsed_pb.regression_tests.len(), 1);

    let pb_triggers: Vec<String> =
        serde_json::from_value(pb["memory"]["triggers"].clone()).unwrap();
    assert!(pb_triggers.iter().any(|t| t == "SQLITE_BUSY"));
    assert!(pb_triggers.iter().any(|t| t == "playbook-sqlite-wal-busy"));
    assert!(
        pb_triggers
            .iter()
            .any(|t| t == "crates/bridge-store/src/memories.rs")
    );

    // 6. Validation errors: bad kind, bad mode, disallowed recall_mode ('pinned' / 'hidden'), empty body.
    for (label, args) in [
        (
            "invalid kind",
            json!({ "project": "alpha", "workstream": "w1", "title": "T", "kind": "decision", "body": "B" }),
        ),
        (
            "invalid mode",
            json!({ "project": "alpha", "workstream": "w1", "title": "T", "mode": "overwrite", "body": "B" }),
        ),
        (
            "disallowed pinned recall_mode",
            json!({ "project": "alpha", "workstream": "w1", "title": "T", "recall_mode": "pinned", "body": "B" }),
        ),
        (
            "disallowed hidden recall_mode",
            json!({ "project": "alpha", "workstream": "w1", "title": "T", "recall_mode": "hidden", "body": "B" }),
        ),
        (
            "missing body and structured sections",
            json!({ "project": "alpha", "workstream": "w1", "title": "T" }),
        ),
    ] {
        let (is_err, err) = call_tool(&client, &base, "bridge_memory_checkpoint", args)
            .await
            .unwrap();
        assert!(is_err, "{label} must fail: {err}");
        assert_eq!(err["code"], "invalid_input", "{label}: {err}");
    }
}

#[tokio::test]
async fn checkpoint_rbac_viewer_contributor_cross_author_read_review_and_untrusted_trigger() {
    let store = sqlite_store_with_projects(&["alpha", "beta"]).await;
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));

    let alpha_ms = store
        .create_milestone(CreateMilestone {
            project_slug: "alpha".to_string(),
            title: "Alpha M3".to_string(),
            description: String::new(),
            status: None,
            target_date: None,
            sort_order: None,
            auto_drive: false,
            created_by: "hub-owner".to_string(),
        })
        .await
        .unwrap();
    let beta_ms = store
        .create_milestone(CreateMilestone {
            project_slug: "beta".to_string(),
            title: "Beta M1".to_string(),
            description: String::new(),
            status: None,
            target_date: None,
            sort_order: None,
            auto_drive: false,
            created_by: "hub-owner".to_string(),
        })
        .await
        .unwrap();

    // Seed an owner-authored living checkpoint on alpha.
    let owner_cp = store
        .create_memory(CreateProjectMemory {
            project_slug: "alpha".to_string(),
            slug: Some("checkpoint-owner-arc".to_string()),
            title: "Owner Architecture Arc".to_string(),
            body: "## Goal\nOwner workstream.".to_string(),
            recall: MemoryRecallMode::Ambient,
            kind: "checkpoint".to_string(),
            author_id: "hub-owner".to_string(),
            meta: BTreeMap::from([("workstream".to_string(), json!("owner-arc"))]),
            ..Default::default()
        })
        .await
        .unwrap();

    let client = reqwest::Client::new();

    // 1. Invited Viewer is refused.
    let viewer_caller = make_caller("viewer-sam", AgentRole::Agent).with_member(MemberScope {
        member_id: "mem-viewer".to_string(),
        display_name: "Sam Viewer".to_string(),
        roles: BTreeMap::from([("alpha".to_string(), MemberRole::Viewer)]),
    });
    let (v_addr, _vh) = spawn_mcp_server(Arc::clone(&state), Some(viewer_caller))
        .await
        .unwrap();
    let (is_err, v_res) = call_tool(
        &client,
        &format!("http://{v_addr}"),
        "bridge_memory_checkpoint",
        json!({ "project": "alpha", "workstream": "viewer-ws", "title": "Nope", "body": "Denied" }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(v_res["code"], "forbidden");

    // 2. Invited Contributor: cannot compact/supersede owner's checkpoint or link beta milestone,
    //    CAN create & compact/supersede own checkpoint with alpha milestone.
    let contrib_caller = make_caller("contrib-alex", AgentRole::Agent).with_member(MemberScope {
        member_id: "mem-contrib".to_string(),
        display_name: "Alex Contributor".to_string(),
        roles: BTreeMap::from([("alpha".to_string(), MemberRole::Contributor)]),
    });
    let (c_addr, _ch) = spawn_mcp_server(Arc::clone(&state), Some(contrib_caller))
        .await
        .unwrap();
    let c_base = format!("http://{c_addr}");

    for mode in ["compact", "supersede"] {
        let (is_err, deny_cross) = call_tool(
            &client,
            &c_base,
            "bridge_memory_checkpoint",
            json!({
                "project": "alpha",
                "workstream": "owner-arc",
                "mode": mode,
                "title": "Hijacked Owner Checkpoint",
                "body": "Attempted cross-author overwrite"
            }),
        )
        .await
        .unwrap();
        assert!(
            is_err,
            "contributor must not {mode} owner's checkpoint: {deny_cross}"
        );
        assert_eq!(deny_cross["code"], "forbidden");
    }
    assert_eq!(
        store
            .get_memory(&owner_cp.id)
            .await
            .unwrap()
            .unwrap()
            .recall,
        MemoryRecallMode::Ambient
    );

    // Cross-project milestone reference blocked by member scope.
    let (is_err, deny_ms) = call_tool(
        &client,
        &c_base,
        "bridge_memory_checkpoint",
        json!({
            "project": "alpha",
            "workstream": "contrib-own",
            "title": "Cross-Project Milestone Probe",
            "milestone_id": beta_ms.id,
            "body": "Should be denied"
        }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(deny_ms["code"], "forbidden");

    // Own checkpoint with same-project milestone succeeds for both compact and supersede.
    let (is_err, own_cp) = call_tool(
        &client,
        &c_base,
        "bridge_memory_checkpoint",
        json!({
            "project": "alpha",
            "workstream": "contrib-own",
            "title": "Contributor Feature Workstream",
            "milestone_id": alpha_ms.id,
            "goal": "Implement contributor feature cleanly."
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "contributor own checkpoint failed: {own_cp}");
    assert_eq!(own_cp["status"], "created");
    let own_cp_id = own_cp["memory"]["id"].as_str().unwrap().to_string();

    let (is_err, own_sup) = call_tool(
        &client,
        &c_base,
        "bridge_memory_checkpoint",
        json!({
            "project": "alpha",
            "workstream": "contrib-own",
            "mode": "supersede",
            "title": "Contributor Feature Revision 2",
            "current_state": "Superseded own checkpoint cleanly."
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "contributor own supersede failed: {own_sup}");
    assert_eq!(own_sup["status"], "superseded");
    assert_eq!(
        store.get_memory(&own_cp_id).await.unwrap().unwrap().recall,
        MemoryRecallMode::Hidden
    );

    // 3. Dispatched sessions: ReadReviewReply refused, Discord WorktreeEdit refused,
    //    Web Admin WorktreeEdit succeeds & infers project from run_id!
    let web_run_id = seed_run(
        &store,
        "alpha",
        "neon-mac",
        "channel:general",
        MessageSource::Web,
        "hub-owner",
        Some(AgentRole::Admin),
    )
    .await;
    let discord_run_id = seed_run(
        &store,
        "alpha",
        "neon-mac",
        "channel:alerts",
        MessageSource::Discord,
        "discord-user",
        None,
    )
    .await;
    let (d_addr, _dh) = spawn_mcp_server(
        Arc::clone(&state),
        Some(make_caller("neon-mac", AgentRole::Agent)),
    )
    .await
    .unwrap();
    let d_base = format!("http://{d_addr}");

    let rrr_client = dispatched_client("read_review_reply", Some(&web_run_id));
    let (is_err, deny_rrr) = call_tool(
        &rrr_client,
        &d_base,
        "bridge_memory_checkpoint",
        json!({ "project": "alpha", "workstream": "rrr", "title": "Denied", "body": "ReadReviewReply" }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(deny_rrr["code"], "forbidden");

    let discord_client = dispatched_client("worktree_edit", Some(&discord_run_id));
    let (is_err, deny_discord) = call_tool(
        &discord_client,
        &d_base,
        "bridge_memory_checkpoint",
        json!({ "project": "alpha", "workstream": "disc", "title": "Denied", "body": "Untrusted trigger" }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(deny_discord["code"], "forbidden");

    let web_client = dispatched_client("worktree_edit", Some(&web_run_id));
    let (is_err, ok_dispatched) = call_tool(
        &web_client,
        &d_base,
        "bridge_memory_checkpoint",
        json!({
            "workstream": "dispatched-m3",
            "title": "Dispatched WorktreeEdit Checkpoint",
            "goal": "Verify inferred project slug on trusted WorktreeEdit run."
        }),
    )
    .await
    .unwrap();
    assert!(
        !is_err,
        "trusted WorktreeEdit checkpoint failed: {ok_dispatched}"
    );
    assert_eq!(ok_dispatched["memory"]["project_slug"], "alpha");
    assert_eq!(ok_dispatched["memory"]["slug"], "checkpoint-dispatched-m3");
}

#[tokio::test]
async fn strict_pinned_budget_enforcement_remember_update_merge_and_card_dedup() {
    let store = sqlite_store_with_projects(&["alpha"]).await;
    let hooks = Arc::new(MemoryTestHooks::default());
    let state = Arc::new(McpState::with_hooks(
        Arc::clone(&store) as Arc<dyn BridgeStore>,
        Arc::clone(&hooks) as Arc<dyn BridgeHooks>,
    ));

    // Verify default ~10K-token pinned budget settings first.
    let defaults = store.get_memory_settings("alpha").await.unwrap();
    assert_eq!(defaults.pinned_char_budget, DEFAULT_PINNED_CHAR_BUDGET);
    assert_eq!(defaults.pinned_token_budget(), DEFAULT_PINNED_TOKEN_BUDGET);

    // Lower pinned_char_budget to 500 chars (~125 tokens) for deterministic overflow testing.
    store
        .upsert_memory_settings(
            "alpha",
            UpdateProjectMemorySettings {
                pinned_char_budget: Some(500),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let (addr, _handle) = spawn_mcp_server(
        Arc::clone(&state),
        Some(make_caller("hub-owner", AgentRole::Admin)),
    )
    .await
    .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // 1. First pinned memory (~260 chars) fits under 500 chars.
    let (is_err, p1) = call_tool(
        &client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Pinned Rule One",
            "body": "A".repeat(220),
            "recall_mode": "pinned",
            "priority": 40
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "first pinned memory should fit: {p1}");
    assert_eq!(p1["status"], "created");
    assert_eq!(p1["memory"]["recall"], "pinned");
    let p1_id = p1["memory"]["id"].as_str().unwrap().to_string();

    // 2. Second pinned memory (~330 chars) overflows 500-char budget via bridge_memory_remember:
    //    staged as Hidden + NeedsReview + pinned_budget_blocked=true + ONE Decision Card!
    hooks.mutated_calls.lock().unwrap().clear();
    let (is_err, p2_staged) = call_tool(
        &client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Pinned Rule Two Overflow",
            "body": "B".repeat(290),
            "recall_mode": "pinned",
            "priority": 90
        }),
    )
    .await
    .unwrap();
    assert!(
        !is_err,
        "overflow remember should stage cleanly: {p2_staged}"
    );
    assert_eq!(p2_staged["status"], "staged_for_budget_decision");
    let p2_id = p2_staged["memory"]["id"].as_str().unwrap().to_string();
    let p2_approval_id = p2_staged["approval_id"].as_str().unwrap().to_string();
    assert_eq!(p2_staged["memory"]["recall"], "hidden");
    assert_eq!(p2_staged["memory"]["confidence"], "needs_review");
    assert_eq!(
        p2_staged["memory"]["meta"]["requested_recall_mode"],
        "pinned"
    );
    assert_eq!(p2_staged["memory"]["meta"]["pinned_budget_blocked"], true);
    assert_eq!(
        p2_staged["memory"]["meta"]["pinned_budget_approval_id"],
        p2_approval_id
    );
    assert_eq!(p2_staged["budget"]["exceeds_budget"], true);
    assert_eq!(p2_staged["budget"]["budget_chars"], 500);
    assert_eq!(
        p2_staged["budget"]["recommended_eviction_ids"],
        json!([p1_id])
    );
    assert!(
        p2_staged["note"]
            .as_str()
            .unwrap()
            .contains("Pinned memory budget (~10K tokens) exceeded")
    );
    assert!(
        hooks
            .mutated_calls
            .lock()
            .unwrap()
            .iter()
            .any(|(_, id, del)| id == &p2_id && !del)
    );

    let pending_cards = store
        .list_approvals_with_kind(
            ApprovalFilter {
                project_slug: Some("alpha".to_string()),
                state: Some(ApprovalState::Pending),
                ..Default::default()
            },
            Some(ApprovalKind::Decision),
        )
        .await
        .unwrap();
    assert_eq!(pending_cards.len(), 1);
    assert_eq!(pending_cards[0].id, p2_approval_id);
    assert_eq!(
        pending_cards[0].action_kind,
        PINNED_BUDGET_DECISION_ACTION_KIND
    );
    assert_eq!(
        pending_cards[0].target,
        build_pinned_budget_decision_target("alpha", &p2_id)
    );

    // 3. Retrying promotion of P2 via bridge_memory_update while card is pending MUST deduplicate
    //    (reusing the exact same approval_id without creating a second Decision Card)!
    let (is_err, p2_retry) = call_tool(
        &client,
        &base,
        "bridge_memory_update",
        json!({
            "project": "alpha",
            "id": p2_id,
            "recall_mode": "pinned"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "retry promote should stage cleanly: {p2_retry}");
    assert_eq!(p2_retry["status"], "staged_for_budget_decision");
    assert_eq!(p2_retry["approval_id"], p2_approval_id);
    assert_eq!(
        p2_retry["memory"]["meta"]["pinned_budget_approval_id"],
        p2_approval_id
    );
    let pending_after_retry = store
        .list_approvals_with_kind(
            ApprovalFilter {
                project_slug: Some("alpha".to_string()),
                state: Some(ApprovalState::Pending),
                ..Default::default()
            },
            Some(ApprovalKind::Decision),
        )
        .await
        .unwrap();
    assert_eq!(
        pending_after_retry.len(),
        1,
        "decision card must be deduplicated"
    );

    // 4. Promoting an existing Ambient memory via bridge_memory_update overflows -> stages & creates card!
    let (is_err, amb) = call_tool(
        &client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Ambient Candidate To Pin",
            "body": "C".repeat(280),
            "recall_mode": "ambient"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    let amb_id = amb["memory"]["id"].as_str().unwrap().to_string();

    let (is_err, amb_promo) = call_tool(
        &client,
        &base,
        "bridge_memory_update",
        json!({
            "project": "alpha",
            "id": amb_id,
            "recall_mode": "pinned"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "ambient promote overflow failed: {amb_promo}");
    assert_eq!(amb_promo["status"], "staged_for_budget_decision");
    let amb_approval_id = amb_promo["approval_id"].as_str().unwrap().to_string();
    assert_ne!(amb_approval_id, p2_approval_id);
    assert_eq!(amb_promo["memory"]["recall"], "hidden");
    assert_eq!(amb_promo["memory"]["confidence"], "needs_review");
    assert_eq!(amb_promo["memory"]["meta"]["pinned_budget_blocked"], true);
    assert_eq!(
        amb_promo["memory"]["meta"]["pinned_budget_approval_id"],
        amb_approval_id
    );

    // 5. Expanding an ALREADY pinned memory via merge=true so it overflows budget also stages!
    let (is_err, p1_merge_overflow) = call_tool(
        &client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Pinned Rule One Expanded",
            "body": "D".repeat(520),
            "merge": true,
            "target_id": p1_id
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "merge overflow failed: {p1_merge_overflow}");
    assert_eq!(p1_merge_overflow["status"], "staged_for_budget_decision");
    assert_eq!(p1_merge_overflow["merged_into"], p1_id);
    assert_eq!(p1_merge_overflow["memory"]["recall"], "hidden");
    assert_eq!(p1_merge_overflow["memory"]["confidence"], "needs_review");

    // 6. Now that P1 is Hidden, P2 fits under the 500-char budget -> promoting P2 succeeds and
    //    clears staged budget metadata!
    let (is_err, p2_promoted) = call_tool(
        &client,
        &base,
        "bridge_memory_update",
        json!({
            "project": "alpha",
            "id": p2_id,
            "recall_mode": "pinned"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "p2 promote after room freed failed: {p2_promoted}");
    assert_eq!(p2_promoted["status"], "updated");
    assert_eq!(p2_promoted["memory"]["recall"], "pinned");
    assert_eq!(p2_promoted["memory"]["confidence"], "confirmed");
    assert!(
        p2_promoted["memory"]["meta"]
            .get("requested_recall_mode")
            .is_none()
    );
    assert!(
        p2_promoted["memory"]["meta"]
            .get("pinned_budget_blocked")
            .is_none()
    );
    assert!(
        p2_promoted["memory"]["meta"]
            .get("pinned_budget_approval_id")
            .is_none()
    );
    assert_eq!(
        store
            .get_approval(&p2_approval_id)
            .await
            .unwrap()
            .unwrap()
            .state,
        ApprovalState::Cancelled,
        "promoting a budget-blocked memory via bridge_memory_update must auto-cancel its pending Decision Card"
    );

    // 7. Autonomous agent with require_pin_approval=true stages for pin approval FIRST (not budget card);
    //    when require_pin_approval=false, autonomous direct pin hits budget enforcement!
    let (ag_addr, _agh) = spawn_mcp_server(
        Arc::clone(&state),
        Some(make_caller("dev-agent", AgentRole::Agent)),
    )
    .await
    .unwrap();
    let ag_base = format!("http://{ag_addr}");

    let (is_err, ag_pin_stage) = call_tool(
        &client,
        &ag_base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Agent Proposed Large Pin",
            "body": "E".repeat(300),
            "recall_mode": "pinned"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(ag_pin_stage["status"], "staged_for_pin_approval");
    assert!(ag_pin_stage.get("approval_id").is_none());

    store
        .upsert_memory_settings(
            "alpha",
            UpdateProjectMemorySettings {
                require_pin_approval: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let (is_err, ag_budget_stage) = call_tool(
        &client,
        &ag_base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Agent Direct Pin Budget Overflow",
            "body": "F".repeat(300),
            "recall_mode": "pinned"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(ag_budget_stage["status"], "staged_for_budget_decision");
    assert!(ag_budget_stage["approval_id"].as_str().is_some());

    // 8. Effective repo pinned memories returned by hooks count toward budget (and are non-evictable).
    *hooks.effective_memories.lock().unwrap() = Some(vec![ProjectMemory {
        id: "repo:alpha:fixed-rules".to_string(),
        project_slug: "alpha".to_string(),
        slug: "fixed-rules".to_string(),
        title: "Repo Fixed Pinned Rules".to_string(),
        body: "R".repeat(420),
        recall: MemoryRecallMode::Pinned,
        kind: "architecture".to_string(),
        concepts: vec![],
        triggers: vec![],
        scope: MemoryScope::default(),
        priority: 100,
        source: MemorySource::Repo,
        repo_path: Some(".bridge/memories/fixed-rules.md".to_string()),
        author_id: "repo".to_string(),
        confidence: MemoryConfidence::Confirmed,
        links: vec![],
        meta: BTreeMap::new(),
        content_hash: "repo-hash".to_string(),
        recall_count: 0,
        last_recalled_at: None,
        embedded: true,
        created_at: "2026-12-30T00:00:00Z".to_string(),
        updated_at: "2026-12-30T00:00:00Z".to_string(),
    }]);

    let (is_err, repo_budget_stage) = call_tool(
        &client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Overflows Against Repo Pinned",
            "body": "G".repeat(120),
            "recall_mode": "pinned"
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(repo_budget_stage["status"], "staged_for_budget_decision");
    assert_eq!(
        repo_budget_stage["budget"]["existing_pinned"][0]["is_repo"],
        true
    );
    assert_eq!(
        repo_budget_stage["budget"]["recommended_eviction_ids"],
        json!([])
    );
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn audit_regressions_mcp_forged_approval_repo_override_shrinking_edits_autocancel_and_compact_fallback()
 {
    let store = sqlite_store_with_projects(&["alpha"]).await;
    let hooks = Arc::new(MemoryTestHooks::default());
    let state = Arc::new(McpState::with_hooks(
        Arc::clone(&store) as Arc<dyn BridgeStore>,
        Arc::clone(&hooks) as Arc<dyn BridgeHooks>,
    ));

    let (addr, _handle) = spawn_mcp_server(
        Arc::clone(&state),
        Some(make_caller("hub-owner", AgentRole::Admin)),
    )
    .await
    .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // 1. Finding #2: Forged `bridge_approval_request` with action_kind="memory_pinned_budget" -> Forbidden!
    for kind in ["decision", "approval"] {
        let (is_err, forged) = call_tool(
            &client,
            &base,
            "bridge_approval_request",
            json!({
                "project": "alpha",
                "kind": kind,
                "action_kind": "memory_pinned_budget",
                "title": "Forged budget card",
                "target": "memory:alpha:any-id",
            }),
        )
        .await
        .unwrap();
        assert!(is_err, "forged {kind} card must be rejected: {forged}");
        assert_eq!(forged["code"], "forbidden");
    }

    // 2. Finding #4: Shrinking edits on over-budget active Pinned memories MUST succeed across
    //    `bridge_memory_update`, `bridge_memory_remember(merge=true)`, and
    //    `bridge_memory_checkpoint(mode="compact")`, while growing still stages!
    let p1 = store
        .create_memory(CreateProjectMemory {
            project_slug: "alpha".to_string(),
            slug: Some("overbudget-pin-1".to_string()),
            title: "Overbudget Pin One".to_string(),
            body: "A".repeat(320),
            recall: MemoryRecallMode::Pinned,
            kind: "workflow".to_string(),
            author_id: "hub-owner".to_string(),
            confidence: MemoryConfidence::Confirmed,
            ..Default::default()
        })
        .await
        .unwrap();
    let p2 = store
        .create_memory(CreateProjectMemory {
            project_slug: "alpha".to_string(),
            slug: Some("overbudget-pin-2".to_string()),
            title: "Overbudget Pin Two".to_string(),
            body: "B".repeat(320),
            recall: MemoryRecallMode::Pinned,
            kind: "workflow".to_string(),
            author_id: "hub-owner".to_string(),
            confidence: MemoryConfidence::Confirmed,
            ..Default::default()
        })
        .await
        .unwrap();
    let p_cp = store
        .create_memory(CreateProjectMemory {
            project_slug: "alpha".to_string(),
            slug: Some("checkpoint-pinned-ws".to_string()),
            title: "Pinned Checkpoint".to_string(),
            body: format!("## Current State\n{}", "C".repeat(260)),
            recall: MemoryRecallMode::Pinned,
            kind: "checkpoint".to_string(),
            author_id: "hub-owner".to_string(),
            confidence: MemoryConfidence::Confirmed,
            meta: BTreeMap::from([("workstream".to_string(), json!("pinned-ws"))]),
            ..Default::default()
        })
        .await
        .unwrap();

    // Lower budget to 500 chars so total (~1050 chars) is heavily over budget!
    store
        .upsert_memory_settings(
            "alpha",
            UpdateProjectMemorySettings {
                pinned_char_budget: Some(500),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // Shrinking update on p1 succeeds directly while project is still > 500 chars!
    let (is_err, shrink_upd) = call_tool(
        &client,
        &base,
        "bridge_memory_update",
        json!({
            "project": "alpha",
            "id": p1.id,
            "body": "A".repeat(200),
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "shrinking update failed: {shrink_upd}");
    assert_eq!(shrink_upd["status"], "updated");
    assert_eq!(shrink_upd["memory"]["recall"], "pinned");

    // Shrinking merge on p2 succeeds directly while project is still > 500 chars!
    let (is_err, shrink_merge) = call_tool(
        &client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Overbudget Pin Two",
            "body": "B".repeat(180),
            "merge": true,
            "target_id": p2.id,
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "shrinking merge failed: {shrink_merge}");
    assert_eq!(shrink_merge["status"], "merged");
    assert_eq!(shrink_merge["memory"]["recall"], "pinned");

    // Shrinking checkpoint compact on active Pinned checkpoint succeeds directly!
    let (is_err, shrink_cp) = call_tool(
        &client,
        &base,
        "bridge_memory_checkpoint",
        json!({
            "project": "alpha",
            "workstream": "pinned-ws",
            "mode": "compact",
            "title": "Pinned Checkpoint",
            "current_state": "Condensed active state.",
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "shrinking checkpoint compact failed: {shrink_cp}");
    assert_eq!(shrink_cp["status"], "compacted");
    assert_eq!(shrink_cp["memory"]["id"], p_cp.id);
    assert_eq!(shrink_cp["memory"]["recall"], "pinned");

    // 3. Finding #1 (MCP): Overriding an ambient repo memory to Pinned past budget -> Conflict!
    let repo_ambient = ProjectMemory {
        id: "repo:alpha:ambient-repo-rule".to_string(),
        project_slug: "alpha".to_string(),
        slug: "ambient-repo-rule".to_string(),
        title: "Ambient Repo Rule".to_string(),
        body: "R".repeat(320),
        recall: MemoryRecallMode::Ambient,
        kind: "architecture".to_string(),
        concepts: vec![],
        triggers: vec![],
        scope: MemoryScope::default(),
        priority: 70,
        source: MemorySource::Repo,
        repo_path: Some(".bridge/memory/ambient-repo-rule.md".to_string()),
        author_id: "repo".to_string(),
        confidence: MemoryConfidence::Confirmed,
        links: vec![],
        meta: BTreeMap::new(),
        content_hash: "repo-ambient-hash".to_string(),
        recall_count: 0,
        last_recalled_at: None,
        embedded: true,
        created_at: "2026-12-30T00:00:00Z".to_string(),
        updated_at: "2026-12-30T00:00:00Z".to_string(),
    };
    *hooks.effective_memories.lock().unwrap() = Some(vec![
        repo_ambient,
        store.get_memory(&p1.id).await.unwrap().unwrap(),
        store.get_memory(&p2.id).await.unwrap().unwrap(),
    ]);
    let (is_err, repo_conflict) = call_tool(
        &client,
        &base,
        "bridge_memory_update",
        json!({
            "project": "alpha",
            "id": "repo:alpha:ambient-repo-rule",
            "recall_mode": "pinned",
        }),
    )
    .await
    .unwrap();
    assert!(is_err, "repo pinned override overflow must fail");
    assert_eq!(repo_conflict["code"], "conflict");
    assert_eq!(
        store
            .list_repo_memory_overrides("alpha")
            .await
            .unwrap()
            .len(),
        0
    );
    *hooks.effective_memories.lock().unwrap() = None;

    // 4. Finding #2 (MCP auto-cancel): merge, soft-forget, and hard-forget cancel pending cards!
    let (is_err, staged_merge) = call_tool(
        &client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Staged For Merge Cancel",
            "body": "M".repeat(260),
            "recall_mode": "pinned",
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(staged_merge["status"], "staged_for_budget_decision");
    let sm_id = staged_merge["memory"]["id"].as_str().unwrap().to_string();
    let sm_apr = staged_merge["approval_id"].as_str().unwrap().to_string();

    let (is_err, merged_amb) = call_tool(
        &client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "title": "Staged For Merge Cancel",
            "body": "Now saved as ambient.",
            "recall_mode": "ambient",
            "merge": true,
            "target_id": sm_id,
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "merge to ambient failed: {merged_amb}");
    assert_eq!(
        store.get_approval(&sm_apr).await.unwrap().unwrap().state,
        ApprovalState::Cancelled
    );

    // Soft-forget & hard-forget auto-cancel!
    for (title, hard_delete) in [
        ("Staged For Soft Forget", false),
        ("Staged For Hard Forget", true),
    ] {
        let (is_err, st) = call_tool(
            &client,
            &base,
            "bridge_memory_remember",
            json!({
                "project": "alpha",
                "title": title,
                "body": "F".repeat(260),
                "recall_mode": "pinned",
            }),
        )
        .await
        .unwrap();
        assert!(!is_err);
        let mem_id = st["memory"]["id"].as_str().unwrap().to_string();
        let apr_id = st["approval_id"].as_str().unwrap().to_string();

        let (is_err, forgot) = call_tool(
            &client,
            &base,
            "bridge_memory_forget",
            json!({
                "project": "alpha",
                "id": mem_id,
                "hard_delete": hard_delete,
            }),
        )
        .await
        .unwrap();
        assert!(!is_err, "forget failed: {forgot}");
        assert_eq!(
            store.get_approval(&apr_id).await.unwrap().unwrap().state,
            ApprovalState::Cancelled,
            "bridge_memory_forget(hard_delete={hard_delete}) must auto-cancel pending budget card"
        );
    }

    // 5. Finding #5: `bridge_memory_checkpoint(mode="compact")` slug fallback MUST NOT revive
    //    a Hidden + NeedsReview staged memory or mutate a mismatched-kind memory!
    let (is_err, staged_cp) = call_tool(
        &client,
        &base,
        "bridge_memory_remember",
        json!({
            "project": "alpha",
            "slug": "checkpoint-staged-ws",
            "title": "Staged Budget Checkpoint",
            "body": "S".repeat(260),
            "kind": "checkpoint",
            "recall_mode": "pinned",
            "meta": { "workstream": "staged-ws" },
        }),
    )
    .await
    .unwrap();
    assert!(!is_err);
    assert_eq!(staged_cp["status"], "staged_for_budget_decision");
    let staged_cp_id = staged_cp["memory"]["id"].as_str().unwrap().to_string();
    let staged_cp_apr = staged_cp["approval_id"].as_str().unwrap().to_string();

    let (is_err, fresh_cp) = call_tool(
        &client,
        &base,
        "bridge_memory_checkpoint",
        json!({
            "project": "alpha",
            "workstream": "staged-ws",
            "mode": "compact",
            "title": "Fresh Active Checkpoint",
            "current_state": "Clean active snapshot without reviving staged memory.",
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "compact with staged slug failed: {fresh_cp}");
    assert_eq!(fresh_cp["status"], "created");
    assert_ne!(fresh_cp["memory"]["id"], staged_cp_id);
    assert_eq!(fresh_cp["memory"]["slug"], "checkpoint-staged-ws-2");
    assert!(
        fresh_cp["memory"]["meta"]
            .get("pinned_budget_blocked")
            .is_none()
    );
    assert!(
        fresh_cp["memory"]["meta"]
            .get("pinned_budget_approval_id")
            .is_none()
    );
    let staged_after = store.get_memory(&staged_cp_id).await.unwrap().unwrap();
    assert_eq!(staged_after.recall, MemoryRecallMode::Hidden);
    assert_eq!(staged_after.confidence, MemoryConfidence::NeedsReview);
    assert_eq!(
        store
            .get_approval(&staged_cp_apr)
            .await
            .unwrap()
            .unwrap()
            .state,
        ApprovalState::Pending
    );

    // Mismatched kind at `checkpoint-mismatch-ws`: must NOT mutate the Hidden decision!
    let hidden_decision = store
        .create_memory(CreateProjectMemory {
            project_slug: "alpha".to_string(),
            slug: Some("checkpoint-mismatch-ws".to_string()),
            title: "Hidden Decision With Checkpoint Prefix".to_string(),
            body: "Not a checkpoint.".to_string(),
            recall: MemoryRecallMode::Hidden,
            kind: "decision".to_string(),
            author_id: "hub-owner".to_string(),
            confidence: MemoryConfidence::Confirmed,
            ..Default::default()
        })
        .await
        .unwrap();

    let (is_err, fresh_mismatch) = call_tool(
        &client,
        &base,
        "bridge_memory_checkpoint",
        json!({
            "project": "alpha",
            "workstream": "mismatch-ws",
            "mode": "compact",
            "title": "Real Checkpoint",
            "current_state": "Does not clobber hidden decision.",
        }),
    )
    .await
    .unwrap();
    assert!(
        !is_err,
        "compact with mismatched kind failed: {fresh_mismatch}"
    );
    assert_eq!(fresh_mismatch["status"], "created");
    assert_ne!(fresh_mismatch["memory"]["id"], hidden_decision.id);
    assert_eq!(fresh_mismatch["memory"]["slug"], "checkpoint-mismatch-ws-2");
    let dec_after = store
        .get_memory(&hidden_decision.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(dec_after.kind, "decision");
    assert_eq!(dec_after.recall, MemoryRecallMode::Hidden);
}

#[tokio::test]
async fn skill_promote_from_playbook_scaffold_round_trip_and_evidence_link() {
    let store = sqlite_store_with_projects(&["alpha"]).await;
    let hooks = Arc::new(MemoryTestHooks::default());
    let state = Arc::new(McpState::with_hooks(
        Arc::clone(&store) as Arc<dyn BridgeStore>,
        Arc::clone(&hooks) as Arc<dyn BridgeHooks>,
    ));
    let (addr, _handle) =
        spawn_mcp_server(state, Some(make_caller("builder-bot", AgentRole::Agent)))
            .await
            .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    // Seed a structured playbook via bridge_memory_checkpoint.
    let (is_err, created) = call_tool(
        &client,
        &base,
        "bridge_memory_checkpoint",
        json!({
            "project": "alpha",
            "workstream": "sqlite-wal-lock",
            "kind": "playbook",
            "title": "SQLite WAL Busy Lock Recovery",
            "symptom": "Integration tests fail intermittently with SQLITE_BUSY during parallel migrations.",
            "root_cause": "Connections lacked busy_timeout pragma before opening a write transaction.",
            "diagnostic_steps": [
                "Inspect PRAGMA busy_timeout on failing connection pool",
                "Check concurrent writer count in crates/store/src/pool.rs"
            ],
            "fix_pattern": "Set PRAGMA busy_timeout = 5000 on every connection initialization.",
            "regression_tests": ["cargo test -p store wal_busy_retry"],
            "touched_files": ["crates/store/src/pool.rs"],
            "concepts": ["sqlite", "locking"],
            "extra_triggers": ["SQLITE_BUSY", "busy_timeout"]
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "playbook seed failed: {created}");
    let mem_id = created["memory"]["id"].as_str().unwrap().to_string();
    let mem_slug = created["memory"]["slug"].as_str().unwrap().to_string();
    hooks.mutated_calls.lock().unwrap().clear();

    // Promote in scaffold mode (default create_admin_skill = false) with extra_must_not_fire.
    let (is_err, promoted) = call_tool(
        &client,
        &base,
        "bridge_skill_promote_from_playbook",
        json!({
            "project": "alpha",
            "memory_id": mem_id,
            "modes": ["build", "review"],
            "extra_must_not_fire": ["Adjust button hover color in sidebar CSS"]
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "scaffold promote failed: {promoted}");
    assert_eq!(promoted["mode"], "scaffold");
    assert!(promoted["skill"].is_null());

    let suggested_path = promoted["suggested_repo_path"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(suggested_path, ".bridge/skills/sqlite-wal-lock/SKILL.md");

    let markdown = promoted["markdown"].as_str().unwrap();
    assert!(markdown.contains("schema: bridge-skill/v2"));
    let parsed = parse_skill_markdown(markdown, Some(&suggested_path))
        .expect("scaffolded markdown must round-trip through parse_skill_markdown");
    assert_eq!(parsed.name, "sqlite-wal-lock");
    assert_eq!(parsed.modes, vec![SkillMode::Build, SkillMode::Review]);
    assert_eq!(parsed.activation.mode, SkillActivationMode::Triggered);
    assert!(
        parsed
            .triggers
            .error_patterns
            .iter()
            .any(|e| e == "SQLITE_BUSY"),
        "expected SQLITE_BUSY error pattern: {:?}",
        parsed.triggers.error_patterns
    );
    assert!(
        parsed.evals.should_fire.len() >= 2,
        "expected >= 2 positive evals"
    );
    assert!(
        parsed
            .evals
            .must_not_fire
            .iter()
            .any(|c| c.query.contains("button hover color")),
        "expected extra_must_not_fire case in parsed evals"
    );
    let expected_eval_count = parsed.evals.should_fire.len() + parsed.evals.must_not_fire.len();
    assert_eq!(
        promoted["eval_count"].as_u64().unwrap(),
        expected_eval_count as u64
    );

    // Source memory was annotated with promoted_skill_path and deduplicated rel="evidence" link.
    assert_eq!(
        promoted["memory"]["meta"]["promoted_skill_path"],
        suggested_path
    );
    assert!(
        promoted["memory"]["meta"]
            .get("promoted_skill_id")
            .is_none()
    );
    let links = promoted["memory"]["links"].as_array().unwrap();
    assert_eq!(
        links
            .iter()
            .filter(|l| l["rel"] == "evidence" && l["target"] == suggested_path)
            .count(),
        1
    );
    let mutations = hooks.mutated_calls.lock().unwrap().clone();
    assert_eq!(
        mutations,
        vec![("alpha".to_string(), mem_id.clone(), false)]
    );

    // Re-promoting by slug does not duplicate the rel="evidence" link and creates no admin skill.
    let (is_err, promoted_again) = call_tool(
        &client,
        &base,
        "bridge_skill_promote_from_playbook",
        json!({
            "project": "alpha",
            "slug": mem_slug
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "second promote by slug failed: {promoted_again}");
    let links_after = promoted_again["memory"]["links"].as_array().unwrap();
    assert_eq!(
        links_after
            .iter()
            .filter(|l| l["rel"] == "evidence" && l["target"] == suggested_path)
            .count(),
        1
    );
    assert_eq!(
        store
            .list_project_skills(Some("alpha"))
            .await
            .unwrap()
            .len(),
        0
    );
}

#[tokio::test]
async fn skill_promote_admin_create_and_duplicate_conflict_handling() {
    let store = sqlite_store_with_projects(&["alpha"]).await;
    let hooks = Arc::new(MemoryTestHooks::default());
    let state = Arc::new(McpState::with_hooks(
        Arc::clone(&store) as Arc<dyn BridgeStore>,
        Arc::clone(&hooks) as Arc<dyn BridgeHooks>,
    ));
    let (addr, _handle) = spawn_mcp_server(state, Some(make_caller("hub-owner", AgentRole::Admin)))
        .await
        .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://{addr}");

    let (is_err, created) = call_tool(
        &client,
        &base,
        "bridge_memory_checkpoint",
        json!({
            "project": "alpha",
            "workstream": "tls-cert-chain",
            "kind": "playbook",
            "title": "TLS Intermediate Certificate Chain Fix",
            "symptom": "Webhook handshake fails with ERR_CERT_AUTHORITY_INVALID.",
            "root_cause": "Reverse proxy served leaf cert without intermediate CA bundle.",
            "fix_pattern": "Mount fullchain.pem instead of cert.pem in proxy config.",
            "touched_files": ["deploy/proxy.conf"],
            "extra_triggers": ["ERR_CERT_AUTHORITY_INVALID", "fullchain"]
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "seed playbook failed: {created}");
    let mem_id = created["memory"]["id"].as_str().unwrap().to_string();

    // Hub Owner Admin promotes with create_admin_skill = true -> live triggered skill created!
    let (is_err, promoted) = call_tool(
        &client,
        &base,
        "bridge_skill_promote_from_playbook",
        json!({
            "project": "alpha",
            "memory_id": mem_id,
            "create_admin_skill": true
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "admin promote failed: {promoted}");
    assert_eq!(promoted["mode"], "create_admin_skill");
    let skill_id = promoted["skill"]["id"].as_str().unwrap().to_string();
    assert_eq!(promoted["skill"]["name"], "tls-cert-chain");
    assert_eq!(promoted["skill"]["source"], "admin");
    assert_eq!(promoted["skill"]["enabled"], true);
    assert_eq!(promoted["skill"]["activation"]["mode"], "triggered");
    assert_eq!(promoted["skill"]["created_by"], "hub-owner");
    assert_eq!(promoted["memory"]["meta"]["promoted_skill_id"], skill_id);
    assert_eq!(
        promoted["memory"]["meta"]["promoted_skill_path"],
        ".bridge/skills/tls-cert-chain/SKILL.md"
    );

    let saved_skills = store.list_project_skills(Some("alpha")).await.unwrap();
    assert_eq!(saved_skills.len(), 1);
    assert_eq!(saved_skills[0].id, skill_id);
    assert_eq!(saved_skills[0].source, SkillSource::Admin);
    assert_eq!(
        saved_skills[0].activation.mode,
        SkillActivationMode::Triggered
    );
    assert_eq!(
        *hooks.skill_mutated_calls.lock().unwrap(),
        vec![Some("alpha".to_string())],
        "creating an admin skill via MCP promotion must notify on_skill_mutated"
    );

    // Repeating create_admin_skill with the same derived name returns clean Conflict hinting skill_name.
    let (is_err, conflict) = call_tool(
        &client,
        &base,
        "bridge_skill_promote_from_playbook",
        json!({
            "project": "alpha",
            "memory_id": mem_id,
            "create_admin_skill": true
        }),
    )
    .await
    .unwrap();
    assert!(is_err, "duplicate skill name must fail with conflict");
    assert_eq!(conflict["code"], "conflict");
    assert!(
        conflict["error"].as_str().unwrap().contains("skill_name"),
        "expected conflict hint mentioning skill_name: {conflict}"
    );

    // Supplying an explicit skill_name override succeeds cleanly.
    let (is_err, renamed) = call_tool(
        &client,
        &base,
        "bridge_skill_promote_from_playbook",
        json!({
            "project": "alpha",
            "memory_id": mem_id,
            "skill_name": "tls-cert-chain-v2",
            "create_admin_skill": true
        }),
    )
    .await
    .unwrap();
    assert!(!is_err, "renamed admin promote failed: {renamed}");
    assert_eq!(renamed["skill"]["name"], "tls-cert-chain-v2");
    assert_eq!(
        renamed["suggested_repo_path"],
        ".bridge/skills/tls-cert-chain-v2/SKILL.md"
    );
    assert_eq!(
        store
            .list_project_skills(Some("alpha"))
            .await
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn skill_promote_rbac_isolation_hidden_needs_review_and_dispatched_guards() {
    let store = sqlite_store_with_projects(&["alpha", "beta"]).await;
    let state = Arc::new(McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>));

    let playbook = store
        .create_memory(CreateProjectMemory {
            project_slug: "alpha".to_string(),
            slug: Some("playbook-cache-invalidation".to_string()),
            title: "Build Cache Invalidation Playbook".to_string(),
            body: "## Symptom\nStale cache entries after schema bump.\n\n## Fix Pattern\nInclude schema version in cache key.".to_string(),
            recall: MemoryRecallMode::Ambient,
            kind: "playbook".to_string(),
            concepts: vec!["cache".to_string()],
            triggers: vec!["crates/cache/**".to_string()],
            author_id: "hub-owner".to_string(),
            confidence: MemoryConfidence::Confirmed,
            ..Default::default()
        })
        .await
        .unwrap();

    let hidden_other = store
        .create_memory(CreateProjectMemory {
            project_slug: "alpha".to_string(),
            slug: Some("playbook-hidden-secret".to_string()),
            title: "Hidden Runbook".to_string(),
            body: "Hidden body.".to_string(),
            recall: MemoryRecallMode::Hidden,
            kind: "playbook".to_string(),
            author_id: "hub-owner".to_string(),
            confidence: MemoryConfidence::Confirmed,
            ..Default::default()
        })
        .await
        .unwrap();

    let needs_review = store
        .create_memory(CreateProjectMemory {
            project_slug: "alpha".to_string(),
            slug: Some("playbook-unreviewed".to_string()),
            title: "Unreviewed Staged Runbook".to_string(),
            body: "Pending review body.".to_string(),
            recall: MemoryRecallMode::Hidden,
            kind: "playbook".to_string(),
            author_id: "agent-dev".to_string(),
            confidence: MemoryConfidence::NeedsReview,
            ..Default::default()
        })
        .await
        .unwrap();

    // 1. Non-admin agent: create_admin_skill=true -> Forbidden; Hidden by other -> Forbidden;
    //    cross-project -> NotFound; missing id+slug -> InvalidInput.
    let (agent_addr, _h1) = spawn_mcp_server(
        Arc::clone(&state),
        Some(make_caller("agent-dev", AgentRole::Agent)),
    )
    .await
    .unwrap();
    let client = reqwest::Client::new();
    let agent_base = format!("http://{agent_addr}");

    let (is_err, err_admin) = call_tool(
        &client,
        &agent_base,
        "bridge_skill_promote_from_playbook",
        json!({
            "project": "alpha",
            "memory_id": playbook.id,
            "create_admin_skill": true
        }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(err_admin["code"], "forbidden");

    let (is_err, err_hidden) = call_tool(
        &client,
        &agent_base,
        "bridge_skill_promote_from_playbook",
        json!({
            "project": "alpha",
            "memory_id": hidden_other.id
        }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(err_hidden["code"], "forbidden");

    let (is_err, err_cross) = call_tool(
        &client,
        &agent_base,
        "bridge_skill_promote_from_playbook",
        json!({
            "project": "beta",
            "memory_id": playbook.id
        }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(err_cross["code"], "not_found");

    let (is_err, err_missing_ref) = call_tool(
        &client,
        &agent_base,
        "bridge_skill_promote_from_playbook",
        json!({ "project": "alpha" }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(err_missing_ref["code"], "invalid_input");

    // 2. Hub Owner Admin still cannot promote NeedsReview memories.
    let (admin_addr, _h2) = spawn_mcp_server(
        Arc::clone(&state),
        Some(make_caller("hub-owner", AgentRole::Admin)),
    )
    .await
    .unwrap();
    let admin_base = format!("http://{admin_addr}");
    let (is_err, err_nr) = call_tool(
        &client,
        &admin_base,
        "bridge_skill_promote_from_playbook",
        json!({
            "project": "alpha",
            "memory_id": needs_review.id
        }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(err_nr["code"], "invalid_input");

    // 3. Contributor member: create_admin_skill=true -> Forbidden (both CLOSED_SWITCHES & handler);
    //    scaffold on another author's memory succeeds without mutating that memory;
    //    Viewer member -> Forbidden.
    let contributor = McpCaller::new("member-contrib", AgentRole::Agent).with_member(MemberScope {
        member_id: "mem-contrib".to_string(),
        display_name: "Contributor".to_string(),
        roles: BTreeMap::from([("alpha".to_string(), MemberRole::Contributor)]),
    });
    let (contrib_addr, _h3) = spawn_mcp_server(Arc::clone(&state), Some(contributor))
        .await
        .unwrap();
    let contrib_base = format!("http://{contrib_addr}");

    let (is_err, member_admin_err) = call_tool(
        &client,
        &contrib_base,
        "bridge_skill_promote_from_playbook",
        json!({
            "project": "alpha",
            "memory_id": playbook.id,
            "create_admin_skill": true
        }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(member_admin_err["code"], "forbidden");

    let (is_err, member_scaffold) = call_tool(
        &client,
        &contrib_base,
        "bridge_skill_promote_from_playbook",
        json!({
            "project": "alpha",
            "memory_id": playbook.id
        }),
    )
    .await
    .unwrap();
    assert!(
        !is_err,
        "contributor scaffold should succeed: {member_scaffold}"
    );
    assert_eq!(member_scaffold["mode"], "scaffold");
    // Member cannot mutate another author's memory, so meta/links remain untouched.
    assert!(
        member_scaffold["memory"]["meta"]
            .get("promoted_skill_path")
            .is_none()
    );
    let unchanged = store.get_memory(&playbook.id).await.unwrap().unwrap();
    assert_eq!(unchanged.links.len(), 0);

    let viewer = McpCaller::new("member-viewer", AgentRole::Agent).with_member(MemberScope {
        member_id: "mem-viewer".to_string(),
        display_name: "Viewer".to_string(),
        roles: BTreeMap::from([("alpha".to_string(), MemberRole::Viewer)]),
    });
    let (viewer_addr, _h4) = spawn_mcp_server(Arc::clone(&state), Some(viewer))
        .await
        .unwrap();
    let (is_err, viewer_err) = call_tool(
        &client,
        &format!("http://{viewer_addr}"),
        "bridge_skill_promote_from_playbook",
        json!({
            "project": "alpha",
            "memory_id": playbook.id
        }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(viewer_err["code"], "forbidden");

    // 4. Dispatched sessions: ReadReviewReply refused; Discord untrusted WorktreeEdit refused;
    //    trusted WorktreeEdit infers project when omitted and succeeds in scaffold mode,
    //    while rejecting create_admin_skill=true!
    let trusted_run_id = seed_run(
        &store,
        "alpha",
        "agent-dev",
        "channel:general",
        MessageSource::Web,
        "hub-owner",
        Some(AgentRole::Admin),
    )
    .await;
    let discord_run_id = seed_run(
        &store,
        "alpha",
        "agent-dev",
        "channel:alerts",
        MessageSource::Discord,
        "discord-user",
        None,
    )
    .await;

    let read_only_dispatched = dispatched_client("read_review_reply", Some(&trusted_run_id));
    let (is_err, rrr_err) = call_tool(
        &read_only_dispatched,
        &agent_base,
        "bridge_skill_promote_from_playbook",
        json!({ "project": "alpha", "memory_id": playbook.id }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(rrr_err["code"], "forbidden");

    let discord_dispatched = dispatched_client("worktree_edit", Some(&discord_run_id));
    let (is_err, disc_err) = call_tool(
        &discord_dispatched,
        &agent_base,
        "bridge_skill_promote_from_playbook",
        json!({ "project": "alpha", "memory_id": playbook.id }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(disc_err["code"], "forbidden");

    let trusted_dispatched = dispatched_client("worktree_edit", Some(&trusted_run_id));
    let (is_err, disp_admin_err) = call_tool(
        &trusted_dispatched,
        &agent_base,
        "bridge_skill_promote_from_playbook",
        json!({ "memory_id": playbook.id, "create_admin_skill": true }),
    )
    .await
    .unwrap();
    assert!(is_err);
    assert_eq!(disp_admin_err["code"], "forbidden");

    // Project inferred from trusted WorktreeEdit run when omitted!
    let (is_err, disp_ok) = call_tool(
        &trusted_dispatched,
        &agent_base,
        "bridge_skill_promote_from_playbook",
        json!({ "memory_id": playbook.id }),
    )
    .await
    .unwrap();
    assert!(!is_err, "trusted WorktreeEdit promote failed: {disp_ok}");
    assert_eq!(disp_ok["mode"], "scaffold");
    assert_eq!(
        store
            .list_project_skills(Some("alpha"))
            .await
            .unwrap()
            .len(),
        0
    );
}
