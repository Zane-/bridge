//! Optional atomic disk mirror (`<data_dir>/memory/<project_slug>/<slug>.md`) and
//! portable Open-Knowledge Markdown export/import helpers.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use bridge_core::{
    BridgeError, BridgeResult, BridgeStore, MemoryConfidence, MemoryExportFile, MemoryFilter,
    MemoryRecallMode, MemorySource, ProjectMemory, UpdateProjectMemory,
    estimate_memory_pinned_chars, is_valid_project_slug, parse_memory_markdown,
    render_memory_markdown, validate_memory_slug,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::memory::budget::{
    PINNED_BUDGET_APPROVAL_ID_META_KEY, PINNED_BUDGET_BLOCKED_META_KEY,
    auto_cancel_pinned_budget_approvals, clear_pinned_staging_meta, evaluate_project_pinned_budget,
    mark_pinned_budget_staged_meta, stage_memory_for_budget_decision,
};
use crate::state::AppState;

/// Summary returned by [`sync_project_mirror`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorSyncSummary {
    /// Number of Hub-managed memory files written to disk.
    pub written: usize,
    /// Number of stale `.md` files removed from disk.
    pub removed: usize,
}

/// Summary returned by [`import_project_memories`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryImportOutcome {
    /// Newly created memories.
    pub created: Vec<ProjectMemory>,
    /// Existing memories updated when `overwrite_existing == true`.
    pub updated: Vec<ProjectMemory>,
    /// Slugs skipped because they already existed and `overwrite_existing == false`.
    pub skipped: Vec<String>,
    /// Deduplicated `memory_pinned_budget` Decision Card IDs created/reused when imported pinned
    /// entries exceeded the project's pinned token budget.
    #[serde(default)]
    pub staged_approval_ids: Vec<String>,
    /// Per-file validation or parse errors.
    pub errors: Vec<String>,
}

fn validate_mirror_project_slug(project_slug: &str) -> BridgeResult<String> {
    let clean = project_slug.trim().to_ascii_lowercase();
    if !is_valid_project_slug(&clean) {
        return Err(BridgeError::InvalidInput(format!(
            "invalid project_slug '{project_slug}' for memory mirror path"
        )));
    }
    Ok(clean)
}

/// Returns the project mirror directory `<data_dir>/memory/<project_slug>`.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `project_slug` is not a valid path-safe project slug.
pub fn project_mirror_dir(data_dir: &Path, project_slug: &str) -> BridgeResult<PathBuf> {
    let clean_project = validate_mirror_project_slug(project_slug)?;
    Ok(data_dir.join("memory").join(clean_project))
}

/// Computes the validated mirror path `<data_dir>/memory/<project_slug>/<slug>.md`.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `project_slug` or `slug` is invalid or contains path
/// separators.
pub fn mirror_file_path(data_dir: &Path, project_slug: &str, slug: &str) -> BridgeResult<PathBuf> {
    let dir = project_mirror_dir(data_dir, project_slug)?;
    let clean_slug = validate_memory_slug(slug)?;
    Ok(dir.join(format!("{clean_slug}.md")))
}

/// Atomically writes a secret-scrubbed [`ProjectMemory`] to
/// `<data_dir>/memory/<project_slug>/<slug>.md` via temp file + rename.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] on invalid slug/project, or [`BridgeError::Storage`]
/// if filesystem writes fail.
pub fn write_mirrored_memory(data_dir: &Path, memory: &ProjectMemory) -> BridgeResult<PathBuf> {
    let target = mirror_file_path(data_dir, &memory.project_slug, &memory.slug)?;
    let Some(parent) = target.parent() else {
        return Err(BridgeError::Storage(
            "computed memory mirror path has no parent directory".to_string(),
        ));
    };
    fs::create_dir_all(parent).map_err(|err| {
        BridgeError::Storage(format!(
            "failed to create memory mirror dir '{}': {err}",
            parent.display()
        ))
    })?;

    let rendered = render_memory_markdown(memory);
    let tmp_name = format!(".{}.{}.tmp", memory.slug, Uuid::new_v4());
    let tmp_path = parent.join(tmp_name);

    let write_result = (|| -> std::io::Result<()> {
        let mut file = File::create(&tmp_path)?;
        file.write_all(rendered.as_bytes())?;
        file.sync_all()?;
        fs::rename(&tmp_path, &target)?;
        Ok(())
    })();

    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(BridgeError::Storage(format!(
            "failed to atomically mirror memory '{}' to '{}': {err}",
            memory.slug,
            target.display()
        )));
    }
    Ok(target)
}

