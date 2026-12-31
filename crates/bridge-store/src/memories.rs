//! `SQLite` persistence, `FTS5` lexical search, embedding storage, recall telemetry, and
//! per-project settings for the Bridge Project Memory System.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use bridge_core::{
    BridgeError, BridgeResult, CreateProjectMemory, MAX_MEMORY_PRIORITY,
    MAX_MEMORY_RECALL_LOG_PER_PROJECT, MemoryAutoCapturePolicy, MemoryConfidence,
    MemoryEmbeddingRecord, MemoryFilter, MemoryLink, MemoryLinkRel, MemoryRecallLogEntry,
    MemoryRecallMode, MemoryScope, MemorySource, ProjectMemory, ProjectMemorySettings,
    RecordMemoryRecall, RepoMemoryOverride, SkillMode, UpdateProjectMemory,
    UpdateProjectMemorySettings, UpsertRepoMemoryOverride, ValidatedMemorySpec,
    apply_memory_settings_patch, decode_vector_f32, encode_vector_f32, now_rfc3339,
    slugify_memory_title, validate_memory_spec,
};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params, types::Value};
use serde_json::Value as JsonValue;
use uuid::Uuid;

use crate::helpers::{
    bool_to_i64, decode_json, encode_json, i64_to_bool, i64_to_u64, map_sqlite_err,
    parse_stored_enum, require_non_empty, usize_to_i64,
};

const MEMORY_SELECT: &str = "
SELECT
    m.id,
    m.project_slug,
    m.slug,
    m.title,
    m.body,
    m.recall_mode,
    m.kind,
    m.concepts_json,
    m.triggers_json,
    m.scope_json,
    m.priority,
    m.source,
    m.repo_path,
    m.author_id,
    m.confidence,
    m.links_json,
    m.meta_json,
    m.content_hash,
    m.recall_count,
    m.last_recalled_at,
    EXISTS(
        SELECT 1 FROM memory_embeddings e
        WHERE e.memory_id = m.id
          AND e.project_slug = m.project_slug
          AND e.content_hash = m.content_hash
    ) AS embedded,
    m.created_at,
    m.updated_at
FROM project_memories m
";

const FTS_STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "by", "for", "from", "has", "have", "in", "is",
    "it", "of", "on", "or", "that", "the", "this", "to", "was", "were", "with",
];
const MAX_FTS_QUERY_TOKENS: usize = 24;

fn normalize_project_slug(raw: &str) -> BridgeResult<String> {
    Ok(require_non_empty("project_slug", raw)?.to_ascii_lowercase())
}

fn validate_optional_repo_path(raw: Option<&str>) -> BridgeResult<Option<String>> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(path) => {
            if path.chars().any(char::is_control) {
                return Err(BridgeError::InvalidInput(
                    "repo_path must not contain control characters".to_string(),
                ));
            }
            if path.chars().count() > 260 {
                return Err(BridgeError::InvalidInput(
                    "repo_path must be at most 260 characters".to_string(),
                ));
            }
            Ok(Some(path.to_string()))
        }
    }
}

fn row_to_memory(row: &Row<'_>) -> BridgeResult<ProjectMemory> {
    let get_str = |idx: usize, col: &str| -> BridgeResult<String> {
        row.get(idx)
            .map_err(|err| map_sqlite_err(&format!("read project_memories.{col}"), &err))
    };

    let recall_raw = get_str(5, "recall_mode")?;
    let recall =
        parse_stored_enum::<MemoryRecallMode>("project_memories.recall_mode", &recall_raw)?;

    let concepts_raw = get_str(7, "concepts_json")?;
    let concepts: Vec<String> = decode_json("project_memories.concepts_json", &concepts_raw)?;

    let triggers_raw = get_str(8, "triggers_json")?;
    let triggers: Vec<String> = decode_json("project_memories.triggers_json", &triggers_raw)?;

    let scope_raw = get_str(9, "scope_json")?;
    let scope: MemoryScope = decode_json("project_memories.scope_json", &scope_raw)?;

    let priority_i64: i64 = row
        .get(10)
        .map_err(|err| map_sqlite_err("read project_memories.priority", &err))?;
    let priority = u8::try_from(priority_i64).map_err(|_| {
        BridgeError::Storage(format!(
            "invalid stored project_memories.priority: {priority_i64}"
        ))
    })?;

    let source_raw = get_str(11, "source")?;
    let source = parse_stored_enum::<MemorySource>("project_memories.source", &source_raw)?;

    let repo_path: Option<String> = row
        .get(12)
        .map_err(|err| map_sqlite_err("read project_memories.repo_path", &err))?;

    let confidence_raw = get_str(14, "confidence")?;
    let confidence =
        parse_stored_enum::<MemoryConfidence>("project_memories.confidence", &confidence_raw)?;

    let links_raw = get_str(15, "links_json")?;
    let links: Vec<MemoryLink> = decode_json("project_memories.links_json", &links_raw)?;

    let meta_raw = get_str(16, "meta_json")?;
    let meta: BTreeMap<String, JsonValue> = decode_json("project_memories.meta_json", &meta_raw)?;

    let recall_count_i64: i64 = row
        .get(18)
        .map_err(|err| map_sqlite_err("read project_memories.recall_count", &err))?;
    let recall_count = i64_to_u64("project_memories.recall_count", recall_count_i64)?;

    let last_recalled_at: Option<String> = row
        .get(19)
        .map_err(|err| map_sqlite_err("read project_memories.last_recalled_at", &err))?;

    let embedded_i64: i64 = row
        .get(20)
        .map_err(|err| map_sqlite_err("read project_memories.embedded", &err))?;

    Ok(ProjectMemory {
        id: get_str(0, "id")?,
        project_slug: get_str(1, "project_slug")?,
        slug: get_str(2, "slug")?,
        title: get_str(3, "title")?,
        body: get_str(4, "body")?,
        recall,
        kind: get_str(6, "kind")?,
        concepts,
        triggers,
        scope,
        priority,
        source,
        repo_path,
        author_id: get_str(13, "author_id")?,
        confidence,
        links,
        meta,
        content_hash: get_str(17, "content_hash")?,
        recall_count,
        last_recalled_at,
        embedded: i64_to_bool(embedded_i64),
        created_at: get_str(21, "created_at")?,
        updated_at: get_str(22, "updated_at")?,
    })
}

fn fetch_memory(conn: &Connection, id: &str) -> BridgeResult<Option<ProjectMemory>> {
    conn.query_row(
        &format!("{MEMORY_SELECT} WHERE m.id = ?1"),
        params![id.trim()],
        |row| Ok(row_to_memory(row)),
    )
    .optional()
    .map_err(|err| map_sqlite_err("query project_memories by id", &err))?
    .transpose()
}

pub(crate) fn get_memory(conn: &Connection, id: &str) -> BridgeResult<Option<ProjectMemory>> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    fetch_memory(conn, trimmed)
}

pub(crate) fn get_memory_by_slug(
    conn: &Connection,
    project_slug: &str,
    slug: &str,
) -> BridgeResult<Option<ProjectMemory>> {
    let project_slug = project_slug.trim().to_ascii_lowercase();
    let slug = slug.trim();
    if project_slug.is_empty() || slug.is_empty() {
        return Ok(None);
    }
    conn.query_row(
        &format!("{MEMORY_SELECT} WHERE m.project_slug = ?1 AND LOWER(m.slug) = LOWER(?2)"),
        params![project_slug, slug],
        |row| Ok(row_to_memory(row)),
    )
    .optional()
    .map_err(|err| map_sqlite_err("query project_memories by slug", &err))?
    .transpose()
}

