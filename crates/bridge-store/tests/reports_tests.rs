//! Store tests for daily report settings, report indexing, merge times, and goal turn windows.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use bridge_core::{
    AgentRole, BridgeStore, ClaimDispatch, CompleteDispatchRun, CreateItem, CreateVerificationRun,
    DispatchRunState, FileKind, ItemKind, ItemStatus, MessageSource, PermissionProfile,
    PostMessage, Priority, ProjectFilesQuery, SaveDailyReport, SessionState, UpdateItem,
    UpdateReportSettings, UpsertProject, VerificationState,
};
use bridge_store::SqliteStore;
use rusqlite::Connection;
use std::path::PathBuf;
use uuid::Uuid;

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("bridge-{prefix}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn project(slug: &str) -> UpsertProject {
    UpsertProject {
        slug: slug.to_string(),
        name: slug.to_uppercase(),
        repo: None,
        default_branch: None,
        goal: None,
        codepaths: None,
        conventions: None,
        discord_channel_id: None,
        discord_webhook_url: None,
    }
}

fn save_input(slug: &str, date: &str, markdown: &str, regenerate: bool) -> SaveDailyReport {
    SaveDailyReport {
        project_slug: slug.to_string(),
        report_date: date.to_string(),
        window_start: "2026-12-28T08:00:00.000Z".to_string(),
        window_end: "2026-12-29T08:00:00.000Z".to_string(),
        summary: "1 PR merged".to_string(),
        markdown: markdown.to_string(),
        channel: "ops".to_string(),
        generated_by: "bridge".to_string(),
        includes_private_activity: true,
        regenerate,
    }
}

#[tokio::test]
async fn report_settings_default_patch_validate_and_clear_time_utc() {
    let store = SqliteStore::open_in_memory().unwrap();
    store.upsert_project(project("alpha")).await.unwrap();

    let defaults = store.get_report_settings("alpha").await.unwrap();
    assert!(defaults.enabled);
    assert_eq!(defaults.time_utc, None);
    assert_eq!(defaults.channel, "general");

    let updated = store
        .update_report_settings(
            "ALPHA",
            UpdateReportSettings {
                enabled: Some(false),
                time_utc: Some(Some("08:30".to_string())),
                channel: Some("#Ops-1".to_string()),
            },
        )
        .await
        .unwrap();
    assert!(!updated.enabled);
    assert_eq!(updated.time_utc.as_deref(), Some("08:30"));
    assert_eq!(updated.channel, "ops-1");

    // Omitting `time_utc` keeps it; explicit `null` clears back to hub default.
    let toggled = store
        .update_report_settings(
            "alpha",
            UpdateReportSettings {
                enabled: Some(true),
                ..UpdateReportSettings::default()
            },
        )
        .await
        .unwrap();
    assert!(toggled.enabled);
    assert_eq!(toggled.time_utc.as_deref(), Some("08:30"));
    assert_eq!(toggled.channel, "ops-1");

    let cleared = store
        .update_report_settings(
            "alpha",
            UpdateReportSettings {
                time_utc: Some(None),
                ..UpdateReportSettings::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(cleared.time_utc, None);
    assert_eq!(cleared.channel, "ops-1");

    for bad_time in ["24:00", "8:00", "12:60"] {
        assert!(
            store
                .update_report_settings(
                    "alpha",
                    UpdateReportSettings {
                        time_utc: Some(Some(bad_time.to_string())),
                        ..UpdateReportSettings::default()
                    },
                )
                .await
                .is_err(),
            "{bad_time}"
        );
    }
    for bad_channel in ["thread:abc", "item:123", "bad channel"] {
        assert!(
            store
                .update_report_settings(
                    "alpha",
                    UpdateReportSettings {
                        channel: Some(bad_channel.to_string()),
                        ..UpdateReportSettings::default()
                    },
                )
                .await
                .is_err(),
            "{bad_channel}"
        );
    }
}

#[tokio::test]
async fn reports_are_idempotent_until_regenerated_and_track_unannounced_rows() {
    let dir = TempDir::new("reports-test");
    let db_path = dir.path().join("bridge.db");
    let store = SqliteStore::open(&db_path).unwrap();
    store.upsert_project(project("alpha")).await.unwrap();

    let (first, created) = store
        .save_daily_report(save_input("alpha", "2026-12-29", "# v1\n", false))
        .await
        .unwrap();
    assert!(created);
    assert_eq!(first.revision, 1);
    assert_eq!(first.filename, "daily-report-2026-12-29.md");
    assert_eq!(first.channel, "ops");
    assert_eq!(first.message_seq, None);

    // Without regenerate, the existing report is returned and no new attachment is created.
    let (same, created) = store
        .save_daily_report(save_input("alpha", "2026-12-29", "# ignored\n", false))
        .await
        .unwrap();
    assert!(!created);
    assert_eq!(same.attachment_id, first.attachment_id);

    let pending = store.list_unannounced_daily_reports().await.unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].attachment_id, first.attachment_id);

    // Regenerating bumps revision, points the index to `-r2.md`, and preserves `-r1` bytes.
    let (second, created) = store
        .save_daily_report(save_input("alpha", "2026-12-29", "# v2\n", true))
        .await
        .unwrap();
    assert!(created);
    assert_eq!(second.revision, 2);
    assert_eq!(second.filename, "daily-report-2026-12-29-r2.md");
    assert_ne!(second.attachment_id, first.attachment_id);
    assert_eq!(
        store
            .get_attachment(&first.attachment_id)
            .await
            .unwrap()
            .data,
        b"# v1\n"
    );
    assert_eq!(
        store
            .get_attachment(&second.attachment_id)
            .await
            .unwrap()
            .data,
        b"# v2\n"
    );

    store
        .set_daily_report_message(&second.attachment_id, 42)
        .await
        .unwrap();
    assert_eq!(store.list_unannounced_daily_reports().await.unwrap(), []);
    let listed = store.list_daily_reports("alpha", 10).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].message_seq, Some(42));
}

