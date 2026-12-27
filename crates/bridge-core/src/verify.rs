//! Hub-run verification ("Verified Runs"): admin-defined check suites executed by the hub at an
//! exact commit SHA, recorded as first-class proof that reviews and the auto-merge gate can cite.
//!
//! Suites are configured by an admin in the project's settings, **not** read from the commit
//! under test, so a pull request can never redefine what counts as "the checks".

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::{BridgeError, BridgeResult};

/// Maximum suites per project.
pub const MAX_VERIFY_SUITES: usize = 8;
/// Maximum argv entries per suite command.
pub const MAX_VERIFY_ARGS: usize = 32;
/// Maximum characters per argv entry, env value, or link path.
pub const MAX_VERIFY_ARG_CHARS: usize = 512;
/// Maximum env overrides / link paths per suite.
pub const MAX_VERIFY_ENV: usize = 16;
/// Maximum hub-installed npm directories per suite.
pub const MAX_VERIFY_NPM_DIRS: usize = 4;
/// Default per-suite timeout (seconds).
pub const DEFAULT_VERIFY_TIMEOUT_SECS: u64 = 900;
/// Maximum per-suite timeout (seconds).
pub const MAX_VERIFY_TIMEOUT_SECS: u64 = 3600;
/// Bytes of combined output retained per run.
pub const VERIFY_LOG_TAIL_BYTES: usize = 16 * 1024;

const fn default_true() -> bool {
    true
}

/// One admin-defined check suite (e.g. `rust`: `cargo test --workspace`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifySuite {
    /// Short unique name (`[a-z0-9_-]{1,32}`), e.g. `"rust"`, `"clippy"`, `"app"`.
    pub name: String,
    /// Program and arguments, executed directly (no shell) from the worktree root.
    pub command: Vec<String>,
    /// Per-suite timeout in seconds (default 900, max 3600).
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// When `true` (default), auto-merge requires a passing run of this suite at the head.
    #[serde(default = "default_true")]
    pub required: bool,
    /// Extra environment variables (the hub's own environment is **not** inherited).
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Repo-relative paths symlinked from the base checkout into the throwaway worktree when
    /// present there and absent in the worktree (e.g. `app/node_modules`).
    #[serde(default)]
    pub link_paths: Vec<String>,
    /// Path filters (`app/**` for a directory, otherwise an exact file). When non-empty, the hub
    /// skips the suite for commits whose changes against the default branch match none of them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// Directories holding a `package-lock.json` (`"."` for the repo root) whose `node_modules`
    /// the hub installs once per `package.json` + lockfile hash and reuses across runs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub npm_dirs: Vec<String>,
}

impl VerifySuite {
    /// Effective timeout in seconds.
    #[must_use]
    pub fn effective_timeout_secs(&self) -> u64 {
        self.timeout_secs.unwrap_or(DEFAULT_VERIFY_TIMEOUT_SECS)
    }

    /// `true` when any of `changed` matches the suite's path filters (always, without filters).
    #[must_use]
    pub fn applies_to(&self, changed: &[String]) -> bool {
        self.paths.is_empty()
            || changed.iter().any(|file| {
                self.paths
                    .iter()
                    .any(|filter| match filter.strip_suffix("/**") {
                        Some(dir) => file
                            .strip_prefix(dir)
                            .is_some_and(|rest| rest.starts_with('/')),
                        None => file == filter,
                    })
            })
    }

    /// The log recorded on a [`VerificationState::Skipped`] run of this suite.
    #[must_use]
    pub fn skip_note(&self) -> String {
        format!(
            "[bridge] skipped: no changes match {}",
            self.paths.join(", ")
        )
    }

    /// `true` when `run` satisfies this suite for the merge gate: it passed, or the hub skipped
    /// it under the suite's *current* path filters. Callers match suite name, SHA, and argv.
    #[must_use]
    pub fn satisfied_by(&self, run: &VerificationRun) -> bool {
        match run.state {
            VerificationState::Passed => true,
            VerificationState::Skipped => {
                !self.paths.is_empty() && run.log_tail == self.skip_note()
            }
            _ => false,
        }
    }
}

fn is_valid_suite_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn is_valid_env_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 64
        && key
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        && !key.as_bytes()[0].is_ascii_digit()
}

