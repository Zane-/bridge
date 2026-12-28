//! Persistent attachment storage in `SQLite` with strict MIME and size validation.

use bridge_core::{
    AttachmentMeta, BridgeError, BridgeResult, CreateAttachment, MAX_ATTACHMENT_BYTES,
    StoredAttachment, now_rfc3339,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use uuid::Uuid;

use crate::helpers::{map_sqlite_err, require_non_empty};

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
        "text/plain" => return "text/plain".to_string(),
        "text/markdown" => return "text/markdown".to_string(),
        "text/html" => return "text/html".to_string(),
        "application/json" => return "application/json".to_string(),
        "text/csv" => return "text/csv".to_string(),
        _ => {}
    }

    let ext = std::path::Path::new(filename)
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
        Some("md") => "text/markdown".to_string(),
        Some("html" | "htm") => "text/html".to_string(),
        Some("json") => "application/json".to_string(),
        Some("csv") => "text/csv".to_string(),
        Some("txt" | "log") => "text/plain".to_string(),
        _ => "application/octet-stream".to_string(),
    }
}

fn sanitize_filename(raw: &str) -> String {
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

pub(crate) fn create_attachment(
    conn: &mut Connection,
    input: &CreateAttachment,
) -> BridgeResult<AttachmentMeta> {
    let project_slug = require_non_empty("project_slug", &input.project_slug)?.to_string();
    let uploader_id = require_non_empty("uploader_id", &input.uploader_id)?.to_string();
    if input.data.is_empty() {
        return Err(BridgeError::InvalidInput(
            "attachment data must not be empty".to_string(),
        ));
    }
    if input.data.len() > MAX_ATTACHMENT_BYTES {
        return Err(BridgeError::InvalidInput(format!(
            "attachment exceeds maximum size of {MAX_ATTACHMENT_BYTES} bytes"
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

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin create_attachment tx", &err))?;

    tx.execute(
        "INSERT INTO attachments
            (id, project_slug, uploader_id, filename, content_type, size_bytes, data, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            id,
            project_slug,
            uploader_id,
            filename,
            content_type,
            size_i64,
            input.data,
            created_at
        ],
    )
    .map_err(|err| map_sqlite_err("insert attachment", &err))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit create_attachment tx", &err))?;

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
        archived_at: None,
    })
}

fn validate_attachment_id(id: &str) -> BridgeResult<&str> {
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

pub(crate) fn get_attachment(conn: &Connection, id: &str) -> BridgeResult<StoredAttachment> {
    let trimmed = validate_attachment_id(id)?;

    let found = conn
        .query_row(
            "SELECT id, project_slug, uploader_id, filename, content_type, size_bytes, data, created_at, archived_at
             FROM attachments WHERE id = ?1",
            params![trimmed],
            |row| {
                let id: String = row.get(0)?;
                let project_slug: String = row.get(1)?;
                let uploader_id: String = row.get(2)?;
                let filename: String = row.get(3)?;
                let content_type: String = row.get(4)?;
                let size_i64: i64 = row.get(5)?;
                let data: Vec<u8> = row.get(6)?;
                let created_at: String = row.get(7)?;
                let archived_at: Option<String> = row.get(8)?;
                Ok((
                    id,
                    project_slug,
                    uploader_id,
                    filename,
                    content_type,
                    size_i64,
                    data,
                    created_at,
                    archived_at,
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
        data,
        created_at,
        archived_at,
    )) = found
    else {
        return Err(BridgeError::NotFound(format!("attachment {trimmed}")));
    };

    let size_bytes = u64::try_from(size_i64).unwrap_or(data.len() as u64);
    let is_image = is_safe_inline_image(&content_type);
    let url = format!("/api/attachments/{id}");

    Ok(StoredAttachment {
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
        },
        data,
    })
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
            "SELECT id, project_slug, uploader_id, filename, content_type, size_bytes, created_at, archived_at
             FROM attachments WHERE id = ?1",
            params![trimmed],
            |row| {
                let id: String = row.get(0)?;
                let project_slug: String = row.get(1)?;
                let uploader_id: String = row.get(2)?;
                let filename: String = row.get(3)?;
                let content_type: String = row.get(4)?;
                let size_i64: i64 = row.get(5)?;
                let created_at: String = row.get(6)?;
                let archived_at: Option<String> = row.get(7)?;
                Ok((
                    id,
                    project_slug,
                    uploader_id,
                    filename,
                    content_type,
                    size_i64,
                    created_at,
                    archived_at,
                ))
            },
        )
        .map_err(|err| map_sqlite_err("read updated attachment meta", &err))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit set_attachment_archived tx", &err))?;

    let (id, project_slug, uploader_id, filename, content_type, size_i64, created_at, archived_at) =
        found;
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
    })
}

pub(crate) fn delete_attachment(conn: &mut Connection, id: &str) -> BridgeResult<()> {
    let trimmed = validate_attachment_id(id)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin delete_attachment tx", &err))?;
    let deleted = tx
        .execute("DELETE FROM attachments WHERE id = ?1", params![trimmed])
        .map_err(|err| map_sqlite_err("delete attachment", &err))?;
    if deleted == 0 {
        return Err(BridgeError::NotFound(format!("attachment {trimmed}")));
    }
    tx.commit()
        .map_err(|err| map_sqlite_err("commit delete_attachment tx", &err))?;
    Ok(())
}
