//! Integration tests for `SQLite`-backed context hook settings and run traces on [`SqliteStore`].

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::fs;
use std::path::PathBuf;

use bridge_core::{
    BridgeError, BridgeStore, HookPhase, HookRunStatus, HookTraceItem, MAX_HOOK_CHAR_BUDGET,
    MAX_HOOK_TIMEOUT_MS, MAX_HOOK_TRACE_ITEMS, MAX_RUN_HOOK_TRACES_PER_PROJECT,
    MIN_HOOK_TIMEOUT_MS, RecordHookTrace, UpdateProjectHookSetting,
};
use bridge_store::SqliteStore;
use rusqlite::Connection;
use uuid::Uuid;

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("bridge-context-hooks-{label}-{}", Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn mk_trace(
    project_slug: &str,
    run_id: &str,
    hook_id: &str,
    phase: HookPhase,
    status: HookRunStatus,
) -> RecordHookTrace {
    RecordHookTrace {
        project_slug: project_slug.to_string(),
        run_id: run_id.to_string(),
        hook_id: hook_id.to_string(),
        phase,
        status,
        duration_ms: 12,
        cache_hit: false,
        chars_injected: 256,
        items: vec![HookTraceItem {
            item_id: "mem-1".to_string(),
            title: "Use deterministic ordering".to_string(),
            kind: "pinned".to_string(),
            score: None,
            reason: "pinned".to_string(),
        }],
        note: None,
    }
}

#[tokio::test]
async fn schema_creates_context_hook_tables_and_indexes_idempotently() {
    let dir = TempDir::new("schema");
    let db_path = dir.0.join("bridge.db");

    {
        let _s1 = SqliteStore::open(&db_path).expect("open first time");
    }
    {
        let _s2 = SqliteStore::open(&db_path).expect("reopen idempotently");
    }

    let conn = Connection::open(&db_path).expect("open raw sqlite");
    for table in ["project_hook_settings", "run_hook_traces"] {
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
        "idx_run_hook_traces_run",
        "idx_run_hook_traces_project_created",
        "idx_run_hook_traces_dedup",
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
}

#[tokio::test]
async fn hook_settings_upsert_tri_state_clear_and_delete() {
    let store = SqliteStore::open_in_memory().expect("open store");

    assert_eq!(
        store
            .list_project_hook_settings("alpha")
            .await
            .expect("list empty"),
        Vec::new()
    );

    // Upsert initial setting with overrides (normalizing case on project_slug and hook_id).
    let created = store
        .upsert_project_hook_setting(
            "Alpha",
            "Memory.Recall",
            UpdateProjectHookSetting {
                enabled: Some(false),
                priority_override: Some(Some(25)),
                timeout_ms_override: Some(Some(1_500)),
                char_budget_override: Some(Some(6_000)),
            },
        )
        .await
        .expect("upsert initial");
    assert_eq!(created.project_slug, "alpha");
    assert_eq!(created.hook_id, "memory.recall");
    assert!(!created.enabled);
    assert_eq!(created.priority_override, Some(25));
    assert_eq!(created.timeout_ms_override, Some(1_500));
    assert_eq!(created.char_budget_override, Some(6_000));
    assert_ne!(created.updated_at, "");

    // Partial update: toggle enabled=true and clear ONLY timeout_ms_override via Some(None).
    let updated = store
        .upsert_project_hook_setting(
            "alpha",
            "memory.recall",
            UpdateProjectHookSetting {
                enabled: Some(true),
                priority_override: None,
                timeout_ms_override: Some(None),
                char_budget_override: None,
            },
        )
        .await
        .expect("partial tri-state update");
    assert!(updated.enabled);
    assert_eq!(updated.priority_override, Some(25));
    assert_eq!(updated.timeout_ms_override, None);
    assert_eq!(updated.char_budget_override, Some(6_000));

    // Add a second hook setting to verify deterministic ascending ordering by hook_id.
    store
        .upsert_project_hook_setting(
            "alpha",
            "checkpoint.auto",
            UpdateProjectHookSetting {
                enabled: Some(true),
                priority_override: Some(Some(200)),
                timeout_ms_override: None,
                char_budget_override: None,
            },
        )
        .await
        .expect("upsert second");

    let listed = store
        .list_project_hook_settings("alpha")
        .await
        .expect("list sorted");
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].hook_id, "checkpoint.auto");
    assert_eq!(listed[1].hook_id, "memory.recall");

    // Delete returns true once, then false on repeat.
    assert!(
        store
            .delete_project_hook_setting("alpha", "memory.recall")
            .await
            .expect("delete existing")
    );
    assert!(
        !store
            .delete_project_hook_setting("alpha", "memory.recall")
            .await
            .expect("delete missing")
    );

    let remaining = store
        .list_project_hook_settings("alpha")
        .await
        .expect("list remaining");
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].hook_id, "checkpoint.auto");
}