fn ensure_unique_slug(
    conn: &Connection,
    project_slug: &str,
    slug: &str,
    exclude_id: Option<&str>,
) -> BridgeResult<()> {
    let conflict: Option<String> = if let Some(exclude) = exclude_id {
        conn.query_row(
            "SELECT id FROM project_memories
             WHERE project_slug = ?1 AND LOWER(slug) = LOWER(?2) AND id != ?3
             LIMIT 1",
            params![project_slug, slug, exclude],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| map_sqlite_err("check project_memories slug uniqueness", &err))?
    } else {
        conn.query_row(
            "SELECT id FROM project_memories
             WHERE project_slug = ?1 AND LOWER(slug) = LOWER(?2)
             LIMIT 1",
            params![project_slug, slug],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| map_sqlite_err("check project_memories slug uniqueness", &err))?
    };

    if conflict.is_some() {
        return Err(BridgeError::Conflict(format!(
            "project '{project_slug}' already has a memory with slug '{slug}'"
        )));
    }
    Ok(())
}

fn sync_memory_secondary_indexes(
    conn: &Connection,
    memory_id: &str,
    project_slug: &str,
    spec: &ValidatedMemorySpec,
) -> BridgeResult<()> {
    conn.execute(
        "DELETE FROM memory_concepts WHERE memory_id = ?1",
        params![memory_id],
    )
    .map_err(|err| map_sqlite_err("clear memory_concepts", &err))?;
    for concept in &spec.concepts {
        conn.execute(
            "INSERT OR IGNORE INTO memory_concepts (memory_id, project_slug, concept)
             VALUES (?1, ?2, ?3)",
            params![memory_id, project_slug, concept],
        )
        .map_err(|err| map_sqlite_err("insert memory_concepts", &err))?;
    }

    conn.execute(
        "DELETE FROM memory_links WHERE memory_id = ?1",
        params![memory_id],
    )
    .map_err(|err| map_sqlite_err("clear memory_links", &err))?;
    for link in &spec.links {
        conn.execute(
            "INSERT OR IGNORE INTO memory_links (memory_id, project_slug, rel, target)
             VALUES (?1, ?2, ?3, ?4)",
            params![memory_id, project_slug, link.rel.as_str(), link.target],
        )
        .map_err(|err| map_sqlite_err("insert memory_links", &err))?;
    }

    conn.execute(
        "DELETE FROM memories_fts WHERE memory_id = ?1",
        params![memory_id],
    )
    .map_err(|err| map_sqlite_err("clear memories_fts", &err))?;
    let concepts_text = spec.concepts.join(" ");
    let triggers_text = spec.triggers.join(" ");
    conn.execute(
        "INSERT INTO memories_fts (memory_id, project_slug, title, body, concepts_text, triggers_text)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            memory_id,
            project_slug,
            spec.title,
            spec.body,
            concepts_text,
            triggers_text
        ],
    )
    .map_err(|err| map_sqlite_err("insert memories_fts", &err))?;

    Ok(())
}

/// Auto-demotes any non-hidden same-project memory targeted by a `Supersedes` link to `hidden`.
/// Strictly isolated to `project_slug` and never self-supersedes `source_id`.
fn apply_supersedes_demotions(
    conn: &Connection,
    project_slug: &str,
    source_id: &str,
    source_recall: MemoryRecallMode,
    links: &[MemoryLink],
    now: &str,
) -> BridgeResult<Vec<String>> {
    if source_recall == MemoryRecallMode::Hidden {
        return Ok(Vec::new());
    }
    let mut demoted_ids = BTreeSet::new();
    for link in links {
        if link.rel != MemoryLinkRel::Supersedes {
            continue;
        }
        let target = link.target.trim();
        if target.is_empty() {
            continue;
        }
        let mut stmt = conn
            .prepare(
                "SELECT id FROM project_memories
                 WHERE project_slug = ?1
                   AND id != ?2
                   AND recall_mode != 'hidden'
                   AND (id = ?3 OR LOWER(slug) = LOWER(?3))",
            )
            .map_err(|err| map_sqlite_err("prepare supersedes target lookup", &err))?;
        let rows = stmt
            .query_map(params![project_slug, source_id, target], |row| {
                row.get::<_, String>(0)
            })
            .map_err(|err| map_sqlite_err("query supersedes targets", &err))?;
        let mut matched = Vec::new();
        for row in rows {
            matched.push(row.map_err(|err| map_sqlite_err("read supersedes target id", &err))?);
        }
        for target_id in matched {
            let changed = conn
                .execute(
                    "UPDATE project_memories
                     SET recall_mode = 'hidden', updated_at = ?3
                     WHERE id = ?1 AND project_slug = ?2 AND recall_mode != 'hidden'",
                    params![target_id, project_slug, now],
                )
                .map_err(|err| map_sqlite_err("demote superseded memory", &err))?;
            if changed > 0 {
                demoted_ids.insert(target_id);
            }
        }
    }
    Ok(demoted_ids.into_iter().collect())
}

pub(crate) fn create_memory(
    conn: &mut Connection,
    input: &CreateProjectMemory,
) -> BridgeResult<(ProjectMemory, Vec<String>)> {
    let project_slug = normalize_project_slug(&input.project_slug)?;
    let author_id = require_non_empty("author_id", &input.author_id)?.to_string();
    let repo_path = validate_optional_repo_path(input.repo_path.as_deref())?;

    let spec = validate_memory_spec(
        input.slug.as_deref(),
        &input.title,
        &input.body,
        &input.kind,
        &input.concepts,
        &input.triggers,
        &input.scope,
        input.priority,
        &input.links,
        &input.meta,
    )?;

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin create_memory tx", &err))?;

    ensure_unique_slug(&tx, &project_slug, &spec.slug, None)?;

    let id = Uuid::new_v4().to_string();
    let now = now_rfc3339();
    let concepts_json = encode_json("project_memories.concepts_json", &spec.concepts)?;
    let triggers_json = encode_json("project_memories.triggers_json", &spec.triggers)?;
    let scope_json = encode_json("project_memories.scope_json", &spec.scope)?;
    let links_json = encode_json("project_memories.links_json", &spec.links)?;
    let meta_json = encode_json("project_memories.meta_json", &spec.meta)?;

    tx.execute(
        "INSERT INTO project_memories (
            id, project_slug, slug, title, body, recall_mode, kind,
            concepts_json, triggers_json, scope_json, priority, source, repo_path,
            author_id, confidence, links_json, meta_json, content_hash,
            recall_count, last_recalled_at, created_at, updated_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7,
            ?8, ?9, ?10, ?11, ?12, ?13,
            ?14, ?15, ?16, ?17, ?18,
            0, NULL, ?19, ?20
         )",
        params![
            id,
            project_slug,
            spec.slug,
            spec.title,
            spec.body,
            input.recall.as_str(),
            spec.kind,
            concepts_json,
            triggers_json,
            scope_json,
            i64::from(spec.priority),
            input.source.as_str(),
            repo_path,
            author_id,
            input.confidence.as_str(),
            links_json,
            meta_json,
            spec.content_hash,
            now,
            now,
        ],
    )
    .map_err(|err| map_sqlite_err("insert project_memories", &err))?;

    sync_memory_secondary_indexes(&tx, &id, &project_slug, &spec)?;

    let demoted =
        apply_supersedes_demotions(&tx, &project_slug, &id, input.recall, &spec.links, &now)?;

    let created = fetch_memory(&tx, &id)?
        .ok_or_else(|| BridgeError::Storage("project memory vanished after insert".to_string()))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit create_memory tx", &err))?;

    Ok((created, demoted))
}

