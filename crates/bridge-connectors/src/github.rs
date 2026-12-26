//! GitHub PR and cross-review bridge backed by the `gh` CLI.

pub(crate) mod parse;
mod runner;

use std::fmt;
use std::sync::Arc;

use bridge_core::{
    BridgeError, BridgeResult, BridgeStore, CreateItem, ItemKind, ItemStatus, Priority,
    ReviewRecord, SubmitReview, UpdateItem, WorkItem,
};
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use self::parse::GhPullRequest;
pub use self::parse::{
    GhStatusCheck, ParsedCrossReview, detect_author_model, format_cross_review_comment,
    parse_cross_review_comment, summarize_checks_status,
};
pub use self::runner::{CommandOutput, CommandRunner, SystemGhRunner};

const PR_LIST_JSON_FIELDS: &str =
    "number,title,url,headRefName,headRefOid,isDraft,body,statusCheckRollup";
const PR_VIEW_JSON_FIELDS: &str =
    "number,title,url,headRefName,headRefOid,isDraft,body,statusCheckRollup,comments";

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
    /// Current-head `CROSS-REVIEW:` GitHub comments imported into Bridge.
    pub reviews_imported: usize,
    /// Bridge work item IDs created or updated during this sync pass.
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

        for pr in prs {
            let item = self.upsert_pr(project_slug, &pr, &mut report).await?;
            if !pr.comments.is_empty() {
                report.reviews_imported += self.import_cross_review_comments(&item, &pr).await?;
            }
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

    async fn upsert_pr(
        &self,
        project_slug: &str,
        pr: &GhPullRequest,
        report: &mut SyncReport,
    ) -> BridgeResult<WorkItem> {
        let checks_status = summarize_checks_status(&pr.status_check_rollup);
        let author_model = detect_author_model(&pr.body, &pr.head_ref_name);

        if let Some(existing) = self.store.find_item_by_pr(project_slug, pr.number).await? {
            let (patch, reopened) = build_pr_update_patch(&existing, pr, checks_status);
            if reopened {
                report.reopened_for_review += 1;
            }
            if has_update(&patch) {
                let updated = self.store.update_item(&existing.id, patch).await?;
                report.updated += 1;
                report.item_ids.push(updated.id.clone());
                Ok(updated)
            } else {
                report.unchanged += 1;
                Ok(existing)
            }
        } else {
            let created = self
                .store
                .create_item(build_pr_create_input(
                    project_slug,
                    pr,
                    author_model,
                    checks_status,
                ))
                .await?;
            report.created += 1;
            report.item_ids.push(created.id.clone());
            Ok(created)
        }
    }

    async fn import_cross_review_comments(
        &self,
        item: &WorkItem,
        pr: &GhPullRequest,
    ) -> BridgeResult<usize> {
        let mut existing_reviews: Option<Vec<ReviewRecord>> = None;
        let mut imported = 0usize;

        for comment in &pr.comments {
            let Some(parsed) = parse_cross_review_comment(&comment.body) else {
                continue;
            };
            let Some(comment_sha) = parsed.head_sha.as_deref().and_then(non_empty) else {
                continue;
            };
            if !sha_matches(&pr.head_ref_oid, comment_sha) {
                debug!(
                    item_id = %item.id,
                    comment_sha,
                    head_sha = %pr.head_ref_oid,
                    "skipping stale GitHub CROSS-REVIEW comment"
                );
                continue;
            }

            let reviewer_id = parsed
                .reviewer_id
                .as_deref()
                .and_then(non_empty)
                .or_else(|| {
                    comment
                        .author
                        .as_ref()
                        .and_then(|actor| non_empty(&actor.login))
                })
                .unwrap_or("github-reviewer")
                .to_string();

            let reviews = if let Some(list) = existing_reviews.as_mut() {
                list
            } else {
                let loaded = self.store.list_reviews(&item.id).await?;
                existing_reviews.insert(loaded)
            };

            let already_recorded = reviews.iter().any(|rev| {
                let same_url = comment.url.as_deref().is_some_and(|url| {
                    !url.is_empty() && rev.github_comment_url.as_deref() == Some(url)
                });
                let same_reviewer_and_sha = rev.reviewer_id.eq_ignore_ascii_case(&reviewer_id)
                    && sha_matches(&rev.head_sha, comment_sha);
                same_url || same_reviewer_and_sha
            });
            if already_recorded {
                continue;
            }

            let summary = if parsed.summary.is_empty() {
                format!("Imported GitHub CROSS-REVIEW ({})", parsed.verdict)
            } else {
                parsed.summary
            };

            match self
                .store
                .submit_review(SubmitReview {
                    item_id: item.id.clone(),
                    reviewer_id,
                    reviewer_model: None,
                    head_sha: pr.head_ref_oid.clone(),
                    verdict: parsed.verdict,
                    summary,
                    findings: Vec::new(),
                    github_comment_url: comment.url.clone(),
                })
                .await
            {
                Ok(record) => {
                    reviews.push(record);
                    imported += 1;
                }
                Err(err) => {
                    warn!(
                        item_id = %item.id,
                        error = %err,
                        "failed to import GitHub CROSS-REVIEW comment"
                    );
                }
            }
        }

        Ok(imported)
    }
}

fn build_pr_create_input(
    project_slug: &str,
    pr: &GhPullRequest,
    author_model: &'static str,
    checks_status: Option<String>,
) -> CreateItem {
    let status = if pr.is_draft {
        ItemStatus::InProgress
    } else {
        ItemStatus::InReview
    };
    let author_id = pr
        .author
        .as_ref()
        .and_then(|actor| non_empty(&actor.login))
        .map_or_else(
            || {
                if author_model == "Unknown" {
                    "github".to_string()
                } else {
                    author_model.to_ascii_lowercase()
                }
            },
            str::to_string,
        );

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
    }
}

fn build_pr_update_patch(
    existing: &WorkItem,
    pr: &GhPullRequest,
    checks_status: Option<String>,
) -> (UpdateItem, bool) {
    let new_sha = non_empty(&pr.head_ref_oid);
    let sha_changed = match (existing.head_sha.as_deref(), new_sha) {
        (Some(old), Some(new)) => old != new,
        (None, Some(_)) => true,
        _ => false,
    };

    let mut patch = UpdateItem::default();
    if existing.title != pr.title && !pr.title.is_empty() {
        patch.title = Some(pr.title.clone());
    }
    if existing.description != pr.body {
        patch.description = Some(pr.body.clone());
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
    if checks_status.is_some() && existing.checks_status != checks_status {
        patch.checks_status = checks_status;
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
    } else if existing.status == ItemStatus::InProgress && !pr.is_draft {
        patch.status = Some(ItemStatus::InReview);
    }

    (patch, reopened)
}

fn non_empty(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(trimmed)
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
        || patch.branch.is_some()
        || patch.head_sha.is_some()
        || patch.checks_status.is_some()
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