fn is_safe_relative_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains('\\')
        && !path.contains('\0')
        && path
            .split('/')
            .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

fn check_len(what: &str, value: &str) -> BridgeResult<()> {
    if value.chars().count() > MAX_VERIFY_ARG_CHARS || value.contains('\0') {
        return Err(BridgeError::InvalidInput(format!(
            "{what} must be at most {MAX_VERIFY_ARG_CHARS} characters with no NUL bytes"
        )));
    }
    Ok(())
}

/// Validates and normalizes a project's suite list (trims and lowercases names).
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] describing the first invalid suite.
pub fn normalize_verify_suites(suites: Vec<VerifySuite>) -> BridgeResult<Vec<VerifySuite>> {
    if suites.len() > MAX_VERIFY_SUITES {
        return Err(BridgeError::InvalidInput(format!(
            "verify_suites may define at most {MAX_VERIFY_SUITES} suites"
        )));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(suites.len());
    for mut suite in suites {
        suite.name = suite.name.trim().to_ascii_lowercase();
        let name = suite.name.clone();
        if !is_valid_suite_name(&name) {
            return Err(BridgeError::InvalidInput(format!(
                "suite name {name:?} must match [a-z0-9_-]{{1,32}}"
            )));
        }
        if !seen.insert(name.clone()) {
            return Err(BridgeError::InvalidInput(format!(
                "duplicate suite name {name:?}"
            )));
        }
        if suite.command.is_empty() || suite.command[0].trim().is_empty() {
            return Err(BridgeError::InvalidInput(format!(
                "suite {name:?} needs a non-empty command (program + args)"
            )));
        }
        if suite.command.len() > MAX_VERIFY_ARGS {
            return Err(BridgeError::InvalidInput(format!(
                "suite {name:?} command may have at most {MAX_VERIFY_ARGS} entries"
            )));
        }
        for arg in &suite.command {
            check_len(&format!("suite {name:?} command entries"), arg)?;
        }
        if let Some(t) = suite.timeout_secs
            && !(1..=MAX_VERIFY_TIMEOUT_SECS).contains(&t)
        {
            return Err(BridgeError::InvalidInput(format!(
                "suite {name:?} timeout_secs must be 1..={MAX_VERIFY_TIMEOUT_SECS}"
            )));
        }
        if suite.env.len() > MAX_VERIFY_ENV || suite.link_paths.len() > MAX_VERIFY_ENV {
            return Err(BridgeError::InvalidInput(format!(
                "suite {name:?} may set at most {MAX_VERIFY_ENV} env vars and {MAX_VERIFY_ENV} link_paths"
            )));
        }
        for (key, value) in &suite.env {
            if !is_valid_env_key(key) {
                return Err(BridgeError::InvalidInput(format!(
                    "suite {name:?} env key {key:?} must be UPPER_SNAKE_CASE"
                )));
            }
            check_len(&format!("suite {name:?} env {key}"), value)?;
        }
        for path in &suite.link_paths {
            check_len(&format!("suite {name:?} link_paths"), path)?;
            if !is_safe_relative_path(path) {
                return Err(BridgeError::InvalidInput(format!(
                    "suite {name:?} link_path {path:?} must be a relative path without '.' or '..' segments"
                )));
            }
        }
        if suite.paths.len() > MAX_VERIFY_ENV || suite.npm_dirs.len() > MAX_VERIFY_NPM_DIRS {
            return Err(BridgeError::InvalidInput(format!(
                "suite {name:?} may set at most {MAX_VERIFY_ENV} paths and {MAX_VERIFY_NPM_DIRS} npm_dirs"
            )));
        }
        for filter in &suite.paths {
            check_len(&format!("suite {name:?} paths"), filter)?;
            let base = filter.strip_suffix("/**").unwrap_or(filter);
            if !is_safe_relative_path(base) || base.contains('*') {
                return Err(BridgeError::InvalidInput(format!(
                    "suite {name:?} path filter {filter:?} must be a relative file path or 'dir/**'"
                )));
            }
        }
        for dir in &suite.npm_dirs {
            check_len(&format!("suite {name:?} npm_dirs"), dir)?;
            if dir != "." && !is_safe_relative_path(dir) {
                return Err(BridgeError::InvalidInput(format!(
                    "suite {name:?} npm_dir {dir:?} must be '.' or a relative directory"
                )));
            }
        }
        out.push(suite);
    }
    Ok(out)
}

/// Returns `true` when `sha` is a full 40-character hex commit SHA.
#[must_use]
pub fn is_full_commit_sha(sha: &str) -> bool {
    sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Lifecycle of a [`VerificationRun`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationState {
    /// Waiting for the hub runner.
    #[default]
    Queued,
    /// Executing now.
    Running,
    /// Exited with status 0.
    Passed,
    /// Exited non-zero.
    Failed,
    /// Killed after exceeding its timeout.
    TimedOut,
    /// Could not run (checkout failed, program missing, hub restarted, ...).
    Error,
    /// Not run: the commit changes nothing matching the suite's `paths`.
    Skipped,
}

impl VerificationState {
    /// Stable lowercase storage/wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::TimedOut => "timed_out",
            Self::Error => "error",
            Self::Skipped => "skipped",
        }
    }

    /// `true` once the run can no longer change.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        !matches!(self, Self::Queued | Self::Running)
    }
}

