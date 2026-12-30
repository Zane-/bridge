//! Hub-side runner for the task file sync (see `bridge_core::task_sync`).
//!
//! One sync resolves the tip of the project's default branch, checks that it descends from the
//! last synced commit, checks it out in a throwaway detached worktree, runs the owner-set export
//! command there and applies what it printed. A failure changes nothing and is recorded for the
//! app to show.
//!
//! Like verification, this is **not a sandbox**: the export runs code from the default branch as
//! the hub user. *What* is run is fixed by the hub owner and the hub's environment is not passed on.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use bridge_core::{
    ApplyTaskExport, BridgeError, BridgeResult, TaskSyncConfig, TaskSyncReport, VerifySuite,
    parse_task_export, redact_secrets,
};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::{info, warn};

use crate::state::AppState;
use crate::verify::{
    PASSTHROUGH_ENV, cleanup_worktree, kill_group, prepare_worktree, resolve_default_branch_sha,
};

/// How often the default branch of each synced project is checked.
const POLL_INTERVAL: Duration = Duration::from_secs(60);
/// The largest export accepted. A bigger one fails the sync; it is never cut short.
const MAX_EXPORT_BYTES: usize = 16 * 1024 * 1024;
/// How much of the command's stderr goes into the error when it fails.
const STDERR_TAIL_BYTES: usize = 2 * 1024;
/// Grace period for the output to arrive after the command exits.
const DRAIN_GRACE: Duration = Duration::from_secs(5);

/// Keeps one sync at a time per project, and remembers what was last tried.
#[derive(Debug, Default)]
pub struct TaskSyncRunner {
    running: Mutex<BTreeSet<String>>,
    /// The commit and command last run per project, so the poll doesn't rerun a failing export
    /// until one of them changes.
    attempted: Mutex<BTreeMap<String, (String, TaskSyncConfig)>>,
}

/// A poisoned lock only means a sync panicked; the sets stay usable.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Holds a project's slot until dropped.
struct Running {
    runner: Arc<TaskSyncRunner>,
    project_slug: String,
}

impl Drop for Running {
    fn drop(&mut self) {
        lock(&self.runner.running).remove(&self.project_slug);
    }
}

impl TaskSyncRunner {
    /// Whether a sync of the project is under way.
    #[must_use]
    pub fn is_running(&self, project_slug: &str) -> bool {
        lock(&self.running).contains(project_slug)
    }

    /// Lets the poll run the project again even though neither branch nor command moved.
    pub(crate) fn forget(&self, project_slug: &str) {
        lock(&self.attempted).remove(project_slug);
    }

    fn begin(self: &Arc<Self>, project_slug: &str) -> Option<Running> {
        lock(&self.running)
            .insert(project_slug.to_string())
            .then(|| Running {
                runner: Arc::clone(self),
                project_slug: project_slug.to_string(),
            })
    }
}

/// The project's export command, if it has one.
///
/// # Errors
/// Returns an error when the store cannot be read.
pub(crate) async fn configured(
    state: &AppState,
    project_slug: &str,
) -> BridgeResult<Option<TaskSyncConfig>> {
    Ok(state
        .store
        .list_project_dispatch_settings()
        .await?
        .into_iter()
        .find(|s| s.project_slug == project_slug)
        .and_then(|s| s.task_sync))
}

/// Starts a sync in the background ("Sync now"). Does nothing when one is already running.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] when the project has no export command.
pub(crate) async fn start_sync(state: &AppState, project_slug: &str) -> BridgeResult<()> {
    let Some(config) = configured(state, project_slug).await? else {
        return Err(BridgeError::InvalidInput(format!(
            "project '{project_slug}' has no task sync command"
        )));
    };
    let Some(running) = state.task_sync.begin(project_slug) else {
        return Ok(());
    };
    let state = state.clone();
    tokio::spawn(async move {
        let slug = running.project_slug.as_str();
        match resolve_tip(&state, slug).await {
            Ok((repo, sha)) => sync_commit(&state, slug, &config, &repo, &sha).await,
            Err(err) => tip_failed(&state, slug, &err).await,
        }
        drop(running);
    });
    Ok(())
}

