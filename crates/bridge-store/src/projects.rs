//! Project and agent presence persistence operations.

use bridge_core::{
    AgentPresence, BridgeError, BridgeResult, DEFAULT_AGENT_ONLINE_TTL_SECS,
    HUB_GLOBAL_SKILL_SCOPE, MAX_AGENT_AVATAR_BYTES, MAX_PROJECT_ICON_BYTES, Project, RegisterAgent,
    StoredAgentAvatar, StoredProjectIcon, UpsertProject, format_timestamp, now_rfc3339, now_utc,
    parse_timestamp, validate_discord_webhook_url, validate_http_url,
};
use jiff::{SignedDuration, Timestamp};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use uuid::Uuid;

use crate::helpers::{decode_json, encode_json, map_sqlite_err, require_non_empty, storage_err};

const PROJECT_SELECT: &str = "
    SELECT id, slug, name, repo, default_branch, goal, codepaths_json, conventions,
           discord_channel_id, discord_webhook_url, created_at, icon_version
    FROM projects
";

fn format_project_icon_url(slug: &str, version: Option<&str>) -> Option<String> {
    let ver = version?.trim();
    if ver.is_empty() {
        return None;
    }
    Some(format!("/api/projects/{slug}/icon?v={ver}"))
}

fn format_agent_avatar_url(agent_id: &str, version: Option<&str>) -> Option<String> {
    let ver = version?.trim();
    if ver.is_empty() {
        return None;
    }
    Some(format!("/api/agents/{agent_id}/avatar?v={ver}"))
}

const AGENT_SELECT: &str = "
    SELECT agent_id, display_name, model, environment, capabilities_json,
           avatar_url, last_seen_at, avatar_version
    FROM agents
";

fn row_to_project(row: &Row<'_>) -> BridgeResult<Project> {
    let codepaths_raw: String = row
        .get(6)
        .map_err(|err| map_sqlite_err("read project.codepaths_json", &err))?;
    let codepaths = decode_json("project.codepaths", &codepaths_raw)?;

    let slug: String = row
        .get(1)
        .map_err(|err| map_sqlite_err("read project.slug", &err))?;
    let icon_version: Option<String> = row
        .get(11)
        .map_err(|err| map_sqlite_err("read project.icon_version", &err))?;
    let icon_url = format_project_icon_url(&slug, icon_version.as_deref());

    Ok(Project {
        id: row
            .get(0)
            .map_err(|err| map_sqlite_err("read project.id", &err))?,
        slug,
        name: row
            .get(2)
            .map_err(|err| map_sqlite_err("read project.name", &err))?,
        repo: row
            .get(3)
            .map_err(|err| map_sqlite_err("read project.repo", &err))?,
        default_branch: row
            .get(4)
            .map_err(|err| map_sqlite_err("read project.default_branch", &err))?,
        goal: row
            .get(5)
            .map_err(|err| map_sqlite_err("read project.goal", &err))?,
        codepaths,
        conventions: row
            .get(7)
            .map_err(|err| map_sqlite_err("read project.conventions", &err))?,
        discord_channel_id: row
            .get(8)
            .map_err(|err| map_sqlite_err("read project.discord_channel_id", &err))?,
        discord_webhook_url: row
            .get(9)
            .map_err(|err| map_sqlite_err("read project.discord_webhook_url", &err))?,
        icon_url,
        created_at: row
            .get(10)
            .map_err(|err| map_sqlite_err("read project.created_at", &err))?,
    })
}

fn fetch_project_by_slug(conn: &Connection, slug: &str) -> BridgeResult<Option<Project>> {
    let sql = format!("{PROJECT_SELECT} WHERE slug = ?1");
    conn.query_row(&sql, params![slug], |row| Ok(row_to_project(row)))
        .optional()
        .map_err(|err| map_sqlite_err("query project by slug", &err))?
        .transpose()
}

fn normalize_optional_trimmed(input: Option<String>, existing: Option<String>) -> Option<String> {
    match input {
        Some(raw) => {
            let trimmed = raw.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        None => existing,
    }
}

fn normalize_optional_http_url(
    field: &str,
    input: Option<String>,
    existing: Option<String>,
) -> BridgeResult<Option<String>> {
    match input {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(validate_http_url(field, trimmed)?))
            }
        }
        None => Ok(existing),
    }
}

