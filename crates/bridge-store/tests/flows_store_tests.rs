//! Integration tests for `SQLite`-backed Bridge Flows persistence on [`SqliteStore`]:
//! schema migrations, Flows CRUD + built-in/legacy autopilot merging, custom YAML+Markdown blocks
//! & layered lookup, conversational drafts with optimistic concurrency, event-sourced runs/step
//! logs, secret redaction, "Debug with Agent" context assembly, trigger dedupe state, and
//! `needs_you_flows` badge counts.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::too_many_lines)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

use bridge_core::{
    AppendFlowStepEventInput, AutopilotAction, AutopilotRunOutcome, AutopilotTrigger,
    BlockCategory, BlockKind, BlockLayer, BridgeError, BridgeStore, BudgetExceededAction,
    CreateAutopilotRule, CreateFlowDraftInput, CreateFlowFixProposalInput, CreateFlowFixtureInput,
    CreateFlowRunInput, DraftActorKind, DraftBlockPromoteTarget, DryRunMode, FLOW_SCHEMA_V1,
    FlowBudgetStatus, FlowConcurrencyConfig, FlowDraftStatus, FlowErrorInfo, FlowFixProposalStatus,
    FlowLimitsConfig, FlowListFilter, FlowPatchOp, FlowRunFilter, FlowRunState, FlowSource,
    FlowSpec, FlowStepNode, FlowTriggerSpec, FlowTriggerState, HUB_GLOBAL_SKILL_SCOPE, HubEvent,
    MutationPlanItem, RecordAutopilotRun, SideEffects, StepState, UpdateFlowFixProposalInput,
    UpdateFlowRunInput, UpsertFlowBlockInput, UpsertFlowInput, parse_block_markdown,
};
use bridge_store::SqliteStore;
use rusqlite::Connection;
use serde_json::json;
use uuid::Uuid;

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("bridge-flows-store-{label}-{}", Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sample_flow_spec(id: &str, name: &str) -> FlowSpec {
    FlowSpec {
        schema: FLOW_SCHEMA_V1.to_string(),
        id: id.to_string(),
        version: "1.0.0".to_string(),
        name: name.to_string(),
        description: "Test workflow".to_string(),
        project_slug: None,
        enabled: true,
        source: FlowSource::User,
        builtin_id: None,
        category: Some(BlockCategory::Dev),
        toolchain: None,
        tags: vec!["test".to_string()],
        concurrency: FlowConcurrencyConfig::default(),
        limits: FlowLimitsConfig::default(),
        trigger: FlowTriggerSpec {
            use_block: "manual.run".to_string(),
            with: BTreeMap::new(),
        },
        steps: vec![
            FlowStepNode {
                id: "step_fetch".to_string(),
                name: "Fetch PR".to_string(),
                use_block: "github.fetch_pr".to_string(),
                with: BTreeMap::from([
                    ("project_slug".to_string(), json!("{{flow.project_slug}}")),
                    ("pr_number".to_string(), json!(42)),
                ]),
                ..FlowStepNode::default()
            },
            FlowStepNode {
                id: "step_notify".to_string(),
                name: "Notify Slack".to_string(),
                use_block: "http.request".to_string(),
                with: BTreeMap::from([
                    ("method".to_string(), json!("POST")),
                    (
                        "url".to_string(),
                        json!("https://hooks.example.test/notify"),
                    ),
                    (
                        "webhook_secret".to_string(),
                        json!("{{secrets.SLACK_WEBHOOK}}"),
                    ),
                ]),
                ..FlowStepNode::default()
            },
        ],
    }
}

fn custom_action_markdown(id: &str, name: &str, version: &str) -> String {
    format!(
        r##"---
schema: bridge-flow-action/v1
id: {id}
version: "{version}"
kind: action
name: {name}
description: Custom diagnostic action block for tests.
category: custom
icon: puzzle
color: "#38bdf8"
runtime: agentic
handler: null
side_effects: read_only
dry_run:
  mode: mock_output
  summary_template: "Mock {name}"
  mock_output:
    verdict: clean
inputs:
  trace_log:
    type: string
    required: true
    description: Trace payload to analyze.
outputs:
  verdict:
    type: string
    description: Classification verdict.
---
## Purpose
Analyze flaky trace logs.

## Execution Prompt
Inspect {{{{inputs.trace_log}}}} and classify.

## Dry-Run Behavior
Returns mock_output.

## Error Handling
Fails cleanly on schema mismatch.

## Examples
None.
"##
    )
}

#[tokio::test]
async fn schema_creates_flow_tables_and_migrates_idempotently() {
    let dir = TempDir::new("schema");
    let db_path = dir.0.join("bridge.db");

    {
        let _s1 = SqliteStore::open(&db_path).expect("open first time");
    }
    {
        let _s2 = SqliteStore::open(&db_path).expect("reopen idempotently");
    }

    let conn = Connection::open(&db_path).expect("open raw sqlite");
    for table in [
        "flows",
        "flow_blocks",
        "flow_drafts",
        "flow_runs",
        "flow_step_events",
        "flow_fix_proposals",
        "flow_fixtures",
        "flow_trigger_state",
        "flow_trigger_fired_dedupes",
    ] {
        let exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [table],
                |row| row.get(0),
            )
            .expect("query table");
        assert_eq!(exists, 1, "missing expected table {table}");
    }

    for idx in [
        "idx_flows_project_source",
        "idx_flow_blocks_project_kind",
        "idx_flow_drafts_project_status",
        "idx_flow_runs_project_started",
        "idx_flow_runs_flow_started",
        "idx_flow_runs_status",
        "idx_flow_runs_parent",
        "idx_flow_step_events_run_seq",
        "idx_flow_step_events_block_state",
        "idx_flow_fix_proposals_project_created",
        "idx_flow_fix_proposals_run",
        "idx_flow_fixtures_project_flow_created",
        "idx_flow_trigger_state_dedupe",
    ] {
        let exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?1",
                [idx],
                |row| row.get(0),
            )
            .expect("query index");
        assert_eq!(exists, 1, "missing expected index {idx}");
    }

    // Verify `flow_step_events.child_run_id` exists (and migrates cleanly on legacy DBs).
    let has_child_run_id: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('flow_step_events') WHERE name = 'child_run_id'",
            [],
            |row| row.get(0),
        )
        .expect("query child_run_id col");
    assert_eq!(has_child_run_id, 1);

    // Simulate a legacy DB created before `child_run_id` existed and confirm additive migration.
    let legacy_dir = TempDir::new("schema-legacy-child-run-id");
    let legacy_db = legacy_dir.0.join("legacy.db");
    {
        let raw = Connection::open(&legacy_db).expect("open legacy db");
        raw.execute_batch(
            "CREATE TABLE flow_step_events (
                 id TEXT PRIMARY KEY NOT NULL,
                 run_id TEXT NOT NULL,
                 seq INTEGER NOT NULL,
                 step_id TEXT NOT NULL,
                 block_id TEXT NOT NULL,
                 state TEXT NOT NULL,
                 attempt INTEGER NOT NULL DEFAULT 1,
                 raw_inputs_json TEXT,
                 resolved_inputs_json TEXT,
                 output_json TEXT,
                 trace_json TEXT,
                 error_json TEXT,
                 redacted_secrets_json TEXT NOT NULL DEFAULT '[]',
                 duration_ms INTEGER,
                 tokens_used INTEGER NOT NULL DEFAULT 0,
                 cost_usd REAL NOT NULL DEFAULT 0.0,
                 created_at TEXT NOT NULL
             );",
        )
        .expect("seed legacy flow_step_events");
    }
    {
        let _migrated = SqliteStore::open(&legacy_db).expect("migrate legacy db");
    }
    let raw_after = Connection::open(&legacy_db).expect("reopen legacy db");
    let migrated_col: i64 = raw_after
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('flow_step_events') WHERE name = 'child_run_id'",
            [],
            |row| row.get(0),
        )
        .expect("query migrated child_run_id");
    assert_eq!(migrated_col, 1);
}

#[tokio::test]
async fn flows_crud_builtin_catalog_overrides_cloning_and_project_isolation() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let mut events = store.subscribe();

    // 1. Built-in catalog includes all 16 embedded built-ins (3 flagship + 13 ported autopilots).
    let builtins = store
        .list_flows("alpha", FlowListFilter::Builtin)
        .await
        .expect("list builtins");
    assert_eq!(builtins.len(), 16, "expected 16 built-in flows");
    assert!(builtins.iter().any(|f| f.id == "pr-guardian"));
    assert!(builtins.iter().any(|f| f.id == "ci-failure-self-healer"));
    assert!(builtins.iter().any(|f| f.id == "nightly-release-digest"));
    assert!(builtins.iter().any(|f| f.id == "daily-health"));
    assert!(builtins.iter().any(|f| f.id == "cleanup-worktrees"));
    assert!(builtins.iter().any(|f| f.id == "rust-cleanup-caches"));
    assert!(builtins.iter().any(|f| f.id == "auto-merge-ci-green"));
    assert!(builtins.iter().all(|f| f.source == FlowSource::Builtin));

    // User list starts empty.
    assert_eq!(
        store
            .list_flows("alpha", FlowListFilter::User)
            .await
            .expect("list user empty"),
        Vec::new()
    );

    // 2. Upsert a user flow and verify All vs User vs Builtin filtering.
    let created = store
        .upsert_flow(UpsertFlowInput {
            id: Some("deploy-canary".to_string()),
            project_slug: "Alpha".to_string(),
            name: None,
            description: None,
            spec_yaml: None,
            spec: sample_flow_spec("deploy-canary", "Deploy Canary"),
            source: FlowSource::User,
            builtin_id: None,
            enabled: Some(true),
            created_by: "zane".to_string(),
        })
        .await
        .expect("upsert user flow");
    assert_eq!(created.id, "deploy-canary");
    assert_eq!(created.project_slug, "alpha");
    assert_eq!(created.source, FlowSource::User);
    assert_eq!(created.trigger_kind, "manual.run");
    assert!(created.spec_yaml.contains("bridge-flow/v1"));

    let user_flows = store
        .list_flows("alpha", FlowListFilter::User)
        .await
        .expect("list user");
    assert_eq!(user_flows.len(), 1);
    assert_eq!(user_flows[0].id, "deploy-canary");

    let all_flows = store
        .list_flows("alpha", FlowListFilter::All)
        .await
        .expect("list all");
    assert_eq!(all_flows.len(), 17);
    assert_eq!(all_flows[0].id, "deploy-canary");

    // Project isolation: beta does not see alpha's user flow.
    assert_eq!(
        store
            .list_flows("beta", FlowListFilter::User)
            .await
            .expect("beta user empty"),
        Vec::new()
    );

    // 3. Agent-dependent built-ins default to disabled until live agent dispatch exists.
    for agent_builtin in [
        "pr-guardian",
        "ci-failure-self-healer",
        "nightly-release-digest",
    ] {
        let rec = store
            .get_flow("alpha", agent_builtin)
            .await
            .expect("get agent builtin")
            .expect("exists");
        assert!(
            !rec.enabled,
            "agent-dependent built-in '{agent_builtin}' must default to disabled"
        );
    }

    // Per-project enable override on a built-in flow does not leak to other projects.
    let disabled = store
        .set_flow_enabled("alpha", "daily-health", false)
        .await
        .expect("disable builtin in alpha");
    assert!(!disabled.enabled);
    assert_eq!(disabled.source, FlowSource::Builtin);
    assert_eq!(disabled.builtin_id.as_deref(), Some("daily-health"));

    let alpha_dh = store
        .get_flow("alpha", "daily-health")
        .await
        .expect("get alpha daily-health")
        .expect("exists");
    assert!(!alpha_dh.enabled);

    let beta_dh = store
        .get_flow("beta", "daily-health")
        .await
        .expect("get beta daily-health")
        .expect("exists");
    assert!(beta_dh.enabled, "beta built-in must remain enabled");

    // Deleting the built-in override in alpha restores default enabled=true.
    assert!(
        store
            .delete_flow("alpha", "daily-health")
            .await
            .expect("reset builtin override")
    );
    let restored = store
        .get_flow("alpha", "daily-health")
        .await
        .expect("get restored")
        .expect("still in catalog");
    assert!(restored.enabled);

    // 4. Clone a built-in into an editable user flow.
    let cloned = store
        .clone_builtin_flow(
            "alpha",
            "pr-guardian",
            Some("My Custom PR Guardian"),
            Some("my-pr-guardian"),
            "zane",
        )
        .await
        .expect("clone builtin");
    assert_eq!(cloned.id, "my-pr-guardian");
    assert_eq!(cloned.name, "My Custom PR Guardian");
    assert_eq!(cloned.source, FlowSource::User);
    assert_eq!(cloned.builtin_id.as_deref(), Some("pr-guardian"));

    // Duplicate explicit clone ID returns Conflict.
    assert!(matches!(
        store
            .clone_builtin_flow("alpha", "pr-guardian", None, Some("my-pr-guardian"), "zane")
            .await,
        Err(BridgeError::Conflict(_))
    ));

    // Delete user flow removes it cleanly.
    assert!(
        store
            .delete_flow("alpha", "deploy-canary")
            .await
            .expect("delete user flow")
    );
    assert!(
        !store
            .delete_flow("alpha", "deploy-canary")
            .await
            .expect("second delete false")
    );
    assert!(
        store
            .get_flow("alpha", "deploy-canary")
            .await
            .expect("get deleted")
            .is_none()
    );

    // Verify HubEvent::FlowUpdated and FlowDeleted were broadcast.
    let mut saw_updated = 0;
    let mut saw_deleted = 0;
    while let Ok(ev) = events.try_recv() {
        match ev {
            HubEvent::FlowUpdated(_) => saw_updated += 1,
            HubEvent::FlowDeleted { .. } => saw_deleted += 1,
            _ => {}
        }
    }
    assert!(saw_updated >= 3);
    assert!(saw_deleted >= 2);
}

