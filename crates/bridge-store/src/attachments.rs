//! Persistent attachment storage (`SQLite` metadata + sibling disk blobs) with MIME, per-file,
//! and Hub-wide total storage quota enforcement.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use bridge_core::{
    AttachmentMeta, AttachmentStorageUsage, BridgeError, BridgeResult, CreateAttachment,
    MAX_ATTACHMENT_BYTES, StoredAttachment, now_rfc3339,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use uuid::Uuid;

use crate::helpers::{i64_to_u64, map_sqlite_err, require_non_empty, storage_err};

/// Returns `true` only for safe raster image formats that may be rendered inline.
#[must_use]
pub(crate) fn is_safe_inline_image(content_type: &str) -> bool {
    matches!(
        content_type,
        "image/png" | "image/jpeg" | "image/gif" | "image/webp"
    )
}

fn normalize_content_type(raw: &str, filename: &str) -> String {
    let base = raw
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    match base.as_str() {
        "image/png" => return "image/png".to_string(),
        "image/jpeg" | "image/jpg" => return "image/jpeg".to_string(),
        "image/gif" => return "image/gif".to_string(),
        "image/webp" => return "image/webp".to_string(),
        "image/heic" | "image/heif" => return "image/heic".to_string(),
        "application/pdf" => return "application/pdf".to_string(),
        "application/epub+zip" => return "application/epub+zip".to_string(),
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => {
            return "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
                .to_string();
        }
        "application/x-mobipocket-ebook" => {
            return "application/x-mobipocket-ebook".to_string();
        }
        "text/plain" => return "text/plain".to_string(),
        "text/markdown" => return "text/markdown".to_string(),
        "text/html" => return "text/html".to_string(),
        "application/json" => return "application/json".to_string(),
        "text/csv" => return "text/csv".to_string(),
        _ => {}
    }

    let ext = Path::new(filename)
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("png") => "image/png".to_string(),
        Some("jpg" | "jpeg") => "image/jpeg".to_string(),
        Some("gif") => "image/gif".to_string(),
        Some("webp") => "image/webp".to_string(),
        Some("heic" | "heif") => "image/heic".to_string(),
        Some("pdf") => "application/pdf".to_string(),
        Some("epub") => "application/epub+zip".to_string(),
        Some("docx") => {
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document".to_string()
        }
        Some("mobi" | "azw3") => "application/x-mobipocket-ebook".to_string(),
        Some("md") => "text/markdown".to_string(),
        Some("html" | "htm") => "text/html".to_string(),
        Some("json") => "application/json".to_string(),
        Some("csv") => "text/csv".to_string(),
        Some("txt" | "log") => "text/plain".to_string(),
        _ => "application/octet-stream".to_string(),
    }
}

pub(crate) fn sanitize_filename(raw: &str) -> String {
    let leaf = raw
        .trim()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .trim();
    let cleaned: String = leaf
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' '))
        .take(120)
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "attachment.bin".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Formats a byte count using binary MiB/GiB units with integer tenths (no float casts).
#[must_use]
pub(crate) fn format_human_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * 1024 * 1024;

    if bytes >= GIB {
        let whole = bytes / GIB;
        let tenth = ((bytes % GIB) * 10) / GIB;
        format!("{whole}.{tenth} GiB")
    } else if bytes >= MIB {
        let whole = bytes / MIB;
        let tenth = ((bytes % MIB) * 10) / MIB;
        format!("{whole}.{tenth} MiB")
    } else if bytes >= KIB {
        let whole = bytes / KIB;
        let tenth = ((bytes % KIB) * 10) / KIB;
        format!("{whole}.{tenth} KiB")
    } else {
        format!("{bytes} B")
    }
}

/// Validated metadata for an attachment being persisted.
pub(crate) struct PreparedAttachment {
    pub(crate) meta: AttachmentMeta,
    pub(crate) size_i64: i64,
}

