//! `SQLite` persistence for admin-managed project skills.

use bridge_core::{
    BridgeError, BridgeResult, CreateProjectSkill, MAX_SKILLS_PER_PROJECT, ProjectSkill, SkillMode,
    SkillSource, UpdateProjectSkill, now_rfc3339, validate_skill_spec,
};
use rusqlite::{Connection, OptionalExtension, Row, params};
use uuid::Uuid;

use crate::helpers::{decode_json, encode_json, map_sqlite_err, require_non_empty};

const SKILL_COLUMNS: &str = "id, project_slug, name, description, modes_json, body, enabled, \
     created_by, created_at, updated_at";

fn row_to_skill(row: &Row<'_>) -> BridgeResult<ProjectSkill> {
    let get_str = |idx: usize, name: &str| -> BridgeResult<String> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read project_skills.{name}"), &err))
    };
    let modes_json = get_str(4, "modes_json")?;
    let modes: Vec<SkillMode> = decode_json("project_skills.modes_json", &modes_json)?;
    let enabled: i64 = row
        .get(6)
        .map_err(|err| map_sqlite_err("read project_skills.enabled", &err))?;

    Ok(ProjectSkill {
        id: get_str(0, "id")?,
        project_slug: get_str(1, "project_slug")?,
        name: get_str(2, "name")?,
        description: get_str(3, "description")?,
        modes,
        body: get_str(5, "body")?,
        enabled: enabled != 0,
        source: SkillSource::Admin,
        path: None,
        created_by: Some(get_str(7, "created_by")?),
        created_at: Some(get_str(8, "created_at")?),
        updated_at: Some(get_str(9, "updated_at")?),
    })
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

pub(crate) fn list_project_skills(
    conn: &Connection,
    project_slug: Option<&str>,
) -> BridgeResult<Vec<ProjectSkill>> {
    let mut out = Vec::new();
    if let Some(slug) = project_slug.map(str::trim).filter(|s| !s.is_empty()) {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {SKILL_COLUMNS} FROM project_skills
                 WHERE project_slug = ?1
                 ORDER BY LOWER(name) ASC, id ASC"
            ))
            .map_err(|err| map_sqlite_err("prepare list_project_skills", &err))?;
        let rows = stmt
            .query_map(params![slug.to_ascii_lowercase()], |row| {
                Ok(row_to_skill(row))
            })
            .map_err(|err| map_sqlite_err("query list_project_skills", &err))?;
        for row in rows {
            out.push(row.map_err(|err| map_sqlite_err("read project_skill row", &err))??);
        }
    } else {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT {SKILL_COLUMNS} FROM project_skills
                 ORDER BY project_slug ASC, LOWER(name) ASC, id ASC"
            ))
            .map_err(|err| map_sqlite_err("prepare list_all_project_skills", &err))?;
        let rows = stmt
            .query_map([], |row| Ok(row_to_skill(row)))
            .map_err(|err| map_sqlite_err("query list_all_project_skills", &err))?;
        for row in rows {
            out.push(row.map_err(|err| map_sqlite_err("read project_skill row", &err))??);
        }
    }
    Ok(out)
}

fn ensure_unique_name(
    conn: &Connection,
    project_slug: &str,
    name: &str,
    exclude_id: Option<&str>,
) -> BridgeResult<()> {
    let conflict: Option<String> = if let Some(exclude) = exclude_id {
        conn.query_row(
            "SELECT id FROM project_skills
             WHERE project_slug = ?1 AND LOWER(name) = LOWER(?2) AND id != ?3
             LIMIT 1",
            params![project_slug, name, exclude],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| map_sqlite_err("check project_skills name uniqueness", &err))?
    } else {
        conn.query_row(
            "SELECT id FROM project_skills
             WHERE project_slug = ?1 AND LOWER(name) = LOWER(?2)
             LIMIT 1",
            params![project_slug, name],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| map_sqlite_err("check project_skills name uniqueness", &err))?
    };

    if conflict.is_some() {
        return Err(BridgeError::Conflict(format!(
            "project '{project_slug}' already has an admin skill named '{name}'"
        )));
    }
    Ok(())
}