/// Syncs every synced project whose default branch or export command changed since the last try.
///
/// # Errors
/// Returns an error when the projects' settings cannot be read. A project's own failure is
/// recorded against it instead.
pub async fn poll_task_syncs(state: &AppState) -> BridgeResult<()> {
    for settings in state.store.list_project_dispatch_settings().await? {
        let Some(config) = settings.task_sync else {
            continue;
        };
        let slug = settings.project_slug;
        let Some(_running) = state.task_sync.begin(&slug) else {
            continue;
        };
        let (repo, sha) = match resolve_tip(state, &slug).await {
            Ok(tip) => tip,
            Err(err) => {
                tip_failed(state, &slug, &err).await;
                continue;
            }
        };
        let synced = state
            .store
            .get_task_sync_state(&slug)
            .await?
            .is_some_and(|s| s.commit.as_deref() == Some(sha.as_str()) && s.last_error.is_none());
        let attempt = (sha.clone(), config.clone());
        if synced || lock(&state.task_sync.attempted).get(&slug) == Some(&attempt) {
            continue;
        }
        sync_commit(state, &slug, &config, &repo, &sha).await;
    }
    Ok(())
}

/// Polls every minute until `shutdown_rx` signals `true`.
pub async fn run_task_sync_worker(state: AppState, mut shutdown_rx: watch::Receiver<bool>) {
    let mut tick = tokio::time::interval(POLL_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
                continue;
            }
            _ = tick.tick() => {}
        }
        // Dropping the pass kills a running command, so shutdown doesn't wait for its timeout.
        tokio::select! {
            result = poll_task_syncs(&state) => {
                if let Err(err) = result {
                    warn!(error = %err, "task sync poll failed; will retry");
                }
            }
            _ = shutdown_rx.wait_for(|stop| *stop) => break,
        }
    }
}

/// The project's local checkout and the commit at the tip of its default branch.
async fn resolve_tip(state: &AppState, project_slug: &str) -> BridgeResult<(PathBuf, String)> {
    let project = state
        .store
        .get_project(project_slug)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("project '{project_slug}'")))?;
    let repo = state.hooks.project_repo_dir(&project.slug).await?;
    let branch = match project.default_branch.trim() {
        "" => "main",
        branch => branch,
    };
    let sha = resolve_default_branch_sha(&repo, branch)
        .await
        .map_err(BridgeError::Connector)?;
    Ok((repo, sha))
}

/// Records that the branch's tip couldn't be found, such as after a failed fetch.
async fn tip_failed(state: &AppState, project_slug: &str, err: &BridgeError) {
    record_failure(state, project_slug, err).await;
    // The poll runs again once the tip resolves, even if it hasn't moved, so the error doesn't
    // outlast its cause.
    state.task_sync.forget(project_slug);
}

async fn sync_commit(
    state: &AppState,
    project_slug: &str,
    config: &TaskSyncConfig,
    repo: &Path,
    sha: &str,
) {
    // Noted for "Sync now" too, so the poll doesn't run the same failing export again.
    lock(&state.task_sync.attempted)
        .insert(project_slug.to_string(), (sha.to_string(), config.clone()));
    match export_and_apply(state, project_slug, config, repo, sha).await {
        Ok(report) => info!(
            project = %project_slug,
            commit = %report.commit,
            created = report.created,
            updated = report.updated,
            "task sync applied"
        ),
        Err(err) => record_failure(state, project_slug, &err).await,
    }
}

async fn record_failure(state: &AppState, project_slug: &str, err: &BridgeError) {
    warn!(project = %project_slug, error = %err, "task sync failed");
    let message = redact_secrets(&err.to_string());
    if let Err(store_err) = state
        .store
        .record_task_sync_error(project_slug, &message)
        .await
    {
        warn!(project = %project_slug, error = %store_err, "failed to record task sync error");
    }
}

