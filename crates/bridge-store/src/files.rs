//! Files index: finds the attachments linked from messages, thread posts, item descriptions and
//! approval cards.

use std::collections::{BTreeMap, BTreeSet};

use bridge_core::{
    BridgeResult, DEFAULT_FILES_LIMIT, FileKind, FileRef, MAX_FILE_REFS, MAX_FILES_LIMIT,
    ProjectFile, ProjectFilesQuery, ProjectFilesResponse, extract_attachment_ids, file_snippet,
    thread_channel,
};
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::attachments;
use crate::helpers::{i64_to_u64, map_sqlite_err, require_non_empty};

type RefMap = BTreeMap<String, Vec<FileRef>>;

/// One text that may link attachments: `(channel, message_seq, author_id, created_at, text)`.
type Source = (String, Option<i64>, String, String, String);

const MESSAGE_SOURCES: &str = "
    SELECT channel, seq, author_id, created_at, body FROM messages
    WHERE LOWER(project_slug) = LOWER(?1)
      AND body LIKE '%/api/attachments/%'
      AND COALESCE(external_ref, '') NOT LIKE 'sendto:%'
    ORDER BY seq";

const THREAD_SOURCES: &str = "
    SELECT id, NULL, author_id, created_at, body FROM forum_threads
    WHERE LOWER(project_slug) = LOWER(?1) AND body LIKE '%/api/attachments/%'
    ORDER BY created_at, id";

const ITEM_SOURCES: &str = "
    SELECT id, NULL, author_id, created_at, description FROM work_items
    WHERE LOWER(project_slug) = LOWER(?1) AND description LIKE '%/api/attachments/%'
    ORDER BY created_at, id";

const APPROVAL_SOURCES: &str = "
    SELECT channel, message_seq, requester_id, created_at, details FROM approvals
    WHERE LOWER(project_slug) = LOWER(?1) AND details LIKE '%/api/attachments/%'
    ORDER BY created_at, id";

const METADATA_COLUMNS: &str =
    "id, uploader_id, filename, content_type, size_bytes, created_at, archived_at";

fn read_sources(conn: &Connection, sql: &str, project: &str) -> BridgeResult<Vec<Source>> {
    let mut stmt = conn
        .prepare(sql)
        .map_err(|err| map_sqlite_err("prepare file sources", &err))?;
    let rows = stmt
        .query_map(params![project], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })
        .map_err(|err| map_sqlite_err("query file sources", &err))?;
    rows.collect::<Result<_, _>>()
        .map_err(|err| map_sqlite_err("read file sources", &err))
}

/// Records each attachment linked by `source`. A source without a message (opening post,
/// description) is skipped when a message in the same channel already links the file.
fn add_refs(refs: &mut RefMap, source: Source, channel: Option<&str>) {
    let (source_channel, message_seq, author_id, created_at, text) = source;
    if channel.is_some_and(|wanted| wanted != source_channel) {
        return;
    }
    let snippet = file_snippet(&text);
    for id in extract_attachment_ids(&text) {
        let entry = refs.entry(id).or_default();
        let already_listed = entry.iter().any(|r| {
            r.channel == source_channel && (message_seq.is_none() || r.message_seq == message_seq)
        });
        if !already_listed {
            entry.push(FileRef {
                channel: source_channel.clone(),
                message_seq,
                author_id: author_id.clone(),
                created_at: created_at.clone(),
                snippet: snippet.clone(),
            });
        }
    }
}

fn collect_refs(conn: &Connection, project: &str, channel: Option<&str>) -> BridgeResult<RefMap> {
    let mut refs = RefMap::new();
    for source in read_sources(conn, MESSAGE_SOURCES, project)? {
        add_refs(&mut refs, source, channel);
    }
    for (id, seq, author, created_at, body) in read_sources(conn, THREAD_SOURCES, project)? {
        let source = (thread_channel(&id), seq, author, created_at, body);
        add_refs(&mut refs, source, channel);
    }
    for (id, seq, author, created_at, body) in read_sources(conn, ITEM_SOURCES, project)? {
        let source = (format!("item:{id}"), seq, author, created_at, body);
        add_refs(&mut refs, source, channel);
    }
    for source in read_sources(conn, APPROVAL_SOURCES, project)? {
        add_refs(&mut refs, source, channel);
    }
    Ok(refs)
}

fn row_to_file(row: &Row<'_>) -> rusqlite::Result<(ProjectFile, i64)> {
    let id: String = row.get(0)?;
    let content_type: String = row.get(3)?;
    let file = ProjectFile {
        url: format!("/api/attachments/{id}"),
        kind: FileKind::from_content_type(&content_type),
        id,
        uploader_id: row.get(1)?,
        filename: row.get(2)?,
        content_type,
        size_bytes: 0,
        created_at: row.get(5)?,
        archived_at: row.get(6)?,
        refs: Vec::new(),
    };
    Ok((file, row.get(4)?))
}

