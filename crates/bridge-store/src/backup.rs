//! WAL-safe `SQLite` snapshot export (`VACUUM INTO`) and read-only backup verification.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use bridge_core::{BridgeError, BridgeResult};
use rusqlite::{Connection, ErrorCode, OpenFlags};
use serde::{Deserialize, Serialize};

use crate::attachments::validate_attachment_id;
use crate::helpers::{i64_to_u64, map_sqlite_err, storage_err};

/// Core tables expected in any valid Bridge hub database.
const REQUIRED_TABLES: &[&str] = &[
    "projects",
    "work_items",
    "messages",
    "api_tokens",
    "attachments",
];

/// Sidecar suffixes that must not be present alongside a self-contained backup database.
const SQLITE_SIDECAR_SUFFIXES: &[&str] = &["-wal", "-shm", "-journal"];

const SQLITE_HEADER_MAGIC: &[u8; 16] = b"SQLite format 3\0";

/// Row counts captured in a backup manifest for human inspection and tamper checks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupTableCounts {
    /// Number of rows in `projects`.
    pub projects: u64,
    /// Number of rows in `work_items`.
    pub work_items: u64,
    /// Number of rows in `messages`.
    pub messages: u64,
    /// Number of rows in `forum_threads` (`0` if the table is absent).
    pub forum_threads: u64,
    /// Number of rows in `api_tokens` (SHA-256 hashes only; never plaintext tokens).
    pub api_tokens: u64,
    /// Total rows in `attachments` (inline + disk-backed).
    pub attachments: u64,
}

/// Reference to a disk-backed attachment blob recorded in a snapshot database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskAttachmentRef {
    /// Attachment UUID/ID.
    pub id: String,
    /// Validated filename relative to the sibling `attachments/` directory.
    pub blob_path: String,
    /// Expected payload length in bytes from `attachments.size_bytes`.
    pub size_bytes: u64,
}

/// Metadata collected from a snapshot or verified backup database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupDbSummary {
    /// Table row counts for manifest checks and CLI output.
    pub counts: BackupTableCounts,
    /// Count of attachment rows stored inline in `SQLite` (`blob_path IS NULL`).
    pub inline_attachment_count: u64,
    /// Disk-backed attachment blobs referenced by the database, sorted by `blob_path`.
    pub disk_attachments: Vec<DiskAttachmentRef>,
    /// Project slugs whose plaintext `discord_webhook_url` was scrubbed from the snapshot.
    pub cleared_discord_webhooks: Vec<String>,
}

/// Returns `true` if `id` is a safe relative attachment blob identifier.
#[must_use]
pub fn is_valid_attachment_id(id: &str) -> bool {
    validate_attachment_id(id).is_ok()
}

/// Returns the sibling `SQLite` sidecar path (`<db>-wal`, `<db>-shm`, or `<db>-journal`).
#[must_use]
pub fn sqlite_sidecar_path(db_path: &Path, suffix: &str) -> PathBuf {
    let mut os = OsString::from(db_path.as_os_str());
    os.push(suffix);
    PathBuf::from(os)
}

