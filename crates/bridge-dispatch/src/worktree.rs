//! Per-scope isolated git worktree provisioning and safe cleanup for `worktree_edit` turns.
//!
//! Each `(project_slug, agent_id, scope_key)` gets its own deterministic directory under
//! `~/.local/share/bridge/worktrees/<project>/<agent>/<scope>` on branch
//! `bridge/<agent>/<scope>` so dispatched agents never collide with each other or with
//! the operator's primary checkout.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use thiserror::Error;

/// Maximum time allowed for the best-effort `git fetch origin <default>` before reusing a worktree.
const FETCH_TIMEOUT: Duration = Duration::from_secs(15);

/// Errors returned while provisioning or cleaning up an isolated git worktree.
#[derive(Debug, Error)]
pub enum WorktreeError {
    /// Target base repository path is not a valid git working tree.
    #[error("path '{path}' is not a git repository: {detail}")]
    NotAGitRepo {
        /// Base repository path checked.
        path: PathBuf,
        /// Underlying git error detail.
        detail: String,
    },
    /// Failed to create worktree directories or invoke git.
    #[error("worktree I/O error ({context}): {source}")]
    Io {
        /// Human-readable operation description.
        context: String,
        /// Underlying OS I/O error.
        source: std::io::Error,
    },
    /// A git subcommand exited non-zero.
    #[error("git {args} failed: {stderr}")]
    GitCommand {
        /// Space-joined git subcommand summary.
        args: String,
        /// Bounded stderr output.
        stderr: String,
    },
}

/// Deterministic filesystem path and branch name for one `(project, agent, scope)` worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeLocation {
    /// Absolute directory where the worktree lives.
    pub path: PathBuf,
    /// Deterministic git branch name (`bridge/<agent>/<scope>`).
    pub branch: String,
}

/// Result of provisioning or reusing an isolated worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeInfo {
    /// Absolute directory where the worktree lives.
    pub path: PathBuf,
    /// Active git branch checked out in the worktree.
    pub branch: String,
    /// `true` when this call created a brand-new worktree; `false` when reused.
    pub created: bool,
    /// When the previous branch was already merged into `origin/<default>` and the worktree was
    /// clean, holds the merged branch name that was rotated off.
    pub rotated_from: Option<String>,
    /// When the active branch was already merged into `origin/<default>` but the worktree had
    /// uncommitted changes, holds the warning explaining why rotation was skipped.
    pub dirty_warning: Option<String>,
}

/// Default root directory for Bridge-managed isolated worktrees (`~/.local/share/bridge/worktrees`).
#[must_use]
pub fn default_worktree_root() -> PathBuf {
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("bridge")
            .join("worktrees");
    }
    std::env::temp_dir().join("bridge-worktrees")
}

/// Deterministic 32-bit FNV-1a hex suffix (4 hex chars) to prevent slug collisions.
fn short_hash_4(input: &str) -> String {
    let mut h: u32 = 0x811c_9dc5;
    for b in input.as_bytes() {
        h ^= u32::from(*b);
        h = h.wrapping_mul(0x0100_0193);
    }
    format!("{:04x}", h & 0xffff)
}

fn sanitize_segment(raw: &str, max_len: usize, fallback: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in raw.trim().chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            out.push(lower);
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
        if out.len() >= max_len {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed
    }
}

fn sanitize_scope_slug(scope_key: &str) -> String {
    let trimmed = scope_key.trim();
    if let Some(rest) = trimmed.strip_prefix("thread:") {
        let hex: String = rest
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(8)
            .map(|c| c.to_ascii_lowercase())
            .collect();
        if hex.len() >= 8 {
            return format!("thread-{hex}");
        }
        let slug = sanitize_segment(rest, 16, "id");
        return format!("thread-{slug}-{}", short_hash_4(trimmed));
    }
    if let Some(rest) = trimmed.strip_prefix("item:") {
        let hex: String = rest
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(8)
            .map(|c| c.to_ascii_lowercase())
            .collect();
        if hex.len() >= 8 {
            return format!("item-{hex}");
        }
        let slug = sanitize_segment(rest, 16, "id");
        return format!("item-{slug}-{}", short_hash_4(trimmed));
    }
    if let Some(rest) = trimmed.strip_prefix("pr:") {
        let digits: String = rest.chars().filter(char::is_ascii_digit).take(8).collect();
        if !digits.is_empty() {
            return format!("pr-{digits}");
        }
    }
    if let Some(rest) = trimmed.strip_prefix("channel:") {
        let slug = sanitize_segment(rest, 20, "general");
        if rest.eq_ignore_ascii_case(&slug) {
            return format!("ch-{slug}");
        }
        return format!("ch-{slug}-{}", short_hash_4(trimmed));
    }
    let slug = sanitize_segment(trimmed, 20, "scope");
    format!("{slug}-{}", short_hash_4(trimmed))
}