#[tokio::test]
async fn hook_settings_rejects_invalid_inputs_without_mutation() {
    let store = SqliteStore::open_in_memory().expect("open store");
    store
        .upsert_project_hook_setting(
            "alpha",
            "memory.recall",
            UpdateProjectHookSetting {
                enabled: Some(true),
                priority_override: Some(Some(42)),
                ..Default::default()
            },
        )
        .await
        .expect("seed valid setting");

    assert!(matches!(
        store
            .upsert_project_hook_setting("alpha", "bad/hook", UpdateProjectHookSetting::default())
            .await,
        Err(BridgeError::InvalidInput(_))
    ));
    assert!(matches!(
        store
            .upsert_project_hook_setting(
                "alpha",
                "memory.recall",
                UpdateProjectHookSetting {
                    timeout_ms_override: Some(Some(MIN_HOOK_TIMEOUT_MS - 1)),
                    ..Default::default()
                },
            )
            .await,
        Err(BridgeError::InvalidInput(_))
    ));
    assert!(matches!(
        store
            .upsert_project_hook_setting(
                "alpha",
                "memory.recall",
                UpdateProjectHookSetting {
                    timeout_ms_override: Some(Some(MAX_HOOK_TIMEOUT_MS + 1)),
                    ..Default::default()
                },
            )
            .await,
        Err(BridgeError::InvalidInput(_))
    ));
    assert!(matches!(
        store
            .upsert_project_hook_setting(
                "alpha",
                "memory.recall",
                UpdateProjectHookSetting {
                    char_budget_override: Some(Some(0)),
                    ..Default::default()
                },
            )
            .await,
        Err(BridgeError::InvalidInput(_))
    ));
    assert!(matches!(
        store
            .upsert_project_hook_setting(
                "alpha",
                "memory.recall",
                UpdateProjectHookSetting {
                    char_budget_override: Some(Some(MAX_HOOK_CHAR_BUDGET + 1)),
                    ..Default::default()
                },
            )
            .await,
        Err(BridgeError::InvalidInput(_))
    ));

    let intact = store
        .list_project_hook_settings("alpha")
        .await
        .expect("list intact");
    assert_eq!(intact.len(), 1);
    assert_eq!(intact[0].priority_override, Some(42));
}

#[tokio::test]
async fn hook_settings_and_traces_enforce_strict_cross_project_isolation() {
    let store = SqliteStore::open_in_memory().expect("open store");

    store
        .upsert_project_hook_setting(
            "alpha",
            "memory.recall",
            UpdateProjectHookSetting {
                enabled: Some(false),
                priority_override: Some(Some(10)),
                ..Default::default()
            },
        )
        .await
        .expect("alpha setting");
    store
        .upsert_project_hook_setting(
            "beta",
            "memory.recall",
            UpdateProjectHookSetting {
                enabled: Some(true),
                priority_override: Some(Some(90)),
                ..Default::default()
            },
        )
        .await
        .expect("beta setting");

    // Deleting in beta must not affect alpha.
    assert!(
        store
            .delete_project_hook_setting("beta", "memory.recall")
            .await
            .expect("delete beta")
    );
    assert_eq!(
        store
            .list_project_hook_settings("beta")
            .await
            .expect("list beta"),
        Vec::new()
    );
    let alpha_settings = store
        .list_project_hook_settings("alpha")
        .await
        .expect("list alpha");
    assert_eq!(alpha_settings.len(), 1);
    assert!(!alpha_settings[0].enabled);
    assert_eq!(alpha_settings[0].priority_override, Some(10));

    // Recording a trace under beta with the same run_id/hook_id/phase must never overwrite alpha's row.
    let alpha_t = store
        .record_hook_traces(&[mk_trace(
            "alpha",
            "run-shared",
            "memory.recall",
            HookPhase::PreTurn,
            HookRunStatus::Ok,
        )])
        .await
        .expect("record alpha trace");
    let beta_t = store
        .record_hook_traces(&[mk_trace(
            "beta",
            "run-shared",
            "memory.recall",
            HookPhase::PreTurn,
            HookRunStatus::TimedOut,
        )])
        .await
        .expect("record beta trace");

    assert_ne!(alpha_t[0].id, beta_t[0].id);
    let listed = store
        .list_run_hook_traces("run-shared")
        .await
        .expect("list shared run");
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].project_slug, "alpha");
    assert_eq!(listed[0].status, HookRunStatus::Ok);
    assert_eq!(listed[1].project_slug, "beta");
    assert_eq!(listed[1].status, HookRunStatus::TimedOut);
}

