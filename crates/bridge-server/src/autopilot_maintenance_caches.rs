//! Language-specific deterministic cache cleanup helpers for
//! [`bridge_core::AutopilotAction::CleanupCaches`].
//!
//! Strictly removes regenerable build, test, and bundler cache artifacts inside idle worktrees
//! and dedicated Bridge cache roots (`cargo-target/<project>/...`) without touching source files,
//! git metadata, dependencies (`node_modules`), active `dispatch_runs` scopes, or locked worktrees.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use bridge_core::ToolchainPreset;
use bridge_dispatch::try_acquire_worktree_lock_at;

use crate::autopilot_maintenance_worktrees::{
    acquire_if_bridge_worktree, collect_project_worktrees, dir_idle_enough, is_active_path,
    is_real_dir, measure_dir_bytes, sanitize_slug,
};

const MAX_PYCACHE_WALK_DEPTH: usize = 4;

/// Deterministic summary of one language cache cleanup pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CacheCleanupReport {
    /// Number of cache directories removed.
    pub removed_dirs: usize,
    /// Number of standalone cache files removed.
    pub removed_files: usize,
    /// Approximate bytes reclaimed (measured before deletion).
    pub reclaimed_bytes: u64,
    /// Scopes skipped because an active dispatch run or live worktree lock owns them.
    pub skipped_active: usize,
    /// Cache entries skipped because they were modified more recently than `min_idle_age`.
    pub skipped_recent: usize,
}

/// Runs deterministic cache cleanup for every language in `toolchains`.
#[must_use]
pub fn cleanup_language_caches_on_disk(
    worktree_root: &Path,
    repo_root: Option<&Path>,
    temp_root: &Path,
    project_slug: &str,
    toolchains: &[ToolchainPreset],
    active_paths: &BTreeSet<PathBuf>,
    min_idle_age: Duration,
) -> CacheCleanupReport {
    let mut report = CacheCleanupReport::default();
    let safe_project = sanitize_slug(project_slug);
    let canon_root =
        std::fs::canonicalize(worktree_root).unwrap_or_else(|_| worktree_root.to_path_buf());
    let worktrees = collect_project_worktrees(worktree_root, repo_root, &safe_project);

    for preset in toolchains {
        match preset {
            ToolchainPreset::Rust => clean_rust_caches(
                worktree_root,
                &canon_root,
                &safe_project,
                &worktrees,
                active_paths,
                min_idle_age,
                &mut report,
            ),
            ToolchainPreset::Node => clean_node_caches(
                &canon_root,
                &worktrees,
                repo_root,
                active_paths,
                min_idle_age,
                &mut report,
            ),
            ToolchainPreset::Python => clean_python_caches(
                &canon_root,
                &worktrees,
                active_paths,
                min_idle_age,
                &mut report,
            ),
            ToolchainPreset::SwiftIos => clean_swift_caches(
                &canon_root,
                &worktrees,
                temp_root,
                &safe_project,
                active_paths,
                min_idle_age,
                &mut report,
            ),
            ToolchainPreset::Go => clean_go_caches(
                &canon_root,
                &worktrees,
                active_paths,
                min_idle_age,
                &mut report,
            ),
        }
    }

    report
}

