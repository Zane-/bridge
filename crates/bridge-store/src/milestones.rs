//! Roadmap milestones: CRUD plus server-computed work item rollups.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use bridge_core::{
    BridgeError, BridgeResult, CreateMilestone, ForumThread, ItemStatus, Milestone,
    MilestoneCounts, MilestoneStatus, SYSTEM_AUTHOR_ID, THREAD_CATEGORY_MILESTONES, ThreadWakeMode,
    UpdateMilestone, now_rfc3339, validate_target_date,
};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use uuid::Uuid;

use crate::helpers::{
    decode_json, encode_json, map_sqlite_err, parse_stored_enum, require_non_empty,
};

/// Maximum milestone title length (characters).
pub(crate) const MAX_MILESTONE_TITLE_CHARS: usize = 200;
/// Maximum milestone description length (characters).
pub(crate) const MAX_MILESTONE_DESCRIPTION_CHARS: usize = 20_000;
/// Maximum milestones per project.
pub(crate) const MAX_MILESTONES_PER_PROJECT: i64 = 500;

const MILESTONE_COLUMNS: &str = "id, project_slug, title, description, status, target_date, \
     sort_order, created_by, created_at, updated_at, thread_id, auto_drive";

fn row_to_milestone(row: &Row<'_>) -> BridgeResult<Milestone> {
    let get_str = |idx: usize, name: &str| -> BridgeResult<String> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read milestones.{name}"), &err))
    };
    let status_raw = get_str(4, "status")?;
    let auto_drive_raw: i64 = row
        .get(11)
        .map_err(|err| map_sqlite_err("read milestones.auto_drive", &err))?;
    Ok(Milestone {
        id: get_str(0, "id")?,
        project_slug: get_str(1, "project_slug")?,
        title: get_str(2, "title")?,
        description: get_str(3, "description")?,
        status: parse_stored_enum::<MilestoneStatus>("milestones.status", &status_raw)?,
        target_date: row
            .get(5)
            .map_err(|err| map_sqlite_err("read milestones.target_date", &err))?,
        sort_order: row
            .get(6)
            .map_err(|err| map_sqlite_err("read milestones.sort_order", &err))?,
        thread_id: row
            .get(10)
            .map_err(|err| map_sqlite_err("read milestones.thread_id", &err))?,
        auto_drive: auto_drive_raw != 0,
        created_by: get_str(7, "created_by")?,
        created_at: get_str(8, "created_at")?,
        updated_at: get_str(9, "updated_at")?,
        counts: MilestoneCounts::default(),
    })
}

fn validate_title(raw: &str) -> BridgeResult<String> {
    let title = require_non_empty("title", raw)?;
    if title.chars().count() > MAX_MILESTONE_TITLE_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "milestone title exceeds {MAX_MILESTONE_TITLE_CHARS} characters"
        )));
    }
    Ok(title.to_string())
}

fn validate_description(raw: &str) -> BridgeResult<String> {
    if raw.chars().count() > MAX_MILESTONE_DESCRIPTION_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "milestone description exceeds {MAX_MILESTONE_DESCRIPTION_CHARS} characters"
        )));
    }
    Ok(raw.to_string())
}

const fn is_done(status: ItemStatus) -> bool {
    matches!(status, ItemStatus::Merged | ItemStatus::Closed)
}