/// Validates input fields and size limits before writing blob bytes or metadata.
pub(crate) fn prepare_attachment(input: &CreateAttachment) -> BridgeResult<PreparedAttachment> {
    let project_slug = require_non_empty("project_slug", &input.project_slug)?.to_string();
    let uploader_id = require_non_empty("uploader_id", &input.uploader_id)?.to_string();
    if input.data.is_empty() {
        return Err(BridgeError::InvalidInput(
            "attachment data must not be empty".to_string(),
        ));
    }
    if input.data.len() > MAX_ATTACHMENT_BYTES {
        return Err(BridgeError::InvalidInput(format!(
            "attachment exceeds maximum size of {} ({MAX_ATTACHMENT_BYTES} bytes)",
            format_human_bytes(MAX_ATTACHMENT_BYTES as u64)
        )));
    }

    let filename = sanitize_filename(&input.filename);
    let content_type = normalize_content_type(&input.content_type, &filename);
    let size_bytes = u64::try_from(input.data.len())
        .map_err(|_| BridgeError::InvalidInput("attachment size overflow".to_string()))?;
    let size_i64 = i64::try_from(input.data.len())
        .map_err(|_| BridgeError::InvalidInput("attachment size overflow".to_string()))?;
    let id = Uuid::new_v4().to_string();
    let created_at = now_rfc3339();
    let is_image = is_safe_inline_image(&content_type);
    let url = format!("/api/attachments/{id}");

    Ok(PreparedAttachment {
        meta: AttachmentMeta {
            id,
            project_slug,
            uploader_id,
            filename,
            content_type,
            size_bytes,
            is_image,
            url,
            created_at,
            archived_at: None,
            includes_private_activity: false,
        },
        size_i64,
    })
}

fn total_stored_bytes(conn: &Connection) -> BridgeResult<u64> {
    let total_i64: i64 = conn
        .query_row(
            "SELECT COALESCE(SUM(size_bytes), 0) FROM attachments",
            [],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("sum attachment size_bytes", &err))?;
    i64_to_u64("total_attachment_bytes", total_i64)
}

/// Checks whether adding `adding_bytes` fits within `max_total_bytes`.
pub(crate) fn ensure_quota(
    conn: &Connection,
    adding_bytes: u64,
    max_total_bytes: u64,
) -> BridgeResult<()> {
    let used = total_stored_bytes(conn)?;
    if used.saturating_add(adding_bytes) > max_total_bytes {
        let remaining = max_total_bytes.saturating_sub(used);
        return Err(BridgeError::InvalidInput(format!(
            "attachment storage quota exceeded: file is {}, only {} remaining of {} total limit ({} used). Permanently delete archived or unused files in Files to free space.",
            format_human_bytes(adding_bytes),
            format_human_bytes(remaining),
            format_human_bytes(max_total_bytes),
            format_human_bytes(used),
        )));
    }
    Ok(())
}

/// Returns Hub-wide and optional project-scoped attachment storage totals.
pub(crate) fn storage_usage(
    conn: &Connection,
    max_total_bytes: u64,
    project_slug: Option<&str>,
) -> BridgeResult<AttachmentStorageUsage> {
    let used_bytes = total_stored_bytes(conn)?;
    let project_used_bytes = if let Some(slug) = project_slug {
        let project_i64: i64 = conn
            .query_row(
                "SELECT COALESCE(SUM(size_bytes), 0) FROM attachments WHERE LOWER(project_slug) = LOWER(?1)",
                params![slug],
                |row| row.get(0),
            )
            .map_err(|err| map_sqlite_err("sum project attachment size_bytes", &err))?;
        i64_to_u64("project_attachment_bytes", project_i64)?
    } else {
        0
    };
    Ok(AttachmentStorageUsage {
        used_bytes,
        limit_bytes: max_total_bytes,
        project_used_bytes,
        max_file_bytes: MAX_ATTACHMENT_BYTES as u64,
    })
}

/// Writes an attachment payload to a temporary sibling file (`<dir>/<id>.tmp`) with owner-only
/// permissions before the `SQLite` transaction commits.
pub(crate) fn write_blob_temp(dir: &Path, id: &str, data: &[u8]) -> BridgeResult<PathBuf> {
    let clean_id = validate_attachment_id(id)?;
    fs::create_dir_all(dir).map_err(|err| storage_err("create attachments directory", err))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }

    let tmp_path = dir.join(format!("{clean_id}.tmp"));
    let mut file =
        File::create(&tmp_path).map_err(|err| storage_err("create attachment temp file", err))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
    }
    if let Err(err) = file.write_all(data).and_then(|()| file.sync_data()) {
        let _ = fs::remove_file(&tmp_path);
        return Err(storage_err("write attachment blob", err));
    }
    Ok(tmp_path)
}

