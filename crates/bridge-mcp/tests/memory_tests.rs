//! Integration tests for the 6 Project Memory MCP tools, governance, RBAC, isolation, and hooks.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

mod common;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bridge_core::{
    AgentRole, BridgeResult, BridgeStore, ClaimDispatch, CompleteDispatchRun, CreateProjectMemory,
    DISPATCHED_PROFILE_HEADER, DISPATCHED_RUN_HEADER, DISPATCHED_SESSION_HEADER, DispatchRunState,
    MemberRole, MemoryConfidence, MemoryFilter, MemoryIndexResponse, MemoryLink, MemoryLinkRel,
    MemoryRecallHit, MemoryRecallMode, MemoryScope, MemorySource, MessageSource, PermissionProfile,
    PostMessage, ProjectMemory, SessionState, SkillMode, UpdateProjectMemory,
    UpdateProjectMemorySettings, UpsertProject, parse_memory_markdown,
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