/// Computes rollups for every milestone in `project_slug` from one scan of the project's items.
fn compute_counts(
    conn: &Connection,
    project_slug: &str,
) -> BridgeResult<HashMap<String, MilestoneCounts>> {
    let mut stmt = conn
        .prepare("SELECT id, status, blocked_by_json, milestone_id FROM work_items WHERE project_slug = ?1")
        .map_err(|err| map_sqlite_err("prepare milestone rollup", &err))?;
    let rows = stmt
        .query_map(params![project_slug], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
            ))
        })
        .map_err(|err| map_sqlite_err("query milestone rollup", &err))?;

    let mut statuses: HashMap<String, ItemStatus> = HashMap::new();
    let mut scheduled: Vec<(String, ItemStatus, Vec<String>)> = Vec::new();
    for row in rows {
        let (id, status_raw, blocked_raw, milestone_id) =
            row.map_err(|err| map_sqlite_err("read milestone rollup row", &err))?;
        let status = parse_stored_enum::<ItemStatus>("work_items.status", &status_raw)?;
        statuses.insert(id, status);
        if let Some(milestone_id) = milestone_id {
            let blocked_by: Vec<String> = decode_json("work_items.blocked_by_json", &blocked_raw)?;
            scheduled.push((milestone_id, status, blocked_by));
        }
    }

    let mut counts: HashMap<String, MilestoneCounts> = HashMap::new();
    for (milestone_id, status, blocked_by) in scheduled {
        let entry = counts.entry(milestone_id).or_default();
        entry.total += 1;
        match status {
            ItemStatus::Merged | ItemStatus::Closed => entry.done += 1,
            ItemStatus::InProgress | ItemStatus::ChangesRequested => entry.in_progress += 1,
            ItemStatus::InReview | ItemStatus::Approved => entry.in_review += 1,
            _ => {}
        }
        let has_open_blocker = blocked_by
            .iter()
            .any(|b| statuses.get(b).is_some_and(|s| !is_done(*s)));
        if !is_done(status) && (status == ItemStatus::Blocked || has_open_blocker) {
            entry.blocked += 1;
        }
    }
    Ok(counts)
}

fn with_counts(conn: &Connection, mut milestones: Vec<Milestone>) -> BridgeResult<Vec<Milestone>> {
    let mut by_project: BTreeMap<String, HashMap<String, MilestoneCounts>> = BTreeMap::new();
    for m in &mut milestones {
        if !by_project.contains_key(&m.project_slug) {
            let counts = compute_counts(conn, &m.project_slug)?;
            by_project.insert(m.project_slug.clone(), counts);
        }
        m.counts = by_project
            .get(&m.project_slug)
            .and_then(|c| c.get(&m.id))
            .copied()
            .unwrap_or_default();
    }
    Ok(milestones)
}

fn query_milestones(conn: &Connection, project_slug: Option<&str>) -> BridgeResult<Vec<Milestone>> {
    let order = "ORDER BY project_slug ASC, sort_order ASC, created_at ASC, id ASC";
    let (sql, args): (String, Vec<String>) = match project_slug {
        Some(slug) => (
            format!("SELECT {MILESTONE_COLUMNS} FROM milestones WHERE project_slug = ?1 {order}"),
            vec![slug.to_string()],
        ),
        None => (
            format!("SELECT {MILESTONE_COLUMNS} FROM milestones {order}"),
            Vec::new(),
        ),
    };
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare list milestones", &err))?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(args), |row| {
            Ok(row_to_milestone(row))
        })
        .map_err(|err| map_sqlite_err("query list milestones", &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("read milestone row", &err))??);
    }
    with_counts(conn, out)
}

fn fetch_milestone_raw(conn: &Connection, id: &str) -> BridgeResult<Option<Milestone>> {
    let sql = format!("SELECT {MILESTONE_COLUMNS} FROM milestones WHERE id = ?1");
    conn.query_row(&sql, params![id], |row| Ok(row_to_milestone(row)))
        .optional()
        .map_err(|err| map_sqlite_err("query milestone by id", &err))?
        .transpose()
}

/// Lists a project's milestones with rollups.
pub(crate) fn list_milestones(
    conn: &Connection,
    project_slug: &str,
) -> BridgeResult<Vec<Milestone>> {
    query_milestones(conn, Some(project_slug.trim()))
}

/// Lists every project's milestones with rollups.
pub(crate) fn list_all_milestones(conn: &Connection) -> BridgeResult<Vec<Milestone>> {
    query_milestones(conn, None)
}

/// Fetches one milestone with its rollup.
pub(crate) fn get_milestone(conn: &Connection, id: &str) -> BridgeResult<Option<Milestone>> {
    let Some(m) = fetch_milestone_raw(conn, id.trim())? else {
        return Ok(None);
    };
    Ok(with_counts(conn, vec![m])?.pop())
}

