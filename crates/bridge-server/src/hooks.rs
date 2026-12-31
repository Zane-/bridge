//! Bridge runtime status tracking and [`GitHubBridgeHooks`] adapter for `bridge-mcp` and REST.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use bridge_connectors::{GitHubBridge, PrMergeState, extract_task_refs};
use bridge_core::{
    AgentDispatchSettings, BridgeError, BridgeResult, BridgeStore, BuildLeaseSnapshot,
    CreateGitHubRepo, DefaultBranchChecks, GitHubRepoInfo, MemoryFilter, MemoryRecallHit,
    MemoryRecallMode, PrMergeMethod, ProjectDispatchSettings, ProjectMemory, PullRequestChecks,
    ReviewRecord, SkillMode, VerificationRun, VerifySuite, WorkItem, classify_checks_status,
    now_rfc3339,
};
use bridge_dispatch::{DispatchReloader, effective_agent_config};
use bridge_mcp::{
    BranchCreateResult, BranchPushResult, BridgeHooks, CreatePullRequestSpec, CreatedPullRequest,
    PullRequestDiff, PullRequestState,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::warn;

use crate::build_lease::BuildLeaseService;
pub(crate) use crate::default_branch_ci::sync_default_branch_checks;
use crate::default_branch_ci::{
    is_fresh_default_branch_checks, normalize_default_branch,
    record_and_notify_default_branch_checks,
};
use crate::item_diff::MAX_RAW_DIFF_BYTES;
use crate::memory::{EmbeddingConfig, MemoryEngine};
use crate::skill_engine::SkillEngine;
use crate::state::{DispatchBaseline, resolve_effective_build_priority};

/// Runtime health snapshot for the GitHub PR/review bridge.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubBridgeStatus {
    /// Whether GitHub integration is enabled or configured.
    pub enabled: bool,
    /// Whether the `gh` CLI binary was detected on `PATH`.
    pub connected: bool,
    /// Default or most recently synced `owner/repo`.
    pub repo: Option<String>,
    /// RFC 3339 UTC timestamp of the last successful sync.
    pub last_sync_at: Option<String>,
    /// Most recent sync error message, cleared on next successful sync.
    pub error: Option<String>,
    /// Latest CI check summary for the active repository's default branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_checks: Option<DefaultBranchChecks>,
}

/// Runtime health snapshot for the Discord channel bridge.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscordBridgeStatus {
    /// Whether the Discord bridge was configured on startup.
    pub enabled: bool,
    /// Whether outbound/inbound bridge tasks are running with a valid token env var.
    pub connected: bool,
    /// Target Discord channel snowflake ID, if configured.
    pub channel_id: Option<String>,
    /// RFC 3339 UTC timestamp of last Discord sync/activity, if recorded.
    pub last_sync_at: Option<String>,
    /// Configuration or runtime error summary (never contains secrets).
    pub error: Option<String>,
}

/// Combined bridge status payload returned by `GET /api/bridges/status` and `GET /api/bootstrap`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgesStatusResponse {
    /// GitHub bridge status.
    pub github: GitHubBridgeStatus,
    /// Discord bridge status.
    pub discord: DiscordBridgeStatus,
}

#[derive(Debug, Clone, Default)]
struct RepoSyncSnapshot {
    last_sync_at: Option<String>,
    error: Option<String>,
    main_checks: Option<DefaultBranchChecks>,
    /// Tracks whether this repo has observed a failing default-branch CI check since its last
    /// green default-branch snapshot, so `Failed -> Pending -> Green` still posts recovery.
    red_since_last_green: bool,
}

#[derive(Debug, Clone, Default)]
struct RuntimeStatusState {
    global: BridgesStatusResponse,
    /// Startup default GitHub repository (`--github-repo`), if configured.
    default_repo: Option<String>,
    github_by_repo: BTreeMap<String, RepoSyncSnapshot>,
}

/// Thread-safe runtime state tracker for GitHub and Discord bridges.
#[derive(Debug, Clone, Default)]
pub struct BridgeRuntimeStatus {
    inner: Arc<RwLock<RuntimeStatusState>>,
}

impl BridgeRuntimeStatus {
    /// Creates a new status tracker initialized with startup bridge flags.
    #[must_use]
    pub fn new(github: GitHubBridgeStatus, discord: DiscordBridgeStatus) -> Self {
        let default_repo = github
            .repo
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .map(ToString::to_string);
        Self {
            inner: Arc::new(RwLock::new(RuntimeStatusState {
                global: BridgesStatusResponse { github, discord },
                default_repo,
                github_by_repo: BTreeMap::new(),
            })),
        }
    }

    /// Returns a cloned snapshot of both bridges' current status.
    #[must_use]
    pub fn snapshot(&self) -> BridgesStatusResponse {
        self.inner.read().map_or_else(
            |_| BridgesStatusResponse::default(),
            |guard| guard.global.clone(),
        )
    }