/// Computes the deterministic worktree directory and branch name for `(project, agent, scope)`.
#[must_use]
pub fn resolve_worktree_location(
    root: &Path,
    project_slug: &str,
    agent_id: &str,
    scope_key: &str,
) -> WorktreeLocation {
    let safe_project = sanitize_segment(project_slug, 24, "project");
    let safe_agent = sanitize_segment(agent_id, 24, "agent");
    let safe_scope = sanitize_scope_slug(scope_key);
    WorktreeLocation {
        path: root.join(&safe_project).join(&safe_agent).join(&safe_scope),
        branch: format!("bridge/{safe_agent}/{safe_scope}"),
    }
}

/// Returns the existing on-disk isolated worktree for `(project, agent, scope)` if one is
/// already checked out, without creating anything.
#[must_use]
pub fn existing_worktree(
    root: &Path,
    project_slug: &str,
    agent_id: &str,
    scope_key: &str,
) -> Option<WorktreeLocation> {
    let loc = resolve_worktree_location(root, project_slug, agent_id, scope_key);
    if loc.path.join(".git").exists() {
        let active_branch = run_git(&loc.path, &["rev-parse", "--abbrev-ref", "HEAD"])
            .ok()
            .map(|b| b.trim().to_string())
            .filter(|b| !b.is_empty() && b != "HEAD")
            .unwrap_or_else(|| loc.branch.clone());
        return Some(WorktreeLocation {
            path: loc.path,
            branch: active_branch,
        });
    }
    None
}

fn run_git(cwd: &Path, args: &[&str]) -> Result<String, WorktreeError> {
    let output = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()
        .map_err(|source| WorktreeError::Io {
            context: format!("spawn git {}", args.join(" ")),
            source,
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(WorktreeError::GitCommand {
            args: args.join(" "),
            stderr,
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

fn run_git_with_timeout(cwd: &Path, args: &[&str], timeout: Duration) -> Result<(), WorktreeError> {
    let mut child = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|source| WorktreeError::Io {
            context: format!("spawn git {}", args.join(" ")),
            source,
        })?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                return Err(WorktreeError::GitCommand {
                    args: args.join(" "),
                    stderr: format!("exited with {status}"),
                });
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(WorktreeError::GitCommand {
                        args: args.join(" "),
                        stderr: format!("timed out after {}s", timeout.as_secs()),
                    });
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(source) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(WorktreeError::Io {
                    context: format!("wait git {}", args.join(" ")),
                    source,
                });
            }
        }
    }
}

fn resolve_base_ref(repo_root: &Path) -> Result<String, WorktreeError> {
    for candidate in ["origin/main", "main", "origin/master", "master", "HEAD"] {
        let verify_arg = format!("{candidate}^{{commit}}");
        if run_git(
            repo_root,
            &["rev-parse", "--verify", "--quiet", &verify_arg],
        )
        .is_ok()
        {
            return Ok(candidate.to_string());
        }
    }
    Err(WorktreeError::NotAGitRepo {
        path: repo_root.to_path_buf(),
        detail: "no resolvable commit ref (origin/main, main, master, or HEAD)".to_string(),
    })
}

fn is_safe_default_branch(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 200
        && !name.starts_with('-')
        && !name.starts_with('/')
        && !name.ends_with('/')
        && !name.contains("..")
        && !name.contains("//")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'))
}

fn branch_exists_local_or_origin(repo_root: &Path, branch: &str) -> bool {
    let local_ref = format!("refs/heads/{branch}");
    let remote_ref = format!("refs/remotes/origin/{branch}");
    run_git(repo_root, &["show-ref", "--verify", "--quiet", &local_ref]).is_ok()
        || run_git(repo_root, &["show-ref", "--verify", "--quiet", &remote_ref]).is_ok()
}

fn next_fresh_branch_name(
    repo_root: &Path,
    project_slug: &str,
    agent_id: &str,
    scope_key: &str,
) -> String {
    let base = resolve_worktree_location(repo_root, project_slug, agent_id, scope_key).branch;
    for rev in 2..=999_u32 {
        let candidate = format!("{base}-r{rev}");
        if !branch_exists_local_or_origin(repo_root, &candidate) {
            return candidate;
        }
    }
    format!("{base}-r{}", short_hash_4(&format!("{base}-overflow")))
}

fn refresh_default_branch_ref(repo_root: &Path, default_branch: &str) {
    if run_git(repo_root, &["remote", "get-url", "origin"]).is_ok() {
        let refspec = format!("+refs/heads/{default_branch}:refs/remotes/origin/{default_branch}");
        let _ = run_git_with_timeout(
            repo_root,
            &["fetch", "--no-tags", "--quiet", "origin", &refspec],
            FETCH_TIMEOUT,
        );
    }
}

fn resolve_default_base_commit(repo_root: &Path, default_branch: &str) -> Option<(String, String)> {
    let candidates = [
        (
            format!("origin/{default_branch}"),
            format!("refs/remotes/origin/{default_branch}^{{commit}}"),
        ),
        (
            default_branch.to_string(),
            format!("refs/heads/{default_branch}^{{commit}}"),
        ),
    ];
    for (label, spec) in candidates {
        if let Ok(out) = run_git(repo_root, &["rev-parse", "--verify", "--quiet", &spec]) {
            let sha = out.trim().to_ascii_lowercase();
            if sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Some((label, sha));
            }
        }
    }
    None
}