#[tokio::test]
async fn record_hook_traces_deduplicates_on_cold_retries_and_preserves_distinct_phases() {
    let store = SqliteStore::open_in_memory().expect("open store");

    let initial = store
        .record_hook_traces(&[
            mk_trace(
                "alpha",
                "run-42",
                "memory.recall",
                HookPhase::PreTurn,
                HookRunStatus::TimedOut,
            ),
            mk_trace(
                "alpha",
                "run-42",
                "memory.recall",
                HookPhase::PostTurn,
                HookRunStatus::Skipped,
            ),
        ])
        .await
        .expect("initial record");
    assert_eq!(initial.len(), 2);
    let pre_id = initial[0].id.clone();
    let post_id = initial[1].id.clone();
    assert_ne!(pre_id, post_id);

    // Cold retry of the same (run_id, hook_id, phase=PreTurn) updates in place without duplicating.
    let mut retry = mk_trace(
        "alpha",
        "run-42",
        "memory.recall",
        HookPhase::PreTurn,
        HookRunStatus::Ok,
    );
    retry.duration_ms = 5;
    retry.cache_hit = true;
    retry.chars_injected = 1_024;
    retry.note = Some("succeeded on retry".to_string());

    // Duplicate within the same batch also collapses to one updated row.
    let mut retry_second = retry.clone();
    retry_second.duration_ms = 3;
    retry_second.chars_injected = 900;

    let retried = store
        .record_hook_traces(&[retry, retry_second])
        .await
        .expect("retry record");
    assert_eq!(retried.len(), 1);
    assert_eq!(retried[0].id, pre_id);
    assert_eq!(retried[0].status, HookRunStatus::Ok);
    assert_eq!(retried[0].duration_ms, 3);
    assert!(retried[0].cache_hit);
    assert_eq!(retried[0].chars_injected, 900);

    let traces = store
        .list_run_hook_traces("run-42")
        .await
        .expect("list run-42");
    assert_eq!(traces.len(), 2);
    let pre = traces
        .iter()
        .find(|t| t.phase == HookPhase::PreTurn)
        .expect("pre_turn trace");
    let post = traces
        .iter()
        .find(|t| t.phase == HookPhase::PostTurn)
        .expect("post_turn trace");
    assert_eq!(pre.id, pre_id);
    assert_eq!(pre.status, HookRunStatus::Ok);
    assert_eq!(pre.duration_ms, 3);
    assert_eq!(pre.note.as_deref(), Some("succeeded on retry"));
    assert_eq!(post.id, post_id);
    assert_eq!(post.status, HookRunStatus::Skipped);
}

#[tokio::test]
async fn record_hook_traces_scrubs_secrets_and_caps_trace_items_atomically() {
    let dir = TempDir::new("redaction");
    let db_path = dir.0.join("bridge.db");
    let store = SqliteStore::open(&db_path).expect("open store");

    let secret_gh = "ghp_AbCdEfGhIjKlMnOpQrStUvWxYz0123456789";
    let secret_sk = "sk-ant-api03-secretvalue1234567890ABCDEF";

    // Build 70 items (> MAX_HOOK_TRACE_ITEMS = 64) with embedded secrets.
    let mut items = Vec::new();
    for i in 0..(MAX_HOOK_TRACE_ITEMS + 6) {
        items.push(HookTraceItem {
            item_id: format!("item-{i}"),
            title: format!("Token rule {secret_gh}"),
            kind: "ambient".to_string(),
            score: Some(0.85),
            reason: format!("matched Authorization: Bearer {secret_sk}"),
        });
    }

    let entry = RecordHookTrace {
        project_slug: "alpha".to_string(),
        run_id: "run-secret".to_string(),
        hook_id: "memory.recall".to_string(),
        phase: HookPhase::PreTurn,
        status: HookRunStatus::Error,
        duration_ms: 44,
        cache_hit: false,
        chars_injected: 0,
        items,
        note: Some(format!(
            "upstream failed with API_KEY={secret_sk} and {secret_gh}"
        )),
    };

    let saved = store
        .record_hook_traces(&[entry])
        .await
        .expect("record trace with secrets");
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].items.len(), MAX_HOOK_TRACE_ITEMS);

    let note = saved[0].note.as_deref().expect("note present");
    assert!(
        !note.contains(secret_gh),
        "raw ghp token leaked in note: {note}"
    );
    assert!(
        !note.contains(secret_sk),
        "raw sk token leaked in note: {note}"
    );
    assert!(note.contains("***"));

    for item in &saved[0].items {
        assert!(
            !item.title.contains(secret_gh),
            "raw token leaked in item.title"
        );
        assert!(
            !item.reason.contains(secret_sk),
            "raw token leaked in item.reason"
        );
    }

    // Verify raw SQLite storage has zero unredacted secret bytes.
    let conn = Connection::open(&db_path).expect("open raw db");
    let (raw_items, raw_note): (String, String) = conn
        .query_row(
            "SELECT items_json, COALESCE(note, '') FROM run_hook_traces WHERE run_id = 'run-secret'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("query raw row");
    assert!(!raw_items.contains(secret_gh));
    assert!(!raw_items.contains(secret_sk));
    assert!(!raw_note.contains(secret_gh));
    assert!(!raw_note.contains(secret_sk));

    // Non-finite score rejects the entire batch atomically.
    let mut bad = mk_trace(
        "alpha",
        "run-bad-score",
        "memory.recall",
        HookPhase::PreTurn,
        HookRunStatus::Ok,
    );
    bad.items[0].score = Some(f64::NAN);
    assert!(matches!(
        store
            .record_hook_traces(&[
                mk_trace(
                    "alpha",
                    "run-atomic-rollback",
                    "memory.recall",
                    HookPhase::PreTurn,
                    HookRunStatus::Ok,
                ),
                bad,
            ])
            .await,
        Err(BridgeError::InvalidInput(_))
    ));
    assert_eq!(
        store
            .list_run_hook_traces("run-atomic-rollback")
            .await
            .expect("verify rollback"),
        Vec::new()
    );
}

