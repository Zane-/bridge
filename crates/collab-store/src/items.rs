//! Work item CRUD, lookup, filtering, atomic lease claiming, and release.

use collab_core::{
    ClaimItem, CollabError, CollabResult, CreateItem, DEFAULT_LEASE_SECS, ItemFilter, ItemKind,
    ItemStatus, Priority, ReleaseItem, UpdateItem, WorkItem, format_timestamp, is_expired,
    now_rfc3339, now_utc, rfc3339_after_secs_from,
};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params, params_from_iter};
use uuid::Uuid;

use crate::helpers::{
    i64_to_u64, is_unique_violation, map_sqlite_err, parse_stored_enum, require_non_empty,
    u64_to_i64, usize_to_i64,
};

pub(crate) const ITEM_COLUMNS: &str = "
    id, project_slug, external_id, title, kind, status, priority, description,
    author_id, author_model, assignee_id, lease_expires_at, lease_note,
    pr_number, pr_url, branch, head_sha, checks_status, created_at, updated_at
";

pub(crate) fn row_to_item(row: &Row<'_>) -> CollabResult<WorkItem> {
    let kind_raw: String = row
        .get(4)
        .map_err(|err| map_sqlite_err("read work_items.kind", &err))?;
    let status_raw: String = row
        .get(5)
        .map_err(|err| map_sqlite_err("read work_items.status", &err))?;
    let priority_raw: String = row
        .get(6)
        .map_err(|err| map_sqlite_err("read work_items.priority", &err))?;
    let pr_number_raw: Option<i64> = row
        .get(13)
        .map_err(|err| map_sqlite_err("read work_items.pr_number", &err))?;
    let pr_number = pr_number_raw
        .map(|val| i64_to_u64("work_items.pr_number", val))
        .transpose()?;

    Ok(WorkItem {
        id: row
            .get(0)
            .map_err(|err| map_sqlite_err("read work_items.id", &err))?,
        project_slug: row
            .get(1)
            .map_err(|err| map_sqlite_err("read work_items.project_slug", &err))?,
        external_id: row
            .get(2)
            .map_err(|err| map_sqlite_err("read work_items.external_id", &err))?,
        title: row
            .get(3)
            .map_err(|err| map_sqlite_err("read work_items.title", &err))?,
        kind: parse_stored_enum::<ItemKind>("work_items.kind", &kind_raw)?,
        status: parse_stored_enum::<ItemStatus>("work_items.status", &status_raw)?,
        priority: parse_stored_enum::<Priority>("work_items.priority", &priority_raw)?,
        description: row
            .get(7)
            .map_err(|err| map_sqlite_err("read work_items.description", &err))?,
        author_id: row
            .get(8)
            .map_err(|err| map_sqlite_err("read work_items.author_id", &err))?,
        author_model: row
            .get(9)
            .map_err(|err| map_sqlite_err("read work_items.author_model", &err))?,
        assignee_id: row
            .get(10)
            .map_err(|err| map_sqlite_err("read work_items.assignee_id", &err))?,
        lease_expires_at: row
            .get(11)
            .map_err(|err| map_sqlite_err("read work_items.lease_expires_at", &err))?,
        lease_note: row
            .get(12)
            .map_err(|err| map_sqlite_err("read work_items.lease_note", &err))?,
        pr_number,
        pr_url: row
            .get(14)
            .map_err(|err| map_sqlite_err("read work_items.pr_url", &err))?,
        branch: row
            .get(15)
            .map_err(|err| map_sqlite_err("read work_items.branch", &err))?,
        head_sha: row
            .get(16)
            .map_err(|err| map_sqlite_err("read work_items.head_sha", &err))?,
        checks_status: row
            .get(17)
            .map_err(|err| map_sqlite_err("read work_items.checks_status", &err))?,
        created_at: row
            .get(18)
            .map_err(|err| map_sqlite_err("read work_items.created_at", &err))?,
        updated_at: row
            .get(19)
            .map_err(|err| map_sqlite_err("read work_items.updated_at", &err))?,
    })
}

