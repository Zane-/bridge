//! Deterministic workspace maintenance workflows executed by
//! [`bridge_core::AutopilotAction::CleanupWorktrees`] and
//! [`bridge_core::AutopilotAction::CleanupCaches`].
//!
//! All operations are zero-LLM-cost, 100% safe Rust, skip active `dispatch_runs` and locked
//! worktrees, respect idle windows, never touch uncommitted/dirty source files, and stay quiet on
//! scheduled no-op ticks while recording exact audit summaries in `autopilot_runs`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use bridge_core::{
    AUTOPILOT_EXTERNAL_REF_PREFIX, AgentRole, AutopilotRule, AutopilotRunOutcome, DispatchRunState,
    ItemFilter, ItemStatus, MessageSource, PostMessage, SYSTEM_AUTHOR_ID, ToolchainPreset,
    detect_toolchains_in_dir, normalize_toolchains, parse_cache_cleanup_toolchain_filter,
};
use bridge_dispatch::{default_worktree_root, resolve_worktree_location};

use crate::autopilot_maintenance_caches::{CacheCleanupReport, cleanup_language_caches_on_disk};
use crate::autopilot_maintenance_worktrees::format_bytes;
use crate::routes::dispatch_config::resolve_local_checkout_dir;
use crate::state::AppState;

pub use crate::autopilot_maintenance_worktrees::{
    WorktreeCleanupReport, cleanup_worktrees_on_disk,
};

const SCHEDULED_WORKTREE_IDLE_AGE: Duration = Duration::from_hours(2);
const MANUAL_WORKTREE_IDLE_AGE: Duration = Duration::from_mins(15);
const SCHEDULED_CACHE_IDLE_AGE: Duration = Duration::from_hours(2);
const MANUAL_CACHE_IDLE_AGE: Duration = Duration::from_mins(15);

/// Resolves a project's local repo checkout path and effective [`ToolchainPreset`]s without
/// inventing fallback languages for repositories that have no language markers on disk.
pub(crate) async fn resolve_project_repo_and_toolchains(
    state: &AppState,
    project_slug: &str,
    explicit_cwd: Option<&Path>,
) -> (Option<PathBuf>, Vec<ToolchainPreset>) {
    let stored_settings = state
        .store
        .list_project_dispatch_settings()
        .await
        .ok()
        .and_then(|rows| {
            rows.into_iter()
                .find(|r| r.project_slug.eq_ignore_ascii_case(project_slug))
        });

    let repo_root = if let Some(cwd) = explicit_cwd {
        Some(cwd.to_path_buf())
    } else if let Some(baseline_path) = state.dispatch_baseline.repo_path_for(project_slug) {
        Some(baseline_path)
    } else if let Ok(Some(proj)) = state.store.get_project(project_slug).await {
        resolve_local_checkout_dir(&proj.slug, &proj.codepaths)
    } else {
        None
    };

    let toolchains =
        if let Some(live) = stored_settings.as_ref().and_then(|s| s.toolchains.as_ref()) {
            normalize_toolchains(live.iter().copied())
        } else if let Some(ref root) = repo_root
            && root.is_dir()
        {
            let detected = detect_toolchains_in_dir(root);
            if detected.is_empty() {
                state
                    .dispatch_baseline
                    .configured_or_detected_toolchains_for(project_slug, stored_settings.as_ref())
                    .unwrap_or_default()
            } else {
                normalize_toolchains(detected)
            }
        } else {
            state
                .dispatch_baseline
                .configured_or_detected_toolchains_for(project_slug, stored_settings.as_ref())
                .unwrap_or_default()
        };

    (repo_root, toolchains)
}

async fn active_worktree_paths_for_project(
    state: &AppState,
    worktree_root: &Path,
    project_slug: &str,
) -> BTreeSet<PathBuf> {
    let runs = state
        .store
        .list_dispatch_runs(Some(project_slug), None, 200)
        .await
        .unwrap_or_default();
    let mut paths = BTreeSet::new();
    for run in runs {
        if !matches!(
            run.state,
            DispatchRunState::Claimed | DispatchRunState::Running | DispatchRunState::Queued
        ) {
            continue;
        }
        let loc =
            resolve_worktree_location(worktree_root, project_slug, &run.agent_id, &run.scope_key);
        if let Ok(canon) = std::fs::canonicalize(&loc.path) {
            paths.insert(canon);
        }
        paths.insert(loc.path);
    }
    paths
}

async fn closed_ephemeral_scopes_for_project(
    state: &AppState,
    project_slug: &str,
) -> BTreeSet<String> {
    let mut closed = BTreeSet::new();
    for status in [ItemStatus::Merged, ItemStatus::Closed] {
        let items = state
            .store
            .list_items(ItemFilter {
                project_slug: Some(project_slug.to_string()),
                status: Some(status),
                limit: Some(500),
                ..ItemFilter::default()
            })
            .await
            .unwrap_or_default();
        for item in items {
            let short: String = item
                .id
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .take(8)
                .map(|c| c.to_ascii_lowercase())
                .collect();
            if !short.is_empty() {
                closed.insert(format!("item-{short}"));
            }
            if let Some(pr_num) = item.pr_number {
                closed.insert(format!("pr-{pr_num}"));
            }
        }
    }
    closed
}