struct ResolvedMemoryUpdate {
    spec: ValidatedMemorySpec,
    recall: MemoryRecallMode,
    confidence: MemoryConfidence,
    source: MemorySource,
    repo_path: Option<String>,
}

fn resolve_memory_update(
    current: &ProjectMemory,
    patch: &UpdateProjectMemory,
) -> BridgeResult<ResolvedMemoryUpdate> {
    let (recall, confidence) = match patch.approve_pin {
        Some(true) => (
            patch.recall.unwrap_or(MemoryRecallMode::Pinned),
            patch.confidence.unwrap_or(MemoryConfidence::Confirmed),
        ),
        Some(false) => (
            patch.recall.unwrap_or(MemoryRecallMode::Ambient),
            patch.confidence.unwrap_or(MemoryConfidence::Confirmed),
        ),
        None => (
            patch.recall.unwrap_or(current.recall),
            patch.confidence.unwrap_or(current.confidence),
        ),
    };

    let repo_path = match &patch.repo_path {
        Some(explicit) => validate_optional_repo_path(explicit.as_deref())?,
        None => current.repo_path.clone(),
    };

    let spec = validate_memory_spec(
        Some(patch.slug.as_deref().unwrap_or(&current.slug)),
        patch.title.as_deref().unwrap_or(&current.title),
        patch.body.as_deref().unwrap_or(&current.body),
        patch.kind.as_deref().unwrap_or(&current.kind),
        patch.concepts.as_deref().unwrap_or(&current.concepts),
        patch.triggers.as_deref().unwrap_or(&current.triggers),
        patch.scope.as_ref().unwrap_or(&current.scope),
        patch.priority.unwrap_or(current.priority),
        patch.links.as_deref().unwrap_or(&current.links),
        patch.meta.as_ref().unwrap_or(&current.meta),
    )?;

    Ok(ResolvedMemoryUpdate {
        spec,
        recall,
        confidence,
        source: patch.source.unwrap_or(current.source),
        repo_path,
    })
}

pub(crate) fn update_memory(
    conn: &mut Connection,
    id: &str,
    patch: &UpdateProjectMemory,
) -> BridgeResult<(ProjectMemory, Vec<String>)> {
    let id = require_non_empty("id", id)?.to_string();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin update_memory tx", &err))?;

    let current = fetch_memory(&tx, &id)?
        .ok_or_else(|| BridgeError::NotFound(format!("project memory '{id}'")))?;
    let next = resolve_memory_update(&current, patch)?;

    ensure_unique_slug(
        &tx,
        &current.project_slug,
        &next.spec.slug,
        Some(&current.id),
    )?;

    let concepts_json = encode_json("project_memories.concepts_json", &next.spec.concepts)?;
    let triggers_json = encode_json("project_memories.triggers_json", &next.spec.triggers)?;
    let scope_json = encode_json("project_memories.scope_json", &next.spec.scope)?;
    let links_json = encode_json("project_memories.links_json", &next.spec.links)?;
    let meta_json = encode_json("project_memories.meta_json", &next.spec.meta)?;
    let now = now_rfc3339();

    tx.execute(
        "UPDATE project_memories
         SET slug = ?3,
             title = ?4,
             body = ?5,
             recall_mode = ?6,
             kind = ?7,
             concepts_json = ?8,
             triggers_json = ?9,
             scope_json = ?10,
             priority = ?11,
             source = ?12,
             repo_path = ?13,
             confidence = ?14,
             links_json = ?15,
             meta_json = ?16,
             content_hash = ?17,
             updated_at = ?18
         WHERE id = ?1 AND project_slug = ?2",
        params![
            current.id,
            current.project_slug,
            next.spec.slug,
            next.spec.title,
            next.spec.body,
            next.recall.as_str(),
            next.spec.kind,
            concepts_json,
            triggers_json,
            scope_json,
            i64::from(next.spec.priority),
            next.source.as_str(),
            next.repo_path,
            next.confidence.as_str(),
            links_json,
            meta_json,
            next.spec.content_hash,
            now,
        ],
    )
    .map_err(|err| map_sqlite_err("update project_memories", &err))?;

    sync_memory_secondary_indexes(&tx, &current.id, &current.project_slug, &next.spec)?;

    let demoted = apply_supersedes_demotions(
        &tx,
        &current.project_slug,
        &current.id,
        next.recall,
        &next.spec.links,
        &now,
    )?;

    let updated = fetch_memory(&tx, &current.id)?
        .ok_or_else(|| BridgeError::Storage("project memory vanished after update".to_string()))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit update_memory tx", &err))?;

    Ok((updated, demoted))
}

pub(crate) fn delete_memory(conn: &mut Connection, id: &str) -> BridgeResult<String> {
    let id = require_non_empty("id", id)?.to_string();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin delete_memory tx", &err))?;

    let existing = fetch_memory(&tx, &id)?
        .ok_or_else(|| BridgeError::NotFound(format!("project memory '{id}'")))?;

    tx.execute(
        "DELETE FROM memories_fts WHERE memory_id = ?1",
        params![existing.id],
    )
    .map_err(|err| map_sqlite_err("delete memories_fts row", &err))?;

    tx.execute(
        "DELETE FROM project_memories WHERE id = ?1 AND project_slug = ?2",
        params![existing.id, existing.project_slug],
    )
    .map_err(|err| map_sqlite_err("delete project_memories row", &err))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit delete_memory tx", &err))?;

    Ok(existing.project_slug)
}

fn memory_matches_substring(memory: &ProjectMemory, query_lower: &str) -> bool {
    memory.title.to_ascii_lowercase().contains(query_lower)
        || memory.body.to_ascii_lowercase().contains(query_lower)
        || memory.slug.to_ascii_lowercase().contains(query_lower)
        || memory
            .concepts
            .iter()
            .any(|c| c.to_ascii_lowercase().contains(query_lower))
        || memory
            .triggers
            .iter()
            .any(|t| t.to_ascii_lowercase().contains(query_lower))
}