/// Removes `<data_dir>/memory/<project_slug>/<slug>.md` if present.
///
/// Returns `Ok(true)` if a file existed and was deleted, `Ok(false)` if already absent.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] on invalid identifiers, or [`BridgeError::Storage`] on
/// unexpected filesystem errors.
pub fn remove_mirrored_memory(
    data_dir: &Path,
    project_slug: &str,
    slug: &str,
) -> BridgeResult<bool> {
    let target = mirror_file_path(data_dir, project_slug, slug)?;
    match fs::remove_file(&target) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(BridgeError::Storage(format!(
            "failed to remove mirrored memory '{}': {err}",
            target.display()
        ))),
    }
}

/// Synchronizes `<data_dir>/memory/<project_slug>/` with the live set of Hub-managed memories:
/// writes all non-repo memories atomically and deletes stale `.md` files (e.g. deleted or renamed
/// slugs).
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] or [`BridgeError::Storage`] if directory operations fail.
pub fn sync_project_mirror(
    data_dir: &Path,
    project_slug: &str,
    memories: &[ProjectMemory],
) -> BridgeResult<MirrorSyncSummary> {
    let dir = project_mirror_dir(data_dir, project_slug)?;
    let clean_project = validate_mirror_project_slug(project_slug)?;

    let mut live_filenames = BTreeSet::new();
    let mut written = 0_usize;

    for memory in memories {
        if memory.source == MemorySource::Repo {
            continue;
        }
        if !memory.project_slug.eq_ignore_ascii_case(&clean_project) {
            continue;
        }
        write_mirrored_memory(data_dir, memory)?;
        live_filenames.insert(format!("{}.md", memory.slug));
        written += 1;
    }

    let mut removed = 0_usize;
    if dir.exists() {
        let entries = fs::read_dir(&dir).map_err(|err| {
            BridgeError::Storage(format!(
                "failed to read memory mirror dir '{}': {err}",
                dir.display()
            ))
        })?;
        for entry_res in entries {
            let entry = entry_res.map_err(|err| {
                BridgeError::Storage(format!("failed to read mirror entry: {err}"))
            })?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
                && !live_filenames.contains(name)
            {
                match fs::remove_file(&path) {
                    Ok(()) => removed += 1,
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => {
                        return Err(BridgeError::Storage(format!(
                            "failed to prune stale mirror file '{}': {err}",
                            path.display()
                        )));
                    }
                }
            }
        }
    }

    Ok(MirrorSyncSummary { written, removed })
}

/// Renders a slice of [`ProjectMemory`] records into deterministic portable [`MemoryExportFile`]s.
#[must_use]
pub fn export_memories_to_files(memories: &[ProjectMemory]) -> Vec<MemoryExportFile> {
    let mut sorted: Vec<&ProjectMemory> = memories.iter().collect();
    sorted.sort_by(|a, b| a.slug.cmp(&b.slug).then_with(|| a.id.cmp(&b.id)));
    sorted
        .into_iter()
        .map(|memory| MemoryExportFile {
            path: format!("{}.md", memory.slug),
            content: render_memory_markdown(memory),
        })
        .collect()
}

/// Exports Hub-stored memories for `project_slug` as portable Open-Knowledge Markdown files.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `project_slug` is blank or any storage error.
pub async fn export_project_memories(
    store: &dyn BridgeStore,
    project_slug: &str,
    include_hidden: bool,
) -> BridgeResult<Vec<MemoryExportFile>> {
    let clean_project = project_slug.trim().to_ascii_lowercase();
    if clean_project.is_empty() {
        return Err(BridgeError::InvalidInput(
            "project_slug must not be empty".to_string(),
        ));
    }
    let memories = store
        .list_memories(MemoryFilter {
            project_slug: Some(clean_project),
            exclude_hidden: !include_hidden,
            ..MemoryFilter::default()
        })
        .await?;
    Ok(export_memories_to_files(&memories))
}