/// Returns `true` when `head_sha` sits directly on `base_sha`'s first-parent line — i.e. the
/// branch has zero commits of its own since it was branched off `default_branch` (even if
/// `origin/<default_branch>` later advanced with other PRs). A branch tip merged via a merge
/// commit enters `base_sha` through a second parent and is therefore NOT on the first-parent line.
fn is_on_first_parent_line(worktree_path: &Path, head_sha: &str, base_sha: &str) -> bool {
    let Ok(out) = run_git(worktree_path, &["rev-list", "--first-parent", base_sha]) else {
        // Fail safe: if rev-list fails, avoid rotating or falsely claiming the branch is merged.
        return true;
    };
    out.lines()
        .any(|line| line.trim().eq_ignore_ascii_case(head_sha))
}

/// Checks whether an existing `bridge/*` worktree's `HEAD` was merged into `origin/<default>`
/// via a merge commit (default `bridge_pr_merge` method) and rotates it onto a fresh `-rN` branch
/// when clean. Note: squash and rebase merges do not preserve commit ancestry and stay on their
/// branch until the agent cuts a fresh one with `bridge_git_branch`.
fn maybe_rotate_merged_worktree(
    repo_root: &Path,
    worktree_path: &Path,
    project_slug: &str,
    agent_id: &str,
    scope_key: &str,
    current_branch: &str,
    default_branch: &str,
) -> (String, Option<String>, Option<String>) {
    if !current_branch.starts_with("bridge/") {
        return (current_branch.to_string(), None, None);
    }

    refresh_default_branch_ref(repo_root, default_branch);
    let Some((base_label, base_sha)) = resolve_default_base_commit(repo_root, default_branch)
    else {
        return (current_branch.to_string(), None, None);
    };

    let Ok(head_raw) = run_git(worktree_path, &["rev-parse", "--verify", "--quiet", "HEAD"]) else {
        return (current_branch.to_string(), None, None);
    };
    let head_sha = head_raw.trim().to_ascii_lowercase();
    // Do not rotate or warn on a branch with zero commits of its own — whether main stayed put
    // (`head_sha == base_sha`) or advanced with other PRs (`head_sha` on main's first-parent line).
    if head_sha == base_sha || is_on_first_parent_line(worktree_path, &head_sha, &base_sha) {
        return (current_branch.to_string(), None, None);
    }
    let is_merged = run_git(
        worktree_path,
        &["merge-base", "--is-ancestor", &head_sha, &base_sha],
    )
    .is_ok();
    if !is_merged {
        return (current_branch.to_string(), None, None);
    }

    // Never discard or silently carry uncommitted changes across a branch rotation.
    let porcelain = run_git(worktree_path, &["status", "--porcelain"]).unwrap_or_default();
    if !porcelain.trim().is_empty() {
        let warning = format!(
            "Branch '{current_branch}' is already merged into {base_label}, but the worktree has uncommitted changes — rotation skipped to preserve your work."
        );
        return (current_branch.to_string(), None, Some(warning));
    }

    let fresh_branch = next_fresh_branch_name(repo_root, project_slug, agent_id, scope_key);
    match run_git(worktree_path, &["checkout", "-b", &fresh_branch, &base_sha]) {
        Ok(_) => (fresh_branch, Some(current_branch.to_string()), None),
        Err(err) => {
            let warning = format!(
                "Branch '{current_branch}' is merged into {base_label}, but failed to rotate to '{fresh_branch}': {err}"
            );
            (current_branch.to_string(), None, Some(warning))
        }
    }
}

