//! Project and agent presence persistence operations.

use collab_core::{
    AgentPresence, CollabResult, DEFAULT_AGENT_ONLINE_TTL_SECS, Project, RegisterAgent,
    UpsertProject, format_timestamp, now_rfc3339, now_utc, parse_timestamp,
};
use jiff::{SignedDuration, Timestamp};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use uuid::Uuid;

use crate::helpers::{decode_json, encode_json, map_sqlite_err, require_non_empty, storage_err};

const PROJECT_SELECT: &str = "
    SELECT id, slug, name, repo, default_branch, goal, codepaths_json, conventions, discord_channel_id, created_at
    FROM projects
";

const AGENT_SELECT: &str = "
    SELECT agent_id, display_name, model, environment, capabilities_json, last_seen_at
    FROM agents
";

fn row_to_project(row: &Row<'_>) -> CollabResult<Project> {
    let codepaths_raw: String = row
        .get(6)
        .map_err(|err| map_sqlite_err("read project.codepaths_json", &err))?;
    let codepaths = decode_json("project.codepaths", &codepaths_raw)?;

    Ok(Project {
        id: row
            .get(0)
            .map_err(|err| map_sqlite_err("read project.id", &err))?,
        slug: row
            .get(1)
            .map_err(|err| map_sqlite_err("read project.slug", &err))?,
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
        created_at: row
            .get(9)
            .map_err(|err| map_sqlite_err("read project.created_at", &err))?,
    })
}

fn fetch_project_by_slug(conn: &Connection, slug: &str) -> CollabResult<Option<Project>> {
    let sql = format!("{PROJECT_SELECT} WHERE slug = ?1");
    conn.query_row(&sql, params![slug], |row| Ok(row_to_project(row)))
        .optional()
        .map_err(|err| map_sqlite_err("query project by slug", &err))?
        .transpose()
}

fn normalize_discord_channel(input: Option<String>, existing: Option<String>) -> Option<String> {
    match input {
        Some(raw) => {
            let trimmed = raw.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        None => existing,
    }
}

/// Creates or updates a project keyed by `input.slug`.
pub(crate) fn upsert_project(conn: &mut Connection, input: UpsertProject) -> CollabResult<Project> {
    let slug = require_non_empty("slug", &input.slug)?.to_string();
    let name = require_non_empty("name", &input.name)?.to_string();
    let default_branch = {
        let trimmed = input.default_branch.trim();
        if trimmed.is_empty() {
            "main".to_string()
        } else {
            trimmed.to_string()
        }
    };

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin upsert_project tx", &err))?;

    let project = if let Some(existing) = fetch_project_by_slug(&tx, &slug)? {
        let repo = input.repo.or(existing.repo);
        let goal = input.goal.unwrap_or(existing.goal);
        let codepaths = input.codepaths.unwrap_or(existing.codepaths);
        let conventions = input.conventions.unwrap_or(existing.conventions);
        let discord_channel_id =
            normalize_discord_channel(input.discord_channel_id, existing.discord_channel_id);
        let codepaths_json = encode_json("project.codepaths", &codepaths)?;

        tx.execute(
            "UPDATE projects
             SET name = ?1, repo = ?2, default_branch = ?3, goal = ?4, codepaths_json = ?5, conventions = ?6, discord_channel_id = ?7
             WHERE slug = ?8",
            params![
                name,
                repo,
                default_branch,
                goal,
                codepaths_json,
                conventions,
                discord_channel_id,
                slug
            ],
        )
        .map_err(|err| map_sqlite_err("update project", &err))?;

        Project {
            id: existing.id,
            slug,
            name,
            repo,
            default_branch,
            goal,
            codepaths,
            conventions,
            discord_channel_id,
            created_at: existing.created_at,
        }
    } else {
        let id = Uuid::new_v4().to_string();
        let created_at = now_rfc3339();
        let goal = input.goal.unwrap_or_default();
        let codepaths = input.codepaths.unwrap_or_default();
        let conventions = input.conventions.unwrap_or_default();
        let discord_channel_id = normalize_discord_channel(input.discord_channel_id, None);
        let codepaths_json = encode_json("project.codepaths", &codepaths)?;

        tx.execute(
            "INSERT INTO projects (id, slug, name, repo, default_branch, goal, codepaths_json, conventions, discord_channel_id, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                id,
                slug,
                name,
                input.repo,
                default_branch,
                goal,
                codepaths_json,
                conventions,
                discord_channel_id,
                created_at,
            ],
        )
        .map_err(|err| map_sqlite_err("insert project", &err))?;

        Project {
            id,
            slug,
            name,
            repo: input.repo,
            default_branch,
            goal,
            codepaths,
            conventions,
            discord_channel_id,
            created_at,
        }
    };

    tx.commit()
        .map_err(|err| map_sqlite_err("commit upsert_project tx", &err))?;
    Ok(project)
}

