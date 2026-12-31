//! Hub-side runner for `bridge_verify` verification runs.
//!
//! One job = one commit + the admin-defined suites requested for it. Each suite acquires a
//! [`crate::build_lease::BuildLeaseGuard`] from the Hub's priority build-lease pool so
//! verification coordinates CPU capacity fairly with agent builds. Each job:
//! 1. makes sure the exact commit exists locally (`git fetch origin <sha>` if missing);
//! 2. checks it out in a throwaway **detached** worktree under the system temp dir;
//! 3. records a suite as `skipped` when it has `paths` filters and the commit changes nothing
//!    matching them against the default branch; otherwise provides `node_modules` for its
//!    `npm_dirs` from a manifest-keyed hub cache and symlinks its `link_paths` from the main
//!    checkout;
//! 4. runs each suite's argv directly (no shell) with a cleared environment, in its own process
//!    group, under a timeout (the whole group is killed on timeout);
//! 5. publishes the live output tail every 2s while a suite runs (as `verification_updated`
//!    events on the still-`running` run), then records state, exit code, duration and the
//!    final bounded combined log tail;
//! 6. removes the worktree.
//!
//! This is **not a sandbox**: the code under test runs as the hub user. The guarantees are that
//! *what* runs is fixed by a human admin (never read from the commit), that the environment does
//! not leak hub secrets via env vars, and that the result is pinned to an exact SHA.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bridge_core::{
    AcquireBuildLeaseRequest, BridgeStore, BuildPriority, MAX_VERIFY_TIMEOUT_SECS,
    UpdateVerificationRun, VERIFY_LOG_TAIL_BYTES, VerificationRun, VerificationState, VerifySuite,
    is_full_commit_sha, tail_utf8,
};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tracing::{info, warn};

use crate::build_lease::BuildLeaseService;

/// How often new output of a running suite is published as a live log snapshot.
const LIVE_LOG_INTERVAL: Duration = Duration::from_secs(2);
/// Grace period for output readers to drain after the suite process exits or is killed.
const DRAIN_GRACE: Duration = Duration::from_secs(5);
/// Upper bound for the git plumbing commands (fetch/worktree) run around a job.
const GIT_TIMEOUT: Duration = Duration::from_secs(300);
/// Host environment variables passed through to suites (everything else is cleared).
pub(crate) const PASSTHROUGH_ENV: [&str; 9] = [
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "TMPDIR",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "DEVELOPER_DIR",
];

/// A scheduled verification job for one commit.
pub(crate) struct VerifyJob {
    pub store: Arc<dyn BridgeStore>,
    pub project_slug: String,
    pub priority: BuildPriority,
    pub build_leases: Arc<BuildLeaseService>,
    pub repo_dir: PathBuf,
    pub sha: String,
    /// Default branch that path filters are evaluated against.
    pub base_branch: String,
    /// Root of the hub's dependency cache.
    pub cache_dir: PathBuf,
    pub runs: Vec<(VerificationRun, VerifySuite)>,
}

/// Build-lease execution bounds applied to a spawned verification suite process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SuiteLeaseExec {
    pub granted_units: usize,
    pub nice_level: i32,
}

/// Sizes build-lease units based on a verification suite's executable command.
#[must_use]
pub(crate) fn units_for_suite_command(command: &[String]) -> usize {
    let Some(program) = command.first() else {
        return 2;
    };
    let bin = Path::new(program)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(program)
        .to_ascii_lowercase();
    match bin.as_str() {
        "xcodebuild" | "swift" | "cargo" | "rustc" | "clang" | "clang++" | "gcc" | "g++"
        | "cmake" | "ninja" | "make" | "bazel" | "gradle" => 4,
        _ => 2,
    }
}

/// Terminal outcome of one suite execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SuiteOutcome {
    pub state: VerificationState,
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    pub log: String,
}

/// Runs `job` to completion, acquiring a Hub build lease per executed suite. Never panics; every
/// run in the job ends in a terminal state.
pub(crate) async fn run_job(job: VerifyJob) {
    let Some((first, _)) = job.runs.first() else {
        return;
    };
    if !is_full_commit_sha(&job.sha) {
        finish_all(&job, "invalid commit sha").await;
        return;
    }
    let worktree = std::env::temp_dir().join(format!("bridge-verify-{}", first.id));
    info!(sha = %job.sha, runs = job.runs.len(), path = %worktree.display(), "verification job starting");
    match prepare_worktree(&job.repo_dir, &job.sha, &worktree).await {
        Ok(()) => {
            let changed = if job.runs.iter().any(|(_, suite)| !suite.paths.is_empty()) {
                changed_paths(&job.repo_dir, &job.base_branch, &job.sha).await
            } else {
                None
            };
            for (run, suite) in &job.runs {
                if changed.as_deref().is_some_and(|c| !suite.applies_to(c)) {
                    skip_run(job.store.as_ref(), run, suite).await;
                } else {
                    run_one(&job, &worktree, run, suite).await;
                }
            }
        }
        Err(message) => finish_all(&job, &message).await,
    }
    cleanup_worktree(&job.repo_dir, &worktree).await;
    info!(sha = %job.sha, "verification job finished");
}