/// Reads a disk-backed attachment blob by validated relative key.
pub(crate) fn read_blob(dir: &Path, rel_id: &str) -> BridgeResult<Vec<u8>> {
    let clean_id = validate_attachment_id(rel_id)?;
    let path = dir.join(clean_id);
    fs::read(&path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            BridgeError::NotFound(format!("attachment blob {clean_id}"))
        } else {
            storage_err("read attachment blob", err)
        }
    })
}

/// Removes a disk-backed attachment blob (ignoring `NotFound`).
pub(crate) fn remove_blob_best_effort(dir: &Path, rel_id: &str) {
    if let Ok(clean_id) = validate_attachment_id(rel_id) {
        let _ = fs::remove_file(dir.join(clean_id));
    }
}

/// Inserts a prepared attachment inside an existing transaction, enforcing `max_total_bytes`
/// atomically and finalizing any staged disk blob. Returns the metadata plus the finalized blob
/// path (if any) so the caller can remove it if the outer transaction fails to commit.
pub(crate) fn insert_prepared_attachment_in_tx(
    tx: &Connection,
    prepared: &PreparedAttachment,
    inline_data: &[u8],
    staged_blob: Option<(&Path, &Path)>,
    max_total_bytes: u64,
) -> BridgeResult<(AttachmentMeta, Option<PathBuf>)> {
    ensure_quota(tx, prepared.meta.size_bytes, max_total_bytes)?;

    let (stored_inline, blob_key): (&[u8], Option<&str>) = if staged_blob.is_some() {
        (&[], Some(prepared.meta.id.as_str()))
    } else {
        (inline_data, None)
    };

    tx.execute(
        "INSERT INTO attachments
            (id, project_slug, uploader_id, filename, content_type, size_bytes, data, created_at, blob_path, includes_private_activity)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            prepared.meta.id,
            prepared.meta.project_slug,
            prepared.meta.uploader_id,
            prepared.meta.filename,
            prepared.meta.content_type,
            prepared.size_i64,
            stored_inline,
            prepared.meta.created_at,
            blob_key,
            i64::from(prepared.meta.includes_private_activity),
        ],
    )
    .map_err(|err| map_sqlite_err("insert attachment", &err))?;

    let mut moved_to: Option<PathBuf> = None;
    if let Some((tmp_path, dir)) = staged_blob {
        let final_path = dir.join(&prepared.meta.id);
        fs::rename(tmp_path, &final_path).map_err(|err| {
            let _ = fs::remove_file(tmp_path);
            storage_err("finalize attachment blob", err)
        })?;
        moved_to = Some(final_path);
    }

    Ok((prepared.meta.clone(), moved_to))
}

/// Persists attachment metadata inside an `IMMEDIATE` transaction, enforcing `max_total_bytes`
/// atomically and finalizing any staged disk blob before commit.
pub(crate) fn insert_prepared_attachment(
    conn: &mut Connection,
    prepared: &PreparedAttachment,
    inline_data: &[u8],
    staged_blob: Option<(&Path, &Path)>,
    max_total_bytes: u64,
) -> BridgeResult<AttachmentMeta> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin create_attachment tx", &err))?;

    let (meta, moved_to) =
        insert_prepared_attachment_in_tx(&tx, prepared, inline_data, staged_blob, max_total_bytes)?;

    if let Err(err) = tx.commit() {
        if let Some(final_path) = moved_to {
            let _ = fs::remove_file(final_path);
        }
        return Err(map_sqlite_err("commit create_attachment tx", &err));
    }

    Ok(meta)
}

pub(crate) fn validate_attachment_id(id: &str) -> BridgeResult<&str> {
    let trimmed = id.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(BridgeError::NotFound(format!("attachment {id}")));
    }
    Ok(trimmed)
}

/// Row loaded from `SQLite` for `get_attachment` before optional out-of-lock disk read.
pub(crate) struct AttachmentRecord {
    pub(crate) meta: AttachmentMeta,
    pub(crate) inline_data: Vec<u8>,
    pub(crate) blob_path: Option<String>,
}

