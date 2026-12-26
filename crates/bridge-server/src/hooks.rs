//! Bridge runtime status tracking and [`GitHubBridgeHooks`] adapter for `bridge-mcp` and REST.

use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use bridge_connectors::GitHubBridge;
use bridge_core::{BridgeError, BridgeResult, BridgeStore, ReviewRecord, WorkItem, now_rfc3339};
use bridge_mcp::BridgeHooks;
use serde::{Deserialize, Serialize};
use serde_json::Value;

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

/// Thread-safe runtime state tracker for GitHub and Discord bridges.
#[derive(Debug, Clone, Default)]
pub struct BridgeRuntimeStatus {
    inner: Arc<RwLock<BridgesStatusResponse>>,
}

impl BridgeRuntimeStatus {
    /// Creates a new status tracker initialized with startup bridge flags.
    #[must_use]
    pub fn new(github: GitHubBridgeStatus, discord: DiscordBridgeStatus) -> Self {
        Self {
            inner: Arc::new(RwLock::new(BridgesStatusResponse { github, discord })),
        }
    }

    /// Returns a cloned snapshot of both bridges' current status.
    #[must_use]
    pub fn snapshot(&self) -> BridgesStatusResponse {
        self.inner
            .read()
            .map_or_else(|_| BridgesStatusResponse::default(), |guard| guard.clone())
    }

    /// Returns a snapshot enriched with an active project's configured `repo` and
    /// `discord_channel_id` when present.
    #[must_use]
    pub fn snapshot_for_project(
        &self,
        active_project_repo: Option<&str>,
        active_discord_channel: Option<&str>,
    ) -> BridgesStatusResponse {
        let mut snap = self.snapshot();
        if let Some(repo) = active_project_repo.map(str::trim).filter(|r| !r.is_empty()) {
            snap.github.repo = Some(repo.to_string());
            snap.github.enabled = true;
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
            guard.github.enabled = true;
            guard.github.connected = true;
            guard.github.repo = Some(repo.to_string());
            guard.github.last_sync_at = Some(now_rfc3339());
            guard.github.error = None;
        }
    }

    /// Records a GitHub sync error message.
    pub fn record_github_sync_err(&self, err: &str) {
        if let Ok(mut guard) = self.inner.write() {
            guard.github.error = Some(err.to_string());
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
        Self {
            store,
            bridge,
            default_repo: cleaned_repo,
            status,
        }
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

    async fn resolve_project_repo(&self, project_slug: &str) -> BridgeResult<Option<String>> {
        let project = self
            .store
            .get_project(project_slug)
            .await?
            .ok_or_else(|| BridgeError::NotFound(format!("project '{project_slug}'")))?;
        let repo = project
            .repo
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .map(ToString::to_string)
            .or_else(|| self.default_repo.clone());
        Ok(repo)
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

        let Some(repo) = self.resolve_project_repo(project_slug).await? else {
            return Err(BridgeError::InvalidInput(format!(
                "project '{project_slug}' has no configured GitHub repo (set project.repo or --github-repo)"
            )));
        };

        match self
            .bridge
            .sync_open_prs(project_slug, &repo, pr_numbers.as_deref())
            .await
        {
            Ok(report) => {
                self.status.record_github_sync_ok(&repo);
                let mut payload = serde_json::to_value(&report)
                    .map_err(|err| BridgeError::Storage(err.to_string()))?;
                if let Some(obj) = payload.as_object_mut() {
                    obj.insert(
                        "synced".to_string(),
                        Value::from(
                            report.created + report.updated + report.merged + report.closed,
                        ),
                    );
                }
                Ok(payload)
            }
            Err(err) => {
                self.status.record_github_sync_err(&err.to_string());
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
