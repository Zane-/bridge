//! `SQLite` persistence for per-user notification preferences, push devices, thread followers,
//! and custom project chat channels.

use bridge_core::{
    BridgeError, BridgeResult, NotificationPreferences, ProjectChannel, PushDevice,
    RegisterPushDevice, UpdateNotificationPreferences, now_rfc3339,
};
use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

use crate::helpers::{bool_to_i64, map_sqlite_err, require_non_empty};

const MAX_DEVICE_TOKEN_LEN: usize = 512;
const MAX_BUNDLE_ID_LEN: usize = 255;
const MAX_DEVICE_NAME_LEN: usize = 128;
const MAX_CHANNEL_NAME_LEN: usize = 64;

fn normalize_agent_id(raw: &str) -> BridgeResult<String> {
    Ok(require_non_empty("agent_id", raw)?.to_ascii_lowercase())
}

/// Returns per-user notification preferences, defaulting to all-enabled when unset.
pub(crate) fn get_notification_prefs(
    conn: &Connection,
    agent_id: &str,
) -> BridgeResult<NotificationPreferences> {
    let normalized = normalize_agent_id(agent_id)?;
    let row = conn
        .query_row(
            "SELECT agent_id, enabled, direct_mentions, followed_threads, prs_merged, needs_you, updated_at
             FROM notification_prefs
             WHERE LOWER(agent_id) = LOWER(?1)",
            params![normalized],
            |row| {
                Ok(NotificationPreferences {
                    agent_id: row.get(0)?,
                    enabled: row.get::<_, i64>(1)? != 0,
                    direct_mentions: row.get::<_, i64>(2)? != 0,
                    followed_threads: row.get::<_, i64>(3)? != 0,
                    prs_merged: row.get::<_, i64>(4)? != 0,
                    needs_you: row.get::<_, i64>(5)? != 0,
                    updated_at: row.get(6)?,
                })
            },
        )
        .optional()
        .map_err(|err| map_sqlite_err("get notification_prefs", &err))?;

    Ok(row.unwrap_or_else(|| NotificationPreferences::defaults_for(normalized)))
}

/// Updates one or more notification preference toggles for `input.agent_id`.
pub(crate) fn update_notification_prefs(
    conn: &Connection,
    input: &UpdateNotificationPreferences,
) -> BridgeResult<NotificationPreferences> {
    let current = get_notification_prefs(conn, &input.agent_id)?;
    let now = now_rfc3339();
    let next = NotificationPreferences {
        agent_id: current.agent_id,
        enabled: input.enabled.unwrap_or(current.enabled),
        direct_mentions: input.direct_mentions.unwrap_or(current.direct_mentions),
        followed_threads: input.followed_threads.unwrap_or(current.followed_threads),
        prs_merged: input.prs_merged.unwrap_or(current.prs_merged),
        needs_you: input.needs_you.unwrap_or(current.needs_you),
        updated_at: now,
    };

    conn.execute(
        "INSERT INTO notification_prefs (
            agent_id, enabled, direct_mentions, followed_threads, prs_merged, needs_you, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(agent_id) DO UPDATE SET
            enabled = excluded.enabled,
            direct_mentions = excluded.direct_mentions,
            followed_threads = excluded.followed_threads,
            prs_merged = excluded.prs_merged,
            needs_you = excluded.needs_you,
            updated_at = excluded.updated_at",
        params![
            next.agent_id,
            bool_to_i64(next.enabled),
            bool_to_i64(next.direct_mentions),
            bool_to_i64(next.followed_threads),
            bool_to_i64(next.prs_merged),
            bool_to_i64(next.needs_you),
            next.updated_at,
        ],
    )
    .map_err(|err| map_sqlite_err("upsert notification_prefs", &err))?;

    Ok(next)
}

