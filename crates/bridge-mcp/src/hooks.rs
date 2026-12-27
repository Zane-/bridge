//! Optional external bridge hooks injected into [`crate::McpState`] by the server binary.
//!
//! Keeping this hook trait in `bridge-mcp` decouples the MCP layer from `bridge-connectors`.

use std::path::Path;

use async_trait::async_trait;
use bridge_core::{
    BridgeError, BridgeResult, CreateGitHubRepo, GitHubRepoInfo, PrMergeMethod, ReviewRecord,
    WorkItem,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Live GitHub state of one pull request, used to gate approval-bound merges.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestState {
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
    /// Current head commit SHA on GitHub.
    pub head_sha: String,
}

fn github_not_configured() -> BridgeError {
    BridgeError::Connector("GitHub bridge is not configured on this server".to_string())
}

/// Optional external integration hooks (e.g. GitHub PR sync and review mirroring).
#[async_trait]
pub trait BridgeHooks: Send + Sync {
    /// Synchronizes pull requests for `project`, optionally restricted to `pr_numbers`.
    async fn sync_github(&self, project: &str, pr_numbers: Option<Vec<u64>>)
    -> BridgeResult<Value>;

    /// Mirrors a Bridge [`ReviewRecord`] to GitHub for `item`, returning the comment URL if posted.
    async fn post_github_review(
        &self,
        item: &WorkItem,
        review: &ReviewRecord,
    ) -> BridgeResult<Option<String>>;

    /// Reads the live GitHub state of `pr_number` in `project`'s repository.
    async fn github_pr_state(
        &self,
        project: &str,
        pr_number: u64,
    ) -> BridgeResult<PullRequestState> {
        let _ = (project, pr_number);
        Err(github_not_configured())
    }

    /// Merges `pr_number` in `project`'s repository only if its head is exactly `head_sha`.
    ///
    /// Implementations must pin the merge to `head_sha` and must never bypass branch protection.
    /// Callers are responsible for authorization (see `bridge_pr_merge`).
    async fn merge_github_pr(
        &self,
        project: &str,
        pr_number: u64,
        head_sha: &str,
        method: PrMergeMethod,
    ) -> BridgeResult<PullRequestState> {
        let _ = (project, pr_number, head_sha, method);
        Err(github_not_configured())
    }

    /// Creates a new GitHub repository. Callers are responsible for authorization (admin-only).
    async fn create_github_repo(&self, spec: CreateGitHubRepo) -> BridgeResult<GitHubRepoInfo> {
        let _ = spec;
        Err(github_not_configured())
    }

    /// Clones `full_name` (`owner/name`) into the absolute, not-yet-existing `dest`.
    async fn clone_github_repo(&self, full_name: &str, dest: &Path) -> BridgeResult<()> {
        let _ = (full_name, dest);
        Err(github_not_configured())
    }
}

/// Default [`BridgeHooks`] implementation used when external bridges are disabled.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopBridgeHooks;

#[async_trait]
impl BridgeHooks for NoopBridgeHooks {
    async fn sync_github(
        &self,
        project: &str,
        _pr_numbers: Option<Vec<u64>>,
    ) -> BridgeResult<Value> {
        Ok(json!({
            "synced": false,
            "project": project,
            "message": "GitHub bridge is not configured on this server",
        }))
    }

    async fn post_github_review(
        &self,
        _item: &WorkItem,
        _review: &ReviewRecord,
    ) -> BridgeResult<Option<String>> {
        Ok(None)
    }
}