pub(crate) fn fetch_item_by_id(conn: &Connection, item_id: &str) -> CollabResult<Option<WorkItem>> {
    let sql = format!("SELECT {ITEM_COLUMNS} FROM work_items WHERE id = ?1");
    conn.query_row(&sql, params![item_id], |row| Ok(row_to_item(row)))
        .optional()
        .map_err(|err| map_sqlite_err("query work item by id", &err))?
        .transpose()
}

/// Inserts a new work item.
pub(crate) fn create_item(conn: &mut Connection, input: CreateItem) -> CollabResult<WorkItem> {
    let project_slug = require_non_empty("project_slug", &input.project_slug)?.to_string();
    let title = require_non_empty("title", &input.title)?.to_string();
    let author_id = require_non_empty("author_id", &input.author_id)?.to_string();
    let status = input.status.unwrap_or(ItemStatus::Ready);
    let pr_number_i64 = input
        .pr_number
        .map(|num| u64_to_i64("pr_number", num))
        .transpose()?;

    let id = Uuid::new_v4().to_string();
    let now = now_rfc3339();

    let insert_result = conn.execute(
        "INSERT INTO work_items (
            id, project_slug, external_id, title, kind, status, priority, description,
            author_id, author_model, assignee_id, lease_expires_at, lease_note,
            pr_number, pr_url, branch, head_sha, checks_status, created_at, updated_at
        ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
            ?9, ?10, NULL, NULL, NULL,
            ?11, ?12, ?13, ?14, ?15, ?16, ?17
        )",
        params![
            id,
            project_slug,
            input.external_id,
            title,
            input.kind.as_str(),
            status.as_str(),
            input.priority.as_str(),
            input.description,
            author_id,
            input.author_model,
            pr_number_i64,
            input.pr_url,
            input.branch,
            input.head_sha,
            input.checks_status,
            now,
            now,
        ],
    );

    if let Err(err) = insert_result {
        if is_unique_violation(&err) {
            return Err(CollabError::InvalidInput(format!(
                "work item already exists for project '{project_slug}' PR {:?}",
                input.pr_number
            )));
        }
        return Err(map_sqlite_err("insert work item", &err));
    }

    Ok(WorkItem {
        id,
        project_slug,
        external_id: input.external_id,
        title,
        kind: input.kind,
        status,
        priority: input.priority,
        description: input.description,
        author_id,
        author_model: input.author_model,
        assignee_id: None,
        lease_expires_at: None,
        lease_note: None,
        pr_number: input.pr_number,
        pr_url: input.pr_url,
        branch: input.branch,
        head_sha: input.head_sha,
        checks_status: input.checks_status,
        created_at: now.clone(),
        updated_at: now,
    })
}