/// Registers or refreshes a push notification device token.
pub(crate) fn register_push_device(
    conn: &Connection,
    input: &RegisterPushDevice,
) -> BridgeResult<PushDevice> {
    let agent_id = normalize_agent_id(&input.agent_id)?;
    let platform = require_non_empty("platform", &input.platform)?.to_ascii_lowercase();
    if !matches!(platform.as_str(), "ios" | "android" | "web") {
        return Err(BridgeError::InvalidInput(format!(
            "unsupported push platform '{platform}' (expected ios, android, or web)"
        )));
    }

    let device_token = require_non_empty("device_token", &input.device_token)?;
    if device_token.len() > MAX_DEVICE_TOKEN_LEN
        || device_token
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(BridgeError::InvalidInput(
            "device_token must be a non-empty token without whitespace or control characters"
                .to_string(),
        ));
    }

    let bundle_id = require_non_empty("bundle_id", &input.bundle_id)?;
    if bundle_id.len() > MAX_BUNDLE_ID_LEN
        || bundle_id
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(BridgeError::InvalidInput(
            "bundle_id must be a valid reverse-DNS identifier".to_string(),
        ));
    }

    let device_name = input
        .device_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(MAX_DEVICE_NAME_LEN).collect::<String>());

    let now = now_rfc3339();
    let new_id = format!("dev-{}", Uuid::new_v4());

    conn.execute(
        "INSERT INTO push_devices (
            id, agent_id, platform, device_token, bundle_id, sandbox, device_name, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(platform, device_token) DO UPDATE SET
            agent_id = excluded.agent_id,
            bundle_id = excluded.bundle_id,
            sandbox = excluded.sandbox,
            device_name = COALESCE(excluded.device_name, push_devices.device_name),
            updated_at = excluded.updated_at",
        params![
            new_id,
            agent_id,
            platform,
            device_token,
            bundle_id,
            bool_to_i64(input.sandbox),
            device_name,
            now,
            now,
        ],
    )
    .map_err(|err| map_sqlite_err("upsert push_device", &err))?;

    conn.query_row(
        "SELECT id, agent_id, platform, device_token, bundle_id, sandbox, device_name, created_at, updated_at
         FROM push_devices
         WHERE platform = ?1 AND device_token = ?2",
        params![platform, device_token],
        row_to_push_device,
    )
    .map_err(|err| map_sqlite_err("read back push_device", &err))
}

/// Removes a push device token (scoped to `agent_id` when provided).
pub(crate) fn unregister_push_device(
    conn: &Connection,
    agent_id: Option<&str>,
    device_token: &str,
) -> BridgeResult<bool> {
    let token = require_non_empty("device_token", device_token)?;
    let deleted = if let Some(owner) = agent_id.map(str::trim).filter(|s| !s.is_empty()) {
        conn.execute(
            "DELETE FROM push_devices WHERE device_token = ?1 AND LOWER(agent_id) = LOWER(?2)",
            params![token, owner],
        )
    } else {
        conn.execute(
            "DELETE FROM push_devices WHERE device_token = ?1",
            params![token],
        )
    }
    .map_err(|err| map_sqlite_err("delete push_device", &err))?;
    Ok(deleted > 0)
}

/// Lists registered push devices (optionally filtered to one `agent_id`).
pub(crate) fn list_push_devices(
    conn: &Connection,
    agent_id: Option<&str>,
) -> BridgeResult<Vec<PushDevice>> {
    let mut out = Vec::new();
    if let Some(owner) = agent_id.map(str::trim).filter(|s| !s.is_empty()) {
        let mut stmt = conn
            .prepare(
                "SELECT id, agent_id, platform, device_token, bundle_id, sandbox, device_name, created_at, updated_at
                 FROM push_devices
                 WHERE LOWER(agent_id) = LOWER(?1)
                 ORDER BY updated_at DESC",
            )
            .map_err(|err| map_sqlite_err("prepare list_push_devices by agent", &err))?;
        let rows = stmt
            .query_map(params![owner], row_to_push_device)
            .map_err(|err| map_sqlite_err("query list_push_devices by agent", &err))?;
        for row in rows {
            out.push(row.map_err(|err| map_sqlite_err("decode push_device", &err))?);
        }
    } else {
        let mut stmt = conn
            .prepare(
                "SELECT id, agent_id, platform, device_token, bundle_id, sandbox, device_name, created_at, updated_at
                 FROM push_devices
                 ORDER BY updated_at DESC",
            )
            .map_err(|err| map_sqlite_err("prepare list_push_devices all", &err))?;
        let rows = stmt
            .query_map([], row_to_push_device)
            .map_err(|err| map_sqlite_err("query list_push_devices all", &err))?;
        for row in rows {
            out.push(row.map_err(|err| map_sqlite_err("decode push_device", &err))?);
        }
    }
    Ok(out)
}

