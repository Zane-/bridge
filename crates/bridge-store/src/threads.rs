//! Project-organized forum thread persistence operations.

use bridge_core::{
    BridgeError, BridgeResult, CreateThread, DEFAULT_THREAD_CATEGORY, ForumThread, ThreadFilter,
    ThreadWakeMode, UpdateThread, now_rfc3339, thread_channel,
};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params, params_from_iter};
use uuid::Uuid;

use crate::helpers::{
    bool_to_i64, decode_json, encode_json, i64_to_bool, map_sqlite_err, normalize_tags,
    require_non_empty, usize_to_i64,
};

const THREAD_COLUMNS: &str = "
    id, project_slug, title, category, body, author_id, author_model,
    pinned, locked, tags_json, reply_count, last_activity_at, created_at, archived_at, wake_mode
";

fn row_to_thread(row: &Row<'_>) -> BridgeResult<ForumThread> {
    let pinned_raw: i64 = row
        .get(7)
        .map_err(|err| map_sqlite_err("read forum_threads.pinned", &err))?;
    let locked_raw: i64 = row
        .get(8)
        .map_err(|err| map_sqlite_err("read forum_threads.locked", &err))?;
    let tags_raw: String = row
        .get(9)
        .map_err(|err| map_sqlite_err("read forum_threads.tags_json", &err))?;
    let tags = decode_json("forum_threads.tags", &tags_raw)?;
    let wake_mode_raw: Option<String> = row
        .get(14)
        .map_err(|err| map_sqlite_err("read forum_threads.wake_mode", &err))?;
    let wake_mode = wake_mode_raw
        .as_deref()
        .and_then(|s| s.parse::<ThreadWakeMode>().ok())
        .unwrap_or_default();

    Ok(ForumThread {
        id: row
            .get(0)
            .map_err(|err| map_sqlite_err("read forum_threads.id", &err))?,
        project_slug: row
            .get(1)
            .map_err(|err| map_sqlite_err("read forum_threads.project_slug", &err))?,
        title: row
            .get(2)
            .map_err(|err| map_sqlite_err("read forum_threads.title", &err))?,
        category: row
            .get(3)
            .map_err(|err| map_sqlite_err("read forum_threads.category", &err))?,
        body: row
            .get(4)
            .map_err(|err| map_sqlite_err("read forum_threads.body", &err))?,
        author_id: row
            .get(5)
            .map_err(|err| map_sqlite_err("read forum_threads.author_id", &err))?,
        author_model: row
            .get(6)
            .map_err(|err| map_sqlite_err("read forum_threads.author_model", &err))?,
        pinned: i64_to_bool(pinned_raw),
        locked: i64_to_bool(locked_raw),
        archived_at: row
            .get(13)
            .map_err(|err| map_sqlite_err("read forum_threads.archived_at", &err))?,
        wake_mode,
        tags,
        reply_count: row
            .get(10)
            .map_err(|err| map_sqlite_err("read forum_threads.reply_count", &err))?,
        last_activity_at: row
            .get(11)
            .map_err(|err| map_sqlite_err("read forum_threads.last_activity_at", &err))?,
        created_at: row
            .get(12)
            .map_err(|err| map_sqlite_err("read forum_threads.created_at", &err))?,
    })
}

pub(crate) fn fetch_thread_by_id(
    conn: &Connection,
    thread_id: &str,
) -> BridgeResult<Option<ForumThread>> {
    let sql = format!("SELECT {THREAD_COLUMNS} FROM forum_threads WHERE id = ?1");
    conn.query_row(&sql, params![thread_id], |row| Ok(row_to_thread(row)))
        .optional()
        .map_err(|err| map_sqlite_err("query forum thread by id", &err))?
        .transpose()
}

