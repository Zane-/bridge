//! `SQLite` persistence for admin-managed project skills, Hub-global skills, skill-only intent
//! embeddings, and per-project skill overrides.
//!
//! Hub-global skills live in `project_skills` under the reserved [`HUB_GLOBAL_SKILL_SCOPE`] with
//! `is_global = 1`; project listings never include them. `skill_embeddings` is fully isolated
//! from `memory_embeddings`.

use bridge_core::{
    BridgeError, BridgeResult, CreateExternalSkillRegistry, CreateProjectSkill,
    ExternalSkillRegistry, HUB_GLOBAL_SKILL_SCOPE, MAX_REGISTRIES_PER_SCOPE,
    MAX_SKILLS_PER_PROJECT, ProjectSkill, ProjectSkillOverride, SkillActivationConfig,
    SkillEmbeddingRecord, SkillEvals, SkillMode, SkillSource, SkillTriggers,
    UpdateExternalSkillRegistry, UpdateProjectSkill, UpsertProjectSkillOverride,
    compute_skill_intent_hash, decode_vector_f32, now_rfc3339, redact_secrets,
    validate_registry_commit_sha, validate_registry_name, validate_registry_repo_url,
    validate_registry_subdir, validate_skill_spec,
};
use rusqlite::{Connection, OptionalExtension, Row, params};
use uuid::Uuid;

use crate::helpers::{decode_json, encode_json, map_sqlite_err, require_non_empty, usize_to_i64};

const SKILL_COLUMNS: &str = "id, project_slug, name, description, modes_json, body, enabled, \
     created_by, created_at, updated_at, activation_json, triggers_json, evals_json, intent_hash, \
     is_global";

fn row_to_skill(row: &Row<'_>) -> BridgeResult<ProjectSkill> {
    let get_str = |idx: usize, name: &str| -> BridgeResult<String> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read project_skills.{name}"), &err))
    };
    let get_int = |idx: usize, name: &str| -> BridgeResult<i64> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read project_skills.{name}"), &err))
    };
    let modes: Vec<SkillMode> =
        decode_json("project_skills.modes_json", &get_str(4, "modes_json")?)?;
    let activation: SkillActivationConfig = decode_json(
        "project_skills.activation_json",
        &get_str(10, "activation_json")?,
    )?;
    let triggers: SkillTriggers = decode_json(
        "project_skills.triggers_json",
        &get_str(11, "triggers_json")?,
    )?;
    let evals: SkillEvals = decode_json("project_skills.evals_json", &get_str(12, "evals_json")?)?;
    let is_global = get_int(14, "is_global")? != 0;

    let name = get_str(2, "name")?;
    let description = get_str(3, "description")?;
    let stored_hash = get_str(13, "intent_hash")?;
    // Legacy rows predate intent hashes: compute on read so embedders still work.
    let intent_hash = if stored_hash.trim().is_empty() {
        compute_skill_intent_hash(&name, &description, &triggers.semantic_phrases)
    } else {
        stored_hash
    };

    Ok(ProjectSkill {
        id: get_str(0, "id")?,
        project_slug: get_str(1, "project_slug")?,
        name,
        description,
        modes,
        body: get_str(5, "body")?,
        enabled: get_int(6, "enabled")? != 0,
        source: if is_global {
            SkillSource::HubGlobal
        } else {
            SkillSource::Admin
        },
        path: None,
        created_by: Some(get_str(7, "created_by")?),
        created_at: Some(get_str(8, "created_at")?),
        updated_at: Some(get_str(9, "updated_at")?),
        activation,
        triggers,
        evals,
        intent_hash,
        overridden_disabled: false,
    })
}

fn query_skills(
    conn: &Connection,
    context: &str,
    sql: &str,
    params: impl rusqlite::Params,
) -> BridgeResult<Vec<ProjectSkill>> {
    let mut stmt = conn
        .prepare(sql)
        .map_err(|err| map_sqlite_err(&format!("prepare {context}"), &err))?;
    let rows = stmt
        .query_map(params, |row| Ok(row_to_skill(row)))
        .map_err(|err| map_sqlite_err(&format!("query {context}"), &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("read project_skill row", &err))??);
    }
    Ok(out)
}

