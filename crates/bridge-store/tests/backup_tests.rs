//! Tests for WAL-safe `snapshot_database` (`VACUUM INTO`), secret scrubbing, and `verify_backup_database`.

use std::error::Error;
use std::fs;
use std::path::PathBuf;

use bridge_core::{
    AgentRole, BridgeError, BridgeStore, ChatSearchQuery, CreateAttachment, CreateItem,
    CreateThread, CreateToken, ItemKind, MessageSource, PostMessage, Priority, SearchScope,
    UpsertProject,
};
use bridge_store::{
    SqliteStore, ensure_database_not_in_use, snapshot_database, sqlite_sidecar_path,
    verify_backup_database,
};
use rusqlite::Connection;
use uuid::Uuid;

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Result<Self, Box<dyn Error>> {
        let path =
            std::env::temp_dir().join(format!("bridge-backup-store-{label}-{}", Uuid::new_v4()));
        fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn snapshot_captures_uncheckpointed_wal_writes_and_excludes_uncommitted()
-> Result<(), Box<dyn Error>> {
    let dir = TempDir::new("wal")?;
    let db_path = dir.0.join("bridge.db");
    let store = SqliteStore::open(&db_path)?;

    let secret_token = "SUPER_SECRET_WEBHOOK_TOKEN_987654";
    store
        .upsert_project(UpsertProject {
            slug: "alpha".to_string(),
            name: "Alpha".to_string(),
            repo: Some("acme/alpha".to_string()),
            default_branch: None,
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: Some("123456".to_string()),
            discord_webhook_url: Some(format!(
                "https://discord.com/api/webhooks/111222333/{secret_token}"
            )),
        })
        .await?;

    let token = store
        .create_token(CreateToken {
            name: "agent".to_string(),
            agent_id: "bot".to_string(),
            role: AgentRole::Agent,
            model: None,
        })
        .await?;

    store
        .create_item(CreateItem {
            project_slug: "alpha".to_string(),
            external_id: None,
            title: "Committed item".to_string(),
            kind: ItemKind::Task,
            status: None,
            priority: Priority::P1,
            description: String::new(),
            author_id: "bot".to_string(),
            author_model: None,
            pr_number: None,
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
        })
        .await?;

    store
        .post_message(PostMessage {
            project_slug: "alpha".to_string(),
            channel: "general".to_string(),
            author_id: "bot".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Agent),
            body: "hello from wal".to_string(),
            mentions: vec![],
            source: MessageSource::Mcp,
            external_ref: None,
        })
        .await?;

    let disk_att = store
        .create_attachment(CreateAttachment {
            project_slug: "alpha".to_string(),
            uploader_id: "bot".to_string(),
            filename: "note.txt".to_string(),
            content_type: "text/plain".to_string(),
            data: b"attachment-payload".to_vec(),
        })
        .await?;

    // Also add a legacy inline attachment (blob_path IS NULL) to confirm both modes round-trip.
    let seed_conn = Connection::open(&db_path)?;
    seed_conn.execute(
        "INSERT INTO attachments (id, project_slug, uploader_id, filename, content_type, size_bytes, data, created_at, blob_path)
         VALUES ('inline-1', 'alpha', 'bot', 'inline.txt', 'text/plain', 12, ?1, '2026-01-01T00:00:00Z', NULL)",
        [b"inline-bytes".as_slice()],
    )?;
    drop(seed_conn);

    // Hold an open uncommitted transaction while snapshotting (live WAL mode).
    let mut writer = Connection::open(&db_path)?;
    let tx = writer.transaction()?;
    tx.execute(
        "INSERT INTO projects (id, slug, name, default_branch, goal, codepaths_json, conventions, created_at)
         VALUES ('u1', 'uncommitted', 'Uncommitted', 'main', '', '[]', '', '2026-01-01T00:00:00Z')",
        [],
    )?;

    // Snapshot into a path containing a space and a single quote to verify bound VACUUM INTO.
    let snap_dir = dir.0.join("it's a snap");
    fs::create_dir_all(&snap_dir)?;
    let snap_path = snap_dir.join("bridge.db");
    let summary = snapshot_database(&db_path, &snap_path)?;

    tx.rollback()?;
    drop(writer);

    assert_eq!(summary.counts.projects, 1);
    assert_eq!(summary.counts.work_items, 1);
    assert_eq!(summary.counts.messages, 1);
    assert_eq!(summary.counts.api_tokens, 1);
    assert_eq!(summary.counts.attachments, 2);
    assert_eq!(summary.inline_attachment_count, 1);
    assert_eq!(summary.disk_attachments.len(), 1);
    assert_eq!(summary.disk_attachments[0].blob_path, disk_att.id);
    assert_eq!(summary.disk_attachments[0].size_bytes, 18);
    assert_eq!(summary.cleared_discord_webhooks, vec!["alpha".to_string()]);

    // Snapshot must be self-contained with zero sidecars and zero webhook secret bytes anywhere.
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(!sqlite_sidecar_path(&snap_path, suffix).exists());
    }
    let raw_bytes = fs::read(&snap_path)?;
    assert!(
        !raw_bytes
            .windows(secret_token.len())
            .any(|w| w == secret_token.as_bytes()),
        "discord webhook secret leaked into snapshot bytes"
    );
    assert!(
        !raw_bytes
            .windows(token.plaintext.len())
            .any(|w| w == token.plaintext.as_bytes()),
        "plaintext bearer token must never appear in snapshot"
    );

    // Snapshot must be in non-WAL rollback mode (header bytes 18 and 19 equal 1).
    assert_eq!(raw_bytes[18], 1);
    assert_eq!(raw_bytes[19], 1);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&snap_path)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "expected 0600 on snapshot DB, got {mode:o}");
    }

    // Live DB must remain untouched (webhook still configured).
    let live_proj = store.get_project("alpha").await?.expect("alpha exists");
    assert!(live_proj.discord_webhook_url.is_some());

    // Read-only verification accepts the snapshot and matches counts.
    let verified = verify_backup_database(&snap_path)?;
    assert_eq!(verified.counts, summary.counts);
    assert_eq!(verified.cleared_discord_webhooks, Vec::<String>::new());

    // Opening the snapshot as a SqliteStore still authenticates the original token.
    let restored_store = SqliteStore::open(&snap_path)?;
    let auth = restored_store
        .authenticate_token(&token.plaintext)
        .await?
        .expect("token still valid after snapshot");
    assert_eq!(auth.agent_id, "bot");
    assert_eq!(
        restored_store
            .get_project("alpha")
            .await?
            .expect("alpha")
            .discord_webhook_url,
        None
    );
    assert_eq!(
        restored_store.get_attachment("inline-1").await?.data,
        b"inline-bytes"
    );

    Ok(())
}