/// Provisions or reuses a deterministic isolated git worktree for `(project, agent, scope)`.
///
/// Before reusing an existing `bridge/*` worktree, fetches `origin/<default_branch>` and checks
/// whether `HEAD` is strictly merged into it:
/// - If merged and clean: rotates onto a fresh `bridge/<agent>/<scope>-rN` branch off
///   `origin/<default_branch>`.
/// - If merged and dirty: leaves the worktree untouched and returns `dirty_warning`.
///
/// # Errors
/// Returns [`WorktreeError`] if `repo_root` is not a git repo or git fails to attach the worktree.
pub fn ensure_worktree_for_branch(
    root: &Path,
    repo_root: &Path,
    project_slug: &str,
    agent_id: &str,
    scope_key: &str,
    default_branch: &str,
) -> Result<WorktreeInfo, WorktreeError> {
    if let Err(err) = run_git(repo_root, &["rev-parse", "--git-dir"]) {
        return Err(WorktreeError::NotAGitRepo {
            path: repo_root.to_path_buf(),
            detail: err.to_string(),
        });
    }
    let clean_default = {
        let trimmed = default_branch.trim();
        if is_safe_default_branch(trimmed) {
            trimmed
        } else {
            "main"
        }
    };

    let loc = resolve_worktree_location(root, project_slug, agent_id, scope_key);
    if loc.path.exists()
        && let Ok(inside) = run_git(&loc.path, &["rev-parse", "--is-inside-work-tree"])
        && inside.trim() == "true"
    {
        link_shared_node_modules(repo_root, &loc.path);
        let current_branch = run_git(&loc.path, &["rev-parse", "--abbrev-ref", "HEAD"])
            .ok()
            .map(|b| b.trim().to_string())
            .filter(|b| !b.is_empty() && b != "HEAD")
            .unwrap_or(loc.branch);
        let (branch, rotated_from, dirty_warning) = maybe_rotate_merged_worktree(
            repo_root,
            &loc.path,
            project_slug,
            agent_id,
            scope_key,
            &current_branch,
            clean_default,
        );
        return Ok(WorktreeInfo {
            path: loc.path,
            branch,
            created: false,
            rotated_from,
            dirty_warning,
        });
    }

    if let Some(parent) = loc.path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| WorktreeError::Io {
            context: format!("create worktree parent '{}'", parent.display()),
            source,
        })?;
    }

    // Best-effort prune of stale worktree metadata and quiet fetch of origin/<default_branch>.
    let _ = run_git(repo_root, &["worktree", "prune"]);
    refresh_default_branch_ref(repo_root, clean_default);

    let ref_name = format!("refs/heads/{}", loc.branch);
    let branch_exists = run_git(repo_root, &["show-ref", "--verify", "--quiet", &ref_name]).is_ok();
    let path_str = loc.path.to_string_lossy().to_string();

    if branch_exists {
        run_git(repo_root, &["worktree", "add", &path_str, &loc.branch])?;
    } else {
        let base_ref = resolve_default_base_commit(repo_root, clean_default)
            .map_or_else(|| resolve_base_ref(repo_root), |(_, sha)| Ok(sha))?;
        run_git(
            repo_root,
            &["worktree", "add", "-b", &loc.branch, &path_str, &base_ref],
        )?;
    }

    link_shared_node_modules(repo_root, &loc.path);

    Ok(WorktreeInfo {
        path: loc.path,
        branch: loc.branch,
        created: true,
        rotated_from: None,
        dirty_warning: None,
    })
}

/// Provisions or reuses a deterministic isolated git worktree for `(project, agent, scope)`
/// using `"main"` as the default branch for merged-branch rotation.
///
/// # Errors
/// Returns [`WorktreeError`] if `repo_root` is not a git repo or git fails to attach the worktree.
pub fn ensure_worktree(
    root: &Path,
    repo_root: &Path,
    project_slug: &str,
    agent_id: &str,
    scope_key: &str,
) -> Result<WorktreeInfo, WorktreeError> {
    ensure_worktree_for_branch(root, repo_root, project_slug, agent_id, scope_key, "main")
}