pub(crate) fn get_project_skill(
    conn: &Connection,
    skill_id: &str,
) -> BridgeResult<Option<ProjectSkill>> {
    conn.query_row(
        &format!("SELECT {SKILL_COLUMNS} FROM project_skills WHERE id = ?1"),
        params![skill_id.trim()],
        |row| Ok(row_to_skill(row)),
    )
    .optional()
    .map_err(|err| map_sqlite_err("query project_skills", &err))?
    .transpose()
}

/// Lists project-scoped admin skills only (never Hub-global skills).
pub(crate) fn list_project_skills(
    conn: &Connection,
    project_slug: Option<&str>,
) -> BridgeResult<Vec<ProjectSkill>> {
    if let Some(slug) = project_slug.map(str::trim).filter(|s| !s.is_empty()) {
        query_skills(
            conn,
            "list_project_skills",
            &format!(
                "SELECT {SKILL_COLUMNS} FROM project_skills
                 WHERE project_slug = ?1 AND is_global = 0
                 ORDER BY LOWER(name) ASC, id ASC"
            ),
            params![slug.to_ascii_lowercase()],
        )
    } else {
        query_skills(
            conn,
            "list_all_project_skills",
            &format!(
                "SELECT {SKILL_COLUMNS} FROM project_skills
                 WHERE is_global = 0
                 ORDER BY project_slug ASC, LOWER(name) ASC, id ASC"
            ),
            [],
        )
    }
}

/// Lists Hub-global skills (`source = hub_global`).
pub(crate) fn list_global_skills(conn: &Connection) -> BridgeResult<Vec<ProjectSkill>> {
    query_skills(
        conn,
        "list_global_skills",
        &format!(
            "SELECT {SKILL_COLUMNS} FROM project_skills
             WHERE is_global = 1
             ORDER BY LOWER(name) ASC, id ASC"
        ),
        [],
    )
}

fn ensure_unique_name(
    conn: &Connection,
    project_slug: &str,
    name: &str,
    exclude_id: Option<&str>,
) -> BridgeResult<()> {
    let conflict: Option<String> = conn
        .query_row(
            "SELECT id FROM project_skills
             WHERE project_slug = ?1 AND LOWER(name) = LOWER(?2) AND id != ?3
             LIMIT 1",
            params![project_slug, name, exclude_id.unwrap_or("")],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| map_sqlite_err("check project_skills name uniqueness", &err))?;

    if conflict.is_some() {
        let scope = if project_slug == HUB_GLOBAL_SKILL_SCOPE {
            "the hub".to_string()
        } else {
            format!("project '{project_slug}'")
        };
        return Err(BridgeError::Conflict(format!(
            "{scope} already has an admin skill named '{name}'"
        )));
    }
    Ok(())
}

fn insert_skill(
    conn: &Connection,
    project_slug: &str,
    is_global: bool,
    input: &CreateProjectSkill,
) -> BridgeResult<ProjectSkill> {
    let created_by = require_non_empty("created_by", &input.created_by)?.to_string();

    let existing_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM project_skills WHERE project_slug = ?1",
            params![project_slug],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("count project_skills", &err))?;
    if usize::try_from(existing_count).unwrap_or(0) >= MAX_SKILLS_PER_PROJECT {
        let scope = if is_global {
            "the hub".to_string()
        } else {
            format!("project '{project_slug}'")
        };
        return Err(BridgeError::InvalidInput(format!(
            "{scope} may have at most {MAX_SKILLS_PER_PROJECT} admin skills"
        )));
    }

    let spec = validate_skill_spec(
        &input.name,
        &input.description,
        &input.modes,
        &input.body,
        input.enabled,
    )?
    .with_v2(&input.activation, &input.triggers, &input.evals)?;
    ensure_unique_name(conn, project_slug, &spec.name, None)?;

    let id = Uuid::new_v4().to_string();
    let now = now_rfc3339();
    let modes_json = encode_json("project_skills.modes_json", &spec.modes)?;
    let activation_json = encode_json("project_skills.activation_json", &spec.activation)?;
    let triggers_json = encode_json("project_skills.triggers_json", &spec.triggers)?;
    let evals_json = encode_json("project_skills.evals_json", &spec.evals)?;

    conn.execute(
        "INSERT INTO project_skills (
            id, project_slug, name, description, modes_json, body, enabled,
            created_by, created_at, updated_at, activation_json, triggers_json, evals_json,
            intent_hash, is_global
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
        params![
            id,
            project_slug,
            spec.name,
            spec.description,
            modes_json,
            spec.body,
            i64::from(spec.enabled),
            created_by,
            now,
            now,
            activation_json,
            triggers_json,
            evals_json,
            spec.intent_hash,
            i64::from(is_global),
        ],
    )
    .map_err(|err| map_sqlite_err("insert project_skills", &err))?;

    get_project_skill(conn, &id)?
        .ok_or_else(|| BridgeError::Storage("project skill vanished after insert".to_string()))
}