#[test]
fn snapshot_and_verify_reject_invalid_databases() -> Result<(), Box<dyn Error>> {
    let dir = TempDir::new("reject")?;

    // Missing source DB is never created.
    let missing = dir.0.join("missing.db");
    assert!(snapshot_database(&missing, &dir.0.join("out.db")).is_err());
    assert!(!missing.exists());

    // Non-Bridge SQLite DB is rejected.
    let foreign = dir.0.join("foreign.db");
    let foreign_conn = Connection::open(&foreign)?;
    foreign_conn.execute_batch("CREATE TABLE unrelated (id INTEGER PRIMARY KEY);")?;
    drop(foreign_conn);
    assert!(snapshot_database(&foreign, &dir.0.join("foreign-out.db")).is_err());
    assert!(verify_backup_database(&foreign).is_err());

    // Valid snapshot copied for tampering checks.
    let src = dir.0.join("live.db");
    let _store = SqliteStore::open(&src)?;
    let snap = dir.0.join("snap.db");
    snapshot_database(&src, &snap)?;

    // Reject WAL-mode DB during verify.
    let wal_copy = dir.0.join("wal.db");
    fs::copy(&snap, &wal_copy)?;
    let wal_conn = Connection::open(&wal_copy)?;
    wal_conn.execute_batch("PRAGMA journal_mode = WAL;")?;
    drop(wal_conn);
    assert!(verify_backup_database(&wal_copy).is_err());

    // Reject leftover sidecar file.
    let with_sidecar = dir.0.join("sidecar.db");
    fs::copy(&snap, &with_sidecar)?;
    fs::write(sqlite_sidecar_path(&with_sidecar, "-wal"), b"stale")?;
    assert!(verify_backup_database(&with_sidecar).is_err());

    // Reject unredacted discord_webhook_url in backup DB.
    let leaky = dir.0.join("leaky.db");
    fs::copy(&snap, &leaky)?;
    let leaky_conn = Connection::open(&leaky)?;
    leaky_conn.execute(
        "INSERT INTO projects (id, slug, name, default_branch, goal, codepaths_json, conventions, discord_webhook_url, created_at)
         VALUES ('p1', 'proj', 'Proj', 'main', '', '[]', '', 'https://discord.com/api/webhooks/1/secret', '2026-01-01T00:00:00Z')",
        [],
    )?;
    drop(leaky_conn);
    assert!(verify_backup_database(&leaky).is_err());

    // Reject broken foreign key in backup DB.
    let bad_fk = dir.0.join("bad-fk.db");
    fs::copy(&snap, &bad_fk)?;
    let fk_conn = Connection::open(&bad_fk)?;
    fk_conn.execute_batch(
        "PRAGMA foreign_keys = OFF;
         INSERT INTO reviews (id, item_id, reviewer_id, head_sha, verdict, summary, created_at)
         VALUES ('r1', 'missing-item', 'bot', 'abc', 'approved', 'ok', '2026-01-01T00:00:00Z');",
    )?;
    drop(fk_conn);
    assert!(verify_backup_database(&bad_fk).is_err());

    // Reject path-traversal blob_path in attachments table.
    let bad_blob = dir.0.join("bad-blob.db");
    fs::copy(&snap, &bad_blob)?;
    let blob_conn = Connection::open(&bad_blob)?;
    blob_conn.execute(
        "INSERT INTO attachments (id, project_slug, uploader_id, filename, content_type, size_bytes, data, created_at, blob_path)
         VALUES ('a1', 'proj', 'bot', 'evil.txt', 'text/plain', 5, X'', '2026-01-01T00:00:00Z', '../secret')",
        [],
    )?;
    drop(blob_conn);
    assert!(verify_backup_database(&bad_blob).is_err());

    // Reject duplicate blob_path rows.
    let dup_blob = dir.0.join("dup-blob.db");
    fs::copy(&snap, &dup_blob)?;
    let dup_conn = Connection::open(&dup_blob)?;
    dup_conn.execute_batch(
        "INSERT INTO attachments (id, project_slug, uploader_id, filename, content_type, size_bytes, data, created_at, blob_path)
         VALUES ('a1', 'proj', 'bot', 'one.txt', 'text/plain', 5, X'', '2026-01-01T00:00:00Z', 'same-id'),
                ('a2', 'proj', 'bot', 'two.txt', 'text/plain', 5, X'', '2026-01-01T00:00:00Z', 'same-id');",
    )?;
    drop(dup_conn);
    assert!(verify_backup_database(&dup_blob).is_err());

    // Reject non-SQLite garbage file.
    let garbage = dir.0.join("garbage.db");
    fs::write(&garbage, b"not a sqlite database file at all")?;
    assert!(verify_backup_database(&garbage).is_err());

    // Reject symlink to valid snapshot.
    #[cfg(unix)]
    {
        let link = dir.0.join("link.db");
        std::os::unix::fs::symlink(&snap, &link)?;
        assert!(verify_backup_database(&link).is_err());
    }

    Ok(())
}