pub(crate) fn list_memories(
    conn: &Connection,
    filter: &MemoryFilter,
) -> BridgeResult<Vec<ProjectMemory>> {
    let mut sql = String::from(MEMORY_SELECT);
    sql.push_str(" WHERE 1 = 1");
    let mut values: Vec<Value> = Vec::new();

    if let Some(slug) = filter
        .project_slug
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        sql.push_str(" AND m.project_slug = ?");
        values.push(Value::Text(slug.to_ascii_lowercase()));
    }
    if let Some(recall) = filter.recall {
        sql.push_str(" AND m.recall_mode = ?");
        values.push(Value::Text(recall.as_str().to_string()));
    }
    if !filter.recall_modes.is_empty() {
        let placeholders = vec!["?"; filter.recall_modes.len()].join(", ");
        let _ = write!(sql, " AND m.recall_mode IN ({placeholders})");
        for mode in &filter.recall_modes {
            values.push(Value::Text(mode.as_str().to_string()));
        }
    }
    if filter.exclude_hidden {
        sql.push_str(" AND m.recall_mode != 'hidden'");
    }
    if let Some(kind) = filter
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        sql.push_str(" AND LOWER(m.kind) = LOWER(?)");
        values.push(Value::Text(kind.to_string()));
    }
    if let Some(concept) = filter
        .concept
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        sql.push_str(
            " AND EXISTS (
                SELECT 1 FROM memory_concepts mc
                WHERE mc.memory_id = m.id
                  AND mc.project_slug = m.project_slug
                  AND mc.concept = ?
              )",
        );
        values.push(Value::Text(concept.to_ascii_lowercase()));
    }
    if let Some(source) = filter.source {
        sql.push_str(" AND m.source = ?");
        values.push(Value::Text(source.as_str().to_string()));
    }
    if let Some(confidence) = filter.confidence {
        sql.push_str(" AND m.confidence = ?");
        values.push(Value::Text(confidence.as_str().to_string()));
    }

    sql.push_str(" ORDER BY m.priority DESC, m.updated_at DESC, LOWER(m.slug) ASC, m.id ASC");

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare list_memories", &err))?;
    let mut rows = stmt
        .query(rusqlite::params_from_iter(values))
        .map_err(|err| map_sqlite_err("query list_memories", &err))?;

    let query_lower = filter
        .query
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let agent_filter = filter
        .agent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut out = Vec::new();
    while let Some(row) = rows
        .next()
        .map_err(|err| map_sqlite_err("read project_memories row", &err))?
    {
        let memory = row_to_memory(row)?;
        if !memory.scope.matches(agent_filter, filter.mode) {
            continue;
        }
        if let Some(ref q) = query_lower
            && !memory_matches_substring(&memory, q)
        {
            continue;
        }
        out.push(memory);
        if let Some(limit) = filter.limit
            && out.len() >= limit
        {
            break;
        }
    }
    Ok(out)
}

pub(crate) fn list_memory_concepts(
    conn: &Connection,
    project_slug: &str,
) -> BridgeResult<Vec<String>> {
    let project_slug = normalize_project_slug(project_slug)?;
    let mut stmt = conn
        .prepare(
            "SELECT DISTINCT mc.concept
             FROM memory_concepts mc
             JOIN project_memories m ON m.id = mc.memory_id
             WHERE mc.project_slug = ?1
               AND m.project_slug = ?1
               AND m.recall_mode != 'hidden'
             ORDER BY mc.concept ASC",
        )
        .map_err(|err| map_sqlite_err("prepare list_memory_concepts", &err))?;
    let rows = stmt
        .query_map(params![project_slug], |row| row.get::<_, String>(0))
        .map_err(|err| map_sqlite_err("query list_memory_concepts", &err))?;

    let mut concepts = Vec::new();
    for row in rows {
        concepts.push(row.map_err(|err| map_sqlite_err("read memory_concepts row", &err))?);
    }
    Ok(concepts)
}

/// Builds a syntax-safe `FTS5` `OR` prefix query from arbitrary natural-language input.
///
/// Using `OR` with `bm25()` lets multi-sentence turn prompts match memories containing a subset
/// of domain terms while naturally ranking memories matching more terms higher.
fn build_memory_fts_query(raw: &str) -> Option<String> {
    let mut all_tokens: Vec<String> = Vec::new();
    let mut seen = BTreeSet::new();
    for piece in raw.split(|c: char| !c.is_alphanumeric()) {
        let lower = piece.to_ascii_lowercase();
        if !lower.is_empty() && seen.insert(lower.clone()) {
            all_tokens.push(lower);
        }
    }
    if all_tokens.is_empty() {
        return None;
    }

    let substantive: Vec<&String> = all_tokens
        .iter()
        .filter(|tok| tok.chars().count() >= 2 && !FTS_STOPWORDS.contains(&tok.as_str()))
        .collect();
    let chosen: Vec<&str> = if substantive.is_empty() {
        all_tokens
            .iter()
            .take(MAX_FTS_QUERY_TOKENS)
            .map(String::as_str)
            .collect()
    } else {
        substantive
            .into_iter()
            .take(MAX_FTS_QUERY_TOKENS)
            .map(String::as_str)
            .collect()
    };

    let parts: Vec<String> = chosen
        .into_iter()
        .map(|tok| format!("\"{tok}\"*"))
        .collect();
    Some(parts.join(" OR "))
}

pub(crate) fn search_memories_fts(
    conn: &Connection,
    project_slug: &str,
    query: &str,
    recall_modes: &[MemoryRecallMode],
    agent_id: Option<&str>,
    mode: Option<SkillMode>,
    limit: usize,
) -> BridgeResult<Vec<(ProjectMemory, f64)>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let project_slug = normalize_project_slug(project_slug)?;
    let Some(fts_expr) = build_memory_fts_query(query) else {
        return Ok(Vec::new());
    };

    let mut sql = String::from(
        "SELECT
            m.id,
            m.project_slug,
            m.slug,
            m.title,
            m.body,
            m.recall_mode,
            m.kind,
            m.concepts_json,
            m.triggers_json,
            m.scope_json,
            m.priority,
            m.source,
            m.repo_path,
            m.author_id,
            m.confidence,
            m.links_json,
            m.meta_json,
            m.content_hash,
            m.recall_count,
            m.last_recalled_at,
            EXISTS(
                SELECT 1 FROM memory_embeddings e
                WHERE e.memory_id = m.id
                  AND e.project_slug = m.project_slug
                  AND e.content_hash = m.content_hash
            ) AS embedded,
            m.created_at,
            m.updated_at,
            bm25(memories_fts, 0.0, 0.0, 3.0, 1.0, 2.5, 2.5) AS rank
         FROM memories_fts
         JOIN project_memories m
           ON m.id = memories_fts.memory_id
          AND m.project_slug = memories_fts.project_slug
         WHERE memories_fts.project_slug = ?
           AND memories_fts MATCH ?",
    );

    let mut values: Vec<Value> = vec![Value::Text(project_slug), Value::Text(fts_expr)];

    if recall_modes.is_empty() {
        sql.push_str(" AND m.recall_mode != 'hidden'");
    } else {
        let placeholders = vec!["?"; recall_modes.len()].join(", ");
        let _ = write!(sql, " AND m.recall_mode IN ({placeholders})");
        for recall in recall_modes {
            values.push(Value::Text(recall.as_str().to_string()));
        }
    }

    let candidate_limit = limit.saturating_mul(4).clamp(50, 400);
    sql.push_str(" ORDER BY rank ASC, m.priority DESC, m.updated_at DESC, m.id ASC LIMIT ?");
    values.push(Value::Integer(usize_to_i64(
        "search_memories_fts.limit",
        candidate_limit,
    )?));

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare search_memories_fts", &err))?;
    let mut rows = stmt
        .query(rusqlite::params_from_iter(values))
        .map_err(|err| map_sqlite_err("query search_memories_fts", &err))?;

    let mut hits: Vec<(ProjectMemory, f64)> = Vec::new();
    while let Some(row) = rows
        .next()
        .map_err(|err| map_sqlite_err("read search_memories_fts row", &err))?
    {
        let memory = row_to_memory(row)?;
        if !memory.scope.matches(agent_id, mode) {
            continue;
        }
        let rank: f64 = row
            .get(23)
            .map_err(|err| map_sqlite_err("read memories_fts bm25 rank", &err))?;
        let score = if rank.is_finite() {
            (-rank).max(0.0)
        } else {
            0.0
        };
        hits.push((memory, score));
    }

    hits.sort_by(|(ma, sa), (mb, sb)| {
        sb.partial_cmp(sa)
            .unwrap_or(Ordering::Equal)
            .then_with(|| mb.priority.cmp(&ma.priority))
            .then_with(|| mb.updated_at.cmp(&ma.updated_at))
            .then_with(|| ma.id.cmp(&mb.id))
    });
    hits.truncate(limit);
    Ok(hits)
}