#[tokio::test]
async fn record_hook_traces_prunes_per_project_beyond_retention_limit_atomically() {
    let dir = TempDir::new("prune");
    let db_path = dir.0.join("bridge.db");
    let store = SqliteStore::open(&db_path).expect("open store");

    // Seed 5 traces in project beta that must remain untouched when alpha prunes.
    let beta_entries: Vec<RecordHookTrace> = (0..5)
        .map(|i| {
            mk_trace(
                "beta",
                &format!("beta-run-{i}"),
                "memory.recall",
                HookPhase::PreTurn,
                HookRunStatus::Ok,
            )
        })
        .collect();
    store
        .record_hook_traces(&beta_entries)
        .await
        .expect("seed beta");

    // Insert MAX_RUN_HOOK_TRACES_PER_PROJECT + 15 traces into project alpha in one transaction.
    let total_alpha = MAX_RUN_HOOK_TRACES_PER_PROJECT + 15;
    let alpha_entries: Vec<RecordHookTrace> = (0..total_alpha)
        .map(|i| RecordHookTrace {
            project_slug: "alpha".to_string(),
            run_id: format!("alpha-run-{i:05}"),
            hook_id: "memory.recall".to_string(),
            phase: HookPhase::PreTurn,
            status: HookRunStatus::Ok,
            duration_ms: 1,
            cache_hit: false,
            chars_injected: 10,
            items: Vec::new(),
            note: None,
        })
        .collect();

    store
        .record_hook_traces(&alpha_entries)
        .await
        .expect("record alpha batch exceeding retention");

    let conn = Connection::open(&db_path).expect("open raw sqlite");
    let alpha_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM run_hook_traces WHERE project_slug = 'alpha'",
            [],
            |row| row.get(0),
        )
        .expect("count alpha");
    let beta_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM run_hook_traces WHERE project_slug = 'beta'",
            [],
            |row| row.get(0),
        )
        .expect("count beta");

    assert_eq!(
        usize::try_from(alpha_count).unwrap(),
        MAX_RUN_HOOK_TRACES_PER_PROJECT
    );
    assert_eq!(beta_count, 5);

    // Oldest 15 runs were pruned; newest runs remain queryable.
    assert_eq!(
        store
            .list_run_hook_traces("alpha-run-00000")
            .await
            .expect("oldest pruned"),
        Vec::new()
    );
    assert_eq!(
        store
            .list_run_hook_traces("alpha-run-00014")
            .await
            .expect("15th oldest pruned"),
        Vec::new()
    );
    assert_eq!(
        store
            .list_run_hook_traces("alpha-run-00015")
            .await
            .expect("first retained")
            .len(),
        1
    );
    assert_eq!(
        store
            .list_run_hook_traces(&format!("alpha-run-{:05}", total_alpha - 1))
            .await
            .expect("newest retained")
            .len(),
        1
    );
}