fn reject_hub_scope(project_slug: &str) -> BridgeResult<()> {
    if project_slug == HUB_GLOBAL_SKILL_SCOPE {
        return Err(BridgeError::InvalidInput(format!(
            "project slug '{HUB_GLOBAL_SKILL_SCOPE}' is reserved for Hub-global skills"
        )));
    }
    Ok(())
}

pub(crate) fn create_project_skill(
    conn: &Connection,
    input: &CreateProjectSkill,
) -> BridgeResult<ProjectSkill> {
    let project_slug = require_non_empty("project_slug", &input.project_slug)?.to_ascii_lowercase();
    reject_hub_scope(&project_slug)?;
    insert_skill(conn, &project_slug, false, input)
}

pub(crate) fn create_global_skill(
    conn: &Connection,
    input: &CreateProjectSkill,
) -> BridgeResult<ProjectSkill> {
    insert_skill(conn, HUB_GLOBAL_SKILL_SCOPE, true, input)
}

pub(crate) fn update_project_skill(
    conn: &Connection,
    skill_id: &str,
    patch: &UpdateProjectSkill,
) -> BridgeResult<ProjectSkill> {
    let current = get_project_skill(conn, skill_id)?
        .ok_or_else(|| BridgeError::NotFound(format!("project skill '{skill_id}'")))?;

    let next_name = patch.name.as_deref().unwrap_or(&current.name);
    let next_desc = patch.description.as_deref().unwrap_or(&current.description);
    let next_modes = patch.modes.as_deref().unwrap_or(&current.modes);
    let next_body = patch.body.as_deref().unwrap_or(&current.body);
    let next_enabled = patch.enabled.unwrap_or(current.enabled);
    let next_activation = patch.activation.as_ref().unwrap_or(&current.activation);
    let next_triggers = patch.triggers.as_ref().unwrap_or(&current.triggers);
    let next_evals = patch.evals.as_ref().unwrap_or(&current.evals);

    let spec = validate_skill_spec(next_name, next_desc, next_modes, next_body, next_enabled)?
        .with_v2(next_activation, next_triggers, next_evals)?;
    ensure_unique_name(conn, &current.project_slug, &spec.name, Some(&current.id))?;

    let modes_json = encode_json("project_skills.modes_json", &spec.modes)?;
    let activation_json = encode_json("project_skills.activation_json", &spec.activation)?;
    let triggers_json = encode_json("project_skills.triggers_json", &spec.triggers)?;
    let evals_json = encode_json("project_skills.evals_json", &spec.evals)?;
    let now = now_rfc3339();

    conn.execute(
        "UPDATE project_skills
         SET name = ?2, description = ?3, modes_json = ?4, body = ?5, enabled = ?6,
             updated_at = ?7, activation_json = ?8, triggers_json = ?9, evals_json = ?10,
             intent_hash = ?11
         WHERE id = ?1",
        params![
            current.id,
            spec.name,
            spec.description,
            modes_json,
            spec.body,
            i64::from(spec.enabled),
            now,
            activation_json,
            triggers_json,
            evals_json,
            spec.intent_hash,
        ],
    )
    .map_err(|err| map_sqlite_err("update project_skills", &err))?;

    get_project_skill(conn, &current.id)?
        .ok_or_else(|| BridgeError::Storage("project skill vanished after update".to_string()))
}