pub(crate) fn upsert_memory_embedding(
    conn: &mut Connection,
    record: &MemoryEmbeddingRecord,
) -> BridgeResult<()> {
    let memory_id = require_non_empty("memory_id", &record.memory_id)?.to_string();
    let project_slug = normalize_project_slug(&record.project_slug)?;
    let provider = require_non_empty("provider", &record.provider)?.to_ascii_lowercase();
    let model = require_non_empty("model", &record.model)?.to_string();
    let content_hash = require_non_empty("content_hash", &record.content_hash)?.to_string();

    if record.dims == 0 || record.vector.len() != record.dims {
        return Err(BridgeError::InvalidInput(format!(
            "embedding dims ({}) must be > 0 and match vector length ({})",
            record.dims,
            record.vector.len()
        )));
    }
    if !record.vector.iter().all(|v| v.is_finite()) {
        return Err(BridgeError::InvalidInput(
            "embedding vector must contain only finite f32 values".to_string(),
        ));
    }

    let blob = encode_vector_f32(&record.vector);
    let dims_i64 = usize_to_i64("memory_embeddings.dims", record.dims)?;
    let updated_at = if record.updated_at.trim().is_empty() {
        now_rfc3339()
    } else {
        record.updated_at.trim().to_string()
    };

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin upsert_memory_embedding tx", &err))?;

    let owner: Option<String> = tx
        .query_row(
            "SELECT project_slug FROM project_memories WHERE id = ?1",
            params![memory_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| map_sqlite_err("check memory existence for embedding", &err))?;

    match owner {
        None => {
            return Err(BridgeError::NotFound(format!(
                "project memory '{memory_id}'"
            )));
        }
        Some(actual_project) if actual_project != project_slug => {
            return Err(BridgeError::InvalidInput(format!(
                "memory '{memory_id}' does not belong to project '{project_slug}'"
            )));
        }
        Some(_) => {}
    }

    tx.execute(
        "INSERT INTO memory_embeddings (
            memory_id, project_slug, provider, model, dims, content_hash, vector_blob, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(memory_id) DO UPDATE SET
            project_slug = excluded.project_slug,
            provider = excluded.provider,
            model = excluded.model,
            dims = excluded.dims,
            content_hash = excluded.content_hash,
            vector_blob = excluded.vector_blob,
            updated_at = excluded.updated_at",
        params![
            memory_id,
            project_slug,
            provider,
            model,
            dims_i64,
            content_hash,
            blob,
            updated_at,
        ],
    )
    .map_err(|err| map_sqlite_err("upsert memory_embeddings", &err))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit upsert_memory_embedding tx", &err))?;
    Ok(())
}

pub(crate) fn list_memory_embeddings(
    conn: &Connection,
    project_slug: &str,
) -> BridgeResult<Vec<MemoryEmbeddingRecord>> {
    let project_slug = normalize_project_slug(project_slug)?;
    let mut stmt = conn
        .prepare(
            "SELECT e.memory_id, e.project_slug, e.provider, e.model, e.dims,
                    e.content_hash, e.vector_blob, e.updated_at
             FROM memory_embeddings e
             JOIN project_memories m
               ON m.id = e.memory_id AND m.project_slug = e.project_slug
             WHERE e.project_slug = ?1
             ORDER BY e.memory_id ASC",
        )
        .map_err(|err| map_sqlite_err("prepare list_memory_embeddings", &err))?;

    let rows = stmt
        .query_map(params![project_slug], |row| {
            let memory_id: String = row.get(0)?;
            let project_slug: String = row.get(1)?;
            let provider: String = row.get(2)?;
            let model: String = row.get(3)?;
            let dims_i64: i64 = row.get(4)?;
            let content_hash: String = row.get(5)?;
            let blob: Vec<u8> = row.get(6)?;
            let updated_at: String = row.get(7)?;
            Ok((
                memory_id,
                project_slug,
                provider,
                model,
                dims_i64,
                content_hash,
                blob,
                updated_at,
            ))
        })
        .map_err(|err| map_sqlite_err("query list_memory_embeddings", &err))?;

    let mut out = Vec::new();
    for row in rows {
        let (memory_id, project_slug, provider, model, dims_i64, content_hash, blob, updated_at) =
            row.map_err(|err| map_sqlite_err("read memory_embeddings row", &err))?;
        let dims = usize::try_from(dims_i64).map_err(|_| {
            BridgeError::Storage(format!("invalid stored memory_embeddings.dims: {dims_i64}"))
        })?;
        let vector = decode_vector_f32(&blob)?;
        if vector.len() != dims {
            return Err(BridgeError::Storage(format!(
                "stored embedding dims mismatch for memory '{memory_id}': expected {dims}, got {}",
                vector.len()
            )));
        }
        out.push(MemoryEmbeddingRecord {
            memory_id,
            project_slug,
            provider,
            model,
            dims,
            content_hash,
            vector,
            updated_at,
        });
    }
    Ok(out)
}

pub(crate) fn list_stale_memories_for_embedding(
    conn: &Connection,
    project_slug: &str,
    provider: &str,
    model: &str,
    limit: usize,
) -> BridgeResult<Vec<ProjectMemory>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let project_slug = normalize_project_slug(project_slug)?;
    let provider = provider.trim().to_ascii_lowercase();
    let model = model.trim().to_string();
    let limit_i64 = usize_to_i64("list_stale_memories_for_embedding.limit", limit)?;

    let sql = format!(
        "{MEMORY_SELECT}
         LEFT JOIN memory_embeddings e
           ON e.memory_id = m.id AND e.project_slug = m.project_slug
         WHERE m.project_slug = ?1
           AND m.recall_mode != 'hidden'
           AND (
               e.memory_id IS NULL
               OR e.provider != ?2
               OR e.model != ?3
               OR e.content_hash != m.content_hash
           )
         ORDER BY m.priority DESC, m.updated_at DESC, m.id ASC
         LIMIT ?4"
    );
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| map_sqlite_err("prepare list_stale_memories_for_embedding", &err))?;
    let rows = stmt
        .query_map(params![project_slug, provider, model, limit_i64], |row| {
            Ok(row_to_memory(row))
        })
        .map_err(|err| map_sqlite_err("query list_stale_memories_for_embedding", &err))?;

    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("read stale memory row", &err))??);
    }
    Ok(out)
}