#[tokio::test]
async fn deleted_attachment_preserves_index_row_and_revision_sequence() {
    let dir = TempDir::new("reports-deleted-att");
    let db_path = dir.path().join("bridge.db");
    let store = SqliteStore::open(&db_path).unwrap();
    store.upsert_project(project("alpha")).await.unwrap();

    let (first, _) = store
        .save_daily_report(save_input("alpha", "2026-12-29", "# v1\n", false))
        .await
        .unwrap();
    let (second, _) = store
        .save_daily_report(save_input("alpha", "2026-12-29", "# v2\n", true))
        .await
        .unwrap();
    assert_eq!(second.revision, 2);

    // Deleting the attachment hides it from live listings and unannounced retries, but the index
    // row stays so the day is not treated as missing or reset back to revision 1.
    store
        .delete_attachment(&second.attachment_id)
        .await
        .unwrap();
    assert_eq!(store.list_daily_reports("alpha", 10).await.unwrap(), []);
    assert_eq!(store.list_unannounced_daily_reports().await.unwrap(), []);

    let indexed = store
        .get_daily_report("alpha", "2026-12-29")
        .await
        .unwrap()
        .expect("index row kept");
    assert_eq!(indexed.revision, 2);
    assert_eq!(indexed.filename, "daily-report-2026-12-29-r2.md");
    assert_eq!(indexed.attachment_id, second.attachment_id);

    let prev = store
        .get_daily_report_before("alpha", "2026-12-30")
        .await
        .unwrap()
        .expect("prev index row kept");
    assert_eq!(prev.report_date, "2026-12-29");
    assert_eq!(prev.window_end, second.window_end);

    // Non-regenerate save must still return the existing row instead of inserting a new rev 1.
    let (same, created) = store
        .save_daily_report(save_input("alpha", "2026-12-29", "# dup\n", false))
        .await
        .unwrap();
    assert!(!created);
    assert_eq!(same.attachment_id, second.attachment_id);
    assert_ne!(same.attachment_id, first.attachment_id);

    // Regenerating must continue from revision 2 -> 3.
    let (third, created) = store
        .save_daily_report(save_input("alpha", "2026-12-29", "# v3\n", true))
        .await
        .unwrap();
    assert!(created);
    assert_eq!(third.revision, 3);
    assert_eq!(third.filename, "daily-report-2026-12-29-r3.md");
}