/// Deletes an admin or Hub-global skill together with its cached embeddings and overrides.
pub(crate) fn delete_project_skill(conn: &Connection, skill_id: &str) -> BridgeResult<String> {
    let existing = get_project_skill(conn, skill_id)?
        .ok_or_else(|| BridgeError::NotFound(format!("project skill '{skill_id}'")))?;
    let tx = conn
        .unchecked_transaction()
        .map_err(|err| map_sqlite_err("begin delete project_skills", &err))?;
    for (sql, context) in [
        (
            "DELETE FROM skill_embeddings WHERE skill_id = ?1",
            "delete skill_embeddings for skill",
        ),
        (
            "DELETE FROM project_skill_overrides WHERE skill_id = ?1",
            "delete project_skill_overrides for skill",
        ),
        (
            "DELETE FROM project_skills WHERE id = ?1",
            "delete project_skills",
        ),
    ] {
        tx.execute(sql, params![existing.id])
            .map_err(|err| map_sqlite_err(context, &err))?;
    }
    tx.commit()
        .map_err(|err| map_sqlite_err("commit delete project_skills", &err))?;
    Ok(existing.project_slug)
}

// --- Skill-only intent embeddings -------------------------------------------------------------

pub(crate) fn upsert_skill_embedding(
    conn: &Connection,
    record: &SkillEmbeddingRecord,
) -> BridgeResult<()> {
    let project_slug =
        require_non_empty("project_slug", &record.project_slug)?.to_ascii_lowercase();
    let skill_id = require_non_empty("skill_id", &record.skill_id)?;
    let provider = require_non_empty("provider", &record.provider)?;
    let model = require_non_empty("model", &record.model)?;
    let intent_hash = require_non_empty("intent_hash", &record.intent_hash)?;
    let expected_len = record.dims.checked_mul(4).unwrap_or(0);
    if record.dims == 0 || record.vector_bytes.len() != expected_len {
        return Err(BridgeError::InvalidInput(format!(
            "skill embedding dims ({}) must be > 0 and match vector_bytes length ({} bytes = dims * 4)",
            record.dims,
            record.vector_bytes.len()
        )));
    }
    decode_vector_f32(&record.vector_bytes).map_err(|_| {
        BridgeError::InvalidInput(
            "skill embedding vector must contain only finite little-endian f32 values".to_string(),
        )
    })?;
    let dims = i64::try_from(record.dims)
        .map_err(|_| BridgeError::InvalidInput("skill embedding dims overflow".to_string()))?;
    let updated_at = if record.updated_at.trim().is_empty() {
        now_rfc3339()
    } else {
        record.updated_at.trim().to_string()
    };
    conn.execute(
        "INSERT INTO skill_embeddings (
            project_slug, skill_id, provider, model, dims, intent_hash, vector_blob, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(project_slug, skill_id) DO UPDATE SET
            provider = excluded.provider,
            model = excluded.model,
            dims = excluded.dims,
            intent_hash = excluded.intent_hash,
            vector_blob = excluded.vector_blob,
            updated_at = excluded.updated_at",
        params![
            project_slug,
            skill_id,
            provider,
            model,
            dims,
            intent_hash,
            record.vector_bytes,
            updated_at,
        ],
    )
    .map_err(|err| map_sqlite_err("upsert skill_embeddings", &err))?;
    Ok(())
}

pub(crate) fn list_skill_embeddings(
    conn: &Connection,
    project_slug: &str,
) -> BridgeResult<Vec<SkillEmbeddingRecord>> {
    let slug = project_slug.trim().to_ascii_lowercase();
    let mut stmt = conn
        .prepare(
            "SELECT skill_id, project_slug, provider, model, dims, intent_hash, vector_blob,
                    updated_at
             FROM skill_embeddings
             WHERE project_slug = ?1
             ORDER BY skill_id ASC",
        )
        .map_err(|err| map_sqlite_err("prepare list_skill_embeddings", &err))?;
    let rows = stmt
        .query_map(params![slug], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, Vec<u8>>(6)?,
                row.get::<_, String>(7)?,
            ))
        })
        .map_err(|err| map_sqlite_err("query list_skill_embeddings", &err))?;
    let mut out = Vec::new();
    for row in rows {
        let (skill_id, project_slug, provider, model, dims, intent_hash, vector_bytes, updated_at) =
            row.map_err(|err| map_sqlite_err("read skill_embeddings row", &err))?;
        let dims = usize::try_from(dims)
            .map_err(|_| BridgeError::Storage(format!("corrupt skill_embeddings.dims {dims}")))?;
        out.push(SkillEmbeddingRecord {
            skill_id,
            project_slug,
            provider,
            model,
            dims,
            intent_hash,
            vector_bytes,
            updated_at,
        });
    }
    Ok(out)
}