/// Lists all projects ordered deterministically by `slug`.
pub(crate) fn list_projects(conn: &Connection) -> CollabResult<Vec<Project>> {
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
pub(crate) fn get_project(conn: &Connection, slug: &str) -> CollabResult<Option<Project>> {
    fetch_project_by_slug(conn, slug.trim())
}

fn row_to_agent(row: &Row<'_>, online_cutoff: Timestamp) -> CollabResult<AgentPresence> {
    let caps_raw: String = row
        .get(4)
        .map_err(|err| map_sqlite_err("read agent.capabilities_json", &err))?;
    let capabilities = decode_json("agent.capabilities", &caps_raw)?;
    let last_seen_at: String = row
        .get(5)
        .map_err(|err| map_sqlite_err("read agent.last_seen_at", &err))?;
    let last_seen_ts = parse_timestamp(&last_seen_at)
        .map_err(|err| storage_err("parse stored agent.last_seen_at", err))?;

    Ok(AgentPresence {
        agent_id: row
            .get(0)
            .map_err(|err| map_sqlite_err("read agent.agent_id", &err))?,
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
        last_seen_at,
        online: last_seen_ts >= online_cutoff,
    })
}

/// Registers or refreshes an agent's presence record.
pub(crate) fn register_agent(
    conn: &mut Connection,
    input: RegisterAgent,
) -> CollabResult<AgentPresence> {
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

    conn.execute(
        "INSERT INTO agents (agent_id, display_name, model, environment, capabilities_json, last_seen_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(agent_id) DO UPDATE SET
             display_name = excluded.display_name,
             model = excluded.model,
             environment = excluded.environment,
             capabilities_json = excluded.capabilities_json,
             last_seen_at = excluded.last_seen_at",
        params![
            agent_id,
            display_name,
            input.model,
            input.environment,
            capabilities_json,
            last_seen_at,
        ],
    )
    .map_err(|err| map_sqlite_err("upsert agent", &err))?;

    Ok(AgentPresence {
        agent_id,
        display_name,
        model: input.model,
        environment: input.environment,
        capabilities: input.capabilities,
        last_seen_at,
        online: true,
    })
}

/// Lists all known agents ordered deterministically by `agent_id`, with computed `online` flag.
pub(crate) fn list_agents(conn: &Connection) -> CollabResult<Vec<AgentPresence>> {
    let now = now_utc();
    let online_cutoff = now
        .checked_sub(SignedDuration::from_secs(DEFAULT_AGENT_ONLINE_TTL_SECS))
        .map_err(|err| storage_err("compute agent online cutoff", err))?;

    let sql = format!("{AGENT_SELECT} ORDER BY agent_id ASC");
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare list_agents", &err))?;
    let rows = stmt
        .query_map([], |row| Ok(row_to_agent(row, online_cutoff)))
        .map_err(|err| map_sqlite_err("query list_agents", &err))?;

    let mut agents = Vec::new();
    for row in rows {
        let parsed = row.map_err(|err| map_sqlite_err("read agent row", &err))?;
        agents.push(parsed?);
    }
    Ok(agents)
}
