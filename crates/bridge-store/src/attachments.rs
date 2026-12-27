//! Persistent attachment storage in `SQLite` with strict MIME and size validation.

use std::collections::{BTreeSet, HashMap};

use bridge_core::{
    AttachmentCategory, AttachmentFilter, AttachmentMeta, AttachmentReference, BridgeError,
    BridgeResult, CreateAttachment, IndexedAttachment, MAX_ATTACHMENT_BYTES, StoredAttachment,
    now_rfc3339, thread_channel,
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
    })
}

pub(crate) fn get_attachment(conn: &Connection, id: &str) -> BridgeResult<StoredAttachment> {
    let trimmed = id.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(BridgeError::NotFound(format!("attachment {id}")));
    }

    let found = conn
        .query_row(
            "SELECT id, project_slug, uploader_id, filename, content_type, size_bytes, data, created_at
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
                Ok((
                    id,
                    project_slug,
                    uploader_id,
                    filename,
                    content_type,
                    size_i64,
                    data,
                    created_at,
                ))
            },
        )
        .optional()
        .map_err(|err| map_sqlite_err("query attachment", &err))?;

    let Some((id, project_slug, uploader_id, filename, content_type, size_i64, data, created_at)) =
        found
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
        },
        data,
    })
}

const MAX_REFS_PER_ATTACHMENT: usize = 8;
const MAX_SNIPPET_CHARS: usize = 140;
const MAX_INDEXED_ATTACHMENTS: usize = 200;
const DEFAULT_INDEXED_ATTACHMENTS: usize = 100;
const MAX_SCANNED_REF_ROWS: i64 = 1_000;

fn extract_attachment_ids(body: &str) -> BTreeSet<String> {
    const NEEDLE: &str = "/api/attachments/";
    let mut ids = BTreeSet::new();
    let mut rest = body;
    while let Some(pos) = rest.find(NEEDLE) {
        let after = &rest[pos + NEEDLE.len()..];
        let id: String = after
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
            .take(64)
            .collect();
        let id_len = id.len();
        if id_len >= 8 {
            ids.insert(id);
        }
        rest = &after[id_len..];
    }
    ids
}

fn compact_snippet(body: &str) -> String {
    let single_line = body
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("!["))
        .collect::<Vec<_>>()
        .join(" ");
    let source = if single_line.is_empty() {
        body.trim()
    } else {
        single_line.as_str()
    };
    let mut chars = source.chars();
    let head: String = chars.by_ref().take(MAX_SNIPPET_CHARS).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

#[allow(clippy::too_many_lines)]
fn collect_references(
    conn: &Connection,
    project_slug: Option<&str>,
    channel_filter: Option<&str>,
) -> BridgeResult<HashMap<String, Vec<AttachmentReference>>> {
    let mut map: HashMap<String, Vec<AttachmentReference>> = HashMap::new();
    let mut seen: BTreeSet<(String, String, Option<i64>)> = BTreeSet::new();

    let push_ref = |att_id: String,
                    reference: AttachmentReference,
                    map: &mut HashMap<String, Vec<AttachmentReference>>,
                    seen: &mut BTreeSet<(String, String, Option<i64>)>| {
        let key = (
            att_id.clone(),
            reference.channel.to_ascii_lowercase(),
            reference.message_seq,
        );
        if !seen.insert(key) {
            return;
        }
        let list = map.entry(att_id).or_default();
        if list.len() < MAX_REFS_PER_ATTACHMENT {
            list.push(reference);
        }
    };

    // 1. Scan messages referencing `/api/attachments/<id>` (newest first).
    let mut msg_stmt = conn
        .prepare(
            "SELECT channel, seq, author_id, body, created_at
             FROM messages
             WHERE body LIKE '%/api/attachments/%'
               AND (?1 IS NULL OR project_slug = ?1)
               AND (?2 IS NULL OR LOWER(channel) = LOWER(?2))
             ORDER BY seq DESC
             LIMIT ?3",
        )
        .map_err(|err| map_sqlite_err("prepare attachment message refs", &err))?;
    let msg_rows = msg_stmt
        .query_map(
            params![project_slug, channel_filter, MAX_SCANNED_REF_ROWS],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )
        .map_err(|err| map_sqlite_err("query attachment message refs", &err))?;
    for row in msg_rows {
        let (channel, seq, author_id, body, created_at) =
            row.map_err(|err| map_sqlite_err("read attachment message ref", &err))?;
        let snippet = compact_snippet(&body);
        for att_id in extract_attachment_ids(&body) {
            push_ref(
                att_id,
                AttachmentReference {
                    channel: channel.clone(),
                    message_seq: Some(seq),
                    author_id: author_id.clone(),
                    snippet: snippet.clone(),
                    created_at: created_at.clone(),
                },
                &mut map,
                &mut seen,
            );
        }
    }

    // 2. Scan forum thread opening posts (channel = `thread:<id>`).
    let thread_id_filter = channel_filter.and_then(|c| c.strip_prefix("thread:"));
    if channel_filter.is_none() || thread_id_filter.is_some() {
        let mut th_stmt = conn
            .prepare(
                "SELECT id, author_id, title, body, created_at
                 FROM forum_threads
                 WHERE body LIKE '%/api/attachments/%'
                   AND (?1 IS NULL OR project_slug = ?1)
                   AND (?2 IS NULL OR id = ?2)
                 ORDER BY created_at DESC
                 LIMIT ?3",
            )
            .map_err(|err| map_sqlite_err("prepare attachment thread refs", &err))?;
        let th_rows = th_stmt
            .query_map(
                params![project_slug, thread_id_filter, MAX_SCANNED_REF_ROWS],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                },
            )
            .map_err(|err| map_sqlite_err("query attachment thread refs", &err))?;
        for row in th_rows {
            let (tid, author_id, title, body, created_at) =
                row.map_err(|err| map_sqlite_err("read attachment thread ref", &err))?;
            let channel = thread_channel(&tid);
            let snippet = compact_snippet(if title.trim().is_empty() {
                &body
            } else {
                &title
            });
            for att_id in extract_attachment_ids(&body) {
                push_ref(
                    att_id,
                    AttachmentReference {
                        channel: channel.clone(),
                        message_seq: None,
                        author_id: author_id.clone(),
                        snippet: snippet.clone(),
                        created_at: created_at.clone(),
                    },
                    &mut map,
                    &mut seen,
                );
            }
        }
    }

    Ok(map)
}