async fn skip_run(store: &dyn BridgeStore, run: &VerificationRun, suite: &VerifySuite) {
    let update = UpdateVerificationRun {
        state: VerificationState::Skipped,
        log_tail: Some(suite.skip_note()),
        ..UpdateVerificationRun::default()
    };
    if let Err(err) = store.update_verification_run(&run.id, update).await {
        warn!(run = %run.id, error = %err, "failed to record skipped verification run");
    }
}

async fn run_one(job: &VerifyJob, worktree: &Path, run: &VerificationRun, suite: &VerifySuite) {
    let store = job.store.as_ref();
    let lease_guard = match job
        .build_leases
        .acquire_blocking(AcquireBuildLeaseRequest {
            project_slug: job.project_slug.clone(),
            holder: "hub-verify".to_string(),
            label: format!("verify: {}", suite.name),
            units: Some(units_for_suite_command(&suite.command)),
            priority: Some(job.priority),
            pid: Some(std::process::id()),
            ttl_secs: None,
        })
        .await
    {
        Ok(guard) => guard,
        Err(err) => {
            let update = UpdateVerificationRun {
                state: VerificationState::Error,
                log_tail: Some(format!("[bridge] failed to acquire build lease: {err}")),
                ..UpdateVerificationRun::default()
            };
            if let Err(rec_err) = store.update_verification_run(&run.id, update).await {
                warn!(run = %run.id, error = %rec_err, "failed to record verification lease error");
            }
            return;
        }
    };
    let exec_lease = SuiteLeaseExec {
        granted_units: lease_guard.granted_units(),
        nice_level: lease_guard.nice_level(),
    };
    let running = UpdateVerificationRun {
        state: VerificationState::Running,
        ..UpdateVerificationRun::default()
    };
    if let Err(err) = store.update_verification_run(&run.id, running).await {
        warn!(run = %run.id, error = %err, "failed to mark verification run as running");
        return;
    }
    let mut prefix = String::new();
    let mut failed_install = None;
    for dir in &suite.npm_dirs {
        let modules = NodeModules {
            cache_dir: &job.cache_dir,
            worktree,
            dir,
            staging_tag: &run.id,
            install_command: &NPM_INSTALL,
            lease: Some(exec_lease),
        };
        match modules.provide(suite).await {
            Ok(note) => prefix.push_str(&note),
            Err(outcome) => {
                failed_install = Some(outcome);
                break;
            }
        }
    }
    let outcome = if let Some(outcome) = failed_install {
        outcome
    } else {
        prefix.push_str(&link_paths(&job.repo_dir, worktree, &suite.link_paths).await);
        let live = LiveLog {
            store,
            run_id: &run.id,
            prefix: &prefix,
        };
        execute_suite_with_lease(worktree, suite, Some(&live), Some(exec_lease)).await
    };
    drop(lease_guard);
    let update = UpdateVerificationRun {
        state: outcome.state,
        exit_code: outcome.exit_code,
        duration_ms: Some(outcome.duration_ms),
        log_tail: Some(format!("{prefix}{}", outcome.log)),
    };
    if let Err(err) = store.update_verification_run(&run.id, update).await {
        warn!(run = %run.id, error = %err, "failed to record verification outcome");
    }
}

/// Marks every still-open run of `job` as errored with `message`.
async fn finish_all(job: &VerifyJob, message: &str) {
    for (run, _) in &job.runs {
        let update = UpdateVerificationRun {
            state: VerificationState::Error,
            log_tail: Some(message.to_string()),
            ..UpdateVerificationRun::default()
        };
        if let Err(err) = job.store.update_verification_run(&run.id, update).await {
            warn!(run = %run.id, error = %err, "failed to mark verification run as errored");
        }
    }
}

/// Runs `git -C <repo> <args>` with a timeout, returning combined output on failure.
async fn git(repo: &Path, args: &[&str]) -> Result<(), String> {
    git_stdout(repo, args).await.map(drop)
}

/// Files `sha` changes relative to its merge base with the default branch. `None` means "unknown,
/// run everything": the base can't be resolved or refreshed, or `sha` is already on it.
///
/// With an `origin` remote the tracking ref is refetched first, so a locally rewritten ref can't
/// be used to hide changes from a path filter.
async fn changed_paths(repo: &Path, base_branch: &str, sha: &str) -> Option<Vec<String>> {
    match diff_against_base(repo, base_branch, sha).await {
        Ok(changed) => changed,
        Err(err) => {
            warn!(%sha, base = %base_branch, error = %err, "path filters unavailable; running every suite");
            None
        }
    }
}

/// Resolves the full 40-char commit SHA at the tip of `base_branch` (refreshing
/// `origin/<base_branch>` first when an `origin` remote exists).
pub(crate) async fn resolve_default_branch_sha(
    repo: &Path,
    base_branch: &str,
) -> Result<String, String> {
    let base_ref = if git(repo, &["remote", "get-url", "origin"]).await.is_ok() {
        let tracking = format!("refs/remotes/origin/{base_branch}");
        let refspec = format!("+refs/heads/{base_branch}:{tracking}");
        git(repo, &["fetch", "--no-tags", "--quiet", "origin", &refspec]).await?;
        tracking
    } else {
        format!("refs/heads/{base_branch}")
    };
    let commit_ref = format!("{base_ref}^{{commit}}");
    let sha = git_stdout(repo, &["rev-parse", "--verify", &commit_ref]).await?;
    let trimmed = sha.trim().to_ascii_lowercase();
    if !is_full_commit_sha(&trimmed) {
        return Err(format!(
            "resolved invalid commit SHA '{trimmed}' for {base_ref}"
        ));
    }
    Ok(trimmed)
}

