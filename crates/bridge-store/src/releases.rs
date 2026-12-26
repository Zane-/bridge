//! Per-user release slideshow seen-state persistence in `SQLite`.

use bridge_core::{BridgeError, BridgeResult, ReleaseSeen, now_rfc3339};
use rusqlite::{Connection, OptionalExtension, params};

use crate::helpers::{map_sqlite_err, require_non_empty};

const MAX_RELEASE_VERSION_LEN: usize = 40;

fn normalize_actor(agent_id: &str) -> BridgeResult<String> {
    let trimmed = require_non_empty("agent_id", agent_id)?;
    Ok(trimmed.to_ascii_lowercase())
}

fn validate_version(version: &str) -> BridgeResult<String> {
    let trimmed = require_non_empty("version", version)?;
    if trimmed.len() > MAX_RELEASE_VERSION_LEN
        || trimmed
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(BridgeError::InvalidInput(
            "'version' must be a compact non-empty version string".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

/// Lists all release versions marked seen by `agent_id` (case-insensitive person identity).
pub(crate) fn list_seen_releases(
    conn: &Connection,
    agent_id: &str,
) -> BridgeResult<Vec<ReleaseSeen>> {
    let actor = normalize_actor(agent_id)?;
    let mut stmt = conn
        .prepare(
            "SELECT agent_id, version, seen_at
             FROM release_reads
             WHERE agent_id = ?1
             ORDER BY seen_at ASC, version ASC",
        )
        .map_err(|err| map_sqlite_err("prepare list_seen_releases", &err))?;
    let rows = stmt
        .query_map(params![actor], |row| {
            Ok(ReleaseSeen {
                agent_id: row.get(0)?,
                version: row.get(1)?,
                seen_at: row.get(2)?,
            })
        })
        .map_err(|err| map_sqlite_err("query list_seen_releases", &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("decode release_reads row", &err))?);
    }
    Ok(out)
}

/// Idempotently marks `version` as seen for `agent_id`, preserving the original `seen_at`
/// timestamp if already recorded.
pub(crate) fn mark_release_seen(
    conn: &Connection,
    agent_id: &str,
    version: &str,
) -> BridgeResult<ReleaseSeen> {
    let actor = normalize_actor(agent_id)?;
    let version = validate_version(version)?;
    let now = now_rfc3339();
    conn.execute(
        "INSERT INTO release_reads (agent_id, version, seen_at)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(agent_id, version) DO NOTHING",
        params![&actor, &version, &now],
    )
    .map_err(|err| map_sqlite_err("insert release_reads", &err))?;

    let stored = conn
        .query_row(
            "SELECT agent_id, version, seen_at
             FROM release_reads
             WHERE agent_id = ?1 AND version = ?2",
            params![&actor, &version],
            |row| {
                Ok(ReleaseSeen {
                    agent_id: row.get(0)?,
                    version: row.get(1)?,
                    seen_at: row.get(2)?,
                })
            },
        )
        .optional()
        .map_err(|err| map_sqlite_err("select release_reads", &err))?;

    stored
        .ok_or_else(|| BridgeError::Storage("release_reads row vanished after insert".to_string()))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;
    use crate::schema::init_schema;

    #[test]
    fn release_seen_is_per_person_case_insensitive_and_idempotent() {
        let conn = Connection::open_in_memory().unwrap();
        init_schema(&conn).unwrap();

        let first = mark_release_seen(&conn, "Zane", "0.4.0").unwrap();
        assert_eq!(first.agent_id, "zane");
        assert_eq!(first.version, "0.4.0");

        // Second device with lowercase handle sees the exact same record.
        let second = mark_release_seen(&conn, "zane", "0.4.0").unwrap();
        assert_eq!(second, first);

        let zane_seen = list_seen_releases(&conn, "ZANE").unwrap();
        assert_eq!(zane_seen, vec![first]);

        // Another user stays isolated.
        let other_seen = list_seen_releases(&conn, "opus-mac").unwrap();
        assert_eq!(other_seen, Vec::new());
    }
}