/// Creates a new project forum thread.
pub(crate) fn create_thread(conn: &mut Connection, req: CreateThread) -> BridgeResult<ForumThread> {
    let project_slug = require_non_empty("project_slug", &req.project_slug)?.to_string();
    let title = require_non_empty("title", &req.title)?.to_string();
    let author_id = require_non_empty("author_id", &req.author_id)?.to_string();
    let category = req
        .category
        .as_deref()
        .map(|cat| cat.trim().to_ascii_lowercase())
        .filter(|cat| !cat.is_empty())
        .unwrap_or_else(|| DEFAULT_THREAD_CATEGORY.to_string());
    let tags = normalize_tags(&req.tags);
    let tags_json = encode_json("forum_threads.tags", &tags)?;

    let id = Uuid::new_v4().to_string();
    let now = now_rfc3339();

    conn.execute(
        "INSERT INTO forum_threads (
            id, project_slug, title, category, body, author_id, author_model,
            pinned, locked, tags_json, reply_count, last_activity_at, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, ?9, 0, ?10, ?11)",
        params![
            id,
            project_slug,
            title,
            category,
            req.body,
            author_id,
            req.author_model,
            bool_to_i64(req.pinned),
            tags_json,
            now,
            now,
        ],
    )
    .map_err(|err| map_sqlite_err("insert forum thread", &err))?;

    Ok(ForumThread {
        id,
        project_slug,
        title,
        category,
        body: req.body,
        author_id,
        author_model: req.author_model,
        pinned: req.pinned,
        locked: false,
        archived_at: None,
        wake_mode: ThreadWakeMode::DirectMentions,
        tags,
        reply_count: 0,
        last_activity_at: now.clone(),
        created_at: now,
    })
}

/// Fetches a forum thread by ID, failing with [`BridgeError::NotFound`] when absent.
pub(crate) fn get_thread(conn: &Connection, thread_id: &str) -> BridgeResult<ForumThread> {
    let id = require_non_empty("thread_id", thread_id)?;
    fetch_thread_by_id(conn, id)?
        .ok_or_else(|| BridgeError::NotFound(format!("forum thread '{id}'")))
}

/// Lists forum threads ordered with pinned first, then most recent activity, then deterministic ID.
pub(crate) fn list_threads(
    conn: &Connection,
    filter: &ThreadFilter,
) -> BridgeResult<Vec<ForumThread>> {
    if filter.limit == Some(0) {
        return Ok(Vec::new());
    }

    let mut sql = format!("SELECT {THREAD_COLUMNS} FROM forum_threads WHERE 1 = 1");
    let mut values: Vec<Value> = Vec::new();

    if let Some(ref project_slug) = filter.project_slug {
        sql.push_str(" AND project_slug = ?");
        values.push(Value::Text(project_slug.clone()));
    }
    if let Some(category) = filter
        .category
        .as_deref()
        .map(|cat| cat.trim().to_ascii_lowercase())
        .filter(|cat| !cat.is_empty())
    {
        sql.push_str(" AND category = ?");
        values.push(Value::Text(category));
    }
    if let Some(tag) = filter
        .tag
        .as_deref()
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty())
    {
        sql.push_str(" AND EXISTS (SELECT 1 FROM json_each(tags_json) WHERE LOWER(value) = ?)");
        values.push(Value::Text(tag));
    }

    sql.push_str(" ORDER BY pinned DESC, last_activity_at DESC, rowid DESC");

    if let Some(limit) = filter.limit {
        sql.push_str(" LIMIT ?");
        values.push(Value::Integer(usize_to_i64("limit", limit)?));
    }

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare list_threads", &err))?;
    let rows = stmt
        .query_map(params_from_iter(values), |row| Ok(row_to_thread(row)))
        .map_err(|err| map_sqlite_err("query list_threads", &err))?;

    let mut threads = Vec::new();
    for row in rows {
        let parsed = row.map_err(|err| map_sqlite_err("read forum thread row", &err))?;
        threads.push(parsed?);
    }
    Ok(threads)
}