#[tokio::test]
async fn legacy_autopilots_coexist_project_and_sync_enabled_state() {
    let store = SqliteStore::open_in_memory().expect("open store");

    // Unmatched custom legacy rule (Schedule + PostWakeup has no built-in recipe equivalent).
    let rule = store
        .create_autopilot_rule(CreateAutopilotRule {
            project_slug: "alpha".to_string(),
            name: "Standup Reminder Rule".to_string(),
            description: "Posts a scheduled standup prompt to general".to_string(),
            enabled: true,
            trigger: AutopilotTrigger::Schedule,
            schedule_interval_mins: Some(60),
            action: AutopilotAction::PostWakeup,
            target_agent: Some("standup-bot".to_string()),
            channel: Some("general".to_string()),
            prompt_template: "Post standup update for {project}".to_string(),
            cooldown_secs: Some(90),
            created_by: "zane".to_string(),
        })
        .await
        .expect("create legacy autopilot");

    let projected_id = format!("autopilot-{}", rule.id);

    // Appears in All and Builtin listings, NEVER User.
    assert_eq!(
        store
            .list_flows("alpha", FlowListFilter::User)
            .await
            .expect("list user empty"),
        Vec::new()
    );
    let all = store
        .list_flows("alpha", FlowListFilter::All)
        .await
        .expect("list all");
    let projected = all
        .iter()
        .find(|f| f.id == projected_id)
        .expect("projected legacy autopilot in All");
    assert_eq!(projected.source, FlowSource::LegacyAutopilot);
    assert_eq!(projected.name, "Standup Reminder Rule");
    assert_eq!(projected.trigger_kind, "schedule.cron");
    assert!(projected.enabled);

    let fetched = store
        .get_flow("alpha", &projected_id)
        .await
        .expect("get projected")
        .expect("exists");
    assert_eq!(fetched.id, projected_id);

    // Toggling via Flows API updates the underlying autopilot_rules table atomically.
    let toggled = store
        .set_flow_enabled("alpha", &projected_id, false)
        .await
        .expect("toggle legacy autopilot through flows");
    assert!(!toggled.enabled);

    let underlying = store
        .get_autopilot_rule(&rule.id)
        .await
        .expect("get autopilot rule")
        .expect("rule intact");
    assert!(
        !underlying.enabled,
        "autopilot_rules.enabled must stay synchronized with Flows toggle"
    );

    // Cloning a legacy autopilot upgrades it into a user Flow without touching the legacy rule.
    let upgraded = store
        .clone_builtin_flow(
            "alpha",
            &projected_id,
            Some("Upgraded Standup Flow"),
            None,
            "zane",
        )
        .await
        .expect("clone legacy autopilot");
    assert_eq!(upgraded.source, FlowSource::User);
    assert_eq!(upgraded.name, "Upgraded Standup Flow");
    assert!(
        store
            .get_autopilot_rule(&rule.id)
            .await
            .expect("legacy still exists")
            .is_some()
    );
}

#[tokio::test]
async fn legacy_autopilots_deduplicate_into_builtins_and_user_filter_is_strict() {
    let dir = TempDir::new("legacy-dedupe");
    let db_path = dir.0.join("bridge.db");
    let store = SqliteStore::open(&db_path).expect("open store");

    // 1. Legacy rules corresponding to ported built-in recipes.
    let worktrees_rule = store
        .create_autopilot_rule(CreateAutopilotRule {
            project_slug: "alpha".to_string(),
            name: "Auto-Clean Stale Worktrees".to_string(),
            description: "Clean stale worktrees".to_string(),
            enabled: false,
            trigger: AutopilotTrigger::Schedule,
            schedule_interval_mins: Some(120),
            action: AutopilotAction::CleanupWorktrees,
            target_agent: None,
            channel: Some("general".to_string()),
            prompt_template: String::new(),
            cooldown_secs: Some(1_800),
            created_by: "zane".to_string(),
        })
        .await
        .expect("create worktrees rule");
    let (_, worktrees_rule) = store
        .record_autopilot_run(RecordAutopilotRun {
            rule_id: worktrees_rule.id.clone(),
            project_slug: "alpha".to_string(),
            trigger_ref: "sched:1".to_string(),
            scope_key: "global".to_string(),
            outcome: AutopilotRunOutcome::Fired,
            summary: "Pruned 2 worktrees".to_string(),
        })
        .await
        .expect("record fire 1");
    let (_, worktrees_rule) = store
        .record_autopilot_run(RecordAutopilotRun {
            rule_id: worktrees_rule.id.clone(),
            project_slug: "alpha".to_string(),
            trigger_ref: "sched:2".to_string(),
            scope_key: "global".to_string(),
            outcome: AutopilotRunOutcome::Fired,
            summary: "Pruned 1 worktree".to_string(),
        })
        .await
        .expect("record fire 2");

    let rust_cache_rule = store
        .create_autopilot_rule(CreateAutopilotRule {
            project_slug: "alpha".to_string(),
            name: "Rust Cargo Cache Cleanup".to_string(),
            description: "Sweep idle cargo target dirs".to_string(),
            enabled: true,
            trigger: AutopilotTrigger::Schedule,
            schedule_interval_mins: Some(120),
            action: AutopilotAction::CleanupCaches,
            target_agent: None,
            channel: Some("general".to_string()),
            prompt_template: "toolchain=rust".to_string(),
            cooldown_secs: Some(1_800),
            created_by: "zane".to_string(),
        })
        .await
        .expect("create rust cache rule");
    let (_, rust_cache_rule) = store
        .record_autopilot_run(RecordAutopilotRun {
            rule_id: rust_cache_rule.id.clone(),
            project_slug: "alpha".to_string(),
            trigger_ref: "sched:rust:1".to_string(),
            scope_key: "global".to_string(),
            outcome: AutopilotRunOutcome::Fired,
            summary: "Evicted 1.2GB".to_string(),
        })
        .await
        .expect("record rust cache fire");

    // Older/slightly renamed rule with same (PrHeadUpdated, RunVerify) semantics -> still merges!
    let verify_rule = store
        .create_autopilot_rule(CreateAutopilotRule {
            project_slug: "alpha".to_string(),
            name: "Auto-verify PRs".to_string(),
            description: "Legacy verify rule".to_string(),
            enabled: false,
            trigger: AutopilotTrigger::PrHeadUpdated,
            schedule_interval_mins: None,
            action: AutopilotAction::RunVerify,
            target_agent: None,
            channel: Some("reviews".to_string()),
            prompt_template: String::new(),
            cooldown_secs: Some(60),
            created_by: "zane".to_string(),
        })
        .await
        .expect("create verify rule");

    // 2. Unmatched custom legacy rule stays LegacyAutopilot (in Builtins, NEVER in My Flows).
    let custom_legacy = store
        .create_autopilot_rule(CreateAutopilotRule {
            project_slug: "alpha".to_string(),
            name: "Custom Release Ping".to_string(),
            description: "Custom scheduled wakeup".to_string(),
            enabled: true,
            trigger: AutopilotTrigger::Schedule,
            schedule_interval_mins: Some(240),
            action: AutopilotAction::PostWakeup,
            target_agent: Some("release-bot".to_string()),
            channel: Some("general".to_string()),
            prompt_template: "Check release queue".to_string(),
            cooldown_secs: Some(300),
            created_by: "zane".to_string(),
        })
        .await
        .expect("create custom legacy rule");

    // 3. Toggling a built-in and upserting a built-in with source=User must NEVER turn it into User.
    let toggled_pg = store
        .set_flow_enabled("alpha", "pr-guardian", false)
        .await
        .expect("toggle pr-guardian");
    assert_eq!(toggled_pg.source, FlowSource::Builtin);
    assert!(!toggled_pg.enabled);

    let mut modified_pg_spec = toggled_pg.spec.clone();
    modified_pg_spec.limits.max_runs_per_day = Some(25);
    let upserted_pg = store
        .upsert_flow(UpsertFlowInput {
            id: Some("pr-guardian".to_string()),
            project_slug: "alpha".to_string(),
            name: Some(modified_pg_spec.name.clone()),
            description: Some(modified_pg_spec.description.clone()),
            spec_yaml: None,
            spec: modified_pg_spec,
            source: FlowSource::User, // Callers like PUT /api/flows/{id} may pass User!
            builtin_id: None,
            enabled: Some(true),
            created_by: "zane".to_string(),
        })
        .await
        .expect("upsert over builtin");
    assert_eq!(
        upserted_pg.source,
        FlowSource::Builtin,
        "upsert_flow must never flip a built-in flow's source to User"
    );
    assert_eq!(upserted_pg.spec.source, FlowSource::Builtin);
    assert_eq!(upserted_pg.builtin_id.as_deref(), Some("pr-guardian"));
    assert_eq!(upserted_pg.spec.limits.max_runs_per_day, Some(25));

    // Also simulate a legacy pre-fix persisted built-in row whose `source` column was 'user'.
    store
        .set_flow_enabled("alpha", "daily-health", false)
        .await
        .expect("materialize daily-health");
    {
        let raw_conn = Connection::open(&db_path).expect("open raw conn");
        raw_conn
            .execute(
                "UPDATE flows SET source = 'user', builtin_id = NULL
                 WHERE project_slug = 'alpha' AND id = 'daily-health'",
                [],
            )
            .expect("corrupt source column");
    }

    // 4. `FlowListFilter::User` MUST be strictly empty (0 flows)!
    let user_flows = store
        .list_flows("alpha", FlowListFilter::User)
        .await
        .expect("list user flows");
    assert_eq!(
        user_flows,
        Vec::new(),
        "My Flows must be empty when no user flows were created"
    );

    // 5. `FlowListFilter::Builtin` has 16 built-ins + 1 custom unmatched legacy rule (ZERO duplicates).
    let builtins = store
        .list_flows("alpha", FlowListFilter::Builtin)
        .await
        .expect("list builtins");
    assert_eq!(
        builtins.len(),
        17,
        "expected 16 built-ins + 1 unmatched custom legacy rule without duplicates"
    );
    let ids: BTreeSet<&str> = builtins.iter().map(|f| f.id.as_str()).collect();
    assert_eq!(ids.len(), builtins.len(), "flow IDs must be unique");

    // Matched legacy rules must NOT appear as duplicate `autopilot-<id>` cards.
    for dup_id in [
        format!("autopilot-{}", worktrees_rule.id),
        format!("autopilot-{}", rust_cache_rule.id),
        format!("autopilot-{}", verify_rule.id),
    ] {
        assert!(
            !ids.contains(dup_id.as_str()),
            "matched legacy rule {dup_id} must be merged into its built-in, not duplicated"
        );
    }

    // Unmatched custom legacy rule stays LegacyAutopilot in Builtins.
    let custom_id = format!("autopilot-{}", custom_legacy.id);
    let custom_rec = builtins
        .iter()
        .find(|f| f.id == custom_id)
        .expect("custom legacy rule in Builtins");
    assert_eq!(custom_rec.source, FlowSource::LegacyAutopilot);

    // Merged built-ins reflect the legacy rules' enabled state, fire_count, and last_fired_at.
    let wt = builtins
        .iter()
        .find(|f| f.id == "cleanup-worktrees")
        .expect("cleanup-worktrees");
    assert_eq!(wt.source, FlowSource::Builtin);
    assert!(
        !wt.enabled,
        "cleanup-worktrees must inherit legacy enabled=false"
    );
    assert_eq!(wt.run_count, 2);
    assert_eq!(wt.last_run_at, worktrees_rule.last_fired_at);

    let wt_get = store
        .get_flow("alpha", "cleanup-worktrees")
        .await
        .expect("get cleanup-worktrees")
        .expect("exists");
    assert!(!wt_get.enabled);
    assert_eq!(wt_get.run_count, 2);
    assert_eq!(wt_get.last_run_at, worktrees_rule.last_fired_at);

    let rc = builtins
        .iter()
        .find(|f| f.id == "rust-cleanup-caches")
        .expect("rust-cleanup-caches");
    assert!(rc.enabled);
    assert_eq!(rc.run_count, 1);
    assert_eq!(rc.last_run_at, rust_cache_rule.last_fired_at);

    let av = builtins
        .iter()
        .find(|f| f.id == "auto-verify-prs")
        .expect("auto-verify-prs");
    assert!(
        !av.enabled,
        "auto-verify-prs must inherit legacy enabled=false"
    );

    let dh = builtins
        .iter()
        .find(|f| f.id == "daily-health")
        .expect("daily-health");
    assert_eq!(
        dh.source,
        FlowSource::Builtin,
        "corrupted persisted built-in row must self-heal back to Builtin"
    );

    // 6. Toggling `cleanup-worktrees` via Flows keeps source=Builtin and syncs legacy rule!
    let enabled_wt = store
        .set_flow_enabled("alpha", "cleanup-worktrees", true)
        .await
        .expect("enable cleanup-worktrees");
    assert!(enabled_wt.enabled);
    assert_eq!(enabled_wt.source, FlowSource::Builtin);
    assert_eq!(enabled_wt.run_count, 2);
    let synced_legacy = store
        .get_autopilot_rule(&worktrees_rule.id)
        .await
        .expect("get synced legacy rule")
        .expect("still exists");
    assert!(
        synced_legacy.enabled,
        "toggling built-in must synchronize matching legacy autopilot_rule.enabled"
    );

    // Still zero user flows after toggling!
    assert_eq!(
        store
            .list_flows("alpha", FlowListFilter::User)
            .await
            .expect("still no user flows"),
        Vec::new()
    );
}