async fn export_and_apply(
    state: &AppState,
    project_slug: &str,
    config: &TaskSyncConfig,
    repo: &Path,
    sha: &str,
) -> BridgeResult<TaskSyncReport> {
    let last = state
        .store
        .get_task_sync_state(project_slug)
        .await?
        .and_then(|s| s.commit);
    if let Some(last) = last.as_deref()
        && last != sha
    {
        require_descends(repo, last, sha).await?;
    }
    let worktree = checkout_path(project_slug);
    prepare_worktree(repo, sha, &worktree)
        .await
        .map_err(BridgeError::Connector)?;
    let output = run_export(&worktree, &config.as_suite(), MAX_EXPORT_BYTES).await;
    cleanup_worktree(repo, &worktree).await;
    let export = parse_task_export(&output?)?;
    if !export.commit.eq_ignore_ascii_case(sha) {
        return Err(BridgeError::InvalidInput(format!(
            "task export: it was read at commit {}, not the {sha} that was checked out",
            export.commit
        )));
    }
    state
        .store
        .apply_task_export(ApplyTaskExport {
            project_slug: project_slug.to_string(),
            export,
            expected_commit: last,
        })
        .await
}

/// Where one sync checks its commit out. No two calls may get the same path, even for equal
/// slugs in separate hubs of one process, which is how the tests run.
fn checkout_path(project_slug: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "bridge-task-sync-{project_slug}-{}",
        uuid::Uuid::new_v4()
    ))
}

/// Refuses a commit that would take the tasks back to an older or unrelated state.
async fn require_descends(repo: &Path, last: &str, sha: &str) -> BridgeResult<()> {
    let status = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["merge-base", "--is-ancestor", last, sha])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .status()
        .await
        .map_err(|err| BridgeError::Connector(format!("failed to run git: {err}")))?;
    if status.success() {
        return Ok(());
    }
    Err(BridgeError::Conflict(format!(
        "commit {sha} does not descend from the last synced commit {last}. If the default \
         branch's history was rewritten, reset the last synced commit"
    )))
}

/// Output captured from one of the command's pipes.
#[derive(Default)]
struct Capture {
    bytes: Vec<u8>,
    overflowed: bool,
}

/// Reads `pipe` to its end, keeping at most `cap` bytes: the first ones, or with `tail` the last.
async fn capture<R: AsyncRead + Unpin>(mut pipe: R, cap: usize, tail: bool) -> Capture {
    let mut out = Capture::default();
    let mut chunk = [0_u8; 8192];
    loop {
        match pipe.read(&mut chunk).await {
            Ok(0) => return out,
            Ok(n) if tail => {
                out.bytes.extend_from_slice(&chunk[..n]);
                if out.bytes.len() > cap {
                    out.overflowed = true;
                    out.bytes.drain(..out.bytes.len() - cap);
                }
            }
            // The rest is still read, so the command isn't left blocked on a full pipe.
            Ok(n) => {
                let room = cap - out.bytes.len();
                out.overflowed |= n > room;
                out.bytes.extend_from_slice(&chunk[..n.min(room)]);
            }
            Err(_) => {
                out.overflowed = true;
                return out;
            }
        }
    }
}

/// A pipe reader that stops when the run ends, however it ends.
struct Reader(JoinHandle<Capture>);

