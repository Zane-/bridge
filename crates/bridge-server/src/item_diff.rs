//! Hub-side diffs for `GET /api/items/{id}/diff`.
//!
//! The diff is normally computed read-only in the project's local checkout (with a GitHub API
//! fallback, cached by [`GithubDiffCache`], when the checkout can't produce it):
//! 1. make sure the exact head commit exists (`git fetch origin <sha>` if missing);
//! 2. best-effort refresh `origin/<default_branch>` (throttled to once a minute per repo);
//!    then resolve the base as `merge-base(origin/<default_branch>, head)` so the diff matches the
//!    PR view on GitHub (falls back to the local `<default_branch>`);
//! 3. run `git diff` with external diff drivers and textconv disabled, explicit `a/`/`b/`
//!    prefixes and rename detection, reading at most [`MAX_RAW_DIFF_BYTES`] of output;
//! 4. parse it with [`bridge_core::parse_unified_diff`] (bounded and secret-redacted).
//!
//! Every SHA is validated as 40 hex characters and the branch name is validated before
//! reaching git, so no request value can become a git option.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use bridge_core::{DiffLimits, ParsedDiff, is_full_commit_sha, parse_unified_diff};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

/// Upper bound on raw `git diff` output read from the child process.
pub const MAX_RAW_DIFF_BYTES: usize = 8 * 1024 * 1024;
const GIT_TIMEOUT: Duration = Duration::from_secs(60);

/// A computed local diff.
#[derive(Debug)]
pub struct LocalDiff {
    /// Merge-base commit.
    pub base_sha: String,
    /// Parsed, bounded diff.
    pub parsed: ParsedDiff,
}

/// Why a local diff could not be produced.
#[derive(Debug, PartialEq, Eq)]
pub enum DiffError {
    /// The request itself is invalid (bad SHA or branch name).
    Invalid(String),
    /// The hub can't compute this diff locally (missing commit, no base, git failure).
    Unavailable(String),
}