/// Best-effort symlinks `<repo_root>/app/node_modules` into `<worktree>/app/node_modules`
/// when present in the base checkout and absent in the worktree so offline Expo typecheck
/// (`tsc --noEmit`) and web export (`expo export:web`) work immediately inside isolated worktrees.
///
/// Also ensures `app/node_modules` is excluded in the repository's local `.git/info/exclude`
/// when `.gitignore` only matches trailing-slash directories (`/node_modules/`), so the symlink
/// never dirties `git status` or blocks `cleanup_worktree_if_clean`.
fn link_shared_node_modules(repo_root: &Path, worktree_path: &Path) {
    #[cfg(unix)]
    {
        let src = repo_root.join("app").join("node_modules");
        let dst_parent = worktree_path.join("app");
        let dst = dst_parent.join("node_modules");
        if src.is_dir() && dst_parent.is_dir() {
            let linked = if dst.exists() || dst.symlink_metadata().is_ok() {
                dst.symlink_metadata()
                    .is_ok_and(|m| m.file_type().is_symlink())
            } else {
                std::os::unix::fs::symlink(&src, &dst).is_ok()
            };
            if linked
                && run_git(worktree_path, &["check-ignore", "-q", "app/node_modules"]).is_err()
                && let Some(common_dir) = resolve_git_common_dir(worktree_path)
            {
                let exclude_path = common_dir.join("info").join("exclude");
                let existing = std::fs::read_to_string(&exclude_path).unwrap_or_default();
                if !existing.lines().any(|l| l.trim() == "app/node_modules") {
                    if let Some(parent) = exclude_path.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    let prefix = if existing.is_empty() || existing.ends_with('\n') {
                        ""
                    } else {
                        "\n"
                    };
                    let updated = format!("{existing}{prefix}app/node_modules\n");
                    let _ = std::fs::write(&exclude_path, updated);
                }
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (repo_root, worktree_path);
    }
}

/// Returns the absolute shared `.git` common directory for a linked git worktree when it lives
/// outside `cwd` (e.g. `/repo/.git` for a worktree under `~/.local/share/bridge/worktrees/...`).
#[must_use]
pub fn resolve_git_common_dir(cwd: &Path) -> Option<PathBuf> {
    let raw = run_git(
        cwd,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .ok()?;
    let path = PathBuf::from(raw.trim());
    if path.as_os_str().is_empty() || !path.exists() {
        return None;
    }
    if path == cwd.join(".git") {
        return None;
    }
    Some(path)
}

/// Resolves canonical target directories for symlinked `node_modules` directories inside `cwd`
/// (root `node_modules`, `app/node_modules`, `web/node_modules`) that point outside `cwd`.
///
/// Used by `AgyDriver` in `WorktreeEdit` mode to pass `--add-dir` and read-only `read_file(...)`
/// rules so `npm run typecheck`, `tsc`, and `node --test` can execute binaries inside shared
/// `node_modules` symlinks without violating the OS terminal sandbox.
#[must_use]
pub fn resolve_symlinked_node_modules_dirs(cwd: &Path) -> Vec<PathBuf> {
    let canon_cwd = std::fs::canonicalize(cwd).ok();
    let mut out = Vec::new();
    for rel in ["node_modules", "app/node_modules", "web/node_modules"] {
        let candidate = cwd.join(rel);
        let Ok(meta) = std::fs::symlink_metadata(&candidate) else {
            continue;
        };
        if !meta.file_type().is_symlink() {
            continue;
        }
        let Ok(target) = std::fs::canonicalize(&candidate) else {
            continue;
        };
        if !target.is_dir() {
            continue;
        }
        if let Some(ref root) = canon_cwd
            && target.starts_with(root)
        {
            continue;
        }
        if !out.contains(&target) {
            out.push(target);
        }
    }
    out
}

/// Computes the isolated per-worktree Cargo target directory derived as a sibling tree of
/// `worktree_root`:
/// `<worktree_root>/../cargo-target/<project>/worktrees/<agent>/<scope>`.
///
/// Cargo target directories MUST NOT be shared across worktrees: Cargo hashes workspace-relative
/// path crates identically across checkouts and checks freshness by `mtime`, so a shared target
/// directory lets one worktree compile against (or silently pass tests with) another worktree's
/// crates and contend on `.cargo-build-lock`.
#[must_use]
pub fn resolve_worktree_cargo_target_dir(
    worktree_root: &Path,
    project_slug: &str,
    agent_id: &str,
    scope_key: &str,
) -> PathBuf {
    let safe_project = sanitize_segment(project_slug, 24, "project");
    let safe_agent = sanitize_segment(agent_id, 24, "agent");
    let safe_scope = sanitize_scope_slug(scope_key);
    let base = worktree_root.parent().unwrap_or(worktree_root);
    base.join("cargo-target")
        .join(safe_project)
        .join("worktrees")
        .join(safe_agent)
        .join(safe_scope)
}

/// Maps a Bridge-managed worktree path (`<worktree_root>/<project>/<agent>/<scope>`) to its
/// isolated per-worktree Cargo target directory
/// (`<worktree_root>/../cargo-target/<project>/worktrees/<agent>/<scope>`).
///
/// Returns `None` if `worktree_path` is not strictly 3 normal path segments beneath
/// `worktree_root` (preventing fallback to a shared directory or deletion of unmanaged paths).
#[must_use]
pub fn cargo_target_dir_for_worktree_path(
    worktree_root: &Path,
    worktree_path: &Path,
) -> Option<PathBuf> {
    let (root, rel) = worktree_path
        .strip_prefix(worktree_root)
        .ok()
        .map(|rel| (worktree_root.to_path_buf(), rel.to_path_buf()))
        .or_else(|| {
            let canon_root = std::fs::canonicalize(worktree_root).ok()?;
            let canon_path = std::fs::canonicalize(worktree_path).ok()?;
            let rel = canon_path.strip_prefix(&canon_root).ok()?.to_path_buf();
            Some((canon_root, rel))
        })?;
    let mut parts = Vec::with_capacity(3);
    for component in rel.components() {
        match component {
            Component::Normal(seg) => parts.push(seg),
            _ => return None,
        }
    }
    if parts.len() != 3 {
        return None;
    }
    let base = root.parent().unwrap_or(&root);
    Some(
        base.join("cargo-target")
            .join(parts[0])
            .join("worktrees")
            .join(parts[1])
            .join(parts[2]),
    )
}

/// Ensures the isolated per-worktree Cargo target directory exists when `repo_root` is a Cargo
/// workspace/crate (contains `Cargo.toml`) and `worktree_path` is a Bridge-managed worktree
/// beneath `worktree_root`. Returns `None` for non-Rust repositories, unmanaged paths, or if the
/// directory cannot be created.
#[must_use]
pub fn ensure_worktree_cargo_target_dir(
    worktree_root: &Path,
    repo_root: &Path,
    worktree_path: &Path,
) -> Option<PathBuf> {
    if !repo_root.join("Cargo.toml").is_file() {
        return None;
    }
    let dir = cargo_target_dir_for_worktree_path(worktree_root, worktree_path)?;
    std::fs::create_dir_all(&dir).ok()?;
    std::fs::canonicalize(&dir).ok().or(Some(dir))
}

fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
}

fn remove_worktree_cargo_target_dir(worktree_root: &Path, worktree_path: &Path) -> bool {
    let Some(target_dir) = cargo_target_dir_for_worktree_path(worktree_root, worktree_path) else {
        return false;
    };
    if !is_real_dir(&target_dir) {
        return false;
    }
    std::fs::remove_dir_all(&target_dir).is_ok()
}

/// Summary of an automatic idle/merged ephemeral worktree cleanup sweep.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PruneReport {
    /// Clean merged `pr-*`/`item-*` worktrees safely removed.
    pub pruned: usize,
    /// Per-worktree Cargo target directories removed (for pruned worktrees or orphaned ephemeral
    /// `pr-*`/`item-*` scopes).
    pub pruned_target_dirs: usize,
    /// Worktrees skipped because they had uncommitted or untracked changes.
    pub kept_dirty: usize,
    /// Worktrees skipped because `HEAD` was not yet merged into `origin/<default_branch>`.
    pub kept_unmerged: usize,
    /// Worktrees skipped because an active or queued turn owns their scope.
    pub kept_active: usize,
    /// Worktrees skipped because they were modified more recently than `min_idle_age`.
    pub kept_recent: usize,
    /// Persistent `ch-*`/`thread-*` worktrees left untouched.
    pub kept_persistent: usize,
}

fn is_ephemeral_scope_dir(name: &str) -> bool {
    name.starts_with("pr-") || name.starts_with("item-")
}

fn cargo_target_is_idle_enough(target_dir: &Path, min_idle_age: Duration) -> bool {
    if min_idle_age.is_zero() {
        return true;
    }
    let now = SystemTime::now();
    let candidates = [
        target_dir.to_path_buf(),
        target_dir.join(".rustc_info.json"),
        target_dir.join("debug"),
        target_dir.join("debug").join(".cargo-lock"),
        target_dir.join("debug").join(".cargo-build-lock"),
        target_dir.join("debug").join(".cargo-artifact-lock"),
        target_dir.join("debug").join("build"),
        target_dir.join("debug").join("incremental"),
        target_dir.join("release"),
        target_dir.join("release").join(".cargo-lock"),
        target_dir.join("release").join(".cargo-build-lock"),
        target_dir.join("release").join(".cargo-artifact-lock"),
        target_dir.join("release").join("build"),
        target_dir.join("tmp"),
    ];
    let latest_mtime = candidates
        .iter()
        .filter_map(|p| std::fs::metadata(p).ok()?.modified().ok())
        .max();
    match latest_mtime {
        Some(ts) => now
            .duration_since(ts)
            .is_ok_and(|elapsed| elapsed >= min_idle_age),
        None => false,
    }
}

fn prune_orphaned_ephemeral_cargo_targets(
    worktree_root: &Path,
    safe_project: &str,
    active_worktree_paths: &BTreeSet<PathBuf>,
    canon_active: &BTreeSet<PathBuf>,
    min_idle_age: Duration,
) -> usize {
    let canon_root =
        std::fs::canonicalize(worktree_root).unwrap_or_else(|_| worktree_root.to_path_buf());
    let base = canon_root.parent().unwrap_or(&canon_root);
    let targets_root = base
        .join("cargo-target")
        .join(safe_project)
        .join("worktrees");
    let Ok(agent_entries) = std::fs::read_dir(&targets_root) else {
        return 0;
    };
    let mut agent_dirs: Vec<PathBuf> = agent_entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| is_real_dir(p))
        .collect();
    agent_dirs.sort();

    let mut pruned = 0;
    for agent_dir in agent_dirs {
        let Some(agent_name) = agent_dir.file_name() else {
            continue;
        };
        let Ok(scope_entries) = std::fs::read_dir(&agent_dir) else {
            continue;
        };
        let mut scope_dirs: Vec<PathBuf> = scope_entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| is_real_dir(p))
            .collect();
        scope_dirs.sort();

        for target_dir in scope_dirs {
            let Some(scope_name) = target_dir.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !is_ephemeral_scope_dir(scope_name) {
                continue;
            }
            let wt_path = worktree_root
                .join(safe_project)
                .join(agent_name)
                .join(scope_name);
            let canon_wt = canon_root
                .join(safe_project)
                .join(agent_name)
                .join(scope_name);
            if wt_path.symlink_metadata().is_ok() || canon_wt.symlink_metadata().is_ok() {
                continue;
            }
            if active_worktree_paths.contains(&wt_path)
                || active_worktree_paths.contains(&canon_wt)
                || canon_active.contains(&wt_path)
                || canon_active.contains(&canon_wt)
            {
                continue;
            }
            if !cargo_target_is_idle_enough(&target_dir, min_idle_age) {
                continue;
            }
            if std::fs::remove_dir_all(&target_dir).is_ok() {
                pruned += 1;
            }
        }
    }
    pruned
}