impl FromStr for VerificationState {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "queued" => Ok(Self::Queued),
            "running" => Ok(Self::Running),
            "passed" => Ok(Self::Passed),
            "failed" => Ok(Self::Failed),
            "timed_out" => Ok(Self::TimedOut),
            "error" => Ok(Self::Error),
            "skipped" => Ok(Self::Skipped),
            other => Err(BridgeError::InvalidInput(format!(
                "invalid verification state '{other}'"
            ))),
        }
    }
}

impl fmt::Display for VerificationState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One hub-executed run of one suite at one exact commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationRun {
    /// Unique identifier.
    pub id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Full 40-char commit SHA that was checked out.
    pub sha: String,
    /// Suite name.
    pub suite: String,
    /// Exact argv executed (snapshot of the suite at request time).
    pub command: Vec<String>,
    /// Whether the suite was required for auto-merge at request time.
    pub required: bool,
    /// Lifecycle state.
    pub state: VerificationState,
    /// Process exit code when it exited normally.
    #[serde(default)]
    pub exit_code: Option<i32>,
    /// Wall-clock duration in milliseconds once finished.
    #[serde(default)]
    pub duration_ms: Option<u64>,
    /// Last [`VERIFY_LOG_TAIL_BYTES`] of output (stdout, then stderr).
    #[serde(default)]
    pub log_tail: String,
    /// Handle that requested the run.
    pub requested_by: String,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
    /// RFC 3339 UTC start timestamp.
    #[serde(default)]
    pub started_at: Option<String>,
    /// RFC 3339 UTC finish timestamp.
    #[serde(default)]
    pub finished_at: Option<String>,
}

/// Input for [`crate::BridgeStore::create_verification_run`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateVerificationRun {
    /// Owning project slug.
    pub project_slug: String,
    /// Full 40-char commit SHA.
    pub sha: String,
    /// Suite name.
    pub suite: String,
    /// Exact argv to execute.
    pub command: Vec<String>,
    /// Required-for-auto-merge flag snapshot.
    pub required: bool,
    /// Requesting handle.
    pub requested_by: String,
}

/// Terminal or progress update for [`crate::BridgeStore::update_verification_run`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateVerificationRun {
    /// New state.
    pub state: VerificationState,
    /// Exit code, when known.
    #[serde(default)]
    pub exit_code: Option<i32>,
    /// Duration, when finished.
    #[serde(default)]
    pub duration_ms: Option<u64>,
    /// Replacement log tail, when provided.
    #[serde(default)]
    pub log_tail: Option<String>,
}