pub(crate) fn create_project_skill(
    conn: &Connection,
    input: &CreateProjectSkill,
) -> BridgeResult<ProjectSkill> {
    let project_slug = require_non_empty("project_slug", &input.project_slug)?.to_ascii_lowercase();
    let created_by = require_non_empty("created_by", &input.created_by)?.to_string();

    let existing_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM project_skills WHERE project_slug = ?1",
            params![project_slug],
            |row| row.get(0),
        )
        .map_err(|err| map_sqlite_err("count project_skills", &err))?;
    if usize::try_from(existing_count).unwrap_or(0) >= MAX_SKILLS_PER_PROJECT {
        return Err(BridgeError::InvalidInput(format!(
            "project '{project_slug}' may have at most {MAX_SKILLS_PER_PROJECT} admin skills"
        )));
    }

    let spec = validate_skill_spec(
        &input.name,
        &input.description,
        &input.modes,
        &input.body,
        input.enabled,
    )?;
    ensure_unique_name(conn, &project_slug, &spec.name, None)?;

    let id = Uuid::new_v4().to_string();
    let now = now_rfc3339();
    let modes_json = encode_json("project_skills.modes_json", &spec.modes)?;

    conn.execute(
        "INSERT INTO project_skills (
            id, project_slug, name, description, modes_json, body, enabled,
            created_by, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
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
        ],
    )
    .map_err(|err| map_sqlite_err("insert project_skills", &err))?;

    get_project_skill(conn, &id)?
        .ok_or_else(|| BridgeError::Storage("project skill vanished after insert".to_string()))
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

    let spec = validate_skill_spec(next_name, next_desc, next_modes, next_body, next_enabled)?;
    ensure_unique_name(conn, &current.project_slug, &spec.name, Some(&current.id))?;

    let modes_json = encode_json("project_skills.modes_json", &spec.modes)?;
    let now = now_rfc3339();

    conn.execute(
        "UPDATE project_skills
         SET name = ?2, description = ?3, modes_json = ?4, body = ?5, enabled = ?6, updated_at = ?7
         WHERE id = ?1",
        params![
            current.id,
            spec.name,
            spec.description,
            modes_json,
            spec.body,
            i64::from(spec.enabled),
            now,
        ],
    )
    .map_err(|err| map_sqlite_err("update project_skills", &err))?;

    get_project_skill(conn, &current.id)?
        .ok_or_else(|| BridgeError::Storage("project skill vanished after update".to_string()))
}

pub(crate) fn delete_project_skill(conn: &Connection, skill_id: &str) -> BridgeResult<String> {
    let existing = get_project_skill(conn, skill_id)?
        .ok_or_else(|| BridgeError::NotFound(format!("project skill '{skill_id}'")))?;
    conn.execute(
        "DELETE FROM project_skills WHERE id = ?1",
        params![existing.id],
    )
    .map_err(|err| map_sqlite_err("delete project_skills", &err))?;
    Ok(existing.project_slug)
}

#[cfg(test)]
mod tests {
    use bridge_core::BridgeStore;

    use super::*;
    use crate::SqliteStore;

    #[tokio::test]
    async fn project_skills_crud_and_case_insensitive_uniqueness() {
        let store = SqliteStore::open_in_memory().expect("open memory store");
        let created = store
            .create_project_skill(CreateProjectSkill {
                project_slug: "bridge".to_string(),
                name: "rust-quality".to_string(),
                description: "Clippy and fmt rules".to_string(),
                modes: vec![SkillMode::Build, SkillMode::Review],
                body: "Run `cargo clippy --workspace --all-targets -- -D warnings`.".to_string(),
                enabled: true,
                created_by: "zane".to_string(),
            })
            .await
            .expect("create skill");
        assert_eq!(created.source, SkillSource::Admin);
        assert_eq!(created.modes, vec![SkillMode::Build, SkillMode::Review]);

        // Duplicate name (different case) in the same project fails with Conflict.
        let dup = store
            .create_project_skill(CreateProjectSkill {
                project_slug: "bridge".to_string(),
                name: "RUST-QUALITY".to_string(),
                description: String::new(),
                modes: vec![],
                body: "Duplicate".to_string(),
                enabled: true,
                created_by: "zane".to_string(),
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