/// Creates a WAL-safe, self-contained snapshot of `source_db` at `dest_db` using `VACUUM INTO`.
///
/// Opens `source_db` read-only without creating missing files or running migrations, scrubs any
/// plaintext `projects.discord_webhook_url` tokens from the snapshot copy via `secure_delete` +
/// `VACUUM`, verifies integrity and foreign keys, and sets owner-only (`0600`) permissions on Unix.
///
/// # Errors
/// Returns [`BridgeError::Storage`] if `source_db` is missing or not a valid Bridge database,
/// `dest_db` already exists, `VACUUM INTO` fails, or integrity verification fails.
pub fn snapshot_database(source_db: &Path, dest_db: &Path) -> BridgeResult<BackupDbSummary> {
    if !source_db.is_file() {
        return Err(BridgeError::NotFound(format!(
            "source database '{}' does not exist or is not a file",
            source_db.display()
        )));
    }
    if fs::symlink_metadata(dest_db).is_ok() {
        return Err(BridgeError::Conflict(format!(
            "snapshot destination '{}' already exists",
            dest_db.display()
        )));
    }

    let source_flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let source_conn = Connection::open_with_flags(source_db, source_flags).map_err(|err| {
        map_sqlite_err(
            &format!("open source sqlite db '{}'", source_db.display()),
            &err,
        )
    })?;
    source_conn
        .execute_batch("PRAGMA busy_timeout = 5000;")
        .map_err(|err| map_sqlite_err("set source busy_timeout", &err))?;
    verify_required_tables(&source_conn)?;

    let dest_str = dest_db.to_str().ok_or_else(|| {
        BridgeError::InvalidInput(format!(
            "snapshot destination path '{}' is not valid UTF-8",
            dest_db.display()
        ))
    })?;
    source_conn
        .execute("VACUUM INTO ?1", [dest_str])
        .map_err(|err| map_sqlite_err("VACUUM INTO snapshot database", &err))?;
    drop(source_conn);

    set_owner_only_file(dest_db)?;

    let dest_flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let mut dest_conn = Connection::open_with_flags(dest_db, dest_flags).map_err(|err| {
        map_sqlite_err(
            &format!("open snapshot sqlite db '{}'", dest_db.display()),
            &err,
        )
    })?;
    dest_conn
        .execute_batch(
            "PRAGMA journal_mode = DELETE;
             PRAGMA secure_delete = ON;
             PRAGMA foreign_keys = ON;",
        )
        .map_err(|err| map_sqlite_err("configure snapshot pragmas", &err))?;

    let cleared_discord_webhooks = scrub_discord_webhook_urls(&mut dest_conn)?;
    rebuild_threads_fts_if_present(&dest_conn)?;
    verify_integrity_and_fks(&dest_conn)?;
    let (counts, inline_attachment_count, disk_attachments) = inspect_db_contents(&dest_conn)?;
    drop(dest_conn);

    ensure_no_sidecars(dest_db)?;
    set_owner_only_file(dest_db)?;

    Ok(BackupDbSummary {
        counts,
        inline_attachment_count,
        disk_attachments,
        cleared_discord_webhooks,
    })
}

/// Strictly verifies a backup `SQLite` database in read-only mode before restoring.
///
/// Rejects symlinks, leftover `-wal`/`-shm`/`-journal` sidecars, WAL-mode headers, missing Bridge
/// tables, integrity or foreign-key failures, unredacted `discord_webhook_url` values, and invalid
/// or duplicate attachment `blob_path` entries.
///
/// # Errors
/// Returns [`BridgeError::Storage`] if any check fails.
pub fn verify_backup_database(db_path: &Path) -> BridgeResult<BackupDbSummary> {
    let meta = fs::symlink_metadata(db_path).map_err(|err| {
        storage_err(
            &format!("inspect backup database '{}'", db_path.display()),
            err,
        )
    })?;
    if !meta.file_type().is_file() {
        return Err(BridgeError::Storage(format!(
            "backup database '{}' must be a regular file (not a symlink or directory)",
            db_path.display()
        )));
    }

    ensure_no_sidecars(db_path)?;
    verify_non_wal_sqlite_header(db_path)?;

    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(db_path, flags).map_err(|err| {
        map_sqlite_err(
            &format!("open backup sqlite db '{}'", db_path.display()),
            &err,
        )
    })?;
    verify_required_tables(&conn)?;
    verify_integrity_and_fks(&conn)?;
    ensure_no_discord_webhook_urls(&conn)?;
    let (counts, inline_attachment_count, disk_attachments) = inspect_db_contents(&conn)?;

    Ok(BackupDbSummary {
        counts,
        inline_attachment_count,
        disk_attachments,
        cleared_discord_webhooks: Vec::new(),
    })
}