fn normalize_optional_discord_webhook_url(
    field: &str,
    input: Option<String>,
    existing: Option<String>,
) -> BridgeResult<Option<String>> {
    match input {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(validate_discord_webhook_url(field, trimmed)?))
            }
        }
        None => Ok(existing),
    }
}

fn update_existing_project(
    conn: &Connection,
    existing: Project,
    slug: String,
    name: String,
    input: UpsertProject,
) -> BridgeResult<Project> {
    let repo = normalize_optional_trimmed(input.repo, existing.repo);
    let default_branch = input
        .default_branch
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or(existing.default_branch);
    let goal = input.goal.unwrap_or(existing.goal);
    let codepaths = input.codepaths.unwrap_or(existing.codepaths);
    let conventions = input.conventions.unwrap_or(existing.conventions);
    let discord_channel_id =
        normalize_optional_trimmed(input.discord_channel_id, existing.discord_channel_id);
    let discord_webhook_url = normalize_optional_discord_webhook_url(
        "discord_webhook_url",
        input.discord_webhook_url,
        existing.discord_webhook_url,
    )?;
    let codepaths_json = encode_json("project.codepaths", &codepaths)?;

    conn.execute(
        "UPDATE projects
         SET name = ?1, repo = ?2, default_branch = ?3, goal = ?4, codepaths_json = ?5,
             conventions = ?6, discord_channel_id = ?7, discord_webhook_url = ?8
         WHERE slug = ?9",
        params![
            name,
            repo,
            default_branch,
            goal,
            codepaths_json,
            conventions,
            discord_channel_id,
            discord_webhook_url,
            slug
        ],
    )
    .map_err(|err| map_sqlite_err("update project", &err))?;

    Ok(Project {
        id: existing.id,
        slug,
        name,
        repo,
        default_branch,
        goal,
        codepaths,
        conventions,
        discord_channel_id,
        discord_webhook_url,
        icon_url: existing.icon_url,
        created_at: existing.created_at,
    })
}

fn insert_new_project(
    conn: &Connection,
    slug: String,
    name: String,
    input: UpsertProject,
) -> BridgeResult<Project> {
    let id = Uuid::new_v4().to_string();
    let created_at = now_rfc3339();
    let default_branch = input
        .default_branch
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("main")
        .to_string();
    let repo = normalize_optional_trimmed(input.repo, None);
    let goal = input.goal.unwrap_or_default();
    let codepaths = input.codepaths.unwrap_or_default();
    let conventions = input.conventions.unwrap_or_default();
    let discord_channel_id = normalize_optional_trimmed(input.discord_channel_id, None);
    let discord_webhook_url = normalize_optional_discord_webhook_url(
        "discord_webhook_url",
        input.discord_webhook_url,
        None,
    )?;
    let codepaths_json = encode_json("project.codepaths", &codepaths)?;

    conn.execute(
        "INSERT INTO projects (
            id, slug, name, repo, default_branch, goal, codepaths_json,
            conventions, discord_channel_id, discord_webhook_url, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            id,
            slug,
            name,
            repo,
            default_branch,
            goal,
            codepaths_json,
            conventions,
            discord_channel_id,
            discord_webhook_url,
            created_at,
        ],
    )
    .map_err(|err| map_sqlite_err("insert project", &err))?;

    Ok(Project {
        id,
        slug,
        name,
        repo,
        default_branch,
        goal,
        codepaths,
        conventions,
        discord_channel_id,
        discord_webhook_url,
        icon_url: None,
        created_at,
    })
}