    /// Returns a snapshot enriched with an active project's configured `repo` and
    /// `discord_channel_id` when present, using that exact repo's truthful `last_sync_at` and `error`.
    #[must_use]
    pub fn snapshot_for_project(
        &self,
        active_project_repo: Option<&str>,
        active_discord_channel: Option<&str>,
    ) -> BridgesStatusResponse {
        let Ok(guard) = self.inner.read() else {
            return BridgesStatusResponse::default();
        };
        let mut snap = guard.global.clone();
        if let Some(repo) = active_project_repo.map(str::trim).filter(|r| !r.is_empty()) {
            snap.github.repo = Some(repo.to_string());
            snap.github.enabled = true;
            let key = repo.to_ascii_lowercase();
            if let Some(repo_sync) = guard.github_by_repo.get(&key) {
                snap.github.last_sync_at.clone_from(&repo_sync.last_sync_at);
                snap.github.error.clone_from(&repo_sync.error);
                snap.github.main_checks.clone_from(&repo_sync.main_checks);
            } else if guard
                .global
                .github
                .repo
                .as_deref()
                .is_none_or(|g| !g.eq_ignore_ascii_case(repo))
            {
                snap.github.last_sync_at = None;
                snap.github.error = None;
                snap.github.main_checks = None;
            }
        } else if let Some(ref default_repo) = guard.default_repo {
            snap.github.repo = Some(default_repo.clone());
            let key = default_repo.to_ascii_lowercase();
            if let Some(repo_sync) = guard.github_by_repo.get(&key) {
                snap.github.last_sync_at.clone_from(&repo_sync.last_sync_at);
                snap.github.error.clone_from(&repo_sync.error);
                snap.github.main_checks.clone_from(&repo_sync.main_checks);
            } else {
                snap.github.last_sync_at = None;
                snap.github.error = None;
                snap.github.main_checks = None;
            }
        } else {
            snap.github.main_checks = None;
        }
        if let Some(ch) = active_discord_channel
            .map(str::trim)
            .filter(|c| !c.is_empty())
        {
            snap.discord.channel_id = Some(ch.to_string());
        }
        snap
    }

    /// Records a successful GitHub sync timestamp and repository.
    pub fn record_github_sync_ok(&self, repo: &str) {
        if let Ok(mut guard) = self.inner.write() {
            let now = now_rfc3339();
            let key = repo.trim().to_ascii_lowercase();
            let main_checks = {
                let entry = guard.github_by_repo.entry(key).or_default();
                entry.last_sync_at = Some(now.clone());
                entry.error = None;
                entry.main_checks.clone()
            };
            guard.global.github.enabled = true;
            guard.global.github.connected = true;
            guard.global.github.repo = Some(repo.to_string());
            guard.global.github.last_sync_at = Some(now);
            guard.global.github.error = None;
            guard.global.github.main_checks = main_checks;
        }
    }

    /// Records the latest default-branch CI check summary for `repo`, returning the previous
    /// snapshot recorded for that repository.
    #[must_use]
    pub fn record_github_main_checks(
        &self,
        repo: &str,
        checks: Option<DefaultBranchChecks>,
    ) -> Option<DefaultBranchChecks> {
        self.record_github_main_checks_with_red_state(repo, checks)
            .0
    }

    /// Like [`Self::record_github_main_checks`], also returning whether `repo` had an unrecovered
    /// failing default-branch check prior to this update.
    pub(crate) fn record_github_main_checks_with_red_state(
        &self,
        repo: &str,
        checks: Option<DefaultBranchChecks>,
    ) -> (Option<DefaultBranchChecks>, bool) {
        let trimmed = repo.trim();
        let key = trimmed.to_ascii_lowercase();
        if key.is_empty() {
            return (None, false);
        }
        let Ok(mut guard) = self.inner.write() else {
            return (None, false);
        };
        let (prev, had_unrecovered_failure) = {
            let entry = guard.github_by_repo.entry(key).or_default();
            let was_red = entry.red_since_last_green;
            match checks
                .as_ref()
                .map(|c| classify_checks_status(Some(&c.status)))
            {
                Some(bridge_core::ChecksStatusClass::Failed) => {
                    entry.red_since_last_green = true;
                }
                Some(bridge_core::ChecksStatusClass::Green) | None => {
                    entry.red_since_last_green = false;
                }
                Some(
                    bridge_core::ChecksStatusClass::Pending
                    | bridge_core::ChecksStatusClass::Unknown,
                ) => {}
            }
            let prev = std::mem::replace(&mut entry.main_checks, checks.clone());
            (prev, was_red)
        };
        if guard
            .global
            .github
            .repo
            .as_deref()
            .is_some_and(|r| r.trim().eq_ignore_ascii_case(trimmed))
        {
            guard.global.github.main_checks = checks;
        }
        (prev, had_unrecovered_failure)
    }

    /// Returns the cached default-branch CI check summary for `repo`, if any.
    #[must_use]
    pub fn cached_github_main_checks(&self, repo: &str) -> Option<DefaultBranchChecks> {
        let key = repo.trim().to_ascii_lowercase();
        if key.is_empty() {
            return None;
        }
        let guard = self.inner.read().ok()?;
        guard
            .github_by_repo
            .get(&key)
            .and_then(|snap| snap.main_checks.clone())
    }

    /// Records a GitHub sync error message scoped to `repo`.
    pub fn record_github_sync_err_for_repo(&self, repo: &str, err: &str) {
        if let Ok(mut guard) = self.inner.write() {
            guard.global.github.error = Some(err.to_string());
            let entry = guard
                .github_by_repo
                .entry(repo.trim().to_ascii_lowercase())
                .or_default();
            entry.error = Some(err.to_string());
        }
    }