pub(crate) fn delete_memory_embedding(conn: &Connection, memory_id: &str) -> BridgeResult<()> {
    conn.execute(
        "DELETE FROM memory_embeddings WHERE memory_id = ?1",
        params![memory_id.trim()],
    )
    .map_err(|err| map_sqlite_err("delete memory_embeddings", &err))?;
    Ok(())
}

fn row_to_settings(row: &Row<'_>) -> BridgeResult<ProjectMemorySettings> {
    let project_slug: String = row
        .get(0)
        .map_err(|err| map_sqlite_err("read project_memory_settings.project_slug", &err))?;
    let pinned_i64: i64 = row
        .get(1)
        .map_err(|err| map_sqlite_err("read project_memory_settings.pinned_char_budget", &err))?;
    let ambient_i64: i64 = row
        .get(2)
        .map_err(|err| map_sqlite_err("read project_memory_settings.ambient_char_budget", &err))?;
    let top_k_i64: i64 = row
        .get(3)
        .map_err(|err| map_sqlite_err("read project_memory_settings.ambient_top_k", &err))?;
    let sim_i64: i64 = row
        .get(4)
        .map_err(|err| map_sqlite_err("read project_memory_settings.min_similarity_bps", &err))?;
    let require_pin_i64: i64 = row
        .get(5)
        .map_err(|err| map_sqlite_err("read project_memory_settings.require_pin_approval", &err))?;
    let policy_raw: String = row
        .get(6)
        .map_err(|err| map_sqlite_err("read project_memory_settings.auto_capture_policy", &err))?;
    let auto_capture_policy = parse_stored_enum::<MemoryAutoCapturePolicy>(
        "project_memory_settings.auto_capture_policy",
        &policy_raw,
    )?;
    let max_per_turn_i64: i64 = row.get(7).map_err(|err| {
        map_sqlite_err(
            "read project_memory_settings.auto_capture_max_per_turn",
            &err,
        )
    })?;
    let auto_capture_max_per_turn = u8::try_from(max_per_turn_i64).map_err(|_| {
        BridgeError::Storage(format!(
            "invalid stored auto_capture_max_per_turn: {max_per_turn_i64}"
        ))
    })?;
    let mirror_i64: i64 = row
        .get(8)
        .map_err(|err| map_sqlite_err("read project_memory_settings.mirror_to_disk", &err))?;
    let embedding_provider: Option<String> = row
        .get(9)
        .map_err(|err| map_sqlite_err("read project_memory_settings.embedding_provider", &err))?;
    let embedding_model: Option<String> = row
        .get(10)
        .map_err(|err| map_sqlite_err("read project_memory_settings.embedding_model", &err))?;
    let updated_at: String = row
        .get(11)
        .map_err(|err| map_sqlite_err("read project_memory_settings.updated_at", &err))?;

    Ok(ProjectMemorySettings {
        project_slug,
        pinned_char_budget: usize::try_from(pinned_i64).map_err(|_| {
            BridgeError::Storage(format!("invalid stored pinned_char_budget: {pinned_i64}"))
        })?,
        ambient_char_budget: usize::try_from(ambient_i64).map_err(|_| {
            BridgeError::Storage(format!("invalid stored ambient_char_budget: {ambient_i64}"))
        })?,
        ambient_top_k: usize::try_from(top_k_i64).map_err(|_| {
            BridgeError::Storage(format!("invalid stored ambient_top_k: {top_k_i64}"))
        })?,
        min_similarity_bps: u16::try_from(sim_i64).map_err(|_| {
            BridgeError::Storage(format!("invalid stored min_similarity_bps: {sim_i64}"))
        })?,
        require_pin_approval: i64_to_bool(require_pin_i64),
        auto_capture_policy,
        auto_capture_max_per_turn,
        mirror_to_disk: i64_to_bool(mirror_i64),
        embedding_provider,
        embedding_model,
        updated_at,
    })
}

pub(crate) fn get_memory_settings(
    conn: &Connection,
    project_slug: &str,
) -> BridgeResult<ProjectMemorySettings> {
    let project_slug = normalize_project_slug(project_slug)?;
    let stored = conn
        .query_row(
            "SELECT project_slug, pinned_char_budget, ambient_char_budget, ambient_top_k,
                    min_similarity_bps, require_pin_approval, auto_capture_policy,
                    auto_capture_max_per_turn, mirror_to_disk,
                    embedding_provider, embedding_model, updated_at
             FROM project_memory_settings
             WHERE project_slug = ?1",
            params![project_slug],
            |row| Ok(row_to_settings(row)),
        )
        .optional()
        .map_err(|err| map_sqlite_err("query project_memory_settings", &err))?
        .transpose()?;

    Ok(stored.unwrap_or_else(|| ProjectMemorySettings::default_for_project(project_slug)))
}

pub(crate) fn upsert_memory_settings(
    conn: &mut Connection,
    project_slug: &str,
    patch: &UpdateProjectMemorySettings,
) -> BridgeResult<ProjectMemorySettings> {
    let project_slug = normalize_project_slug(project_slug)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin upsert_memory_settings tx", &err))?;

    let current = get_memory_settings(&tx, &project_slug)?;
    let mut next = apply_memory_settings_patch(current, patch)?;
    next.updated_at = now_rfc3339();

    tx.execute(
        "INSERT INTO project_memory_settings (
            project_slug, pinned_char_budget, ambient_char_budget, ambient_top_k,
            min_similarity_bps, require_pin_approval, auto_capture_policy,
            auto_capture_max_per_turn, mirror_to_disk,
            embedding_provider, embedding_model, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT(project_slug) DO UPDATE SET
            pinned_char_budget = excluded.pinned_char_budget,
            ambient_char_budget = excluded.ambient_char_budget,
            ambient_top_k = excluded.ambient_top_k,
            min_similarity_bps = excluded.min_similarity_bps,
            require_pin_approval = excluded.require_pin_approval,
            auto_capture_policy = excluded.auto_capture_policy,
            auto_capture_max_per_turn = excluded.auto_capture_max_per_turn,
            mirror_to_disk = excluded.mirror_to_disk,
            embedding_provider = excluded.embedding_provider,
            embedding_model = excluded.embedding_model,
            updated_at = excluded.updated_at",
        params![
            next.project_slug,
            usize_to_i64("pinned_char_budget", next.pinned_char_budget)?,
            usize_to_i64("ambient_char_budget", next.ambient_char_budget)?,
            usize_to_i64("ambient_top_k", next.ambient_top_k)?,
            i64::from(next.min_similarity_bps),
            bool_to_i64(next.require_pin_approval),
            next.auto_capture_policy.as_str(),
            i64::from(next.auto_capture_max_per_turn),
            bool_to_i64(next.mirror_to_disk),
            next.embedding_provider,
            next.embedding_model,
            next.updated_at,
        ],
    )
    .map_err(|err| map_sqlite_err("upsert project_memory_settings", &err))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit upsert_memory_settings tx", &err))?;
    Ok(next)
}

struct RecallLogRowParams<'a> {
    project_slug: &'a str,
    memory_id: &'a str,
    memory_title: &'a str,
    memory_slug: &'a str,
    exists_in_db: bool,
    run_id: Option<&'a str>,
    agent_id: &'a str,
    recall_mode: MemoryRecallMode,
    score: Option<f64>,
    reason: &'a str,
    now: &'a str,
}

