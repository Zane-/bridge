//! Strict read-only verification for `bridge backup` bundles before restore.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use bridge_store::{BackupDbSummary, is_valid_attachment_id, verify_backup_database};

use super::backup::{
    BACKUP_ATTACHMENTS_DIR, BACKUP_DB_FILENAME, BACKUP_FORMAT_VERSION, BACKUP_MANIFEST_FILENAME,
    BackupManifest, ManifestAttachment, VerifiedBackup,
};
use super::backup_io::hash_regular_file;

const MAX_MANIFEST_BYTES: u64 = 64 * 1024 * 1024;
const MAX_SLUG_LEN: usize = 256;

/// Strictly verifies a backup directory's structure, manifest, checksums, `SQLite` integrity,
/// foreign keys, secret redaction, and attachment blobs without touching any live data.
///
/// # Errors
/// Returns an error if any structural, checksum, database, or attachment check fails.
pub fn verify_backup(backup_dir: &Path) -> Result<VerifiedBackup> {
    let dir_meta = fs::symlink_metadata(backup_dir)
        .with_context(|| format!("inspect backup directory '{}'", backup_dir.display()))?;
    if !dir_meta.file_type().is_dir() {
        bail!(
            "backup path '{}' must be a directory (not a symlink or file)",
            backup_dir.display()
        );
    }

    verify_root_entries(backup_dir)?;
    let manifest = read_and_validate_manifest(backup_dir)?;

    let db_path = backup_dir.join(BACKUP_DB_FILENAME);
    let (actual_db_size, actual_db_sha) = hash_regular_file(&db_path)?;
    if actual_db_size != manifest.database.size_bytes {
        bail!(
            "backup database size mismatch: manifest says {} bytes, found {}",
            manifest.database.size_bytes,
            actual_db_size
        );
    }
    if actual_db_sha != manifest.database.sha256 {
        bail!(
            "backup database SHA-256 mismatch: manifest says {}, found {}",
            manifest.database.sha256,
            actual_db_sha
        );
    }

    let db_summary = verify_backup_database(&db_path)
        .with_context(|| format!("verify backup database '{}'", db_path.display()))?;
    if db_summary.counts != manifest.counts {
        bail!(
            "backup manifest row counts do not match database contents (manifest={:?}, db={:?})",
            manifest.counts,
            db_summary.counts
        );
    }
    if db_summary.inline_attachment_count != manifest.inline_attachment_count {
        bail!(
            "backup manifest inline_attachment_count ({}) does not match database ({})",
            manifest.inline_attachment_count,
            db_summary.inline_attachment_count
        );
    }

    verify_attachments(backup_dir, &manifest.attachments, &db_summary)?;
    Ok(VerifiedBackup {
        manifest,
        db_summary,
    })
}

fn verify_root_entries(backup_dir: &Path) -> Result<()> {
    for entry in fs::read_dir(backup_dir)
        .with_context(|| format!("read backup directory '{}'", backup_dir.display()))?
    {
        let entry = entry.context("read backup directory entry")?;
        let name = entry.file_name();
        let name_str = name
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("unexpected non-UTF-8 entry inside backup directory"))?;
        match name_str {
            BACKUP_MANIFEST_FILENAME | BACKUP_DB_FILENAME | BACKUP_ATTACHMENTS_DIR => {}
            other => bail!("unexpected entry '{other}' in backup directory root"),
        }
    }
    Ok(())
}