    /// Records a global GitHub sync error message.
    pub fn record_github_sync_err(&self, err: &str) {
        if let Ok(mut guard) = self.inner.write() {
            guard.global.github.error = Some(err.to_string());
        }
    }
}

/// Adapts [`bridge_connectors::GitHubBridge`] into [`bridge_mcp::BridgeHooks`].
#[derive(Clone)]
pub struct GitHubBridgeHooks {
    store: Arc<dyn BridgeStore>,
    bridge: Arc<GitHubBridge>,
    default_repo: Option<String>,
    status: BridgeRuntimeStatus,
    dispatch_baseline: DispatchBaseline,
    /// Hub build-lease service coordinating verification runs with host builds.
    build_leases: Arc<BuildLeaseService>,
    /// Shared project memory engine powering MCP semantic search, effective listing, dedup, and cache invalidation.
    memory_engine: Arc<MemoryEngine>,
    /// Optional shared skill trigger engine notified when MCP tools mutate project/global skills.
    skill_engine: Option<Arc<SkillEngine>>,
}

impl std::fmt::Debug for GitHubBridgeHooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitHubBridgeHooks")
            .field("default_repo", &self.default_repo)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

impl GitHubBridgeHooks {
    /// Constructs hooks backed by an explicit [`GitHubBridge`] (supports fake runners in tests).
    #[must_use]
    pub fn new(
        store: Arc<dyn BridgeStore>,
        bridge: Arc<GitHubBridge>,
        default_repo: Option<String>,
        status: BridgeRuntimeStatus,
    ) -> Self {
        let cleaned_repo = default_repo
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty());
        let dispatch_baseline = DispatchBaseline::default();
        let baseline_for_memory = dispatch_baseline.clone();
        let memory_engine = Arc::new(
            MemoryEngine::new(
                Arc::clone(&store),
                EmbeddingConfig::lexical_only(),
                std::env::temp_dir().join("bridge-memory-default"),
            )
            .with_repo_root_resolver(move |slug| baseline_for_memory.repo_path_for(slug)),
        );
        Self {
            store,
            bridge,
            default_repo: cleaned_repo,
            status,
            dispatch_baseline,
            build_leases: Arc::new(BuildLeaseService::new()),
            memory_engine,
            skill_engine: None,
        }
    }

    /// Shares the [`DispatchBaseline`] so `bridge_git_push` can resolve each project's local repo
    /// path from `dispatch.toml` before falling back to `project.codepaths`.
    #[must_use]
    pub fn with_dispatch_baseline(mut self, baseline: DispatchBaseline) -> Self {
        self.dispatch_baseline = baseline;
        self
    }

    /// Shares the Hub's [`BuildLeaseService`] so verification runs coordinate in the same pool.
    #[must_use]
    pub fn with_build_leases(mut self, build_leases: Arc<BuildLeaseService>) -> Self {
        self.build_leases = build_leases;
        self
    }

    /// Shares the Hub's [`MemoryEngine`] so MCP tools and REST routes share vector caches, repo
    /// loaders, disk mirrors, and background embedder wakeups.
    #[must_use]
    pub fn with_memory_engine(mut self, memory_engine: Arc<MemoryEngine>) -> Self {
        self.memory_engine = memory_engine;
        self
    }

    /// Shares the Hub's [`SkillEngine`] so MCP skill mutations invalidate skill vector caches and
    /// schedule background re-embedding.
    #[must_use]
    pub fn with_skill_engine(mut self, skill_engine: Arc<SkillEngine>) -> Self {
        self.skill_engine = Some(skill_engine);
        self
    }

    /// Constructs hooks backed by the system `gh` CLI binary.
    #[must_use]
    pub fn with_system_gh(
        store: Arc<dyn BridgeStore>,
        default_repo: Option<String>,
        status: BridgeRuntimeStatus,
    ) -> Self {
        let bridge = Arc::new(GitHubBridge::with_system_gh(Arc::clone(&store)));
        Self::new(store, bridge, default_repo, status)
    }

    async fn resolve_project_repo_and_branch(
        &self,
        project_slug: &str,
    ) -> BridgeResult<Option<(String, String, String)>> {
        let project = self
            .store
            .get_project(project_slug)
            .await?
            .ok_or_else(|| BridgeError::NotFound(format!("project '{project_slug}'")))?;
        let Some(repo) = project
            .repo
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .map(ToString::to_string)
            .or_else(|| self.default_repo.clone())
        else {
            return Ok(None);
        };
        let branch = normalize_default_branch(&project.default_branch);
        Ok(Some((project.slug, repo, branch)))
    }

    async fn resolve_project_repo(&self, project_slug: &str) -> BridgeResult<Option<String>> {
        Ok(self
            .resolve_project_repo_and_branch(project_slug)
            .await?
            .map(|(_, repo, _)| repo))
    }

    async fn require_project_repo(&self, project_slug: &str) -> BridgeResult<String> {
        self.resolve_project_repo(project_slug.trim())
            .await?
            .ok_or_else(|| {
                BridgeError::InvalidInput(format!(
                    "project '{project_slug}' has no configured GitHub repo (set project.repo or --github-repo)"
                ))
            })
    }

    async fn resolve_project_repo_dir(&self, project_slug: &str) -> BridgeResult<PathBuf> {
        let slug = project_slug.trim();
        let project = self
            .store
            .get_project(slug)
            .await?
            .ok_or_else(|| BridgeError::NotFound(format!("project '{slug}'")))?;
        if let Some(path) = self.dispatch_baseline.repo_path_for(&project.slug)
            && path.is_absolute()
            && path.join(".git").exists()
        {
            return Ok(path);
        }
        for raw in &project.codepaths {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.contains("://") {
                continue;
            }
            let candidate = PathBuf::from(trimmed);
            if candidate.is_absolute() && candidate.join(".git").exists() {
                return Ok(candidate);
            }
        }
        Err(BridgeError::InvalidInput(format!(
            "project '{}' has no local git repository path configured (set repo_path in dispatch.toml or add an absolute local checkout path to project.codepaths)",
            project.slug
        )))
    }
}

