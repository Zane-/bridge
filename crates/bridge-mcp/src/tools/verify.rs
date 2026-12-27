//! `bridge_verify` / `bridge_verification_list`: hub-executed verification runs.
//!
//! Suites are defined by a human admin in project settings (`verify_suites`, admin-only REST);
//! they are never read from the commit under test, so a PR cannot change what "verified" means.
//! Agents only choose *which commit* to verify and optionally which configured suites. The hub
//! executes each suite's argv (no shell) in a throwaway detached worktree at the exact SHA with a
//! cleared environment, and records the outcome. When suites are configured, auto-merge requires
//! a passing run of every required suite at the PR head (see `merge::check_verification_gate`).

use bridge_core::{
    BridgeError, BridgeResult, CreateVerificationRun, UpdateVerificationRun, VerificationFilter,
    VerificationRun, VerificationState, VerifySuite, is_full_commit_sha,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tracing::warn;

use crate::state::{McpCaller, McpState};
use crate::tools::{parse_args, require_non_empty};

/// Request body shared by `bridge_verify` and `POST /api/verifications`.
#[derive(Debug, Clone, Deserialize)]
pub struct VerifyRequest {
    /// Owning project slug.
    #[serde(alias = "project")]
    pub project_slug: String,
    /// Full 40-char commit SHA to verify.
    pub sha: String,
    /// Optional subset of configured suite names (default: all).
    #[serde(default)]
    pub suites: Option<Vec<String>>,
    /// Re-run even when a queued/running/passed/skipped run already exists at this SHA.
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Deserialize)]
struct VerificationListArgs {
    #[serde(alias = "project")]
    project_slug: String,
    #[serde(default)]
    sha: Option<String>,
    #[serde(default)]
    suite: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

/// Loads the admin-configured suites for `project`, failing when none are configured.
async fn configured_suites(state: &McpState, project: &str) -> BridgeResult<Vec<VerifySuite>> {
    let suites = state
        .store
        .list_project_dispatch_settings()
        .await?
        .into_iter()
        .find(|s| s.project_slug.eq_ignore_ascii_case(project))
        .and_then(|s| s.verify_suites)
        .unwrap_or_default();
    if suites.is_empty() {
        return Err(BridgeError::Conflict(format!(
            "project '{project}' has no verify_suites configured; an admin must define them in project settings"
        )));
    }
    Ok(suites)
}

/// Picks the requested subset of `suites` (all when `names` is `None`/empty).
fn select_suites(
    suites: Vec<VerifySuite>,
    names: Option<&[String]>,
) -> BridgeResult<Vec<VerifySuite>> {
    let Some(names) = names.filter(|n| !n.is_empty()) else {
        return Ok(suites);
    };
    let mut picked = Vec::new();
    for raw in names {
        // Stored names are always lowercase (`[a-z0-9_-]`), so match requests case-insensitively.
        let name = raw.trim();
        let suite = suites
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| BridgeError::InvalidInput(format!("unknown verify suite '{name}'")))?;
        if !picked.iter().any(|p: &VerifySuite| p.name == suite.name) {
            picked.push(suite.clone());
        }
    }
    Ok(picked)
}

/// Returns the latest run of `suite` at `sha` that should be reused instead of re-running: one
/// with the same argv that is still queued/running or already satisfies the suite.
fn reusable_run<'a>(
    runs: &'a [VerificationRun],
    suite: &VerifySuite,
) -> Option<&'a VerificationRun> {
    runs.iter()
        .find(|r| r.suite == suite.name && r.command == suite.command)
        .filter(|r| {
            matches!(
                r.state,
                VerificationState::Queued | VerificationState::Running
            ) || suite.satisfied_by(r)
        })
}

pub(super) async fn handle_verify(
    state: &McpState,
    caller: &McpCaller,
    raw_args: Value,
) -> BridgeResult<Value> {
    let args: VerifyRequest = parse_args(raw_args)?;
    start_verifications(state, &caller.agent_id, args).await
}

