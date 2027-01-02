//! GitHub PR and cross-review bridge backed by the `gh` CLI.

pub(crate) mod parse;
mod runner;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use bridge_core::{
    AgentRole, BridgeError, BridgeResult, BridgeStore, CreateGitHubRepo, CreateItem,
    DefaultBranchChecks, FailedCheck, GitHubRepoInfo, ItemFilter, ItemKind, ItemStatus,
    MessageSource, PostMessage, PrMergeMethod, PrState, Priority, PullRequestChecks, ReviewRecord,
    ReviewVerdict, SYSTEM_AUTHOR_ID, SubmitReview, UpdateItem, WorkItem,
    ac_open_on_merge_children_external_ref, ac_open_on_merge_pr_external_ref,
    checks::MAX_CHECK_LOGS, failure_log_tail, has_unchecked_acceptance_criteria, now_rfc3339,
    parse_timestamp, redact_secrets,
};
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use self::parse::{
    GhCheckAnnotation, GhJobDetails, GhPrLifecycle, GhPullRequest, GhRestCheckRunsResponse,
    GhRestCombinedStatus, GhRestCommit, MAX_DEFAULT_BRANCH_FAILED_CHECKS,
    collect_failed_check_names, failed_checks, format_job_fallback_summary, is_trusted_association,
    sanitize_commit_summary,
};
pub use self::parse::{
    GhStatusCheck, ParsedCrossReview, detect_author_model, extract_task_refs,
    format_cross_review_comment, normalize_reviewer_identity, parse_bridge_branch_agent,
    parse_cross_review_comment, summarize_checks_status,
};
pub use self::runner::{CommandOutput, CommandRunner, SystemGhRunner};

const PR_LIST_JSON_FIELDS: &str = "number,title,url,headRefName,headRefOid,isDraft,body,statusCheckRollup,comments,reviews,mergeable,isCrossRepository";
const PR_VIEW_JSON_FIELDS: &str = "number,title,url,headRefName,headRefOid,isDraft,body,statusCheckRollup,comments,reviews,mergeable,isCrossRepository,state,mergedAt";
const PR_MERGED_LIST_JSON_FIELDS: &str = "number,mergedAt,headRefOid";
const PR_STATE_VIEW_JSON_FIELDS: &str = "number,state,mergedAt,headRefOid";
const PR_MERGE_VIEW_JSON_FIELDS: &str =
    "number,state,mergedAt,headRefOid,isDraft,headRefName,body,statusCheckRollup,isCrossRepository";
const PR_CREATE_LOOKUP_JSON_FIELDS: &str = "number,url,isDraft,headRefOid,baseRefName,headRefName";
const MAX_PR_TITLE_CHARS: usize = 256;
const MAX_PR_BODY_BYTES: usize = 64 * 1024;
/// Upper bound on a JSON response read by [`GitHubBridge::pr_diff`].
const MAX_API_JSON_BYTES: usize = 4 * 1024 * 1024;
/// A job log longer than this isn't read: only its start would arrive, not the failure.
const MAX_JOB_LOG_BYTES: usize = 8 * 1024 * 1024;
/// Delay before retrying a failed raw job-log fetch once.
const JOB_LOG_RETRY_DELAY: Duration = Duration::from_millis(250);

enum JobLogAttempt {
    Tail(String),
    TooLong,
    Unavailable,
}

/// Result returned by [`GitHubBridge::push_branch`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitBranchPush {
    /// Branch pushed (under `bridge/*`).
    pub branch: String,
    /// Exact 40-char commit SHA pushed.
    pub head_sha: String,
    /// Remote pushed to (`"origin"`).
    pub remote: String,
}

/// Result returned by [`GitHubBridge::create_branch_from_base`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitBranchCreate {
    /// Newly created local branch name (always under `bridge/*`).
    pub branch: String,
    /// Base branch resolved (`origin/<base>` preferred, else `<base>`).
    pub base: String,
    /// Exact 40-char base commit SHA the branch was cut from.
    pub base_sha: String,
}

/// Result returned by [`GitHubBridge::create_pr`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedPr {
    /// GitHub repository (`owner/repo`).
    pub repo: String,
    /// Pull request number.
    pub pr_number: u64,
    /// Pull request HTML URL.
    pub url: String,
    /// Head branch name.
    pub head: String,
    /// Base branch name.
    pub base: String,
    /// Current 40-char head commit SHA on GitHub.
    pub head_sha: String,
    /// Whether the PR is a draft.
    pub is_draft: bool,
    /// `true` when newly created, `false` when an open PR for `head` already existed.
    pub created: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GhPrSummary {
    number: u64,
    #[serde(default)]
    url: String,
    #[serde(default)]
    is_draft: bool,
    #[serde(default)]
    head_ref_oid: String,
    #[serde(default)]
    base_ref_name: String,
    #[serde(default)]
    head_ref_name: String,
}

fn pr_summary_to_created(
    repo: &str,
    pr: GhPrSummary,
    fallback_head: &str,
    fallback_base: &str,
    url_hint: Option<&str>,
    created: bool,
) -> CreatedPr {
    CreatedPr {
        repo: repo.to_string(),
        pr_number: pr.number,
        url: if pr.url.is_empty() {
            url_hint.unwrap_or("").to_string()
        } else {
            pr.url
        },
        head: if pr.head_ref_name.is_empty() {
            fallback_head.to_string()
        } else {
            pr.head_ref_name
        },
        base: if pr.base_ref_name.is_empty() {
            fallback_base.to_string()
        } else {
            pr.base_ref_name
        },
        head_sha: pr.head_ref_oid,
        is_draft: pr.is_draft,
        created,
    }
}

/// Validates a git branch name against refspec smuggling, flag injection, and invalid git refs.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `branch` is empty, over 200 chars, or contains
/// disallowed characters or git ref sequences.
pub fn validate_safe_branch_name(branch: &str) -> BridgeResult<String> {
    let trimmed = branch.trim();
    if trimmed.is_empty() || trimmed.len() > 200 {
        return Err(BridgeError::InvalidInput(
            "branch name must be 1..=200 characters".to_string(),
        ));
    }
    if trimmed.starts_with('-')
        || trimmed.starts_with('/')
        || trimmed.ends_with('/')
        || trimmed.starts_with('.')
        || trimmed.ends_with('.')
        || trimmed.contains("..")
        || trimmed.contains("//")
        || trimmed.contains("@{")
    {
        return Err(BridgeError::InvalidInput(format!(
            "invalid git branch name '{trimmed}'"
        )));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.'))
    {
        return Err(BridgeError::InvalidInput(format!(
            "branch name '{trimmed}' contains disallowed characters"
        )));
    }
    if trimmed.split('/').any(|seg| {
        seg.is_empty()
            || seg == "."
            || seg == ".."
            || std::path::Path::new(seg)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("lock"))
    }) {
        return Err(BridgeError::InvalidInput(format!(
            "invalid git branch segment in '{trimmed}'"
        )));
    }
    Ok(trimmed.to_string())
}

/// Live GitHub state of one pull request, as read before (and returned after) a gated merge.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)] // Independent facts GitHub reports about a PR
pub struct PrMergeState {
    /// GitHub repository (`owner/repo`).
    pub repo: String,
    /// Pull request number.
    pub pr_number: u64,
    /// `true` while the PR is open (neither merged nor closed).
    pub open: bool,
    /// `true` once the PR is merged.
    pub merged: bool,
    /// `true` while the PR is a draft.
    pub is_draft: bool,
    /// `true` unless GitHub says the head branch is in this repository, not a fork.
    #[serde(default)]
    pub is_fork: bool,
    /// Current head commit SHA on GitHub.
    pub head_sha: String,
    /// Bridge work items the PR's branch and body name (see [`extract_task_refs`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub task_refs: Vec<String>,
    /// Name of the PR's head branch on GitHub; empty if GitHub did not report one.
    #[serde(default)]
    pub head_branch: String,
    /// Summarized GitHub `statusCheckRollup` verdict (`"green"`, `"pending"`, `"failed"`), or
    /// `None` when no checks are attached to the pull request.
    #[serde(default)]
    pub checks_status: Option<String>,
    /// Number of entries in GitHub's `statusCheckRollup` for this pull request.
    #[serde(default)]
    pub checks_count: usize,
}

/// One PR head's diff as computed by GitHub, returned by [`GitHubBridge::pr_diff`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrDiff {
    /// Base branch of the pull request.
    pub base_ref: String,
    /// Merge-base commit the diff starts from.
    pub base_sha: String,
    /// The PR's current head on GitHub, which may differ from the head that was diffed.
    pub github_head_sha: String,
    /// Raw unified diff (not yet bounded or redacted).
    pub diff: String,
}

#[derive(Debug, Deserialize)]
struct GhRestPull {
    #[serde(default)]
    state: String,
    head: GhRestRef,
    base: GhRestRef,
}

#[derive(Debug, Deserialize)]
struct GhRestRef {
    #[serde(rename = "ref", default)]
    name: String,
    #[serde(default)]
    sha: String,
}

/// Returns `true` for an `owner/name` that is safe to place in a REST API path.
fn is_api_repo_path(repo: &str) -> bool {
    let safe = |part: &str| {
        !part.is_empty()
            && part != "."
            && part != ".."
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    };
    repo.split_once('/')
        .is_some_and(|(owner, name)| safe(owner) && safe(name))
}

/// Summary returned by [`GitHubBridge::sync_open_prs`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncReport {
    /// Target Bridge project slug.
    pub project_slug: String,
    /// GitHub repository (`owner/repo`).
    pub repo: String,
    /// Total pull requests fetched from GitHub.
    pub fetched: usize,
    /// New Bridge work items created.
    pub created: usize,
    /// Existing Bridge work items updated.
    pub updated: usize,
    /// Existing Bridge work items that required no changes.
    pub unchanged: usize,
    /// Items transitioned from `ChangesRequested` to `InReview` after a `head_sha` advance.
    pub reopened_for_review: usize,
    /// `CROSS-REVIEW:` GitHub comments and reviews imported into Bridge.
    pub reviews_imported: usize,
    /// Existing open PR items transitioned to `Merged`.
    #[serde(default)]
    pub merged: usize,
    /// Existing open PR items transitioned to `Closed` without merge.
    #[serde(default)]
    pub closed: usize,
    /// Parent/referenced non-PR work items automatically closed after their PRs merged.
    #[serde(default)]
    pub auto_completed_tasks: usize,
    /// Bridge work item IDs created, updated, or transitioned during this sync pass.
    pub item_ids: Vec<String>,
}

/// Bidirectional bridge between GitHub Pull Requests (`gh` CLI) and [`BridgeStore`].
pub struct GitHubBridge {
    store: Arc<dyn BridgeStore>,
    runner: Arc<dyn CommandRunner>,
}

impl fmt::Debug for GitHubBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitHubBridge").finish_non_exhaustive()
    }
}

impl GitHubBridge {
    /// Creates a new [`GitHubBridge`] with an injected [`CommandRunner`].
    #[must_use]
    pub fn new(store: Arc<dyn BridgeStore>, runner: Arc<dyn CommandRunner>) -> Self {
        Self { store, runner }
    }

    /// Creates a new [`GitHubBridge`] backed by the system `gh` binary.
    #[must_use]
    pub fn with_system_gh(store: Arc<dyn BridgeStore>) -> Self {
        Self::new(store, Arc::new(SystemGhRunner::new()))
    }