#[tokio::test]
async fn custom_blocks_crud_layered_lookup_and_sealed_protection() {
    let store = SqliteStore::open_in_memory().expect("open store");

    let md_v1 = custom_action_markdown("custom.flake_check", "Flake Check", "1.0.0");
    let def_v1 = parse_block_markdown(&md_v1).expect("parse custom action");

    let stored = store
        .upsert_flow_block(UpsertFlowBlockInput {
            project_slug: "alpha".to_string(),
            markdown: md_v1.clone(),
            definition: def_v1.clone(),
            source: None,
        })
        .await
        .expect("upsert project block");
    assert_eq!(stored.id, "custom.flake_check");
    assert_eq!(stored.source, BlockLayer::ProjectDb);
    assert_eq!(stored.kind, BlockKind::Action);

    // Hub-global block is visible in layered lookup, overridden by project-scoped block.
    let hub_md = custom_action_markdown("custom.shared_lint", "Hub Shared Lint", "1.0.0");
    let hub_def = parse_block_markdown(&hub_md).expect("parse hub block");
    store
        .upsert_flow_block(UpsertFlowBlockInput {
            project_slug: HUB_GLOBAL_SKILL_SCOPE.to_string(),
            markdown: hub_md,
            definition: hub_def,
            source: Some(BlockLayer::User),
        })
        .await
        .expect("upsert hub global block");

    let proj_override_md =
        custom_action_markdown("custom.shared_lint", "Alpha Shared Lint", "2.0.0");
    let proj_override_def = parse_block_markdown(&proj_override_md).expect("parse override");
    store
        .upsert_flow_block(UpsertFlowBlockInput {
            project_slug: "alpha".to_string(),
            markdown: proj_override_md,
            definition: proj_override_def,
            source: Some(BlockLayer::ProjectDb),
        })
        .await
        .expect("upsert project override");

    let alpha_resolved = store
        .resolve_flow_block("alpha", "custom.shared_lint", None)
        .await
        .expect("resolve alpha")
        .expect("found");
    assert_eq!(alpha_resolved.name, "Alpha Shared Lint");
    assert_eq!(alpha_resolved.source, BlockLayer::ProjectDb);

    let beta_resolved = store
        .resolve_flow_block("beta", "custom.shared_lint", None)
        .await
        .expect("resolve beta")
        .expect("found hub fallback");
    assert_eq!(beta_resolved.name, "Hub Shared Lint");
    assert_eq!(beta_resolved.source, BlockLayer::User);

    // Beta does not see alpha's private block.
    assert!(
        store
            .resolve_flow_block("beta", "custom.flake_check", None)
            .await
            .expect("resolve missing")
            .is_none()
    );

    // Layered catalog includes built-in triggers/actions plus custom blocks.
    let all_blocks = store
        .list_layered_flow_blocks("alpha", None, None)
        .await
        .expect("list layered blocks");
    assert!(all_blocks.len() >= 50); // 12 triggers + 36 actions + 2 custom

    // Sealed built-in blocks cannot be shadowed via project DB.
    let sealed_attempt_md = custom_action_markdown("logic.approval_gate", "Fake Gate", "9.9.9");
    let sealed_attempt_def = parse_block_markdown(&sealed_attempt_md).expect("parse fake gate");
    assert!(matches!(
        store
            .upsert_flow_block(UpsertFlowBlockInput {
                project_slug: "alpha".to_string(),
                markdown: sealed_attempt_md,
                definition: sealed_attempt_def,
                source: Some(BlockLayer::ProjectDb),
            })
            .await,
        Err(BridgeError::InvalidInput(_))
    ));

    // Delete custom block cleanly.
    assert!(
        store
            .delete_flow_block("alpha", "custom.flake_check")
            .await
            .expect("delete block")
    );
    assert!(
        !store
            .delete_flow_block("alpha", "custom.flake_check")
            .await
            .expect("delete again false")
    );
}