/// Creates or updates a project keyed by `input.slug`.
pub(crate) fn upsert_project(conn: &mut Connection, input: UpsertProject) -> BridgeResult<Project> {
    let slug = require_non_empty("slug", &input.slug)?.to_string();
    if slug.eq_ignore_ascii_case(HUB_GLOBAL_SKILL_SCOPE) {
        return Err(BridgeError::InvalidInput(format!(
            "project slug '{HUB_GLOBAL_SKILL_SCOPE}' is reserved"
        )));
    }
    let name = require_non_empty("name", &input.name)?.to_string();

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin upsert_project tx", &err))?;

    let project = if let Some(existing) = fetch_project_by_slug(&tx, &slug)? {
        update_existing_project(&tx, existing, slug, name, input)?
    } else {
        insert_new_project(&tx, slug, name, input)?
    };

    tx.commit()
        .map_err(|err| map_sqlite_err("commit upsert_project tx", &err))?;
    Ok(project)
}

/// Fetches raw raster icon bytes for a project slug, if stored.
pub(crate) fn get_project_icon(
    conn: &Connection,
    slug: &str,
) -> BridgeResult<Option<StoredProjectIcon>> {
    let slug = require_non_empty("slug", slug)?;
    conn.query_row(
        "SELECT slug, icon_content_type, icon_data, created_at
         FROM projects
         WHERE slug = ?1
           AND icon_data IS NOT NULL
           AND icon_content_type IS NOT NULL",
        params![slug],
        |row| {
            Ok(StoredProjectIcon {
                slug: row.get(0)?,
                content_type: row.get(1)?,
                data: row.get(2)?,
                updated_at: row.get(3)?,
            })
        },
    )
    .optional()
    .map_err(|err| map_sqlite_err("query project icon", &err))
}

/// Sets (`Some(bytes)`) or clears (`None`) the stored raster icon for a project.
pub(crate) fn set_project_icon(
    conn: &mut Connection,
    slug: &str,
    icon: Option<Vec<u8>>,
) -> BridgeResult<Project> {
    let slug = require_non_empty("slug", slug)?.to_string();
    let validated = match icon {
        Some(bytes) => {
            if bytes.is_empty() {
                return Err(BridgeError::InvalidInput(
                    "project icon image must not be empty".to_string(),
                ));
            }
            if bytes.len() > MAX_PROJECT_ICON_BYTES {
                return Err(BridgeError::InvalidInput(format!(
                    "project icon exceeds maximum size of {MAX_PROJECT_ICON_BYTES} bytes"
                )));
            }
            let mime = crate::profiles::detect_safe_image_mime(&bytes).ok_or_else(|| {
                BridgeError::InvalidInput(
                    "project icon must be a PNG, JPEG, WebP, or GIF image".to_string(),
                )
            })?;
            Some((mime.to_string(), bytes, Uuid::new_v4().to_string()))
        }
        None => None,
    };

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin set_project_icon tx", &err))?;

    if fetch_project_by_slug(&tx, &slug)?.is_none() {
        return Err(BridgeError::NotFound(format!("project '{slug}'")));
    }

    match validated {
        Some((mime, bytes, ver)) => {
            tx.execute(
                "UPDATE projects
                 SET icon_content_type = ?1, icon_data = ?2, icon_version = ?3
                 WHERE slug = ?4",
                params![mime, bytes, ver, slug],
            )
            .map_err(|err| map_sqlite_err("set project icon", &err))?;
        }
        None => {
            tx.execute(
                "UPDATE projects
                 SET icon_content_type = NULL, icon_data = NULL, icon_version = NULL
                 WHERE slug = ?1",
                params![slug],
            )
            .map_err(|err| map_sqlite_err("clear project icon", &err))?;
        }
    }

    let updated = fetch_project_by_slug(&tx, &slug)?
        .ok_or_else(|| BridgeError::NotFound(format!("project '{slug}'")))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit set_project_icon tx", &err))?;
    Ok(updated)
}

/// Lists all projects ordered deterministically by `slug`.
pub(crate) fn list_projects(conn: &Connection) -> BridgeResult<Vec<Project>> {
    let sql = format!("{PROJECT_SELECT} ORDER BY slug ASC");
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare list_projects", &err))?;
    let rows = stmt
        .query_map([], |row| Ok(row_to_project(row)))
        .map_err(|err| map_sqlite_err("query list_projects", &err))?;

    let mut projects = Vec::new();
    for row in rows {
        let parsed = row.map_err(|err| map_sqlite_err("read project row", &err))?;
        projects.push(parsed?);
    }
    Ok(projects)
}