/// Applies a partial update patch to an existing work item.
pub(crate) fn update_item(
    conn: &mut Connection,
    item_id: &str,
    patch: UpdateItem,
) -> CollabResult<WorkItem> {
    let id = require_non_empty("item_id", item_id)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin update_item tx", &err))?;

    let mut item = fetch_item_by_id(&tx, id)?
        .ok_or_else(|| CollabError::NotFound(format!("work item '{id}'")))?;

    if let Some(title) = patch.title {
        item.title = require_non_empty("title", &title)?.to_string();
    }
    if let Some(kind) = patch.kind {
        item.kind = kind;
    }
    if let Some(status) = patch.status {
        item.status = status;
    }
    if let Some(priority) = patch.priority {
        item.priority = priority;
    }
    if let Some(description) = patch.description {
        item.description = description;
    }
    if let Some(external_id) = patch.external_id {
        item.external_id = Some(external_id);
    }
    if let Some(pr_number) = patch.pr_number {
        item.pr_number = Some(pr_number);
    }
    if let Some(pr_url) = patch.pr_url {
        item.pr_url = Some(pr_url);
    }
    if let Some(branch) = patch.branch {
        item.branch = Some(branch);
    }
    if let Some(head_sha) = patch.head_sha {
        item.head_sha = Some(head_sha);
    }
    if let Some(checks_status) = patch.checks_status {
        item.checks_status = Some(checks_status);
    }

    let pr_number_i64 = item
        .pr_number
        .map(|num| u64_to_i64("pr_number", num))
        .transpose()?;
    item.updated_at = now_rfc3339();

    let update_res = tx.execute(
        "UPDATE work_items
         SET title = ?1, kind = ?2, status = ?3, priority = ?4, description = ?5,
             external_id = ?6, pr_number = ?7, pr_url = ?8, branch = ?9,
             head_sha = ?10, checks_status = ?11, updated_at = ?12
         WHERE id = ?13",
        params![
            item.title,
            item.kind.as_str(),
            item.status.as_str(),
            item.priority.as_str(),
            item.description,
            item.external_id,
            pr_number_i64,
            item.pr_url,
            item.branch,
            item.head_sha,
            item.checks_status,
            item.updated_at,
            item.id,
        ],
    );

    if let Err(err) = update_res {
        if is_unique_violation(&err) {
            return Err(CollabError::InvalidInput(format!(
                "work item already exists for project '{}' PR {:?}",
                item.project_slug, item.pr_number
            )));
        }
        return Err(map_sqlite_err("update work item", &err));
    }

    tx.commit()
        .map_err(|err| map_sqlite_err("commit update_item tx", &err))?;
    Ok(item)
}

/// Fetches a work item by ID.
pub(crate) fn get_item(conn: &Connection, item_id: &str) -> CollabResult<Option<WorkItem>> {
    fetch_item_by_id(conn, item_id.trim())
}

/// Finds a work item by `(project_slug, pr_number)`.
pub(crate) fn find_item_by_pr(
    conn: &Connection,
    project_slug: &str,
    pr_number: u64,
) -> CollabResult<Option<WorkItem>> {
    let pr_i64 = u64_to_i64("pr_number", pr_number)?;
    let sql =
        format!("SELECT {ITEM_COLUMNS} FROM work_items WHERE project_slug = ?1 AND pr_number = ?2");
    conn.query_row(&sql, params![project_slug.trim(), pr_i64], |row| {
        Ok(row_to_item(row))
    })
    .optional()
    .map_err(|err| map_sqlite_err("query work item by pr", &err))?
    .transpose()
}

/// Lists work items matching `filter` in deterministic `(priority, created_at, id)` order.
pub(crate) fn list_items(conn: &Connection, filter: &ItemFilter) -> CollabResult<Vec<WorkItem>> {
    if filter.limit == Some(0) {
        return Ok(Vec::new());
    }

    let mut sql = format!("SELECT {ITEM_COLUMNS} FROM work_items WHERE 1 = 1");
    let mut values: Vec<Value> = Vec::new();

    if let Some(ref project_slug) = filter.project_slug {
        sql.push_str(" AND project_slug = ?");
        values.push(Value::Text(project_slug.clone()));
    }
    if let Some(kind) = filter.kind {
        sql.push_str(" AND kind = ?");
        values.push(Value::Text(kind.as_str().to_string()));
    }
    if let Some(status) = filter.status {
        sql.push_str(" AND status = ?");
        values.push(Value::Text(status.as_str().to_string()));
    }
    if let Some(priority) = filter.priority {
        sql.push_str(" AND priority = ?");
        values.push(Value::Text(priority.as_str().to_string()));
    }
    if let Some(ref assignee_id) = filter.assignee_id {
        sql.push_str(" AND assignee_id = ?");
        values.push(Value::Text(assignee_id.clone()));
    }

    sql.push_str(" ORDER BY priority ASC, created_at ASC, rowid ASC");

    if let Some(limit) = filter.limit {
        sql.push_str(" LIMIT ?");
        values.push(Value::Integer(usize_to_i64("limit", limit)?));
    }

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare list_items", &err))?;
    let rows = stmt
        .query_map(params_from_iter(values), |row| Ok(row_to_item(row)))
        .map_err(|err| map_sqlite_err("query list_items", &err))?;

    let mut items = Vec::new();
    for row in rows {
        let parsed = row.map_err(|err| map_sqlite_err("read work item row", &err))?;
        items.push(parsed?);
    }
    Ok(items)
}