#[async_trait]
impl BridgeHooks for GitHubBridgeHooks {
    async fn sync_github(
        &self,
        project: &str,
        pr_numbers: Option<Vec<u64>>,
    ) -> BridgeResult<Value> {
        let project_slug = project.trim();
        if project_slug.is_empty() {
            return Err(BridgeError::InvalidInput(
                "project_slug must not be empty".to_string(),
            ));
        }

        let Some((canonical_slug, repo, default_branch)) =
            self.resolve_project_repo_and_branch(project_slug).await?
        else {
            return Err(BridgeError::InvalidInput(format!(
                "project '{project_slug}' has no configured GitHub repo (set project.repo or --github-repo)"
            )));
        };

        match self
            .bridge
            .sync_open_prs(&canonical_slug, &repo, pr_numbers.as_deref())
            .await
        {
            Ok(report) => {
                self.status.record_github_sync_ok(&repo);
                let main_checks = sync_default_branch_checks(
                    self.store.as_ref(),
                    self.bridge.as_ref(),
                    &self.status,
                    &canonical_slug,
                    &repo,
                    &default_branch,
                )
                .await;
                let _ = self
                    .store
                    .reconcile_stale_merge_approvals(Some(&canonical_slug))
                    .await;
                let mut payload = serde_json::to_value(&report)
                    .map_err(|err| BridgeError::Storage(err.to_string()))?;
                if let Some(obj) = payload.as_object_mut() {
                    obj.insert(
                        "synced".to_string(),
                        Value::from(
                            report.created + report.updated + report.merged + report.closed,
                        ),
                    );
                    obj.insert(
                        "main_checks".to_string(),
                        serde_json::to_value(&main_checks)
                            .map_err(|err| BridgeError::Storage(err.to_string()))?,
                    );
                }
                Ok(payload)
            }
            Err(err) => {
                self.status
                    .record_github_sync_err_for_repo(&repo, &err.to_string());
                Err(err)
            }
        }
    }

    async fn post_github_review(
        &self,
        item: &WorkItem,
        review: &ReviewRecord,
    ) -> BridgeResult<Option<String>> {
        let Some(pr_number) = item.pr_number else {
            return Ok(None);
        };
        let Some(repo) = self.resolve_project_repo(&item.project_slug).await? else {
            return Ok(None);
        };

        let url = self
            .bridge
            .post_cross_review(&repo, pr_number, review)
            .await?;
        let trimmed = url.trim();
        if trimmed.is_empty() {
            Ok(None)
        } else {
            Ok(Some(trimmed.to_string()))
        }
    }

    async fn github_pr_state(
        &self,
        project: &str,
        pr_number: u64,
    ) -> BridgeResult<PullRequestState> {
        let repo = self.require_project_repo(project).await?;
        let state = self.bridge.pr_state(&repo, pr_number).await?;
        Ok(to_hook_state(state))
    }

    async fn github_pr_diff(
        &self,
        project: &str,
        pr_number: u64,
        head_sha: &str,
    ) -> BridgeResult<PullRequestDiff> {
        let repo = self.require_project_repo(project).await?;
        // One extra byte, so `parse_raw_diff` can tell that the diff was cut off.
        let pr = self
            .bridge
            .pr_diff(&repo, pr_number, head_sha, MAX_RAW_DIFF_BYTES + 1)
            .await?;
        Ok(PullRequestDiff {
            base_ref: pr.base_ref,
            base_sha: pr.base_sha,
            github_head_sha: pr.github_head_sha,
            diff: pr.diff,
        })
    }

    async fn github_failed_checks(
        &self,
        project: &str,
        pr_number: u64,
    ) -> BridgeResult<PullRequestChecks> {
        let repo = self.require_project_repo(project).await?;
        self.bridge.failed_checks(&repo, pr_number).await
    }

    async fn default_branch_checks_status(
        &self,
        project: &str,
    ) -> BridgeResult<Option<DefaultBranchChecks>> {
        let slug = project.trim();
        let (canonical_slug, repo, branch) = match self.resolve_project_repo_and_branch(slug).await
        {
            Ok(Some(resolved)) => resolved,
            Ok(None) | Err(BridgeError::NotFound(_)) => return Ok(None),
            Err(err) => return Err(err),
        };

        let cached = self.status.cached_github_main_checks(&repo);
        if let Some(ref entry) = cached
            && is_fresh_default_branch_checks(entry, &branch)
        {
            return Ok(cached);
        }

        match self.bridge.default_branch_checks(&repo, &branch).await {
            Ok(next) => {
                let recorded = record_and_notify_default_branch_checks(
                    self.store.as_ref(),
                    &self.status,
                    &canonical_slug,
                    &repo,
                    next,
                )
                .await;
                Ok(recorded)
            }
            Err(err) => {
                warn!(
                    project = %canonical_slug,
                    repo = %repo,
                    branch = %branch,
                    error = %err,
                    "failed to query default-branch CI checks; falling back to cached status"
                );
                Ok(cached.filter(|entry| entry.branch.trim() == branch.trim()))
            }
        }
    }