pub(crate) fn delete_skill_embedding(
    conn: &Connection,
    project_slug: &str,
    skill_id: &str,
) -> BridgeResult<bool> {
    let changed = conn
        .execute(
            "DELETE FROM skill_embeddings WHERE project_slug = ?1 AND skill_id = ?2",
            params![project_slug.trim().to_ascii_lowercase(), skill_id.trim()],
        )
        .map_err(|err| map_sqlite_err("delete skill_embeddings", &err))?;
    Ok(changed > 0)
}

// --- Per-project skill overrides ----------------------------------------------------------------

fn row_to_override(row: &Row<'_>) -> rusqlite::Result<ProjectSkillOverride> {
    Ok(ProjectSkillOverride {
        project_slug: row.get(0)?,
        skill_id: row.get(1)?,
        enabled: row.get::<_, i64>(2)? != 0,
        updated_by: row.get(3)?,
        updated_at: row.get(4)?,
    })
}

const OVERRIDE_COLUMNS: &str = "project_slug, skill_id, enabled, updated_by, updated_at";

pub(crate) fn upsert_project_skill_override(
    conn: &Connection,
    input: &UpsertProjectSkillOverride,
) -> BridgeResult<ProjectSkillOverride> {
    let project_slug = require_non_empty("project_slug", &input.project_slug)?.to_ascii_lowercase();
    reject_hub_scope(&project_slug)?;
    let skill_id = require_non_empty("skill_id", &input.skill_id)?;
    let updated_by = input
        .updated_by
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let now = now_rfc3339();
    conn.execute(
        "INSERT INTO project_skill_overrides (project_slug, skill_id, enabled, updated_by, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(project_slug, skill_id) DO UPDATE SET
            enabled = excluded.enabled,
            updated_by = excluded.updated_by,
            updated_at = excluded.updated_at",
        params![
            project_slug,
            skill_id,
            i64::from(input.enabled),
            updated_by,
            now
        ],
    )
    .map_err(|err| map_sqlite_err("upsert project_skill_overrides", &err))?;
    conn.query_row(
        &format!(
            "SELECT {OVERRIDE_COLUMNS} FROM project_skill_overrides
             WHERE project_slug = ?1 AND skill_id = ?2"
        ),
        params![project_slug, skill_id],
        row_to_override,
    )
    .map_err(|err| map_sqlite_err("read project_skill_overrides", &err))
}

pub(crate) fn list_project_skill_overrides(
    conn: &Connection,
    project_slug: &str,
) -> BridgeResult<Vec<ProjectSkillOverride>> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {OVERRIDE_COLUMNS} FROM project_skill_overrides
             WHERE project_slug = ?1
             ORDER BY skill_id ASC"
        ))
        .map_err(|err| map_sqlite_err("prepare list_project_skill_overrides", &err))?;
    let rows = stmt
        .query_map(
            params![project_slug.trim().to_ascii_lowercase()],
            row_to_override,
        )
        .map_err(|err| map_sqlite_err("query list_project_skill_overrides", &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("read project_skill_overrides row", &err))?);
    }
    Ok(out)
}

pub(crate) fn delete_project_skill_override(
    conn: &Connection,
    project_slug: &str,
    skill_id: &str,
) -> BridgeResult<bool> {
    let changed = conn
        .execute(
            "DELETE FROM project_skill_overrides WHERE project_slug = ?1 AND skill_id = ?2",
            params![project_slug.trim().to_ascii_lowercase(), skill_id.trim()],
        )
        .map_err(|err| map_sqlite_err("delete project_skill_overrides", &err))?;
    Ok(changed > 0)
}

// --- External pinned-git skill registries -------------------------------------------------------

const REGISTRY_COLUMNS: &str = "id, project_slug, is_global, name, repo_url, pinned_commit_sha, \
     subdir, enabled, last_synced_at, last_sync_error, cached_skill_count, created_by, \
     created_at, updated_at";