    /// Synchronizes open GitHub pull requests (or specific `pr_numbers`) into `project_slug`.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] for blank `project_slug`/`repo`,
    /// [`BridgeError::Connector`] when `gh` fails or returns malformed JSON, or any
    /// underlying [`BridgeStore`] error.
    pub async fn sync_open_prs(
        &self,
        project_slug: &str,
        repo: &str,
        pr_numbers: Option<&[u64]>,
    ) -> BridgeResult<SyncReport> {
        let project_slug = project_slug.trim();
        let repo = repo.trim();
        if project_slug.is_empty() {
            return Err(BridgeError::InvalidInput(
                "project_slug must not be empty".to_string(),
            ));
        }
        if repo.is_empty() {
            return Err(BridgeError::InvalidInput(
                "repo must not be empty".to_string(),
            ));
        }

        let prs = self.fetch_prs(repo, pr_numbers).await?;
        let mut report = SyncReport {
            project_slug: project_slug.to_string(),
            repo: repo.to_string(),
            fetched: prs.len(),
            ..SyncReport::default()
        };

        let mut open_pr_numbers = BTreeSet::new();
        for pr in prs {
            if !pr.is_merged() && !pr.is_closed_unmerged() {
                open_pr_numbers.insert(pr.number);
            }
            let item = self.upsert_pr(project_slug, &pr, &mut report).await?;
            if !pr.comments.is_empty() || !pr.reviews.is_empty() {
                report.reviews_imported += self.import_cross_reviews(&item, &pr).await?;
            }
        }

        if pr_numbers.is_none() {
            self.reconcile_closed_prs(project_slug, repo, &open_pr_numbers, &mut report)
                .await?;
            self.reconcile_parent_completions(project_slug, &mut report)
                .await?;
        }

        Ok(report)
    }

    /// Formats `review` using [`format_cross_review_comment`] and posts it to GitHub
    /// via `gh pr comment <pr_number> --repo <repo> --body-file -`.
    ///
    /// Returns the URL printed by `gh`.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] when `repo` is empty or `pr_number` is `0`,
    /// or [`BridgeError::Connector`] if `gh pr comment` fails.
    pub async fn post_cross_review(
        &self,
        repo: &str,
        pr_number: u64,
        review: &ReviewRecord,
    ) -> BridgeResult<String> {
        let repo = repo.trim();
        if repo.is_empty() {
            return Err(BridgeError::InvalidInput(
                "repo must not be empty".to_string(),
            ));
        }
        if pr_number == 0 {
            return Err(BridgeError::InvalidInput(
                "pr_number must be greater than zero".to_string(),
            ));
        }

        let body = format_cross_review_comment(review);
        let args = vec![
            "pr".to_string(),
            "comment".to_string(),
            pr_number.to_string(),
            "--repo".to_string(),
            repo.to_string(),
            "--body-file".to_string(),
            "-".to_string(),
        ];

        let output = self.runner.run("gh", &args, Some(&body)).await?;
        if !output.is_success() {
            return Err(BridgeError::Connector(format!(
                "gh pr comment failed for {repo}#{pr_number} (exit {}): {}",
                output.status_code,
                output.stderr.trim()
            )));
        }

        let url = output
            .stdout
            .lines()
            .rev()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("")
            .to_string();

        Ok(url)
    }