#[tokio::test]
async fn ensure_database_not_in_use_blocks_open_store_and_allows_closed_or_corrupt()
-> Result<(), Box<dyn Error>> {
    let dir = TempDir::new("in-use")?;
    let db_path = dir.0.join("bridge.db");

    // Missing target DB is not in use and must not be created.
    ensure_database_not_in_use(&db_path)?;
    assert!(!db_path.exists());

    // An idle open SqliteStore holds WAL locks and must be refused with Conflict.
    let store = SqliteStore::open(&db_path)?;
    let err = ensure_database_not_in_use(&db_path).expect_err("open store must be detected");
    assert!(
        matches!(err, BridgeError::Conflict(_)),
        "expected Conflict when store is open, got: {err:?}"
    );

    // Once the store is closed, the guard succeeds and releases its own lock on return.
    drop(store);
    ensure_database_not_in_use(&db_path)?;
    ensure_database_not_in_use(&db_path)?;

    // A corrupt/non-SQLite target file must still be replaceable during disaster recovery.
    let corrupt = dir.0.join("corrupt.db");
    fs::write(&corrupt, b"not a valid sqlite header")?;
    ensure_database_not_in_use(&corrupt)?;

    // A corrupt file with a SQLite magic header (triggering NotADatabase/DatabaseCorrupt) is also allowed.
    let corrupt_sqlite = dir.0.join("corrupt-sqlite.db");
    let mut bad_header = b"SQLite format 3\0".to_vec();
    bad_header.extend_from_slice(&[0xff_u8; 200]);
    fs::write(&corrupt_sqlite, &bad_header)?;
    ensure_database_not_in_use(&corrupt_sqlite)?;

    Ok(())
}