fn worktree_is_idle_enough(wt_path: &Path, min_idle_age: Duration) -> bool {
    if min_idle_age.is_zero() {
        return true;
    }
    let now = SystemTime::now();
    let mut candidates = vec![wt_path.to_path_buf(), wt_path.join(".git")];
    if let Ok(git_dir_raw) = run_git(
        wt_path,
        &["rev-parse", "--path-format=absolute", "--git-dir"],
    ) {
        let git_dir = PathBuf::from(git_dir_raw.trim());
        if !git_dir.as_os_str().is_empty() {
            candidates.push(git_dir.join("index"));
            candidates.push(git_dir.join("HEAD"));
        }
    }
    let latest_mtime = candidates
        .iter()
        .filter_map(|p| std::fs::metadata(p).ok()?.modified().ok())
        .max();
    match latest_mtime {
        Some(ts) => now
            .duration_since(ts)
            .is_ok_and(|elapsed| elapsed >= min_idle_age),
        None => false,
    }
}

/// Safely prunes clean, idle, merged ephemeral (`pr-*` and `item-*`) worktrees for `project_slug`
/// under `worktree_root`.
///
/// Guarantees:
/// - Persistent `ch-*` and `thread-*` worktrees are never removed.
/// - Any path listed in `active_worktree_paths` is skipped.
/// - Any worktree modified within `min_idle_age` is skipped.
/// - Any worktree with uncommitted/untracked files (`git status --porcelain`) is skipped.
/// - Any worktree whose `HEAD` is not an ancestor of `origin/<default_branch>` (or `<default_branch>`)
///   is skipped so unmerged commits are never lost.
/// - Merged `bridge/*` branches are deleted strictly with `git branch -d` (never `-D`).
#[must_use]
pub fn prune_merged_ephemeral_worktrees(
    worktree_root: &Path,
    repo_root: &Path,
    project_slug: &str,
    default_branch: &str,
    active_worktree_paths: &BTreeSet<PathBuf>,
    min_idle_age: Duration,
) -> PruneReport {
    let mut report = PruneReport::default();
    let safe_project = sanitize_segment(project_slug, 24, "project");
    let canon_active: BTreeSet<PathBuf> = active_worktree_paths
        .iter()
        .map(|p| std::fs::canonicalize(p).unwrap_or_else(|_| p.clone()))
        .collect();
    let project_dir = worktree_root.join(&safe_project);

    if let Ok(agent_entries) = std::fs::read_dir(&project_dir) {
        let clean_default = {
            let trimmed = default_branch.trim();
            if is_safe_default_branch(trimmed) {
                trimmed
            } else {
                "main"
            }
        };

        refresh_default_branch_ref(repo_root, clean_default);
        if let Some((_, base_sha)) = resolve_default_base_commit(repo_root, clean_default) {
            let mut agent_dirs: Vec<PathBuf> = agent_entries
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            agent_dirs.sort();

            for agent_dir in agent_dirs {
                let Ok(scope_entries) = std::fs::read_dir(&agent_dir) else {
                    continue;
                };
                let mut scope_dirs: Vec<PathBuf> = scope_entries
                    .filter_map(Result::ok)
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect();
                scope_dirs.sort();

                for wt_path in scope_dirs {
                    prune_single_ephemeral_worktree(
                        worktree_root,
                        repo_root,
                        &wt_path,
                        &base_sha,
                        active_worktree_paths,
                        &canon_active,
                        min_idle_age,
                        &mut report,
                    );
                }
            }
        }
    }

    report.pruned_target_dirs += prune_orphaned_ephemeral_cargo_targets(
        worktree_root,
        &safe_project,
        active_worktree_paths,
        &canon_active,
        min_idle_age,
    );

    if report.pruned > 0 {
        let _ = run_git(repo_root, &["worktree", "prune"]);
    }

    report
}

