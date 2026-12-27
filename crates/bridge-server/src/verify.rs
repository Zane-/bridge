//! Hub-side runner for `bridge_verify` verification runs.
//!
//! One job = one commit + the admin-defined suites requested for it. Jobs are serialized by a
//! semaphore so verification never competes with itself for CPU. Each job:
//! 1. makes sure the exact commit exists locally (`git fetch origin <sha>` if missing);
//! 2. checks it out in a throwaway **detached** worktree under the system temp dir;
//! 3. symlinks the suite's `link_paths` (e.g. `app/node_modules`) from the main checkout;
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

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bridge_core::{
    BridgeStore, UpdateVerificationRun, VERIFY_LOG_TAIL_BYTES, VerificationRun, VerificationState,
    VerifySuite, is_full_commit_sha, tail_utf8,
};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::Semaphore;
use tracing::{info, warn};

/// How often new output of a running suite is published as a live log snapshot.
const LIVE_LOG_INTERVAL: Duration = Duration::from_secs(2);
/// Grace period for output readers to drain after the suite process exits or is killed.
const DRAIN_GRACE: Duration = Duration::from_secs(5);
/// Upper bound for the git plumbing commands (fetch/worktree) run around a job.
const GIT_TIMEOUT: Duration = Duration::from_secs(300);
/// Host environment variables passed through to suites (everything else is cleared).
const PASSTHROUGH_ENV: [&str; 8] = [
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "TMPDIR",
    "CARGO_HOME",
    "RUSTUP_HOME",
];

/// A scheduled verification job for one commit.
pub(crate) struct VerifyJob {
    pub store: Arc<dyn BridgeStore>,
    pub repo_dir: PathBuf,
    pub sha: String,
    pub runs: Vec<(VerificationRun, VerifySuite)>,
}

/// Terminal outcome of one suite execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SuiteOutcome {
    pub state: VerificationState,
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    pub log: String,
}

/// Runs `job` to completion, holding `gate` for its whole duration. Never panics; every run in
/// the job ends in a terminal state.
pub(crate) async fn run_job(gate: Arc<Semaphore>, job: VerifyJob) {
    let Ok(_permit) = gate.acquire_owned().await else {
        finish_all(&job, "hub verification runner is shutting down").await;
        return;
    };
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
            for (run, suite) in &job.runs {
                run_one(job.store.as_ref(), &job.repo_dir, &worktree, run, suite).await;
            }
        }
        Err(message) => finish_all(&job, &message).await,
    }
    cleanup_worktree(&job.repo_dir, &worktree).await;
    info!(sha = %job.sha, "verification job finished");
}

async fn run_one(
    store: &dyn BridgeStore,
    repo_dir: &Path,
    worktree: &Path,
    run: &VerificationRun,
    suite: &VerifySuite,
) {
    let running = UpdateVerificationRun {
        state: VerificationState::Running,
        ..UpdateVerificationRun::default()
    };
    if let Err(err) = store.update_verification_run(&run.id, running).await {
        warn!(run = %run.id, error = %err, "failed to mark verification run as running");
        return;
    }
    let link_log = link_paths(repo_dir, worktree, &suite.link_paths).await;
    let live = LiveLog {
        store,
        run_id: &run.id,
        prefix: &link_log,
    };
    let outcome = execute_suite(worktree, suite, Some(&live)).await;
    let log = if link_log.is_empty() {
        outcome.log
    } else {
        format!("{link_log}{}", outcome.log)
    };
    let update = UpdateVerificationRun {
        state: outcome.state,
        exit_code: outcome.exit_code,
        duration_ms: Some(outcome.duration_ms),
        log_tail: Some(log),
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
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(repo)
        .args(args)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(GIT_TIMEOUT, cmd.output())
        .await
        .map_err(|_| format!("git {} timed out", args.join(" ")))?
        .map_err(|err| format!("failed to run git: {err}"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "git {} failed: {}{}",
            args.join(" "),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ))
    }
}

async fn prepare_worktree(repo: &Path, sha: &str, worktree: &Path) -> Result<(), String> {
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

async fn cleanup_worktree(repo: &Path, worktree: &Path) {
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
async fn kill_group(pid: Option<u32>) {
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

/// Executes one suite in `dir` and returns its outcome. Never fails: spawn errors map to
/// [`VerificationState::Error`]. With `live`, new output is published every
/// [`LIVE_LOG_INTERVAL`] while the suite runs.
pub(crate) async fn execute_suite(
    dir: &Path,
    suite: &VerifySuite,
    live: Option<&LiveLog<'_>>,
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
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(dir)
        .env_clear()
        .envs(base_env())
        .envs(&suite.env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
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
        }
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
}
