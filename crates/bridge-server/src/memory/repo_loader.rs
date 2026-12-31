//! Trusted default-branch `.bridge/memory/**/*.md` loader and short-TTL commit-SHA cache.
//!
//! Security invariant (mirroring [`crate::skills`]): repository memories are read **exclusively**
//! from the project's trusted default branch (`refs/remotes/origin/<default_branch>`, falling back
//! to `refs/heads/<default_branch>`) via `git --no-replace-objects ls-tree` and `git cat-file`
//! pinned to one resolved commit SHA. Working-tree files, staged entries, symlinks (`120000`),
//! gitlinks (`160000`), and commits on any PR or feature branch are NEVER loaded.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::RwLock;
use std::time::{Duration, Instant};

use bridge_core::{
    MemorySource, ProjectMemory, RepoMemoryOverride, is_full_commit_sha, parse_memory_markdown,
};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tracing::debug;

use crate::item_diff::{is_safe_branch_name, refresh_base_ref_with_timeout};

const GIT_TIMEOUT: Duration = Duration::from_secs(15);
const MEMORY_REFRESH_TIMEOUT: Duration = Duration::from_secs(4);
/// Maximum raw bytes read from a single `.bridge/memory/**/*.md` blob (`64 KiB`).
pub const MAX_REPO_MEMORY_FILE_BYTES: usize = 64 * 1024;
/// Maximum number of `.bridge/memory/**/*.md` files loaded per project.
pub const MAX_REPO_MEMORY_FILES: usize = 200;
/// Maximum raw bytes read from `git ls-tree` output under `.bridge/memory`.
const MAX_LS_TREE_BYTES: usize = 1024 * 1024;
/// Short check TTL before re-running `git rev-parse` when `refresh_origin == false`.
pub(crate) const REPO_TIP_CHECK_TTL: Duration = Duration::from_secs(5);

/// Result of inspecting `.bridge/memory/**/*.md` on a project's trusted default branch.
#[derive(Debug, Clone, Default)]
pub struct RepoMemoriesOutcome {
    /// Human-readable trusted ref name (e.g. `"origin/main"` or `"main"`).
    pub repo_ref: Option<String>,
    /// Pinned 40-character commit SHA that was inspected.
    pub repo_commit_sha: Option<String>,
    /// Valid memories parsed from `.bridge/memory/**/*.md`.
    pub memories: Vec<ProjectMemory>,
    /// Non-fatal diagnostic when the default branch could not be inspected.
    pub error: Option<String>,
    /// Per-file non-fatal warnings for skipped, malformed, or duplicate repo memories.
    pub warnings: Vec<String>,
}

fn git_cmd(repo: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("--no-replace-objects")
        .arg("-C")
        .arg(repo)
        .args(["-c", "core.quotePath=false"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    cmd
}

async fn run_git_bounded(repo: &Path, args: &[&str], max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut cmd = git_cmd(repo);
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|err| format!("failed to spawn git: {err}"))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "git stdout missing".to_string())?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| "git stderr missing".to_string())?;

    let read_fut = async {
        let stderr_task = tokio::spawn(async move {
            let mut err_buf = Vec::new();
            let mut limited_err = (&mut stderr).take(64 * 1024);
            let _ = limited_err.read_to_end(&mut err_buf).await;
            err_buf
        });

        let mut out_buf = Vec::new();
        let mut limited = (&mut stdout).take((max_bytes + 1) as u64);
        let out_res = limited.read_to_end(&mut out_buf).await;
        if let Err(err) = out_res {
            let _ = child.kill().await;
            stderr_task.abort();
            return Err(format!("read git stdout: {err}"));
        }
        if out_buf.len() > max_bytes {
            let _ = child.kill().await;
            let _ = child.wait().await;
            stderr_task.abort();
            return Err(format!("git output exceeded {max_bytes} byte limit"));
        }
        let status = child
            .wait()
            .await
            .map_err(|err| format!("wait for git: {err}"))?;
        let err_buf = stderr_task.await.unwrap_or_default();
        if !status.success() {
            return Err(format!(
                "git {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&err_buf).trim()
            ));
        }
        Ok(out_buf)
    };

    tokio::time::timeout(GIT_TIMEOUT, read_fut)
        .await
        .map_err(|_| format!("git {} timed out", args.join(" ")))?
}

