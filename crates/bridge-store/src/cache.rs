//! `SQLite` implementation of [`bridge_core::CachePersistenceStore`] on [`SqliteStore`].

use async_trait::async_trait;
use bridge_core::{
    BridgeError, BridgeResult, CachePersistenceStore, PersistedCacheEntry, validate_cache_entry,
    validate_cache_namespace, validate_cache_project_slug,
};
use rusqlite::{Connection, Row, TransactionBehavior, params};

use crate::helpers::map_sqlite_err;
use crate::store::SqliteStore;

fn row_to_persisted_cache_entry(row: &Row<'_>) -> BridgeResult<PersistedCacheEntry> {
    let namespace: String = row
        .get(0)
        .map_err(|err| map_sqlite_err("read context_cache_entries.namespace", &err))?;
    let project_slug: String = row
        .get(1)
        .map_err(|err| map_sqlite_err("read context_cache_entries.project_slug", &err))?;
    let cache_key: String = row
        .get(2)
        .map_err(|err| map_sqlite_err("read context_cache_entries.cache_key", &err))?;
    let schema_version_i64: i64 = row
        .get(3)
        .map_err(|err| map_sqlite_err("read context_cache_entries.schema_version", &err))?;
    let schema_version = u32::try_from(schema_version_i64).map_err(|_| {
        BridgeError::Storage(format!(
            "invalid stored context_cache_entries.schema_version: {schema_version_i64}"
        ))
    })?;
    let payload_bytes: Vec<u8> = row
        .get(4)
        .map_err(|err| map_sqlite_err("read context_cache_entries.payload_bytes", &err))?;
    let created_at_ms: i64 = row
        .get(5)
        .map_err(|err| map_sqlite_err("read context_cache_entries.created_at_ms", &err))?;
    let expires_at_ms: i64 = row
        .get(6)
        .map_err(|err| map_sqlite_err("read context_cache_entries.expires_at_ms", &err))?;
    let last_accessed_at_ms: i64 = row
        .get(7)
        .map_err(|err| map_sqlite_err("read context_cache_entries.last_accessed_at_ms", &err))?;

    Ok(PersistedCacheEntry {
        namespace,
        project_slug,
        cache_key,
        schema_version,
        payload_bytes,
        created_at_ms,
        expires_at_ms,
        last_accessed_at_ms,
    })
}

fn load_valid_entries_sync(
    conn: &Connection,
    namespace: &str,
    schema_version: u32,
    now_epoch_ms: i64,
    limit: usize,
) -> BridgeResult<Vec<PersistedCacheEntry>> {
    validate_cache_namespace(namespace)?;
    if limit == 0 {
        return Ok(Vec::new());
    }
    let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut stmt = conn
        .prepare(
            "SELECT
                 namespace,
                 project_slug,
                 cache_key,
                 schema_version,
                 payload_bytes,
                 created_at_ms,
                 expires_at_ms,
                 last_accessed_at_ms
             FROM context_cache_entries
             WHERE namespace = ?1
               AND schema_version = ?2
               AND expires_at_ms > ?3
             ORDER BY last_accessed_at_ms DESC, created_at_ms DESC, project_slug ASC, cache_key ASC
             LIMIT ?4",
        )
        .map_err(|err| map_sqlite_err("prepare load_valid_entries", &err))?;

    let mut rows = stmt
        .query(params![
            namespace,
            i64::from(schema_version),
            now_epoch_ms,
            limit_i64
        ])
        .map_err(|err| map_sqlite_err("query load_valid_entries", &err))?;

    let mut entries = Vec::new();
    while let Some(row) = rows
        .next()
        .map_err(|err| map_sqlite_err("read load_valid_entries row", &err))?
    {
        entries.push(row_to_persisted_cache_entry(row)?);
    }
    Ok(entries)
}

fn count_schema_mismatches_sync(
    conn: &Connection,
    namespace: &str,
    schema_version: u32,
    now_epoch_ms: i64,
) -> BridgeResult<usize> {
    validate_cache_namespace(namespace)?;
    let count_i64: i64 = conn
        .query_row(
            "SELECT COUNT(*)
             FROM context_cache_entries
             WHERE namespace = ?1
               AND schema_version != ?2
               AND expires_at_ms > ?3",
            params![namespace, i64::from(schema_version), now_epoch_ms],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("query count_schema_mismatches", &err))?;

    usize::try_from(count_i64).map_err(|_| {
        BridgeError::Storage(format!(
            "negative count_schema_mismatches result: {count_i64}"
        ))
    })
}

fn prune_stale_versions_sync(
    conn: &Connection,
    namespace: &str,
    current_schema_version: u32,
) -> BridgeResult<usize> {
    validate_cache_namespace(namespace)?;
    conn.execute(
        "DELETE FROM context_cache_entries
         WHERE namespace = ?1
           AND schema_version != ?2",
        params![namespace, i64::from(current_schema_version)],
    )
    .map_err(|err| map_sqlite_err("delete stale cache schema versions", &err))
}

