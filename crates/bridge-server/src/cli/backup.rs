//! `bridge backup` and `bridge restore`: WAL-safe hub backups with manifest verification.
//!
//! Backups are written to a new owner-only directory (`0700`, files `0600`) containing:
//! - `bridge.db`: consistent `SQLite` snapshot created via `VACUUM INTO` (no `-wal`/`-shm` needed)
//! - `attachments/`: disk-backed blobs referenced by the snapshot database
//! - `manifest.json`: format version, row counts, and SHA-256 checksums for every file
//!
//! Unprotected secrets (`*.token`, `apns.p8`, `dispatch.toml`, environment variables, and
//! `projects.discord_webhook_url`) are never exported. `api_tokens` and `project_invites` retain
//! only SHA-256 hashes of 192-bit random secrets so authentication keeps working after restore.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use bridge_core::now_rfc3339;
use bridge_store::{
    BackupDbSummary, BackupTableCounts, ensure_database_not_in_use, is_valid_attachment_id,
    snapshot_database, sqlite_sidecar_path,
};
use serde::{Deserialize, Serialize};

use super::backup_io::{
    StagingGuard, copy_and_hash, create_private_dir, db_parent_dir, hash_regular_file, sync_dir,
    unique_sibling_dir, validate_target_dir_path, write_private_file,
};
pub use super::backup_verify::verify_backup;
use crate::cli::{BackupArgs, RestoreArgs, resolve_db_path};

/// Current backup manifest schema version.
pub const BACKUP_FORMAT_VERSION: u32 = 1;
/// Database filename inside a backup directory.
pub const BACKUP_DB_FILENAME: &str = "bridge.db";
/// Attachment blob directory name inside a backup directory.
pub const BACKUP_ATTACHMENTS_DIR: &str = "attachments";
/// Manifest filename inside a backup directory.
pub const BACKUP_MANIFEST_FILENAME: &str = "manifest.json";

const SIDECAR_SUFFIXES: &[&str] = &["-wal", "-shm", "-journal"];
const EXCLUDED_SECRETS: &[&str] = &[
    "*.token",
    "apns.p8",
    "dispatch.toml",
    "projects.discord_webhook_url",
];

/// Metadata for the snapshot `SQLite` database file inside a backup directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestDatabase {
    /// Always `"bridge.db"`.
    pub filename: String,
    /// Exact byte length of `bridge.db`.
    pub size_bytes: u64,
    /// Lowercase 64-character SHA-256 hex digest of `bridge.db`.
    pub sha256: String,
}

/// Metadata for one disk-backed attachment blob inside `attachments/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestAttachment {
    /// Validated attachment blob filename inside `attachments/`.
    pub id: String,
    /// Exact byte length of the attachment blob.
    pub size_bytes: u64,
    /// Lowercase 64-character SHA-256 hex digest of the attachment blob.
    pub sha256: String,
}

/// Self-describing manifest stored at `<backup>/manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupManifest {
    /// Backup format version (`1`).
    pub format_version: u32,
    /// Bridge binary version that wrote the backup.
    pub bridge_version: String,
    /// UTC RFC 3339 creation timestamp.
    pub created_at: String,
    /// Snapshot database metadata and checksum.
    pub database: ManifestDatabase,
    /// Disk-backed attachment blobs and checksums, sorted by `id`.
    pub attachments: Vec<ManifestAttachment>,
    /// Number of attachment rows stored inline in `bridge.db`.
    pub inline_attachment_count: u64,
    /// Project slugs whose plaintext `discord_webhook_url` was cleared from the backup copy.
    pub cleared_discord_webhooks: Vec<String>,
    /// Row counts recorded at backup time.
    pub counts: BackupTableCounts,
    /// Secret files/fields intentionally excluded from every backup.
    pub excluded_secrets: Vec<String>,
}

/// Result of verifying a backup directory without modifying target data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedBackup {
    /// Parsed and validated `manifest.json`.
    pub manifest: BackupManifest,
    /// Database summary read straight from the verified snapshot.
    pub db_summary: BackupDbSummary,
}

/// Result of running [`restore_backup`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreOutcome {
    /// Verified manifest from the backup directory.
    pub manifest: BackupManifest,
    /// Rollback directory holding replaced data when `--force` swapped an existing DB.
    pub pre_restore_dir: Option<PathBuf>,
    /// `true` when data was replaced; `false` when `--verify-only` was requested.
    pub applied: bool,
}