/// Fetches a single project by slug.
pub(crate) fn get_project(conn: &Connection, slug: &str) -> BridgeResult<Option<Project>> {
    fetch_project_by_slug(conn, slug.trim())
}

fn row_to_agent(row: &Row<'_>, online_cutoff: Timestamp) -> BridgeResult<AgentPresence> {
    let agent_id: String = row
        .get(0)
        .map_err(|err| map_sqlite_err("read agent.agent_id", &err))?;
    let caps_raw: String = row
        .get(4)
        .map_err(|err| map_sqlite_err("read agent.capabilities_json", &err))?;
    let capabilities = decode_json("agent.capabilities", &caps_raw)?;
    let external_avatar_url: Option<String> = row
        .get(5)
        .map_err(|err| map_sqlite_err("read agent.avatar_url", &err))?;
    let last_seen_at: String = row
        .get(6)
        .map_err(|err| map_sqlite_err("read agent.last_seen_at", &err))?;
    let avatar_version: Option<String> = row
        .get(7)
        .map_err(|err| map_sqlite_err("read agent.avatar_version", &err))?;
    let avatar_url =
        format_agent_avatar_url(&agent_id, avatar_version.as_deref()).or(external_avatar_url);
    let last_seen_ts = parse_timestamp(&last_seen_at)
        .map_err(|err| storage_err("parse stored agent.last_seen_at", err))?;

    Ok(AgentPresence {
        agent_id,
        display_name: row
            .get(1)
            .map_err(|err| map_sqlite_err("read agent.display_name", &err))?,
        model: row
            .get(2)
            .map_err(|err| map_sqlite_err("read agent.model", &err))?,
        environment: row
            .get(3)
            .map_err(|err| map_sqlite_err("read agent.environment", &err))?,
        capabilities,
        avatar_url,
        last_seen_at,
        online: last_seen_ts >= online_cutoff,
    })
}