pub(crate) fn load_attachment_record(
    conn: &Connection,
    id: &str,
) -> BridgeResult<AttachmentRecord> {
    let trimmed = validate_attachment_id(id)?;

    let found = conn
        .query_row(
            "SELECT a.id, a.project_slug, a.uploader_id, a.filename, a.content_type, a.size_bytes,
                    a.data, a.created_at, a.archived_at, a.blob_path,
                    (a.includes_private_activity != 0 OR EXISTS (
                        SELECT 1 FROM daily_reports r
                        WHERE r.attachment_id = a.id
                          AND r.includes_private_activity != 0
                    ))
             FROM attachments a WHERE a.id = ?1",
            params![trimmed],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, Vec<u8>>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, Option<String>>(8)?,
                    row.get::<_, Option<String>>(9)?,
                    row.get::<_, i64>(10)? != 0,
                ))
            },
        )
        .optional()
        .map_err(|err| map_sqlite_err("query attachment", &err))?;

    let Some((
        id,
        project_slug,
        uploader_id,
        filename,
        content_type,
        size_i64,
        inline_data,
        created_at,
        archived_at,
        blob_path,
        includes_private_activity,
    )) = found
    else {
        return Err(BridgeError::NotFound(format!("attachment {trimmed}")));
    };

    let size_bytes = u64::try_from(size_i64).unwrap_or(inline_data.len() as u64);
    let is_image = is_safe_inline_image(&content_type);
    let url = format!("/api/attachments/{id}");

    Ok(AttachmentRecord {
        meta: AttachmentMeta {
            id,
            project_slug,
            uploader_id,
            filename,
            content_type,
            size_bytes,
            is_image,
            url,
            created_at,
            archived_at,
            includes_private_activity,
        },
        inline_data,
        blob_path,
    })
}

/// Converts a loaded [`AttachmentRecord`] into a [`StoredAttachment`] when stored inline.
pub(crate) fn into_inline_attachment(record: AttachmentRecord) -> StoredAttachment {
    StoredAttachment {
        meta: record.meta,
        data: record.inline_data,
    }
}

pub(crate) fn set_attachment_archived(
    conn: &mut Connection,
    id: &str,
    archived: bool,
) -> BridgeResult<AttachmentMeta> {
    let trimmed = validate_attachment_id(id)?;
    let archived_at = archived.then(now_rfc3339);

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin set_attachment_archived tx", &err))?;

    let updated = tx
        .execute(
            "UPDATE attachments SET archived_at = ?1 WHERE id = ?2",
            params![archived_at, trimmed],
        )
        .map_err(|err| map_sqlite_err("update attachment archived_at", &err))?;
    if updated == 0 {
        return Err(BridgeError::NotFound(format!("attachment {trimmed}")));
    }

    let found = tx
        .query_row(
            "SELECT a.id, a.project_slug, a.uploader_id, a.filename, a.content_type, a.size_bytes,
                    a.created_at, a.archived_at,
                    (a.includes_private_activity != 0 OR EXISTS (
                        SELECT 1 FROM daily_reports r
                        WHERE r.attachment_id = a.id
                          AND r.includes_private_activity != 0
                    ))
             FROM attachments a WHERE a.id = ?1",
            params![trimmed],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, Option<String>>(7)?,
                    row.get::<_, i64>(8)? != 0,
                ))
            },
        )
        .map_err(|err| map_sqlite_err("read updated attachment meta", &err))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit set_attachment_archived tx", &err))?;

    let (
        id,
        project_slug,
        uploader_id,
        filename,
        content_type,
        size_i64,
        created_at,
        archived_at,
        includes_private_activity,
    ) = found;
    let size_bytes = u64::try_from(size_i64).unwrap_or(0);
    let is_image = is_safe_inline_image(&content_type);
    let url = format!("/api/attachments/{id}");

    Ok(AttachmentMeta {
        id,
        project_slug,
        uploader_id,
        filename,
        content_type,
        size_bytes,
        is_image,
        url,
        created_at,
        archived_at,
        includes_private_activity,
    })
}

/// Deletes an attachment row and returns its disk `blob_path` (if any) for out-of-lock unlink.
pub(crate) fn delete_attachment(conn: &mut Connection, id: &str) -> BridgeResult<Option<String>> {
    let trimmed = validate_attachment_id(id)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin delete_attachment tx", &err))?;

    let existing_blob: Option<Option<String>> = tx
        .query_row(
            "SELECT blob_path FROM attachments WHERE id = ?1",
            params![trimmed],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| map_sqlite_err("read attachment blob_path", &err))?;

    let Some(blob_path) = existing_blob else {
        return Err(BridgeError::NotFound(format!("attachment {trimmed}")));
    };

    tx.execute("DELETE FROM attachments WHERE id = ?1", params![trimmed])
        .map_err(|err| map_sqlite_err("delete attachment", &err))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit delete_attachment tx", &err))?;
    Ok(blob_path)
}