async fn diff_against_base(
    repo: &Path,
    base_branch: &str,
    sha: &str,
) -> Result<Option<Vec<String>>, String> {
    let base_ref = if git(repo, &["remote", "get-url", "origin"]).await.is_ok() {
        let tracking = format!("refs/remotes/origin/{base_branch}");
        let refspec = format!("+refs/heads/{base_branch}:{tracking}");
        git(repo, &["fetch", "--no-tags", "--quiet", "origin", &refspec]).await?;
        tracking
    } else {
        format!("refs/heads/{base_branch}")
    };
    let merge_base = git_stdout(repo, &["merge-base", &base_ref, sha]).await?;
    let merge_base = merge_base.trim();
    if merge_base.eq_ignore_ascii_case(sha) {
        return Ok(None);
    }
    let diff = git_stdout(
        repo,
        &["diff", "--name-only", "--no-renames", "-z", merge_base, sha],
    )
    .await?;
    Ok(Some(
        diff.split('\0')
            .filter(|p| !p.is_empty())
            .map(ToString::to_string)
            .collect(),
    ))
}

/// Like [`git`], returning stdout on success.
async fn git_stdout(repo: &Path, args: &[&str]) -> Result<String, String> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(GIT_TIMEOUT, cmd.output())
        .await
        .map_err(|_| format!("git {} timed out", args.join(" ")))?
        .map_err(|err| format!("failed to run git: {err}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(format!(
            "git {} failed: {}{}",
            args.join(" "),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ))
    }
}

pub(crate) async fn prepare_worktree(
    repo: &Path,
    sha: &str,
    worktree: &Path,
) -> Result<(), String> {
    let commit = format!("{sha}^{{commit}}");
    if git(repo, &["cat-file", "-e", &commit]).await.is_err() {
        git(repo, &["fetch", "--no-tags", "--quiet", "origin", sha])
            .await
            .map_err(|err| {
                format!("commit {sha} is not available locally and fetch failed: {err}")
            })?;
        git(repo, &["cat-file", "-e", &commit])
            .await
            .map_err(|_| format!("commit {sha} not found after fetch"))?;
    }
    let path = worktree.to_string_lossy();
    git(
        repo,
        &["worktree", "add", "--detach", "--quiet", path.as_ref(), sha],
    )
    .await
    .map_err(|err| format!("could not create verification worktree: {err}"))
}

pub(crate) async fn cleanup_worktree(repo: &Path, worktree: &Path) {
    let path = worktree.to_string_lossy();
    if let Err(err) = git(repo, &["worktree", "remove", "--force", path.as_ref()]).await {
        warn!(path = %path, error = %err, "failed to remove verification worktree");
        if tokio::fs::try_exists(worktree).await.unwrap_or(false) {
            let _ = tokio::fs::remove_dir_all(worktree).await;
        }
    }
    let _ = git(repo, &["worktree", "prune"]).await;
}

/// Symlinks each relative `paths` entry from the main checkout into the worktree when the source
/// exists and the destination does not. Returns a log prefix describing anything skipped.
async fn link_paths(repo: &Path, worktree: &Path, paths: &[String]) -> String {
    let mut notes: Vec<String> = Vec::new();
    for rel in paths {
        let src = repo.join(rel);
        let dst = worktree.join(rel);
        if !tokio::fs::try_exists(&src).await.unwrap_or(false) {
            notes.push(format!(
                "[bridge] link_paths: {rel} does not exist in the main checkout; skipped\n"
            ));
            continue;
        }
        if tokio::fs::symlink_metadata(&dst).await.is_ok() {
            continue;
        }
        if let Some(parent) = dst.parent()
            && let Err(err) = tokio::fs::create_dir_all(parent).await
        {
            notes.push(format!("[bridge] link_paths: {rel}: {err}\n"));
            continue;
        }
        if let Err(err) = symlink(&src, &dst).await {
            notes.push(format!("[bridge] link_paths: {rel}: {err}\n"));
        }
    }
    notes.concat()
}

#[cfg(unix)]
async fn symlink(src: &Path, dst: &Path) -> std::io::Result<()> {
    tokio::fs::symlink(src, dst).await
}

#[cfg(not(unix))]
async fn symlink(_src: &Path, _dst: &Path) -> std::io::Result<()> {
    Err(std::io::Error::other(
        "symlinks are only supported on unix hubs",
    ))
}

const NPM_INSTALL: [&str; 5] = ["npm", "ci", "--ignore-scripts", "--no-audit", "--no-fund"];
/// Cached `node_modules` trees kept (most recently used first).
const NPM_CACHE_KEEP: usize = 5;
const CACHE_STAMP: &str = ".last-used";
/// The files that determine an install; together they key the cache.
const NPM_MANIFESTS: [&str; 2] = ["package.json", "package-lock.json"];
const STAGING_PREFIX: &str = ".staging-";
const TRASH_PREFIX: &str = ".trash-";
/// Age at which a staging directory must be a leftover: no install can run this long. Younger
/// ones may belong to another hub process sharing the cache.
const STAGING_MAX_AGE: Duration = Duration::from_secs(2 * MAX_VERIFY_TIMEOUT_SECS);

