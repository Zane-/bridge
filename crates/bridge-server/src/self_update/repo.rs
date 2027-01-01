//! The Bridge checkout the hub updates from. It is only ever fast-forwarded.

use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::command::{Cmd, LineSink, Runner};

const LISTED_COMMITS: usize = 30;

/// A commit the running hub does not have yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Commit {
    pub sha: String,
    pub subject: String,
}

fn quiet() -> LineSink {
    Arc::new(|_| {})
}

async fn git(runner: &dyn Runner, dir: &Path, args: &[&str]) -> Result<String, String> {
    runner
        .run(Cmd::new("git", args.iter().copied(), dir), quiet())
        .await
        .map(|out| out.trim().to_string())
}

/// The branch updates come from: what GitHub calls the default, or `main`.
pub async fn default_branch(runner: &dyn Runner, dir: &Path) -> String {
    git(
        runner,
        dir,
        &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
    )
    .await
    .ok()
    .and_then(|name| name.strip_prefix("origin/").map(str::to_string))
    .unwrap_or_else(|| "main".to_string())
}

/// Why the checkout can't be fast-forwarded, or `None` if it can.
pub async fn blocker(runner: &dyn Runner, dir: &Path, branch: &str) -> Option<String> {
    let shown = dir.display();
    match git(runner, dir, &["rev-parse", "--abbrev-ref", "HEAD"]).await {
        Err(err) => return Some(format!("{shown} is not a usable git checkout: {err}")),
        Ok(current) if current != branch => {
            return Some(format!(
                "{shown} is on `{current}`. Switch it to `{branch}` to update from here."
            ));
        }
        Ok(_) => {}
    }
    match git(
        runner,
        dir,
        &["status", "--porcelain", "--untracked-files=no"],
    )
    .await
    {
        Err(err) => Some(format!("could not check {shown} for local changes: {err}")),
        Ok(changes) if !changes.is_empty() => Some(format!(
            "{shown} has uncommitted changes. Commit or undo them to update from here."
        )),
        Ok(_) => None,
    }
}

pub async fn fetch(runner: &dyn Runner, dir: &Path, branch: &str) -> Result<(), String> {
    git(runner, dir, &["fetch", "--quiet", "origin", branch])
        .await
        .map(drop)
}

pub async fn fast_forward(runner: &dyn Runner, dir: &Path, branch: &str) -> Result<(), String> {
    let upstream = format!("origin/{branch}");
    git(runner, dir, &["merge", "--ff-only", "--quiet", &upstream])
        .await
        .map(drop)
}

pub async fn head(runner: &dyn Runner, dir: &Path) -> Result<String, String> {
    git(runner, dir, &["rev-parse", "HEAD"]).await
}

async fn log_since(
    runner: &dyn Runner,
    dir: &Path,
    from: &str,
    branch: &str,
) -> Result<String, String> {
    let limit = format!("--max-count={LISTED_COMMITS}");
    let range = format!("{from}..origin/{branch}");
    git(
        runner,
        dir,
        &["log", "--format=%h%x09%s", &limit, &range, "--"],
    )
    .await
}

/// Commits on `origin/<branch>` that the build at `running` lacks, newest first. Falls back to
/// what the checkout lacks when `running` is unknown to it.
pub async fn incoming(
    runner: &dyn Runner,
    dir: &Path,
    running: Option<&str>,
    branch: &str,
) -> Result<Vec<Commit>, String> {
    let out = match running {
        Some(sha) => match log_since(runner, dir, sha, branch).await {
            Ok(out) => out,
            Err(_) => log_since(runner, dir, "HEAD", branch).await?,
        },
        None => log_since(runner, dir, "HEAD", branch).await?,
    };
    Ok(out
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .map(|(sha, subject)| Commit {
            sha: sha.to_string(),
            subject: subject.to_string(),
        })
        .collect())
}