    /// Reads the live state of `repo#pr_number` (open/merged/draft and current head SHA).
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] for a blank `repo` or zero `pr_number`, or
    /// [`BridgeError::Connector`] when `gh pr view` fails or returns malformed JSON.
    pub async fn pr_state(&self, repo: &str, pr_number: u64) -> BridgeResult<PrMergeState> {
        let repo = validate_repo_and_pr(repo, pr_number)?;
        let args = vec![
            "pr".to_string(),
            "view".to_string(),
            pr_number.to_string(),
            "--repo".to_string(),
            repo.to_string(),
            "--json".to_string(),
            PR_MERGE_VIEW_JSON_FIELDS.to_string(),
        ];
        let output = self.runner.run("gh", &args, None).await?;
        if !output.is_success() {
            return Err(BridgeError::Connector(format!(
                "gh pr view failed for {repo}#{pr_number} (exit {}): {}",
                output.status_code,
                output.stderr.trim()
            )));
        }
        let pr: GhPrLifecycle = serde_json::from_str(&output.stdout).map_err(|err| {
            BridgeError::Connector(format!(
                "failed to parse gh pr view JSON for {repo}#{pr_number}: {err}"
            ))
        })?;
        Ok(PrMergeState {
            repo: repo.to_string(),
            pr_number: pr.number,
            open: !pr.is_merged() && !pr.is_closed_unmerged(),
            merged: pr.is_merged(),
            is_draft: pr.is_draft,
            is_fork: pr.is_cross_repository != Some(false),
            task_refs: extract_task_refs(&pr.head_ref_name, &pr.body),
            head_sha: pr.head_ref_oid,
            head_branch: pr.head_ref_name,
            checks_status: summarize_checks_status(&pr.status_check_rollup),
            checks_count: pr.status_check_rollup.len(),
        })
    }

    /// Reads the diff of `head_sha` against the base of `repo#pr_number` through the REST API.
    ///
    /// The diff is pinned to `head_sha` and to the merge-base GitHub resolves for it. An open PR
    /// is compared with its base branch; a merged or closed one with the base commit GitHub
    /// recorded, because the branch may already contain the head.
    ///
    /// At most `max_diff_bytes` of the diff are read. Pass one byte more than you can use, so a
    /// longer result means it was cut off.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] for malformed inputs and
    /// [`BridgeError::Connector`] when `gh api` fails (including diffs GitHub refuses as too
    /// large) or returns something unexpected.
    pub async fn pr_diff(
        &self,
        repo: &str,
        pr_number: u64,
        head_sha: &str,
        max_diff_bytes: usize,
    ) -> BridgeResult<PrDiff> {
        let repo = validate_repo_and_pr(repo, pr_number)?;
        if !is_api_repo_path(repo) {
            return Err(BridgeError::InvalidInput(format!(
                "repo '{repo}' is not an owner/name pair"
            )));
        }
        let head = head_sha.trim().to_ascii_lowercase();
        if !is_full_sha(&head) {
            return Err(BridgeError::InvalidInput(
                "head_sha must be the full 40-character commit SHA".to_string(),
            ));
        }

        let raw = self
            .gh_api(
                vec![format!("repos/{repo}/pulls/{pr_number}")],
                MAX_API_JSON_BYTES,
            )
            .await?;
        let pull: GhRestPull = serde_json::from_str(&raw).map_err(|err| {
            BridgeError::Connector(format!(
                "failed to parse GitHub PR JSON for {repo}#{pr_number}: {err}"
            ))
        })?;
        let recorded_base = pull.base.sha.trim().to_ascii_lowercase();
        let base = if pull.state == "open"
            && let Ok(branch) = validate_safe_branch_name(&pull.base.name)
        {
            branch
        } else if is_full_sha(&recorded_base) {
            recorded_base
        } else {
            return Err(BridgeError::Connector(format!(
                "GitHub returned no usable base for {repo}#{pr_number}"
            )));
        };

        // Only the merge-base is needed, so ask for as few commits as possible.
        let merge_base = self
            .gh_api(
                vec![
                    format!("repos/{repo}/compare/{base}...{head}?per_page=1"),
                    "--jq".to_string(),
                    ".merge_base_commit.sha".to_string(),
                ],
                MAX_API_JSON_BYTES,
            )
            .await?
            .trim()
            .to_ascii_lowercase();
        if !is_full_sha(&merge_base) {
            return Err(BridgeError::Connector(format!(
                "GitHub returned no merge-base for {repo}#{pr_number} at {head}"
            )));
        }

        let diff = self
            .gh_api(
                vec![
                    "-H".to_string(),
                    "Accept: application/vnd.github.diff".to_string(),
                    format!("repos/{repo}/compare/{merge_base}...{head}"),
                ],
                max_diff_bytes,
            )
            .await?;

        Ok(PrDiff {
            base_ref: pull.base.name,
            base_sha: merge_base,
            github_head_sha: pull.head.sha.to_ascii_lowercase(),
            diff,
        })
    }

    /// Reads the failed checks on `repo#pr_number`'s current head, with the end of the log of
    /// the first [`MAX_CHECK_LOGS`] GitHub Actions jobs, fetched together.
    ///
    /// A log that can't be read leaves a note on its check instead of failing the call.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] for malformed inputs and
    /// [`BridgeError::Connector`] when the PR's checks can't be read.
    pub async fn failed_checks(
        &self,
        repo: &str,
        pr_number: u64,
    ) -> BridgeResult<PullRequestChecks> {
        #[derive(Deserialize)]
        struct View {
            #[serde(rename = "headRefOid")]
            head_ref_oid: String,
            #[serde(default, rename = "statusCheckRollup")]
            status_check_rollup: Option<Vec<GhStatusCheck>>,
        }

        let repo = validate_repo_and_pr(repo, pr_number)?;
        if !is_api_repo_path(repo) {
            return Err(BridgeError::InvalidInput(format!(
                "repo '{repo}' is not an owner/name pair"
            )));
        }
        let args = [
            "pr",
            "view",
            &pr_number.to_string(),
            "--repo",
            repo,
            "--json",
            "headRefOid,statusCheckRollup",
        ]
        .map(str::to_string);
        let output = self
            .runner
            .run_read("gh", &args, MAX_API_JSON_BYTES)
            .await?;
        if !output.is_success() {
            return Err(BridgeError::Connector(format!(
                "gh pr view failed for {repo}#{pr_number} (exit {}): {}",
                output.status_code,
                first_stderr_line(&output.stderr)
            )));
        }
        let view: View = serde_json::from_str(&output.stdout).map_err(|err| {
            BridgeError::Connector(format!(
                "failed to parse gh pr view JSON for {repo}#{pr_number}: {err}"
            ))
        })?;

        let mut jobs = 0;
        let checks = failed_checks(repo, &view.status_check_rollup.unwrap_or_default());
        let reads = checks.into_iter().map(|(mut check, job)| {
            let job = match job {
                None => {
                    check.log_note =
                        Some("Not a GitHub Actions job of this repository.".to_string());
                    None
                }
                Some(_) if jobs >= MAX_CHECK_LOGS => {
                    check.log_note = Some("Too many failed checks to fetch every log.".to_string());
                    None
                }
                Some(job) => {
                    jobs += 1;
                    Some(job)
                }
            };
            async move {
                if let Some(job) = job {
                    self.read_job_log(repo, job, &mut check).await;
                }
                check
            }
        });
        Ok(PullRequestChecks {
            head_sha: view.head_ref_oid,
            failed: join_all(reads).await,
        })
    }

    /// Polls the latest CI status of `branch` (typically the repository's default branch) via
    /// GitHub's REST commit, check-runs, and combined status endpoints.
    ///
    /// Returns `Ok(None)` when the tip commit has neither check runs nor commit statuses.
    /// Summarizes all entries through [`summarize_checks_status`] (fail-closed on in-progress,
    /// missing, or unrecognized states), mapping `"failed"` to `"failing"`.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] for malformed `repo` or `branch`, or
    /// [`BridgeError::Connector`] when any `gh api` call fails or returns malformed data.
    pub async fn default_branch_checks(
        &self,
        repo: &str,
        branch: &str,
    ) -> BridgeResult<Option<DefaultBranchChecks>> {
        let repo = repo.trim();
        if !is_api_repo_path(repo) {
            return Err(BridgeError::InvalidInput(format!(
                "repo '{repo}' is not an owner/name pair"
            )));
        }
        let branch = validate_safe_branch_name(branch)?;

        let commit_raw = self
            .gh_api(
                vec![format!("repos/{repo}/commits/{branch}")],
                MAX_API_JSON_BYTES,
            )
            .await?;
        let commit: GhRestCommit = serde_json::from_str(&commit_raw).map_err(|err| {
            BridgeError::Connector(format!(
                "failed to parse GitHub commit JSON for {repo}@{branch}: {err}"
            ))
        })?;
        let sha = commit.sha.trim().to_ascii_lowercase();
        if !is_full_sha(&sha) {
            return Err(BridgeError::Connector(format!(
                "GitHub returned an invalid commit SHA for {repo}@{branch}"
            )));
        }
        let commit_summary = commit
            .commit
            .as_ref()
            .and_then(|details| sanitize_commit_summary(&details.message));

        let check_runs_raw = self
            .gh_api(
                vec![format!(
                    "repos/{repo}/commits/{sha}/check-runs?per_page=100"
                )],
                MAX_API_JSON_BYTES,
            )
            .await?;
        let check_runs: GhRestCheckRunsResponse =
            serde_json::from_str(&check_runs_raw).map_err(|err| {
                BridgeError::Connector(format!(
                    "failed to parse GitHub check-runs JSON for {repo}@{sha}: {err}"
                ))
            })?;

        let status_raw = self
            .gh_api(
                vec![format!("repos/{repo}/commits/{sha}/status")],
                MAX_API_JSON_BYTES,
            )
            .await?;
        let combined: GhRestCombinedStatus = serde_json::from_str(&status_raw).map_err(|err| {
            BridgeError::Connector(format!(
                "failed to parse GitHub commit status JSON for {repo}@{sha}: {err}"
            ))
        })?;

        let mut checks = Vec::with_capacity(check_runs.check_runs.len() + combined.statuses.len());
        checks.extend(check_runs.check_runs.into_iter().map(GhStatusCheck::from));
        checks.extend(combined.statuses.into_iter().map(GhStatusCheck::from));

        let Some(raw_status) = summarize_checks_status(&checks) else {
            return Ok(None);
        };
        let status = if raw_status == "failed" {
            "failing".to_string()
        } else {
            raw_status
        };
        let failed_checks = collect_failed_check_names(&checks, MAX_DEFAULT_BRANCH_FAILED_CHECKS);

        Ok(Some(DefaultBranchChecks {
            branch,
            sha,
            status,
            failed_checks,
            commit_summary,
            checked_at: Some(now_rfc3339()),
        }))
    }

    /// Puts the end of Actions job `job`'s log on `check`, falling back across three tiers:
    /// 1. `gh api repos/{repo}/actions/jobs/{job}/logs` (retrying once after 250ms on error),
    /// 2. `gh run view --job <job> --repo <repo> --log-failed` (filtered to failed steps),
    /// 3. Best-effort check-run annotations and failed job steps summary.
    async fn read_job_log(&self, repo: &str, job: u64, check: &mut FailedCheck) {
        let mut hit_size_cap = false;
        match self.read_primary_job_log(repo, job).await {
            JobLogAttempt::Tail(tail) => {
                check.log_tail = Some(tail);
                return;
            }
            JobLogAttempt::TooLong => hit_size_cap = true,
            JobLogAttempt::Unavailable => {}
        }

        match self.read_failed_step_job_log(repo, job).await {
            JobLogAttempt::Tail(tail) => {
                check.log_tail = Some(tail);
                return;
            }
            JobLogAttempt::TooLong => hit_size_cap = true,
            JobLogAttempt::Unavailable => {}
        }

        if let Some(summary) = self.read_job_annotations_and_steps(repo, job).await {
            check.log_tail = Some(summary);
            check.log_note = Some(
                "Raw job log unavailable; showing failed steps and check annotations.".to_string(),
            );
            return;
        }

        check.log_note = Some(if hit_size_cap {
            "The log is too long to read here.".to_string()
        } else {
            "GitHub didn't return this log.".to_string()
        });
    }

    async fn read_primary_job_log(&self, repo: &str, job: u64) -> JobLogAttempt {
        let log_endpoint = format!("repos/{repo}/actions/jobs/{job}/logs");
        let primary = match self
            .gh_api(vec![log_endpoint.clone()], MAX_JOB_LOG_BYTES)
            .await
        {
            Ok(log) => Ok(log),
            Err(err) => {
                debug!(
                    repo,
                    job,
                    error = %err,
                    "primary job log fetch failed; retrying once"
                );
                tokio::time::sleep(JOB_LOG_RETRY_DELAY).await;
                self.gh_api(vec![log_endpoint], MAX_JOB_LOG_BYTES).await
            }
        };
        match primary {
            Ok(log) if log.len() >= MAX_JOB_LOG_BYTES => {
                debug!(
                    repo,
                    job,
                    bytes = log.len(),
                    "raw job log exceeded size cap; falling back to --log-failed"
                );
                JobLogAttempt::TooLong
            }
            Ok(log) if !log.trim().is_empty() => {
                let tail = failure_log_tail(&log);
                if !tail.trim().is_empty() {
                    return JobLogAttempt::Tail(tail);
                }
                JobLogAttempt::Unavailable
            }
            Ok(_) => {
                debug!(
                    repo,
                    job, "raw job log was empty; falling back to --log-failed"
                );
                JobLogAttempt::Unavailable
            }
            Err(err) => {
                debug!(
                    repo,
                    job,
                    error = %err,
                    "raw job log retry failed; falling back to --log-failed"
                );
                JobLogAttempt::Unavailable
            }
        }
    }

    async fn read_failed_step_job_log(&self, repo: &str, job: u64) -> JobLogAttempt {
        let log_failed_args = vec![
            "run".to_string(),
            "view".to_string(),
            "--job".to_string(),
            job.to_string(),
            "--repo".to_string(),
            repo.to_string(),
            "--log-failed".to_string(),
        ];
        match self
            .runner
            .run_read("gh", &log_failed_args, MAX_JOB_LOG_BYTES)
            .await
        {
            Ok(output) if output.is_success() && output.stdout.len() >= MAX_JOB_LOG_BYTES => {
                debug!(
                    repo,
                    job,
                    bytes = output.stdout.len(),
                    "gh run view --log-failed exceeded size cap; falling back to annotations/steps"
                );
                JobLogAttempt::TooLong
            }
            Ok(output) if output.is_success() && !output.stdout.trim().is_empty() => {
                let tail = failure_log_tail(&output.stdout);
                if !tail.trim().is_empty() {
                    return JobLogAttempt::Tail(tail);
                }
                JobLogAttempt::Unavailable
            }
            Ok(output) => {
                debug!(
                    repo,
                    job,
                    exit = output.status_code,
                    stderr = first_stderr_line(&output.stderr),
                    "gh run view --log-failed returned no log; falling back to annotations/steps"
                );
                JobLogAttempt::Unavailable
            }
            Err(err) => {
                debug!(
                    repo,
                    job,
                    error = %err,
                    "gh run view --log-failed failed; falling back to annotations/steps"
                );
                JobLogAttempt::Unavailable
            }
        }
    }

    /// Best-effort fetch of check-run annotations and failed job steps when raw logs fail.
    async fn read_job_annotations_and_steps(&self, repo: &str, job: u64) -> Option<String> {
        let annotations = match self
            .gh_api(
                vec![format!(
                    "repos/{repo}/check-runs/{job}/annotations?per_page=30"
                )],
                MAX_API_JSON_BYTES,
            )
            .await
        {
            Ok(raw) => serde_json::from_str::<Vec<GhCheckAnnotation>>(&raw).unwrap_or_else(|err| {
                debug!(
                    repo,
                    job,
                    error = %err,
                    "failed to parse check-run annotations JSON"
                );
                Vec::new()
            }),
            Err(err) => {
                debug!(
                    repo,
                    job,
                    error = %err,
                    "best-effort check-run annotations fetch failed"
                );
                Vec::new()
            }
        };

        let steps = match self
            .gh_api(
                vec![format!("repos/{repo}/actions/jobs/{job}")],
                MAX_API_JSON_BYTES,
            )
            .await
        {
            Ok(raw) => serde_json::from_str::<GhJobDetails>(&raw).map_or_else(
                |err| {
                    debug!(repo, job, error = %err, "failed to parse job details JSON");
                    Vec::new()
                },
                |details| details.steps,
            ),
            Err(err) => {
                debug!(
                    repo,
                    job,
                    error = %err,
                    "best-effort job details fetch failed"
                );
                Vec::new()
            }
        };

        format_job_fallback_summary(&steps, &annotations)
    }

    /// Runs a read-only `gh api` request and returns at most `max_bytes` of its stdout.
    async fn gh_api(&self, request: Vec<String>, max_bytes: usize) -> BridgeResult<String> {
        let mut args = vec!["api".to_string()];
        args.extend(request);
        let output = self.runner.run_read("gh", &args, max_bytes).await?;
        if !output.is_success() {
            return Err(BridgeError::Connector(format!(
                "gh api failed (exit {}): {}",
                output.status_code,
                first_stderr_line(&output.stderr)
            )));
        }
        Ok(output.stdout)
    }

    /// Merges `repo#pr_number` only if GitHub's head is still exactly `expected_head_sha`.
    ///
    /// Re-reads the PR first (must be open, non-draft, head == `expected_head_sha`) and then runs
    /// `gh pr merge --match-head-commit <sha>`, so a push that lands between the check and the
    /// merge is rejected by GitHub. Never passes `--admin` (branch protection always applies) and
    /// never deletes the head branch (Bridge reuses per-scope branches).
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] for malformed inputs, [`BridgeError::Conflict`]
    /// when the PR is not open, is a draft, or its head moved, and [`BridgeError::Connector`]
    /// when `gh` fails.
    pub async fn merge_pr(
        &self,
        repo: &str,
        pr_number: u64,
        expected_head_sha: &str,
        method: PrMergeMethod,
    ) -> BridgeResult<PrMergeState> {
        let expected = expected_head_sha.trim().to_ascii_lowercase();
        if !is_full_sha(&expected) {
            return Err(BridgeError::InvalidInput(
                "head_sha must be the full 40-character commit SHA".to_string(),
            ));
        }
        let state = self.pr_state(repo, pr_number).await?;
        ensure_mergeable(&state, &expected)?;

        let args = vec![
            "pr".to_string(),
            "merge".to_string(),
            pr_number.to_string(),
            "--repo".to_string(),
            state.repo.clone(),
            format!("--{}", method.as_str()),
            "--match-head-commit".to_string(),
            expected.clone(),
        ];
        let output = self.runner.run("gh", &args, None).await?;
        if !output.is_success() {
            return Err(BridgeError::Connector(format!(
                "gh pr merge failed for {}#{pr_number} (exit {}): {}",
                state.repo,
                output.status_code,
                output.stderr.trim()
            )));
        }
        Ok(PrMergeState {
            open: false,
            merged: true,
            ..state
        })
    }

    /// Closes `repo#pr_number` without merging it. The head branch is kept.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] for malformed inputs and [`BridgeError::Connector`]
    /// when `gh` fails.
    pub async fn close_pr(&self, repo: &str, pr_number: u64) -> BridgeResult<()> {
        let repo = validate_repo_and_pr(repo, pr_number)?;
        self.run_pr_command(repo, pr_number, "close", &[]).await
    }

    /// Marks `repo#pr_number` ready for review, or turns it back into a draft.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] for malformed inputs and [`BridgeError::Connector`]
    /// when `gh` fails.
    pub async fn set_pr_draft(&self, repo: &str, pr_number: u64, draft: bool) -> BridgeResult<()> {
        let repo = validate_repo_and_pr(repo, pr_number)?;
        let flags: &[&str] = if draft { &["--undo"] } else { &[] };
        self.run_pr_command(repo, pr_number, "ready", flags).await
    }

    /// Runs `gh pr <verb> <pr_number> --repo <repo> [flags]` (argv only, never a shell).
    async fn run_pr_command(
        &self,
        repo: &str,
        pr_number: u64,
        verb: &str,
        flags: &[&str],
    ) -> BridgeResult<()> {
        let mut args = vec![
            "pr".to_string(),
            verb.to_string(),
            pr_number.to_string(),
            "--repo".to_string(),
            repo.to_string(),
        ];
        args.extend(flags.iter().map(ToString::to_string));
        let output = self.runner.run("gh", &args, None).await?;
        if !output.is_success() {
            return Err(BridgeError::Connector(format!(
                "gh pr {verb} failed for {repo}#{pr_number} (exit {}): {}",
                output.status_code,
                first_stderr_line(&output.stderr)
            )));
        }
        Ok(())
    }

    /// Creates a new GitHub repository with `gh repo create` (argv only, never a shell).
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] for an invalid spec, [`BridgeError::Conflict`]
    /// when the repository already exists, and [`BridgeError::Connector`] when `gh` fails
    /// (with only the first line of its stderr).
    pub async fn create_repo(&self, spec: CreateGitHubRepo) -> BridgeResult<GitHubRepoInfo> {
        let spec = spec.normalized()?;
        let output = self.runner.run("gh", &spec.gh_create_args(), None).await?;
        if !output.is_success() {
            let first_line = first_stderr_line(&output.stderr);
            if first_line.to_ascii_lowercase().contains("already exists") {
                return Err(BridgeError::Conflict(format!(
                    "GitHub repository {} already exists",
                    spec.full_name()
                )));
            }
            return Err(BridgeError::Connector(format!(
                "gh repo create failed for {} (exit {}): {first_line}",
                spec.full_name(),
                output.status_code
            )));
        }
        let url = output
            .stdout
            .lines()
            .map(str::trim)
            .find(|l| l.starts_with("https://github.com/"))
            .map_or_else(
                || format!("https://github.com/{}", spec.full_name()),
                str::to_string,
            );
        Ok(GitHubRepoInfo {
            full_name: spec.full_name(),
            url,
            visibility: spec.visibility,
        })
    }

    /// Clones `owner/name` into `dest` with `gh repo clone` (argv only). `dest` must be an
    /// absolute path that does not exist yet.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] for a relative path or invalid repo name,
    /// [`BridgeError::Conflict`] when `dest` already exists, and [`BridgeError::Connector`]
    /// when `gh` fails.
    pub async fn clone_repo(&self, full_name: &str, dest: &std::path::Path) -> BridgeResult<()> {
        let valid_name = full_name.split_once('/').is_some_and(|(owner, name)| {
            bridge_core::github_repo::is_valid_github_owner(owner)
                && bridge_core::github_repo::is_valid_github_repo_name(name)
        });
        if !valid_name {
            return Err(BridgeError::InvalidInput(format!(
                "invalid repository name {full_name:?}"
            )));
        }
        if !dest.is_absolute() {
            return Err(BridgeError::InvalidInput(
                "clone destination must be an absolute path".to_string(),
            ));
        }
        if dest.exists() {
            return Err(BridgeError::Conflict(format!(
                "clone destination {} already exists",
                dest.display()
            )));
        }
        let args = vec![
            "repo".to_string(),
            "clone".to_string(),
            full_name.to_string(),
            dest.display().to_string(),
        ];
        let output = self.runner.run("gh", &args, None).await?;
        if !output.is_success() {
            return Err(BridgeError::Connector(format!(
                "gh repo clone failed for {full_name} (exit {}): {}",
                output.status_code,
                first_stderr_line(&output.stderr)
            )));
        }
        Ok(())
    }

    /// Pushes a local `bridge/*` branch in `repo_dir` to `origin` using an explicit
    /// `refs/heads/<branch>:refs/heads/<branch>` refspec (never force, never `--no-verify`).
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] for non-`bridge/*` or malformed branch names /
    /// invalid paths, [`BridgeError::NotFound`] if the local branch does not exist,
    /// [`BridgeError::Conflict`] if `expected_head_sha` does not match the local branch tip,
    /// or [`BridgeError::Connector`] when `git` fails.
    pub async fn push_branch(
        &self,
        repo_dir: &std::path::Path,
        branch: &str,
        expected_head_sha: Option<&str>,
    ) -> BridgeResult<GitBranchPush> {
        let branch = validate_safe_branch_name(branch)?;
        if !branch.starts_with("bridge/") {
            return Err(BridgeError::InvalidInput(format!(
                "refusing to push '{branch}': only 'bridge/*' branches may be pushed hub-side"
            )));
        }
        if !repo_dir.is_absolute() {
            return Err(BridgeError::InvalidInput(
                "repository directory must be an absolute path".to_string(),
            ));
        }
        if !repo_dir.join(".git").exists() {
            return Err(BridgeError::NotFound(format!(
                "git repository at '{}' not found",
                repo_dir.display()
            )));
        }
        let expected = match expected_head_sha.map(str::trim).filter(|s| !s.is_empty()) {
            Some(sha) => {
                let lower = sha.to_ascii_lowercase();
                if !is_full_sha(&lower) {
                    return Err(BridgeError::InvalidInput(
                        "expected_head_sha must be a full 40-character commit SHA".to_string(),
                    ));
                }
                Some(lower)
            }
            None => None,
        };

        let repo_arg = repo_dir.display().to_string();
        let ref_name = format!("refs/heads/{branch}");
        let rev_args = vec![
            "-C".to_string(),
            repo_arg.clone(),
            "rev-parse".to_string(),
            "--verify".to_string(),
            format!("{ref_name}^{{commit}}"),
        ];
        let rev_out = self.runner.run("git", &rev_args, None).await?;
        if !rev_out.is_success() {
            return Err(BridgeError::NotFound(format!(
                "local branch '{branch}' not found in '{}': {}",
                repo_dir.display(),
                first_stderr_line(&rev_out.stderr)
            )));
        }
        let head_sha = rev_out.stdout.trim().to_ascii_lowercase();
        if !is_full_sha(&head_sha) {
            return Err(BridgeError::Connector(format!(
                "unexpected git rev-parse output for '{branch}': '{head_sha}'"
            )));
        }
        if let Some(ref exp) = expected
            && head_sha != *exp
        {
            return Err(BridgeError::Conflict(format!(
                "branch '{branch}' is at '{head_sha}', not expected_head_sha '{exp}'"
            )));
        }

        let push_args = vec![
            "-C".to_string(),
            repo_arg,
            "push".to_string(),
            "--set-upstream".to_string(),
            "origin".to_string(),
            format!("{ref_name}:{ref_name}"),
        ];
        let push_out = self.runner.run("git", &push_args, None).await?;
        if !push_out.is_success() {
            return Err(BridgeError::Connector(format!(
                "git push failed for '{branch}' (exit {}): {}",
                push_out.status_code,
                first_stderr_line(&push_out.stderr)
            )));
        }

        Ok(GitBranchPush {
            branch,
            head_sha,
            remote: "origin".to_string(),
        })
    }

    /// Creates a new local `bridge/*` branch in `repo_dir` off `origin/<base>` (falling back to
    /// local `<base>`) without ever forcing or overwriting an existing branch.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] for non-`bridge/*` or malformed branch/base names
    /// or non-absolute paths, [`BridgeError::NotFound`] if the repository or base branch is
    /// missing, [`BridgeError::Conflict`] if `branch` already exists, or [`BridgeError::Connector`]
    /// if `git` fails.
    pub async fn create_branch_from_base(
        &self,
        repo_dir: &std::path::Path,
        branch: &str,
        base: &str,
    ) -> BridgeResult<GitBranchCreate> {
        let branch = validate_safe_branch_name(branch)?;
        if !branch.starts_with("bridge/") {
            return Err(BridgeError::InvalidInput(format!(
                "refusing to create '{branch}': only 'bridge/*' branches may be created hub-side"
            )));
        }
        let base = validate_safe_branch_name(base)?;
        if !repo_dir.is_absolute() {
            return Err(BridgeError::InvalidInput(
                "repository directory must be an absolute path".to_string(),
            ));
        }
        if !repo_dir.join(".git").exists() {
            return Err(BridgeError::NotFound(format!(
                "git repository at '{}' not found",
                repo_dir.display()
            )));
        }

        let repo_arg = repo_dir.display().to_string();
        let target_ref = format!("refs/heads/{branch}");
        let exists_args = vec![
            "-C".to_string(),
            repo_arg.clone(),
            "show-ref".to_string(),
            "--verify".to_string(),
            "--quiet".to_string(),
            target_ref,
        ];
        if self
            .runner
            .run("git", &exists_args, None)
            .await
            .is_ok_and(|out| out.is_success())
        {
            return Err(BridgeError::Conflict(format!(
                "branch '{branch}' already exists (hub never overwrites or force-resets branches)"
            )));
        }

        // Best-effort refresh of origin/<base> so fresh branches start at the latest default head.
        let remote_check = vec![
            "-C".to_string(),
            repo_arg.clone(),
            "remote".to_string(),
            "get-url".to_string(),
            "origin".to_string(),
        ];
        if self
            .runner
            .run("git", &remote_check, None)
            .await
            .is_ok_and(|out| out.is_success())
        {
            let fetch_args = vec![
                "-C".to_string(),
                repo_arg.clone(),
                "fetch".to_string(),
                "--no-tags".to_string(),
                "--quiet".to_string(),
                "origin".to_string(),
                format!("+refs/heads/{base}:refs/remotes/origin/{base}"),
            ];
            let _ = self.runner.run("git", &fetch_args, None).await;
        }

        let mut resolved_base = None;
        for (label, spec) in [
            (
                format!("origin/{base}"),
                format!("refs/remotes/origin/{base}^{{commit}}"),
            ),
            (base.clone(), format!("refs/heads/{base}^{{commit}}")),
        ] {
            let rev_args = vec![
                "-C".to_string(),
                repo_arg.clone(),
                "rev-parse".to_string(),
                "--verify".to_string(),
                "--quiet".to_string(),
                spec,
            ];
            if let Ok(out) = self.runner.run("git", &rev_args, None).await
                && out.is_success()
            {
                let sha = out.stdout.trim().to_ascii_lowercase();
                if is_full_sha(&sha) {
                    resolved_base = Some((label, sha));
                    break;
                }
            }
        }
        let Some((base_ref, base_sha)) = resolved_base else {
            return Err(BridgeError::NotFound(format!(
                "base branch '{base}' not found locally or on origin in '{}'",
                repo_dir.display()
            )));
        };

        let create_args = vec![
            "-C".to_string(),
            repo_arg,
            "branch".to_string(),
            "--".to_string(),
            branch.clone(),
            base_sha.clone(),
        ];
        let create_out = self.runner.run("git", &create_args, None).await?;
        if !create_out.is_success() {
            return Err(BridgeError::Connector(format!(
                "git branch failed for '{branch}' (exit {}): {}",
                create_out.status_code,
                first_stderr_line(&create_out.stderr)
            )));
        }

        Ok(GitBranchCreate {
            branch,
            base: base_ref,
            base_sha,
        })
    }

    /// Creates a GitHub pull request for `head` against `base` in `repo`, or returns the existing
    /// open pull request for `head` (idempotent).
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] for invalid repo, branch, title, or body, or
    /// [`BridgeError::Connector`] if `gh` fails or returns malformed JSON.
    pub async fn create_pr(
        &self,
        repo: &str,
        head: &str,
        base: &str,
        title: &str,
        body: &str,
        draft: bool,
    ) -> BridgeResult<CreatedPr> {
        let repo = repo.trim();
        let valid_repo = repo.split_once('/').is_some_and(|(owner, name)| {
            bridge_core::github_repo::is_valid_github_owner(owner)
                && bridge_core::github_repo::is_valid_github_repo_name(name)
        });
        if !valid_repo {
            return Err(BridgeError::InvalidInput(format!(
                "invalid GitHub repository '{repo}'"
            )));
        }
        let head = validate_safe_branch_name(head)?;
        if !head.starts_with("bridge/") {
            return Err(BridgeError::InvalidInput(format!(
                "refusing to create PR from '{head}': only 'bridge/*' head branches are allowed"
            )));
        }
        let base = validate_safe_branch_name(base)?;
        if head == base {
            return Err(BridgeError::InvalidInput(
                "head and base branches must differ".to_string(),
            ));
        }
        // Agents write these, and GitHub shows them to everyone who can see the repository.
        let (title, body) = (redact_secrets(title.trim()), redact_secrets(body));
        if title.is_empty()
            || title.chars().count() > MAX_PR_TITLE_CHARS
            || title.chars().any(char::is_control)
        {
            return Err(BridgeError::InvalidInput(format!(
                "PR title must be a non-empty single line (at most {MAX_PR_TITLE_CHARS} chars)"
            )));
        }
        if body.len() > MAX_PR_BODY_BYTES {
            return Err(BridgeError::InvalidInput(format!(
                "PR body exceeds {MAX_PR_BODY_BYTES} bytes"
            )));
        }

        if let Some(existing) = self.find_open_pr_by_head(repo, &head, &base).await? {
            if existing.is_draft && !draft {
                self.set_pr_draft(repo, existing.pr_number, false).await?;
                let mut ready_pr = existing;
                ready_pr.is_draft = false;
                return Ok(ready_pr);
            }
            return Ok(existing);
        }

        let mut create_args = vec![
            "pr".to_string(),
            "create".to_string(),
            "--repo".to_string(),
            repo.to_string(),
            "--head".to_string(),
            head.clone(),
            "--base".to_string(),
            base.clone(),
            "--title".to_string(),
            title,
            "--body-file".to_string(),
            "-".to_string(),
        ];
        if draft {
            create_args.push("--draft".to_string());
        }
        let create_out = self.runner.run("gh", &create_args, Some(&body)).await?;
        if !create_out.is_success() {
            return Err(BridgeError::Connector(format!(
                "gh pr create failed for {repo} ({head} -> {base}, exit {}): {}",
                create_out.status_code,
                first_stderr_line(&create_out.stderr)
            )));
        }

        let pr_url_hint = create_out
            .stdout
            .lines()
            .rev()
            .map(str::trim)
            .find(|l| l.starts_with("https://github.com/"))
            .unwrap_or(&head);

        self.view_created_pr_summary(repo, pr_url_hint, &head, &base)
            .await
    }

    async fn find_open_pr_by_head(
        &self,
        repo: &str,
        head: &str,
        base: &str,
    ) -> BridgeResult<Option<CreatedPr>> {
        let list_args = vec![
            "pr".to_string(),
            "list".to_string(),
            "--repo".to_string(),
            repo.to_string(),
            "--head".to_string(),
            head.to_string(),
            "--state".to_string(),
            "open".to_string(),
            "--limit".to_string(),
            "1".to_string(),
            "--json".to_string(),
            PR_CREATE_LOOKUP_JSON_FIELDS.to_string(),
        ];
        let list_out = self.runner.run("gh", &list_args, None).await?;
        if !list_out.is_success() {
            return Ok(None);
        }
        let Ok(existing) = serde_json::from_str::<Vec<GhPrSummary>>(&list_out.stdout) else {
            return Ok(None);
        };
        Ok(existing
            .into_iter()
            .next()
            .map(|pr| pr_summary_to_created(repo, pr, head, base, None, false)))
    }

    async fn view_created_pr_summary(
        &self,
        repo: &str,
        pr_url_hint: &str,
        head: &str,
        base: &str,
    ) -> BridgeResult<CreatedPr> {
        let view_args = vec![
            "pr".to_string(),
            "view".to_string(),
            pr_url_hint.to_string(),
            "--repo".to_string(),
            repo.to_string(),
            "--json".to_string(),
            PR_CREATE_LOOKUP_JSON_FIELDS.to_string(),
        ];
        let view_out = self.runner.run("gh", &view_args, None).await?;
        if !view_out.is_success() {
            return Err(BridgeError::Connector(format!(
                "PR was created at '{pr_url_hint}', but gh pr view failed (exit {}): {}",
                view_out.status_code,
                first_stderr_line(&view_out.stderr)
            )));
        }
        let pr: GhPrSummary = serde_json::from_str(&view_out.stdout).map_err(|err| {
            BridgeError::Connector(format!(
                "failed to parse gh pr view JSON for '{pr_url_hint}': {err}"
            ))
        })?;
        Ok(pr_summary_to_created(
            repo,
            pr,
            head,
            base,
            Some(pr_url_hint),
            true,
        ))
    }

    async fn fetch_prs(
        &self,
        repo: &str,
        pr_numbers: Option<&[u64]>,
    ) -> BridgeResult<Vec<GhPullRequest>> {
        if let Some(numbers) = pr_numbers {
            let mut prs = Vec::with_capacity(numbers.len());
            for &num in numbers {
                if num == 0 {
                    return Err(BridgeError::InvalidInput(
                        "pr_number must be greater than zero".to_string(),
                    ));
                }
                let args = vec![
                    "pr".to_string(),
                    "view".to_string(),
                    num.to_string(),
                    "--repo".to_string(),
                    repo.to_string(),
                    "--json".to_string(),
                    PR_VIEW_JSON_FIELDS.to_string(),
                ];
                let output = self.runner.run("gh", &args, None).await?;
                if !output.is_success() {
                    return Err(BridgeError::Connector(format!(
                        "gh pr view failed for {repo}#{num} (exit {}): {}",
                        output.status_code,
                        output.stderr.trim()
                    )));
                }
                let pr: GhPullRequest = serde_json::from_str(&output.stdout).map_err(|err| {
                    BridgeError::Connector(format!(
                        "failed to parse gh pr view JSON for {repo}#{num}: {err}"
                    ))
                })?;
                prs.push(pr);
            }
            return Ok(prs);
        }

        let args = vec![
            "pr".to_string(),
            "list".to_string(),
            "--repo".to_string(),
            repo.to_string(),
            "--state".to_string(),
            "open".to_string(),
            "--limit".to_string(),
            "50".to_string(),
            "--json".to_string(),
            PR_LIST_JSON_FIELDS.to_string(),
        ];
        let output = self.runner.run("gh", &args, None).await?;
        if !output.is_success() {
            return Err(BridgeError::Connector(format!(
                "gh pr list failed for {repo} (exit {}): {}",
                output.status_code,
                output.stderr.trim()
            )));
        }
        serde_json::from_str(&output.stdout).map_err(|err| {
            BridgeError::Connector(format!("failed to parse gh pr list JSON for {repo}: {err}"))
        })
    }

    async fn resolve_unique_parent_id(
        &self,
        project_slug: &str,
        branch: &str,
        body: &str,
        self_id: Option<&str>,
    ) -> BridgeResult<Option<String>> {
        let Some(candidate) = parse::extract_linked_item_ref(branch, body) else {
            return Ok(None);
        };
        let project_items = self
            .store
            .list_items(ItemFilter {
                project_slug: Some(project_slug.to_string()),
                ..Default::default()
            })
            .await?;
        Ok(
            match_unique_task_target(&project_items, &candidate, self_id, true)
                .map(|item| item.id.clone()),
        )
    }

    /// Posts one deduplicated `[Open ACs Remaining]` system note in `item:<id>` listing every
    /// unchecked acceptance criterion (defanged against `@mention` injection).
    async fn post_open_acs_remaining_note(
        &self,
        item: &WorkItem,
        trigger_summary: &str,
        external_ref: String,
    ) -> BridgeResult<()> {
        if self
            .store
            .message_exists_by_external_ref(MessageSource::System, &external_ref)
            .await?
        {
            return Ok(());
        }
        let unchecked: Vec<String> = item
            .acceptance_criteria
            .iter()
            .filter(|ac| !ac.done)
            .map(|ac| {
                let defanged = defang_mentions(ac.text.trim()).replace(['\r', '\n'], " ");
                format!("- [ ] {defanged}")
            })
            .collect();
        if unchecked.is_empty() {
            return Ok(());
        }
        let noun = if unchecked.len() == 1 {
            "criterion"
        } else {
            "criteria"
        };
        let body = format!(
            "[Open ACs Remaining] {trigger_summary}, but this task still has {} unchecked acceptance {noun}, so it was kept open:\n{}\nCheck off the remaining acceptance criteria once verified, or close the task manually.",
            unchecked.len(),
            unchecked.join("\n"),
        );
        self.store
            .post_message(PostMessage {
                project_slug: item.project_slug.clone(),
                channel: format!("item:{}", item.id),
                author_id: SYSTEM_AUTHOR_ID.to_string(),
                author_display: Some("Bridge".to_string()),
                author_role: Some(AgentRole::Agent),
                body,
                mentions: Vec::new(),
                source: MessageSource::System,
                external_ref: Some(external_ref),
            })
            .await?;
        Ok(())
    }

    /// Closes any open non-PR tasks explicitly referenced by `Closes`/`Fixes`/`Resolves` in a
    /// merged PR body (e.g. stacked PRs shipping several tasks), provided those tasks do not have
    /// open child subtasks, an unrelated unmerged PR, or unchecked acceptance criteria.
    async fn close_referenced_tasks_on_merge(
        &self,
        project_slug: &str,
        pr_number: u64,
        pr_body: &str,
        report: &mut SyncReport,
    ) -> BridgeResult<()> {
        let refs = parse::extract_closing_item_refs(pr_body);
        if refs.is_empty() {
            return Ok(());
        }
        let project_items = self
            .store
            .list_items(ItemFilter {
                project_slug: Some(project_slug.to_string()),
                ..Default::default()
            })
            .await?;

        let mut closed_ids = BTreeSet::new();
        for ref_token in refs {
            let Some(target) = match_unique_task_target(&project_items, &ref_token, None, false)
            else {
                continue;
            };
            if !closed_ids.insert(target.id.clone()) {
                continue;
            }
            if matches!(target.status, ItemStatus::Merged | ItemStatus::Closed)
                || target.external_readonly
            {
                continue;
            }
            if let Some(other_pr) = target.pr_number
                && other_pr != pr_number
            {
                continue;
            }
            let has_open_children = project_items.iter().any(|child| {
                child.parent_id.as_deref() == Some(target.id.as_str())
                    && !matches!(child.status, ItemStatus::Merged | ItemStatus::Closed)
            });
            if has_open_children {
                continue;
            }
            if has_unchecked_acceptance_criteria(target) {
                let has_open_blockers = item_has_open_blockers(target, &project_items);
                let next_status = status_for_open_acs_after_merge(target, has_open_blockers);
                if let Some(status) = next_status {
                    let updated = self
                        .store
                        .update_item(
                            &target.id,
                            UpdateItem {
                                status: Some(status),
                                from_github_sync: true,
                                ..Default::default()
                            },
                        )
                        .await?;
                    report.updated += 1;
                    report.item_ids.push(updated.id);
                }
                self.post_open_acs_remaining_note(
                    target,
                    &format!("PR #{pr_number} merged"),
                    open_acs_pr_external_ref(&target.id, pr_number),
                )
                .await?;
                continue;
            }
            let updated = self
                .store
                .update_item(
                    &target.id,
                    UpdateItem {
                        status: Some(ItemStatus::Merged),
                        from_github_sync: true,
                        ..Default::default()
                    },
                )
                .await?;
            report.auto_completed_tasks += 1;
            report.item_ids.push(updated.id);
        }
        Ok(())
    }

    /// Idempotent safety sweep: closes any open top-level non-PR task whose children are all
    /// resolved (`Merged`/`Closed`) with at least one `Merged` child and no unchecked acceptance
    /// criteria.
    async fn reconcile_parent_completions(
        &self,
        project_slug: &str,
        report: &mut SyncReport,
    ) -> BridgeResult<()> {
        let items = self
            .store
            .list_items(ItemFilter {
                project_slug: Some(project_slug.to_string()),
                ..Default::default()
            })
            .await?;

        let mut children_by_parent: BTreeMap<&str, Vec<&WorkItem>> = BTreeMap::new();
        for item in &items {
            if let Some(pid) = item.parent_id.as_deref() {
                children_by_parent.entry(pid).or_default().push(item);
            }
        }

        for parent in &items {
            if parent.external_readonly
                || parent.pr_number.is_some()
                || matches!(parent.status, ItemStatus::Merged | ItemStatus::Closed)
            {
                continue;
            }
            let Some(children) = children_by_parent.get(parent.id.as_str()) else {
                continue;
            };
            if children.is_empty() {
                continue;
            }
            let all_resolved = children
                .iter()
                .all(|c| matches!(c.status, ItemStatus::Merged | ItemStatus::Closed));
            let any_merged = children.iter().any(|c| c.status == ItemStatus::Merged);
            if !all_resolved || !any_merged {
                continue;
            }
            if has_unchecked_acceptance_criteria(parent) {
                self.post_open_acs_remaining_note(
                    parent,
                    "All linked child items resolved",
                    ac_open_on_merge_children_external_ref(&parent.id),
                )
                .await?;
                continue;
            }
            let updated = self
                .store
                .update_item(
                    &parent.id,
                    UpdateItem {
                        status: Some(ItemStatus::Merged),
                        from_github_sync: true,
                        ..Default::default()
                    },
                )
                .await?;
            report.auto_completed_tasks += 1;
            report.item_ids.push(updated.id);
        }
        Ok(())
    }

    async fn fetch_has_open_blockers(&self, item: &WorkItem) -> BridgeResult<bool> {
        for bid in &item.blocked_by {
            let trimmed = bid.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(blocker) = self.store.get_item(trimmed).await?
                && !matches!(blocker.status, ItemStatus::Merged | ItemStatus::Closed)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn upsert_pr(
        &self,
        project_slug: &str,
        pr: &GhPullRequest,
        report: &mut SyncReport,
    ) -> BridgeResult<WorkItem> {
        let checks_status = summarize_checks_status(&pr.status_check_rollup);
        let author_model = detect_author_model(&pr.body, &pr.head_ref_name);
        // Parent linking below only picks one top-level task, which would let a goal's subtask PR
        // pass as unrelated, so remember everything the PR names.
        let task_refs = extract_task_refs(&pr.head_ref_name, &pr.body);
        if !task_refs.is_empty() {
            self.store
                .record_pr_task_refs(project_slug, pr.number, &task_refs)
                .await?;
        }

        if let Some(existing) = self.store.find_item_by_pr(project_slug, pr.number).await? {
            let kept_open_for_acs = pr.is_merged()
                && existing.kind != ItemKind::Pr
                && !existing.external_readonly
                && has_unchecked_acceptance_criteria(&existing);
            let has_open_blockers = if kept_open_for_acs {
                self.fetch_has_open_blockers(&existing).await?
            } else {
                false
            };
            let (mut patch, reopened) =
                build_pr_update_patch(&existing, pr, checks_status, has_open_blockers);
            if existing.kind == ItemKind::Pr && existing.parent_id.is_none() {
                patch.parent_id = self
                    .resolve_unique_parent_id(
                        project_slug,
                        &pr.head_ref_name,
                        &pr.body,
                        Some(&existing.id),
                    )
                    .await?;
            }
            if reopened {
                report.reopened_for_review += 1;
            }
            let status_transition = patch.status;
            let result = if has_update(&patch) {
                let updated = self.store.update_item(&existing.id, patch).await?;
                match status_transition {
                    Some(ItemStatus::Merged) => report.merged += 1,
                    Some(ItemStatus::Closed) => report.closed += 1,
                    _ => report.updated += 1,
                }
                report.item_ids.push(updated.id.clone());
                updated
            } else {
                report.unchanged += 1;
                existing
            };
            if kept_open_for_acs {
                self.post_open_acs_remaining_note(
                    &result,
                    &format!("PR #{} merged", pr.number),
                    open_acs_pr_external_ref(&result.id, pr.number),
                )
                .await?;
            }
            if pr.is_merged() {
                self.close_referenced_tasks_on_merge(project_slug, pr.number, &pr.body, report)
                    .await?;
            }
            Ok(result)
        } else {
            let mut input = build_pr_create_input(project_slug, pr, author_model, checks_status);
            input.parent_id = self
                .resolve_unique_parent_id(project_slug, &pr.head_ref_name, &pr.body, None)
                .await?;
            let mut created = self.store.create_item(input).await?;
            report.created += 1;
            let conflicts = conflicts_patch(&created, pr);
            if has_update(&conflicts) {
                created = self.store.update_item(&created.id, conflicts).await?;
            }
            report.item_ids.push(created.id.clone());
            if pr.is_merged() {
                self.close_referenced_tasks_on_merge(project_slug, pr.number, &pr.body, report)
                    .await?;
            }
            Ok(created)
        }
    }

    async fn collect_missing_open_prs(
        &self,
        existing_items: &[WorkItem],
        open_pr_numbers: &BTreeSet<u64>,
    ) -> BridgeResult<Vec<(u64, WorkItem)>> {
        let mut missing_open = Vec::new();
        for item in existing_items {
            if matches!(item.status, ItemStatus::Merged | ItemStatus::Closed) {
                continue;
            }
            let Some(pr_num) = item.pr_number else {
                continue;
            };
            if open_pr_numbers.contains(&pr_num) {
                continue;
            }
            let pr_already_terminal = item.pr_state.is_some_and(PrState::is_terminal);
            // A mirrored task stays open after its PR, so once its PR is recorded terminal and
            // it has left review there is nothing more to look up.
            if item.external_readonly && !is_reviewing(item.status) && pr_already_terminal {
                continue;
            }
            // A native task kept open on merge because of unchecked ACs has already been
            // reconciled once its PR is recorded merged, it has left review, and its
            // `[Open ACs Remaining]` note was posted.
            if item.kind != ItemKind::Pr
                && !item.external_readonly
                && has_unchecked_acceptance_criteria(item)
                && !is_reviewing(item.status)
                && item.pr_state == Some(PrState::Merged)
                && self
                    .store
                    .message_exists_by_external_ref(
                        MessageSource::System,
                        &open_acs_pr_external_ref(&item.id, pr_num),
                    )
                    .await?
            {
                continue;
            }
            missing_open.push((pr_num, item.clone()));
        }
        missing_open.sort_by_key(|(pr_num, _)| *pr_num);
        Ok(missing_open)
    }

    async fn resolve_closed_pr_lifecycle(
        &self,
        project_slug: &str,
        repo: &str,
        pr_num: u64,
        merged_by_num: &BTreeMap<u64, GhPrLifecycle>,
    ) -> (Option<ItemStatus>, Option<String>) {
        if let Some(merged) = merged_by_num.get(&pr_num).filter(|m| m.is_merged()) {
            return (
                Some(ItemStatus::Merged),
                non_empty(&merged.head_ref_oid).map(str::to_string),
            );
        }
        match self.fetch_pr_lifecycle(repo, pr_num).await {
            Ok(info) => {
                let status = if info.is_merged() {
                    Some(ItemStatus::Merged)
                } else if info.is_closed_unmerged() {
                    Some(ItemStatus::Closed)
                } else {
                    None
                };
                (status, non_empty(&info.head_ref_oid).map(str::to_string))
            }
            Err(err) => {
                warn!(
                    project_slug,
                    repo,
                    pr_number = pr_num,
                    error = %err,
                    "failed to check lifecycle state for PR absent from open list"
                );
                (None, None)
            }
        }
    }

    async fn reconcile_closed_prs(
        &self,
        project_slug: &str,
        repo: &str,
        open_pr_numbers: &BTreeSet<u64>,
        report: &mut SyncReport,
    ) -> BridgeResult<()> {
        // Scan ALL work items (not just `ItemKind::Pr`) so Tasks/Bugs/Designs with `pr_number`
        // attached via `bridge_pr_create(item_id=...)` also transition cleanly when merged/closed.
        let existing_items = self
            .store
            .list_items(ItemFilter {
                project_slug: Some(project_slug.to_string()),
                ..Default::default()
            })
            .await?;

        let missing_open = self
            .collect_missing_open_prs(&existing_items, open_pr_numbers)
            .await?;
        if missing_open.is_empty() {
            return Ok(());
        }

        let merged_by_num = self.fetch_recently_merged_prs(repo).await?;

        for (pr_num, item) in missing_open {
            let (next_status, new_sha) = self
                .resolve_closed_pr_lifecycle(project_slug, repo, pr_num, &merged_by_num)
                .await;
            let Some(status) = next_status else {
                continue;
            };

            let kept_open_for_acs = status == ItemStatus::Merged
                && item.kind != ItemKind::Pr
                && !item.external_readonly
                && has_unchecked_acceptance_criteria(&item);
            let has_open_blockers =
                kept_open_for_acs && item_has_open_blockers(&item, &existing_items);

            let next_pr_state = if status == ItemStatus::Merged {
                PrState::Merged
            } else {
                PrState::Closed
            };
            let mut patch = UpdateItem {
                status: status_after_pr(&item, status, has_open_blockers),
                pr_state: (item.pr_state != Some(next_pr_state)).then_some(next_pr_state),
                from_github_sync: true,
                ..Default::default()
            };
            if let Some(sha) = new_sha
                && item.head_sha.as_deref() != Some(sha.as_str())
            {
                patch.head_sha = Some(sha);
            }
            if item.is_draft {
                patch.is_draft = Some(false);
            }
            if item.has_conflicts == Some(true) {
                patch.has_conflicts = Some(false);
            }

            let did_update = has_update(&patch);
            let updated = if did_update {
                self.store.update_item(&item.id, patch).await?
            } else {
                item
            };
            match status {
                ItemStatus::Merged => {
                    if kept_open_for_acs {
                        if did_update {
                            report.updated += 1;
                            report.item_ids.push(updated.id.clone());
                        }
                        self.post_open_acs_remaining_note(
                            &updated,
                            &format!("PR #{pr_num} merged"),
                            open_acs_pr_external_ref(&updated.id, pr_num),
                        )
                        .await?;
                    } else {
                        report.merged += 1;
                        report.item_ids.push(updated.id.clone());
                    }
                    self.close_referenced_tasks_on_merge(
                        project_slug,
                        pr_num,
                        &updated.description,
                        report,
                    )
                    .await?;
                }
                ItemStatus::Closed => {
                    report.closed += 1;
                    report.item_ids.push(updated.id);
                }
                _ => {}
            }
        }

        Ok(())
    }

    async fn fetch_recently_merged_prs(
        &self,
        repo: &str,
    ) -> BridgeResult<BTreeMap<u64, GhPrLifecycle>> {
        let args = vec![
            "pr".to_string(),
            "list".to_string(),
            "--repo".to_string(),
            repo.to_string(),
            "--state".to_string(),
            "merged".to_string(),
            "--limit".to_string(),
            "30".to_string(),
            "--json".to_string(),
            PR_MERGED_LIST_JSON_FIELDS.to_string(),
        ];
        let output = self.runner.run("gh", &args, None).await?;
        if !output.is_success() {
            warn!(
                repo,
                exit = output.status_code,
                stderr = output.stderr.trim(),
                "gh pr list --state merged failed; falling back to per-PR state check"
            );
            return Ok(BTreeMap::new());
        }
        let list: Vec<GhPrLifecycle> = serde_json::from_str(&output.stdout).map_err(|err| {
            BridgeError::Connector(format!(
                "failed to parse gh pr list --state merged JSON for {repo}: {err}"
            ))
        })?;
        Ok(list.into_iter().map(|pr| (pr.number, pr)).collect())
    }

    async fn fetch_pr_lifecycle(&self, repo: &str, pr_number: u64) -> BridgeResult<GhPrLifecycle> {
        let args = vec![
            "pr".to_string(),
            "view".to_string(),
            pr_number.to_string(),
            "--repo".to_string(),
            repo.to_string(),
            "--json".to_string(),
            PR_STATE_VIEW_JSON_FIELDS.to_string(),
        ];
        let output = self.runner.run("gh", &args, None).await?;
        if !output.is_success() {
            return Err(BridgeError::Connector(format!(
                "gh pr view failed for {repo}#{pr_number} (exit {}): {}",
                output.status_code,
                output.stderr.trim()
            )));
        }
        serde_json::from_str(&output.stdout).map_err(|err| {
            BridgeError::Connector(format!(
                "failed to parse gh pr view lifecycle JSON for {repo}#{pr_number}: {err}"
            ))
        })
    }

    async fn import_cross_reviews(
        &self,
        item: &WorkItem,
        pr: &GhPullRequest,
    ) -> BridgeResult<usize> {
        let candidates = collect_cross_review_candidates(pr);
        if candidates.is_empty() {
            return Ok(0);
        }

        let mut reviews = self.store.list_reviews(&item.id).await?;
        let initial_reviews_len = reviews.len();
        let mut next_pos_by_reviewer: BTreeMap<String, usize> = BTreeMap::new();
        let mut imported = 0usize;
        // A mirrored task stays open after its pull request ends, so the item alone can't say.
        let is_terminal = matches!(item.status, ItemStatus::Merged | ItemStatus::Closed)
            || pr.is_merged()
            || pr.is_closed_unmerged();
        let mut desired_status = item.status;
        let mut observed_status = item.status;

        for candidate in candidates {
            if is_review_already_recorded(
                &item.id,
                &reviews,
                initial_reviews_len,
                &mut next_pos_by_reviewer,
                &candidate,
            ) {
                continue;
            }

            if !candidate.is_current_head {
                debug!(
                    item_id = %item.id,
                    comment_sha = %candidate.resolved_head_sha,
                    head_sha = %pr.head_ref_oid,
                    reviewer_id = %candidate.reviewer_id,
                    "importing older-head GitHub CROSS-REVIEW verdict"
                );
            }

            let verdict = candidate.verdict;
            let is_current_head = candidate.is_current_head;
            match self
                .store
                .submit_review(SubmitReview {
                    item_id: item.id.clone(),
                    reviewer_id: candidate.reviewer_id,
                    reviewer_model: candidate.reviewer_model,
                    head_sha: candidate.resolved_head_sha,
                    verdict,
                    summary: candidate.summary,
                    findings: Vec::new(),
                    github_comment_url: candidate.url,
                    from_github_sync: true,
                })
                .await
            {
                Ok(record) => {
                    reviews.push(record);
                    imported += 1;
                    match verdict {
                        ReviewVerdict::Approved => observed_status = ItemStatus::Approved,
                        ReviewVerdict::ChangesRequested => {
                            observed_status = ItemStatus::ChangesRequested;
                        }
                        ReviewVerdict::Commented => {}
                    }
                    if is_current_head && !is_terminal {
                        match verdict {
                            ReviewVerdict::Approved => desired_status = ItemStatus::Approved,
                            ReviewVerdict::ChangesRequested => {
                                desired_status = ItemStatus::ChangesRequested;
                            }
                            ReviewVerdict::Commented => {}
                        }
                    }
                }
                Err(err) => {
                    warn!(
                        item_id = %item.id,
                        error = %err,
                        "failed to import GitHub CROSS-REVIEW comment/review"
                    );
                }
            }
        }

        // Importing older-head reviews (or reviews on an already-merged/closed PR) must never
        // overwrite the item's live lifecycle status in the store.
        if imported > 0 && observed_status != desired_status {
            let _ = self
                .store
                .update_item(
                    &item.id,
                    UpdateItem {
                        status: Some(desired_status),
                        from_github_sync: true,
                        ..Default::default()
                    },
                )
                .await?;
        }

        Ok(imported)
    }
}

struct ReviewCandidate {
    is_current_head: bool,
    sort_timestamp_nanos: Option<i128>,
    raw_timestamp: String,
    source_order: usize,
    reviewer_id: String,
    reviewer_model: Option<String>,
    resolved_head_sha: String,
    verdict: ReviewVerdict,
    summary: String,
    url: Option<String>,
}

/// Checks whether `candidate` is already represented in `reviews` while preserving legitimate
/// verdict reversals (`CR -> Approved -> CR` or `Approved -> CR -> Approved`) on the same SHA.
///
/// - When both `candidate.url` and an existing review's `github_comment_url` are non-empty,
///   deduplication is decided strictly by exact URL equality.
/// - When either side lacks a URL (e.g. `gh pr list --json reviews` or a review originally
///   submitted via Bridge MCP/UI), we match chronologically against pre-existing reviews and
///   deduplicate consecutive identical verdicts against the latest review for
///   `(item_id, reviewer_id, head_sha)`.
fn is_review_already_recorded(
    item_id: &str,
    reviews: &[ReviewRecord],
    initial_reviews_len: usize,
    next_pos_by_reviewer: &mut BTreeMap<String, usize>,
    candidate: &ReviewCandidate,
) -> bool {
    let reviewer_key = candidate.reviewer_id.to_ascii_lowercase();
    let cand_url = candidate.url.as_deref().and_then(non_empty);

    if let Some(url) = cand_url
        && let Some(pos) = reviews
            .iter()
            .position(|rev| rev.github_comment_url.as_deref().and_then(non_empty) == Some(url))
    {
        let entry = next_pos_by_reviewer.entry(reviewer_key).or_insert(0);
        *entry = (*entry).max(pos + 1);
        return true;
    }

    let start = *next_pos_by_reviewer.get(&reviewer_key).unwrap_or(&0);
    if start < initial_reviews_len
        && let Some(rel_pos) = reviews[start..initial_reviews_len].iter().position(|rev| {
            let existing_url = rev.github_comment_url.as_deref().and_then(non_empty);
            let url_fallback_allowed = cand_url.is_none() || existing_url.is_none();
            url_fallback_allowed
                && rev.item_id == item_id
                && rev.reviewer_id.eq_ignore_ascii_case(&candidate.reviewer_id)
                && sha_matches(&rev.head_sha, &candidate.resolved_head_sha)
                && rev.verdict == candidate.verdict
        })
    {
        next_pos_by_reviewer.insert(reviewer_key, start + rel_pos + 1);
        return true;
    }

    if cand_url.is_none()
        && let Some(latest) = reviews.iter().rev().find(|rev| {
            rev.item_id == item_id
                && rev.reviewer_id.eq_ignore_ascii_case(&candidate.reviewer_id)
                && sha_matches(&rev.head_sha, &candidate.resolved_head_sha)
        })
        && latest.verdict == candidate.verdict
    {
        return true;
    }

    false
}

/// Collects the `CROSS-REVIEW` verdicts that repository members posted on `pr`. The reviewer named
/// in the text is only what its author claims, so these never count as an auto-merge approval.
fn collect_cross_review_candidates(pr: &GhPullRequest) -> Vec<ReviewCandidate> {
    let mut candidates = Vec::new();
    let mut order = 0usize;

    for comment in &pr.comments {
        if may_post_verdict(pr, &comment.body, comment.author_association.as_deref())
            && let Some(candidate) = build_review_candidate(
                pr,
                &comment.body,
                comment.author.as_ref().map(|a| a.login.as_str()),
                comment.url.as_deref(),
                comment.created_at.as_deref(),
                order,
            )
        {
            candidates.push(candidate);
        }
        order += 1;
    }

    for review in &pr.reviews {
        if may_post_verdict(pr, &review.body, review.author_association.as_deref())
            && let Some(candidate) = build_review_candidate(
                pr,
                &review.body,
                review.author.as_ref().map(|a| a.login.as_str()),
                review.url.as_deref(),
                review.submitted_at.as_deref(),
                order,
            )
        {
            candidates.push(candidate);
        }
        order += 1;
    }

    // Order older-head verdicts ahead of current-head verdicts, and chronologically within each,
    // so SQLite insertion order (`created_at ASC, rowid ASC`) matches logical timeline order.
    candidates.sort_by(|a, b| {
        a.is_current_head
            .cmp(&b.is_current_head)
            .then_with(|| a.sort_timestamp_nanos.cmp(&b.sort_timestamp_nanos))
            .then_with(|| a.raw_timestamp.cmp(&b.raw_timestamp))
            .then_with(|| a.source_order.cmp(&b.source_order))
    });

    candidates
}

/// Whether the author of `body` may post verdicts, logging any verdict this turns away.
fn may_post_verdict(pr: &GhPullRequest, body: &str, association: Option<&str>) -> bool {
    let trusted = is_trusted_association(association);
    if !trusted && parse_cross_review_comment(body).is_some() {
        warn!(
            pr_number = pr.number,
            association = association.unwrap_or("unknown"),
            "ignoring a GitHub CROSS-REVIEW verdict from outside the repository"
        );
    }
    trusted
}

fn build_review_candidate(
    pr: &GhPullRequest,
    body: &str,
    author_login: Option<&str>,
    url: Option<&str>,
    timestamp: Option<&str>,
    source_order: usize,
) -> Option<ReviewCandidate> {
    let parsed = parse_cross_review_comment(body)?;
    let comment_sha = parsed.head_sha.as_deref().and_then(non_empty)?;

    let is_current_head = sha_matches(&pr.head_ref_oid, comment_sha);
    let resolved_head_sha = if is_current_head {
        pr.head_ref_oid.trim().to_string()
    } else {
        comment_sha.to_string()
    };

    let raw_reviewer = parsed
        .reviewer_id
        .as_deref()
        .and_then(non_empty)
        .or_else(|| author_login.and_then(non_empty))
        .unwrap_or("github-reviewer");
    let (reviewer_id, reviewer_model) = normalize_reviewer_identity(raw_reviewer);

    let summary = if parsed.summary.is_empty() {
        format!("Imported GitHub CROSS-REVIEW ({})", parsed.verdict)
    } else {
        parsed.summary
    };

    let clean_ts = timestamp.and_then(non_empty).unwrap_or("");
    let sort_timestamp_nanos = if clean_ts.is_empty() {
        None
    } else {
        parse_timestamp(clean_ts)
            .ok()
            .map(jiff::Timestamp::as_nanosecond)
    };

    Some(ReviewCandidate {
        is_current_head,
        sort_timestamp_nanos,
        raw_timestamp: clean_ts.to_string(),
        source_order,
        reviewer_id,
        reviewer_model,
        resolved_head_sha,
        verdict: parsed.verdict,
        summary,
        url: url.and_then(non_empty).map(str::to_string),
    })
}

fn build_pr_create_input(
    project_slug: &str,
    pr: &GhPullRequest,
    author_model: &'static str,
    checks_status: Option<String>,
) -> CreateItem {
    let status = if pr.is_merged() {
        ItemStatus::Merged
    } else if pr.is_closed_unmerged() {
        ItemStatus::Closed
    } else if pr.is_draft {
        ItemStatus::InProgress
    } else {
        ItemStatus::InReview
    };
    let author_id = parse_bridge_branch_agent(&pr.head_ref_name)
        .map(str::to_string)
        .or_else(|| {
            pr.author
                .as_ref()
                .and_then(|actor| non_empty(&actor.login))
                .map(str::to_string)
        })
        .unwrap_or_else(|| {
            if author_model == "Unknown" {
                bridge_core::GITHUB_AUTHOR_ID.to_string()
            } else {
                author_model.to_ascii_lowercase()
            }
        });

    CreateItem {
        project_slug: project_slug.to_string(),
        external_id: Some(format!("GH-{}", pr.number)),
        title: pr.title.clone(),
        kind: ItemKind::Pr,
        status: Some(status),
        priority: Priority::P2,
        description: pr.body.clone(),
        author_id,
        author_model: Some(author_model.to_string()),
        pr_number: Some(pr.number),
        pr_url: non_empty(&pr.url).map(str::to_string),
        branch: non_empty(&pr.head_ref_name).map(str::to_string),
        head_sha: non_empty(&pr.head_ref_oid).map(str::to_string),
        checks_status,
        is_draft: pr.is_draft,
        // Fail closed: treat any PR without explicit `isCrossRepository == false` as a fork.
        is_fork: pr.is_cross_repository != Some(false),
        parent_id: None,
        blocked_by: Vec::new(),
        acceptance_criteria: Vec::new(),
        external_readonly: false,
        needs_human: false,
        milestone_id: None,
        from_github_sync: true,
        // Fork PRs (`isCrossRepository != Some(false)`) must never trigger CI autopilot wakeups
        // or `WorktreeEdit` agent turns.
        allow_checks_event: pr.is_cross_repository == Some(false),
    }
}

const fn is_reviewing(status: ItemStatus) -> bool {
    matches!(
        status,
        ItemStatus::InReview | ItemStatus::ChangesRequested | ItemStatus::Approved
    )
}

fn open_acs_pr_external_ref(item_id: &str, pr_number: u64) -> String {
    ac_open_on_merge_pr_external_ref(item_id, pr_number)
}

fn item_has_open_blockers(item: &WorkItem, project_items: &[WorkItem]) -> bool {
    item.blocked_by.iter().any(|bid| {
        project_items
            .iter()
            .find(|it| it.id == *bid)
            .is_some_and(|b| !matches!(b.status, ItemStatus::Merged | ItemStatus::Closed))
    })
}

/// Computes the open status for a non-PR task that still has unchecked acceptance criteria when
/// its PR (or a referencing PR) merges. Checks open blockers before claim state so a claimed
/// `Blocked` task with open blockers stays `Blocked`, and moves unclaimed reviewing statuses back
/// to `Ready`.
fn status_for_open_acs_after_merge(item: &WorkItem, has_open_blockers: bool) -> Option<ItemStatus> {
    let is_claimed = item
        .assignee_id
        .as_deref()
        .is_some_and(|a| !a.trim().is_empty());
    let desired = if has_open_blockers {
        if item.status == ItemStatus::Blocked || is_reviewing(item.status) {
            ItemStatus::Blocked
        } else {
            item.status
        }
    } else if is_claimed {
        ItemStatus::InProgress
    } else if item.status == ItemStatus::Blocked || is_reviewing(item.status) {
        ItemStatus::Ready
    } else {
        item.status
    };
    (item.status != desired).then_some(desired)
}

/// The status change, if any, for the item tracking a PR that ended as `finished` (merged or
/// closed). A mirrored task is only done once its file says so, so its PR just takes it out of
/// review. A native non-PR task with unchecked acceptance criteria stays open on merge.
fn status_after_pr(
    item: &WorkItem,
    finished: ItemStatus,
    has_open_blockers: bool,
) -> Option<ItemStatus> {
    if item.external_readonly {
        return is_reviewing(item.status).then_some(ItemStatus::InProgress);
    }
    if finished == ItemStatus::Merged
        && item.kind != ItemKind::Pr
        && has_unchecked_acceptance_criteria(item)
    {
        return status_for_open_acs_after_merge(item, has_open_blockers);
    }
    (item.status != finished).then_some(finished)
}

/// A sync patch that only records whether `pr` conflicts with its base branch, if that changed.
///
/// While GitHub is still working it out, the last answer stands, so a push that doesn't resolve a
/// conflict isn't mistaken for a new one. A finished PR has nothing left to resolve.
fn conflicts_patch(existing: &WorkItem, pr: &GhPullRequest) -> UpdateItem {
    let conflicts = if pr.is_merged() || pr.is_closed_unmerged() {
        existing.has_conflicts.map(|_| false)
    } else {
        pr.has_conflicts()
    };
    UpdateItem {
        has_conflicts: conflicts.filter(|c| existing.has_conflicts != Some(*c)),
        // Anyone can open a PR from a fork, under a branch name that makes an agent its author, so
        // those don't start agent turns.
        wake_author_on_conflicts: pr.is_cross_repository == Some(false),
        from_github_sync: true,
        ..Default::default()
    }
}

fn build_pr_update_patch(
    existing: &WorkItem,
    pr: &GhPullRequest,
    checks_status: Option<String>,
    has_open_blockers: bool,
) -> (UpdateItem, bool) {
    let new_sha = non_empty(&pr.head_ref_oid);
    let sha_changed = match (existing.head_sha.as_deref(), new_sha) {
        (Some(old), Some(new)) => old != new,
        (None, Some(_)) => true,
        _ => false,
    };

    let mut patch = conflicts_patch(existing, pr);
    // Fork PRs (`isCrossRepository != Some(false)`) must never emit `PrChecksChanged` or trigger
    // `autopilot-work:` agent turns.
    patch.allow_checks_event = pr.is_cross_repository == Some(false);
    // A mirrored task's title comes from its file, and its description isn't the PR's either.
    if !existing.external_readonly {
        // The store masks credentials, so compare with what it would keep.
        if existing.title != redact_secrets(&pr.title) && !pr.title.is_empty() {
            patch.title = Some(pr.title.clone());
        }
        if existing.description != redact_secrets(&pr.body) {
            patch.description = Some(pr.body.clone());
        }
    }
    if let Some(url) = non_empty(&pr.url)
        && existing.pr_url.as_deref() != Some(url)
    {
        patch.pr_url = Some(url.to_string());
    }
    if let Some(branch) = non_empty(&pr.head_ref_name)
        && existing.branch.as_deref() != Some(branch)
    {
        patch.branch = Some(branch.to_string());
    }
    if sha_changed {
        patch.head_sha = new_sha.map(str::to_string);
    }
    // On a new head, send the verdict even when it matches the old one: the store would otherwise
    // mark the item pending.
    if checks_status.is_some() && (sha_changed || existing.checks_status != checks_status) {
        patch.checks_status = checks_status;
    }
    let next_pr_state = if pr.is_merged() {
        PrState::Merged
    } else if pr.is_closed_unmerged() {
        PrState::Closed
    } else {
        PrState::Open
    };
    if existing.pr_state != Some(next_pr_state) {
        patch.pr_state = Some(next_pr_state);
    }
    let next_is_draft = if next_pr_state.is_terminal() {
        false
    } else {
        pr.is_draft
    };
    if existing.is_draft != next_is_draft {
        patch.is_draft = Some(next_is_draft);
    }
    let is_fork = pr.is_cross_repository != Some(false);
    if existing.is_fork != is_fork {
        patch.is_fork = Some(is_fork);
    }

    if pr.is_merged() {
        patch.status = status_after_pr(existing, ItemStatus::Merged, has_open_blockers);
        return (patch, false);
    }
    if pr.is_closed_unmerged() {
        patch.status = status_after_pr(existing, ItemStatus::Closed, has_open_blockers);
        return (patch, false);
    }

    let reopened = matches!(
        existing.status,
        ItemStatus::ChangesRequested | ItemStatus::Approved
    ) && sha_changed;
    if reopened {
        patch.status = Some(if pr.is_draft {
            ItemStatus::InProgress
        } else {
            ItemStatus::InReview
        });
    } else if !pr.is_draft
        && (existing.status == ItemStatus::InProgress
            // The file of a mirrored task can still say it hasn't been started.
            || (existing.external_readonly
                && matches!(existing.status, ItemStatus::Backlog | ItemStatus::Ready)))
    {
        patch.status = Some(ItemStatus::InReview);
    }

    (patch, reopened)
}

fn defang_mentions(text: &str) -> String {
    text.replace('@', "@\u{200B}")
}

fn non_empty(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn match_unique_task_target<'a>(
    project_items: &'a [WorkItem],
    token: &str,
    self_id: Option<&str>,
    require_top_level: bool,
) -> Option<&'a WorkItem> {
    let needle = token.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return None;
    }
    let mut matched: Option<&'a WorkItem> = None;
    for item in project_items {
        if item.kind == ItemKind::Pr || item.external_readonly {
            continue;
        }
        if self_id == Some(item.id.as_str()) {
            continue;
        }
        if require_top_level && item.parent_id.is_some() {
            continue;
        }
        let id_lower = item.id.to_ascii_lowercase();
        let is_match = if needle.len() == 36 {
            id_lower == needle
        } else {
            id_lower.starts_with(&needle)
        };
        if !is_match {
            continue;
        }
        if matched.is_some() {
            // Ambiguous prefix: refuse to guess.
            return None;
        }
        matched = Some(item);
    }
    matched
}