fn build_milestone_thread_body(
    title: &str,
    description: &str,
    target_date: Option<&str>,
) -> String {
    let trimmed = description.trim();
    let mut body = if trimmed.is_empty() {
        format!("Dedicated tracking thread for milestone **{title}**.")
    } else {
        trimmed.to_string()
    };
    if let Some(date) = target_date {
        let _ = write!(body, "\n\n**Target date:** `{date}`");
    }
    body
}

fn insert_milestone_tracking_thread(
    tx: &Connection,
    project_slug: &str,
    title: &str,
    description: &str,
    target_date: Option<&str>,
    created_by: &str,
    now: &str,
) -> BridgeResult<ForumThread> {
    let thread_id = Uuid::new_v4().to_string();
    let thread_body = build_milestone_thread_body(title, description, target_date);
    let tags = vec!["milestone".to_string()];
    let tags_json = encode_json("forum_threads.tags", &tags)?;
    tx.execute(
        "INSERT INTO forum_threads (
            id, project_slug, title, category, body, author_id, author_model,
            pinned, locked, tags_json, reply_count, last_activity_at, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, 0, 0, ?7, 0, ?8, ?8)",
        params![
            thread_id,
            project_slug,
            title,
            THREAD_CATEGORY_MILESTONES,
            thread_body,
            created_by,
            tags_json,
            now,
        ],
    )
    .map_err(|err| map_sqlite_err("insert milestone tracking thread", &err))?;
    Ok(ForumThread {
        id: thread_id,
        project_slug: project_slug.to_string(),
        title: title.to_string(),
        category: THREAD_CATEGORY_MILESTONES.to_string(),
        body: thread_body,
        author_id: created_by.to_string(),
        author_model: None,
        pinned: false,
        locked: false,
        archived_at: None,
        wake_mode: ThreadWakeMode::DirectMentions,
        tags,
        reply_count: 0,
        last_activity_at: now.to_string(),
        created_at: now.to_string(),
    })
}

/// Idempotently creates a dedicated `milestones`-category tracking thread for every existing
/// milestone whose `thread_id` is `NULL` or blank, and updates `milestones.thread_id`.
pub(crate) fn backfill_milestone_threads(conn: &Connection) -> BridgeResult<usize> {
    let mut stmt = conn
        .prepare(
            "SELECT id, project_slug, title, description, target_date, created_by
             FROM milestones
             WHERE thread_id IS NULL OR trim(thread_id) = ''
             ORDER BY created_at ASC, id ASC",
        )
        .map_err(|err| map_sqlite_err("prepare backfill milestone threads", &err))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, String>(5)?,
            ))
        })
        .map_err(|err| map_sqlite_err("query milestones needing thread backfill", &err))?;

    let mut missing = Vec::new();
    for row in rows {
        missing
            .push(row.map_err(|err| map_sqlite_err("read milestone for thread backfill", &err))?);
    }
    drop(stmt);

    if missing.is_empty() {
        return Ok(0);
    }

    conn.execute_batch("SAVEPOINT backfill_milestone_threads")
        .map_err(|err| map_sqlite_err("begin backfill_milestone_threads savepoint", &err))?;

    let result = (|| -> BridgeResult<usize> {
        let now = now_rfc3339();
        let mut backfilled = 0usize;
        for (id, project_slug, title, description, target_date, created_by) in missing {
            let author_id = if created_by.trim().is_empty() {
                SYSTEM_AUTHOR_ID
            } else {
                created_by.trim()
            };
            let thread = insert_milestone_tracking_thread(
                conn,
                &project_slug,
                &title,
                &description,
                target_date.as_deref(),
                author_id,
                &now,
            )?;
            let updated = conn
                .execute(
                    "UPDATE milestones
                     SET thread_id = ?1
                     WHERE id = ?2 AND (thread_id IS NULL OR trim(thread_id) = '')",
                    params![thread.id, id],
                )
                .map_err(|err| map_sqlite_err("update backfilled milestone thread_id", &err))?;
            if updated > 0 {
                backfilled += 1;
            } else {
                conn.execute(
                    "DELETE FROM forum_threads WHERE id = ?1",
                    params![thread.id],
                )
                .map_err(|err| map_sqlite_err("delete orphan backfilled milestone thread", &err))?;
            }
        }
        Ok(backfilled)
    })();

    match result {
        Ok(count) => {
            conn.execute_batch("RELEASE SAVEPOINT backfill_milestone_threads")
                .map_err(|err| {
                    map_sqlite_err("release backfill_milestone_threads savepoint", &err)
                })?;
            Ok(count)
        }
        Err(err) => {
            let _ = conn.execute_batch(
                "ROLLBACK TO SAVEPOINT backfill_milestone_threads;
                 RELEASE SAVEPOINT backfill_milestone_threads;",
            );
            Err(err)
        }
    }
}