pub(super) fn run_backup(args: &BackupArgs) -> Result<()> {
    let db_path = resolve_db_path(args.db.as_deref());
    let manifest = create_backup(&db_path, &args.output)?;
    println!("Backup created at {}", args.output.display());
    println!(
        "  database:    {} ({} bytes, sha256={})",
        manifest.database.filename, manifest.database.size_bytes, manifest.database.sha256
    );
    print_summary(&manifest);
    println!(
        "  excluded:    {} (never exported unprotected)",
        manifest.excluded_secrets.join(", ")
    );
    if !manifest.cleared_discord_webhooks.is_empty() {
        println!(
            "  note:        cleared discord_webhook_url in the backup copy for: {}",
            manifest.cleared_discord_webhooks.join(", ")
        );
    }
    println!(
        "  permissions: owner-only (0700 dir / 0600 files). Encrypt off-machine copies with your own backup tool."
    );
    Ok(())
}

pub(super) fn run_restore(args: &RestoreArgs) -> Result<()> {
    let db_path = resolve_db_path(args.db.as_deref());
    let outcome = restore_backup(&args.backup, &db_path, args.force, args.verify_only)?;
    let manifest = &outcome.manifest;
    if outcome.applied {
        println!(
            "Backup verified and restored to {} from {}",
            db_path.display(),
            args.backup.display()
        );
    } else {
        println!("Backup verified OK: {}", args.backup.display());
    }
    print_summary(manifest);
    if let Some(ref saved) = outcome.pre_restore_dir {
        println!(
            "  rollback:    previous database and attachments moved to {}",
            saved.display()
        );
    }
    if outcome.applied {
        if !manifest.cleared_discord_webhooks.is_empty() {
            println!(
                "  action:      reconfigure discord_webhook_url via `bridge project upsert` for: {}",
                manifest.cleared_discord_webhooks.join(", ")
            );
        }
        println!(
            "  note:        existing *.token, apns.p8, and dispatch.toml files were left untouched."
        );
    }
    Ok(())
}

fn print_summary(manifest: &BackupManifest) {
    println!(
        "  counts:      projects={} items={} messages={} threads={} token_hashes={} attachments={}",
        manifest.counts.projects,
        manifest.counts.work_items,
        manifest.counts.messages,
        manifest.counts.forum_threads,
        manifest.counts.api_tokens,
        manifest.counts.attachments
    );
    println!(
        "  attachments: {} disk blob(s), {} inline in database",
        manifest.attachments.len(),
        manifest.inline_attachment_count
    );
}