/// The hub's default dependency cache root (`~/.cache/bridge/verify`).
pub(crate) fn default_cache_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map_or_else(std::env::temp_dir, |home| {
            PathBuf::from(home).join(".cache")
        })
        .join("bridge")
        .join("verify")
}

/// One `npm_dirs` entry to provide in a verification worktree.
struct NodeModules<'a> {
    cache_dir: &'a Path,
    worktree: &'a Path,
    dir: &'a str,
    /// Makes the staging directory unique.
    staging_tag: &'a str,
    install_command: &'a [&'a str],
    lease: Option<SuiteLeaseExec>,
}

fn install_error(started: Instant, message: &str) -> SuiteOutcome {
    SuiteOutcome {
        state: VerificationState::Error,
        exit_code: None,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        log: format!("[bridge] node_modules: {message}\n"),
    }
}

impl NodeModules<'_> {
    /// Symlinks `<dir>/node_modules` to the cache entry for the commit's manifests, installing it
    /// first on a miss. Install scripts are disabled so the shared tree holds only package files.
    /// Returns a log note, or the outcome to record for the run.
    async fn provide(&self, suite: &VerifySuite) -> Result<String, SuiteOutcome> {
        let started = Instant::now();
        let dir = self.dir;
        let fail = |message: String| install_error(started, &format!("{dir}: {message}"));
        let source = self.worktree.join(dir);
        // A commit may turn the directory into a symlink; never write outside the worktree.
        let root = tokio::fs::canonicalize(self.worktree)
            .await
            .map_err(|err| fail(err.to_string()))?;
        let real = tokio::fs::canonicalize(&source)
            .await
            .map_err(|err| fail(err.to_string()))?;
        if !real.starts_with(&root) {
            return Err(fail("directory resolves outside the worktree".to_string()));
        }
        // Keyed on both files, so a package.json that drifted from its lockfile misses the cache
        // and fails in `npm ci`.
        let mut hasher = Sha256::new();
        for name in NPM_MANIFESTS {
            let path = source.join(name);
            let meta = tokio::fs::symlink_metadata(&path).await;
            if !meta.is_ok_and(|m| m.is_file()) {
                return Err(fail(format!("{name} is missing or not a regular file")));
            }
            let bytes = tokio::fs::read(&path)
                .await
                .map_err(|err| fail(err.to_string()))?;
            hasher.update((bytes.len() as u64).to_le_bytes());
            hasher.update(&bytes);
        }
        let hash = hex::encode(hasher.finalize());
        let npm_root = self.cache_dir.join("npm");
        let entry = npm_root.join(&hash);
        let cached = entry.join("node_modules");
        let hit = tokio::fs::try_exists(&cached).await.unwrap_or(false);
        if !hit {
            let staging = npm_root.join(format!("{STAGING_PREFIX}{}", self.staging_tag));
            let installed = self.install(suite, &source, &staging).await;
            let stored = match installed {
                Ok(()) => tokio::fs::rename(&staging, &entry)
                    .await
                    .map_err(|err| fail(format!("could not store cache entry: {err}"))),
                Err(outcome) => Err(outcome),
            };
            let _ = tokio::fs::remove_dir_all(&staging).await;
            // Another writer winning the rename is fine as long as the entry is there.
            if !tokio::fs::try_exists(&cached).await.unwrap_or(false) {
                stored?;
            }
        }
        let _ = tokio::fs::write(entry.join(CACHE_STAMP), b"").await;
        // Suites of one job share the worktree, so an earlier one may have left a link here.
        let link = source.join("node_modules");
        if tokio::fs::symlink_metadata(&link)
            .await
            .is_ok_and(|m| m.is_symlink())
        {
            tokio::fs::remove_file(&link)
                .await
                .map_err(|err| fail(format!("could not replace node_modules link: {err}")))?;
        }
        symlink(&cached, &link)
            .await
            .map_err(|err| fail(format!("could not link cached node_modules: {err}")))?;
        prune_cache(&npm_root, NPM_CACHE_KEEP, STAGING_MAX_AGE).await;
        Ok(format!(
            "[bridge] node_modules for {dir}: {} (key {})\n",
            if hit { "cache hit" } else { "installed" },
            &hash[..12]
        ))
    }

    async fn install(
        &self,
        suite: &VerifySuite,
        source: &Path,
        staging: &Path,
    ) -> Result<(), SuiteOutcome> {
        let io = |err: std::io::Error| install_error(Instant::now(), &format!("npm cache: {err}"));
        tokio::fs::create_dir_all(staging).await.map_err(io)?;
        for name in NPM_MANIFESTS {
            tokio::fs::copy(source.join(name), staging.join(name))
                .await
                .map_err(io)?;
        }
        let install = VerifySuite {
            command: self
                .install_command
                .iter()
                .map(ToString::to_string)
                .collect(),
            ..suite.clone()
        };
        let outcome = execute_suite_with_lease(staging, &install, None, self.lease).await;
        if outcome.state != VerificationState::Passed {
            return Err(SuiteOutcome {
                log: format!(
                    "[bridge] `{}` failed for {}:\n{}",
                    install.command.join(" "),
                    self.dir,
                    outcome.log
                ),
                ..outcome
            });
        }
        // `npm ci` creates no directory for a package without dependencies.
        tokio::fs::create_dir_all(staging.join("node_modules"))
            .await
            .map_err(io)
    }
}