fn save_entries_sync(
    conn: &mut Connection,
    namespace: &str,
    entries: &[PersistedCacheEntry],
    replace_namespace: bool,
) -> BridgeResult<usize> {
    validate_cache_namespace(namespace)?;
    for entry in entries {
        validate_cache_entry(entry)?;
        if entry.namespace != namespace {
            return Err(BridgeError::InvalidInput(format!(
                "cache entry namespace '{}' does not match target namespace '{namespace}'",
                entry.namespace
            )));
        }
    }
    if !replace_namespace && entries.is_empty() {
        return Ok(0);
    }

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin save_entries tx", &err))?;

    if replace_namespace {
        tx.execute(
            "DELETE FROM context_cache_entries WHERE namespace = ?1",
            params![namespace],
        )
        .map_err(|err| map_sqlite_err("clear context_cache_entries namespace", &err))?;
    }

    if !entries.is_empty() {
        let mut stmt = tx
            .prepare(
                "INSERT OR REPLACE INTO context_cache_entries (
                     namespace,
                     project_slug,
                     cache_key,
                     schema_version,
                     payload_bytes,
                     created_at_ms,
                     expires_at_ms,
                     last_accessed_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )
            .map_err(|err| map_sqlite_err("prepare save_entries upsert", &err))?;

        for entry in entries {
            stmt.execute(params![
                entry.namespace,
                entry.project_slug,
                entry.cache_key,
                i64::from(entry.schema_version),
                entry.payload_bytes,
                entry.created_at_ms,
                entry.expires_at_ms,
                entry.last_accessed_at_ms,
            ])
            .map_err(|err| map_sqlite_err("upsert context_cache_entries row", &err))?;
        }
    }

    tx.commit()
        .map_err(|err| map_sqlite_err("commit save_entries tx", &err))?;
    Ok(entries.len())
}

fn prune_expired_sync(conn: &Connection, now_epoch_ms: i64) -> BridgeResult<usize> {
    conn.execute(
        "DELETE FROM context_cache_entries WHERE expires_at_ms <= ?1",
        params![now_epoch_ms],
    )
    .map_err(|err| map_sqlite_err("delete expired context_cache_entries", &err))
}

fn invalidate_project_sync(
    conn: &Connection,
    namespace: &str,
    project_slug: &str,
) -> BridgeResult<usize> {
    validate_cache_namespace(namespace)?;
    validate_cache_project_slug(project_slug)?;
    conn.execute(
        "DELETE FROM context_cache_entries
         WHERE namespace = ?1
           AND project_slug = ?2",
        params![namespace, project_slug],
    )
    .map_err(|err| map_sqlite_err("invalidate project context_cache_entries", &err))
}

fn invalidate_namespace_sync(conn: &Connection, namespace: &str) -> BridgeResult<usize> {
    validate_cache_namespace(namespace)?;
    conn.execute(
        "DELETE FROM context_cache_entries WHERE namespace = ?1",
        params![namespace],
    )
    .map_err(|err| map_sqlite_err("invalidate namespace context_cache_entries", &err))
}

#[async_trait]
impl CachePersistenceStore for SqliteStore {
    async fn load_valid_entries(
        &self,
        namespace: &str,
        schema_version: u32,
        now_epoch_ms: i64,
        limit: usize,
    ) -> BridgeResult<Vec<PersistedCacheEntry>> {
        validate_cache_namespace(namespace)?;
        if limit == 0 {
            return Ok(Vec::new());
        }
        let namespace = namespace.to_string();
        self.with_conn(move |conn| {
            load_valid_entries_sync(conn, &namespace, schema_version, now_epoch_ms, limit)
        })
        .await
    }

    async fn count_schema_mismatches(
        &self,
        namespace: &str,
        schema_version: u32,
        now_epoch_ms: i64,
    ) -> BridgeResult<usize> {
        validate_cache_namespace(namespace)?;
        let namespace = namespace.to_string();
        self.with_conn(move |conn| {
            count_schema_mismatches_sync(conn, &namespace, schema_version, now_epoch_ms)
        })
        .await
    }

    async fn prune_stale_versions(
        &self,
        namespace: &str,
        current_schema_version: u32,
    ) -> BridgeResult<usize> {
        validate_cache_namespace(namespace)?;
        let namespace = namespace.to_string();
        self.with_conn(move |conn| {
            prune_stale_versions_sync(conn, &namespace, current_schema_version)
        })
        .await
    }

    async fn save_entries(
        &self,
        namespace: &str,
        entries: &[PersistedCacheEntry],
        replace_namespace: bool,
    ) -> BridgeResult<usize> {
        validate_cache_namespace(namespace)?;
        for entry in entries {
            validate_cache_entry(entry)?;
            if entry.namespace != namespace {
                return Err(BridgeError::InvalidInput(format!(
                    "cache entry namespace '{}' does not match target namespace '{namespace}'",
                    entry.namespace
                )));
            }
        }
        if !replace_namespace && entries.is_empty() {
            return Ok(0);
        }
        let namespace = namespace.to_string();
        let owned_entries = entries.to_vec();
        self.with_conn(move |conn| {
            save_entries_sync(conn, &namespace, &owned_entries, replace_namespace)
        })
        .await
    }

    async fn prune_expired(&self, now_epoch_ms: i64) -> BridgeResult<usize> {
        self.with_conn(move |conn| prune_expired_sync(conn, now_epoch_ms))
            .await
    }

    async fn invalidate_project(&self, namespace: &str, project_slug: &str) -> BridgeResult<usize> {
        validate_cache_namespace(namespace)?;
        validate_cache_project_slug(project_slug)?;
        let namespace = namespace.to_string();
        let project_slug = project_slug.to_string();
        self.with_conn(move |conn| invalidate_project_sync(conn, &namespace, &project_slug))
            .await
    }

    async fn invalidate_namespace(&self, namespace: &str) -> BridgeResult<usize> {
        validate_cache_namespace(namespace)?;
        let namespace = namespace.to_string();
        self.with_conn(move |conn| invalidate_namespace_sync(conn, &namespace))
            .await
    }
}