/// Updates the `sandbox` flag for a registered push device token.
pub(crate) fn update_push_device_sandbox(
    conn: &Connection,
    device_token: &str,
    sandbox: bool,
) -> BridgeResult<()> {
    let token = require_non_empty("device_token", device_token)?;
    conn.execute(
        "UPDATE push_devices SET sandbox = ?1, updated_at = ?2 WHERE device_token = ?3",
        params![bool_to_i64(sandbox), now_rfc3339(), token],
    )
    .map_err(|err| map_sqlite_err("update push_device sandbox", &err))?;
    Ok(())
}

/// Returns all normalized `agent_id` values currently following `thread_id`.
pub(crate) fn list_thread_followers(
    conn: &Connection,
    thread_id: &str,
) -> BridgeResult<Vec<String>> {
    let tid = require_non_empty("thread_id", thread_id)?;
    let mut stmt = conn
        .prepare(
            "SELECT agent_id FROM thread_follows
             WHERE thread_id = ?1 AND following = 1
             ORDER BY agent_id ASC",
        )
        .map_err(|err| map_sqlite_err("prepare list_thread_followers", &err))?;
    let rows = stmt
        .query_map(params![tid], |row| row.get::<_, String>(0))
        .map_err(|err| map_sqlite_err("query list_thread_followers", &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("decode thread follower", &err))?);
    }
    Ok(out)
}

/// Lists explicitly created chat channels for `project_slug`.
pub(crate) fn list_channels(
    conn: &Connection,
    project_slug: &str,
) -> BridgeResult<Vec<ProjectChannel>> {
    let slug = require_non_empty("project_slug", project_slug)?;
    let mut stmt = conn
        .prepare(
            "SELECT project_slug, name, created_by, created_at
             FROM project_channels
             WHERE project_slug = ?1
             ORDER BY created_at ASC, name ASC",
        )
        .map_err(|err| map_sqlite_err("prepare list_channels", &err))?;
    let rows = stmt
        .query_map(params![slug], |row| {
            Ok(ProjectChannel {
                project_slug: row.get(0)?,
                name: row.get(1)?,
                created_by: row.get(2)?,
                created_at: row.get(3)?,
            })
        })
        .map_err(|err| map_sqlite_err("query list_channels", &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("decode project_channel", &err))?);
    }
    Ok(out)
}

/// Idempotently creates a named lowercase slug channel under `project_slug`.
pub(crate) fn create_channel(
    conn: &Connection,
    project_slug: &str,
    raw_name: &str,
    created_by: &str,
) -> BridgeResult<ProjectChannel> {
    let slug = require_non_empty("project_slug", project_slug)?;
    let actor = require_non_empty("created_by", created_by)?;
    let name = raw_name.trim().trim_start_matches('#').to_ascii_lowercase();
    let first_ok = name
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric);
    let rest_ok = name
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'));
    if name.is_empty() || name.len() > MAX_CHANNEL_NAME_LEN || !first_ok || !rest_ok {
        return Err(BridgeError::InvalidInput(format!(
            "invalid channel name '{raw_name}': use lowercase letters, digits, '-' or '_' (max {MAX_CHANNEL_NAME_LEN} chars)"
        )));
    }
    if name.starts_with("item:") || name.starts_with("thread:") {
        return Err(BridgeError::InvalidInput(
            "channel name cannot start with reserved prefix".to_string(),
        ));
    }

    let now = now_rfc3339();
    conn.execute(
        "INSERT OR IGNORE INTO project_channels (project_slug, name, created_by, created_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![slug, name, actor, now],
    )
    .map_err(|err| map_sqlite_err("insert project_channel", &err))?;

    conn.query_row(
        "SELECT project_slug, name, created_by, created_at
         FROM project_channels
         WHERE project_slug = ?1 AND name = ?2",
        params![slug, name],
        |row| {
            Ok(ProjectChannel {
                project_slug: row.get(0)?,
                name: row.get(1)?,
                created_by: row.get(2)?,
                created_at: row.get(3)?,
            })
        },
    )
    .map_err(|err| map_sqlite_err("read back project_channel", &err))
}

fn row_to_push_device(row: &rusqlite::Row<'_>) -> rusqlite::Result<PushDevice> {
    Ok(PushDevice {
        id: row.get(0)?,
        agent_id: row.get(1)?,
        platform: row.get(2)?,
        device_token: row.get(3)?,
        bundle_id: row.get(4)?,
        sandbox: row.get::<_, i64>(5)? != 0,
        device_name: row.get(6)?,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
    })
}