/// Executes [`bridge_core::AutopilotAction::CleanupWorktrees`] for `project_slug`.
pub(crate) async fn execute_cleanup_worktrees(
    state: &AppState,
    rule: &AutopilotRule,
    project_slug: &str,
    trigger_ref: &str,
    manual: bool,
) -> (AutopilotRunOutcome, String) {
    let (Some(repo_root), _) = resolve_project_repo_and_toolchains(state, project_slug, None).await
    else {
        return (
            AutopilotRunOutcome::SkippedUnconfigured,
            format!("Skipped: project '{project_slug}' has no local checkout path configured"),
        );
    };
    if !repo_root.is_dir() {
        return (
            AutopilotRunOutcome::SkippedUnconfigured,
            format!(
                "Skipped: local checkout '{}' does not exist",
                repo_root.display()
            ),
        );
    }

    let default_branch = state
        .store
        .get_project(project_slug)
        .await
        .ok()
        .flatten()
        .map(|p| p.default_branch)
        .filter(|b| !b.trim().is_empty())
        .unwrap_or_else(|| "main".to_string());

    let worktree_root = default_worktree_root();
    let active_paths = active_worktree_paths_for_project(state, &worktree_root, project_slug).await;
    let closed_scopes = closed_ephemeral_scopes_for_project(state, project_slug).await;
    let min_idle_age = if manual {
        MANUAL_WORKTREE_IDLE_AGE
    } else {
        SCHEDULED_WORKTREE_IDLE_AGE
    };

    let slug = project_slug.to_string();
    let report = tokio::task::spawn_blocking(move || {
        cleanup_worktrees_on_disk(
            &worktree_root,
            &repo_root,
            &slug,
            &default_branch,
            &active_paths,
            &closed_scopes,
            min_idle_age,
        )
    })
    .await;

    let report = match report {
        Ok(r) => r,
        Err(err) => {
            return (
                AutopilotRunOutcome::Error,
                format!("Worktree cleanup task failed: {err}"),
            );
        }
    };

    let summary = report.format_summary();
    if report.total_removed() > 0 || report.pruned_target_dirs > 0 || manual {
        post_maintenance_notice(state, rule, project_slug, trigger_ref, &summary).await;
    }
    (AutopilotRunOutcome::Fired, summary)
}

/// Executes [`bridge_core::AutopilotAction::CleanupCaches`] for `project_slug`.
pub(crate) async fn execute_cleanup_caches(
    state: &AppState,
    rule: &AutopilotRule,
    project_slug: &str,
    trigger_ref: &str,
    manual: bool,
) -> (AutopilotRunOutcome, String) {
    let (repo_root, effective_toolchains) =
        resolve_project_repo_and_toolchains(state, project_slug, None).await;
    let target_toolchains: Vec<ToolchainPreset> =
        match parse_cache_cleanup_toolchain_filter(&rule.prompt_template) {
            Some(single) => vec![single],
            None => effective_toolchains,
        };
    if target_toolchains.is_empty() {
        return (
            AutopilotRunOutcome::SkippedUnconfigured,
            format!("Skipped: no toolchains detected for project '{project_slug}'"),
        );
    }

    let worktree_root = default_worktree_root();
    let active_paths = active_worktree_paths_for_project(state, &worktree_root, project_slug).await;
    let min_idle_age = if manual {
        MANUAL_CACHE_IDLE_AGE
    } else {
        SCHEDULED_CACHE_IDLE_AGE
    };
    let temp_root = std::env::temp_dir();
    let slug = project_slug.to_string();
    let toolchains_for_task = target_toolchains.clone();

    let report: Result<CacheCleanupReport, _> = tokio::task::spawn_blocking(move || {
        cleanup_language_caches_on_disk(
            &worktree_root,
            repo_root.as_deref(),
            &temp_root,
            &slug,
            &toolchains_for_task,
            &active_paths,
            min_idle_age,
        )
    })
    .await;

    let report = match report {
        Ok(r) => r,
        Err(err) => {
            return (
                AutopilotRunOutcome::Error,
                format!("Cache cleanup task failed: {err}"),
            );
        }
    };

    let labels: Vec<&str> = target_toolchains.iter().map(|t| t.label()).collect();
    let summary = if report.removed_dirs == 0 && report.removed_files == 0 {
        format!(
            "No idle {} caches to clear (skipped {} active, {} recent)",
            labels.join(" / "),
            report.skipped_active,
            report.skipped_recent
        )
    } else {
        format!(
            "Cleaned {} caches: {} dir(s), {} file(s), ~{} reclaimed (skipped {} active, {} recent)",
            labels.join(" / "),
            report.removed_dirs,
            report.removed_files,
            format_bytes(report.reclaimed_bytes),
            report.skipped_active,
            report.skipped_recent
        )
    };

    if report.removed_dirs > 0 || report.removed_files > 0 || manual {
        post_maintenance_notice(state, rule, project_slug, trigger_ref, &summary).await;
    }
    (AutopilotRunOutcome::Fired, summary)
}

async fn post_maintenance_notice(
    state: &AppState,
    rule: &AutopilotRule,
    project_slug: &str,
    trigger_ref: &str,
    summary: &str,
) {
    let channel = if rule.channel.eq_ignore_ascii_case("item") || rule.channel.trim().is_empty() {
        "general".to_string()
    } else {
        rule.channel.clone()
    };
    let post = PostMessage {
        project_slug: project_slug.to_string(),
        channel,
        author_id: SYSTEM_AUTHOR_ID.to_string(),
        author_display: Some("Bridge".to_string()),
        author_role: Some(AgentRole::Admin),
        body: format!("[Autopilot: {}] {summary}", rule.name),
        mentions: Vec::new(),
        source: MessageSource::System,
        external_ref: Some(format!(
            "{AUTOPILOT_EXTERNAL_REF_PREFIX}maint:{}:{trigger_ref}",
            rule.id
        )),
    };
    let _ = state.store.post_quiet_message(post, None).await;
}