fn upsert_recall_log_row(conn: &Connection, p: &RecallLogRowParams<'_>) -> BridgeResult<i64> {
    let existing_log_id: Option<i64> = if let Some(rid) = p.run_id {
        conn.query_row(
            "SELECT id FROM memory_recall_log
             WHERE project_slug = ?1 AND run_id = ?2 AND memory_id = ?3
             ORDER BY id DESC
             LIMIT 1",
            params![p.project_slug, rid, p.memory_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|err| map_sqlite_err("lookup existing run recall log row", &err))?
    } else {
        None
    };

    if let Some(existing_id) = existing_log_id {
        conn.execute(
            "UPDATE memory_recall_log
             SET memory_title = ?2,
                 memory_slug = ?3,
                 agent_id = ?4,
                 recall_mode = ?5,
                 score = ?6,
                 reason = ?7,
                 created_at = ?8
             WHERE id = ?1",
            params![
                existing_id,
                p.memory_title,
                p.memory_slug,
                p.agent_id,
                p.recall_mode.as_str(),
                p.score,
                p.reason,
                p.now,
            ],
        )
        .map_err(|err| map_sqlite_err("update existing memory_recall_log", &err))?;

        if p.exists_in_db {
            conn.execute(
                "UPDATE project_memories
                 SET last_recalled_at = ?3
                 WHERE id = ?1 AND project_slug = ?2",
                params![p.memory_id, p.project_slug, p.now],
            )
            .map_err(|err| map_sqlite_err("refresh project_memories.last_recalled_at", &err))?;
        }
        return Ok(existing_id);
    }

    conn.execute(
        "INSERT INTO memory_recall_log (
            project_slug, memory_id, memory_title, memory_slug,
            run_id, agent_id, recall_mode, score, reason, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            p.project_slug,
            p.memory_id,
            p.memory_title,
            p.memory_slug,
            p.run_id,
            p.agent_id,
            p.recall_mode.as_str(),
            p.score,
            p.reason,
            p.now,
        ],
    )
    .map_err(|err| map_sqlite_err("insert memory_recall_log", &err))?;
    let inserted_id = conn.last_insert_rowid();

    if p.exists_in_db {
        conn.execute(
            "UPDATE project_memories
             SET recall_count = recall_count + 1,
                 last_recalled_at = ?3
             WHERE id = ?1 AND project_slug = ?2",
            params![p.memory_id, p.project_slug, p.now],
        )
        .map_err(|err| map_sqlite_err("increment project_memories.recall_count", &err))?;
    }
    Ok(inserted_id)
}

fn insert_single_recall(
    conn: &Connection,
    entry: &RecordMemoryRecall,
    now: &str,
) -> BridgeResult<MemoryRecallLogEntry> {
    let project_slug = normalize_project_slug(&entry.project_slug)?;
    let memory_id = require_non_empty("memory_id", &entry.memory_id)?.to_string();
    let agent_id = require_non_empty("agent_id", &entry.agent_id)?.to_string();
    if let Some(score) = entry.score
        && !score.is_finite()
    {
        return Err(BridgeError::InvalidInput(
            "memory recall score must be finite".to_string(),
        ));
    }

    let stored_meta: Option<(String, String)> = conn
        .query_row(
            "SELECT title, slug FROM project_memories
             WHERE id = ?1 AND project_slug = ?2",
            params![memory_id, project_slug],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|err| map_sqlite_err("lookup memory metadata for recall log", &err))?;

    let (memory_title, memory_slug, exists_in_db) = match stored_meta {
        Some((title, slug)) => (title, slug, true),
        None => (
            entry.memory_title.trim().to_string(),
            entry.memory_slug.trim().to_string(),
            false,
        ),
    };

    let run_id = entry
        .run_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let reason = entry.reason.trim().to_string();

    let log_id = upsert_recall_log_row(
        conn,
        &RecallLogRowParams {
            project_slug: &project_slug,
            memory_id: &memory_id,
            memory_title: &memory_title,
            memory_slug: &memory_slug,
            exists_in_db,
            run_id: run_id.as_deref(),
            agent_id: &agent_id,
            recall_mode: entry.recall_mode,
            score: entry.score,
            reason: &reason,
            now,
        },
    )?;

    Ok(MemoryRecallLogEntry {
        id: log_id,
        project_slug,
        memory_id,
        memory_title,
        memory_slug,
        run_id,
        agent_id,
        recall_mode: entry.recall_mode,
        score: entry.score,
        reason,
        created_at: now.to_string(),
    })
}

pub(crate) fn record_memory_recalls(
    conn: &mut Connection,
    entries: &[RecordMemoryRecall],
) -> BridgeResult<Vec<MemoryRecallLogEntry>> {
    if entries.is_empty() {
        return Ok(Vec::new());
    }

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin record_memory_recalls tx", &err))?;

    let now = now_rfc3339();
    let mut recorded: Vec<MemoryRecallLogEntry> = Vec::with_capacity(entries.len());
    let mut touched_projects = BTreeSet::new();

    for entry in entries {
        let item = insert_single_recall(&tx, entry, &now)?;
        touched_projects.insert(item.project_slug.clone());
        if let Some(pos) = recorded.iter().position(|prev| prev.id == item.id) {
            recorded[pos] = item;
        } else {
            recorded.push(item);
        }
    }

    let retain_limit = usize_to_i64("memory_recall_log.limit", MAX_MEMORY_RECALL_LOG_PER_PROJECT)?;
    for slug in touched_projects {
        tx.execute(
            "DELETE FROM memory_recall_log
             WHERE project_slug = ?1
               AND id NOT IN (
                   SELECT id FROM memory_recall_log
                   WHERE project_slug = ?1
                   ORDER BY id DESC
                   LIMIT ?2
               )",
            params![slug, retain_limit],
        )
        .map_err(|err| map_sqlite_err("prune memory_recall_log", &err))?;
    }

    tx.commit()
        .map_err(|err| map_sqlite_err("commit record_memory_recalls tx", &err))?;
    Ok(recorded)
}