/// Imports portable Open-Knowledge Markdown files into `project_slug` with unconditional secret
/// redaction and strict project-slug binding.
///
/// Per-file parse/validation issues are captured in [`MemoryImportOutcome::errors`] so one bad
/// file does not abort the remaining files in a batch.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `project_slug` or `author_id` is blank, or any
/// fatal storage lookup error.
pub async fn import_project_memories(
    store: &dyn BridgeStore,
    project_slug: &str,
    files: &[MemoryExportFile],
    author_id: &str,
    overwrite_existing: bool,
) -> BridgeResult<MemoryImportOutcome> {
    let clean_project = project_slug.trim().to_ascii_lowercase();
    if clean_project.is_empty() {
        return Err(BridgeError::InvalidInput(
            "project_slug must not be empty".to_string(),
        ));
    }
    let clean_author = author_id.trim();
    if clean_author.is_empty() {
        return Err(BridgeError::InvalidInput(
            "author_id must not be empty".to_string(),
        ));
    }

    let mut outcome = MemoryImportOutcome::default();
    for (idx, file) in files.iter().enumerate() {
        let label = if file.path.trim().is_empty() {
            format!("file[{idx}]")
        } else {
            file.path.trim().to_string()
        };
        let fallback = (!file.path.trim().is_empty()).then_some(file.path.as_str());
        let doc = match parse_memory_markdown(&file.content, fallback) {
            Ok(parsed) => parsed,
            Err(err) => {
                outcome.errors.push(format!("{label}: {err}"));
                continue;
            }
        };

        if let Some(existing) = store.get_memory_by_slug(&clean_project, &doc.slug).await? {
            if !overwrite_existing {
                outcome.skipped.push(doc.slug);
                continue;
            }
            let patch = UpdateProjectMemory {
                title: Some(doc.title),
                body: Some(doc.body),
                recall: Some(doc.recall),
                kind: Some(doc.kind),
                concepts: Some(doc.concepts),
                triggers: Some(doc.triggers),
                scope: Some(doc.scope),
                priority: Some(doc.priority),
                source: Some(MemorySource::Import),
                confidence: Some(doc.confidence),
                links: Some(doc.links),
                meta: Some(doc.meta),
                ..UpdateProjectMemory::default()
            };
            match store.update_memory(&existing.id, patch).await {
                Ok(updated) => outcome.updated.push(updated),
                Err(err) => outcome.errors.push(format!("{label}: {err}")),
            }
        } else {
            let mut input =
                doc.into_create_input(&clean_project, MemorySource::Import, clean_author, None);
            // Enforce strict project binding and import provenance.
            input.project_slug.clone_from(&clean_project);
            input.source = MemorySource::Import;
            match store.create_memory(input).await {
                Ok(created) => outcome.created.push(created),
                Err(err) => outcome.errors.push(format!("{label}: {err}")),
            }
        }
    }

    Ok(outcome)
}

async fn overwrite_imported_memory(
    state: &AppState,
    clean_project: &str,
    clean_author: &str,
    existing: &ProjectMemory,
    doc: bridge_core::ParsedMemoryDocument,
    overflow_check: Option<bridge_core::PinnedBudgetCheck>,
) -> BridgeResult<(ProjectMemory, Option<String>)> {
    let existing_approval_id = existing
        .meta
        .get(PINNED_BUDGET_APPROVAL_ID_META_KEY)
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let was_budget_blocked =
        existing.meta.get(PINNED_BUDGET_BLOCKED_META_KEY) == Some(&Value::Bool(true));

    let mut next_meta = doc.meta;
    let (next_recall, next_confidence) = if overflow_check.is_some() {
        mark_pinned_budget_staged_meta(&mut next_meta);
        if let Some(ref apr_id) = existing_approval_id {
            next_meta.insert(
                PINNED_BUDGET_APPROVAL_ID_META_KEY.to_string(),
                Value::String(apr_id.clone()),
            );
        }
        (MemoryRecallMode::Hidden, MemoryConfidence::NeedsReview)
    } else {
        if doc.confidence != MemoryConfidence::NeedsReview {
            clear_pinned_staging_meta(&mut next_meta);
        }
        (doc.recall, doc.confidence)
    };

    let patch = UpdateProjectMemory {
        title: Some(doc.title),
        body: Some(doc.body),
        recall: Some(next_recall),
        kind: Some(doc.kind),
        concepts: Some(doc.concepts),
        triggers: Some(doc.triggers),
        scope: Some(doc.scope),
        priority: Some(doc.priority),
        source: Some(MemorySource::Import),
        confidence: Some(next_confidence),
        links: Some(doc.links),
        meta: Some(next_meta),
        ..UpdateProjectMemory::default()
    };
    let updated = state.store.update_memory(&existing.id, patch).await?;
    if let Some(check) = overflow_check {
        let decision =
            stage_memory_for_budget_decision(state, clean_project, clean_author, updated, check)
                .await?;
        return Ok((decision.memory, Some(decision.approval_id)));
    }
    state
        .memory_engine
        .on_memory_mutated(clean_project, &updated.id, false)
        .await;
    if (existing_approval_id.is_some() || was_budget_blocked)
        && updated.confidence != MemoryConfidence::NeedsReview
    {
        auto_cancel_pinned_budget_approvals(
            state,
            clean_project,
            &updated.id,
            existing_approval_id.as_deref(),
            "Resolved via POST /api/projects/{slug}/memories/import",
        )
        .await;
    }
    Ok((updated, None))
}

