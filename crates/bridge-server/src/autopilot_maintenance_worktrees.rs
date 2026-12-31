//! Pure on-disk deterministic worktree cleanup helpers and shared filesystem utilities for
//! [`crate::autopilot_maintenance`] and [`crate::autopilot_maintenance_caches`].

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use bridge_dispatch::{
    WorktreeLock, cleanup_worktree_if_clean, prune_merged_ephemeral_worktrees,
    try_acquire_worktree_lock_at,
};

const KEEP_DETACHED_WORKTREE_NAMES: &[&str] = &["review-claims"];
const BYTES_PER_KIB: u64 = 1024;
const BYTES_PER_MIB: u64 = 1024 * 1024;
const BYTES_PER_GIB: u64 = 1024 * 1024 * 1024;

/// Deterministic summary of one worktree cleanup pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorktreeCleanupReport {
    /// Clean merged/ancestor Bridge ephemeral worktrees removed.
    pub pruned_bridge_merged: usize,
    /// Clean Bridge ephemeral worktrees removed because their Bridge item/PR is merged or closed
    /// (covering squash-merged PRs whose HEAD is not a git ancestor of `origin/<default>`).
    pub pruned_bridge_closed: usize,
    /// Clean detached-HEAD `.claude/worktrees/review-*` / `sync-*` checkouts removed.
    pub pruned_detached_review: usize,
    /// Per-worktree Cargo target directories staged for removal during the sweep.
    pub pruned_target_dirs: usize,
    /// Worktrees preserved because they were dirty, active, recent, or unmerged.
    pub kept_total: usize,
}

impl WorktreeCleanupReport {
    /// Total number of worktrees removed across all passes.
    #[must_use]
    pub const fn total_removed(&self) -> usize {
        self.pruned_bridge_merged + self.pruned_bridge_closed + self.pruned_detached_review
    }

    /// Formats a concise audit summary for `autopilot_runs` and channel notices.
    #[must_use]
    pub fn format_summary(&self) -> String {
        let total = self.total_removed();
        if total == 0 && self.pruned_target_dirs == 0 {
            return format!(
                "No stale worktrees to remove (kept {} active/dirty/recent/open)",
                self.kept_total
            );
        }
        format!(
            "Cleaned {total} worktree(s) ({} merged, {} squash-merged/closed, {} detached review) \
             and {} idle target dir(s); kept {}",
            self.pruned_bridge_merged,
            self.pruned_bridge_closed,
            self.pruned_detached_review,
            self.pruned_target_dirs,
            self.kept_total
        )
    }
}

/// Pure on-disk deterministic worktree cleanup runner (also invoked directly by hermetic tests).
#[must_use]
pub fn cleanup_worktrees_on_disk(
    worktree_root: &Path,
    repo_root: &Path,
    project_slug: &str,
    default_branch: &str,
    active_paths: &BTreeSet<PathBuf>,
    closed_ephemeral_scopes: &BTreeSet<String>,
    min_idle_age: Duration,
) -> WorktreeCleanupReport {
    let base = prune_merged_ephemeral_worktrees(
        worktree_root,
        repo_root,
        project_slug,
        default_branch,
        active_paths,
        min_idle_age,
    );
    let mut report = WorktreeCleanupReport {
        pruned_bridge_merged: base.pruned,
        pruned_target_dirs: base.pruned_target_dirs,
        kept_total: base.kept_dirty + base.kept_active + base.kept_recent + base.kept_persistent,
        ..WorktreeCleanupReport::default()
    };

    // Pass 2: clean idle ephemeral Bridge worktrees whose Bridge item/PR is already merged or
    // closed (handles GitHub squash-merged PRs where git merge-base --is-ancestor is false).
    let canon_root =
        std::fs::canonicalize(worktree_root).unwrap_or_else(|_| worktree_root.to_path_buf());
    prune_closed_ephemeral_worktrees(
        worktree_root,
        &canon_root,
        repo_root,
        project_slug,
        active_paths,
        closed_ephemeral_scopes,
        min_idle_age,
        &mut report,
    );
    report.kept_total += base
        .kept_unmerged
        .saturating_sub(report.pruned_bridge_closed);

    // Pass 3: clean idle detached-HEAD `.claude/worktrees/review-*` / `sync-*` checkouts.
    prune_detached_review_worktrees(repo_root, active_paths, min_idle_age, &mut report);

    if report.total_removed() > 0 {
        let _ = run_git(repo_root, &["worktree", "prune"]);
    }
    report
}