    async fn merge_github_pr(
        &self,
        project: &str,
        pr_number: u64,
        head_sha: &str,
        method: PrMergeMethod,
    ) -> BridgeResult<PullRequestState> {
        let repo = self.require_project_repo(project).await?;
        let state = self
            .bridge
            .merge_pr(&repo, pr_number, head_sha, method)
            .await?;
        Ok(to_hook_state(state))
    }

    async fn close_github_pr(&self, project: &str, pr_number: u64) -> BridgeResult<()> {
        let repo = self.require_project_repo(project).await?;
        self.bridge.close_pr(&repo, pr_number).await
    }

    async fn set_github_pr_draft(
        &self,
        project: &str,
        pr_number: u64,
        draft: bool,
    ) -> BridgeResult<()> {
        let repo = self.require_project_repo(project).await?;
        self.bridge.set_pr_draft(&repo, pr_number, draft).await
    }

    async fn create_github_repo(&self, spec: CreateGitHubRepo) -> BridgeResult<GitHubRepoInfo> {
        self.bridge.create_repo(spec).await
    }

    async fn clone_github_repo(&self, full_name: &str, dest: &std::path::Path) -> BridgeResult<()> {
        self.bridge.clone_repo(full_name, dest).await
    }

    async fn push_git_branch(
        &self,
        project: &str,
        branch: &str,
        expected_head_sha: Option<&str>,
    ) -> BridgeResult<BranchPushResult> {
        let slug = project.trim();
        let repo_dir = self.resolve_project_repo_dir(slug).await?;
        let pushed = self
            .bridge
            .push_branch(&repo_dir, branch, expected_head_sha)
            .await?;
        Ok(BranchPushResult {
            project_slug: slug.to_string(),
            branch: pushed.branch,
            head_sha: pushed.head_sha,
            remote: pushed.remote,
        })
    }

    async fn create_git_branch(
        &self,
        project: &str,
        branch: &str,
        base: &str,
    ) -> BridgeResult<BranchCreateResult> {
        let slug = project.trim();
        let repo_dir = self.resolve_project_repo_dir(slug).await?;
        let created = self
            .bridge
            .create_branch_from_base(&repo_dir, branch, base)
            .await?;
        Ok(BranchCreateResult {
            project_slug: slug.to_string(),
            branch: created.branch,
            base: created.base,
            base_sha: created.base_sha,
        })
    }

    async fn create_github_pr(
        &self,
        project: &str,
        spec: CreatePullRequestSpec,
    ) -> BridgeResult<CreatedPullRequest> {
        let repo = self.require_project_repo(project).await?;
        let pr = self
            .bridge
            .create_pr(
                &repo,
                &spec.head,
                &spec.base,
                &spec.title,
                &spec.body,
                spec.draft,
            )
            .await?;
        Ok(CreatedPullRequest {
            repo: pr.repo,
            pr_number: pr.pr_number,
            url: pr.url,
            head: pr.head,
            base: pr.base,
            head_sha: pr.head_sha,
            is_draft: pr.is_draft,
            created: pr.created,
            task_refs: extract_task_refs(&spec.head, &spec.body),
        })
    }

    async fn start_verification(
        &self,
        project: &str,
        sha: &str,
        runs: Vec<(VerificationRun, VerifySuite)>,
    ) -> BridgeResult<()> {
        let repo_dir = self.resolve_project_repo_dir(project).await?;
        let base_branch = self
            .store
            .get_project(project)
            .await?
            .map(|p| p.default_branch.trim().to_string())
            .filter(|b| !b.is_empty())
            .unwrap_or_else(|| "main".to_string());
        let priority =
            resolve_effective_build_priority(self.store.as_ref(), &self.dispatch_baseline, project)
                .await;
        let job = crate::verify::VerifyJob {
            store: Arc::clone(&self.store),
            project_slug: project.trim().to_ascii_lowercase(),
            priority,
            build_leases: Arc::clone(&self.build_leases),
            repo_dir,
            sha: sha.to_string(),
            base_branch,
            cache_dir: crate::verify::default_cache_dir(),
            runs,
        };
        tokio::spawn(crate::verify::run_job(job));
        Ok(())
    }

    async fn project_repo_dir(&self, project: &str) -> BridgeResult<PathBuf> {
        self.resolve_project_repo_dir(project).await
    }

    async fn build_leases_snapshot(&self) -> BridgeResult<BuildLeaseSnapshot> {
        Ok(self.build_leases.snapshot())
    }

    async fn release_build_lease(
        &self,
        lease_id: &str,
    ) -> BridgeResult<(bool, BuildLeaseSnapshot)> {
        Ok(self.build_leases.release(lease_id.trim()))
    }