async fn create_imported_memory(
    state: &AppState,
    clean_project: &str,
    clean_author: &str,
    doc: bridge_core::ParsedMemoryDocument,
    overflow_check: Option<bridge_core::PinnedBudgetCheck>,
) -> BridgeResult<(ProjectMemory, Option<String>)> {
    let mut input = doc.into_create_input(clean_project, MemorySource::Import, clean_author, None);
    // Enforce strict project binding and import provenance.
    input.project_slug = clean_project.to_string();
    input.source = MemorySource::Import;
    if overflow_check.is_some() {
        input.recall = MemoryRecallMode::Hidden;
        input.confidence = MemoryConfidence::NeedsReview;
        mark_pinned_budget_staged_meta(&mut input.meta);
    } else if input.confidence != MemoryConfidence::NeedsReview {
        clear_pinned_staging_meta(&mut input.meta);
    }
    let created = state.store.create_memory(input).await?;
    if let Some(check) = overflow_check {
        let decision =
            stage_memory_for_budget_decision(state, clean_project, clean_author, created, check)
                .await?;
        return Ok((decision.memory, Some(decision.approval_id)));
    }
    state
        .memory_engine
        .on_memory_mutated(clean_project, &created.id, false)
        .await;
    Ok((created, None))
}

/// Imports portable Open-Knowledge Markdown files into `project_slug` while strictly enforcing
/// the project's pinned token budget per file against effective memories (Hub SQLite + trusted
/// `.bridge/memory/`).
///
/// Any imported `Pinned` memory that would exceed `settings.pinned_char_budget` (excluding
/// shrinking overwrites of an already-active `Pinned` memory) is staged via
/// [`stage_memory_for_budget_decision`] (`Hidden` + `NeedsReview` + deduplicated Decision Card)
/// instead of activating directly as `Pinned` + `Confirmed`.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `project_slug` or `author_id` is blank, or any
/// fatal storage lookup error.
pub async fn import_project_memories_with_budget(
    state: &AppState,
    project_slug: &str,
    files: &[MemoryExportFile],
    author_id: &str,
    overwrite_existing: bool,
) -> BridgeResult<MemoryImportOutcome> {
    let clean_project = project_slug.trim().to_ascii_lowercase();
    if clean_project.is_empty() {
        return Err(BridgeError::InvalidInput(
            "project_slug must not be empty".to_string(),
        ));
    }
    let clean_author = author_id.trim();
    if clean_author.is_empty() {
        return Err(BridgeError::InvalidInput(
            "author_id must not be empty".to_string(),
        ));
    }

    let mut outcome = MemoryImportOutcome::default();
    for (idx, file) in files.iter().enumerate() {
        let label = if file.path.trim().is_empty() {
            format!("file[{idx}]")
        } else {
            file.path.trim().to_string()
        };
        let fallback = (!file.path.trim().is_empty()).then_some(file.path.as_str());
        let doc = match parse_memory_markdown(&file.content, fallback) {
            Ok(parsed) => parsed,
            Err(err) => {
                outcome.errors.push(format!("{label}: {err}"));
                continue;
            }
        };

        let existing = state
            .store
            .get_memory_by_slug(&clean_project, &doc.slug)
            .await?;
        if existing.is_some() && !overwrite_existing {
            outcome.skipped.push(doc.slug);
            continue;
        }

        let is_shrinking_active_pinned = existing.as_ref().is_some_and(|e| {
            e.recall == MemoryRecallMode::Pinned
                && e.confidence != MemoryConfidence::NeedsReview
                && estimate_memory_pinned_chars(&doc.title, &doc.body)
                    <= estimate_memory_pinned_chars(&e.title, &e.body)
        });
        let overflow_check =
            if doc.recall == MemoryRecallMode::Pinned && !is_shrinking_active_pinned {
                let (_, check) = evaluate_project_pinned_budget(
                    state,
                    &clean_project,
                    existing.as_ref().map(|e| e.id.as_str()),
                    &doc.title,
                    &doc.body,
                )
                .await?;
                check.exceeds_budget.then_some(check)
            } else {
                None
            };

        if let Some(existing) = existing {
            match overwrite_imported_memory(
                state,
                &clean_project,
                clean_author,
                &existing,
                doc,
                overflow_check,
            )
            .await
            {
                Ok((mem, staged_apr)) => {
                    if let Some(apr_id) = staged_apr {
                        outcome.staged_approval_ids.push(apr_id);
                    }
                    outcome.updated.push(mem);
                }
                Err(err) => outcome.errors.push(format!("{label}: {err}")),
            }
        } else {
            match create_imported_memory(state, &clean_project, clean_author, doc, overflow_check)
                .await
            {
                Ok((mem, staged_apr)) => {
                    if let Some(apr_id) = staged_apr {
                        outcome.staged_approval_ids.push(apr_id);
                    }
                    outcome.created.push(mem);
                }
                Err(err) => outcome.errors.push(format!("{label}: {err}")),
            }
        }
    }

    Ok(outcome)
}