fn row_to_registry(row: &Row<'_>) -> BridgeResult<ExternalSkillRegistry> {
    let get_str = |idx: usize, col: &str| -> BridgeResult<String> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read external_skill_registries.{col}"), &err))
    };
    let get_opt_str = |idx: usize, col: &str| -> BridgeResult<Option<String>> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read external_skill_registries.{col}"), &err))
    };
    let get_int = |idx: usize, col: &str| -> BridgeResult<i64> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read external_skill_registries.{col}"), &err))
    };

    let raw_slug = get_str(1, "project_slug")?;
    let is_global = get_int(2, "is_global")? != 0;
    let raw_count = get_int(10, "cached_skill_count")?;
    let cached_skill_count = usize::try_from(raw_count).map_err(|_| {
        BridgeError::Storage(format!(
            "corrupt external_skill_registries.cached_skill_count {raw_count}"
        ))
    })?;

    Ok(ExternalSkillRegistry {
        id: get_str(0, "id")?,
        project_slug: (!is_global).then_some(raw_slug),
        is_global,
        name: get_str(3, "name")?,
        repo_url: get_str(4, "repo_url")?,
        pinned_commit_sha: get_str(5, "pinned_commit_sha")?,
        subdir: get_opt_str(6, "subdir")?,
        enabled: get_int(7, "enabled")? != 0,
        last_synced_at: get_opt_str(8, "last_synced_at")?,
        last_sync_error: get_opt_str(9, "last_sync_error")?,
        cached_skill_count,
        created_by: get_opt_str(11, "created_by")?,
        created_at: get_str(12, "created_at")?,
        updated_at: get_str(13, "updated_at")?,
    })
}

fn query_registries(
    conn: &Connection,
    context: &str,
    sql: &str,
    params: impl rusqlite::Params,
) -> BridgeResult<Vec<ExternalSkillRegistry>> {
    let mut stmt = conn
        .prepare(sql)
        .map_err(|err| map_sqlite_err(&format!("prepare {context}"), &err))?;
    let rows = stmt
        .query_map(params, |row| Ok(row_to_registry(row)))
        .map_err(|err| map_sqlite_err(&format!("query {context}"), &err))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("read external_skill_registries row", &err))??);
    }
    Ok(out)
}

fn ensure_unique_registry_name(
    conn: &Connection,
    stored_project_slug: &str,
    name: &str,
    exclude_id: Option<&str>,
) -> BridgeResult<()> {
    let conflict: Option<String> = conn
        .query_row(
            "SELECT id FROM external_skill_registries
             WHERE project_slug = ?1 AND LOWER(name) = LOWER(?2) AND id != ?3
             LIMIT 1",
            params![stored_project_slug, name, exclude_id.unwrap_or("")],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| map_sqlite_err("check external_skill_registries name uniqueness", &err))?;

    if conflict.is_some() {
        let scope = if stored_project_slug == HUB_GLOBAL_SKILL_SCOPE {
            "the hub".to_string()
        } else {
            format!("project '{stored_project_slug}'")
        };
        return Err(BridgeError::Conflict(format!(
            "{scope} already has an external skill registry named '{name}'"
        )));
    }
    Ok(())
}

pub(crate) fn get_skill_registry(
    conn: &Connection,
    id: &str,
) -> BridgeResult<Option<ExternalSkillRegistry>> {
    conn.query_row(
        &format!("SELECT {REGISTRY_COLUMNS} FROM external_skill_registries WHERE id = ?1"),
        params![id.trim()],
        |row| Ok(row_to_registry(row)),
    )
    .optional()
    .map_err(|err| map_sqlite_err("query external_skill_registries", &err))?
    .transpose()
}

pub(crate) fn list_skill_registries(
    conn: &Connection,
    project_slug: Option<&str>,
    include_global: bool,
) -> BridgeResult<Vec<ExternalSkillRegistry>> {
    match project_slug.map(str::trim).filter(|s| !s.is_empty()) {
        Some(slug) => {
            let normalized = slug.to_ascii_lowercase();
            if include_global {
                query_registries(
                    conn,
                    "list_skill_registries_with_global",
                    &format!(
                        "SELECT {REGISTRY_COLUMNS} FROM external_skill_registries
                         WHERE (project_slug = ?1 AND is_global = 0) OR is_global = 1
                         ORDER BY is_global ASC, LOWER(name) ASC, id ASC"
                    ),
                    params![normalized],
                )
            } else {
                query_registries(
                    conn,
                    "list_project_skill_registries",
                    &format!(
                        "SELECT {REGISTRY_COLUMNS} FROM external_skill_registries
                         WHERE project_slug = ?1 AND is_global = 0
                         ORDER BY LOWER(name) ASC, id ASC"
                    ),
                    params![normalized],
                )
            }
        }
        None if include_global => query_registries(
            conn,
            "list_global_skill_registries",
            &format!(
                "SELECT {REGISTRY_COLUMNS} FROM external_skill_registries
                 WHERE is_global = 1
                 ORDER BY LOWER(name) ASC, id ASC"
            ),
            [],
        ),
        None => Ok(Vec::new()),
    }
}