#[allow(clippy::too_many_arguments)]
fn prune_single_ephemeral_worktree(
    worktree_root: &Path,
    repo_root: &Path,
    wt_path: &Path,
    base_sha: &str,
    active_worktree_paths: &BTreeSet<PathBuf>,
    canon_active: &BTreeSet<PathBuf>,
    min_idle_age: Duration,
    report: &mut PruneReport,
) {
    let Some(scope_name) = wt_path.file_name().and_then(|s| s.to_str()) else {
        return;
    };
    if !is_ephemeral_scope_dir(scope_name) {
        report.kept_persistent += 1;
        return;
    }
    let canon_wt = std::fs::canonicalize(wt_path).unwrap_or_else(|_| wt_path.to_path_buf());
    if canon_active.contains(&canon_wt) || active_worktree_paths.contains(wt_path) {
        report.kept_active += 1;
        return;
    }
    if !worktree_is_idle_enough(wt_path, min_idle_age) {
        report.kept_recent += 1;
        return;
    }
    if !wt_path.join(".git").exists() {
        return;
    }
    let Ok(porcelain) = run_git(wt_path, &["status", "--porcelain"]) else {
        report.kept_dirty += 1;
        return;
    };
    if !porcelain.trim().is_empty() {
        report.kept_dirty += 1;
        return;
    }
    let Ok(head_raw) = run_git(wt_path, &["rev-parse", "--verify", "--quiet", "HEAD"]) else {
        report.kept_unmerged += 1;
        return;
    };
    let head_sha = head_raw.trim();
    if run_git(
        repo_root,
        &["merge-base", "--is-ancestor", head_sha, base_sha],
    )
    .is_err()
    {
        report.kept_unmerged += 1;
        return;
    }

    // Remove any leftover local Cargo target directory first so `git worktree remove`
    // doesn't struggle over untracked build artifacts.
    let local_target = wt_path.join("target");
    if is_real_dir(&local_target) {
        let _ = std::fs::remove_dir_all(&local_target);
    }

    let target_dir = cargo_target_dir_for_worktree_path(worktree_root, wt_path);
    let had_target = target_dir.as_deref().is_some_and(is_real_dir);
    if matches!(cleanup_worktree_if_clean(worktree_root, wt_path), Ok(true)) {
        report.pruned += 1;
        if had_target && target_dir.as_deref().is_some_and(|p| !p.exists()) {
            report.pruned_target_dirs += 1;
        }
    }
}