#[allow(clippy::too_many_arguments)]
fn prune_closed_ephemeral_worktrees(
    worktree_root: &Path,
    canon_root: &Path,
    repo_root: &Path,
    project_slug: &str,
    active_paths: &BTreeSet<PathBuf>,
    closed_ephemeral_scopes: &BTreeSet<String>,
    min_idle_age: Duration,
    report: &mut WorktreeCleanupReport,
) {
    let project_wt_dir = worktree_root.join(sanitize_slug(project_slug));
    let Ok(agents) = std::fs::read_dir(&project_wt_dir) else {
        return;
    };
    for agent_entry in agents.filter_map(Result::ok) {
        let agent_dir = agent_entry.path();
        if !agent_dir.is_dir() {
            continue;
        }
        let Ok(scopes) = std::fs::read_dir(&agent_dir) else {
            continue;
        };
        for scope_entry in scopes.filter_map(Result::ok) {
            let wt_path = scope_entry.path();
            if !wt_path.is_dir() {
                continue;
            }
            let Some(scope_name) = wt_path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !closed_ephemeral_scopes.contains(&scope_name.to_ascii_lowercase()) {
                continue;
            }
            if is_active_path(&wt_path, active_paths)
                || !dir_idle_enough(&wt_path, min_idle_age)
                || !wt_path.join(".git").exists()
            {
                continue;
            }
            let canon_wt = std::fs::canonicalize(&wt_path).unwrap_or_else(|_| wt_path.clone());
            // Acquire the worktree's advisory lock before touching local `target/` or removing it.
            let branch = {
                let Ok(Some(_lock)) =
                    try_acquire_worktree_lock_at(canon_root, &canon_wt, true, None)
                else {
                    continue;
                };
                if !git_worktree_is_clean(&wt_path) {
                    continue;
                }
                let local_target = wt_path.join("target");
                if is_real_dir(&local_target) {
                    let _ = std::fs::remove_dir_all(&local_target);
                }
                git_current_branch(&wt_path)
            };
            if cleanup_worktree_if_clean(worktree_root, &wt_path).unwrap_or(false) {
                report.pruned_bridge_closed += 1;
                if let Some(br) = branch
                    && br.starts_with("bridge/")
                {
                    let _ = run_git(repo_root, &["branch", "-D", &br]);
                }
            }
        }
    }
}

fn prune_detached_review_worktrees(
    repo_root: &Path,
    active_paths: &BTreeSet<PathBuf>,
    min_idle_age: Duration,
    report: &mut WorktreeCleanupReport,
) {
    let claude_wt_dir = repo_root.join(".claude").join("worktrees");
    let Ok(entries) = std::fs::read_dir(&claude_wt_dir) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| is_real_dir(p))
        .collect();
    dirs.sort();
    for wt_path in dirs {
        let Some(name) = wt_path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !(name.starts_with("review-") || name.starts_with("sync-")) {
            continue;
        }
        let protected = KEEP_DETACHED_WORKTREE_NAMES
            .iter()
            .any(|keep| keep.eq_ignore_ascii_case(name));
        if protected
            || is_active_path(&wt_path, active_paths)
            || !dir_idle_enough(&wt_path, min_idle_age)
            || !wt_path.join(".git").is_file()
            || git_current_branch(&wt_path).is_some()
            || !git_worktree_is_clean(&wt_path)
        {
            report.kept_total += 1;
            continue;
        }
        if run_git(
            repo_root,
            &["worktree", "remove", "--force", &wt_path.to_string_lossy()],
        )
        .is_ok()
        {
            report.pruned_detached_review += 1;
        } else {
            report.kept_total += 1;
        }
    }
}