#[tokio::test]
async fn drafts_optimistic_concurrency_patch_validation_and_lifecycle() {
    let store = SqliteStore::open_in_memory().expect("open store");

    let draft = store
        .create_flow_draft(CreateFlowDraftInput {
            project_slug: "alpha".to_string(),
            flow_id: None,
            thread_id: None,
            assigned_agent_id: Some("claude-dev".to_string()),
            spec: sample_flow_spec("draft-flow", "Draft Flow"),
            draft_blocks: Vec::new(),
            created_by: "zane".to_string(),
        })
        .await
        .expect("create draft");
    assert_eq!(draft.revision, 1);
    assert_eq!(draft.status, FlowDraftStatus::Active);
    assert!(draft.thread_id.is_none());

    // Attach thread ID.
    let linked = store
        .set_flow_draft_thread_id(&draft.id, "thread-123")
        .await
        .expect("set thread_id");
    assert_eq!(linked.thread_id.as_deref(), Some("thread-123"));

    // Agent patch r1 -> r2: synthesize draft-scoped custom block + insert step using it.
    let custom_md = custom_action_markdown("custom.draft_only", "Draft Only Analyzer", "1.0.0");
    let (rev2, sum2) = store
        .apply_flow_draft_patch(
            &draft.id,
            1,
            &[
                FlowPatchOp::UpsertDraftBlock {
                    block_markdown: custom_md,
                    promote_target: Some(DraftBlockPromoteTarget::ProjectDb),
                },
                FlowPatchOp::InsertStep {
                    step: Box::new(FlowStepNode {
                        id: "step_analyze".to_string(),
                        name: "Analyze Trace".to_string(),
                        use_block: "custom.draft_only".to_string(),
                        with: BTreeMap::from([("trace_log".to_string(), json!("ok"))]),
                        ..FlowStepNode::default()
                    }),
                    parent_step_id: None,
                    branch: None,
                    after_step_id: Some("step_fetch".to_string()),
                },
            ],
            DraftActorKind::Agent,
            "claude-dev",
        )
        .await
        .expect("agent patch r1->r2");
    assert_eq!(rev2.revision, 2);
    assert_eq!(rev2.draft_blocks.len(), 1);
    assert_eq!(sum2.from_revision, 1);
    assert_eq!(sum2.to_revision, 2);
    assert_eq!(sum2.synthesized_blocks, vec!["custom.draft_only"]);
    assert!(
        !rev2
            .validation
            .diagnostics
            .iter()
            .any(|d| d.code == "E_UNKNOWN_BLOCK"),
        "draft-scoped block must resolve during live draft validation: {:?}",
        rev2.validation
    );

    // Layered block resolution sees the draft block ONLY when draft_id is supplied.
    assert!(
        store
            .resolve_flow_block("alpha", "custom.draft_only", Some(&draft.id))
            .await
            .expect("resolve draft block")
            .is_some()
    );
    assert!(
        store
            .resolve_flow_block("alpha", "custom.draft_only", None)
            .await
            .expect("draft block isolated")
            .is_none()
    );

    // Human manual canvas edit r2 -> r3.
    let (rev3, sum3) = store
        .apply_flow_draft_patch(
            &draft.id,
            2,
            &[FlowPatchOp::SetMeta {
                name: Some("Refined Draft Flow".to_string()),
                description: None,
                concurrency: None,
                limits: None,
                tags: None,
            }],
            DraftActorKind::Human,
            "zane",
        )
        .await
        .expect("human patch r2->r3");
    assert_eq!(rev3.revision, 3);
    assert_eq!(rev3.spec.name, "Refined Draft Flow");
    assert_eq!(sum3.actor_kind, DraftActorKind::Human);

    // Stale base_revision == 2 MUST fail with Conflict and leave rev3 intact.
    let conflict = store
        .apply_flow_draft_patch(
            &draft.id,
            2,
            &[FlowPatchOp::RemoveStep {
                step_id: "step_notify".to_string(),
            }],
            DraftActorKind::Agent,
            "claude-dev",
        )
        .await;
    assert!(matches!(conflict, Err(BridgeError::Conflict(_))));
    let still_rev3 = store
        .get_flow_draft(&draft.id)
        .await
        .expect("get rev3")
        .expect("exists");
    assert_eq!(still_rev3.revision, 3);
    assert_eq!(still_rev3.spec.steps.len(), 3);

    // Concurrent race on base_revision == 3: exactly one wins, one gets Conflict.
    let store_a = store.clone();
    let store_b = store.clone();
    let id_a = draft.id.clone();
    let id_b = draft.id.clone();
    let ops_a = [FlowPatchOp::SetMeta {
        name: Some("Winner A".to_string()),
        description: None,
        concurrency: None,
        limits: None,
        tags: None,
    }];
    let ops_b = [FlowPatchOp::SetMeta {
        name: Some("Winner B".to_string()),
        description: None,
        concurrency: None,
        limits: None,
        tags: None,
    }];
    let (res_a, res_b) = tokio::join!(
        store_a.apply_flow_draft_patch(&id_a, 3, &ops_a, DraftActorKind::Human, "zane"),
        store_b.apply_flow_draft_patch(&id_b, 3, &ops_b, DraftActorKind::Agent, "claude-dev"),
    );
    let ok_count = usize::from(res_a.is_ok()) + usize::from(res_b.is_ok());
    let conflict_count = usize::from(matches!(res_a, Err(BridgeError::Conflict(_))))
        + usize::from(matches!(res_b, Err(BridgeError::Conflict(_))));
    assert_eq!(ok_count, 1);
    assert_eq!(conflict_count, 1);

    // Active drafts listing includes our draft before publish, excludes it after publish.
    assert_eq!(
        store
            .list_active_flow_drafts("alpha")
            .await
            .expect("list active")
            .len(),
        1
    );
    let published = store
        .update_flow_draft_status(&draft.id, FlowDraftStatus::Published, Some("draft-flow"))
        .await
        .expect("publish draft status");
    assert_eq!(published.status, FlowDraftStatus::Published);
    assert_eq!(published.flow_id.as_deref(), Some("draft-flow"));
    assert_eq!(
        store
            .list_active_flow_drafts("alpha")
            .await
            .expect("list active after publish"),
        Vec::new()
    );

    // Patching a published draft returns Conflict.
    assert!(matches!(
        store
            .apply_flow_draft_patch(
                &draft.id,
                4,
                &[FlowPatchOp::SetMeta {
                    name: Some("Too Late".to_string()),
                    description: None,
                    concurrency: None,
                    limits: None,
                    tags: None,
                }],
                DraftActorKind::Human,
                "zane",
            )
            .await,
        Err(BridgeError::Conflict(_))
    ));
}

#[tokio::test]
async fn runs_event_log_secret_redaction_and_debug_context_assembly() {
    let store = SqliteStore::open_in_memory().expect("open store");

    let flow = store
        .upsert_flow(UpsertFlowInput {
            id: Some("release-pipe".to_string()),
            project_slug: "alpha".to_string(),
            name: Some("Release Pipeline".to_string()),
            description: None,
            spec_yaml: None,
            spec: sample_flow_spec("release-pipe", "Release Pipeline"),
            source: FlowSource::User,
            builtin_id: None,
            enabled: Some(true),
            created_by: "zane".to_string(),
        })
        .await
        .expect("upsert flow");

    // Assemble synthetic secret strings at runtime so static scanners don't trip.
    let gh_token = ["gh", "p_q7Zt2LmX9vKc4RwB8nYp5HsD3fGj6TaE1uWo"].concat();
    let api_secret = ["sk-", "ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789"].concat();

    let run = store
        .create_flow_run(CreateFlowRunInput {
            id: None,
            flow_id: flow.id.clone(),
            project_slug: "alpha".to_string(),
            status: FlowRunState::Running,
            is_dry_run: false,
            trigger_event_id: Some("pr:42:deadbeef".to_string()),
            trigger_payload: json!({
                "pr_number": 42,
                "webhook_secret": "super-secret-value-12345",
                "note": format!("triggered with {gh_token}"),
            }),
            parent_run_id: None,
            forked_from_step_id: None,
            started_by: "zane".to_string(),
        })
        .await
        .expect("create run");
    assert!(run.id.starts_with("frun-"));
    assert_eq!(run.trigger_payload["webhook_secret"], json!("***"));
    assert!(
        !run.trigger_payload["note"]
            .as_str()
            .unwrap()
            .contains(&gh_token),
        "trigger_payload must redact tokens"
    );

    // Step 1: Succeeded upstream step with tokens & cost.
    let ev1 = store
        .append_flow_step_event(AppendFlowStepEventInput {
            run_id: run.id.clone(),
            seq: None,
            step_id: "step_fetch".to_string(),
            block_id: "github.fetch_pr".to_string(),
            state: StepState::Succeeded,
            attempt: 1,
            raw_inputs: Some(json!({ "pr_number": "{{trigger.pr_number}}" })),
            resolved_inputs: Some(json!({ "pr_number": 42 })),
            output: Some(json!({
                "head_sha": "e30bf3dee584d768cddd6ee061242dce91e6537d",
                "author": "zane",
                "debug_token": gh_token,
            })),
            trace: Some(json!([{ "kind": "http", "status": 200 }])),
            error: None,
            redacted_secrets: Vec::new(),
            duration_ms: Some(120),
            tokens_used: 450,
            cost_usd: 0.0045,
            child_run_id: None,
        })
        .await
        .expect("append ev1");
    assert_eq!(ev1.seq, 1);
    assert_eq!(ev1.output.as_ref().unwrap()["debug_token"], json!("***"));
    assert!(ev1.redacted_secrets.iter().any(|k| k == "debug_token"));

    // Step 2: Failed step with template in raw_inputs + literal secrets in resolved_inputs/trace/error.
    let ev2 = store
        .append_flow_step_event(AppendFlowStepEventInput {
            run_id: run.id.clone(),
            seq: None,
            step_id: "step_notify".to_string(),
            block_id: "http.request".to_string(),
            state: StepState::Failed,
            attempt: 2,
            raw_inputs: Some(json!({
                "method": "POST",
                "webhook_secret": "{{secrets.SLACK_WEBHOOK}}",
                "extra": format!("hardcoded {gh_token}"),
            })),
            resolved_inputs: Some(json!({
                "method": "POST",
                "webhook_secret": "real-slack-secret-99999",
                "headers": {
                    "Authorization": format!("Bearer {api_secret}")
                }
            })),
            output: None,
            trace: Some(json!([{
                "kind": "http_error",
                "body": format!("401 Unauthorized for {api_secret}")
            }])),
            error: Some(FlowErrorInfo {
                code: "http_401".to_string(),
                message: format!("Webhook rejected key {api_secret}"),
                step_id: Some("step_notify".to_string()),
                retryable: false,
                details: Some(json!({ "api_key": "raw-key-value-123" })),
            }),
            redacted_secrets: vec!["SLACK_WEBHOOK".to_string()],
            duration_ms: Some(340),
            tokens_used: 150,
            cost_usd: 0.0015,
            child_run_id: None,
        })
        .await
        .expect("append ev2");
    assert_eq!(ev2.seq, 2);
    // Raw template expression preserved, hardcoded token scrubbed!
    assert_eq!(
        ev2.raw_inputs.as_ref().unwrap()["webhook_secret"],
        json!("{{secrets.SLACK_WEBHOOK}}")
    );
    assert!(
        !ev2.raw_inputs.as_ref().unwrap()["extra"]
            .as_str()
            .unwrap()
            .contains(&gh_token)
    );
    // Resolved inputs, trace, and error scrubbed!
    assert_eq!(
        ev2.resolved_inputs.as_ref().unwrap()["webhook_secret"],
        json!("***")
    );
    assert_eq!(
        ev2.resolved_inputs.as_ref().unwrap()["headers"]["Authorization"],
        json!("***")
    );
    let ev2_json = serde_json::to_string(&ev2).expect("serialize ev2");
    assert!(!ev2_json.contains(&gh_token));
    assert!(!ev2_json.contains(&api_secret));
    assert!(!ev2_json.contains("real-slack-secret-99999"));
    assert!(!ev2_json.contains("raw-key-value-123"));
    assert!(ev2.redacted_secrets.contains(&"SLACK_WEBHOOK".to_string()));
    assert!(ev2.redacted_secrets.contains(&"webhook_secret".to_string()));

    // Duplicate explicit seq returns Conflict.
    assert!(matches!(
        store
            .append_flow_step_event(AppendFlowStepEventInput {
                run_id: run.id.clone(),
                seq: Some(2),
                step_id: "step_notify".to_string(),
                block_id: "http.request".to_string(),
                state: StepState::Failed,
                attempt: 3,
                ..AppendFlowStepEventInput::default()
            })
            .await,
        Err(BridgeError::Conflict(_))
    ));

    // Finalize run as Failed + attach dry-run mutation plan test on a second run.
    let failed_run = store
        .update_flow_run(
            &run.id,
            UpdateFlowRunInput {
                status: Some(FlowRunState::Failed),
                failed_step_id: Some(Some("step_notify".to_string())),
                error: Some(Some(FlowErrorInfo {
                    code: "http_401".to_string(),
                    message: format!("Failed with {api_secret}"),
                    step_id: Some("step_notify".to_string()),
                    retryable: false,
                    details: None,
                })),
                ..UpdateFlowRunInput::default()
            },
        )
        .await
        .expect("update run failed");
    assert_eq!(failed_run.status, FlowRunState::Failed);
    assert!(failed_run.finished_at.is_some());
    assert_eq!(failed_run.total_tokens, 600);
    assert!((failed_run.cost_usd - 0.006).abs() < 1e-6);
    assert!(
        !failed_run
            .error
            .as_ref()
            .unwrap()
            .message
            .contains(&api_secret)
    );

    // Run stats synced back to FlowRecord.
    let refreshed_flow = store
        .get_flow("alpha", &flow.id)
        .await
        .expect("get flow")
        .expect("exists");
    assert_eq!(refreshed_flow.run_count, 1);
    assert_eq!(refreshed_flow.last_run_id.as_deref(), Some(run.id.as_str()));
    assert_eq!(refreshed_flow.last_run_state, Some(FlowRunState::Failed));

    // Full replay retrieval returns run + chronological events.
    let full = store
        .get_flow_run_with_events(&run.id)
        .await
        .expect("get run with events")
        .expect("exists");
    assert_eq!(full.events.len(), 2);
    assert_eq!(full.events[0].seq, 1);
    assert_eq!(full.events[1].seq, 2);

    // Assemble "Debug with Agent" context.
    let ctx = store
        .build_flow_run_debug_context(&run.id, None)
        .await
        .expect("build debug context");
    assert_eq!(ctx.flow_name, "Release Pipeline");
    assert_eq!(ctx.failed_step_id, "step_notify");
    assert_eq!(ctx.failed_block_id.as_deref(), Some("http.request"));
    assert!(ctx.failed_step_spec.is_some());
    assert!(
        ctx.failed_block_markdown
            .as_deref()
            .is_some_and(|md| md.contains("http.request"))
    );
    assert!(ctx.upstream_outputs.contains_key("step_fetch"));
    assert!(!ctx.upstream_outputs.contains_key("step_notify"));
    assert!(ctx.redacted_secrets_count >= 3);

    let prompt = ctx.format_diagnostic_prompt(Some("claude-dev"));
    assert!(prompt.contains("@claude-dev"));
    assert!(prompt.contains("step_notify"));
    assert!(prompt.contains("http_401"));
    assert!(prompt.contains("bridge-flow/v1"));
    assert!(!prompt.contains(&gh_token));
    assert!(!prompt.contains(&api_secret));
    assert!(!prompt.contains("real-slack-secret-99999"));

    // Attach debug thread ID.
    let with_thread = store
        .set_flow_run_debug_thread(&run.id, "thread-debug-99")
        .await
        .expect("attach debug thread");
    assert_eq!(
        with_thread.debug_thread_id.as_deref(),
        Some("thread-debug-99")
    );

    // Dry run filtering & mutation plan persistence.
    let dry_run = store
        .create_flow_run(CreateFlowRunInput {
            id: None,
            flow_id: "pr-guardian".to_string(),
            project_slug: "alpha".to_string(),
            status: FlowRunState::Running,
            is_dry_run: true,
            trigger_event_id: None,
            trigger_payload: json!({ "pr": { "number": 7 } }),
            parent_run_id: Some(run.id.clone()),
            forked_from_step_id: Some("step_notify".to_string()),
            started_by: "zane".to_string(),
        })
        .await
        .expect("create dry run");
    let dry_run = store
        .update_flow_run(
            &dry_run.id,
            UpdateFlowRunInput {
                status: Some(FlowRunState::Simulated),
                mutation_plan: Some(vec![MutationPlanItem {
                    step_id: "post_changes".to_string(),
                    action_id: "github.post_review".to_string(),
                    side_effects: SideEffects::ExternalWrite,
                    dry_run_mode: DryRunMode::Simulate,
                    target: "github:org/repo#7".to_string(),
                    summary: format!("Would post review (token {gh_token})"),
                    payload_preview: Some(json!({ "verdict": "changes_requested" })),
                }]),
                ..UpdateFlowRunInput::default()
            },
        )
        .await
        .expect("finalize dry run");
    assert_eq!(dry_run.mutation_plan.len(), 1);
    assert!(!dry_run.mutation_plan[0].summary.contains(&gh_token));

    // Built-in flow run stats hydrate even without a materialized row in `flows`.
    let pg = store
        .get_flow("alpha", "pr-guardian")
        .await
        .expect("get builtin with run stats")
        .expect("exists");
    assert_eq!(pg.run_count, 1);
    assert_eq!(pg.last_run_id.as_deref(), Some(dry_run.id.as_str()));
    assert_eq!(pg.last_run_state, Some(FlowRunState::Simulated));

    let dry_only = store
        .list_flow_runs(FlowRunFilter {
            project_slug: Some("alpha".to_string()),
            is_dry_run: Some(true),
            ..FlowRunFilter::default()
        })
        .await
        .expect("list dry runs");
    assert_eq!(dry_only.len(), 1);
    assert_eq!(dry_only[0].id, dry_run.id);

    let failed_only = store
        .list_flow_runs(FlowRunFilter {
            project_slug: Some("alpha".to_string()),
            status: Some(FlowRunState::Failed),
            ..FlowRunFilter::default()
        })
        .await
        .expect("list failed runs");
    assert_eq!(failed_only.len(), 1);
    assert_eq!(failed_only[0].id, run.id);
}