/// Safely removes a Bridge-managed isolated worktree ONLY if it lives strictly inside `root`
/// and has zero uncommitted or untracked changes. Merged `bridge/*` branches are deleted with
/// `-d` (never `-D`) so unpushed/unmerged commits are never lost.
///
/// Returns `Ok(true)` when a clean worktree was removed, `Ok(false)` when skipped (unmanaged path,
/// already absent, or dirty).
///
/// # Errors
/// Returns [`WorktreeError`] if git fails unexpectedly while removing a clean worktree.
pub fn cleanup_worktree_if_clean(root: &Path, worktree_cwd: &Path) -> Result<bool, WorktreeError> {
    if !root.exists() || !worktree_cwd.exists() {
        return Ok(false);
    }
    let Ok(canon_root) = std::fs::canonicalize(root) else {
        return Ok(false);
    };
    let Ok(canon_cwd) = std::fs::canonicalize(worktree_cwd) else {
        return Ok(false);
    };
    if !canon_cwd.starts_with(&canon_root) || canon_cwd == canon_root {
        return Ok(false);
    }

    // Never discard uncommitted or untracked changes on reset.
    let porcelain = run_git(&canon_cwd, &["status", "--porcelain"])?;
    if !porcelain.trim().is_empty() {
        return Ok(false);
    }

    let common_dir = run_git(
        &canon_cwd,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?
    .trim()
    .to_string();
    let branch = run_git(&canon_cwd, &["rev-parse", "--abbrev-ref", "HEAD"])
        .ok()
        .map_or_default(|s| s.trim().to_string());

    let remove_out = Command::new("git")
        .arg("--git-dir")
        .arg(&common_dir)
        .args(["worktree", "remove"])
        .arg(&canon_cwd)
        .output()
        .map_err(|source| WorktreeError::Io {
            context: "spawn git worktree remove".to_string(),
            source,
        })?;
    if !remove_out.status.success() {
        let stderr = String::from_utf8_lossy(&remove_out.stderr)
            .trim()
            .to_string();
        return Err(WorktreeError::GitCommand {
            args: "worktree remove".to_string(),
            stderr,
        });
    }

    // Also remove this worktree's isolated Cargo target directory (best-effort) so disk space is
    // reclaimed immediately once the clean worktree is gone.
    let _ = remove_worktree_cargo_target_dir(&canon_root, &canon_cwd);

    // Delete the branch only if fully merged (`-d`, never `-D`).
    if branch.starts_with("bridge/") {
        let _ = Command::new("git")
            .arg("--git-dir")
            .arg(&common_dir)
            .args(["branch", "-d", &branch])
            .output();
    }

    Ok(true)
}