/// Checks that no other process (such as a running `bridge serve` hub) holds `db_path` open.
///
/// Opens an existing file read-write without creating it and attempts to acquire an exclusive
/// `SQLite` lock (`PRAGMA locking_mode = EXCLUSIVE; BEGIN EXCLUSIVE; ROLLBACK;`) with a short
/// busy timeout, then immediately closes the connection so the caller can replace the file.
///
/// Missing paths and corrupt/non-`SQLite` files return `Ok(())` so fresh restores and recovery
/// over a damaged database remain possible.
///
/// # Errors
/// Returns [`BridgeError::Conflict`] if another connection holds `db_path` open (`SQLITE_BUSY` or
/// `SQLITE_LOCKED`), or [`BridgeError::Storage`] on unexpected `SQLite`/I/O failures.
pub fn ensure_database_not_in_use(db_path: &Path) -> BridgeResult<()> {
    match fs::metadata(db_path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(storage_err(
                &format!("inspect target database '{}'", db_path.display()),
                err,
            ));
        }
    }

    // Only open files with a SQLite 3 magic header; non-SQLite or truncated target files cannot
    // be held by a live hub and must not be opened by SQLite (which could unlink sibling sidecars
    // before restore moves them into the rollback directory).
    if !has_sqlite_header(db_path)? {
        return Ok(());
    }

    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = match Connection::open_with_flags(db_path, flags) {
        Ok(conn) => conn,
        Err(err) => return classify_target_lock_error(db_path, &err),
    };

    let result = conn.execute_batch(
        "PRAGMA busy_timeout = 200;
         PRAGMA locking_mode = EXCLUSIVE;
         BEGIN EXCLUSIVE;
         ROLLBACK;",
    );
    drop(conn);

    match result {
        Ok(()) => Ok(()),
        Err(err) => classify_target_lock_error(db_path, &err),
    }
}

fn has_sqlite_header(db_path: &Path) -> BridgeResult<bool> {
    let mut file = File::open(db_path).map_err(|err| {
        storage_err(
            &format!("open target database header '{}'", db_path.display()),
            err,
        )
    })?;
    let mut magic = [0_u8; 16];
    let mut read_total = 0;
    while read_total < magic.len() {
        let n = file.read(&mut magic[read_total..]).map_err(|err| {
            storage_err(
                &format!("read target database header '{}'", db_path.display()),
                err,
            )
        })?;
        if n == 0 {
            return Ok(false);
        }
        read_total += n;
    }
    Ok(&magic == SQLITE_HEADER_MAGIC)
}

fn classify_target_lock_error(db_path: &Path, err: &rusqlite::Error) -> BridgeResult<()> {
    if let rusqlite::Error::SqliteFailure(sqlite_err, _) = err {
        match sqlite_err.code {
            ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked => {
                return Err(BridgeError::Conflict(format!(
                    "target database '{}' is currently in use (stop `bridge serve` before restoring)",
                    db_path.display()
                )));
            }
            ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt => return Ok(()),
            _ => {}
        }
    }
    Err(map_sqlite_err(
        &format!(
            "check exclusive lock on target database '{}'",
            db_path.display()
        ),
        err,
    ))
}

fn rebuild_threads_fts_if_present(conn: &Connection) -> BridgeResult<()> {
    if table_exists(conn, "threads_fts")? {
        // `forum_threads` uses an implicit rowid, which SQLite is not required to preserve
        // across `VACUUM` when deleted rows leave gaps; rebuild keeps external-content FTS5 in sync.
        conn.execute_batch("INSERT INTO threads_fts(threads_fts) VALUES('rebuild');")
            .map_err(|err| map_sqlite_err("rebuild threads_fts in snapshot", &err))?;
    }
    Ok(())
}

fn set_owner_only_file(path: &Path) -> BridgeResult<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(|err| {
            storage_err(
                &format!("set owner-only permissions on '{}'", path.display()),
                err,
            )
        })?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn ensure_no_sidecars(db_path: &Path) -> BridgeResult<()> {
    for suffix in SQLITE_SIDECAR_SUFFIXES {
        let sidecar = sqlite_sidecar_path(db_path, suffix);
        if fs::symlink_metadata(&sidecar).is_ok() {
            return Err(BridgeError::Storage(format!(
                "unexpected SQLite sidecar file '{}' next to backup database",
                sidecar.display()
            )));
        }
    }
    Ok(())
}