#[tokio::test]
async fn trigger_state_cursors_and_durable_dedupe_keys() {
    let store = SqliteStore::open_in_memory().expect("open store");

    assert!(
        store
            .get_flow_trigger_state("pr-guardian", "github.pr_event")
            .await
            .expect("get missing")
            .is_none()
    );
    assert!(
        !store
            .has_fired_flow_dedupe_key("pr-guardian", "pr:42:sha1")
            .await
            .expect("check missing dedupe")
    );

    let first = store
        .upsert_flow_trigger_state(FlowTriggerState {
            flow_id: "pr-guardian".to_string(),
            trigger_key: "github.pr_event".to_string(),
            cursor: json!({ "last_seq": 10 }),
            last_fired_at: Some("2027-01-01T10:00:00.000Z".to_string()),
            next_fire_at: None,
            dedupe_key: Some("pr:42:sha1".to_string()),
        })
        .await
        .expect("upsert first state");
    assert_eq!(first.cursor, json!({ "last_seq": 10 }));
    assert!(
        store
            .has_fired_flow_dedupe_key("pr-guardian", "pr:42:sha1")
            .await
            .expect("dedupe sha1")
    );

    // Advancing the same trigger_key to sha2 preserves sha1 in durable dedupe history!
    let second = store
        .upsert_flow_trigger_state(FlowTriggerState {
            flow_id: "pr-guardian".to_string(),
            trigger_key: "github.pr_event".to_string(),
            cursor: json!({ "last_seq": 25 }),
            last_fired_at: Some("2027-01-01T10:05:00.000Z".to_string()),
            next_fire_at: Some("2027-01-01T11:05:00.000Z".to_string()),
            dedupe_key: Some("pr:42:sha2".to_string()),
        })
        .await
        .expect("upsert second state");
    assert_eq!(second.cursor, json!({ "last_seq": 25 }));
    assert_eq!(
        second.next_fire_at.as_deref(),
        Some("2027-01-01T11:05:00.000Z")
    );
    assert!(
        store
            .has_fired_flow_dedupe_key("pr-guardian", "pr:42:sha1")
            .await
            .expect("sha1 still deduped")
    );
    assert!(
        store
            .has_fired_flow_dedupe_key("pr-guardian", "pr:42:sha2")
            .await
            .expect("sha2 deduped")
    );
    assert!(
        !store
            .has_fired_flow_dedupe_key("other-flow", "pr:42:sha1")
            .await
            .expect("flow-scoped dedupe")
    );
}

#[tokio::test]
async fn needs_you_counts_waiting_approval_and_unacknowledged_failed_runs() {
    let store = SqliteStore::open_in_memory().expect("open store");

    let empty = store
        .count_needs_you_flows(Some("alpha"))
        .await
        .expect("empty counts");
    assert_eq!(empty.total, 0);

    // 1. Live waiting_approval run -> counted.
    let waiting_run = store
        .create_flow_run(CreateFlowRunInput {
            id: None,
            flow_id: "pr-guardian".to_string(),
            project_slug: "alpha".to_string(),
            status: FlowRunState::WaitingApproval,
            is_dry_run: false,
            ..CreateFlowRunInput::default()
        })
        .await
        .expect("waiting run");

    // 2. Live failed run -> counted.
    let failed_run = store
        .create_flow_run(CreateFlowRunInput {
            id: None,
            flow_id: "ci-failure-self-healer".to_string(),
            project_slug: "alpha".to_string(),
            status: FlowRunState::Failed,
            is_dry_run: false,
            ..CreateFlowRunInput::default()
        })
        .await
        .expect("failed run");

    // 3. Dry-run failure -> NOT counted.
    store
        .create_flow_run(CreateFlowRunInput {
            id: None,
            flow_id: "nightly-release-digest".to_string(),
            project_slug: "alpha".to_string(),
            status: FlowRunState::Failed,
            is_dry_run: true,
            ..CreateFlowRunInput::default()
        })
        .await
        .expect("dry run failure");

    // 4. Beta project failed run -> counted globally, excluded from alpha.
    store
        .create_flow_run(CreateFlowRunInput {
            id: None,
            flow_id: "pr-guardian".to_string(),
            project_slug: "beta".to_string(),
            status: FlowRunState::Failed,
            is_dry_run: false,
            ..CreateFlowRunInput::default()
        })
        .await
        .expect("beta failed run");

    let alpha_counts = store
        .count_needs_you_flows(Some("alpha"))
        .await
        .expect("alpha counts");
    assert_eq!(alpha_counts.waiting_approval, 1);
    assert_eq!(alpha_counts.failed_runs, 1);
    assert_eq!(alpha_counts.total, 2);

    let global_counts = store
        .count_needs_you_flows(None)
        .await
        .expect("global counts");
    assert_eq!(global_counts.waiting_approval, 1);
    assert_eq!(global_counts.failed_runs, 2);
    assert_eq!(global_counts.total, 3);

    // Disabling a flow silences its failed-run badge.
    store
        .set_flow_enabled("beta", "pr-guardian", false)
        .await
        .expect("disable beta flow");
    let beta_counts = store
        .count_needs_you_flows(Some("beta"))
        .await
        .expect("beta counts after disable");
    assert_eq!(beta_counts.failed_runs, 0);

    // Starting "Debug with Agent" acknowledges the failed run.
    store
        .set_flow_run_debug_thread(&failed_run.id, "thread-dbg-1")
        .await
        .expect("ack via debug thread");
    let after_debug = store
        .count_needs_you_flows(Some("alpha"))
        .await
        .expect("alpha counts after debug");
    assert_eq!(after_debug.waiting_approval, 1);
    assert_eq!(after_debug.failed_runs, 0);
    assert_eq!(after_debug.total, 1);

    // A newer unacknowledged failed run is cleared once a subsequent live run succeeds.
    let failed_2 = store
        .create_flow_run(CreateFlowRunInput {
            id: None,
            flow_id: "daily-health".to_string(),
            project_slug: "alpha".to_string(),
            status: FlowRunState::Failed,
            is_dry_run: false,
            ..CreateFlowRunInput::default()
        })
        .await
        .expect("failed 2");
    assert_eq!(
        store
            .count_needs_you_flows(Some("alpha"))
            .await
            .expect("counts with failed 2")
            .failed_runs,
        1
    );
    let _ = failed_2;
    store
        .create_flow_run(CreateFlowRunInput {
            id: None,
            flow_id: "daily-health".to_string(),
            project_slug: "alpha".to_string(),
            status: FlowRunState::Succeeded,
            is_dry_run: false,
            ..CreateFlowRunInput::default()
        })
        .await
        .expect("subsequent success");
    assert_eq!(
        store
            .count_needs_you_flows(Some("alpha"))
            .await
            .expect("counts cleared after success")
            .failed_runs,
        0
    );

    // Resolving waiting_approval clears waiting_approval count.
    store
        .update_flow_run(
            &waiting_run.id,
            UpdateFlowRunInput {
                status: Some(FlowRunState::Succeeded),
                ..UpdateFlowRunInput::default()
            },
        )
        .await
        .expect("approve run");
    assert_eq!(
        store
            .count_needs_you_flows(Some("alpha"))
            .await
            .expect("all clear")
            .total,
        0
    );
}