/// Returns `true` for branch names that are safe to pass to git as a revision.
#[must_use]
pub fn is_safe_branch_name(name: &str) -> bool {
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

fn git_cmd(repo: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(repo)
        .args(["-c", "core.quotePath=false"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    cmd
}

async fn git_stdout(repo: &Path, args: &[&str]) -> Result<String, String> {
    let mut cmd = git_cmd(repo);
    cmd.args(args);
    let output = tokio::time::timeout(GIT_TIMEOUT, cmd.output())
        .await
        .map_err(|_| format!("git {} timed out", args.join(" ")))?
        .map_err(|err| format!("failed to run git: {err}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    } else {
        Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

async fn commit_exists(repo: &Path, sha: &str) -> bool {
    let spec = format!("{sha}^{{commit}}");
    git_stdout(repo, &["cat-file", "-e", &spec]).await.is_ok()
}

async fn ensure_commit(repo: &Path, sha: &str) -> Result<(), DiffError> {
    if commit_exists(repo, sha).await {
        return Ok(());
    }
    git_stdout(repo, &["fetch", "--no-tags", "--quiet", "origin", sha])
        .await
        .map_err(|err| {
            DiffError::Unavailable(format!(
                "commit {sha} is not available locally and fetch failed: {err}"
            ))
        })?;
    if commit_exists(repo, sha).await {
        Ok(())
    } else {
        Err(DiffError::Unavailable(format!(
            "commit {sha} not found after fetch"
        )))
    }
}

/// Minimum interval between best-effort refreshes of `origin/<base>` per repo + branch.
const BASE_REFRESH_TTL: Duration = Duration::from_secs(60);
const BASE_REFRESH_TIMEOUT: Duration = Duration::from_secs(15);

fn base_refresh_due(repo: &Path, base_ref: &str) -> bool {
    static LAST: OnceLock<Mutex<HashMap<(PathBuf, String), Instant>>> = OnceLock::new();
    let mut last = LAST
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let now = Instant::now();
    let key = (repo.to_path_buf(), base_ref.to_string());
    if last
        .get(&key)
        .is_some_and(|at| now.duration_since(*at) < BASE_REFRESH_TTL)
    {
        return false;
    }
    last.insert(key, now);
    true
}

/// Best-effort, throttled `git fetch` of `origin/<base_ref>` so the merge-base doesn't lag
/// behind PRs merged through the GitHub API. Failures keep the existing local ref.
pub(crate) async fn refresh_base_ref(repo: &Path, base_ref: &str) {
    refresh_base_ref_with_timeout(repo, base_ref, BASE_REFRESH_TIMEOUT).await;
}

/// Like [`refresh_base_ref`], with a caller-supplied timeout so latency-sensitive paths (such as
/// `GET /api/projects/{slug}/skills`) can cap origin fetch well below their HTTP client timeout.
pub(crate) async fn refresh_base_ref_with_timeout(repo: &Path, base_ref: &str, timeout: Duration) {
    if !base_refresh_due(repo, base_ref) {
        return;
    }
    // `base_ref` already passed `is_safe_branch_name`, so the refspec can't become an option.
    let refspec = format!("+refs/heads/{base_ref}:refs/remotes/origin/{base_ref}");
    let mut cmd = git_cmd(repo);
    cmd.args(["fetch", "--no-tags", "--quiet", "origin", &refspec])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Ok(Err(err)) | Err(err) = tokio::time::timeout(timeout, cmd.status())
        .await
        .map_err(std::io::Error::other)
    {
        tracing::debug!(repo = %repo.display(), base_ref, "base ref refresh skipped: {err}");
    }
}

async fn merge_base(repo: &Path, base_ref: &str, head: &str) -> Result<String, DiffError> {
    let remote = format!("refs/remotes/origin/{base_ref}");
    let local = format!("refs/heads/{base_ref}");
    for candidate in [remote, local] {
        if let Ok(sha) = git_stdout(repo, &["merge-base", &candidate, head]).await
            && is_full_commit_sha(&sha)
        {
            return Ok(sha.to_ascii_lowercase());
        }
    }
    Err(DiffError::Unavailable(format!(
        "no merge-base between '{base_ref}' and {head} in the hub checkout"
    )))
}

/// Reads up to `limit` bytes of `git diff` stdout, returning `(text, clipped)`.
async fn read_diff(
    repo: &Path,
    base: &str,
    head: &str,
    limit: usize,
) -> Result<(String, bool), DiffError> {
    let mut cmd = git_cmd(repo);
    cmd.args([
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--no-relative",
        "--find-renames",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        base,
        head,
        "--",
    ])
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
    let mut child = cmd
        .spawn()
        .map_err(|err| DiffError::Unavailable(format!("failed to run git diff: {err}")))?;
    let Some(mut stdout) = child.stdout.take() else {
        return Err(DiffError::Unavailable(
            "git diff produced no stdout".to_string(),
        ));
    };
    let read = async {
        let mut buf = Vec::with_capacity(64 * 1024);
        let mut chunk = vec![0_u8; 64 * 1024];
        let mut clipped = false;
        loop {
            let n = stdout.read(&mut chunk).await?;
            if n == 0 {
                break;
            }
            let room = limit.saturating_sub(buf.len());
            if n > room {
                buf.extend_from_slice(&chunk[..room]);
                clipped = true;
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        Ok::<_, std::io::Error>((buf, clipped))
    };
    let (buf, clipped) = tokio::time::timeout(GIT_TIMEOUT, read)
        .await
        .map_err(|_| DiffError::Unavailable("git diff timed out".to_string()))?
        .map_err(|err| DiffError::Unavailable(format!("failed to read git diff: {err}")))?;
    if clipped {
        let _ = child.start_kill();
    } else {
        let status = tokio::time::timeout(GIT_TIMEOUT, child.wait())
            .await
            .map_err(|_| DiffError::Unavailable("git diff timed out".to_string()))?
            .map_err(|err| DiffError::Unavailable(format!("git diff failed: {err}")))?;
        if !status.success() {
            return Err(DiffError::Unavailable(format!(
                "git diff exited with {status}"
            )));
        }
    }
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if clipped && let Some(idx) = text.rfind('\n') {
        // Drop the partial last line so it isn't parsed as a complete diff line.
        text.truncate(idx + 1);
    }
    Ok((text, clipped))
}

/// Bounds and redacts raw diff text exactly as a local diff is, flagging anything cut off at
/// [`MAX_RAW_DIFF_BYTES`].
#[must_use]
pub fn parse_raw_diff(text: &str, limits: DiffLimits) -> ParsedDiff {
    if text.len() <= MAX_RAW_DIFF_BYTES {
        return parse_unified_diff(text, limits);
    }
    // Cut after the last whole line that fits; `\n` is always a char boundary.
    let cut = text.as_bytes()[..MAX_RAW_DIFF_BYTES]
        .iter()
        .rposition(|b| *b == b'\n')
        .map_or(0, |idx| idx + 1);
    let mut parsed = parse_unified_diff(&text[..cut], limits);
    mark_clipped(&mut parsed);
    parsed
}

fn mark_clipped(parsed: &mut ParsedDiff) {
    parsed.truncated = true;
    if let Some(last) = parsed.files.last_mut() {
        last.truncated = true;
    }
}

/// How long a GitHub diff is served from memory before it's fetched again.
const GITHUB_DIFF_TTL: Duration = Duration::from_secs(300);
const GITHUB_DIFF_CACHE_ENTRIES: usize = 32;

/// A parsed diff fetched from GitHub.
#[derive(Debug)]
pub struct GithubDiff {
    /// Base branch of the pull request.
    pub base_ref: String,
    /// Merge-base commit.
    pub base_sha: String,
    /// The PR's head on GitHub when the diff was fetched.
    pub github_head_sha: String,
    /// Parsed, bounded and redacted diff.
    pub parsed: ParsedDiff,
}

/// Identifies one cached diff: project slug, repo, PR number and head SHA.
pub type GithubDiffKey = (String, String, u64, String);

/// Small in-memory cache so repeated views of one head don't call the GitHub API.
#[derive(Debug, Default)]
pub struct GithubDiffCache(Mutex<HashMap<GithubDiffKey, (Instant, Arc<GithubDiff>)>>);

impl GithubDiffCache {
    fn entries(&self) -> MutexGuard<'_, HashMap<GithubDiffKey, (Instant, Arc<GithubDiff>)>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Returns the diff for `key` if it was fetched recently.
    #[must_use]
    pub fn get(&self, key: &GithubDiffKey) -> Option<Arc<GithubDiff>> {
        self.entries()
            .get(key)
            .filter(|(at, _)| at.elapsed() < GITHUB_DIFF_TTL)
            .map(|(_, diff)| Arc::clone(diff))
    }

    /// Stores `diff`, dropping expired entries and then the oldest one when full.
    pub fn insert(&self, key: GithubDiffKey, diff: Arc<GithubDiff>) {
        let mut entries = self.entries();
        entries.retain(|_, (at, _)| at.elapsed() < GITHUB_DIFF_TTL);
        if entries.len() >= GITHUB_DIFF_CACHE_ENTRIES
            && !entries.contains_key(&key)
            && let Some(oldest) = entries
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(k, _)| k.clone())
        {
            entries.remove(&oldest);
        }
        entries.insert(key, (Instant::now(), diff));
    }
}

/// Computes the bounded diff of `head` against its merge-base with `base_ref`.
///
/// # Errors
/// [`DiffError::Invalid`] for malformed input, [`DiffError::Unavailable`] when the hub can't
/// produce the diff locally.
pub async fn compute_local_diff(
    repo: &Path,
    base_ref: &str,
    head: &str,
    limits: DiffLimits,
) -> Result<LocalDiff, DiffError> {
    if !is_full_commit_sha(head) {
        return Err(DiffError::Invalid(format!(
            "head_sha '{head}' is not a full 40-character commit SHA"
        )));
    }
    if !is_safe_branch_name(base_ref) {
        return Err(DiffError::Invalid(format!(
            "invalid base branch name '{base_ref}'"
        )));
    }
    let head = head.to_ascii_lowercase();
    ensure_commit(repo, &head).await?;
    refresh_base_ref(repo, base_ref).await;
    let base_sha = merge_base(repo, base_ref, &head).await?;
    let (text, clipped) = read_diff(repo, &base_sha, &head, MAX_RAW_DIFF_BYTES).await?;
    let mut parsed = parse_unified_diff(&text, limits);
    if clipped {
        mark_clipped(&mut parsed);
    }
    Ok(LocalDiff { base_sha, parsed })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_refresh_is_throttled_per_repo_and_branch() {
        let repo = Path::new("/tmp/bridge-item-diff-throttle-test");
        assert!(base_refresh_due(repo, "main"));
        assert!(!base_refresh_due(repo, "main"));
        assert!(base_refresh_due(repo, "release/v1"));
        assert!(base_refresh_due(
            Path::new("/tmp/other-repo-throttle"),
            "main"
        ));
    }

    const FILE_HEADER: &str =
        "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -0,0 +1,1000000 @@\n";

    /// Limits that keep every line, so only the raw byte cap can cut anything.
    fn no_limits() -> DiffLimits {
        DiffLimits {
            max_files: usize::MAX,
            max_total_bytes: usize::MAX,
            max_lines_per_file: usize::MAX,
            max_line_chars: usize::MAX,
        }
    }

    #[test]
    fn raw_diff_at_the_cap_is_kept_whole() {
        let mut text = FILE_HEADER.to_string();
        text.push('+');
        text.push_str(&"x".repeat(MAX_RAW_DIFF_BYTES - text.len()));
        assert_eq!(text.len(), MAX_RAW_DIFF_BYTES);
        let parsed = parse_raw_diff(&text, no_limits());
        assert!(!parsed.truncated);
        assert!(!parsed.files[0].truncated);
        assert_eq!(parsed.total_additions, 1);
    }

    #[test]
    fn raw_diff_over_the_cap_is_cut_after_the_last_whole_line() {
        let line = format!("+{}\n", "x".repeat(1022));
        let mut text = FILE_HEADER.to_string();
        while text.len() <= MAX_RAW_DIFF_BYTES {
            text.push_str(&line);
        }
        let whole = (MAX_RAW_DIFF_BYTES - FILE_HEADER.len()) / line.len();
        // The hub reads one byte past the cap, which leaves a partial last line.
        for input in [&text[..], &text[..=MAX_RAW_DIFF_BYTES]] {
            let parsed = parse_raw_diff(input, no_limits());
            assert!(parsed.truncated);
            assert!(parsed.files[0].truncated);
            assert_eq!(parsed.total_additions, u32::try_from(whole).unwrap());
            let lines = &parsed.files[0].hunks[0].lines;
            assert_eq!(lines.len(), whole);
            assert!(lines.iter().all(|l| l.text.len() == 1022));
        }
    }

    #[test]
    fn raw_diff_over_the_cap_without_a_newline_is_empty_and_truncated() {
        // In `shifted` a multi-byte character straddles the cap, so slicing there would panic.
        let text = "é".repeat(MAX_RAW_DIFF_BYTES / 2 + 1);
        let shifted = format!("x{text}");
        for input in [text, shifted] {
            let parsed = parse_raw_diff(&input, DiffLimits::default());
            assert!(parsed.truncated);
            assert_eq!(parsed.files.len(), 0);
        }
    }

    fn cache_key(pr: u64) -> GithubDiffKey {
        ("penny".into(), "acme/penny".into(), pr, "c".repeat(40))
    }

    fn cached_diff() -> Arc<GithubDiff> {
        Arc::new(GithubDiff {
            base_ref: "main".into(),
            base_sha: "d".repeat(40),
            github_head_sha: "c".repeat(40),
            parsed: ParsedDiff::default(),
        })
    }

    #[test]
    fn github_diff_cache_evicts_only_the_oldest_entry_when_full() {
        let cache = GithubDiffCache::default();
        let max = u64::try_from(GITHUB_DIFF_CACHE_ENTRIES).unwrap();
        for pr in 0..max {
            cache.insert(cache_key(pr), cached_diff());
            // Keeps insertion times distinct on coarse clocks.
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!((0..max).all(|pr| cache.get(&cache_key(pr)).is_some()));

        // Replacing an entry in a full cache evicts nothing, and makes it the newest.
        cache.insert(cache_key(0), cached_diff());
        assert!((0..max).all(|pr| cache.get(&cache_key(pr)).is_some()));

        cache.insert(cache_key(max), cached_diff());
        assert_eq!(cache.entries().len(), GITHUB_DIFF_CACHE_ENTRIES);
        assert!(cache.get(&cache_key(1)).is_none());
        assert!((0..=max).all(|pr| pr == 1 || cache.get(&cache_key(pr)).is_some()));
    }

    #[test]
    fn branch_names_are_validated() {
        for ok in ["main", "release/v1.2", "feature_x-1"] {
            assert!(is_safe_branch_name(ok), "{ok}");
        }
        for bad in [
            "",
            "-main",
            "--upload-pack=x",
            "a..b",
            "/main",
            "main/",
            "a//b",
            "ma in",
            "a;b",
        ] {
            assert!(!is_safe_branch_name(bad), "{bad}");
        }
    }
}