#[allow(clippy::too_many_arguments)]
fn clean_rust_caches(
    worktree_root: &Path,
    canon_root: &Path,
    safe_project: &str,
    worktrees: &[PathBuf],
    active_paths: &BTreeSet<PathBuf>,
    min_idle_age: Duration,
    report: &mut CacheCleanupReport,
) {
    let base = worktree_root.parent().unwrap_or(worktree_root);
    let project_cargo_root = base.join("cargo-target").join(safe_project);
    let trash_root = project_cargo_root.join(".trash");

    // 1. Sweep idle legacy flat `cargo-target/<project>/{debug,release,tmp}` and leftover `.trash`.
    for legacy in ["debug", "release", "tmp"] {
        let dir = project_cargo_root.join(legacy);
        if !is_real_dir(&dir) {
            continue;
        }
        if !rust_target_idle_enough(&dir, min_idle_age) {
            report.skipped_recent += 1;
            continue;
        }
        remove_dir_via_trash(&dir, &trash_root, report);
    }
    if let Ok(entries) = std::fs::read_dir(&trash_root) {
        for entry in entries.filter_map(Result::ok) {
            let p = entry.path();
            if is_real_dir(&p) && dir_idle_enough(&p, min_idle_age) {
                remove_dir_and_count(&p, report);
            }
        }
    }

    // 2. Sweep idle or orphaned per-worktree Cargo target directories.
    let per_wt_root = project_cargo_root.join("worktrees");
    if let Ok(agents) = std::fs::read_dir(&per_wt_root) {
        for agent_entry in agents.filter_map(Result::ok) {
            let agent_dir = agent_entry.path();
            let Some(agent_name) = agent_dir.file_name() else {
                continue;
            };
            if !is_real_dir(&agent_dir) {
                continue;
            }
            let Ok(scopes) = std::fs::read_dir(&agent_dir) else {
                continue;
            };
            for scope_entry in scopes.filter_map(Result::ok) {
                let target_dir = scope_entry.path();
                let Some(scope_name) = target_dir.file_name() else {
                    continue;
                };
                if !is_real_dir(&target_dir) {
                    continue;
                }
                let wt_path = worktree_root
                    .join(safe_project)
                    .join(agent_name)
                    .join(scope_name);
                if is_active_path(&wt_path, active_paths) {
                    report.skipped_active += 1;
                    continue;
                }
                let canon_wt = canon_root
                    .join(safe_project)
                    .join(agent_name)
                    .join(scope_name);
                let Ok(Some(_lock)) =
                    try_acquire_worktree_lock_at(canon_root, &canon_wt, true, None)
                else {
                    report.skipped_active += 1;
                    continue;
                };
                if !rust_target_idle_enough(&target_dir, min_idle_age) {
                    report.skipped_recent += 1;
                    continue;
                }
                remove_dir_via_trash(&target_dir, &trash_root, report);
            }
        }
    }

    // 3. Sweep idle local `target/` directories inside kept/dirty/persistent worktrees.
    for wt in worktrees {
        let local_target = wt.join("target");
        if !is_real_dir(&local_target) {
            continue;
        }
        if is_active_path(wt, active_paths) {
            report.skipped_active += 1;
            continue;
        }
        let Some(_lock) = acquire_if_bridge_worktree(canon_root, wt) else {
            report.skipped_active += 1;
            continue;
        };
        if !rust_target_idle_enough(&local_target, min_idle_age) {
            report.skipped_recent += 1;
            continue;
        }
        remove_dir_and_count(&local_target, report);
    }
}

fn clean_node_caches(
    canon_root: &Path,
    worktrees: &[PathBuf],
    repo_root: Option<&Path>,
    active_paths: &BTreeSet<PathBuf>,
    min_idle_age: Duration,
    report: &mut CacheCleanupReport,
) {
    const REL_CACHES: &[&str] = &[
        ".next/cache",
        ".expo",
        ".vite",
        ".turbo",
        "node_modules/.cache",
        "app/.expo",
        "app/node_modules/.cache",
        "web/.vite",
        "web/node_modules/.cache",
    ];
    let mut roots: Vec<PathBuf> = worktrees.to_vec();
    if let Some(repo) = repo_root {
        roots.push(repo.to_path_buf());
    }
    for root in roots {
        if is_active_path(&root, active_paths) {
            report.skipped_active += 1;
            continue;
        }
        let Some(_lock) = acquire_if_bridge_worktree(canon_root, &root) else {
            report.skipped_active += 1;
            continue;
        };
        for rel in REL_CACHES {
            let candidate = root.join(rel);
            if !is_real_dir(&candidate) {
                continue;
            }
            if !dir_idle_enough(&candidate, min_idle_age) {
                report.skipped_recent += 1;
                continue;
            }
            remove_dir_and_count(&candidate, report);
        }
    }
}

fn clean_python_caches(
    canon_root: &Path,
    worktrees: &[PathBuf],
    active_paths: &BTreeSet<PathBuf>,
    min_idle_age: Duration,
    report: &mut CacheCleanupReport,
) {
    const TOP_CACHES: &[&str] = &[".pytest_cache", ".mypy_cache", ".ruff_cache", ".hypothesis"];
    for wt in worktrees {
        if is_active_path(wt, active_paths) {
            report.skipped_active += 1;
            continue;
        }
        let Some(_lock) = acquire_if_bridge_worktree(canon_root, wt) else {
            report.skipped_active += 1;
            continue;
        };
        for rel in TOP_CACHES {
            let candidate = wt.join(rel);
            if !is_real_dir(&candidate) {
                continue;
            }
            if !dir_idle_enough(&candidate, min_idle_age) {
                report.skipped_recent += 1;
                continue;
            }
            remove_dir_and_count(&candidate, report);
        }
        clean_pycache_bounded(wt, 0, min_idle_age, report);
    }
}

fn clean_pycache_bounded(
    dir: &Path,
    depth: usize,
    min_idle_age: Duration,
    report: &mut CacheCleanupReport,
) {
    if depth > MAX_PYCACHE_WALK_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if !is_real_dir(&path) {
            continue;
        }
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if name == "__pycache__" {
            if dir_idle_enough(&path, min_idle_age) {
                remove_dir_and_count(&path, report);
            } else {
                report.skipped_recent += 1;
            }
        } else if !matches!(name, ".git" | "node_modules" | "target" | ".venv" | "venv") {
            clean_pycache_bounded(&path, depth + 1, min_idle_age, report);
        }
    }
}