pub(crate) fn list_attachments(
    conn: &Connection,
    filter: &AttachmentFilter,
) -> BridgeResult<Vec<IndexedAttachment>> {
    let project_slug = filter
        .project_slug
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let channel_filter = filter
        .channel
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let needle = filter
        .query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let limit = filter
        .limit
        .unwrap_or(DEFAULT_INDEXED_ATTACHMENTS)
        .clamp(1, MAX_INDEXED_ATTACHMENTS);

    let mut refs_by_id = collect_references(conn, project_slug, channel_filter)?;

    // Intentionally excludes the BLOB `data` column.
    let mut stmt = conn
        .prepare(
            "SELECT id, project_slug, uploader_id, filename, content_type, size_bytes, created_at
             FROM attachments
             WHERE (?1 IS NULL OR project_slug = ?1)
             ORDER BY created_at DESC, id DESC
             LIMIT ?2",
        )
        .map_err(|err| map_sqlite_err("prepare list_attachments", &err))?;

    let scan_limit = if channel_filter.is_some() || filter.category.is_some() || needle.is_some() {
        1_000_i64
    } else {
        i64::try_from(limit).unwrap_or(i64::MAX)
    };

    let rows = stmt
        .query_map(params![project_slug, scan_limit], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, String>(6)?,
            ))
        })
        .map_err(|err| map_sqlite_err("query list_attachments", &err))?;

    let mut out = Vec::new();
    for row in rows {
        let (id, proj, uploader_id, filename, content_type, size_i64, created_at) =
            row.map_err(|err| map_sqlite_err("read list_attachments row", &err))?;
        let references = refs_by_id.remove(&id).unwrap_or_default();
        if channel_filter.is_some() && references.is_empty() {
            continue;
        }
        let is_image = is_safe_inline_image(&content_type);
        let category = AttachmentCategory::classify(&content_type, &filename, is_image);
        if let Some(want) = filter.category
            && category != want
        {
            continue;
        }
        if let Some(ref q) = needle {
            let meta_match = filename.to_ascii_lowercase().contains(q)
                || uploader_id.to_ascii_lowercase().contains(q)
                || content_type.to_ascii_lowercase().contains(q)
                || category.as_str().contains(q);
            let ref_match = references.iter().any(|r| {
                r.channel.to_ascii_lowercase().contains(q)
                    || r.author_id.to_ascii_lowercase().contains(q)
                    || r.snippet.to_ascii_lowercase().contains(q)
            });
            if !meta_match && !ref_match {
                continue;
            }
        }
        let size_bytes = u64::try_from(size_i64.max(0)).unwrap_or(0);
        let url = format!("/api/attachments/{id}");
        out.push(IndexedAttachment {
            meta: AttachmentMeta {
                id,
                project_slug: proj,
                uploader_id,
                filename,
                content_type,
                size_bytes,
                is_image,
                url,
                created_at,
            },
            category,
            references,
        });
        if out.len() >= limit {
            break;
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use bridge_core::{BridgeStore, CreateThread, MessageSource, PostMessage};

    use super::*;
    use crate::SqliteStore;

    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn lists_categorizes_filters_by_thread_and_searches_attachments() {
        let store = SqliteStore::open_in_memory().expect("open store");

        let shot = store
            .create_attachment(CreateAttachment {
                project_slug: "bridge".into(),
                uploader_id: "zane".into(),
                filename: "topbar-screenshot.png".into(),
                content_type: "image/png".into(),
                data: vec![1, 2, 3, 4],
            })
            .await
            .expect("upload png");
        let mockup = store
            .create_attachment(CreateAttachment {
                project_slug: "bridge".into(),
                uploader_id: "neon-mac".into(),
                filename: "files-view.html".into(),
                content_type: "text/html".into(),
                data: b"<h1>Mockup</h1>".to_vec(),
            })
            .await
            .expect("upload html");
        let plan = store
            .create_attachment(CreateAttachment {
                project_slug: "bridge".into(),
                uploader_id: "opus-mac".into(),
                filename: "goals-plan.md".into(),
                content_type: "text/markdown".into(),
                data: b"# Goals".to_vec(),
            })
            .await
            .expect("upload md");
        let artifact = store
            .create_attachment(CreateAttachment {
                project_slug: "bridge".into(),
                uploader_id: "neon-mac".into(),
                filename: "bench-output.json".into(),
                content_type: "application/json".into(),
                data: b"{}".to_vec(),
            })
            .await
            .expect("upload json");

        let thread = store
            .create_thread(CreateThread {
                project_slug: "bridge".into(),
                title: "Files View RFC".into(),
                category: Some("architecture".into()),
                body: format!("Opening mockup: [files-view.html]({})", mockup.url),
                author_id: "zane".into(),
                author_model: None,
                pinned: false,
                tags: vec![],
            })
            .await
            .expect("create thread");
        let th_ch = thread_channel(&thread.id);

        store
            .post_message(PostMessage {
                project_slug: "bridge".into(),
                channel: th_ch.clone(),
                author_id: "zane".into(),
                author_display: None,
                author_role: None,
                body: format!("Screenshot attached ![shot]({})", shot.url),
                mentions: vec![],
                source: MessageSource::Web,
                external_ref: None,
            })
            .await
            .expect("post thread reply");
        store
            .post_message(PostMessage {
                project_slug: "bridge".into(),
                channel: "general".into(),
                author_id: "opus-mac".into(),
                author_display: None,
                author_role: None,
                body: format!("Plan doc [goals-plan.md]({})", plan.url),
                mentions: vec![],
                source: MessageSource::Mcp,
                external_ref: None,
            })
            .await
            .expect("post plan msg");
        store
            .post_message(PostMessage {
                project_slug: "bridge".into(),
                channel: "general".into(),
                author_id: "neon-mac".into(),
                author_display: None,
                author_role: None,
                body: format!("Benchmark artifact [bench]({})", artifact.url),
                mentions: vec![],
                source: MessageSource::Mcp,
                external_ref: None,
            })
            .await
            .expect("post bench msg");

        // Thread-scoped view includes OP mockup + reply screenshot, NOT general attachments.
        let thread_files = store
            .list_attachments(AttachmentFilter {
                project_slug: Some("bridge".into()),
                channel: Some(th_ch),
                ..AttachmentFilter::default()
            })
            .await
            .expect("list thread files");
        let th_names: BTreeSet<&str> = thread_files
            .iter()
            .map(|a| a.meta.filename.as_str())
            .collect();
        assert_eq!(
            th_names,
            BTreeSet::from(["files-view.html", "topbar-screenshot.png"])
        );

        // Project-wide listing classifies all 4 categories cleanly.
        let all = store
            .list_attachments(AttachmentFilter {
                project_slug: Some("bridge".into()),
                ..AttachmentFilter::default()
            })
            .await
            .expect("list all");
        assert_eq!(all.len(), 4);
        let cat_of = |name: &str| {
            all.iter()
                .find(|a| a.meta.filename == name)
                .expect("found")
                .category
        };
        assert_eq!(cat_of("topbar-screenshot.png"), AttachmentCategory::Media);
        assert_eq!(cat_of("files-view.html"), AttachmentCategory::Mockup);
        assert_eq!(cat_of("goals-plan.md"), AttachmentCategory::Plan);
        assert_eq!(cat_of("bench-output.json"), AttachmentCategory::Artifact);

        // Search finds by message snippet / uploader / filename.
        let search = store
            .list_attachments(AttachmentFilter {
                project_slug: Some("bridge".into()),
                query: Some("bench".into()),
                ..AttachmentFilter::default()
            })
            .await
            .expect("search");
        assert_eq!(search.len(), 1);
        assert_eq!(search[0].meta.filename, "bench-output.json");
    }
}