#[tokio::test]
async fn daily_usage_budgets_cooldown_and_flow_record_hydration() {
    let dir = TempDir::new("daily-usage");
    let db_path = dir.0.join("bridge.db");
    let store = SqliteStore::open(&db_path).expect("open store");

    let mut spec = sample_flow_spec("budgeted-flow", "Budgeted Flow");
    spec.limits = FlowLimitsConfig {
        max_runs_per_day: Some(5),
        max_daily_cost_usd: Some(1.00),
        cooldown_secs: 120,
        on_budget_exceeded: BudgetExceededAction::Pause,
        ..FlowLimitsConfig::default()
    };
    store
        .upsert_flow(UpsertFlowInput {
            id: Some("budgeted-flow".to_string()),
            project_slug: "alpha".to_string(),
            name: None,
            description: None,
            spec_yaml: None,
            spec,
            source: FlowSource::User,
            builtin_id: None,
            enabled: Some(true),
            created_by: "zane".to_string(),
        })
        .await
        .expect("upsert budgeted flow");

    // Empty initial state -> Ok, 0 runs, 0 cooldown.
    let initial = store
        .get_flow_daily_usage("alpha", "budgeted-flow")
        .await
        .expect("initial usage");
    assert_eq!(initial.runs_today, 0);
    assert!((initial.cost_today_usd - 0.0).abs() < 1e-9);
    assert!(initial.last_run_at.is_none());
    assert_eq!(initial.cooldown_remaining_secs, 0);
    assert_eq!(initial.budget_status, FlowBudgetStatus::Ok);

    // Dry runs are excluded from daily usage and cooldown.
    let dry = store
        .create_flow_run(CreateFlowRunInput {
            flow_id: "budgeted-flow".to_string(),
            project_slug: "alpha".to_string(),
            status: FlowRunState::Simulated,
            is_dry_run: true,
            ..CreateFlowRunInput::default()
        })
        .await
        .expect("create dry run");
    store
        .update_flow_run(
            &dry.id,
            UpdateFlowRunInput {
                cost_usd: Some(5.0),
                ..UpdateFlowRunInput::default()
            },
        )
        .await
        .expect("cost on dry run");

    let after_dry = store
        .get_flow_daily_usage("alpha", "budgeted-flow")
        .await
        .expect("usage after dry run");
    assert_eq!(after_dry.runs_today, 0);
    assert!((after_dry.cost_today_usd - 0.0).abs() < 1e-9);
    assert_eq!(after_dry.cooldown_remaining_secs, 0);
    assert_eq!(after_dry.budget_status, FlowBudgetStatus::Ok);

    // Insert an old run from a prior UTC day directly to verify UTC-day windowing.
    {
        let raw_conn = Connection::open(&db_path).expect("open raw conn");
        raw_conn
            .execute(
                "INSERT INTO flow_runs (
                    id, flow_id, project_slug, status, is_dry_run, trigger_payload_json,
                    mutation_plan_json, started_at, total_tokens, cost_usd, started_by
                 ) VALUES (
                    'frun-yesterday', 'budgeted-flow', 'alpha', 'succeeded', 0, '{}',
                    '[]', '2020-01-01T12:00:00.000Z', 100, 9.99, 'zane'
                 )",
                [],
            )
            .expect("insert historical run");
    }
    let after_old = store
        .get_flow_daily_usage("alpha", "budgeted-flow")
        .await
        .expect("usage with historical run");
    assert_eq!(after_old.runs_today, 0);
    assert!((after_old.cost_today_usd - 0.0).abs() < 1e-9);
    assert_eq!(
        after_old.last_run_at.as_deref(),
        Some("2020-01-01T12:00:00.000Z")
    );
    assert_eq!(after_old.cooldown_remaining_secs, 0);

    // Record 3 live runs today ($0.15 each = $0.45) -> Ok, active cooldown.
    for _ in 0..3 {
        let r = store
            .create_flow_run(CreateFlowRunInput {
                flow_id: "budgeted-flow".to_string(),
                project_slug: "alpha".to_string(),
                status: FlowRunState::Succeeded,
                is_dry_run: false,
                ..CreateFlowRunInput::default()
            })
            .await
            .expect("create live run");
        store
            .update_flow_run(
                &r.id,
                UpdateFlowRunInput {
                    cost_usd: Some(0.15),
                    ..UpdateFlowRunInput::default()
                },
            )
            .await
            .expect("set cost");
    }
    let at_three = store
        .get_flow_daily_usage("alpha", "budgeted-flow")
        .await
        .expect("usage at 3 runs");
    assert_eq!(at_three.runs_today, 3);
    assert!((at_three.cost_today_usd - 0.45).abs() < 1e-6);
    assert_eq!(at_three.budget_status, FlowBudgetStatus::Ok);
    assert!(at_three.cooldown_remaining_secs > 0 && at_three.cooldown_remaining_secs <= 120);

    // 4th run -> 4/5 (80%) and $0.85/$1.00 (85%) -> Warning, hydrated onto get_flow & list_flows!
    let r4 = store
        .create_flow_run(CreateFlowRunInput {
            flow_id: "budgeted-flow".to_string(),
            project_slug: "alpha".to_string(),
            status: FlowRunState::Succeeded,
            is_dry_run: false,
            ..CreateFlowRunInput::default()
        })
        .await
        .expect("create 4th run");
    store
        .update_flow_run(
            &r4.id,
            UpdateFlowRunInput {
                cost_usd: Some(0.40),
                ..UpdateFlowRunInput::default()
            },
        )
        .await
        .expect("set 4th cost");

    let fetched = store
        .get_flow("alpha", "budgeted-flow")
        .await
        .expect("get flow")
        .expect("exists");
    let hydrated = fetched.usage.expect("usage hydrated on get_flow");
    assert_eq!(hydrated.runs_today, 4);
    assert!((hydrated.cost_today_usd - 0.85).abs() < 1e-6);
    assert_eq!(hydrated.budget_status, FlowBudgetStatus::Warning);

    let listed = store
        .list_flows("alpha", FlowListFilter::User)
        .await
        .expect("list user flows");
    let list_usage = listed[0]
        .usage
        .as_ref()
        .expect("usage hydrated on list_flows");
    assert_eq!(list_usage.runs_today, 4);
    assert_eq!(list_usage.budget_status, FlowBudgetStatus::Warning);

    // 5th run hits 5/5 (100%) -> Exceeded!
    store
        .create_flow_run(CreateFlowRunInput {
            flow_id: "budgeted-flow".to_string(),
            project_slug: "alpha".to_string(),
            status: FlowRunState::Succeeded,
            is_dry_run: false,
            ..CreateFlowRunInput::default()
        })
        .await
        .expect("create 5th run");
    let at_five = store
        .get_flow_daily_usage("alpha", "budgeted-flow")
        .await
        .expect("usage at 5 runs");
    assert_eq!(at_five.runs_today, 5);
    assert_eq!(at_five.budget_status, FlowBudgetStatus::Exceeded);
}

#[tokio::test]
async fn last_real_trigger_event_direct_and_trigger_kind_fallback() {
    let store = SqliteStore::open_in_memory().expect("open store");

    // Dry runs are ignored.
    store
        .create_flow_run(CreateFlowRunInput {
            flow_id: "pr-guardian".to_string(),
            project_slug: "alpha".to_string(),
            status: FlowRunState::Simulated,
            is_dry_run: true,
            trigger_payload: json!({ "pr": { "number": 999 } }),
            ..CreateFlowRunInput::default()
        })
        .await
        .expect("dry run only");
    assert!(
        store
            .get_last_real_trigger_event("alpha", "pr-guardian", "github.pr_event")
            .await
            .expect("query with only dry runs")
            .is_none()
    );

    // Real run on built-in `pr-guardian` (uses `github.pr_event`, unmaterialized in `flows`).
    let real_pg = store
        .create_flow_run(CreateFlowRunInput {
            flow_id: "pr-guardian".to_string(),
            project_slug: "alpha".to_string(),
            status: FlowRunState::Succeeded,
            is_dry_run: false,
            trigger_payload: json!({ "pr": { "number": 142, "head_sha": "abc123" } }),
            ..CreateFlowRunInput::default()
        })
        .await
        .expect("real pr-guardian run");

    // Direct lookup finds `pr-guardian`'s real event.
    let direct = store
        .get_last_real_trigger_event("alpha", "pr-guardian", "github.pr_event")
        .await
        .expect("direct lookup")
        .expect("found");
    assert_eq!(direct.run_id, real_pg.id);
    assert_eq!(direct.flow_id, "pr-guardian");
    assert_eq!(direct.trigger_id, "github.pr_event");
    assert_eq!(direct.payload["pr"]["number"], json!(142));

    // Fallback lookup for a brand-new flow/draft sharing `github.pr_event` resolves `pr-guardian`'s real event!
    let fallback = store
        .get_last_real_trigger_event("alpha", "brand-new-pr-flow", "github.pr_event")
        .await
        .expect("fallback lookup")
        .expect("found via trigger_id");
    assert_eq!(fallback.run_id, real_pg.id);
    assert_eq!(fallback.flow_id, "pr-guardian");
    assert_eq!(fallback.trigger_id, "github.pr_event");

    // Different trigger_id or different project returns None.
    assert!(
        store
            .get_last_real_trigger_event("alpha", "brand-new-cron", "schedule.cron")
            .await
            .expect("other trigger")
            .is_none()
    );
    assert!(
        store
            .get_last_real_trigger_event("beta", "brand-new-pr-flow", "github.pr_event")
            .await
            .expect("other project")
            .is_none()
    );

    // Once `brand-new-pr-flow` has its own real run, direct lookup prefers its own event over fallback (and ignores newer dry runs).
    let own_real = store
        .create_flow_run(CreateFlowRunInput {
            flow_id: "brand-new-pr-flow".to_string(),
            project_slug: "alpha".to_string(),
            status: FlowRunState::Succeeded,
            is_dry_run: false,
            trigger_payload: json!({ "pr": { "number": 205 } }),
            ..CreateFlowRunInput::default()
        })
        .await
        .expect("own real run");
    store
        .create_flow_run(CreateFlowRunInput {
            flow_id: "brand-new-pr-flow".to_string(),
            project_slug: "alpha".to_string(),
            status: FlowRunState::Simulated,
            is_dry_run: true,
            trigger_payload: json!({ "pr": { "number": 9999 } }),
            ..CreateFlowRunInput::default()
        })
        .await
        .expect("newer dry run");

    let own = store
        .get_last_real_trigger_event("alpha", "brand-new-pr-flow", "github.pr_event")
        .await
        .expect("own lookup")
        .expect("found own");
    assert_eq!(own.run_id, own_real.id);
    assert_eq!(own.payload["pr"]["number"], json!(205));
}