/// Creates a milestone (appended after the project's last milestone unless `sort_order` is set)
/// and atomically creates its dedicated `milestones` tracking forum thread.
pub(crate) fn create_milestone(
    conn: &mut Connection,
    input: &CreateMilestone,
) -> BridgeResult<(Milestone, ForumThread)> {
    let project_slug = require_non_empty("project_slug", &input.project_slug)?.to_string();
    let created_by = require_non_empty("created_by", &input.created_by)?.to_string();
    let title = validate_title(&input.title)?;
    let description = validate_description(&input.description)?;
    let target_date = input
        .target_date
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(validate_target_date)
        .transpose()?;
    let status = input.status.unwrap_or_default();

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin create_milestone tx", &err))?;
    let project_exists: i64 = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE slug = ?1)",
            params![project_slug],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("check milestone project", &err))?;
    if project_exists == 0 {
        return Err(BridgeError::NotFound(format!("project '{project_slug}'")));
    }
    let (existing, max_order): (i64, Option<i64>) = tx
        .query_row(
            "SELECT COUNT(*), MAX(sort_order) FROM milestones WHERE project_slug = ?1",
            params![project_slug],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|err| map_sqlite_err("count project milestones", &err))?;
    if existing >= MAX_MILESTONES_PER_PROJECT {
        return Err(BridgeError::InvalidInput(format!(
            "project '{project_slug}' already has {MAX_MILESTONES_PER_PROJECT} milestones"
        )));
    }
    let sort_order = input
        .sort_order
        .unwrap_or_else(|| max_order.map_or(0, |m| m.saturating_add(1)));

    let id = Uuid::new_v4().to_string();
    let now = now_rfc3339();
    let thread = insert_milestone_tracking_thread(
        &tx,
        &project_slug,
        &title,
        &description,
        target_date.as_deref(),
        &created_by,
        &now,
    )?;

    tx.execute(
        "INSERT INTO milestones (
            id, project_slug, title, description, status, target_date,
            sort_order, thread_id, auto_drive, created_by, created_at, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11)",
        params![
            id,
            project_slug,
            title,
            description,
            status.as_str(),
            target_date,
            sort_order,
            thread.id,
            i64::from(input.auto_drive),
            created_by,
            now,
        ],
    )
    .map_err(|err| map_sqlite_err("insert milestone", &err))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit create_milestone tx", &err))?;

    let milestone = Milestone {
        id,
        project_slug,
        title,
        description,
        status,
        target_date,
        sort_order,
        thread_id: Some(thread.id.clone()),
        auto_drive: input.auto_drive,
        created_by,
        created_at: now.clone(),
        updated_at: now,
        counts: MilestoneCounts::default(),
    };
    Ok((milestone, thread))
}