/// Creates a verified, WAL-safe backup bundle at `output_dir` (which must not already exist).
///
/// # Errors
/// Returns an error if `db_path` does not exist or is invalid, `output_dir` already exists,
/// a referenced attachment blob is missing or mismatched, or filesystem I/O fails.
pub fn create_backup(db_path: &Path, output_dir: &Path) -> Result<BackupManifest> {
    let (out_parent, _) = validate_target_dir_path(output_dir)?;
    if fs::symlink_metadata(output_dir).is_ok() {
        bail!(
            "refusing to overwrite existing backup path '{}'",
            output_dir.display()
        );
    }
    if !db_path.is_file() {
        bail!(
            "source database '{}' does not exist or is not a file",
            db_path.display()
        );
    }
    fs::create_dir_all(&out_parent).with_context(|| {
        format!(
            "create parent directory '{}' for backup",
            out_parent.display()
        )
    })?;

    let staging_dir = unique_sibling_dir(&out_parent, "bridge-backup-staging");
    create_private_dir(&staging_dir)?;
    let mut guard = StagingGuard::new(staging_dir.clone());

    let staged_db = staging_dir.join(BACKUP_DB_FILENAME);
    let summary = snapshot_database(db_path, &staged_db)
        .with_context(|| format!("snapshot database '{}'", db_path.display()))?;

    let source_attachments_dir = db_parent_dir(db_path).join(BACKUP_ATTACHMENTS_DIR);
    let mut manifest_attachments = Vec::with_capacity(summary.disk_attachments.len());
    if !summary.disk_attachments.is_empty() {
        let staged_attachments = staging_dir.join(BACKUP_ATTACHMENTS_DIR);
        create_private_dir(&staged_attachments)?;
        for att in &summary.disk_attachments {
            if !is_valid_attachment_id(&att.blob_path) {
                bail!(
                    "attachment '{}' has invalid blob_path '{}'",
                    att.id,
                    att.blob_path
                );
            }
            let src = source_attachments_dir.join(&att.blob_path);
            let dst = staged_attachments.join(&att.blob_path);
            let (copied_bytes, sha256) = copy_and_hash(&src, &dst).with_context(|| {
                format!(
                    "copy attachment blob '{}' (if deleted concurrently, retry the backup)",
                    att.blob_path
                )
            })?;
            if copied_bytes != att.size_bytes {
                bail!(
                    "attachment blob '{}' size mismatch: expected {} bytes from DB, copied {}",
                    att.blob_path,
                    att.size_bytes,
                    copied_bytes
                );
            }
            manifest_attachments.push(ManifestAttachment {
                id: att.blob_path.clone(),
                size_bytes: copied_bytes,
                sha256,
            });
        }
        sync_dir(&staged_attachments);
    }

    let (db_size_bytes, db_sha256) = hash_regular_file(&staged_db)?;
    let manifest = BackupManifest {
        format_version: BACKUP_FORMAT_VERSION,
        bridge_version: env!("CARGO_PKG_VERSION").to_string(),
        created_at: now_rfc3339(),
        database: ManifestDatabase {
            filename: BACKUP_DB_FILENAME.to_string(),
            size_bytes: db_size_bytes,
            sha256: db_sha256,
        },
        attachments: manifest_attachments,
        inline_attachment_count: summary.inline_attachment_count,
        cleared_discord_webhooks: summary.cleared_discord_webhooks,
        counts: summary.counts,
        excluded_secrets: EXCLUDED_SECRETS.iter().map(|s| (*s).to_string()).collect(),
    };

    let manifest_bytes =
        serde_json::to_vec_pretty(&manifest).context("serialize backup manifest JSON")?;
    write_private_file(&staging_dir.join(BACKUP_MANIFEST_FILENAME), &manifest_bytes)?;
    sync_dir(&staging_dir);

    if fs::symlink_metadata(output_dir).is_ok() {
        bail!(
            "backup destination '{}' appeared before finalize",
            output_dir.display()
        );
    }
    fs::rename(&staging_dir, output_dir).with_context(|| {
        format!(
            "finalize backup directory '{}' -> '{}'",
            staging_dir.display(),
            output_dir.display()
        )
    })?;
    guard.disarm();
    sync_dir(&out_parent);

    Ok(manifest)
}

/// Verifies `backup_dir` before optionally replacing `db_path` and its sibling `attachments/`.
///
/// When existing target data is present, `force` must be `true`; replaced files (including any
/// stale `-wal`/`-shm`/`-journal` sidecars) are moved into an owner-only pre-restore rollback
/// directory inside the target DB's parent directory.
///
/// # Errors
/// Returns an error if verification fails, target data exists without `force`, or staging/swapping
/// fails (attempting automatic rollback on swap errors).
pub fn restore_backup(
    backup_dir: &Path,
    db_path: &Path,
    force: bool,
    verify_only: bool,
) -> Result<RestoreOutcome> {
    let verified = verify_backup(backup_dir)?;
    if verify_only {
        return Ok(RestoreOutcome {
            manifest: verified.manifest,
            pre_restore_dir: None,
            applied: false,
        });
    }

    let target_parent = db_parent_dir(db_path);
    if target_parent.exists()
        && let (Ok(src_canon), Ok(dst_canon)) = (
            fs::canonicalize(backup_dir),
            fs::canonicalize(&target_parent),
        )
        && src_canon == dst_canon
    {
        bail!("refusing to restore backup directory onto itself");
    }

    let target_attachments = target_parent.join(BACKUP_ATTACHMENTS_DIR);
    let existing = existing_target_paths(db_path, &target_attachments);
    if !existing.is_empty() && !force {
        bail!(
            "backup verified OK, but target data already exists at '{}'. Stop `bridge serve` and re-run with --force to replace it (existing data will be moved to a rollback folder).",
            db_path.display()
        );
    }

    ensure_database_not_in_use(db_path)?;

    fs::create_dir_all(&target_parent).with_context(|| {
        format!(
            "create target database directory '{}'",
            target_parent.display()
        )
    })?;

    let staging_dir = unique_sibling_dir(&target_parent, "bridge-restore-staging");
    create_private_dir(&staging_dir)?;
    let mut guard = StagingGuard::new(staging_dir.clone());

    let staged_db = staging_dir.join(BACKUP_DB_FILENAME);
    let (copied_db_size, copied_db_sha) =
        copy_and_hash(&backup_dir.join(BACKUP_DB_FILENAME), &staged_db)?;
    if copied_db_size != verified.manifest.database.size_bytes
        || copied_db_sha != verified.manifest.database.sha256
    {
        bail!("backup database changed during restore staging; aborting without modifying target");
    }

    let staged_attachments = (!verified.manifest.attachments.is_empty())
        .then(|| staging_dir.join(BACKUP_ATTACHMENTS_DIR));
    if let Some(ref dst_att_dir) = staged_attachments {
        create_private_dir(dst_att_dir)?;
        let src_att_dir = backup_dir.join(BACKUP_ATTACHMENTS_DIR);
        for att in &verified.manifest.attachments {
            let (sz, sha) = copy_and_hash(&src_att_dir.join(&att.id), &dst_att_dir.join(&att.id))?;
            if sz != att.size_bytes || sha != att.sha256 {
                bail!(
                    "attachment blob '{}' changed during restore staging; aborting without modifying target",
                    att.id
                );
            }
        }
        sync_dir(dst_att_dir);
    }
    sync_dir(&staging_dir);

    // Re-check immediately before swapping in case a hub started during staging, then re-scan
    // target paths because closing an idle WAL database checkpoints and deletes its sidecars.
    ensure_database_not_in_use(db_path)?;
    let existing = existing_target_paths(db_path, &target_attachments);
    if !existing.is_empty() && !force {
        bail!(
            "target data appeared at '{}' during restore staging; stop `bridge serve` and re-run with --force",
            db_path.display()
        );
    }

    let pre_restore_dir = swap_into_place(
        &target_parent,
        &existing,
        &staged_db,
        db_path,
        staged_attachments.as_deref(),
        &target_attachments,
    )?;
    guard.disarm();
    let _ = fs::remove_dir(&staging_dir);
    sync_dir(&target_parent);

    Ok(RestoreOutcome {
        manifest: verified.manifest,
        pre_restore_dir,
        applied: true,
    })
}