impl Drop for Reader {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Runs the export command in `dir` and returns everything it printed on stdout.
async fn run_export(dir: &Path, suite: &VerifySuite, cap: usize) -> BridgeResult<String> {
    let failed = |message: String| BridgeError::Connector(format!("task export: {message}"));
    let Some((program, args)) = suite.command.split_first() else {
        return Err(failed("the command is empty".to_string()));
    };
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(dir)
        .env_clear()
        .envs(
            PASSTHROUGH_ENV
                .iter()
                .filter_map(|key| std::env::var_os(key).map(|value| (*key, value))),
        )
        .envs(&suite.env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd
        .spawn()
        .map_err(|err| failed(format!("failed to start `{program}`: {err}")))?;
    let pid = child.id();
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        return Err(failed("the command has no output pipes".to_string()));
    };
    let mut stdout = Reader(tokio::spawn(capture(stdout, cap, false)));
    let mut stderr = Reader(tokio::spawn(capture(stderr, STDERR_TAIL_BYTES, true)));

    let timeout = Duration::from_secs(suite.effective_timeout_secs());
    let waited = tokio::time::timeout(timeout, child.wait()).await;
    // Reap anything the command left behind in its group (also the timeout kill).
    kill_group(pid).await;
    let Ok(status) = waited else {
        let _ = child.start_kill();
        let _ = child.wait().await;
        return Err(failed(format!(
            "timed out after {}s and was killed",
            timeout.as_secs()
        )));
    };
    let status = status.map_err(|err| failed(format!("failed waiting for the command: {err}")))?;
    if !status.success() {
        let tail = match tokio::time::timeout(DRAIN_GRACE, &mut stderr.0).await {
            Ok(Ok(stderr)) => String::from_utf8_lossy(&stderr.bytes).trim().to_string(),
            _ => String::new(),
        };
        return Err(failed(format!("the command failed ({status}): {tail}")));
    }
    let Ok(Ok(output)) = tokio::time::timeout(DRAIN_GRACE, &mut stdout.0).await else {
        return Err(failed("the output did not finish".to_string()));
    };
    if output.overflowed {
        return Err(failed(format!(
            "the output is over the {cap} byte limit or could not be read"
        )));
    }
    String::from_utf8(output.bytes).map_err(|_| failed("the output is not UTF-8".to_string()))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn suite(script: &str, timeout_secs: u64) -> VerifySuite {
        TaskSyncConfig {
            command: ["sh", "-c", script].map(ToString::to_string).to_vec(),
            timeout_secs: Some(timeout_secs),
            env: BTreeMap::from([("EXPORT_VAR".to_string(), "hello".to_string())]),
        }
        .as_suite()
    }

    /// Runs `script` with room to spare, so a loaded machine doesn't time it out.
    async fn run(script: &str, cap: usize) -> BridgeResult<String> {
        run_export(&std::env::temp_dir(), &suite(script, 60), cap).await
    }

    /// Two checkouts at one path write over each other's git records, and the clock alone
    /// repeats: macOS only advances it in microseconds.
    #[test]
    fn every_checkout_gets_its_own_path() {
        let paths: BTreeSet<PathBuf> = (0..1000).map(|_| checkout_path("penny")).collect();
        assert_eq!(paths.len(), 1000);
    }

    #[tokio::test]
    async fn stdout_is_returned_without_stderr_or_the_hubs_environment() {
        let out = run(
            "echo $EXPORT_VAR [$CARGO_PKG_NAME]; echo noise >&2",
            MAX_EXPORT_BYTES,
        )
        .await
        .expect("export");
        assert_eq!(out, "hello []\n");
    }

    #[tokio::test]
    async fn too_much_output_a_failure_and_a_hang_are_errors() {
        assert_eq!(run("printf 12345", 5).await.expect("at the limit"), "12345");
        let over = run("printf 123456", 5).await.expect_err("over the limit");
        assert!(over.to_string().contains("5 byte limit"), "{over}");

        let failed = run("echo half; echo broken >&2; exit 3", 1024)
            .await
            .expect_err("non-zero exit");
        assert!(failed.to_string().contains("broken"), "{failed}");

        let slow = run_export(&std::env::temp_dir(), &suite("sleep 30", 1), 1024)
            .await
            .expect_err("timeout");
        assert!(slow.to_string().contains("timed out after 1s"), "{slow}");
    }
}