#[tokio::test]
async fn append_flow_step_trace_redacts_secrets_appends_array_and_emits_sse() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let mut events = store.subscribe();

    let run = store
        .create_flow_run(CreateFlowRunInput {
            flow_id: "pr-guardian".to_string(),
            project_slug: "alpha".to_string(),
            status: FlowRunState::Running,
            is_dry_run: false,
            ..CreateFlowRunInput::default()
        })
        .await
        .expect("create run");

    // Missing run returns NotFound.
    assert!(matches!(
        store
            .append_flow_step_trace("frun-missing", "review", json!({ "kind": "info" }))
            .await,
        Err(BridgeError::NotFound(_))
    ));

    // Streaming before a step event row exists still succeeds and broadcasts redacted SSE event.
    let gh_token = ["gh", "p_q7Zt2LmX9vKc4RwB8nYp5HsD3fGj6TaE1uWo"].concat();
    store
        .append_flow_step_trace(
            &run.id,
            "review",
            json!({
                "kind": "tool_call",
                "summary": format!("Pre-step check with {gh_token}"),
            }),
        )
        .await
        .expect("pre-step trace");

    // Append active step event (`trace: None`), then stream two live entries.
    store
        .append_flow_step_event(AppendFlowStepEventInput {
            run_id: run.id.clone(),
            seq: None,
            step_id: "review".to_string(),
            block_id: "agent.review_diff".to_string(),
            state: StepState::Running,
            attempt: 1,
            trace: None,
            ..AppendFlowStepEventInput::default()
        })
        .await
        .expect("append running step event");

    store
        .append_flow_step_trace(
            &run.id,
            "review",
            json!({
                "kind": "schema_validation",
                "summary": "Missing required output key 'verdict'",
                "api_key": "secret-agent-key-99999",
            }),
        )
        .await
        .expect("append validation trace");

    store
        .append_flow_step_trace(
            &run.id,
            "review",
            json!({
                "kind": "schema_retry",
                "attempt": 2,
                "summary": format!("Repair attempt passed (saw {gh_token})"),
            }),
        )
        .await
        .expect("append retry trace");

    let detail = store
        .get_flow_run_with_events(&run.id)
        .await
        .expect("get run with events")
        .expect("exists");
    assert_eq!(detail.events.len(), 1);
    let trace_arr = detail.events[0]
        .trace
        .as_ref()
        .and_then(serde_json::Value::as_array)
        .expect("trace is array");
    assert_eq!(trace_arr.len(), 2);
    assert_eq!(trace_arr[0]["kind"], json!("schema_validation"));
    assert_eq!(trace_arr[0]["api_key"], json!("***"));
    assert_eq!(trace_arr[1]["kind"], json!("schema_retry"));
    assert_eq!(trace_arr[1]["attempt"], json!(2));
    assert!(
        !trace_arr[1]["summary"]
            .as_str()
            .unwrap()
            .contains(&gh_token)
    );
    assert!(
        detail.events[0]
            .redacted_secrets
            .contains(&"api_key".to_string())
    );

    // Verify all 3 HubEvent::FlowStepTraceAppended events were emitted without leaking secrets.
    let mut trace_events = Vec::new();
    while let Ok(ev) = events.try_recv() {
        if let HubEvent::FlowStepTraceAppended {
            project_slug,
            flow_id,
            run_id,
            step_id,
            entry,
        } = ev
        {
            assert_eq!(project_slug, "alpha");
            assert_eq!(flow_id, "pr-guardian");
            assert_eq!(run_id, run.id);
            assert_eq!(step_id, "review");
            let serialized = serde_json::to_string(&entry).expect("serialize entry");
            assert!(!serialized.contains(&gh_token));
            assert!(!serialized.contains("secret-agent-key-99999"));
            trace_events.push(entry);
        }
    }
    assert_eq!(trace_events.len(), 3);
}

#[tokio::test]
async fn fix_proposals_crud_secret_redaction_filtering_and_sse() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let mut events = store.subscribe();

    let gh_token = ["gh", "p_q7Zt2LmX9vKc4RwB8nYp5HsD3fGj6TaE1uWo"].concat();
    let api_secret = ["sk-", "ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789"].concat();

    let created = store
        .create_flow_fix_proposal(CreateFlowFixProposalInput {
            id: None,
            project_slug: "Alpha".to_string(),
            flow_id: "pr-guardian".to_string(),
            run_id: "frun-failed-1".to_string(),
            thread_id: Some("thread-debug-1".to_string()),
            failed_step_id: Some("step_notify".to_string()),
            title: format!("Guard webhook secret ({gh_token})"),
            diagnosis: format!("Request failed with leaked {api_secret}"),
            ops: vec![FlowPatchOp::UpdateStep {
                step_id: "step_notify".to_string(),
                name: Some("Notify Slack Safely".to_string()),
                inputs: Some(BTreeMap::from([
                    (
                        "webhook_secret".to_string(),
                        json!("{{secrets.SLACK_WEBHOOK}}"),
                    ),
                    ("api_key".to_string(), json!("hardcoded-raw-key-123")),
                ])),
                retry_policy: None,
                dry_run_override: None,
                when: None,
            }],
            created_by: "claude-dev".to_string(),
        })
        .await
        .expect("create proposal");
    assert!(created.id.starts_with("fprop-"));
    assert_eq!(created.project_slug, "alpha");
    assert_eq!(created.status, FlowFixProposalStatus::Proposed);
    assert!(!created.title.contains(&gh_token));
    assert!(!created.diagnosis.contains(&api_secret));
    let serialized = serde_json::to_string(&created).expect("serialize proposal");
    assert!(!serialized.contains(&gh_token));
    assert!(!serialized.contains(&api_secret));
    assert!(!serialized.contains("hardcoded-raw-key-123"));
    assert!(
        serialized.contains("{{secrets.SLACK_WEBHOOK}}"),
        "template secret reference must be preserved in patch ops"
    );

    // Duplicate explicit ID returns Conflict.
    assert!(matches!(
        store
            .create_flow_fix_proposal(CreateFlowFixProposalInput {
                id: Some(created.id.clone()),
                project_slug: "alpha".to_string(),
                flow_id: "pr-guardian".to_string(),
                run_id: "frun-failed-1".to_string(),
                title: "Duplicate".to_string(),
                ..CreateFlowFixProposalInput::default()
            })
            .await,
        Err(BridgeError::Conflict(_))
    ));

    // Create a second proposal on another run + another project to verify filters & isolation.
    let second = store
        .create_flow_fix_proposal(CreateFlowFixProposalInput {
            id: None,
            project_slug: "alpha".to_string(),
            flow_id: "daily-health".to_string(),
            run_id: "frun-failed-2".to_string(),
            title: "Increase timeout".to_string(),
            created_by: "claude-dev".to_string(),
            ..CreateFlowFixProposalInput::default()
        })
        .await
        .expect("create second proposal");
    store
        .create_flow_fix_proposal(CreateFlowFixProposalInput {
            id: None,
            project_slug: "beta".to_string(),
            flow_id: "pr-guardian".to_string(),
            run_id: "frun-beta-1".to_string(),
            title: "Beta proposal".to_string(),
            created_by: "claude-dev".to_string(),
            ..CreateFlowFixProposalInput::default()
        })
        .await
        .expect("create beta proposal");

    assert_eq!(
        store
            .get_flow_fix_proposal(&created.id)
            .await
            .expect("get proposal")
            .expect("exists")
            .id,
        created.id
    );
    assert_eq!(
        store
            .list_flow_fix_proposals("alpha", None, None)
            .await
            .expect("list all alpha")
            .len(),
        2
    );
    let by_flow = store
        .list_flow_fix_proposals("alpha", Some("daily-health"), None)
        .await
        .expect("list by flow");
    assert_eq!(by_flow.len(), 1);
    assert_eq!(by_flow[0].id, second.id);

    let by_run = store
        .list_flow_fix_proposals("alpha", None, Some("frun-failed-1"))
        .await
        .expect("list by run");
    assert_eq!(by_run.len(), 1);
    assert_eq!(by_run[0].id, created.id);

    // Update proposal through DryRunPassed -> Applied with secret redaction on summary.
    let dry_passed = store
        .update_flow_fix_proposal(
            &created.id,
            UpdateFlowFixProposalInput {
                status: Some(FlowFixProposalStatus::DryRunPassed),
                dry_run_id: Some(Some("frun-dry-77".to_string())),
                dry_run_summary: Some(Some(format!("Passed dry run (scrub {gh_token})"))),
                applied_run_id: None,
            },
        )
        .await
        .expect("update dry_run_passed");
    assert_eq!(dry_passed.status, FlowFixProposalStatus::DryRunPassed);
    assert_eq!(dry_passed.dry_run_id.as_deref(), Some("frun-dry-77"));
    assert!(
        !dry_passed
            .dry_run_summary
            .as_deref()
            .unwrap_or_default()
            .contains(&gh_token)
    );

    let applied = store
        .update_flow_fix_proposal(
            &created.id,
            UpdateFlowFixProposalInput {
                status: Some(FlowFixProposalStatus::Applied),
                dry_run_id: None,
                dry_run_summary: None,
                applied_run_id: Some(Some("frun-replay-88".to_string())),
            },
        )
        .await
        .expect("update applied");
    assert_eq!(applied.status, FlowFixProposalStatus::Applied);
    assert_eq!(applied.dry_run_id.as_deref(), Some("frun-dry-77"));
    assert_eq!(applied.applied_run_id.as_deref(), Some("frun-replay-88"));

    assert!(matches!(
        store
            .update_flow_fix_proposal("fprop-missing", UpdateFlowFixProposalInput::default())
            .await,
        Err(BridgeError::NotFound(_))
    ));

    // Confirm HubEvent::FlowFixProposalUpdated emitted on creates and updates.
    let mut proposal_events = 0usize;
    while let Ok(ev) = events.try_recv() {
        if matches!(ev, HubEvent::FlowFixProposalUpdated(_)) {
            proposal_events += 1;
        }
    }
    assert!(proposal_events >= 5);
}