/// Query filter for [`crate::BridgeStore::list_verification_runs`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationFilter {
    /// Restrict to one project.
    #[serde(default)]
    pub project_slug: Option<String>,
    /// Restrict to one commit SHA.
    #[serde(default)]
    pub sha: Option<String>,
    /// Restrict to one suite.
    #[serde(default)]
    pub suite: Option<String>,
    /// Maximum rows (clamped `1..=200`, default 50), newest first.
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Keeps the last `max_bytes` of `text`, cut on a UTF-8 boundary, with a truncation marker.
#[must_use]
pub fn tail_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let mut start = text.len() - max_bytes;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    format!("…[truncated]\n{}", &text[start..])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn suite(name: &str, command: &[&str]) -> VerifySuite {
        VerifySuite {
            name: name.to_string(),
            command: command.iter().map(ToString::to_string).collect(),
            timeout_secs: None,
            required: true,
            env: BTreeMap::new(),
            link_paths: Vec::new(),
            paths: Vec::new(),
            npm_dirs: Vec::new(),
        }
    }

    #[test]
    fn path_filters_select_changes_and_validate() {
        let mut app = suite("app", &["true"]);
        app.paths = vec!["app/**".to_string(), "package.json".to_string()];
        let changed = |files: &[&str]| files.iter().map(ToString::to_string).collect::<Vec<_>>();
        assert!(app.applies_to(&changed(&["README.md", "app/src/a.ts"])));
        assert!(app.applies_to(&changed(&["package.json"])));
        assert!(!app.applies_to(&changed(&["apple/x.ts", "app", "web/package.json"])));
        assert!(suite("all", &["true"]).applies_to(&[]));
        assert!(normalize_verify_suites(vec![app.clone()]).is_ok());
        for bad in ["../x", "app/*", "/app/**", "app/", "**"] {
            app.paths = vec![bad.to_string()];
            assert!(normalize_verify_suites(vec![app.clone()]).is_err(), "{bad}");
        }
        app.paths = Vec::new();
        app.npm_dirs = vec![".".to_string()];
        assert!(normalize_verify_suites(vec![app.clone()]).is_ok());
        app.npm_dirs = vec!["../app".to_string()];
        assert!(normalize_verify_suites(vec![app]).is_err());
    }

    #[test]
    fn valid_suites_normalize_names() {
        let out = normalize_verify_suites(vec![suite(" Rust ", &["cargo", "test"])]).unwrap();
        assert_eq!(out[0].name, "rust");
        assert_eq!(out[0].effective_timeout_secs(), DEFAULT_VERIFY_TIMEOUT_SECS);
    }

    #[test]
    fn invalid_suites_are_rejected() {
        let mut bad_env = suite("a", &["true"]);
        bad_env.env.insert("lower".to_string(), "x".to_string());
        let mut bad_link = suite("b", &["true"]);
        bad_link.link_paths.push("../escape".to_string());
        let mut abs_link = suite("c", &["true"]);
        abs_link.link_paths.push("/etc".to_string());
        let mut bad_timeout = suite("d", &["true"]);
        bad_timeout.timeout_secs = Some(0);
        for (label, suites) in [
            ("empty command", vec![suite("x", &[])]),
            ("blank program", vec![suite("x", &[" "])]),
            ("bad name", vec![suite("has space", &["true"])]),
            (
                "duplicate",
                vec![suite("x", &["true"]), suite("X", &["true"])],
            ),
            ("env key", vec![bad_env]),
            ("dotdot link", vec![bad_link]),
            ("absolute link", vec![abs_link]),
            ("timeout", vec![bad_timeout]),
            (
                "too many",
                (0..9).map(|i| suite(&format!("s{i}"), &["true"])).collect(),
            ),
        ] {
            assert!(
                normalize_verify_suites(suites).is_err(),
                "{label} must be rejected"
            );
        }
    }

    #[test]
    fn state_round_trips_and_terminality() {
        for s in [
            VerificationState::Queued,
            VerificationState::Running,
            VerificationState::Passed,
            VerificationState::Failed,
            VerificationState::TimedOut,
            VerificationState::Error,
            VerificationState::Skipped,
        ] {
            assert_eq!(s.as_str().parse::<VerificationState>().unwrap(), s);
        }
        assert!(!VerificationState::Running.is_terminal());
        assert!(VerificationState::TimedOut.is_terminal());
        assert!(VerificationState::Skipped.is_terminal());
    }

    #[test]
    fn tail_keeps_utf8_boundaries() {
        let text = "é".repeat(10);
        let tail = tail_utf8(&text, 5);
        assert!(tail.starts_with("…[truncated]\n"));
        assert!(tail.ends_with('é'));
        assert_eq!(tail_utf8("short", 100), "short");
        assert!(is_full_commit_sha(&"a".repeat(40)));
        assert!(!is_full_commit_sha("abc"));
    }
}