/// Atomically claims or renews a TTL lease on a work item inside a `BEGIN IMMEDIATE` transaction.
pub(crate) fn claim_item(conn: &mut Connection, input: ClaimItem) -> CollabResult<WorkItem> {
    let item_id = require_non_empty("item_id", &input.item_id)?.to_string();
    let agent_id = require_non_empty("agent_id", &input.agent_id)?.to_string();
    let lease_secs = input.lease_secs.unwrap_or(DEFAULT_LEASE_SECS);

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin claim_item tx", &err))?;

    let mut item = fetch_item_by_id(&tx, &item_id)?
        .ok_or_else(|| CollabError::NotFound(format!("work item '{item_id}'")))?;

    let now = now_utc();
    let now_str = format_timestamp(now);

    if let Some(ref holder) = item.assignee_id
        && holder != &agent_id
        && !input.force
    {
        let lease_live = match item.lease_expires_at.as_deref() {
            Some(expires_at) => !is_expired(expires_at, now)?,
            None => true,
        };
        if lease_live {
            let expires_at = item
                .lease_expires_at
                .clone()
                .unwrap_or_else(|| now_str.clone());
            return Err(CollabError::AlreadyClaimed {
                holder: holder.clone(),
                expires_at,
            });
        }
    }

    let lease_expires_at = rfc3339_after_secs_from(now, lease_secs)?;
    if matches!(item.status, ItemStatus::Backlog | ItemStatus::Ready) {
        item.status = ItemStatus::InProgress;
    }
    item.assignee_id = Some(agent_id);
    item.lease_expires_at = Some(lease_expires_at);
    item.lease_note = input.note;
    item.updated_at = now_str;

    tx.execute(
        "UPDATE work_items
         SET status = ?1, assignee_id = ?2, lease_expires_at = ?3, lease_note = ?4, updated_at = ?5
         WHERE id = ?6",
        params![
            item.status.as_str(),
            item.assignee_id,
            item.lease_expires_at,
            item.lease_note,
            item.updated_at,
            item.id,
        ],
    )
    .map_err(|err| map_sqlite_err("update claimed work item", &err))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit claim_item tx", &err))?;
    Ok(item)
}

/// Atomically releases a claim lease on a work item and optionally transitions its status.
pub(crate) fn release_item(conn: &mut Connection, input: &ReleaseItem) -> CollabResult<WorkItem> {
    let item_id = require_non_empty("item_id", &input.item_id)?.to_string();
    let agent_id = require_non_empty("agent_id", &input.agent_id)?.to_string();

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin release_item tx", &err))?;

    let mut item = fetch_item_by_id(&tx, &item_id)?
        .ok_or_else(|| CollabError::NotFound(format!("work item '{item_id}'")))?;

    let now = now_utc();
    if let Some(ref holder) = item.assignee_id
        && holder != &agent_id
        && !input.force
    {
        let lease_live = match item.lease_expires_at.as_deref() {
            Some(expires_at) => !is_expired(expires_at, now)?,
            None => true,
        };
        if lease_live {
            return Err(CollabError::Forbidden);
        }
    }

    item.assignee_id = None;
    item.lease_expires_at = None;
    item.lease_note = None;
    if let Some(next_status) = input.next_status {
        item.status = next_status;
    }
    item.updated_at = format_timestamp(now);

    tx.execute(
        "UPDATE work_items
         SET status = ?1, assignee_id = NULL, lease_expires_at = NULL, lease_note = NULL, updated_at = ?2
         WHERE id = ?3",
        params![item.status.as_str(), item.updated_at, item.id],
    )
    .map_err(|err| map_sqlite_err("update released work item", &err))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit release_item tx", &err))?;
    Ok(item)
}