/// Removes all but the `keep` most recently used cache entries, plus whatever killed installs and
/// evictions left behind. Entries are renamed away before deletion, so an interrupted eviction
/// never leaves a partial tree that looks like a cache hit.
async fn prune_cache(npm_root: &Path, keep: usize, staging_max_age: Duration) {
    let Ok(mut dir) = tokio::fs::read_dir(npm_root).await else {
        return;
    };
    let mut entries = Vec::new();
    while let Ok(Some(entry)) = dir.next_entry().await {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(TRASH_PREFIX) {
            remove_cache_dir(&path).await;
            continue;
        }
        // An install killed before its first stamp falls back to the directory's own mtime.
        let meta = match tokio::fs::metadata(path.join(CACHE_STAMP)).await {
            Ok(meta) => Ok(meta),
            Err(_) => entry.metadata().await,
        };
        let Ok(used) = meta.and_then(|m| m.modified()) else {
            continue;
        };
        if !name.starts_with(STAGING_PREFIX) {
            entries.push((used, path, name));
        } else if used.elapsed().is_ok_and(|age| age >= staging_max_age) {
            remove_cache_dir(&path).await;
        }
    }
    entries.sort_by_key(|e| std::cmp::Reverse(e.0));
    for (_, path, name) in entries.into_iter().skip(keep) {
        let trash = npm_root.join(format!("{TRASH_PREFIX}{name}"));
        match tokio::fs::rename(&path, &trash).await {
            Ok(()) => remove_cache_dir(&trash).await,
            Err(err) => {
                warn!(path = %path.display(), error = %err, "failed to evict npm cache entry");
            }
        }
    }
}

async fn remove_cache_dir(path: &Path) {
    if let Err(err) = tokio::fs::remove_dir_all(path).await {
        warn!(path = %path.display(), error = %err, "failed to remove npm cache directory");
    }
}

/// Bounded in-order capture of a child's combined stdout/stderr.
#[derive(Default)]
struct LogBuf {
    bytes: Vec<u8>,
    /// Total bytes ever pushed (monotonic), used to detect new output for live snapshots.
    total: u64,
}

impl LogBuf {
    fn push(&mut self, chunk: &[u8]) {
        self.total = self.total.saturating_add(chunk.len() as u64);
        self.bytes.extend_from_slice(chunk);
        let keep = VERIFY_LOG_TAIL_BYTES * 2;
        if self.bytes.len() > keep {
            let drop = self.bytes.len() - VERIFY_LOG_TAIL_BYTES;
            self.bytes.drain(..drop);
        }
    }
}

fn spawn_reader<R>(mut reader: R, buf: Arc<Mutex<LogBuf>>) -> tokio::task::JoinHandle<()>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut chunk = [0_u8; 8192];
        loop {
            match reader.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if let Ok(mut guard) = buf.lock() {
                        guard.push(&chunk[..n]);
                    }
                }
            }
        }
    })
}

/// The cleared environment every suite starts from (before its own `env`).
fn base_env() -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = PASSTHROUGH_ENV
        .iter()
        .filter_map(|key| std::env::var(key).ok().map(|v| ((*key).to_string(), v)))
        .collect();
    env.push(("CI".to_string(), "1".to_string()));
    env.push(("BRIDGE_VERIFY".to_string(), "1".to_string()));
    env
}