/// Queues hub verification runs for `args.sha` (reusing live/satisfied runs unless `force`) and
/// hands them to [`crate::BridgeHooks::start_verification`]. `requested_by` must be the
/// authenticated caller. Returns `{project_slug, sha, started, reused, hint}`.
///
/// # Errors
/// Invalid SHA, unknown project or suite, no configured suites, or a runner start failure (in
/// which case the freshly queued runs are marked `error`).
pub async fn start_verifications(
    state: &McpState,
    requested_by: &str,
    args: VerifyRequest,
) -> BridgeResult<Value> {
    let project = require_non_empty("project_slug", &args.project_slug)?.to_ascii_lowercase();
    let sha = require_non_empty("sha", &args.sha)?.to_ascii_lowercase();
    if !is_full_commit_sha(&sha) {
        return Err(BridgeError::InvalidInput(
            "sha must be the full 40-character commit SHA".to_string(),
        ));
    }
    state
        .store
        .get_project(&project)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("project '{project}'")))?;
    let suites = select_suites(
        configured_suites(state, &project).await?,
        args.suites.as_deref(),
    )?;

    let existing = state
        .store
        .list_verification_runs(VerificationFilter {
            project_slug: Some(project.clone()),
            sha: Some(sha.clone()),
            suite: None,
            limit: Some(200),
        })
        .await?;

    let mut reused = Vec::new();
    let mut queued = Vec::new();
    for suite in suites {
        if !args.force
            && let Some(run) = reusable_run(&existing, &suite)
        {
            reused.push(run.clone());
            continue;
        }
        let run = state
            .store
            .create_verification_run(CreateVerificationRun {
                project_slug: project.clone(),
                sha: sha.clone(),
                suite: suite.name.clone(),
                command: suite.command.clone(),
                required: suite.required,
                requested_by: requested_by.to_string(),
            })
            .await?;
        queued.push((run, suite));
    }

    let started: Vec<VerificationRun> = queued.iter().map(|(run, _)| run.clone()).collect();
    if !queued.is_empty()
        && let Err(err) = state.hooks.start_verification(&project, &sha, queued).await
    {
        for run in &started {
            let update = UpdateVerificationRun {
                state: VerificationState::Error,
                log_tail: Some(format!("hub could not start verification: {err}")),
                ..UpdateVerificationRun::default()
            };
            if let Err(update_err) = state.store.update_verification_run(&run.id, update).await {
                warn!(run = %run.id, error = %update_err, "failed to mark verification run as errored");
            }
        }
        return Err(err);
    }

    Ok(json!({
        "project_slug": project,
        "sha": sha,
        "started": started,
        "reused": reused,
        "hint": "Runs execute hub-side in the background; poll bridge_verification_list (or watch verification_updated events) for results.",
    }))
}

pub(super) async fn handle_verification_list(
    state: &McpState,
    raw_args: Value,
) -> BridgeResult<Value> {
    let args: VerificationListArgs = parse_args(raw_args)?;
    let project = require_non_empty("project_slug", &args.project_slug)?.to_ascii_lowercase();
    let runs = state
        .store
        .list_verification_runs(VerificationFilter {
            project_slug: Some(project.clone()),
            sha: args.sha.map(|s| s.trim().to_ascii_lowercase()),
            suite: args.suite,
            limit: args.limit,
        })
        .await?;
    Ok(json!({ "project_slug": project, "runs": runs }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn suite(name: &str, cmd: &str) -> VerifySuite {
        VerifySuite {
            name: name.to_string(),
            command: vec![cmd.to_string()],
            timeout_secs: None,
            required: true,
            env: std::collections::BTreeMap::new(),
            link_paths: Vec::new(),
            paths: Vec::new(),
            npm_dirs: Vec::new(),
        }
    }

    fn run(suite: &str, cmd: &str, state: VerificationState) -> VerificationRun {
        VerificationRun {
            id: format!("{suite}-{state}"),
            project_slug: "bridge".to_string(),
            sha: "a".repeat(40),
            suite: suite.to_string(),
            command: vec![cmd.to_string()],
            required: true,
            state,
            exit_code: None,
            duration_ms: None,
            log_tail: String::new(),
            requested_by: "opus".to_string(),
            created_at: String::new(),
            started_at: None,
            finished_at: None,
        }
    }

    #[test]
    fn select_suites_filters_dedupes_and_rejects_unknown() {
        let all = vec![suite("rust", "cargo"), suite("app", "npm")];
        assert_eq!(select_suites(all.clone(), None).unwrap().len(), 2);
        let picked =
            select_suites(all.clone(), Some(&["app".to_string(), " APP ".to_string()])).unwrap();
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].name, "app");
        assert!(select_suites(all, Some(&["nope".to_string()])).is_err());
    }

    #[test]
    fn reuse_only_live_or_satisfied_runs_with_the_same_argv() {
        let s = suite("rust", "cargo");
        let passed = [run("rust", "cargo", VerificationState::Passed)];
        assert!(reusable_run(&passed, &s).is_some());
        let failed = [run("rust", "cargo", VerificationState::Failed)];
        assert!(reusable_run(&failed, &s).is_none());
        let changed = [run("rust", "make", VerificationState::Passed)];
        assert!(reusable_run(&changed, &s).is_none());
        // Newest-first: a newer failure shadows an older pass.
        let mixed = [
            run("rust", "cargo", VerificationState::Failed),
            run("rust", "cargo", VerificationState::Passed),
        ];
        assert!(reusable_run(&mixed, &s).is_none());
        // A skip is reused only under the path filters it was recorded with.
        let mut filtered = suite("app", "npm");
        filtered.paths = vec!["app/**".to_string()];
        let mut skipped = [run("app", "npm", VerificationState::Skipped)];
        skipped[0].log_tail = filtered.skip_note();
        assert!(reusable_run(&skipped, &filtered).is_some());
        filtered.paths.push("web/**".to_string());
        assert!(reusable_run(&skipped, &filtered).is_none());
    }
}