fn verify_non_wal_sqlite_header(db_path: &Path) -> BridgeResult<()> {
    let mut file = File::open(db_path).map_err(|err| {
        storage_err(
            &format!("open backup database header '{}'", db_path.display()),
            err,
        )
    })?;
    let mut header = [0_u8; 20];
    file.read_exact(&mut header).map_err(|err| {
        storage_err(
            &format!("read backup database header '{}'", db_path.display()),
            err,
        )
    })?;
    if &header[..16] != SQLITE_HEADER_MAGIC {
        return Err(BridgeError::Storage(format!(
            "'{}' is not a valid SQLite 3 database file",
            db_path.display()
        )));
    }
    if header[18] == 2 || header[19] == 2 {
        return Err(BridgeError::Storage(format!(
            "backup database '{}' uses WAL journal mode instead of a self-contained snapshot",
            db_path.display()
        )));
    }
    Ok(())
}

fn table_exists(conn: &Connection, name: &str) -> BridgeResult<bool> {
    let exists: i64 = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
            [name],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err(&format!("check sqlite_master for '{name}'"), &err))?;
    Ok(exists != 0)
}

fn table_has_column(conn: &Connection, table: &str, column: &str) -> BridgeResult<bool> {
    let sql = format!("PRAGMA table_info({table})");
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err(&format!("inspect {table} columns"), &err))?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|err| map_sqlite_err(&format!("read {table} columns"), &err))?;
    for row in rows {
        let name = row.map_err(|err| map_sqlite_err(&format!("decode {table} column"), &err))?;
        if name == column {
            return Ok(true);
        }
    }
    Ok(false)
}

fn verify_required_tables(conn: &Connection) -> BridgeResult<()> {
    for &table in REQUIRED_TABLES {
        if !table_exists(conn, table)? {
            return Err(BridgeError::Storage(format!(
                "database is missing required Bridge table '{table}'"
            )));
        }
    }
    Ok(())
}

fn scrub_discord_webhook_urls(conn: &mut Connection) -> BridgeResult<Vec<String>> {
    if !table_has_column(conn, "projects", "discord_webhook_url")? {
        return Ok(Vec::new());
    }

    let mut stmt = conn
        .prepare(
            "SELECT slug FROM projects
             WHERE discord_webhook_url IS NOT NULL AND TRIM(discord_webhook_url) != ''
             ORDER BY slug ASC",
        )
        .map_err(|err| map_sqlite_err("list projects with discord_webhook_url", &err))?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|err| map_sqlite_err("query projects with discord_webhook_url", &err))?;
    let mut cleared = Vec::new();
    for row in rows {
        cleared.push(row.map_err(|err| map_sqlite_err("read project slug", &err))?);
    }
    drop(stmt);

    let updated = conn
        .execute(
            "UPDATE projects SET discord_webhook_url = NULL WHERE discord_webhook_url IS NOT NULL",
            [],
        )
        .map_err(|err| map_sqlite_err("clear discord_webhook_url in snapshot", &err))?;
    ensure_no_discord_webhook_urls(conn)?;

    if updated > 0 {
        // Rebuild the snapshot file so cleared secret bytes do not remain in freed SQLite pages.
        conn.execute_batch("VACUUM;")
            .map_err(|err| map_sqlite_err("VACUUM snapshot after scrubbing secrets", &err))?;
    }
    Ok(cleared)
}

fn ensure_no_discord_webhook_urls(conn: &Connection) -> BridgeResult<()> {
    if !table_has_column(conn, "projects", "discord_webhook_url")? {
        return Ok(());
    }
    let remaining: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM projects
             WHERE discord_webhook_url IS NOT NULL AND TRIM(discord_webhook_url) != ''",
            [],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("count remaining discord_webhook_url rows", &err))?;
    if remaining > 0 {
        return Err(BridgeError::Storage(format!(
            "backup database contains {remaining} unprotected projects.discord_webhook_url value(s)"
        )));
    }
    Ok(())
}