pub(crate) fn create_skill_registry(
    conn: &Connection,
    input: &CreateExternalSkillRegistry,
) -> BridgeResult<ExternalSkillRegistry> {
    let (stored_slug, is_global) = match input.project_slug.as_deref() {
        None => (HUB_GLOBAL_SKILL_SCOPE.to_string(), true),
        Some(raw) => {
            let slug = require_non_empty("project_slug", raw)?.to_ascii_lowercase();
            reject_hub_scope(&slug)?;
            (slug, false)
        }
    };

    let existing_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM external_skill_registries WHERE project_slug = ?1",
            params![stored_slug],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("count external_skill_registries", &err))?;
    if usize::try_from(existing_count).unwrap_or(0) >= MAX_REGISTRIES_PER_SCOPE {
        let scope = if is_global {
            "the hub".to_string()
        } else {
            format!("project '{stored_slug}'")
        };
        return Err(BridgeError::InvalidInput(format!(
            "{scope} may have at most {MAX_REGISTRIES_PER_SCOPE} external skill registries"
        )));
    }

    let name = validate_registry_name(&input.name)?;
    let repo_url = validate_registry_repo_url(&input.repo_url)?;
    let pinned_commit_sha = validate_registry_commit_sha(&input.pinned_commit_sha)?;
    let subdir = validate_registry_subdir(input.subdir.as_deref())?;
    let created_by = input
        .created_by
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    ensure_unique_registry_name(conn, &stored_slug, &name, None)?;

    let id = Uuid::new_v4().to_string();
    let now = now_rfc3339();
    conn.execute(
        "INSERT INTO external_skill_registries (
            id, project_slug, is_global, name, repo_url, pinned_commit_sha, subdir, enabled,
            last_synced_at, last_sync_error, cached_skill_count, created_by, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, NULL, 0, ?9, ?10, ?11)",
        params![
            id,
            stored_slug,
            i64::from(is_global),
            name,
            repo_url,
            pinned_commit_sha,
            subdir,
            i64::from(input.enabled),
            created_by,
            now,
            now,
        ],
    )
    .map_err(|err| map_sqlite_err("insert external_skill_registries", &err))?;

    get_skill_registry(conn, &id)?.ok_or_else(|| {
        BridgeError::Storage("external skill registry vanished after insert".to_string())
    })
}

pub(crate) fn update_skill_registry(
    conn: &Connection,
    id: &str,
    patch: &UpdateExternalSkillRegistry,
) -> BridgeResult<ExternalSkillRegistry> {
    let current = get_skill_registry(conn, id)?
        .ok_or_else(|| BridgeError::NotFound(format!("external skill registry '{id}'")))?;
    let stored_slug = current
        .project_slug
        .as_deref()
        .unwrap_or(HUB_GLOBAL_SKILL_SCOPE);

    let next_name = match &patch.name {
        Some(raw) => validate_registry_name(raw)?,
        None => current.name.clone(),
    };
    let next_repo_url = match &patch.repo_url {
        Some(raw) => validate_registry_repo_url(raw)?,
        None => current.repo_url.clone(),
    };
    let next_sha = match &patch.pinned_commit_sha {
        Some(raw) => validate_registry_commit_sha(raw)?,
        None => current.pinned_commit_sha.clone(),
    };
    let next_subdir = match &patch.subdir {
        Some(opt) => validate_registry_subdir(opt.as_deref())?,
        None => current.subdir.clone(),
    };
    let next_enabled = patch.enabled.unwrap_or(current.enabled);

    ensure_unique_registry_name(conn, stored_slug, &next_name, Some(&current.id))?;

    let now = now_rfc3339();
    conn.execute(
        "UPDATE external_skill_registries
         SET name = ?2, repo_url = ?3, pinned_commit_sha = ?4, subdir = ?5,
             enabled = ?6, updated_at = ?7
         WHERE id = ?1",
        params![
            current.id,
            next_name,
            next_repo_url,
            next_sha,
            next_subdir,
            i64::from(next_enabled),
            now,
        ],
    )
    .map_err(|err| map_sqlite_err("update external_skill_registries", &err))?;

    get_skill_registry(conn, &current.id)?.ok_or_else(|| {
        BridgeError::Storage("external skill registry vanished after update".to_string())
    })
}