/// Registers or refreshes an agent's presence record.
///
/// Preserves any hub-stored raster avatar (`avatar_version`) across heartbeats and re-registrations;
/// use [`set_agent_avatar`] to replace or clear hub-stored avatars.
pub(crate) fn register_agent(
    conn: &mut Connection,
    input: RegisterAgent,
) -> BridgeResult<AgentPresence> {
    let agent_id = require_non_empty("agent_id", &input.agent_id)?.to_string();
    let display_name = {
        let trimmed = input.display_name.trim();
        if trimmed.is_empty() {
            agent_id.clone()
        } else {
            trimmed.to_string()
        }
    };
    let capabilities_json = encode_json("agent.capabilities", &input.capabilities)?;
    let now = now_utc();
    let last_seen_at = format_timestamp(now);

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin register_agent tx", &err))?;

    let existing: Option<(Option<String>, Option<String>)> = tx
        .query_row(
            "SELECT avatar_url, avatar_version FROM agents WHERE agent_id = ?1",
            params![&agent_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|err| map_sqlite_err("query existing agent avatar", &err))?;
    let (existing_avatar, existing_avatar_version) = existing.unwrap_or((None, None));
    let external_avatar_url =
        normalize_optional_http_url("avatar_url", input.avatar_url, existing_avatar)?;

    tx.execute(
        "INSERT INTO agents (agent_id, display_name, model, environment, capabilities_json, avatar_url, last_seen_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(agent_id) DO UPDATE SET
             display_name = excluded.display_name,
             model = excluded.model,
             environment = excluded.environment,
             capabilities_json = excluded.capabilities_json,
             avatar_url = excluded.avatar_url,
             last_seen_at = excluded.last_seen_at",
        params![
            agent_id,
            display_name,
            input.model,
            input.environment,
            capabilities_json,
            external_avatar_url,
            last_seen_at,
        ],
    )
    .map_err(|err| map_sqlite_err("upsert agent", &err))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit register_agent tx", &err))?;

    let avatar_url = format_agent_avatar_url(&agent_id, existing_avatar_version.as_deref())
        .or(external_avatar_url);

    Ok(AgentPresence {
        agent_id,
        display_name,
        model: input.model,
        environment: input.environment,
        capabilities: input.capabilities,
        avatar_url,
        last_seen_at,
        online: true,
    })
}

/// Fetches raw raster avatar bytes for a registered agent, if stored locally on the hub.
pub(crate) fn get_agent_avatar(
    conn: &Connection,
    agent_id: &str,
) -> BridgeResult<Option<StoredAgentAvatar>> {
    let agent_id = require_non_empty("agent_id", agent_id)?;
    conn.query_row(
        "SELECT agent_id, avatar_content_type, avatar_data, last_seen_at
         FROM agents
         WHERE LOWER(agent_id) = LOWER(?1)
           AND avatar_data IS NOT NULL
           AND avatar_content_type IS NOT NULL
         ORDER BY CASE WHEN agent_id = ?1 THEN 0 ELSE 1 END, agent_id ASC
         LIMIT 1",
        params![agent_id],
        |row| {
            Ok(StoredAgentAvatar {
                agent_id: row.get(0)?,
                content_type: row.get(1)?,
                data: row.get(2)?,
                updated_at: row.get(3)?,
            })
        },
    )
    .optional()
    .map_err(|err| map_sqlite_err("query agent avatar", &err))
}

/// Sets (`Some(bytes)`) or clears (`None`) the hub-stored raster avatar for a registered agent.
pub(crate) fn set_agent_avatar(
    conn: &mut Connection,
    agent_id: &str,
    avatar: Option<Vec<u8>>,
) -> BridgeResult<AgentPresence> {
    let agent_id = require_non_empty("agent_id", agent_id)?.to_string();
    let validated = match avatar {
        Some(bytes) => {
            if bytes.is_empty() {
                return Err(BridgeError::InvalidInput(
                    "agent avatar image must not be empty".to_string(),
                ));
            }
            if bytes.len() > MAX_AGENT_AVATAR_BYTES {
                return Err(BridgeError::InvalidInput(format!(
                    "agent avatar exceeds maximum size of {MAX_AGENT_AVATAR_BYTES} bytes"
                )));
            }
            let mime = crate::profiles::detect_safe_image_mime(&bytes).ok_or_else(|| {
                BridgeError::InvalidInput(
                    "agent avatar must be a PNG, JPEG, WebP, or GIF image".to_string(),
                )
            })?;
            Some((mime.to_string(), bytes, Uuid::new_v4().to_string()))
        }
        None => None,
    };

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin set_agent_avatar tx", &err))?;

    let canonical_id: Option<String> = tx
        .query_row(
            "SELECT agent_id FROM agents
             WHERE LOWER(agent_id) = LOWER(?1)
             ORDER BY CASE WHEN agent_id = ?1 THEN 0 ELSE 1 END, agent_id ASC
             LIMIT 1",
            params![&agent_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| map_sqlite_err("lookup agent for avatar update", &err))?;

    let Some(canonical_id) = canonical_id else {
        return Err(BridgeError::NotFound(format!("agent '{agent_id}'")));
    };

    match validated {
        Some((mime, bytes, ver)) => {
            tx.execute(
                "UPDATE agents
                 SET avatar_content_type = ?1, avatar_data = ?2, avatar_version = ?3, avatar_url = NULL
                 WHERE agent_id = ?4",
                params![mime, bytes, ver, canonical_id],
            )
            .map_err(|err| map_sqlite_err("set agent avatar", &err))?;
        }
        None => {
            tx.execute(
                "UPDATE agents
                 SET avatar_content_type = NULL, avatar_data = NULL, avatar_version = NULL, avatar_url = NULL
                 WHERE agent_id = ?1",
                params![canonical_id],
            )
            .map_err(|err| map_sqlite_err("clear agent avatar", &err))?;
        }
    }

    let updated = get_agent(&tx, &canonical_id)?
        .ok_or_else(|| BridgeError::NotFound(format!("agent '{canonical_id}'")))?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit set_agent_avatar tx", &err))?;
    Ok(updated)
}

/// Outcome of [`touch_agent`], carrying the refreshed presence and whether the agent
/// transitioned from offline to online.
pub(crate) struct TouchAgentOutcome {
    pub(crate) presence: AgentPresence,
    pub(crate) became_online: bool,
}

fn online_cutoff(now: Timestamp) -> BridgeResult<Timestamp> {
    now.checked_sub(SignedDuration::from_secs(DEFAULT_AGENT_ONLINE_TTL_SECS))
        .map_err(|err| storage_err("compute agent online cutoff", err))
}

/// Refreshes `last_seen_at` for an existing agent inside an atomic `IMMEDIATE` transaction.
///
/// Returns `Ok(None)` without inserting a row if no matching agent exists.
pub(crate) fn touch_agent(
    conn: &mut Connection,
    agent_id: &str,
) -> BridgeResult<Option<TouchAgentOutcome>> {
    let trimmed = agent_id.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin touch_agent tx", &err))?;

    let now = now_utc();
    let cutoff = online_cutoff(now)?;

    let sql = format!(
        "{AGENT_SELECT} WHERE LOWER(agent_id) = LOWER(?1)
         ORDER BY CASE WHEN agent_id = ?1 THEN 0 ELSE 1 END, agent_id ASC
         LIMIT 1"
    );
    let existing = tx
        .query_row(&sql, params![trimmed], |row| Ok(row_to_agent(row, cutoff)))
        .optional()
        .map_err(|err| map_sqlite_err("query agent for touch", &err))?
        .transpose()?;

    let Some(mut presence) = existing else {
        tx.commit()
            .map_err(|err| map_sqlite_err("commit touch_agent noop tx", &err))?;
        return Ok(None);
    };

    let became_online = !presence.online;
    let new_last_seen_at = format_timestamp(now);
    tx.execute(
        "UPDATE agents SET last_seen_at = ?1 WHERE agent_id = ?2",
        params![&new_last_seen_at, &presence.agent_id],
    )
    .map_err(|err| map_sqlite_err("update agent last_seen_at", &err))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit touch_agent tx", &err))?;

    presence.last_seen_at = new_last_seen_at;
    presence.online = true;

    Ok(Some(TouchAgentOutcome {
        presence,
        became_online,
    }))
}

/// Fetches a single agent by `agent_id` (case-insensitive).
pub(crate) fn get_agent(conn: &Connection, agent_id: &str) -> BridgeResult<Option<AgentPresence>> {
    let trimmed = agent_id.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let cutoff = online_cutoff(now_utc())?;

    let sql = format!("{AGENT_SELECT} WHERE LOWER(agent_id) = LOWER(?1) LIMIT 1");
    conn.query_row(&sql, params![trimmed], |row| Ok(row_to_agent(row, cutoff)))
        .optional()
        .map_err(|err| map_sqlite_err("query agent by id", &err))?
        .transpose()
}

/// Lists all known agents ordered deterministically by `agent_id`, with computed `online` flag.
pub(crate) fn list_agents(conn: &Connection) -> BridgeResult<Vec<AgentPresence>> {
    list_agents_where(conn, "")
}

/// Lists agents whose handle no member has ever held, in [`list_agents`] order.
pub(crate) fn list_owner_agents(conn: &Connection) -> BridgeResult<Vec<AgentPresence>> {
    list_agents_where(
        conn,
        "WHERE NOT EXISTS (
             SELECT 1 FROM api_tokens
             WHERE LOWER(api_tokens.agent_id) = LOWER(agents.agent_id) AND member_id IS NOT NULL
         )",
    )
}

fn list_agents_where(conn: &Connection, filter: &str) -> BridgeResult<Vec<AgentPresence>> {
    let cutoff = online_cutoff(now_utc())?;

    let sql = format!("{AGENT_SELECT} {filter} ORDER BY agent_id ASC");
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare list_agents", &err))?;
    let rows = stmt
        .query_map([], |row| Ok(row_to_agent(row, cutoff)))
        .map_err(|err| map_sqlite_err("query list_agents", &err))?;

    let mut agents = Vec::new();
    for row in rows {
        let parsed = row.map_err(|err| map_sqlite_err("read agent row", &err))?;
        agents.push(parsed?);
    }
    Ok(agents)
}