fn with_size((mut file, size): (ProjectFile, i64)) -> BridgeResult<ProjectFile> {
    file.size_bytes = i64_to_u64("size_bytes", size)?;
    Ok(file)
}

/// Loads metadata (never bytes) for the project's own uploads, unless `channel_only`, plus every
/// linked attachment, including ones uploaded under another project slug.
fn load_files(
    conn: &Connection,
    project: &str,
    refs: &RefMap,
    channel_only: bool,
    same_project_only: bool,
    include_private_activity: bool,
) -> BridgeResult<Vec<ProjectFile>> {
    let include_private = i64::from(include_private_activity);
    let mut files = Vec::new();
    let mut seen = BTreeSet::new();
    if !channel_only {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {METADATA_COLUMNS} FROM attachments
                 WHERE LOWER(project_slug) = LOWER(?1)
                   AND (?2 != 0 OR (
                       includes_private_activity = 0
                       AND NOT EXISTS (
                           SELECT 1 FROM daily_reports r
                           WHERE r.attachment_id = attachments.id
                             AND r.includes_private_activity != 0
                       )
                   ))"
            ))
            .map_err(|err| map_sqlite_err("prepare project files", &err))?;
        let rows = stmt
            .query_map(params![project, include_private], row_to_file)
            .map_err(|err| map_sqlite_err("query project files", &err))?;
        for row in rows {
            let file = with_size(row.map_err(|err| map_sqlite_err("read project file", &err))?)?;
            seen.insert(file.id.clone());
            files.push(file);
        }
    }

    let mut by_id = conn
        .prepare(&format!(
            "SELECT {METADATA_COLUMNS} FROM attachments
             WHERE id = ?1
               AND (?2 IS NULL OR LOWER(project_slug) = LOWER(?2))
               AND (?3 != 0 OR (
                   includes_private_activity = 0
                   AND NOT EXISTS (
                       SELECT 1 FROM daily_reports r
                       WHERE r.attachment_id = attachments.id
                         AND r.includes_private_activity != 0
                   )
               ))"
        ))
        .map_err(|err| map_sqlite_err("prepare linked file", &err))?;
    let owner = same_project_only.then_some(project);
    for id in refs.keys().filter(|id| !seen.contains(*id)) {
        let found = by_id
            .query_row(params![id, owner, include_private], row_to_file)
            .optional()
            .map_err(|err| map_sqlite_err("query linked file", &err))?;
        if let Some(found) = found {
            files.push(with_size(found)?);
        }
    }
    Ok(files)
}

pub(crate) fn list_project_files(
    conn: &Connection,
    query: &ProjectFilesQuery,
    max_attachment_storage_bytes: u64,
) -> BridgeResult<ProjectFilesResponse> {
    let project = require_non_empty("project_slug", &query.project_slug)?;
    let channel = query
        .channel
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty());
    let needle = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(str::to_lowercase);

    let mut refs = collect_refs(conn, project, channel)?;
    let mut files = load_files(
        conn,
        project,
        &refs,
        channel.is_some(),
        query.same_project_only,
        query.include_private_activity,
    )?;
    if let Some(needle) = needle {
        let matches = |text: &str| text.to_lowercase().contains(&needle);
        files.retain(|f| {
            matches(&f.filename)
                || matches(&f.uploader_id)
                || refs.get(&f.id).is_some_and(|shares| {
                    shares.iter().any(|r| {
                        matches(&r.channel) || matches(&r.author_id) || matches(&r.snippet)
                    })
                })
        });
    }

    let archived_total = files.iter().filter(|f| f.archived_at.is_some()).count();
    let mut counts = BTreeMap::new();
    for file in &files {
        if file.archived_at.is_none() {
            *counts.entry(file.kind).or_insert(0) += 1;
        }
    }
    files.retain(|f| f.archived_at.is_some() == query.archived);
    if !query.archived
        && let Some(kind) = query.kind
    {
        files.retain(|f| f.kind == kind);
    }
    files.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });

    let total = files.len();
    let limit = query
        .limit
        .unwrap_or(DEFAULT_FILES_LIMIT)
        .clamp(1, MAX_FILES_LIMIT);
    let mut page: Vec<ProjectFile> = files.into_iter().skip(query.offset).take(limit).collect();
    for file in &mut page {
        if let Some(mut found) = refs.remove(&file.id) {
            found.sort_by(|a, b| {
                a.created_at
                    .cmp(&b.created_at)
                    .then(a.message_seq.cmp(&b.message_seq))
            });
            found.truncate(MAX_FILE_REFS);
            file.refs = found;
        }
    }

    let storage = attachments::storage_usage(conn, max_attachment_storage_bytes, Some(project))?;

    Ok(ProjectFilesResponse {
        files: page,
        total,
        counts,
        archived_total,
        storage: Some(storage),
    })
}