fn read_and_validate_manifest(backup_dir: &Path) -> Result<BackupManifest> {
    let manifest_path = backup_dir.join(BACKUP_MANIFEST_FILENAME);
    let meta = fs::symlink_metadata(&manifest_path)
        .with_context(|| format!("inspect '{}'", manifest_path.display()))?;
    if !meta.file_type().is_file() {
        bail!(
            "'{}' must be a regular file (not a symlink or directory)",
            manifest_path.display()
        );
    }
    if meta.len() > MAX_MANIFEST_BYTES {
        bail!("backup manifest exceeds maximum size of {MAX_MANIFEST_BYTES} bytes");
    }
    let raw =
        fs::read(&manifest_path).with_context(|| format!("read '{}'", manifest_path.display()))?;
    let manifest: BackupManifest =
        serde_json::from_slice(&raw).context("parse backup manifest.json")?;
    if manifest.format_version != BACKUP_FORMAT_VERSION {
        bail!(
            "unsupported backup format_version {} (expected {BACKUP_FORMAT_VERSION})",
            manifest.format_version
        );
    }
    if manifest.database.filename != BACKUP_DB_FILENAME {
        bail!(
            "invalid manifest database filename '{}' (expected '{BACKUP_DB_FILENAME}')",
            manifest.database.filename
        );
    }
    for slug in &manifest.cleared_discord_webhooks {
        if slug.trim().is_empty()
            || slug.len() > MAX_SLUG_LEN
            || slug.chars().any(char::is_control)
            || slug.contains("://")
        {
            bail!("invalid project slug in manifest cleared_discord_webhooks");
        }
    }
    Ok(manifest)
}

fn verify_attachments(
    backup_dir: &Path,
    manifest_attachments: &[ManifestAttachment],
    db_summary: &BackupDbSummary,
) -> Result<()> {
    let mut expected_from_manifest: BTreeMap<&str, &ManifestAttachment> = BTreeMap::new();
    for entry in manifest_attachments {
        if !is_valid_attachment_id(&entry.id) {
            bail!("invalid attachment ID '{}' in manifest", entry.id);
        }
        if expected_from_manifest.insert(&entry.id, entry).is_some() {
            bail!("duplicate attachment ID '{}' in manifest", entry.id);
        }
    }

    let expected_from_db: BTreeMap<&str, u64> = db_summary
        .disk_attachments
        .iter()
        .map(|att| (att.blob_path.as_str(), att.size_bytes))
        .collect();
    if expected_from_manifest.len() != expected_from_db.len() {
        bail!(
            "backup manifest lists {} disk attachment(s), but database references {}",
            expected_from_manifest.len(),
            expected_from_db.len()
        );
    }
    for (id, db_size) in &expected_from_db {
        let Some(entry) = expected_from_manifest.get(id) else {
            bail!("database references attachment '{id}', missing from manifest");
        };
        if entry.size_bytes != *db_size {
            bail!(
                "attachment '{id}' size mismatch between database ({db_size}) and manifest ({})",
                entry.size_bytes
            );
        }
    }

    let att_dir = backup_dir.join(BACKUP_ATTACHMENTS_DIR);
    let att_dir_meta = fs::symlink_metadata(&att_dir);
    if expected_from_manifest.is_empty() {
        if let Ok(meta) = att_dir_meta {
            if !meta.file_type().is_dir() {
                bail!("backup 'attachments' entry must be a directory (not a symlink or file)");
            }
            if fs::read_dir(&att_dir)?.next().is_some() {
                bail!("backup contains unexpected files in attachments/");
            }
        }
        return Ok(());
    }

    let meta = att_dir_meta.context("backup is missing required attachments/ directory")?;
    if !meta.file_type().is_dir() {
        bail!("backup attachments/ must be a directory (not a symlink or file)");
    }

    let mut seen_on_disk = BTreeSet::new();
    for entry in fs::read_dir(&att_dir).context("read backup attachments/ directory")? {
        let entry = entry.context("read backup attachment entry")?;
        let name = entry.file_name();
        let name_str = name
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("non-UTF-8 entry in backup attachments/"))?;
        let Some(expected) = expected_from_manifest.get(name_str) else {
            bail!("unexpected file '{name_str}' in backup attachments/");
        };
        let (actual_size, actual_sha) = hash_regular_file(&entry.path())?;
        if actual_size != expected.size_bytes {
            bail!(
                "attachment '{name_str}' size mismatch: expected {} bytes, found {}",
                expected.size_bytes,
                actual_size
            );
        }
        if actual_sha != expected.sha256 {
            bail!(
                "attachment '{name_str}' SHA-256 mismatch: expected {}, found {}",
                expected.sha256,
                actual_sha
            );
        }
        seen_on_disk.insert(name_str.to_string());
    }

    for id in expected_from_manifest.keys() {
        if !seen_on_disk.contains(*id) {
            bail!("missing attachment blob '{id}' in backup attachments/");
        }
    }
    Ok(())
}