#[tokio::test]
async fn pre_migration_daily_reports_default_to_private_activity() {
    let dir = TempDir::new("reports-migrate");
    let db_path = dir.path().join("bridge.db");
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE daily_reports (
                project_slug TEXT NOT NULL,
                report_date TEXT NOT NULL,
                revision INTEGER NOT NULL DEFAULT 1,
                attachment_id TEXT NOT NULL,
                summary TEXT NOT NULL,
                window_start TEXT NOT NULL,
                window_end TEXT NOT NULL,
                channel TEXT NOT NULL DEFAULT 'general',
                message_seq INTEGER,
                generated_by TEXT NOT NULL,
                created_at TEXT NOT NULL,
                PRIMARY KEY (project_slug, report_date)
            );
            INSERT INTO daily_reports VALUES (
                'alpha', '2026-12-28', 1, 'att-old', '3 agent turns (1 failed)',
                '2026-12-27T07:00:00Z', '2026-12-28T07:00:00Z', 'general', 9,
                'bridge', '2026-12-28T07:00:00Z'
            );",
        )
        .unwrap();
    }

    let store = SqliteStore::open(&db_path).unwrap();
    let migrated = store
        .get_daily_report("alpha", "2026-12-28")
        .await
        .unwrap()
        .expect("migrated row");
    assert!(migrated.includes_private_activity);
}

fn pr_item(slug: &str, title: &str, pr_number: u64) -> CreateItem {
    CreateItem {
        project_slug: slug.to_string(),
        external_id: None,
        title: title.to_string(),
        kind: ItemKind::Pr,
        status: Some(ItemStatus::InReview),
        priority: Priority::P2,
        description: String::new(),
        author_id: "zane".to_string(),
        author_model: None,
        pr_number: Some(pr_number),
        pr_url: None,
        branch: None,
        head_sha: None,
        checks_status: None,
        is_draft: false,
        is_fork: false,
        parent_id: None,
        blocked_by: vec![],
        acceptance_criteria: vec![],
        external_readonly: false,
        needs_human: false,
        milestone_id: None,
        from_github_sync: false,
        allow_checks_event: false,
    }
}