#[tokio::test]
async fn flow_fixtures_crud_redaction_and_project_isolation() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let gh_token = ["gh", "p_q7Zt2LmX9vKc4RwB8nYp5HsD3fGj6TaE1uWo"].concat();

    let first = store
        .create_flow_fixture(CreateFlowFixtureInput {
            id: None,
            project_slug: "Alpha".to_string(),
            flow_id: "pr-guardian".to_string(),
            name: "PR #412 Rust lint failure".to_string(),
            description: format!("Captured with {gh_token}"),
            source_run_id: Some("frun-real-412".to_string()),
            trigger_id: "github.pr_event".to_string(),
            trigger_payload: json!({
                "pr": { "number": 412, "head_sha": "abc123" },
                "webhook_secret": "raw-webhook-secret-999",
                "note": format!("token {gh_token}"),
            }),
            expected_status: FlowRunState::Succeeded,
            created_by: "zane".to_string(),
        })
        .await
        .expect("create fixture 1");
    assert!(first.id.starts_with("ffix-"));
    assert_eq!(first.project_slug, "alpha");
    assert_eq!(first.source_run_id.as_deref(), Some("frun-real-412"));
    assert_eq!(first.expected_status, FlowRunState::Succeeded);
    assert_eq!(first.trigger_payload["webhook_secret"], json!("***"));
    assert!(!first.description.contains(&gh_token));
    assert!(
        !first.trigger_payload["note"]
            .as_str()
            .unwrap()
            .contains(&gh_token)
    );

    let second = store
        .create_flow_fixture(CreateFlowFixtureInput {
            id: None,
            project_slug: "alpha".to_string(),
            flow_id: "pr-guardian".to_string(),
            name: "PR #413 expected fail".to_string(),
            trigger_id: "github.pr_event".to_string(),
            trigger_payload: json!({ "pr": { "number": 413 } }),
            expected_status: FlowRunState::Failed,
            created_by: "zane".to_string(),
            ..CreateFlowFixtureInput::default()
        })
        .await
        .expect("create fixture 2");

    // Different project and different flow stay isolated.
    store
        .create_flow_fixture(CreateFlowFixtureInput {
            id: None,
            project_slug: "beta".to_string(),
            flow_id: "pr-guardian".to_string(),
            name: "Beta PR".to_string(),
            trigger_id: "github.pr_event".to_string(),
            trigger_payload: json!({ "pr": { "number": 1 } }),
            expected_status: FlowRunState::Succeeded,
            created_by: "zane".to_string(),
            ..CreateFlowFixtureInput::default()
        })
        .await
        .expect("create beta fixture");

    let listed = store
        .list_flow_fixtures("alpha", "pr-guardian")
        .await
        .expect("list alpha fixtures");
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].id, second.id);
    assert_eq!(listed[1].id, first.id);

    assert_eq!(
        store
            .get_flow_fixture(&first.id)
            .await
            .expect("get fixture")
            .expect("exists")
            .name,
        "PR #412 Rust lint failure"
    );

    assert!(
        store
            .delete_flow_fixture(&first.id)
            .await
            .expect("delete fixture")
    );
    assert!(
        !store
            .delete_flow_fixture(&first.id)
            .await
            .expect("second delete false")
    );
    assert!(
        store
            .get_flow_fixture(&first.id)
            .await
            .expect("get deleted fixture")
            .is_none()
    );
    assert_eq!(
        store
            .list_flow_fixtures("alpha", "pr-guardian")
            .await
            .expect("list after delete")
            .len(),
        1
    );
}

#[tokio::test]
async fn block_execution_samples_and_nested_child_flow_runs() {
    let store = SqliteStore::open_in_memory().expect("open store");

    // 1. Seed real succeeded, failed, dry-run, other-block, and other-project step events.
    let real_run_1 = store
        .create_flow_run(CreateFlowRunInput {
            flow_id: "pr-guardian".to_string(),
            project_slug: "alpha".to_string(),
            status: FlowRunState::Succeeded,
            is_dry_run: false,
            started_by: "zane".to_string(),
            ..CreateFlowRunInput::default()
        })
        .await
        .expect("real run 1");
    let real_run_2 = store
        .create_flow_run(CreateFlowRunInput {
            flow_id: "pr-guardian".to_string(),
            project_slug: "alpha".to_string(),
            status: FlowRunState::Succeeded,
            is_dry_run: false,
            started_by: "zane".to_string(),
            ..CreateFlowRunInput::default()
        })
        .await
        .expect("real run 2");
    let dry_run = store
        .create_flow_run(CreateFlowRunInput {
            flow_id: "pr-guardian".to_string(),
            project_slug: "alpha".to_string(),
            status: FlowRunState::Simulated,
            is_dry_run: true,
            started_by: "zane".to_string(),
            ..CreateFlowRunInput::default()
        })
        .await
        .expect("dry run");
    let beta_run = store
        .create_flow_run(CreateFlowRunInput {
            flow_id: "pr-guardian".to_string(),
            project_slug: "beta".to_string(),
            status: FlowRunState::Succeeded,
            is_dry_run: false,
            started_by: "zane".to_string(),
            ..CreateFlowRunInput::default()
        })
        .await
        .expect("beta run");

    store
        .append_flow_step_event(AppendFlowStepEventInput {
            run_id: real_run_1.id.clone(),
            step_id: "classify".to_string(),
            block_id: "custom.flake_check".to_string(),
            state: StepState::Succeeded,
            resolved_inputs: Some(
                json!({ "trace_log": "timeout in test A", "api_key": "secret-1" }),
            ),
            output: Some(json!({ "verdict": "flaky" })),
            duration_ms: Some(1200),
            tokens_used: 400,
            cost_usd: 0.004,
            ..AppendFlowStepEventInput::default()
        })
        .await
        .expect("sample 1");

    // Failed execution and other block should be ignored.
    store
        .append_flow_step_event(AppendFlowStepEventInput {
            run_id: real_run_1.id.clone(),
            step_id: "classify_fail".to_string(),
            block_id: "custom.flake_check".to_string(),
            state: StepState::Failed,
            resolved_inputs: Some(json!({ "trace_log": "boom" })),
            output: Some(json!({ "verdict": "error" })),
            ..AppendFlowStepEventInput::default()
        })
        .await
        .expect("failed event");
    store
        .append_flow_step_event(AppendFlowStepEventInput {
            run_id: real_run_1.id.clone(),
            step_id: "other_step".to_string(),
            block_id: "http.request".to_string(),
            state: StepState::Succeeded,
            output: Some(json!({ "status": 200 })),
            ..AppendFlowStepEventInput::default()
        })
        .await
        .expect("other block event");

    // Dry run and other project should be ignored.
    store
        .append_flow_step_event(AppendFlowStepEventInput {
            run_id: dry_run.id.clone(),
            step_id: "classify".to_string(),
            block_id: "custom.flake_check".to_string(),
            state: StepState::Succeeded,
            output: Some(json!({ "verdict": "mock" })),
            ..AppendFlowStepEventInput::default()
        })
        .await
        .expect("dry run event");
    store
        .append_flow_step_event(AppendFlowStepEventInput {
            run_id: beta_run.id.clone(),
            step_id: "classify".to_string(),
            block_id: "custom.flake_check".to_string(),
            state: StepState::Succeeded,
            output: Some(json!({ "verdict": "beta" })),
            ..AppendFlowStepEventInput::default()
        })
        .await
        .expect("beta event");

    store
        .append_flow_step_event(AppendFlowStepEventInput {
            run_id: real_run_2.id.clone(),
            step_id: "classify".to_string(),
            block_id: "custom.flake_check".to_string(),
            state: StepState::Succeeded,
            resolved_inputs: Some(json!({ "trace_log": "clean pass" })),
            output: Some(json!({ "verdict": "clean" })),
            duration_ms: Some(800),
            tokens_used: 300,
            cost_usd: 0.002,
            ..AppendFlowStepEventInput::default()
        })
        .await
        .expect("sample 2");

    let samples = store
        .list_block_execution_samples("alpha", "custom.flake_check", 10)
        .await
        .expect("list samples");
    assert_eq!(samples.len(), 2);
    assert_eq!(samples[0].run_id, real_run_2.id);
    assert_eq!(samples[0].output, json!({ "verdict": "clean" }));
    assert_eq!(samples[0].duration_ms, Some(800));
    assert_eq!(samples[0].tokens_used, 300);
    assert_eq!(samples[1].run_id, real_run_1.id);
    assert_eq!(samples[1].resolved_inputs["api_key"], json!("***"));
    assert_eq!(samples[1].output, json!({ "verdict": "flaky" }));

    assert_eq!(
        store
            .list_block_execution_samples("alpha", "custom.flake_check", 1)
            .await
            .expect("limit 1")
            .len(),
        1
    );
    assert_eq!(
        store
            .list_block_execution_samples("alpha", "custom.flake_check", 0)
            .await
            .expect("limit 0"),
        Vec::new()
    );

    // 2. Nested child flow runs + `child_run_id` persistence/hydration on `logic.call_flow` steps.
    let child_1 = store
        .create_flow_run(CreateFlowRunInput {
            flow_id: "auto-verify-prs".to_string(),
            project_slug: "alpha".to_string(),
            status: FlowRunState::Succeeded,
            is_dry_run: false,
            parent_run_id: Some(real_run_1.id.clone()),
            started_by: "zane".to_string(),
            ..CreateFlowRunInput::default()
        })
        .await
        .expect("child run 1");
    let child_2 = store
        .create_flow_run(CreateFlowRunInput {
            flow_id: "daily-health".to_string(),
            project_slug: "alpha".to_string(),
            status: FlowRunState::Succeeded,
            is_dry_run: false,
            parent_run_id: Some(real_run_1.id.clone()),
            started_by: "zane".to_string(),
            ..CreateFlowRunInput::default()
        })
        .await
        .expect("child run 2");

    let call_ev = store
        .append_flow_step_event(AppendFlowStepEventInput {
            run_id: real_run_1.id.clone(),
            step_id: "call_verify".to_string(),
            block_id: "logic.call_flow".to_string(),
            state: StepState::Succeeded,
            output: Some(json!({ "child_status": "succeeded" })),
            child_run_id: Some(child_1.id.clone()),
            ..AppendFlowStepEventInput::default()
        })
        .await
        .expect("append call_flow step");
    assert_eq!(call_ev.child_run_id.as_deref(), Some(child_1.id.as_str()));

    let parent_detail = store
        .get_flow_run_with_events(&real_run_1.id)
        .await
        .expect("get parent detail")
        .expect("exists");
    let hydrated_call = parent_detail
        .events
        .iter()
        .find(|ev| ev.step_id == "call_verify")
        .expect("call_verify event");
    assert_eq!(
        hydrated_call.child_run_id.as_deref(),
        Some(child_1.id.as_str())
    );

    let children = store
        .list_child_flow_runs(&real_run_1.id)
        .await
        .expect("list child runs");
    assert_eq!(children.len(), 2);
    assert_eq!(children[0].id, child_1.id);
    assert_eq!(children[1].id, child_2.id);
    assert_eq!(
        store
            .list_child_flow_runs(&real_run_2.id)
            .await
            .expect("no children"),
        Vec::new()
    );
}