fn verify_integrity_and_fks(conn: &Connection) -> BridgeResult<()> {
    let mut stmt = conn
        .prepare("PRAGMA integrity_check")
        .map_err(|err| map_sqlite_err("prepare integrity_check", &err))?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|err| map_sqlite_err("run integrity_check", &err))?;
    let mut messages = Vec::new();
    for row in rows {
        messages.push(row.map_err(|err| map_sqlite_err("read integrity_check row", &err))?);
    }
    if messages.len() != 1 || messages[0] != "ok" {
        return Err(BridgeError::Storage(format!(
            "SQLite integrity_check failed: {}",
            messages.join("; ")
        )));
    }

    let mut fk_stmt = conn
        .prepare("PRAGMA foreign_key_check")
        .map_err(|err| map_sqlite_err("prepare foreign_key_check", &err))?;
    let fk_rows = fk_stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(|err| map_sqlite_err("run foreign_key_check", &err))?;
    if let Some(first) = fk_rows.into_iter().next() {
        let (table, rowid, parent) =
            first.map_err(|err| map_sqlite_err("read foreign_key_check row", &err))?;
        return Err(BridgeError::Storage(format!(
            "SQLite foreign_key_check failed: {table} rowid={rowid} references missing row in {parent}"
        )));
    }
    Ok(())
}

fn count_rows(conn: &Connection, table: &str) -> BridgeResult<u64> {
    let sql = format!("SELECT COUNT(*) FROM {table}");
    let count: i64 = conn
        .query_row(&sql, [], |row| row.get(0))
        .map_err(|err| map_sqlite_err(&format!("count {table}"), &err))?;
    i64_to_u64(&format!("{table} count"), count)
}

fn inspect_db_contents(
    conn: &Connection,
) -> BridgeResult<(BackupTableCounts, u64, Vec<DiskAttachmentRef>)> {
    let forum_threads = if table_exists(conn, "forum_threads")? {
        count_rows(conn, "forum_threads")?
    } else {
        0
    };
    let counts = BackupTableCounts {
        projects: count_rows(conn, "projects")?,
        work_items: count_rows(conn, "work_items")?,
        messages: count_rows(conn, "messages")?,
        forum_threads,
        api_tokens: count_rows(conn, "api_tokens")?,
        attachments: count_rows(conn, "attachments")?,
    };

    if !table_has_column(conn, "attachments", "blob_path")? {
        return Ok((counts, counts.attachments, Vec::new()));
    }

    let inline_i64: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM attachments WHERE blob_path IS NULL",
            [],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("count inline attachments", &err))?;
    let inline_count = i64_to_u64("inline_attachment_count", inline_i64)?;

    let mut stmt = conn
        .prepare(
            "SELECT id, blob_path, size_bytes FROM attachments
             WHERE blob_path IS NOT NULL
             ORDER BY blob_path ASC, id ASC",
        )
        .map_err(|err| map_sqlite_err("prepare disk attachment query", &err))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })
        .map_err(|err| map_sqlite_err("query disk attachments", &err))?;

    let mut seen_blobs = BTreeSet::new();
    let mut disk_attachments = Vec::new();
    for row in rows {
        let (id, blob_path, size_i64) =
            row.map_err(|err| map_sqlite_err("read disk attachment row", &err))?;
        let clean_blob = validate_attachment_id(&blob_path)
            .map_err(|_| {
                BridgeError::Storage(format!(
                    "attachment '{id}' has invalid blob_path '{blob_path}'"
                ))
            })?
            .to_string();
        if !seen_blobs.insert(clean_blob.clone()) {
            return Err(BridgeError::Storage(format!(
                "multiple attachment rows reference duplicate blob_path '{clean_blob}'"
            )));
        }
        let size_bytes = i64_to_u64("attachments.size_bytes", size_i64)?;
        disk_attachments.push(DiskAttachmentRef {
            id,
            blob_path: clean_blob,
            size_bytes,
        });
    }

    Ok((counts, inline_count, disk_attachments))
}