#[tokio::test]
async fn item_merge_times_keep_first_merge_and_ignore_later_edits_or_reopens() {
    let dir = TempDir::new("reports-test");
    let db_path = dir.path().join("bridge.db");
    let store = SqliteStore::open(&db_path).unwrap();
    store.upsert_project(project("alpha")).await.unwrap();

    let pr = store
        .create_item(pr_item("alpha", "Ship feature", 12))
        .await
        .unwrap();
    let merged = store
        .update_item(
            &pr.id,
            UpdateItem {
                status: Some(ItemStatus::Merged),
                from_github_sync: true,
                ..UpdateItem::default()
            },
        )
        .await
        .unwrap();

    let conn = Connection::open(&db_path).unwrap();
    conn.execute(
        "UPDATE item_merge_times SET merged_at = '2026-12-20T10:00:00.000Z' WHERE item_id = ?1",
        [&pr.id],
    )
    .unwrap();
    drop(conn);

    // Editing the merged item moves updated_at forward, not merged_at.
    store
        .update_item(
            &pr.id,
            UpdateItem {
                title: Some("Ship feature (edited)".to_string()),
                ..UpdateItem::default()
            },
        )
        .await
        .unwrap();
    let merged_between =
        |s: &'static str, u: &'static str| store.list_items_merged_between("alpha", s, u);
    let old = merged_between("2026-12-20T00:00:00.000Z", "2026-12-21T00:00:00.000Z")
        .await
        .unwrap();
    assert_eq!(old.len(), 1);
    assert_eq!(old[0].id, merged.id);
    assert_eq!(
        merged_between("2026-12-21T00:00:00.000Z", "2030-01-01T00:00:00.000Z")
            .await
            .unwrap(),
        []
    );

    // Reopening excludes the item from merged queries while preserving first merge time.
    let reopen = UpdateItem {
        status: Some(ItemStatus::InProgress),
        ..UpdateItem::default()
    };
    store.update_item(&pr.id, reopen).await.unwrap();
    assert_eq!(
        merged_between("2026-12-20T00:00:00.000Z", "2026-12-21T00:00:00.000Z")
            .await
            .unwrap(),
        []
    );
    let remerge = UpdateItem {
        status: Some(ItemStatus::Merged),
        from_github_sync: true,
        ..UpdateItem::default()
    };
    store.update_item(&pr.id, remerge).await.unwrap();
    let still_old = merged_between("2026-12-20T00:00:00.000Z", "2026-12-21T00:00:00.000Z")
        .await
        .unwrap();
    assert_eq!(still_old.len(), 1);

    // Deleting a work item cascades its merge-time row.
    store.delete_item(&pr.id).await.unwrap();
    let conn = Connection::open(&db_path).unwrap();
    let count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM item_merge_times WHERE item_id = ?1",
            [&pr.id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn count_goal_turns_between_bounds_window_and_excludes_queued_and_retired() {
    let dir = TempDir::new("reports-test");
    let db_path = dir.path().join("bridge.db");
    let store = SqliteStore::open(&db_path).unwrap();
    store.upsert_project(project("alpha")).await.unwrap();

    let mut run_ids = Vec::new();
    for trigger_seq in 1..=4 {
        let claim = store
            .claim_dispatch(ClaimDispatch {
                agent_id: "opus-mac".to_string(),
                project_slug: "alpha".to_string(),
                scope_key: "item:goal-1".to_string(),
                reply_channel: "general".to_string(),
                runtime: "mock".to_string(),
                cwd: "/tmp/alpha".to_string(),
                worktree_branch: None,
                permission_profile: PermissionProfile::ReadReviewReply,
                preassigned_session_id: None,
                trigger_seq,
                trigger_source: MessageSource::Web,
                trigger_author_id: "zane".to_string(),
                trigger_author_role: Some(AgentRole::Admin),
                coalesced_seqs: vec![],
                worker_id: "test".to_string(),
                force_rotate: false,
                streams_events: false,
            })
            .await
            .unwrap();
        let run = claim.run.unwrap();
        store
            .complete_dispatch_run(CompleteDispatchRun {
                run_id: run.id.clone(),
                run_state: DispatchRunState::Succeeded,
                session_state: SessionState::Idle,
                session_id: None,
                clear_session_id: false,
                last_dispatched_seq: None,
                human_triggered: true,
                summary: None,
                error: None,
                expected_agent_id: None,
                expected_worker_id: None,
                worktree_branch: None,
                usage: None,
            })
            .await
            .unwrap();
        run_ids.push(run.id);
    }

    let conn = Connection::open(&db_path).unwrap();
    // Inside window, counted.
    conn.execute(
        "UPDATE dispatch_runs SET started_at = '2026-12-28T10:00:00.000Z', state = 'succeeded' WHERE id = ?1",
        [&run_ids[0]],
    )
    .unwrap();
    // At exact upper bound (exclusive), excluded.
    conn.execute(
        "UPDATE dispatch_runs SET started_at = '2026-12-29T08:00:00.000Z', state = 'succeeded' WHERE id = ?1",
        [&run_ids[1]],
    )
    .unwrap();
    // Queued inside window, excluded.
    conn.execute(
        "UPDATE dispatch_runs SET started_at = '2026-12-28T11:00:00.000Z', state = 'queued' WHERE id = ?1",
        [&run_ids[2]],
    )
    .unwrap();
    // Retired inside window, excluded.
    conn.execute(
        "UPDATE dispatch_runs SET started_at = '2026-12-28T12:00:00.000Z', state = 'retired' WHERE id = ?1",
        [&run_ids[3]],
    )
    .unwrap();
    drop(conn);

    // Sanity check: verification creation works cleanly with the new store methods.
    let vrun = store
        .create_verification_run(CreateVerificationRun {
            project_slug: "alpha".to_string(),
            sha: "0123456789abcdef0123456789abcdef01234567".to_string(),
            suite: "rust".to_string(),
            command: vec!["cargo".to_string(), "test".to_string()],
            required: true,
            requested_by: "zane".to_string(),
        })
        .await
        .unwrap();
    assert_eq!(vrun.state, VerificationState::Queued);

    let counted = store
        .count_goal_turns_between(
            "alpha",
            vec!["item:goal-1".to_string()],
            "2026-12-28T08:00:00.000Z",
            "2026-12-29T08:00:00.000Z",
        )
        .await
        .unwrap();
    assert_eq!(counted, 1);
}

fn seed_pre_migration_attachments_db(db_path: &std::path::Path) {
    let conn = Connection::open(db_path).unwrap();
    conn.execute_batch(
        "CREATE TABLE attachments (
            id TEXT PRIMARY KEY NOT NULL,
            project_slug TEXT NOT NULL,
            uploader_id TEXT NOT NULL,
            filename TEXT NOT NULL,
            content_type TEXT NOT NULL,
            size_bytes INTEGER NOT NULL,
            data BLOB NOT NULL,
            created_at TEXT NOT NULL,
            archived_at TEXT,
            blob_path TEXT
        );
        CREATE TABLE daily_reports (
            project_slug TEXT NOT NULL,
            report_date TEXT NOT NULL,
            revision INTEGER NOT NULL DEFAULT 1,
            attachment_id TEXT NOT NULL,
            summary TEXT NOT NULL,
            window_start TEXT NOT NULL,
            window_end TEXT NOT NULL,
            channel TEXT NOT NULL DEFAULT 'general',
            message_seq INTEGER,
            generated_by TEXT NOT NULL,
            includes_private_activity INTEGER NOT NULL DEFAULT 1,
            created_at TEXT NOT NULL,
            PRIMARY KEY (project_slug, report_date)
        );
        -- Pre-upgrade PR #106 report not indexed in daily_reports.
        INSERT INTO attachments VALUES (
            'att-pr106', 'alpha', 'bridge', 'daily-report-2026-12-20.md',
            'text/markdown', 10, X'23207072313036', '2026-12-20T07:00:00Z', NULL, NULL
        );
        -- Case-variant pre-upgrade report uploaded by Bridge.
        INSERT INTO attachments VALUES (
            'att-pr106-case', 'alpha', 'Bridge', 'Daily-Report-2026-12-19.md',
            'text/markdown', 10, X'232063617365', '2026-12-19T07:00:00Z', NULL, NULL
        );
        -- Archived pre-upgrade report.
        INSERT INTO attachments VALUES (
            'att-pr106-archived', 'alpha', 'bridge', 'daily-report-2026-12-18.md',
            'text/markdown', 10, X'232061726368', '2026-12-18T07:00:00Z',
            '2026-12-19T00:00:00Z', NULL
        );
        -- Superseded r1 no longer pointed to by daily_reports.
        INSERT INTO attachments VALUES (
            'att-superseded-r1', 'alpha', 'bridge', 'daily-report-2026-12-28.md',
            'text/markdown', 10, X'23207231', '2026-12-28T07:00:00Z', NULL, NULL
        );
        -- Current r2 indexed as Viewer-safe.
        INSERT INTO attachments VALUES (
            'att-safe-r2', 'alpha', 'bridge', 'daily-report-2026-12-28-r2.md',
            'text/markdown', 10, X'23207232', '2026-12-28T08:00:00Z', NULL, NULL
        );
        INSERT INTO daily_reports VALUES (
            'alpha', '2026-12-28', 2, 'att-safe-r2', '1 PR merged',
            '2026-12-27T07:00:00Z', '2026-12-28T08:00:00Z', 'general', 2,
            'zane', 0, '2026-12-28T08:00:00Z'
        );
        -- Indexed private report with non-report filename.
        INSERT INTO attachments VALUES (
            'att-indexed-private', 'alpha', 'opus-mac', 'custom.md',
            'text/markdown', 10, X'232070726976', '2026-12-27T07:00:00Z', NULL, NULL
        );
        INSERT INTO daily_reports VALUES (
            'alpha', '2026-12-27', 1, 'att-indexed-private', '2 agent turns',
            '2026-12-26T07:00:00Z', '2026-12-27T07:00:00Z', 'general', 1,
            'bridge', 1, '2026-12-27T07:00:00Z'
        );
        -- Ordinary contributor file sharing the daily-report- prefix.
        INSERT INTO attachments VALUES (
            'att-notes', 'alpha', 'opus-mac', 'daily-report-notes.md',
            'text/markdown', 10, X'23206e6f746573', '2026-12-26T07:00:00Z', NULL, NULL
        );",
    )
    .unwrap();
}

async fn assert_backfill_flags_and_listings(store: &SqliteStore) {
    for private_id in [
        "att-pr106",
        "att-pr106-case",
        "att-pr106-archived",
        "att-superseded-r1",
        "att-indexed-private",
    ] {
        assert!(
            store
                .get_attachment(private_id)
                .await
                .unwrap()
                .meta
                .includes_private_activity,
            "{private_id}"
        );
    }
    for safe_id in ["att-safe-r2", "att-notes"] {
        assert!(
            !store
                .get_attachment(safe_id)
                .await
                .unwrap()
                .meta
                .includes_private_activity,
            "{safe_id}"
        );
    }

    // Viewer-scoped listing (default `include_private_activity: false`) hides every private file.
    let viewer_files = store
        .list_project_files(ProjectFilesQuery {
            project_slug: "alpha".to_string(),
            same_project_only: true,
            ..ProjectFilesQuery::default()
        })
        .await
        .unwrap();
    let mut viewer_ids: Vec<&str> = viewer_files.files.iter().map(|f| f.id.as_str()).collect();
    viewer_ids.sort_unstable();
    assert_eq!(viewer_ids, ["att-notes", "att-safe-r2"]);
    assert_eq!(viewer_files.total, 2);
    assert_eq!(viewer_files.counts.get(&FileKind::Document), Some(&2));
    assert_eq!(viewer_files.archived_total, 0);

    let viewer_channel_files = store
        .list_project_files(ProjectFilesQuery {
            project_slug: "alpha".to_string(),
            channel: Some("general".to_string()),
            same_project_only: true,
            ..ProjectFilesQuery::default()
        })
        .await
        .unwrap();
    let channel_ids: Vec<&str> = viewer_channel_files
        .files
        .iter()
        .map(|f| f.id.as_str())
        .collect();
    assert_eq!(channel_ids, ["att-notes"]);

    // Full listing (`include_private_activity: true`) keeps every file including archived ones.
    let owner_files = store
        .list_project_files(ProjectFilesQuery {
            project_slug: "alpha".to_string(),
            same_project_only: true,
            include_private_activity: true,
            ..ProjectFilesQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(owner_files.total, 6);
    assert_eq!(owner_files.archived_total, 1);

    // Archiving / restoring keeps `includes_private_activity` intact.
    let restored = store
        .set_attachment_archived("att-pr106-archived", false)
        .await
        .unwrap();
    assert!(restored.includes_private_activity);
}

async fn assert_regeneration_preserves_per_revision_privacy(store: &SqliteStore) {
    let (r1, created) = store
        .save_daily_report(SaveDailyReport {
            includes_private_activity: true,
            ..save_input("alpha", "2026-12-30", "# private r1\n", false)
        })
        .await
        .unwrap();
    assert!(created);
    let (r2, created) = store
        .save_daily_report(SaveDailyReport {
            includes_private_activity: false,
            ..save_input("alpha", "2026-12-30", "# safe r2\n", true)
        })
        .await
        .unwrap();
    assert!(created);
    let (r3, created) = store
        .save_daily_report(SaveDailyReport {
            includes_private_activity: true,
            ..save_input("alpha", "2026-12-30", "# private r3\n", true)
        })
        .await
        .unwrap();
    assert!(created);
    for (att_id, expected) in [
        (&r1.attachment_id, true),
        (&r2.attachment_id, false),
        (&r3.attachment_id, true),
    ] {
        assert_eq!(
            store
                .get_attachment(att_id)
                .await
                .unwrap()
                .meta
                .includes_private_activity,
            expected,
            "{att_id}"
        );
    }
}

#[tokio::test]
async fn pre_migration_attachments_backfill_private_daily_reports() {
    let dir = TempDir::new("attachments-privacy-migrate");
    let db_path = dir.path().join("bridge.db");
    seed_pre_migration_attachments_db(&db_path);

    let store = SqliteStore::open(&db_path).unwrap();
    store.upsert_project(project("alpha")).await.unwrap();
    // Link a private pre-upgrade report from #general to exercise the channel-scoped query too.
    store
        .post_message(PostMessage {
            project_slug: "alpha".to_string(),
            channel: "general".to_string(),
            author_id: "zane".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: "Old report [daily-report-2026-12-20.md](/api/attachments/att-pr106) and [daily-report-notes.md](/api/attachments/att-notes)".to_string(),
            mentions: vec![],
            source: MessageSource::Web,
            external_ref: None,
        })
        .await
        .unwrap();

    assert_backfill_flags_and_listings(&store).await;

    // Reopening an already-migrated database is idempotent and leaves safe r2 readable.
    drop(store);
    let reopened = SqliteStore::open(&db_path).unwrap();
    assert!(
        !reopened
            .get_attachment("att-safe-r2")
            .await
            .unwrap()
            .meta
            .includes_private_activity
    );
    assert!(
        reopened
            .get_attachment("att-superseded-r1")
            .await
            .unwrap()
            .meta
            .includes_private_activity
    );

    assert_regeneration_preserves_per_revision_privacy(&reopened).await;

    // Defense in depth: if `daily_reports.includes_private_activity` flips to 1 independently,
    // both `get_attachment` and `list_project_files` still withhold that attachment.
    let conn = Connection::open(&db_path).unwrap();
    conn.execute(
        "UPDATE daily_reports SET includes_private_activity = 1 WHERE attachment_id = 'att-safe-r2'",
        [],
    )
    .unwrap();
    drop(conn);
    assert!(
        reopened
            .get_attachment("att-safe-r2")
            .await
            .unwrap()
            .meta
            .includes_private_activity
    );
    let after_flip = reopened
        .list_project_files(ProjectFilesQuery {
            project_slug: "alpha".to_string(),
            same_project_only: true,
            ..ProjectFilesQuery::default()
        })
        .await
        .unwrap();
    assert!(
        after_flip.files.iter().all(|f| f.id != "att-safe-r2"),
        "{after_flip:?}"
    );
}