fn has_update(patch: &UpdateItem) -> bool {
    patch.title.is_some()
        || patch.kind.is_some()
        || patch.status.is_some()
        || patch.priority.is_some()
        || patch.description.is_some()
        || patch.external_id.is_some()
        || patch.pr_number.is_some()
        || patch.pr_url.is_some()
        || patch.pr_state.is_some()
        || patch.branch.is_some()
        || patch.head_sha.is_some()
        || patch.checks_status.is_some()
        || patch.is_draft.is_some()
        || patch.is_fork.is_some()
        || patch.has_conflicts.is_some()
        || patch.parent_id.is_some()
        || patch.clear_parent
}

fn validate_repo_and_pr(repo: &str, pr_number: u64) -> BridgeResult<&str> {
    let repo = repo.trim();
    if repo.is_empty() {
        return Err(BridgeError::InvalidInput(
            "repo must not be empty".to_string(),
        ));
    }
    if pr_number == 0 {
        return Err(BridgeError::InvalidInput(
            "pr_number must be greater than zero".to_string(),
        ));
    }
    Ok(repo)
}

/// First non-empty stderr line, capped at 200 characters (keeps `gh` noise out of API errors).
fn first_stderr_line(stderr: &str) -> String {
    stderr
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("no error output")
        .chars()
        .take(200)
        .collect()
}