async fn resolve_trusted_default_commit(
    repo: &Path,
    default_branch: &str,
) -> Result<(String, String), String> {
    let remote_ref = format!("refs/remotes/origin/{default_branch}");
    let remote_spec = format!("{remote_ref}^{{commit}}");
    if let Ok(bytes) = run_git_bounded(
        repo,
        &["rev-parse", "--verify", "--quiet", &remote_spec],
        256,
    )
    .await
    {
        let sha = String::from_utf8_lossy(&bytes).trim().to_ascii_lowercase();
        if is_full_commit_sha(&sha) {
            return Ok((format!("origin/{default_branch}"), sha));
        }
    }

    let local_ref = format!("refs/heads/{default_branch}");
    let local_spec = format!("{local_ref}^{{commit}}");
    if let Ok(bytes) = run_git_bounded(
        repo,
        &["rev-parse", "--verify", "--quiet", &local_spec],
        256,
    )
    .await
    {
        let sha = String::from_utf8_lossy(&bytes).trim().to_ascii_lowercase();
        if is_full_commit_sha(&sha) {
            return Ok((default_branch.to_string(), sha));
        }
    }

    Err(format!(
        "default branch '{default_branch}' not found locally or on origin"
    ))
}

async fn resolve_commit_timestamp(repo: &Path, commit_sha: &str) -> String {
    match run_git_bounded(repo, &["show", "-s", "--format=%cI", commit_sha], 128).await {
        Ok(bytes) => String::from_utf8_lossy(&bytes).trim().to_string(),
        Err(_) => String::new(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TreeMemoryEntry {
    oid: String,
    path: String,
}

fn is_valid_memory_tree_path(path: &str) -> bool {
    if !path.starts_with(".bridge/memory/") {
        return false;
    }
    if path.chars().any(char::is_control) {
        return false;
    }
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() < 3 || parts.len() > 8 {
        return false;
    }
    if parts
        .iter()
        .any(|seg| seg.is_empty() || *seg == "." || *seg == "..")
    {
        return false;
    }
    parts.last().is_some_and(|file| {
        file.len() > 3
            && file
                .rsplit_once('.')
                .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("md"))
    })
}

fn parse_ls_tree_entries(raw: &[u8]) -> (Vec<TreeMemoryEntry>, bool) {
    let mut entries = Vec::new();
    for record in raw.split(|b| *b == 0) {
        if record.is_empty() {
            continue;
        }
        let Ok(text) = std::str::from_utf8(record) else {
            continue;
        };
        let Some((meta, path)) = text.split_once('\t') else {
            continue;
        };
        let mut meta_parts = meta.split_whitespace();
        let (Some(mode), Some(kind), Some(oid)) =
            (meta_parts.next(), meta_parts.next(), meta_parts.next())
        else {
            continue;
        };
        // Strictly allow regular file blobs (never symlinks `120000` or gitlinks `160000`).
        if kind != "blob" || (mode != "100644" && mode != "100755") {
            continue;
        }
        if !is_full_commit_sha(oid) || !is_valid_memory_tree_path(path) {
            continue;
        }
        entries.push(TreeMemoryEntry {
            oid: oid.to_ascii_lowercase(),
            path: path.to_string(),
        });
    }
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    let truncated = entries.len() > MAX_REPO_MEMORY_FILES;
    entries.truncate(MAX_REPO_MEMORY_FILES);
    (entries, truncated)
}

async fn load_single_repo_memory(
    repo: &Path,
    project_slug: &str,
    commit_ts: &str,
    entry: TreeMemoryEntry,
) -> Result<ProjectMemory, String> {
    let size_bytes = run_git_bounded(repo, &["cat-file", "-s", &entry.oid], 64)
        .await
        .map_err(|err| {
            debug!(path = %entry.path, error = %err, "skipping unreadable repo memory size");
            format!("unreadable blob size ({err})")
        })?;
    let blob_size = String::from_utf8_lossy(&size_bytes)
        .trim()
        .parse::<usize>()
        .map_err(|_| {
            debug!(path = %entry.path, "skipping repo memory with invalid size");
            "invalid blob size".to_string()
        })?;
    if blob_size > MAX_REPO_MEMORY_FILE_BYTES {
        debug!(
            path = %entry.path,
            blob_size,
            limit = MAX_REPO_MEMORY_FILE_BYTES,
            "skipping oversized repo memory blob"
        );
        return Err(format!(
            "exceeds {MAX_REPO_MEMORY_FILE_BYTES}-byte limit ({blob_size} bytes)"
        ));
    }

    let blob_bytes = run_git_bounded(
        repo,
        &["cat-file", "blob", &entry.oid],
        MAX_REPO_MEMORY_FILE_BYTES,
    )
    .await
    .map_err(|err| {
        debug!(path = %entry.path, error = %err, "skipping unreadable repo memory blob");
        format!("unreadable blob ({err})")
    })?;
    let raw_text = String::from_utf8(blob_bytes).map_err(|_| {
        debug!(path = %entry.path, "skipping non-UTF-8 repo memory blob");
        "not valid UTF-8".to_string()
    })?;

    let doc = parse_memory_markdown(&raw_text, Some(&entry.path)).map_err(|err| {
        debug!(path = %entry.path, error = %err, "skipping invalid repo memory markdown");
        format!("invalid memory markdown ({err})")
    })?;

    let clean_project = project_slug.trim().to_ascii_lowercase();
    let id = format!("repo:{clean_project}:{}", doc.slug);
    let author_id = doc
        .author_id
        .filter(|a| !a.trim().is_empty())
        .unwrap_or_else(|| "repo".to_string());

    Ok(ProjectMemory {
        id,
        project_slug: clean_project,
        slug: doc.slug,
        title: doc.title,
        body: doc.body,
        recall: doc.recall,
        kind: doc.kind,
        concepts: doc.concepts,
        triggers: doc.triggers,
        scope: doc.scope,
        priority: doc.priority,
        source: MemorySource::Repo,
        repo_path: Some(entry.path),
        author_id,
        confidence: doc.confidence,
        links: doc.links,
        meta: doc.meta,
        content_hash: doc.content_hash,
        recall_count: 0,
        last_recalled_at: None,
        embedded: false,
        created_at: commit_ts.to_string(),
        updated_at: commit_ts.to_string(),
    })
}

/// Loads `.bridge/memory/**/*.md` strictly from `repo`'s trusted default branch.
pub async fn load_trusted_repo_memories(
    repo: &Path,
    project_slug: &str,
    default_branch: &str,
    refresh_origin: bool,
) -> RepoMemoriesOutcome {
    let clean_branch = default_branch.trim();
    if !is_safe_branch_name(clean_branch) {
        return RepoMemoriesOutcome {
            error: Some(format!("invalid default_branch '{clean_branch}'")),
            ..RepoMemoriesOutcome::default()
        };
    }

    if refresh_origin {
        refresh_base_ref_with_timeout(repo, clean_branch, MEMORY_REFRESH_TIMEOUT).await;
    }

    let (repo_ref, commit_sha) = match resolve_trusted_default_commit(repo, clean_branch).await {
        Ok(pair) => pair,
        Err(err) => {
            return RepoMemoriesOutcome {
                error: Some(err),
                ..RepoMemoriesOutcome::default()
            };
        }
    };

    load_memories_at_commit(repo, project_slug, repo_ref, commit_sha).await
}

async fn load_memories_at_commit(
    repo: &Path,
    project_slug: &str,
    repo_ref: String,
    commit_sha: String,
) -> RepoMemoriesOutcome {
    let tree_bytes = match run_git_bounded(
        repo,
        &[
            "ls-tree",
            "-r",
            "-z",
            "--full-tree",
            &commit_sha,
            "--",
            ".bridge/memory",
        ],
        MAX_LS_TREE_BYTES,
    )
    .await
    {
        Ok(bytes) => bytes,
        Err(err) => {
            return RepoMemoriesOutcome {
                repo_ref: Some(repo_ref),
                repo_commit_sha: Some(commit_sha),
                error: Some(err),
                ..RepoMemoriesOutcome::default()
            };
        }
    };

    let (entries, truncated) = parse_ls_tree_entries(&tree_bytes);
    let mut warnings = Vec::new();
    if truncated {
        warnings.push(format!(
            ".bridge/memory exceeded the {MAX_REPO_MEMORY_FILES}-file cap; extra files were skipped"
        ));
    }

    if entries.is_empty() {
        return RepoMemoriesOutcome {
            repo_ref: Some(repo_ref),
            repo_commit_sha: Some(commit_sha),
            memories: Vec::new(),
            error: None,
            warnings,
        };
    }

    let commit_ts = resolve_commit_timestamp(repo, &commit_sha).await;
    let mut memories = Vec::with_capacity(entries.len());
    let mut seen_slugs: BTreeMap<String, String> = BTreeMap::new();

    for entry in entries {
        let entry_path = entry.path.clone();
        match load_single_repo_memory(repo, project_slug, &commit_ts, entry).await {
            Ok(memory) => {
                if let Some(prev_path) = seen_slugs.get(&memory.slug) {
                    warnings.push(format!(
                        "{entry_path}: duplicate repo memory slug '{}' (keeping {prev_path})",
                        memory.slug
                    ));
                    continue;
                }
                seen_slugs.insert(memory.slug.clone(), entry_path);
                memories.push(memory);
            }
            Err(reason) => {
                warnings.push(format!("{entry_path}: {reason}"));
            }
        }
    }

    RepoMemoriesOutcome {
        repo_ref: Some(repo_ref),
        repo_commit_sha: Some(commit_sha),
        memories,
        error: None,
        warnings,
    }
}

/// Applies admin `SQLite` overrides (`recall_mode` / `priority`) to repository-sourced memories.
pub fn apply_repo_memory_overrides(
    memories: &mut [ProjectMemory],
    overrides: &[RepoMemoryOverride],
) {
    if overrides.is_empty() || memories.is_empty() {
        return;
    }
    let by_path: BTreeMap<&str, &RepoMemoryOverride> = overrides
        .iter()
        .map(|ov| (ov.repo_path.trim(), ov))
        .collect();
    for memory in memories {
        let Some(repo_path) = memory.repo_path.as_deref().map(str::trim) else {
            continue;
        };
        if let Some(ov) = by_path.get(repo_path) {
            if let Some(recall) = ov.recall_mode {
                memory.recall = recall;
            }
            if let Some(priority) = ov.priority {
                memory.priority = priority;
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct RepoCacheKey {
    project_slug: String,
    repo_root: PathBuf,
    default_branch: String,
}

#[derive(Debug, Clone)]
struct CachedRepoMemories {
    commit_sha: String,
    checked_at: Instant,
    outcome: RepoMemoriesOutcome,
}

/// Commit-SHA keyed cache for `.bridge/memory/**/*.md` so hot recalls avoid shelling out to `git`.
#[derive(Debug, Default)]
pub struct RepoMemoryCache {
    entries: RwLock<HashMap<RepoCacheKey, CachedRepoMemories>>,
}

impl RepoMemoryCache {
    /// Creates an empty [`RepoMemoryCache`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Loads trusted repo memories using the commit-SHA cache when unchanged.
    pub async fn load(
        &self,
        repo: &Path,
        project_slug: &str,
        default_branch: &str,
        refresh_origin: bool,
    ) -> RepoMemoriesOutcome {
        self.load_inner(repo, project_slug, default_branch, refresh_origin, false)
            .await
            .0
    }

    /// Loads trusted repo memories and reports whether the resolved default-branch commit SHA
    /// changed relative to any previously cached entry for the same `(project, repo, branch)`.
    pub(crate) async fn load_with_change_flag(
        &self,
        repo: &Path,
        project_slug: &str,
        default_branch: &str,
        refresh_origin: bool,
    ) -> (RepoMemoriesOutcome, bool) {
        self.load_inner(repo, project_slug, default_branch, refresh_origin, false)
            .await
    }

    /// Forces a live tip-SHA check (`git rev-parse`) even if the entry's local TTL has not
    /// elapsed yet, still reusing parsed `.bridge/memory/` entries when the SHA is unchanged.
    pub(crate) async fn load_checking_tip(
        &self,
        repo: &Path,
        project_slug: &str,
        default_branch: &str,
        refresh_origin: bool,
    ) -> (RepoMemoriesOutcome, bool) {
        self.load_inner(repo, project_slug, default_branch, refresh_origin, true)
            .await
    }

    async fn load_inner(
        &self,
        repo: &Path,
        project_slug: &str,
        default_branch: &str,
        refresh_origin: bool,
        force_tip_check: bool,
    ) -> (RepoMemoriesOutcome, bool) {
        let clean_branch = default_branch.trim();
        if !is_safe_branch_name(clean_branch) {
            return (
                RepoMemoriesOutcome {
                    error: Some(format!("invalid default_branch '{clean_branch}'")),
                    ..RepoMemoriesOutcome::default()
                },
                false,
            );
        }

        let key = RepoCacheKey {
            project_slug: project_slug.trim().to_ascii_lowercase(),
            repo_root: repo.to_path_buf(),
            default_branch: clean_branch.to_string(),
        };

        if !refresh_origin
            && !force_tip_check
            && let Ok(guard) = self.entries.read()
            && let Some(cached) = guard.get(&key)
            && cached.checked_at.elapsed() <= REPO_TIP_CHECK_TTL
        {
            return (cached.outcome.clone(), false);
        }

        if refresh_origin {
            refresh_base_ref_with_timeout(repo, clean_branch, MEMORY_REFRESH_TIMEOUT).await;
        }

        let (repo_ref, commit_sha) = match resolve_trusted_default_commit(repo, clean_branch).await
        {
            Ok(pair) => pair,
            Err(err) => {
                return (
                    RepoMemoriesOutcome {
                        error: Some(err),
                        ..RepoMemoriesOutcome::default()
                    },
                    false,
                );
            }
        };

        let mut sha_changed = false;
        if let Ok(mut guard) = self.entries.write()
            && let Some(cached) = guard.get_mut(&key)
        {
            if cached.commit_sha == commit_sha {
                cached.checked_at = Instant::now();
                return (cached.outcome.clone(), false);
            }
            sha_changed = true;
        }

        let outcome =
            load_memories_at_commit(repo, project_slug, repo_ref, commit_sha.clone()).await;
        if outcome.error.is_none()
            && let Ok(mut guard) = self.entries.write()
        {
            if guard
                .get(&key)
                .is_some_and(|prev| prev.commit_sha != commit_sha)
            {
                sha_changed = true;
            }
            guard.insert(
                key,
                CachedRepoMemories {
                    commit_sha,
                    checked_at: Instant::now(),
                    outcome: outcome.clone(),
                },
            );
        }
        (outcome, sha_changed)
    }

    /// Invalidates all cached repo-memory snapshots for `project_slug`.
    pub fn invalidate_project(&self, project_slug: &str) {
        let slug = project_slug.trim().to_ascii_lowercase();
        if let Ok(mut guard) = self.entries.write() {
            guard.retain(|k, _| k.project_slug != slug);
        }
    }
}