/// Kills the suite's whole process group (it was spawned as its own group leader).
pub(crate) async fn kill_group(pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = pid {
        let _ = Command::new("kill")
            .args(["-KILL", "--", &format!("-{pid}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }
    #[cfg(not(unix))]
    let _ = pid;
}

/// Where to publish live log snapshots of a running suite.
pub(crate) struct LiveLog<'a> {
    pub store: &'a dyn BridgeStore,
    pub run_id: &'a str,
    /// Text prepended to every snapshot (e.g. `link_paths` notes).
    pub prefix: &'a str,
}

impl LiveLog<'_> {
    /// Publishes the current output tail while the run stays `running` (emits
    /// `verification_updated`, so the app's log drawer updates live; `bridge_wait` still wakes
    /// only once the run reaches a terminal state).
    async fn publish(&self, buf: &Mutex<LogBuf>) {
        let Some(snapshot) = buf
            .lock()
            .ok()
            .map(|guard| String::from_utf8_lossy(&guard.bytes).into_owned())
        else {
            return;
        };
        let update = UpdateVerificationRun {
            state: VerificationState::Running,
            log_tail: Some(format!("{}{snapshot}", self.prefix)),
            ..UpdateVerificationRun::default()
        };
        if let Err(err) = self
            .store
            .update_verification_run(self.run_id, update)
            .await
        {
            warn!(run = %self.run_id, error = %err, "failed to publish live verification log");
        }
    }
}

fn buffered_total(buf: &Mutex<LogBuf>) -> u64 {
    buf.lock().map_or(0, |guard| guard.total)
}

/// Waits for `child` up to `timeout` (`Err(())` on timeout), publishing new output through
/// `live` every [`LIVE_LOG_INTERVAL`] in the meantime.
async fn wait_publishing_live(
    child: &mut tokio::process::Child,
    timeout: Duration,
    buf: &Mutex<LogBuf>,
    live: Option<&LiveLog<'_>>,
) -> Result<std::io::Result<std::process::ExitStatus>, ()> {
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);
    let mut tick = tokio::time::interval(LIVE_LOG_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tick.tick().await; // the first tick fires immediately; skip it
    let mut published_total = 0_u64;
    // `Child::wait` is cancel-safe, so polling it inside `select!` loses nothing.
    loop {
        tokio::select! {
            status = child.wait() => return Ok(status),
            () = &mut deadline => return Err(()),
            _ = tick.tick() => {
                if let Some(live) = live {
                    let total = buffered_total(buf);
                    if total != published_total {
                        published_total = total;
                        live.publish(buf).await;
                    }
                }
            }
        }
    }
}

fn build_suite_command(
    dir: &Path,
    program: &str,
    args: &[String],
    suite_env: &BTreeMap<String, String>,
    lease: Option<SuiteLeaseExec>,
) -> Command {
    #[cfg(unix)]
    let use_nice = lease.is_some_and(|l| l.nice_level > 0) && Path::new("/usr/bin/nice").exists();
    #[cfg(not(unix))]
    let use_nice = false;

    let mut cmd = if use_nice && let Some(lease) = lease {
        let mut nice_cmd = Command::new("/usr/bin/nice");
        nice_cmd
            .arg("-n")
            .arg(lease.nice_level.to_string())
            .arg(program)
            .args(args);
        nice_cmd
    } else {
        let mut direct_cmd = Command::new(program);
        direct_cmd.args(args);
        direct_cmd
    };

    cmd.current_dir(dir).env_clear().envs(base_env());
    if let Some(lease) = lease {
        cmd.env("CARGO_BUILD_JOBS", lease.granted_units.to_string())
            .env("MAKEFLAGS", format!("-j{}", lease.granted_units));
    }
    cmd.envs(suite_env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    cmd
}

/// Executes one suite in `dir` without a build lease.
#[cfg(test)]
pub(crate) async fn execute_suite(
    dir: &Path,
    suite: &VerifySuite,
    live: Option<&LiveLog<'_>>,
) -> SuiteOutcome {
    execute_suite_with_lease(dir, suite, live, None).await
}

/// Executes one suite in `dir` under an optional [`SuiteLeaseExec`] and returns its outcome.
/// Never fails: spawn errors map to [`VerificationState::Error`]. With `live`, new output is
/// published every [`LIVE_LOG_INTERVAL`] while the suite runs.
pub(crate) async fn execute_suite_with_lease(
    dir: &Path,
    suite: &VerifySuite,
    live: Option<&LiveLog<'_>>,
    lease: Option<SuiteLeaseExec>,
) -> SuiteOutcome {
    let started = Instant::now();
    let elapsed_ms = |at: Instant| u64::try_from(at.elapsed().as_millis()).unwrap_or(u64::MAX);
    let Some((program, args)) = suite.command.split_first() else {
        return SuiteOutcome {
            state: VerificationState::Error,
            exit_code: None,
            duration_ms: 0,
            log: "suite has an empty command".to_string(),
        };
    };
    let mut cmd = build_suite_command(dir, program, args, &suite.env, lease);
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            return SuiteOutcome {
                state: VerificationState::Error,
                exit_code: None,
                duration_ms: elapsed_ms(started),
                log: format!("[bridge] failed to start `{program}`: {err}"),
            };
        }
    };
    let pid = child.id();
    let buf = Arc::new(Mutex::new(LogBuf::default()));
    let mut readers = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        readers.push(spawn_reader(stdout, Arc::clone(&buf)));
    }
    if let Some(stderr) = child.stderr.take() {
        readers.push(spawn_reader(stderr, Arc::clone(&buf)));
    }

    let timeout = Duration::from_secs(suite.effective_timeout_secs());
    let waited = wait_publishing_live(&mut child, timeout, &buf, live).await;
    // Reap anything the suite left behind in its group (also the timeout kill).
    kill_group(pid).await;
    let (state, exit_code, note) = match waited {
        Ok(Ok(status)) if status.success() => (VerificationState::Passed, status.code(), None),
        Ok(Ok(status)) => (
            VerificationState::Failed,
            status.code(),
            status
                .code()
                .is_none()
                .then(|| "[bridge] suite was terminated by a signal".to_string()),
        ),
        Ok(Err(err)) => (
            VerificationState::Error,
            None,
            Some(format!("[bridge] failed waiting for suite: {err}")),
        ),
        Err(()) => {
            let _ = child.start_kill();
            let _ = child.wait().await;
            (
                VerificationState::TimedOut,
                None,
                Some(format!(
                    "[bridge] suite timed out after {}s and was killed",
                    timeout.as_secs()
                )),
            )
        }
    };
    for reader in readers {
        let abort = reader.abort_handle();
        if tokio::time::timeout(DRAIN_GRACE, reader).await.is_err() {
            abort.abort();
        }
    }
    let mut log = buf.lock().map_or_else(
        |_| String::new(),
        |guard| String::from_utf8_lossy(&guard.bytes).into_owned(),
    );
    if let Some(note) = note {
        if !log.is_empty() && !log.ends_with('\n') {
            log.push('\n');
        }
        log.push_str(&note);
    }
    SuiteOutcome {
        state,
        exit_code,
        duration_ms: elapsed_ms(started),
        log: tail_utf8(&log, VERIFY_LOG_TAIL_BYTES),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn suite(command: &[&str], timeout_secs: Option<u64>) -> VerifySuite {
        VerifySuite {
            name: "t".to_string(),
            command: command.iter().map(ToString::to_string).collect(),
            timeout_secs,
            required: true,
            env: BTreeMap::from([("SUITE_VAR".to_string(), "hello".to_string())]),
            link_paths: Vec::new(),
            paths: Vec::new(),
            npm_dirs: Vec::new(),
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "bridge-verify-unit-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[tokio::test]
    async fn node_modules_are_installed_once_per_manifest_pair() {
        let root = temp_dir("npm");
        let cache = root.join("cache");
        let install = [
            "sh",
            "-c",
            "mkdir -p node_modules && echo dep > node_modules/dep",
        ];
        let checkout = |name: &str, package: &str, lock: &str| {
            let app = root.join(name).join("app");
            std::fs::create_dir_all(&app).expect("app dir");
            std::fs::write(app.join("package.json"), package).expect("package.json");
            std::fs::write(app.join("package-lock.json"), lock).expect("lockfile");
            root.join(name)
        };
        let entries = || std::fs::read_dir(cache.join("npm")).expect("cache").count();
        let mut notes = Vec::new();
        for (name, lock) in [("a", "one"), ("b", "one"), ("c", "two")] {
            let worktree = checkout(name, "{}", lock);
            let modules = NodeModules {
                cache_dir: &cache,
                worktree: &worktree,
                dir: "app",
                staging_tag: name,
                install_command: &install,
                lease: None,
            };
            let note = modules.provide(&suite(&["true"], None)).await;
            notes.push(note.expect("provide"));
            assert!(worktree.join("app/node_modules/dep").exists());
        }
        assert!(notes[0].contains("installed"), "{notes:?}");
        assert!(notes[1].contains("cache hit"), "{notes:?}");
        assert!(notes[2].contains("installed"), "{notes:?}");

        // A second suite in the same worktree reuses the link left by the first.
        let again = NodeModules {
            cache_dir: &cache,
            worktree: &root.join("c"),
            dir: "app",
            staging_tag: "again",
            install_command: &install,
            lease: None,
        };
        let note = again.provide(&suite(&["true"], None)).await;
        assert!(note.expect("provide twice").contains("cache hit"));

        // A package.json that drifted from a cached lockfile must reach the installer, and a
        // failed install fails the run and leaves no cache entry behind.
        let worktree = checkout("d", r#"{"dependencies":{"new":"1"}}"#, "one");
        let failing = NodeModules {
            cache_dir: &cache,
            worktree: &worktree,
            dir: "app",
            staging_tag: "d",
            install_command: &["sh", "-c", "echo lock out of sync; exit 1"],
            lease: None,
        };
        let outcome = failing
            .provide(&suite(&["true"], None))
            .await
            .expect_err("install must fail");
        assert_eq!(outcome.state, VerificationState::Failed);
        assert!(outcome.log.contains("lock out of sync"), "{}", outcome.log);
        assert_eq!(entries(), 2);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn prune_evicts_old_entries_and_sweeps_leftovers() {
        let root = temp_dir("prune");
        let make = |name: &str| {
            std::fs::create_dir_all(root.join(name).join("node_modules")).expect("entry");
        };
        let names = || {
            let mut names: Vec<String> = std::fs::read_dir(&root)
                .expect("cache")
                .map(|e| {
                    let name = e.expect("entry").file_name();
                    name.to_string_lossy().into_owned()
                })
                .collect();
            names.sort();
            names
        };
        // `old` has no stamp, as after a kill between the install and its first use.
        for name in ["old", ".trash-old", ".staging-live"] {
            make(name);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        make("new");
        std::fs::write(root.join("new").join(CACHE_STAMP), b"").expect("stamp");

        prune_cache(&root, 1, STAGING_MAX_AGE).await;
        assert_eq!(names(), [".staging-live", "new"]);
        prune_cache(&root, 1, Duration::ZERO).await;
        assert_eq!(names(), ["new"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn npm_dir_may_not_escape_the_worktree() {
        let root = temp_dir("escape");
        let worktree = root.join("wt");
        std::fs::create_dir_all(&worktree).expect("worktree");
        std::fs::create_dir_all(root.join("outside")).expect("outside");
        symlink(&root.join("outside"), &worktree.join("app"))
            .await
            .expect("symlink");
        let modules = NodeModules {
            cache_dir: &root.join("cache"),
            worktree: &worktree,
            dir: "app",
            staging_tag: "x",
            install_command: &["true"],
            lease: None,
        };
        let outcome = modules
            .provide(&suite(&["true"], None))
            .await
            .expect_err("must refuse");
        assert!(
            outcome.log.contains("outside the worktree"),
            "{}",
            outcome.log
        );
        assert!(!root.join("outside/node_modules").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Real-toolchain check of the Bridge `app-typecheck` preset against this repo's `HEAD`.
    /// Needs `node`, `npm`, and registry access (or a warm npm cache), so it is opt-in:
    /// `cargo test -p bridge-server --lib app_typecheck_preset -- --ignored`
    #[tokio::test]
    #[ignore = "installs the app's npm dependencies"]
    async fn app_typecheck_preset_passes_on_head_and_reports_broken_typescript() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let root = temp_dir("app-preset");
        let worktree = root.join("wt");
        let head = git_stdout(&repo, &["rev-parse", "HEAD"])
            .await
            .expect("head");
        prepare_worktree(&repo, head.trim(), &worktree)
            .await
            .expect("worktree");
        let preset = suite(
            &[
                "node",
                "app/node_modules/typescript/bin/tsc",
                "--noEmit",
                "--pretty",
                "false",
                "-p",
                "app",
            ],
            Some(600),
        );
        let modules = NodeModules {
            cache_dir: &root.join("cache"),
            worktree: &worktree,
            dir: "app",
            staging_tag: "preset",
            install_command: &NPM_INSTALL,
            lease: None,
        };
        let provided = modules.provide(&preset).await;
        let clean = execute_suite(&worktree, &preset, None).await;
        std::fs::write(
            worktree.join("app/src/broken.ts"),
            "export const n: number = 'no';\n",
        )
        .expect("write broken file");
        let broken = execute_suite(&worktree, &preset, None).await;
        cleanup_worktree(&repo, &worktree).await;
        let _ = std::fs::remove_dir_all(&root);

        provided.expect("npm ci");
        assert_eq!(clean.state, VerificationState::Passed, "{}", clean.log);
        assert_eq!(broken.state, VerificationState::Failed);
        assert!(
            broken.log.contains("src/broken.ts(1,14): error TS2322"),
            "{}",
            broken.log
        );
    }

    #[tokio::test]
    async fn passing_failing_missing_and_timed_out_suites() {
        let dir = std::env::temp_dir();
        let ok = execute_suite(
            &dir,
            &suite(&["sh", "-c", "echo out-$SUITE_VAR; echo err >&2"], None),
            None,
        )
        .await;
        assert_eq!(ok.state, VerificationState::Passed);
        assert_eq!(ok.exit_code, Some(0));
        assert!(ok.log.contains("out-hello"), "{}", ok.log);
        assert!(ok.log.contains("err"), "{}", ok.log);

        let fail = execute_suite(&dir, &suite(&["sh", "-c", "exit 3"], None), None).await;
        assert_eq!(fail.state, VerificationState::Failed);
        assert_eq!(fail.exit_code, Some(3));

        let missing = execute_suite(
            &dir,
            &suite(&["definitely-not-a-real-binary-xyz"], None),
            None,
        )
        .await;
        assert_eq!(missing.state, VerificationState::Error);

        let slow = execute_suite(
            &dir,
            &suite(&["sh", "-c", "sleep 30 & sleep 30"], Some(1)),
            None,
        )
        .await;
        assert_eq!(slow.state, VerificationState::TimedOut);
        assert!(slow.duration_ms < 15_000, "took {}ms", slow.duration_ms);
    }

    #[tokio::test]
    async fn environment_is_cleared() {
        // Cargo sets CARGO_PKG_NAME for test processes; it must not leak into the suite.
        let leaked = std::env::var("CARGO_PKG_NAME").is_ok();
        let out = execute_suite(
            &std::env::temp_dir(),
            &suite(&["sh", "-c", "echo pkg=[$CARGO_PKG_NAME] ci=[$CI]"], None),
            None,
        )
        .await;
        assert_eq!(out.state, VerificationState::Passed);
        assert!(out.log.contains("ci=[1]"), "{}", out.log);
        if leaked {
            assert!(out.log.contains("pkg=[]"), "{}", out.log);
        }
    }

    #[test]
    fn log_buffer_stays_bounded() {
        let mut buf = LogBuf::default();
        for _ in 0..100 {
            buf.push(&[b'x'; 4096]);
        }
        assert!(buf.bytes.len() <= VERIFY_LOG_TAIL_BYTES * 2);
    }

    #[test]
    fn suite_unit_sizing_matches_heavy_and_light_commands() {
        assert_eq!(units_for_suite_command(&["cargo".into(), "test".into()]), 4);
        assert_eq!(
            units_for_suite_command(&["/usr/bin/xcodebuild".into(), "test".into()]),
            4
        );
        assert_eq!(
            units_for_suite_command(&["swift".into(), "build".into()]),
            4
        );
        assert_eq!(units_for_suite_command(&["npm".into(), "test".into()]), 2);
        assert_eq!(units_for_suite_command(&["pytest".into()]), 2);
        assert_eq!(units_for_suite_command(&["sh".into(), "-c".into()]), 2);
        assert_eq!(units_for_suite_command(&[]), 2);
    }

    #[tokio::test]
    async fn execute_suite_with_lease_injects_job_env_and_runs_under_nice() {
        let out = execute_suite_with_lease(
            &std::env::temp_dir(),
            &suite(
                &[
                    "sh",
                    "-c",
                    "echo jobs=[$CARGO_BUILD_JOBS] make=[$MAKEFLAGS]",
                ],
                None,
            ),
            None,
            Some(SuiteLeaseExec {
                granted_units: 3,
                nice_level: 10,
            }),
        )
        .await;
        assert_eq!(out.state, VerificationState::Passed, "{}", out.log);
        assert!(out.log.contains("jobs=[3]"), "{}", out.log);
        assert!(out.log.contains("make=[-j3]"), "{}", out.log);
    }
}