#[tokio::test]
async fn snapshot_preserves_thread_search_after_thread_deletion() -> Result<(), Box<dyn Error>> {
    let dir = TempDir::new("threads-fts")?;
    let db_path = dir.0.join("bridge.db");
    let store = SqliteStore::open(&db_path)?;

    store
        .upsert_project(UpsertProject {
            slug: "alpha".to_string(),
            name: "Alpha".to_string(),
            repo: None,
            default_branch: None,
            goal: None,
            codepaths: None,
            conventions: None,
            discord_channel_id: None,
            // Include a webhook URL so snapshot_database runs both VACUUM INTO and the scrub VACUUM.
            discord_webhook_url: Some(
                "https://discord.com/api/webhooks/111/secret-to-scrub".to_string(),
            ),
        })
        .await?;

    let deleted = store
        .create_thread(CreateThread {
            project_slug: "alpha".to_string(),
            title: "Ephemeral thread alpha".to_string(),
            body: "ephemeral-deleted-keyword".to_string(),
            category: Some("general".to_string()),
            author_id: "bot".to_string(),
            author_model: None,
            tags: vec![],
            pinned: false,
        })
        .await?;

    let kept = store
        .create_thread(CreateThread {
            project_slug: "alpha".to_string(),
            title: "Surviving thread beta".to_string(),
            body: "surviving-fts-keyword".to_string(),
            category: Some("general".to_string()),
            author_id: "bot".to_string(),
            author_model: None,
            tags: vec!["ops".to_string()],
            pinned: false,
        })
        .await?;

    // Delete the first thread to create a rowid gap before VACUUM INTO + post-scrub VACUUM.
    store.delete_thread(&deleted.id).await?;

    let snap_path = dir.0.join("snapshot.db");
    let summary = snapshot_database(&db_path, &snap_path)?;
    assert_eq!(summary.counts.forum_threads, 1);
    assert_eq!(summary.cleared_discord_webhooks, vec!["alpha".to_string()]);
    drop(store);

    // Check FTS5 external-content consistency directly on the snapshot.
    let fts_conn = Connection::open(&snap_path)?;
    fts_conn.execute_batch("INSERT INTO threads_fts(threads_fts) VALUES('integrity-check');")?;
    drop(fts_conn);

    // Reopen as SqliteStore and confirm thread search returns the surviving thread only.
    let restored = SqliteStore::open(&snap_path)?;
    let kept_hits = restored
        .search_chat(ChatSearchQuery {
            project_slug: Some("alpha".to_string()),
            query: "surviving-fts-keyword".to_string(),
            scope: SearchScope::Threads,
            limit: 10,
        })
        .await?;
    assert_eq!(kept_hits.len(), 1);
    assert_eq!(kept_hits[0].thread_id.as_deref(), Some(kept.id.as_str()));

    let deleted_hits = restored
        .search_chat(ChatSearchQuery {
            project_slug: Some("alpha".to_string()),
            query: "ephemeral-deleted-keyword".to_string(),
            scope: SearchScope::Threads,
            limit: 10,
        })
        .await?;
    assert_eq!(deleted_hits, Vec::new());

    Ok(())
}