/// Collects all Bridge and local `.claude/worktrees` directories for `safe_project`.
pub(crate) fn collect_project_worktrees(
    worktree_root: &Path,
    repo_root: Option<&Path>,
    safe_project: &str,
) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let bridge_project_dir = worktree_root.join(safe_project);
    if let Ok(agents) = std::fs::read_dir(&bridge_project_dir) {
        for agent_entry in agents.filter_map(Result::ok) {
            let agent_dir = agent_entry.path();
            if !is_real_dir(&agent_dir) {
                continue;
            }
            if let Ok(scopes) = std::fs::read_dir(&agent_dir) {
                for scope_entry in scopes.filter_map(Result::ok) {
                    let wt = scope_entry.path();
                    if is_real_dir(&wt) {
                        out.push(wt);
                    }
                }
            }
        }
    }
    if let Some(repo) = repo_root {
        let claude_wt_dir = repo.join(".claude").join("worktrees");
        if let Ok(entries) = std::fs::read_dir(&claude_wt_dir) {
            for entry in entries.filter_map(Result::ok) {
                let wt = entry.path();
                if is_real_dir(&wt) {
                    out.push(wt);
                }
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Guard proving a path is safe to clean without racing a live Bridge turn.
pub(crate) enum WorktreeCleanPermit {
    /// Path is outside Bridge's managed worktree root (e.g. `.claude/worktrees` or repo root).
    Unmanaged,
    /// Exclusive advisory OS lock acquired for a Bridge-managed worktree.
    Locked(#[allow(dead_code)] WorktreeLock),
}

/// Attempts to acquire an exclusive advisory lock when `path` is a Bridge-managed worktree
/// under `canon_root`. Returns `Some(permit)` when safe to clean (`None` means locked/active).
pub(crate) fn acquire_if_bridge_worktree(
    canon_root: &Path,
    path: &Path,
) -> Option<WorktreeCleanPermit> {
    let canon_path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !canon_path.starts_with(canon_root) || canon_path == canon_root {
        return Some(WorktreeCleanPermit::Unmanaged);
    }
    match try_acquire_worktree_lock_at(canon_root, &canon_path, true, None) {
        Ok(Some(guard)) => Some(WorktreeCleanPermit::Locked(guard)),
        Ok(None) | Err(_) => None,
    }
}

pub(crate) fn sanitize_slug(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(24)
        .collect();
    if cleaned.is_empty() {
        "project".to_string()
    } else {
        cleaned
    }
}

pub(crate) fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
}

pub(crate) fn is_active_path(path: &Path, active_paths: &BTreeSet<PathBuf>) -> bool {
    active_paths.contains(path)
        || std::fs::canonicalize(path).is_ok_and(|canon| active_paths.contains(&canon))
}

pub(crate) fn dir_idle_enough(path: &Path, min_idle_age: Duration) -> bool {
    if min_idle_age.is_zero() {
        return true;
    }
    let Ok(mtime) = std::fs::metadata(path).and_then(|m| m.modified()) else {
        return false;
    };
    SystemTime::now()
        .duration_since(mtime)
        .is_ok_and(|elapsed| elapsed >= min_idle_age)
}

pub(crate) fn measure_dir_bytes(root: &Path) -> u64 {
    let mut total: u64 = 0;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

/// Formats a byte count into a concise human-readable unit string (`KiB` / `MiB` / `GiB`).
#[must_use]
pub(crate) fn format_bytes(bytes: u64) -> String {
    if bytes >= BYTES_PER_GIB {
        let tenths = (u128::from(bytes) * 10) / u128::from(BYTES_PER_GIB);
        format!("{}.{} GiB", tenths / 10, tenths % 10)
    } else if bytes >= BYTES_PER_MIB {
        let tenths = (u128::from(bytes) * 10) / u128::from(BYTES_PER_MIB);
        format!("{}.{} MiB", tenths / 10, tenths % 10)
    } else if bytes >= BYTES_PER_KIB {
        format!("{} KiB", bytes / BYTES_PER_KIB)
    } else {
        format!("{bytes} B")
    }
}

fn run_git(cwd: &Path, args: &[&str]) -> Result<String, ()> {
    let out = Command::new("git")
        .current_dir(cwd)
        .args(args)
        .output()
        .map_err(|_| ())?;
    if !out.status.success() {
        return Err(());
    }
    String::from_utf8(out.stdout).map_err(|_| ())
}

fn git_worktree_is_clean(wt_path: &Path) -> bool {
    run_git(wt_path, &["status", "--porcelain"]).is_ok_and(|out| out.trim().is_empty())
}

fn git_current_branch(wt_path: &Path) -> Option<String> {
    run_git(wt_path, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}