/// Applies a partial update to a milestone.
pub(crate) fn update_milestone(
    conn: &mut Connection,
    id: &str,
    patch: UpdateMilestone,
) -> BridgeResult<Milestone> {
    let id = require_non_empty("milestone_id", id)?.to_string();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin update_milestone tx", &err))?;
    let mut m = fetch_milestone_raw(&tx, &id)?
        .ok_or_else(|| BridgeError::NotFound(format!("milestone '{id}'")))?;

    if let Some(title) = patch.title {
        m.title = validate_title(&title)?;
    }
    if let Some(description) = patch.description {
        m.description = validate_description(&description)?;
    }
    if let Some(status) = patch.status {
        m.status = status;
    }
    if patch.clear_target_date {
        m.target_date = None;
    } else if let Some(raw) = patch.target_date {
        m.target_date = if raw.trim().is_empty() {
            None
        } else {
            Some(validate_target_date(&raw)?)
        };
    }
    if let Some(order) = patch.sort_order {
        m.sort_order = order;
    }
    if let Some(auto_drive) = patch.auto_drive {
        m.auto_drive = auto_drive;
    }
    m.updated_at = now_rfc3339();

    tx.execute(
        "UPDATE milestones
         SET title = ?1, description = ?2, status = ?3, target_date = ?4, sort_order = ?5,
             auto_drive = ?6, updated_at = ?7
         WHERE id = ?8",
        params![
            m.title,
            m.description,
            m.status.as_str(),
            m.target_date,
            m.sort_order,
            i64::from(m.auto_drive),
            m.updated_at,
            m.id,
        ],
    )
    .map_err(|err| map_sqlite_err("update milestone", &err))?;
    let mut out = with_counts(&tx, vec![m])?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit update_milestone tx", &err))?;
    out.pop()
        .ok_or_else(|| BridgeError::Storage("milestone rollup vanished".to_string()))
}

/// Deletes a milestone and unschedules its items atomically. Returns `(project_slug, unscheduled)`.
pub(crate) fn delete_milestone(conn: &mut Connection, id: &str) -> BridgeResult<(String, usize)> {
    let id = require_non_empty("milestone_id", id)?.to_string();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin delete_milestone tx", &err))?;
    let project_slug: String = tx
        .query_row(
            "SELECT project_slug FROM milestones WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| map_sqlite_err("query milestone for delete", &err))?
        .ok_or_else(|| BridgeError::NotFound(format!("milestone '{id}'")))?;
    let unscheduled = tx
        .execute(
            "UPDATE work_items SET milestone_id = NULL, updated_at = ?2 WHERE milestone_id = ?1",
            params![id, now_rfc3339()],
        )
        .map_err(|err| map_sqlite_err("unschedule milestone items", &err))?;
    tx.execute(
        "DELETE FROM goal_links WHERE target_kind = 'milestone' AND target_id = ?1",
        params![id],
    )
    .map_err(|err| map_sqlite_err("remove milestone goal_links", &err))?;
    tx.execute("DELETE FROM milestones WHERE id = ?1", params![id])
        .map_err(|err| map_sqlite_err("delete milestone", &err))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit delete_milestone tx", &err))?;
    Ok((project_slug, unscheduled))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use rusqlite::Connection;

    use super::backfill_milestone_threads;
    use crate::schema::init_schema;

    #[test]
    fn backfill_milestone_threads_deletes_orphan_thread_when_concurrent_writer_wins() {
        let conn = Connection::open_in_memory().unwrap();
        init_schema(&conn).unwrap();

        conn.execute(
            "INSERT INTO milestones (id, project_slug, title, description, status, sort_order,
                                     thread_id, auto_drive, created_by, created_at, updated_at)
             VALUES ('ms-race', 'alpha', 'Race milestone', '', 'active', 0, NULL, 0, 'owner',
                     '2026-12-30T00:00:00Z', '2026-12-30T00:00:00Z')",
            [],
        )
        .unwrap();

        // Simulate a concurrent process populating `milestones.thread_id` right after
        // `backfill_milestone_threads` inserts its candidate thread, before its UPDATE runs.
        conn.execute_batch(
            "CREATE TEMP TRIGGER simulate_concurrent_backfill_winner
             AFTER INSERT ON forum_threads
             WHEN new.category = 'milestones' BEGIN
                 UPDATE milestones
                 SET thread_id = 'winner-thread-id'
                 WHERE id = 'ms-race' AND (thread_id IS NULL OR trim(thread_id) = '');
             END;",
        )
        .unwrap();

        let backfilled = backfill_milestone_threads(&conn).unwrap();
        assert_eq!(backfilled, 0);

        let stored_tid: String = conn
            .query_row(
                "SELECT thread_id FROM milestones WHERE id = 'ms-race'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored_tid, "winner-thread-id");

        let thread_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM forum_threads", [], |row| row.get(0))
            .unwrap();
        assert_eq!(
            thread_count, 0,
            "orphan candidate thread must be deleted when UPDATE affects 0 rows"
        );
    }
}