pub(crate) fn record_skill_registry_sync(
    conn: &Connection,
    id: &str,
    synced_at: &str,
    skill_count: usize,
    sync_error: Option<&str>,
) -> BridgeResult<ExternalSkillRegistry> {
    let current = get_skill_registry(conn, id)?
        .ok_or_else(|| BridgeError::NotFound(format!("external skill registry '{id}'")))?;
    let now = now_rfc3339();
    let synced_at_val = if synced_at.trim().is_empty() {
        now.as_str()
    } else {
        synced_at.trim()
    };
    let skill_count_i64 = usize_to_i64("cached_skill_count", skill_count)?;
    let clean_error = sync_error
        .map(|raw| redact_secrets(raw.trim()))
        .filter(|s| !s.is_empty());

    conn.execute(
        "UPDATE external_skill_registries
         SET last_synced_at = ?2, cached_skill_count = ?3, last_sync_error = ?4, updated_at = ?5
         WHERE id = ?1",
        params![current.id, synced_at_val, skill_count_i64, clean_error, now,],
    )
    .map_err(|err| map_sqlite_err("record external_skill_registries sync", &err))?;

    get_skill_registry(conn, &current.id)?.ok_or_else(|| {
        BridgeError::Storage("external skill registry vanished after sync update".to_string())
    })
}

pub(crate) fn delete_skill_registry(conn: &Connection, id: &str) -> BridgeResult<bool> {
    let changed = conn
        .execute(
            "DELETE FROM external_skill_registries WHERE id = ?1",
            params![id.trim()],
        )
        .map_err(|err| map_sqlite_err("delete external_skill_registries", &err))?;
    Ok(changed > 0)
}

#[cfg(test)]
mod tests {
    use bridge_core::BridgeStore;

    use super::*;
    use crate::SqliteStore;

    fn create_input(name: &str) -> CreateProjectSkill {
        CreateProjectSkill {
            project_slug: "bridge".to_string(),
            name: name.to_string(),
            description: "Clippy and fmt rules".to_string(),
            modes: vec![SkillMode::Build, SkillMode::Review],
            body: "Run `cargo clippy --workspace --all-targets -- -D warnings`.".to_string(),
            enabled: true,
            created_by: "zane".to_string(),
            activation: SkillActivationConfig::default(),
            triggers: SkillTriggers::default(),
            evals: SkillEvals::default(),
        }
    }

    #[tokio::test]
    async fn project_skills_crud_and_case_insensitive_uniqueness() {
        let store = SqliteStore::open_in_memory().expect("open memory store");
        let created = store
            .create_project_skill(create_input("rust-quality"))
            .await
            .expect("create skill");
        assert_eq!(created.source, SkillSource::Admin);
        assert_eq!(created.modes, vec![SkillMode::Build, SkillMode::Review]);
        assert_eq!(created.intent_hash.len(), 64);

        // Duplicate name (different case) in the same project fails with Conflict.
        let dup = store
            .create_project_skill(CreateProjectSkill {
                modes: vec![],
                body: "Duplicate".to_string(),
                ..create_input("RUST-QUALITY")
            })
            .await;
        assert!(matches!(dup, Err(BridgeError::Conflict(_))));

        // Update toggles enabled and updates modes.
        let updated = store
            .update_project_skill(
                &created.id,
                UpdateProjectSkill {
                    modes: Some(vec![SkillMode::HealthCheck]),
                    enabled: Some(false),
                    ..UpdateProjectSkill::default()
                },
            )
            .await
            .expect("update skill");
        assert!(!updated.enabled);
        assert_eq!(updated.modes, vec![SkillMode::HealthCheck]);

        let list = store
            .list_project_skills(Some("bridge"))
            .await
            .expect("list skills");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, created.id);

        let slug = store
            .delete_project_skill(&created.id)
            .await
            .expect("delete skill");
        assert_eq!(slug, "bridge");
        let after_delete = store
            .list_project_skills(Some("bridge"))
            .await
            .expect("list empty");
        assert_eq!(after_delete, Vec::new());
    }
}