fn existing_target_paths(db_path: &Path, attachments_dir: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if fs::symlink_metadata(db_path).is_ok() {
        paths.push(db_path.to_path_buf());
    }
    for suffix in SIDECAR_SUFFIXES {
        let sidecar = sqlite_sidecar_path(db_path, suffix);
        if fs::symlink_metadata(&sidecar).is_ok() {
            paths.push(sidecar);
        }
    }
    if fs::symlink_metadata(attachments_dir).is_ok() {
        paths.push(attachments_dir.to_path_buf());
    }
    paths
}

fn swap_into_place(
    target_parent: &Path,
    existing: &[PathBuf],
    staged_db: &Path,
    target_db: &Path,
    staged_attachments: Option<&Path>,
    target_attachments: &Path,
) -> Result<Option<PathBuf>> {
    let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
    let pre_restore_dir = if existing.is_empty() {
        None
    } else {
        let dir = unique_sibling_dir(target_parent, "bridge-pre-restore");
        create_private_dir(&dir)?;
        for src in existing {
            let name = src.file_name().ok_or_else(|| {
                anyhow::anyhow!("target path '{}' has no filename", src.display())
            })?;
            let saved = dir.join(name);
            if let Err(err) = fs::rename(src, &saved) {
                rollback_moved(&moved);
                let _ = fs::remove_dir(&dir);
                return Err(err).with_context(|| {
                    format!("move existing '{}' to rollback directory", src.display())
                });
            }
            moved.push((src.clone(), saved));
        }
        Some(dir)
    };

    if let Err(err) = fs::rename(staged_db, target_db) {
        rollback_moved(&moved);
        if let Some(ref dir) = pre_restore_dir {
            let _ = fs::remove_dir(dir);
        }
        return Err(err)
            .with_context(|| format!("install restored database at '{}'", target_db.display()));
    }

    if let Some(src_att) = staged_attachments
        && let Err(err) = fs::rename(src_att, target_attachments)
    {
        let _ = fs::remove_file(target_db);
        rollback_moved(&moved);
        if let Some(ref dir) = pre_restore_dir {
            let _ = fs::remove_dir(dir);
        }
        return Err(err).with_context(|| {
            format!(
                "install restored attachments at '{}'",
                target_attachments.display()
            )
        });
    }

    if let Some(ref dir) = pre_restore_dir {
        sync_dir(dir);
    }
    Ok(pre_restore_dir)
}

fn rollback_moved(moved: &[(PathBuf, PathBuf)]) {
    for (original, saved) in moved.iter().rev() {
        let _ = fs::rename(saved, original);
    }
}