/// Returns `true` when `sha` is a full 40-character lowercase-or-uppercase hex commit SHA.
#[must_use]
pub fn is_full_sha(sha: &str) -> bool {
    sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit())
}

fn ensure_mergeable(state: &PrMergeState, expected_head_sha: &str) -> BridgeResult<()> {
    let pr = format!("{}#{}", state.repo, state.pr_number);
    if state.merged {
        return Err(BridgeError::Conflict(format!("{pr} is already merged")));
    }
    if !state.open {
        return Err(BridgeError::Conflict(format!("{pr} is closed")));
    }
    if state.is_draft {
        return Err(BridgeError::Conflict(format!(
            "{pr} is still a draft; mark it ready for review first"
        )));
    }
    if !state.head_sha.eq_ignore_ascii_case(expected_head_sha) {
        return Err(BridgeError::Conflict(format!(
            "{pr} head moved: approved {expected_head_sha}, GitHub has {}",
            state.head_sha
        )));
    }
    Ok(())
}

fn sha_matches(full_or_a: &str, short_or_b: &str) -> bool {
    let a = full_or_a.trim();
    let b = short_or_b.trim();
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let a_lower = a.to_ascii_lowercase();
    let b_lower = b.to_ascii_lowercase();
    a_lower.starts_with(&b_lower) || b_lower.starts_with(&a_lower)
}