/// Applies partial updates to an existing forum thread.
pub(crate) fn update_thread(
    conn: &mut Connection,
    thread_id: &str,
    patch: UpdateThread,
) -> BridgeResult<ForumThread> {
    let id = require_non_empty("thread_id", thread_id)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin update_thread tx", &err))?;

    let mut thread = fetch_thread_by_id(&tx, id)?
        .ok_or_else(|| BridgeError::NotFound(format!("forum thread '{id}'")))?;

    let content_edited = patch.title.is_some() || patch.body.is_some();

    if let Some(title) = patch.title {
        thread.title = require_non_empty("title", &title)?.to_string();
    }
    if let Some(body) = patch.body {
        thread.body = body;
    }
    if let Some(category) = patch.category {
        thread.category = require_non_empty("category", &category)?.to_ascii_lowercase();
    }
    if let Some(tags) = patch.tags {
        thread.tags = normalize_tags(&tags);
    }
    if let Some(pinned) = patch.pinned {
        thread.pinned = pinned;
    }
    if let Some(locked) = patch.locked {
        thread.locked = locked;
    }
    if let Some(archived) = patch.archived {
        thread.archived_at = if archived {
            Some(thread.archived_at.unwrap_or_else(now_rfc3339))
        } else {
            None
        };
    }
    if let Some(wake_mode) = patch.wake_mode {
        thread.wake_mode = wake_mode;
    }
    if content_edited {
        thread.last_activity_at = now_rfc3339();
    }

    let tags_json = encode_json("forum_threads.tags", &thread.tags)?;
    tx.execute(
        "UPDATE forum_threads
         SET title = ?1, body = ?2, category = ?3, tags_json = ?4,
             pinned = ?5, locked = ?6, last_activity_at = ?7, archived_at = ?8, wake_mode = ?9
         WHERE id = ?10",
        params![
            thread.title,
            thread.body,
            thread.category,
            tags_json,
            bool_to_i64(thread.pinned),
            bool_to_i64(thread.locked),
            thread.last_activity_at,
            thread.archived_at,
            thread.wake_mode.as_str(),
            thread.id,
        ],
    )
    .map_err(|err| map_sqlite_err("update forum thread", &err))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit update_thread tx", &err))?;
    Ok(thread)
}

/// Permanently removes a forum thread, its replies (`thread:<id>`), follows, and goal links.
pub(crate) fn delete_thread(conn: &mut Connection, thread_id: &str) -> BridgeResult<ForumThread> {
    let id = require_non_empty("thread_id", thread_id)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin delete_thread tx", &err))?;

    let thread = fetch_thread_by_id(&tx, id)?
        .ok_or_else(|| BridgeError::NotFound(format!("forum thread '{id}'")))?;
    let channel = thread_channel(&thread.id);

    tx.execute(
        "DELETE FROM thread_follows WHERE thread_id = ?1",
        params![thread.id],
    )
    .map_err(|err| map_sqlite_err("delete thread follows", &err))?;
    tx.execute(
        "DELETE FROM goal_links WHERE target_kind = 'thread' AND target_id = ?1",
        params![thread.id],
    )
    .map_err(|err| map_sqlite_err("delete thread goal links", &err))?;
    tx.execute(
        "UPDATE goals SET thread_id = NULL WHERE thread_id = ?1",
        params![thread.id],
    )
    .map_err(|err| map_sqlite_err("clear goal thread_id", &err))?;
    tx.execute(
        "UPDATE goal_checkins SET thread_id = NULL WHERE thread_id = ?1",
        params![thread.id],
    )
    .map_err(|err| map_sqlite_err("clear goal_checkin thread_id", &err))?;
    tx.execute(
        "DELETE FROM messages WHERE project_slug = ?1 AND channel = ?2",
        params![thread.project_slug, channel],
    )
    .map_err(|err| map_sqlite_err("delete thread messages", &err))?;
    tx.execute(
        "DELETE FROM forum_threads WHERE id = ?1",
        params![thread.id],
    )
    .map_err(|err| map_sqlite_err("delete forum thread", &err))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit delete_thread tx", &err))?;
    Ok(thread)
}