fn clean_swift_caches(
    canon_root: &Path,
    worktrees: &[PathBuf],
    temp_root: &Path,
    safe_project: &str,
    active_paths: &BTreeSet<PathBuf>,
    min_idle_age: Duration,
    report: &mut CacheCleanupReport,
) {
    for wt in worktrees {
        let build_dir = wt.join(".build");
        if !is_real_dir(&build_dir) {
            continue;
        }
        if is_active_path(wt, active_paths) {
            report.skipped_active += 1;
            continue;
        }
        let Some(_lock) = acquire_if_bridge_worktree(canon_root, wt) else {
            report.skipped_active += 1;
            continue;
        };
        if !dir_idle_enough(&build_dir, min_idle_age) {
            report.skipped_recent += 1;
            continue;
        }
        remove_dir_and_count(&build_dir, report);
    }

    // Sweep stale project-prefixed DerivedData/build folders in temp_root (e.g. `<slug>-*-dd`).
    let prefix = format!("{safe_project}-");
    if let Ok(entries) = std::fs::read_dir(temp_root) {
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            if !is_real_dir(&path) {
                continue;
            }
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let lower = name.to_ascii_lowercase();
            let is_temp_build = lower.starts_with(&prefix)
                && (lower.ends_with("-dd")
                    || lower.ends_with("-derived")
                    || lower.ends_with("-build")
                    || lower.ends_with(".xcresult"));
            if !is_temp_build {
                continue;
            }
            if !dir_idle_enough(&path, min_idle_age) {
                report.skipped_recent += 1;
                continue;
            }
            remove_dir_and_count(&path, report);
        }
    }
}

fn clean_go_caches(
    canon_root: &Path,
    worktrees: &[PathBuf],
    active_paths: &BTreeSet<PathBuf>,
    min_idle_age: Duration,
    report: &mut CacheCleanupReport,
) {
    for wt in worktrees {
        if is_active_path(wt, active_paths) {
            report.skipped_active += 1;
            continue;
        }
        let Some(_lock) = acquire_if_bridge_worktree(canon_root, wt) else {
            report.skipped_active += 1;
            continue;
        };
        let gocache = wt.join(".gocache");
        if is_real_dir(&gocache) {
            if dir_idle_enough(&gocache, min_idle_age) {
                remove_dir_and_count(&gocache, report);
            } else {
                report.skipped_recent += 1;
            }
        }
        for file in ["cover.out", "coverage.out"] {
            let path = wt.join(file);
            if std::fs::symlink_metadata(&path)
                .is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
            {
                if dir_idle_enough(&path, min_idle_age) {
                    let bytes = std::fs::metadata(&path).map_or(0, |m| m.len());
                    if std::fs::remove_file(&path).is_ok() {
                        report.removed_files += 1;
                        report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(bytes);
                    }
                } else {
                    report.skipped_recent += 1;
                }
            }
        }
    }
}

fn rust_target_idle_enough(target_dir: &Path, min_idle_age: Duration) -> bool {
    if min_idle_age.is_zero() {
        return true;
    }
    let now = SystemTime::now();
    let candidates = [
        target_dir.join(".bridge-last-used"),
        target_dir.to_path_buf(),
        target_dir.join(".rustc_info.json"),
        target_dir.join(".cargo-lock"),
        target_dir.join(".cargo-build-lock"),
        target_dir.join(".cargo-artifact-lock"),
        target_dir.join("build"),
        target_dir.join("deps"),
        target_dir.join("incremental"),
        target_dir.join("debug"),
        target_dir.join("debug").join(".cargo-lock"),
        target_dir.join("debug").join(".cargo-build-lock"),
        target_dir.join("debug").join("build"),
        target_dir.join("debug").join("incremental"),
        target_dir.join("release"),
        target_dir.join("release").join(".cargo-lock"),
        target_dir.join("release").join(".cargo-build-lock"),
    ];
    let latest = candidates
        .iter()
        .filter_map(|p| std::fs::metadata(p).ok()?.modified().ok())
        .max();
    latest.is_some_and(|ts| {
        now.duration_since(ts)
            .is_ok_and(|elapsed| elapsed >= min_idle_age)
    })
}

fn remove_dir_via_trash(dir: &Path, trash_root: &Path, report: &mut CacheCleanupReport) {
    let bytes = measure_dir_bytes(dir);
    let staged = if std::fs::create_dir_all(trash_root).is_ok() {
        let candidate = trash_root.join(uuid::Uuid::new_v4().to_string());
        std::fs::rename(dir, &candidate).ok().map(|()| candidate)
    } else {
        None
    };
    let target = staged.as_deref().unwrap_or(dir);
    if std::fs::remove_dir_all(target).is_ok() {
        report.removed_dirs += 1;
        report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(bytes);
    }
}

fn remove_dir_and_count(dir: &Path, report: &mut CacheCleanupReport) {
    let bytes = measure_dir_bytes(dir);
    if std::fs::remove_dir_all(dir).is_ok() {
        report.removed_dirs += 1;
        report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(bytes);
    }
}