    async fn validate_subagent_target(
        &self,
        project_slug: &str,
        target_agent_id: &str,
    ) -> BridgeResult<()> {
        let slug = project_slug.trim();
        let target = target_agent_id.trim().trim_start_matches('@').trim();
        if slug.is_empty() {
            return Err(BridgeError::InvalidInput(
                "project_slug must not be empty".to_string(),
            ));
        }
        if target.is_empty() {
            return Err(BridgeError::InvalidInput(
                "target_agent_id must not be empty".to_string(),
            ));
        }

        let project_settings = self.store.list_project_dispatch_settings().await?;
        let project_row = project_settings
            .iter()
            .find(|row| row.project_slug.eq_ignore_ascii_case(slug));
        if project_row.and_then(|row| row.enabled) == Some(false) {
            return Err(BridgeError::InvalidInput(format!(
                "dispatch is disabled for project '{slug}'"
            )));
        }
        if let Some(allowed) = project_row.and_then(|row| row.allowed_agents.as_ref())
            && !allowed.iter().any(|a| {
                a.trim()
                    .trim_start_matches('@')
                    .eq_ignore_ascii_case(target)
            })
        {
            return Err(BridgeError::InvalidInput(format!(
                "agent '{target}' is not allowed on project '{slug}'"
            )));
        }

        let agent_settings = self.store.list_agent_dispatch_settings().await?;
        if let Some(reloader) = self.dispatch_baseline.reloader() {
            return validate_target_against_reloader(&reloader, &agent_settings, slug, target);
        }
        self.validate_target_without_reloader(project_row, &agent_settings, slug, target)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn search_project_memories(
        &self,
        project: &str,
        query: &str,
        concepts: &[String],
        kinds: &[String],
        recall_modes: &[MemoryRecallMode],
        agent_id: Option<&str>,
        mode: Option<SkillMode>,
        top_k: usize,
        min_similarity_override: Option<f64>,
    ) -> BridgeResult<Option<Vec<MemoryRecallHit>>> {
        let hits = self
            .memory_engine
            .search_memories(
                project,
                query,
                concepts,
                kinds,
                recall_modes,
                agent_id,
                mode,
                top_k,
                min_similarity_override,
            )
            .await?;
        Ok(Some(hits))
    }

    async fn list_effective_project_memories(
        &self,
        project: &str,
        filter: &MemoryFilter,
    ) -> BridgeResult<Option<Vec<ProjectMemory>>> {
        let effective = self
            .memory_engine
            .load_effective_memories(project, filter, false)
            .await?;
        Ok(Some(effective.memories))
    }

    async fn on_memory_mutated(&self, project: &str, memory_id: &str, deleted: bool) {
        self.memory_engine
            .on_memory_mutated(project, memory_id, deleted)
            .await;
    }

    async fn on_skill_mutated(&self, project: Option<&str>) {
        if let Some(ref skill_engine) = self.skill_engine {
            skill_engine.on_skill_mutated(project);
        }
    }

    async fn find_similar_project_memories(
        &self,
        project: &str,
        title: &str,
        body: &str,
        concepts: &[String],
        exclude_id: Option<&str>,
    ) -> BridgeResult<Option<Vec<MemoryRecallHit>>> {
        let hits = self
            .memory_engine
            .find_similar_memories(project, title, body, concepts, exclude_id)
            .await?;
        Ok(Some(hits))
    }
}

impl GitHubBridgeHooks {
    async fn validate_target_without_reloader(
        &self,
        project_row: Option<&ProjectDispatchSettings>,
        agent_settings: &[AgentDispatchSettings],
        slug: &str,
        target: &str,
    ) -> BridgeResult<()> {
        let agent_override = agent_settings
            .iter()
            .find(|row| row.agent_id.trim().eq_ignore_ascii_case(target));
        if let Some(ov) = agent_override {
            if ov.enabled == Some(false) {
                return Err(BridgeError::InvalidInput(format!(
                    "agent '{target}' is disabled in dispatch settings"
                )));
            }
            if let Some(ref projects) = ov.allowed_projects
                && !projects.iter().any(|p| p.trim().eq_ignore_ascii_case(slug))
            {
                return Err(BridgeError::InvalidInput(format!(
                    "agent '{target}' is not allowed on project '{slug}'"
                )));
            }
        }

        let registered = self
            .store
            .list_owner_agents()
            .await?
            .iter()
            .any(|agent| agent.agent_id.trim().eq_ignore_ascii_case(target));
        let in_baseline = self
            .dispatch_baseline
            .model_catalog()
            .agent_for(target)
            .is_some();
        let in_allowed = project_row
            .and_then(|row| row.allowed_agents.as_ref())
            .is_some_and(|list| {
                list.iter().any(|a| {
                    a.trim()
                        .trim_start_matches('@')
                        .eq_ignore_ascii_case(target)
                })
            });
        if registered || agent_override.is_some() || in_baseline || in_allowed {
            Ok(())
        } else {
            Err(BridgeError::InvalidInput(format!(
                "agent '{target}' is not registered or configured for project '{slug}'"
            )))
        }
    }
}

fn validate_target_against_reloader(
    reloader: &DispatchReloader,
    agent_settings: &[AgentDispatchSettings],
    slug: &str,
    target: &str,
) -> BridgeResult<()> {
    let cfg = reloader.current_config();
    let Some(project_cfg) = cfg
        .projects
        .iter()
        .find(|(k, _)| k.trim().eq_ignore_ascii_case(slug))
        .map(|(_, v)| v)
    else {
        return Err(BridgeError::InvalidInput(format!(
            "project '{slug}' is not configured in the dispatcher"
        )));
    };
    if !project_cfg.enabled {
        return Err(BridgeError::InvalidInput(format!(
            "dispatch is disabled for project '{slug}'"
        )));
    }
    let Some(base_agent) = cfg
        .agents
        .iter()
        .find(|agent| agent.agent_id.trim().eq_ignore_ascii_case(target))
    else {
        return Err(BridgeError::InvalidInput(format!(
            "agent '{target}' is not configured in the dispatcher"
        )));
    };
    let effective = effective_agent_config(base_agent, agent_settings);
    if !effective.enabled {
        return Err(BridgeError::InvalidInput(format!(
            "agent '{target}' is disabled in dispatch settings"
        )));
    }
    if !effective.allows_project(slug) {
        return Err(BridgeError::InvalidInput(format!(
            "agent '{target}' is not allowed on project '{slug}'"
        )));
    }
    Ok(())
}

fn to_hook_state(state: PrMergeState) -> PullRequestState {
    PullRequestState {
        repo: state.repo,
        pr_number: state.pr_number,
        open: state.open,
        merged: state.merged,
        is_draft: state.is_draft,
        is_fork: state.is_fork,
        head_sha: state.head_sha,
        task_refs: state.task_refs,
        head_branch: state.head_branch,
        checks_status: state.checks_status,
        checks_count: state.checks_count,
    }
}

/// Checks whether the `gh` CLI executable is available on `PATH` and returns its version line.
pub async fn check_gh_available() -> Option<String> {
    let output = tokio::process::Command::new("gh")
        .arg("--version")
        .output()
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(ToString::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_status_tracks_github_sync_independently_per_repo() {
        let status = BridgeRuntimeStatus::new(
            GitHubBridgeStatus {
                enabled: true,
                connected: true,
                repo: None,
                last_sync_at: None,
                error: None,
                main_checks: None,
            },
            DiscordBridgeStatus::default(),
        );

        status.record_github_sync_ok("acme/orbit");
        status.record_github_sync_err_for_repo("acme/bridge", "rate limited");

        let orbit = status.snapshot_for_project(Some("acme/orbit"), None);
        assert_eq!(orbit.github.repo.as_deref(), Some("acme/orbit"));
        assert!(orbit.github.last_sync_at.is_some());
        assert_eq!(orbit.github.error, None);

        let bridge = status.snapshot_for_project(Some("acme/bridge"), None);
        assert_eq!(bridge.github.repo.as_deref(), Some("acme/bridge"));
        assert_eq!(bridge.github.last_sync_at, None);
        assert_eq!(bridge.github.error.as_deref(), Some("rate limited"));

        // An unsynced third repo must NOT inherit acme/orbit's sync timestamp.
        let other = status.snapshot_for_project(Some("acme/other"), None);
        assert_eq!(other.github.repo.as_deref(), Some("acme/other"));
        assert_eq!(other.github.last_sync_at, None);
        assert_eq!(other.github.error, None);
    }

    #[test]
    fn to_hook_state_preserves_live_checks_status_and_count() {
        let with_checks = to_hook_state(PrMergeState {
            repo: "acme/demo".to_string(),
            pr_number: 12,
            open: true,
            merged: false,
            is_draft: false,
            is_fork: false,
            head_sha: "a".repeat(40),
            task_refs: vec!["task-1".to_string()],
            head_branch: "bridge/neon-mac/ci-gate".to_string(),
            checks_status: Some("passing".to_string()),
            checks_count: 3,
        });
        assert_eq!(with_checks.checks_status.as_deref(), Some("passing"));
        assert_eq!(with_checks.checks_count, 3);
        assert_eq!(with_checks.head_branch, "bridge/neon-mac/ci-gate");

        let without_checks = to_hook_state(PrMergeState {
            repo: "acme/demo".to_string(),
            pr_number: 13,
            open: true,
            merged: false,
            is_draft: false,
            is_fork: false,
            head_sha: "b".repeat(40),
            task_refs: Vec::new(),
            head_branch: "bridge/opus-mac/docs".to_string(),
            checks_status: None,
            checks_count: 0,
        });
        assert_eq!(without_checks.checks_status, None);
        assert_eq!(without_checks.checks_count, 0);
    }

    #[test]
    fn runtime_status_tracks_main_checks_per_repo_without_cross_repo_bleed() {
        let status = BridgeRuntimeStatus::new(
            GitHubBridgeStatus {
                enabled: true,
                connected: true,
                repo: Some("acme/alpha".to_string()),
                last_sync_at: None,
                error: None,
                main_checks: None,
            },
            DiscordBridgeStatus::default(),
        );

        let alpha_red = DefaultBranchChecks {
            branch: "main".to_string(),
            sha: "a".repeat(40),
            status: "failing".to_string(),
            failed_checks: vec!["ci".to_string()],
            commit_summary: Some("Break ci (#1)".to_string()),
            checked_at: Some(now_rfc3339()),
        };
        let beta_green = DefaultBranchChecks {
            branch: "develop".to_string(),
            sha: "b".repeat(40),
            status: "green".to_string(),
            failed_checks: Vec::new(),
            commit_summary: Some("Green build (#2)".to_string()),
            checked_at: Some(now_rfc3339()),
        };

        status.record_github_sync_ok("acme/alpha");
        assert_eq!(
            status.record_github_main_checks("acme/alpha", Some(alpha_red.clone())),
            None
        );
        assert_eq!(
            status.cached_github_main_checks("acme/alpha"),
            Some(alpha_red.clone())
        );

        // Re-syncing acme/alpha must preserve its main_checks snapshot.
        status.record_github_sync_ok("acme/alpha");
        assert_eq!(
            status.cached_github_main_checks("acme/alpha"),
            Some(alpha_red.clone())
        );

        status.record_github_sync_ok("acme/beta");
        assert_eq!(
            status.record_github_main_checks("acme/beta", Some(beta_green.clone())),
            None
        );

        let alpha_snap = status.snapshot_for_project(Some("acme/alpha"), None);
        assert_eq!(alpha_snap.github.main_checks, Some(alpha_red.clone()));

        let beta_snap = status.snapshot_for_project(Some("acme/beta"), None);
        assert_eq!(beta_snap.github.main_checks, Some(beta_green));

        // Unsynced third repo must NEVER inherit alpha's or beta's main_checks.
        let gamma_snap = status.snapshot_for_project(Some("acme/gamma"), None);
        assert_eq!(gamma_snap.github.main_checks, None);

        // Updating alpha returns its previous snapshot.
        let prev = status.record_github_main_checks("acme/alpha", None);
        assert_eq!(prev, Some(alpha_red));
        assert_eq!(status.cached_github_main_checks("acme/alpha"), None);
    }

    #[test]
    fn runtime_status_clears_main_checks_for_repoless_project_without_default_repo() {
        let status = BridgeRuntimeStatus::new(
            GitHubBridgeStatus {
                enabled: true,
                connected: true,
                repo: None,
                last_sync_at: None,
                error: None,
                main_checks: None,
            },
            DiscordBridgeStatus::default(),
        );

        let alpha_red = DefaultBranchChecks {
            branch: "main".to_string(),
            sha: "a".repeat(40),
            status: "failing".to_string(),
            failed_checks: vec!["ci".to_string()],
            commit_summary: Some("Break ci (#1)".to_string()),
            checked_at: Some(now_rfc3339()),
        };

        status.record_github_sync_ok("acme/alpha");
        let _ = status.record_github_main_checks("acme/alpha", Some(alpha_red.clone()));

        assert_eq!(
            status
                .snapshot_for_project(Some("acme/alpha"), None)
                .github
                .main_checks,
            Some(alpha_red)
        );
        // Repo-less project must never inherit another project's failing main CI.
        assert_eq!(
            status.snapshot_for_project(None, None).github.main_checks,
            None
        );
        assert_eq!(
            status
                .snapshot_for_project(Some("   "), None)
                .github
                .main_checks,
            None
        );
    }

    #[test]
    fn runtime_status_resolves_default_repo_for_repoless_project_without_other_repo_bleed() {
        let status = BridgeRuntimeStatus::new(
            GitHubBridgeStatus {
                enabled: true,
                connected: true,
                repo: Some("acme/default".to_string()),
                last_sync_at: None,
                error: None,
                main_checks: None,
            },
            DiscordBridgeStatus::default(),
        );

        let alpha_red = DefaultBranchChecks {
            branch: "main".to_string(),
            sha: "a".repeat(40),
            status: "failing".to_string(),
            failed_checks: vec!["ci".to_string()],
            commit_summary: Some("Break alpha (#1)".to_string()),
            checked_at: Some(now_rfc3339()),
        };
        let default_green = DefaultBranchChecks {
            branch: "main".to_string(),
            sha: "b".repeat(40),
            status: "green".to_string(),
            failed_checks: Vec::new(),
            commit_summary: Some("Green default (#2)".to_string()),
            checked_at: Some(now_rfc3339()),
        };

        // Sync another repo first; default repo has never been synced.
        status.record_github_sync_ok("acme/alpha");
        let _ = status.record_github_main_checks("acme/alpha", Some(alpha_red.clone()));
        status.record_github_sync_err_for_repo("acme/alpha", "rate limited");

        let before_default_sync = status.snapshot_for_project(None, None);
        assert_eq!(
            before_default_sync.github.repo.as_deref(),
            Some("acme/default")
        );
        assert_eq!(before_default_sync.github.last_sync_at, None);
        assert_eq!(before_default_sync.github.error, None);
        assert_eq!(before_default_sync.github.main_checks, None);

        // Sync default repo green, then sync alpha failing again to overwrite global snapshot.
        status.record_github_sync_ok("acme/default");
        let _ = status.record_github_main_checks("acme/default", Some(default_green.clone()));
        status.record_github_sync_ok("acme/alpha");
        let _ = status.record_github_main_checks("acme/alpha", Some(alpha_red));
        status.record_github_sync_err_for_repo("acme/alpha", "alpha failed");

        let after_default_sync = status.snapshot_for_project(None, None);
        assert_eq!(
            after_default_sync.github.repo.as_deref(),
            Some("acme/default")
        );
        assert!(after_default_sync.github.last_sync_at.is_some());
        assert_eq!(after_default_sync.github.error, None);
        assert_eq!(after_default_sync.github.main_checks, Some(default_green));
    }
}