pub(crate) fn list_run_memory_recalls(
    conn: &Connection,
    run_id: &str,
) -> BridgeResult<Vec<MemoryRecallLogEntry>> {
    let run_id = run_id.trim();
    if run_id.is_empty() {
        return Ok(Vec::new());
    }
    let mut stmt = conn
        .prepare(
            "SELECT l.id, l.project_slug, l.memory_id,
                    COALESCE(m.title, l.memory_title) AS memory_title,
                    COALESCE(m.slug, l.memory_slug) AS memory_slug,
                    l.run_id, l.agent_id, l.recall_mode, l.score, l.reason, l.created_at
             FROM memory_recall_log l
             LEFT JOIN project_memories m
               ON m.id = l.memory_id AND m.project_slug = l.project_slug
             WHERE l.run_id = ?1
             ORDER BY l.id ASC",
        )
        .map_err(|err| map_sqlite_err("prepare list_run_memory_recalls", &err))?;

    let rows = stmt
        .query_map(params![run_id], |row| {
            let id: i64 = row.get(0)?;
            let project_slug: String = row.get(1)?;
            let memory_id: String = row.get(2)?;
            let memory_title: String = row.get(3)?;
            let memory_slug: String = row.get(4)?;
            let run_id: Option<String> = row.get(5)?;
            let agent_id: String = row.get(6)?;
            let recall_raw: String = row.get(7)?;
            let score: Option<f64> = row.get(8)?;
            let reason: String = row.get(9)?;
            let created_at: String = row.get(10)?;
            Ok((
                id,
                project_slug,
                memory_id,
                memory_title,
                memory_slug,
                run_id,
                agent_id,
                recall_raw,
                score,
                reason,
                created_at,
            ))
        })
        .map_err(|err| map_sqlite_err("query list_run_memory_recalls", &err))?;

    let mut out = Vec::new();
    for row in rows {
        let (
            id,
            project_slug,
            memory_id,
            memory_title,
            memory_slug,
            run_id,
            agent_id,
            recall_raw,
            score,
            reason,
            created_at,
        ) = row.map_err(|err| map_sqlite_err("read memory_recall_log row", &err))?;
        let recall_mode =
            parse_stored_enum::<MemoryRecallMode>("memory_recall_log.recall_mode", &recall_raw)?;
        out.push(MemoryRecallLogEntry {
            id,
            project_slug,
            memory_id,
            memory_title,
            memory_slug,
            run_id,
            agent_id,
            recall_mode,
            score,
            reason,
            created_at,
        });
    }
    Ok(out)
}

fn row_to_repo_override(row: &Row<'_>) -> BridgeResult<RepoMemoryOverride> {
    let project_slug: String = row
        .get(0)
        .map_err(|err| map_sqlite_err("read repo_memory_overrides.project_slug", &err))?;
    let repo_path: String = row
        .get(1)
        .map_err(|err| map_sqlite_err("read repo_memory_overrides.repo_path", &err))?;
    let recall_raw: Option<String> = row
        .get(2)
        .map_err(|err| map_sqlite_err("read repo_memory_overrides.recall_mode", &err))?;
    let recall_mode = recall_raw
        .as_deref()
        .map(|s| parse_stored_enum::<MemoryRecallMode>("repo_memory_overrides.recall_mode", s))
        .transpose()?;
    let priority_i64: Option<i64> = row
        .get(3)
        .map_err(|err| map_sqlite_err("read repo_memory_overrides.priority", &err))?;
    let priority = priority_i64
        .map(|v| {
            u8::try_from(v).map_err(|_| {
                BridgeError::Storage(format!(
                    "invalid stored repo_memory_overrides.priority: {v}"
                ))
            })
        })
        .transpose()?;
    let updated_by: String = row
        .get(4)
        .map_err(|err| map_sqlite_err("read repo_memory_overrides.updated_by", &err))?;
    let updated_at: String = row
        .get(5)
        .map_err(|err| map_sqlite_err("read repo_memory_overrides.updated_at", &err))?;

    Ok(RepoMemoryOverride {
        project_slug,
        repo_path,
        recall_mode,
        priority,
        updated_by,
        updated_at,
    })
}

pub(crate) fn upsert_repo_memory_override(
    conn: &mut Connection,
    input: &UpsertRepoMemoryOverride,
) -> BridgeResult<RepoMemoryOverride> {
    let project_slug = normalize_project_slug(&input.project_slug)?;
    let repo_path = require_non_empty("repo_path", &input.repo_path)?.to_string();
    if repo_path.chars().any(char::is_control) {
        return Err(BridgeError::InvalidInput(
            "repo_path must not contain control characters".to_string(),
        ));
    }
    let updated_by = require_non_empty("updated_by", &input.updated_by)?.to_string();
    if input.recall_mode.is_none() && input.priority.is_none() {
        return Err(BridgeError::InvalidInput(
            "repo memory override must specify recall_mode and/or priority".to_string(),
        ));
    }
    if let Some(p) = input.priority
        && p > MAX_MEMORY_PRIORITY
    {
        return Err(BridgeError::InvalidInput(format!(
            "repo memory override priority must be between 0 and {MAX_MEMORY_PRIORITY}"
        )));
    }

    let now = now_rfc3339();
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin upsert_repo_memory_override tx", &err))?;

    tx.execute(
        "INSERT INTO repo_memory_overrides (
            project_slug, repo_path, recall_mode, priority, updated_by, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(project_slug, repo_path) DO UPDATE SET
            recall_mode = excluded.recall_mode,
            priority = excluded.priority,
            updated_by = excluded.updated_by,
            updated_at = excluded.updated_at",
        params![
            project_slug,
            repo_path,
            input.recall_mode.map(MemoryRecallMode::as_str),
            input.priority.map(i64::from),
            updated_by,
            now,
        ],
    )
    .map_err(|err| map_sqlite_err("upsert repo_memory_overrides", &err))?;

    tx.commit()
        .map_err(|err| map_sqlite_err("commit upsert_repo_memory_override tx", &err))?;

    Ok(RepoMemoryOverride {
        project_slug,
        repo_path,
        recall_mode: input.recall_mode,
        priority: input.priority,
        updated_by,
        updated_at: now,
    })
}

pub(crate) fn list_repo_memory_overrides(
    conn: &Connection,
    project_slug: &str,
) -> BridgeResult<Vec<RepoMemoryOverride>> {
    let project_slug = normalize_project_slug(project_slug)?;
    let mut stmt = conn
        .prepare(
            "SELECT project_slug, repo_path, recall_mode, priority, updated_by, updated_at
             FROM repo_memory_overrides
             WHERE project_slug = ?1
             ORDER BY repo_path ASC",
        )
        .map_err(|err| map_sqlite_err("prepare list_repo_memory_overrides", &err))?;
    let rows = stmt
        .query_map(params![project_slug], |row| Ok(row_to_repo_override(row)))
        .map_err(|err| map_sqlite_err("query list_repo_memory_overrides", &err))?;

    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|err| map_sqlite_err("read repo_memory_overrides row", &err))??);
    }
    Ok(out)
}

/// Derives the deterministic repository memory ID (`repo:<project_slug>:<mem_slug>`) matching
/// `repo_loader.rs` for event emission when a repo memory override changes.
pub(crate) fn repo_override_memory_id(project_slug: &str, repo_path: &str) -> String {
    let slug = project_slug.trim().to_ascii_lowercase();
    let normalized = repo_path.trim().replace('\\', "/");
    let leaf = normalized
        .rsplit('/')
        .find(|part| !part.is_empty())
        .unwrap_or("");
    let stem = leaf
        .rsplit_once('.')
        .filter(|(_, ext)| ext.eq_ignore_ascii_case("md"))
        .map_or(leaf, |(prefix, _)| prefix)
        .trim();
    let mem_slug = slugify_memory_title(stem);
    format!("repo:{slug}:{mem_slug}")
}

pub(crate) fn delete_repo_memory_override(
    conn: &Connection,
    project_slug: &str,
    repo_path: &str,
) -> BridgeResult<bool> {
    let project_slug = normalize_project_slug(project_slug)?;
    let repo_path = require_non_empty("repo_path", repo_path)?;
    let deleted = conn
        .execute(
            "DELETE FROM repo_memory_overrides
             WHERE project_slug = ?1 AND repo_path = ?2",
            params![project_slug, repo_path],
        )
        .map_err(|err| map_sqlite_err("delete repo_memory_overrides", &err))?;
    Ok(deleted > 0)
}
