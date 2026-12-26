//! Cooperative TTL-bounded resource lock persistence operations.

use bridge_core::{
    AcquireLock, BridgeError, BridgeResult, DEFAULT_LOCK_TTL_SECS, ReleaseLock, ResourceLock,
    format_timestamp, is_expired, now_rfc3339, now_utc, rfc3339_after_secs_from,
};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};

use crate::helpers::{map_sqlite_err, require_non_empty};

const LOCK_SELECT: &str = "
    SELECT project_slug, resource, holder_id, reason, acquired_at, expires_at
    FROM resource_locks
";

fn row_to_lock(row: &Row<'_>) -> BridgeResult<ResourceLock> {
    Ok(ResourceLock {
        project_slug: row
            .get(0)
            .map_err(|err| map_sqlite_err("read resource_locks.project_slug", &err))?,
        resource: row
            .get(1)
            .map_err(|err| map_sqlite_err("read resource_locks.resource", &err))?,
        holder_id: row
            .get(2)
            .map_err(|err| map_sqlite_err("read resource_locks.holder_id", &err))?,
        reason: row
            .get(3)
            .map_err(|err| map_sqlite_err("read resource_locks.reason", &err))?,
        acquired_at: row
            .get(4)
            .map_err(|err| map_sqlite_err("read resource_locks.acquired_at", &err))?,
        expires_at: row
            .get(5)
            .map_err(|err| map_sqlite_err("read resource_locks.expires_at", &err))?,
    })
}

fn fetch_lock(
    conn: &Connection,
    project_slug: &str,
    resource: &str,
) -> BridgeResult<Option<ResourceLock>> {
    let sql = format!("{LOCK_SELECT} WHERE project_slug = ?1 AND resource = ?2");
    conn.query_row(&sql, params![project_slug, resource], |row| {
        Ok(row_to_lock(row))
    })
    .optional()
    .map_err(|err| map_sqlite_err("query resource lock", &err))?
    .transpose()
}

/// Atomically acquires or renews a resource lock inside a `BEGIN IMMEDIATE` transaction.
pub(crate) fn acquire_lock(
    conn: &mut Connection,
    input: AcquireLock,
) -> BridgeResult<ResourceLock> {
    let project_slug = require_non_empty("project_slug", &input.project_slug)?.to_string();
    let resource = require_non_empty("resource", &input.resource)?.to_string();
    let holder_id = require_non_empty("holder_id", &input.holder_id)?.to_string();
    let ttl_secs = input.ttl_secs.unwrap_or(DEFAULT_LOCK_TTL_SECS);

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin acquire_lock tx", &err))?;

    let now = now_utc();
    if let Some(existing) = fetch_lock(&tx, &project_slug, &resource)?
        && existing.holder_id != holder_id
        && !input.force
        && !is_expired(&existing.expires_at, now)?
    {
        return Err(BridgeError::LockHeld {
            holder: existing.holder_id,
            expires_at: existing.expires_at,
            reason: existing.reason,
        });
    }

    let acquired_at = format_timestamp(now);
    let expires_at = rfc3339_after_secs_from(now, ttl_secs)?;

    tx.execute(
        "INSERT INTO resource_locks (project_slug, resource, holder_id, reason, acquired_at, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(project_slug, resource) DO UPDATE SET
             holder_id = excluded.holder_id,
             reason = excluded.reason,
             acquired_at = excluded.acquired_at,
             expires_at = excluded.expires_at",
        params![
            project_slug,
            resource,
            holder_id,
            input.reason,
            acquired_at,
            expires_at,
        ],
    )
    .map_err(|err| map_sqlite_err("upsert resource lock", &err))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit acquire_lock tx", &err))?;

    Ok(ResourceLock {
        project_slug,
        resource,
        holder_id,
        reason: input.reason,
        acquired_at,
        expires_at,
    })
}

/// Releases an active resource lock if held by `holder_id` (or when `force` is `true`).
pub(crate) fn release_lock(conn: &mut Connection, input: &ReleaseLock) -> BridgeResult<bool> {
    let project_slug = require_non_empty("project_slug", &input.project_slug)?;
    let resource = require_non_empty("resource", &input.resource)?;
    let holder_id = require_non_empty("holder_id", &input.holder_id)?;

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin release_lock tx", &err))?;

    let Some(existing) = fetch_lock(&tx, project_slug, resource)? else {
        tx.commit()
            .map_err(|err| map_sqlite_err("commit release_lock tx", &err))?;
        return Ok(false);
    };

    let now = now_utc();
    if is_expired(&existing.expires_at, now)? {
        tx.execute(
            "DELETE FROM resource_locks WHERE project_slug = ?1 AND resource = ?2",
            params![project_slug, resource],
        )
        .map_err(|err| map_sqlite_err("prune expired resource lock", &err))?;
        tx.commit()
            .map_err(|err| map_sqlite_err("commit release_lock tx", &err))?;
        return Ok(false);
    }

    if existing.holder_id != holder_id && !input.force {
        return Err(BridgeError::Forbidden);
    }

    tx.execute(
        "DELETE FROM resource_locks WHERE project_slug = ?1 AND resource = ?2",
        params![project_slug, resource],
    )
    .map_err(|err| map_sqlite_err("delete resource lock", &err))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit release_lock tx", &err))?;
    Ok(true)
}

/// Lists all currently unexpired resource locks, optionally scoped to `project_slug`.
pub(crate) fn list_locks(
    conn: &Connection,
    project_slug: Option<&str>,
) -> BridgeResult<Vec<ResourceLock>> {
    let now_str = now_rfc3339();
    let mut locks = Vec::new();

    if let Some(slug) = project_slug {
        let sql = format!(
            "{LOCK_SELECT} WHERE project_slug = ?1 AND expires_at > ?2 ORDER BY project_slug ASC, resource ASC"
        );
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|err| map_sqlite_err("prepare list_locks (scoped)", &err))?;
        let rows = stmt
            .query_map(params![slug.trim(), now_str], |row| Ok(row_to_lock(row)))
            .map_err(|err| map_sqlite_err("query list_locks (scoped)", &err))?;
        for row in rows {
            locks.push(row.map_err(|err| map_sqlite_err("read lock row", &err))??);
        }
    } else {
        let sql =
            format!("{LOCK_SELECT} WHERE expires_at > ?1 ORDER BY project_slug ASC, resource ASC");
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|err| map_sqlite_err("prepare list_locks", &err))?;
        let rows = stmt
            .query_map(params![now_str], |row| Ok(row_to_lock(row)))
            .map_err(|err| map_sqlite_err("query list_locks", &err))?;
        for row in rows {
            locks.push(row.map_err(|err| map_sqlite_err("read lock row", &err))??);
        }
    }

    Ok(locks)
}
