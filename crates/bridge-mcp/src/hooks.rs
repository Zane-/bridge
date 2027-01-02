//! Optional external bridge hooks injected into [`crate::McpState`] by the server binary.
//!
//! Keeping this hook trait in `bridge-mcp` decouples the MCP layer from `bridge-connectors`.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use bridge_core::{
    BridgeError, BridgeResult, BuildLeaseSnapshot, CreateGitHubRepo, DefaultBranchChecks,
    FlowRegistry, FlowRunWithEvents, GitHubRepoInfo, MemoryFilter, MemoryRecallHit,
    MemoryRecallMode, PrMergeMethod, ProjectMemory, PullRequestChecks, ReviewRecord, SkillMode,
    VerificationRun, VerifySuite, WorkItem, parse_block_markdown, resolve_template_string,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Live GitHub state of one pull request, used to gate approval-bound merges.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)] // Independent facts GitHub reports about a PR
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
    /// `true` unless GitHub says the head branch is in this repository, not a fork.
    #[serde(default)]
    pub is_fork: bool,
    /// Current head commit SHA on GitHub.
    pub head_sha: String,
    /// IDs (or 8+ character prefixes) of the work items the live branch name and body name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub task_refs: Vec<String>,
    /// Name of the PR's live head branch; empty if GitHub did not report one.
    #[serde(default)]
    pub head_branch: String,
    /// Summarized live GitHub `statusCheckRollup` verdict (`"green"`, `"pending"`, `"failed"`),
    /// or `None` when no checks are attached to the pull request.
    #[serde(default)]
    pub checks_status: Option<String>,
    /// Number of entries in GitHub's `statusCheckRollup` for this pull request.
    #[serde(default)]
    pub checks_count: usize,
}

/// One PR head's diff as computed by GitHub, returned by [`BridgeHooks::github_pr_diff`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestDiff {
    /// Base branch of the pull request.
    pub base_ref: String,
    /// Merge-base commit the diff starts from.
    pub base_sha: String,
    /// The PR's current head on GitHub, which may differ from the head that was diffed.
    pub github_head_sha: String,
    /// Raw unified diff (not yet bounded or redacted).
    pub diff: String,
}

/// Result returned by [`BridgeHooks::push_git_branch`] after pushing a local `bridge/*` branch.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchPushResult {
    /// Owning Bridge project slug.
    pub project_slug: String,
    /// Branch pushed (always under `bridge/*`).
    pub branch: String,
    /// Exact 40-char commit SHA pushed.
    pub head_sha: String,
    /// Remote name (always `"origin"`).
    pub remote: String,
}

/// Result returned by [`BridgeHooks::create_git_branch`] after cutting a fresh `bridge/*` branch.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchCreateResult {
    /// Owning Bridge project slug.
    pub project_slug: String,
    /// Branch created (always under `bridge/*`).
    pub branch: String,
    /// Base branch resolved (`origin/<base>` or `<base>`).
    pub base: String,
    /// Exact 40-char commit SHA the branch starts at.
    pub base_sha: String,
}

/// Validated parameters for [`BridgeHooks::create_github_pr`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatePullRequestSpec {
    /// Head branch on GitHub (always under `bridge/*`).
    pub head: String,
    /// Base branch (e.g. `"main"`).
    pub base: String,
    /// Pull request title (single-line, non-empty).
    pub title: String,
    /// Pull request body markdown.
    pub body: String,
    /// Whether to create the pull request as a draft.
    pub draft: bool,
}

/// Pull request metadata returned by [`BridgeHooks::create_github_pr`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedPullRequest {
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
    /// `true` when newly created, `false` when an existing open PR for `head` was returned.
    pub created: bool,
    /// IDs (or 8+ character prefixes) of the work items the requested head and body name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub task_refs: Vec<String>,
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

    /// Reads the diff of `head_sha` for `pr_number` in `project`'s repository from GitHub.
    async fn github_pr_diff(
        &self,
        project: &str,
        pr_number: u64,
        head_sha: &str,
    ) -> BridgeResult<PullRequestDiff> {
        let _ = (project, pr_number, head_sha);
        Err(github_not_configured())
    }

    /// Reads the failed checks of `pr_number` in `project`'s repository, with log tails.
    async fn github_failed_checks(
        &self,
        project: &str,
        pr_number: u64,
    ) -> BridgeResult<PullRequestChecks> {
        let _ = (project, pr_number);
        Err(github_not_configured())
    }

    /// Reads the latest CI check status for `project`'s default branch (e.g. `"main"`).
    ///
    /// Returns `Ok(None)` when the GitHub bridge is disabled or the repository has no checks on
    /// its default branch.
    async fn default_branch_checks_status(
        &self,
        project: &str,
    ) -> BridgeResult<Option<DefaultBranchChecks>> {
        let _ = project;
        Ok(None)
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

    /// Closes `pr_number` in `project`'s repository without merging it.
    ///
    /// Callers are responsible for authorization and for checking that the PR is open.
    async fn close_github_pr(&self, project: &str, pr_number: u64) -> BridgeResult<()> {
        let _ = (project, pr_number);
        Err(github_not_configured())
    }

    /// Marks `pr_number` ready for review (`draft == false`) or turns it back into a draft.
    ///
    /// Callers are responsible for authorization and for checking that the PR is open.
    async fn set_github_pr_draft(
        &self,
        project: &str,
        pr_number: u64,
        draft: bool,
    ) -> BridgeResult<()> {
        let _ = (project, pr_number, draft);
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

    /// Pushes a local `bridge/*` branch of `project` to `origin` (non-force, explicit refspec).
    ///
    /// Callers are responsible for authorization and ownership checks (see `bridge_git_push`).
    async fn push_git_branch(
        &self,
        project: &str,
        branch: &str,
        expected_head_sha: Option<&str>,
    ) -> BridgeResult<BranchPushResult> {
        let _ = (project, branch, expected_head_sha);
        Err(github_not_configured())
    }

    /// Creates a fresh local `bridge/*` branch of `project` off `base` (never overwrites or
    /// force-pushes). Callers are responsible for authorization and ownership checks (see
    /// `bridge_git_branch`).
    async fn create_git_branch(
        &self,
        project: &str,
        branch: &str,
        base: &str,
    ) -> BridgeResult<BranchCreateResult> {
        let _ = (project, branch, base);
        Err(github_not_configured())
    }

    /// Creates a GitHub pull request for `project` (or returns the existing open PR for `spec.head`).
    ///
    /// Callers are responsible for authorization and ownership checks (see `bridge_pr_create`).
    async fn create_github_pr(
        &self,
        project: &str,
        spec: CreatePullRequestSpec,
    ) -> BridgeResult<CreatedPullRequest> {
        let _ = (project, spec);
        Err(github_not_configured())
    }

    /// Starts executing already-queued verification `runs` (each paired with the admin-defined
    /// suite it snapshots) for `project` at the exact commit `sha`, in the background.
    ///
    /// Returns once the work is scheduled; implementations update each run through
    /// [`bridge_core::BridgeStore::update_verification_run`]. Callers are responsible for
    /// authorization and for only passing admin-configured suites (see `bridge_verify`).
    async fn start_verification(
        &self,
        project: &str,
        sha: &str,
        runs: Vec<(VerificationRun, VerifySuite)>,
    ) -> BridgeResult<()> {
        let _ = (project, sha, runs);
        Err(BridgeError::Connector(
            "hub verification runner is not configured on this server".to_string(),
        ))
    }

    /// Resolves the hub's local git checkout for `project` (used for read-only diffs).
    ///
    /// Returns [`BridgeError::Connector`] when this server has no local repository access.
    async fn project_repo_dir(&self, project: &str) -> BridgeResult<PathBuf> {
        let _ = project;
        Err(BridgeError::Connector(
            "local repository access is not configured on this server".to_string(),
        ))
    }

    /// Returns a live snapshot of active and queued host build leases.
    async fn build_leases_snapshot(&self) -> BridgeResult<BuildLeaseSnapshot> {
        Err(BridgeError::InvalidInput(
            "build lease pool is not attached to this server".to_string(),
        ))
    }

    /// Releases or cancels a host build lease by ID, returning `(released, updated_snapshot)`.
    async fn release_build_lease(
        &self,
        lease_id: &str,
    ) -> BridgeResult<(bool, BuildLeaseSnapshot)> {
        let _ = lease_id;
        Err(BridgeError::InvalidInput(
            "build lease pool is not attached to this server".to_string(),
        ))
    }

    /// Validates that `target_agent_id` is configured and permitted to run subagent work for
    /// `project_slug` (e.g. checked against live dispatcher config and `allowed_agents`).
    async fn validate_subagent_target(
        &self,
        project_slug: &str,
        target_agent_id: &str,
    ) -> BridgeResult<()> {
        let _ = (project_slug, target_agent_id);
        Ok(())
    }

    /// Runs hybrid (vector + lexical + trigger) search over project memories via the hub memory
    /// engine, returning `Ok(None)` when no memory engine is attached so MCP falls back to `FTS5`.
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
        let _ = (
            project,
            query,
            concepts,
            kinds,
            recall_modes,
            agent_id,
            mode,
            top_k,
            min_similarity_override,
        );
        Ok(None)
    }

    /// Lists effective project memories (Hub SQLite + pinned default-branch repo memories with
    /// admin overrides applied), returning `Ok(None)` when no memory engine is attached.
    async fn list_effective_project_memories(
        &self,
        project: &str,
        filter: &MemoryFilter,
    ) -> BridgeResult<Option<Vec<ProjectMemory>>> {
        let _ = (project, filter);
        Ok(None)
    }

    /// Notifies the hub memory engine that `memory_id` in `project` was created, updated, or
    /// deleted so it can refresh caches, mirrors, and background embeddings.
    async fn on_memory_mutated(&self, project: &str, memory_id: &str, deleted: bool) {
        let _ = (project, memory_id, deleted);
    }

    /// Notifies the hub skill engine that skills for `project` (`None` = Hub-global) were created,
    /// updated, or deleted so it can invalidate skill vector caches and schedule background
    /// re-embedding.
    async fn on_skill_mutated(&self, project: Option<&str>) {
        let _ = project;
    }

    /// Finds near-duplicate memories in `project` using the hub memory engine's semantic +
    /// lexical matcher, returning `Ok(None)` when no memory engine is attached.
    async fn find_similar_project_memories(
        &self,
        project: &str,
        title: &str,
        body: &str,
        concepts: &[String],
        exclude_id: Option<&str>,
    ) -> BridgeResult<Option<Vec<MemoryRecallHit>>> {
        let _ = (project, title, body, concepts, exclude_id);
        Ok(None)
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

/// Options passed to [`FlowRuntimeHooks::run_flow`].
#[derive(Debug, Clone, Default)]
pub struct FlowRunHookOptions {
    /// When `true`, intercepts all writes via the Dry-Run interceptor and records a Mutation Plan.
    pub dry_run: bool,
    /// Explicit trigger/launch inputs exposed as `{{trigger.*}}`.
    pub inputs: Value,
    /// When `true`, replays the latest real historical trigger event payload for this Flow/trigger.
    pub use_last_real_event: bool,
    /// Optional explicit historical run ID whose trigger payload should be replayed.
    pub replay_trigger_from_run_id: Option<String>,
    /// When `true` on a manual live run, bypasses daily run/cost budget limits.
    pub override_budget: bool,
}

/// Options passed to [`FlowRuntimeHooks::dry_run_draft`].
#[derive(Debug, Clone, Default)]
pub struct FlowDraftDryRunHookOptions {
    /// Explicit trigger/launch inputs exposed as `{{trigger.*}}`.
    pub inputs: Value,
    /// When `true`, replays the latest real historical trigger event payload matching the draft.
    pub use_last_real_event: bool,
    /// Optional explicit historical run ID whose trigger payload should be replayed.
    pub replay_trigger_from_run_id: Option<String>,
}

/// Options passed to [`FlowRuntimeHooks::crystallize_block`].
#[derive(Debug, Clone, Default)]
pub struct CrystallizeBlockHookOptions {
    /// Optional explicit deterministic handler URI (e.g. `builtin://...`, `shell://...`).
    pub handler: Option<String>,
    /// Optional complete YAML+Markdown override for the crystallized block.
    pub markdown: Option<String>,
    /// When `true`, verifies samples without promoting/persisting the crystallized block.
    pub dry_run_only: bool,
    /// When `true`, promotes even when `match_rate < 1.0` or zero samples exist.
    pub force: bool,
}

/// Optional runtime hooks injected into [`crate::McpState`] by `bridge-server` so MCP Flow tools
/// (`bridge_flow_run`, `bridge_flow_draft_dry_run`, `bridge_flow_run_replay`, `bridge_flow_run_debug`,
/// `bridge_flow_block_test`) execute directly through the Hub's modular `FlowEngine`.
#[async_trait]
pub trait FlowRuntimeHooks: Send + Sync {
    /// Executes a published or built-in Flow in live or Dry Run mode.
    async fn run_flow(
        &self,
        project_slug: &str,
        flow_id: &str,
        actor_id: &str,
        opts: FlowRunHookOptions,
    ) -> BridgeResult<FlowRunWithEvents>;

    /// Executes a `FlowDraft` (including its `draft://` custom blocks) in Dry Run mode.
    async fn dry_run_draft(
        &self,
        draft_id: &str,
        actor_id: &str,
        opts: FlowDraftDryRunHookOptions,
    ) -> BridgeResult<FlowRunWithEvents>;

    /// Replays or forks a historical run starting from `from_step_id`.
    async fn replay_flow_run(
        &self,
        run_id: &str,
        from_step_id: &str,
        input_overrides: Option<Value>,
        dry_run: bool,
        actor_id: &str,
    ) -> BridgeResult<FlowRunWithEvents>;

    /// First-class "Debug with Agent": creates or reuses a Bridge debug thread preloaded with
    /// secret-redacted failed-run context and wakes an agent.
    async fn debug_flow_run(
        &self,
        run_id: &str,
        step_id: Option<&str>,
        agent_id: Option<&str>,
        force_new: bool,
        note: Option<&str>,
        actor_id: &str,
    ) -> BridgeResult<Value>;

    /// Validates and tests a single Trigger or Action YAML+Markdown block in isolation.
    async fn test_flow_block(
        &self,
        project_slug: &str,
        block_id: Option<&str>,
        markdown: Option<&str>,
        inputs: Value,
        dry_run: bool,
        actor_id: &str,
    ) -> BridgeResult<Value>;

    /// Verifies and optionally promotes a deterministic crystallized version of `block_id`
    /// against historical [`bridge_core::BlockExecutionSample`]s.
    async fn crystallize_block(
        &self,
        project_slug: &str,
        block_id: &str,
        actor_id: &str,
        opts: CrystallizeBlockHookOptions,
    ) -> BridgeResult<bridge_core::CrystallizeResult>;

    /// Batch dry-runs all pinned [`bridge_core::FlowTestFixture`]s against a Flow (or Draft).
    async fn run_flow_fixtures(
        &self,
        project_slug: &str,
        flow_id: &str,
        draft_id: Option<&str>,
        actor_id: &str,
    ) -> BridgeResult<bridge_core::FlowFixtureSuiteResult>;
}

/// Fallback [`FlowRuntimeHooks`] used when no full `FlowEngine` is attached (e.g. standalone
/// `bridge-mcp` unit tests). Validates and dry-runs blocks directly using `bridge-core`.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopFlowRuntimeHooks;

#[async_trait]
impl FlowRuntimeHooks for NoopFlowRuntimeHooks {
    async fn run_flow(
        &self,
        _project_slug: &str,
        _flow_id: &str,
        _actor_id: &str,
        _opts: FlowRunHookOptions,
    ) -> BridgeResult<FlowRunWithEvents> {
        Err(BridgeError::Connector(
            "flow execution engine is not attached to this MCP host".to_string(),
        ))
    }

    async fn dry_run_draft(
        &self,
        _draft_id: &str,
        _actor_id: &str,
        _opts: FlowDraftDryRunHookOptions,
    ) -> BridgeResult<FlowRunWithEvents> {
        Err(BridgeError::Connector(
            "flow execution engine is not attached to this MCP host".to_string(),
        ))
    }

    async fn replay_flow_run(
        &self,
        _run_id: &str,
        _from_step_id: &str,
        _input_overrides: Option<Value>,
        _dry_run: bool,
        _actor_id: &str,
    ) -> BridgeResult<FlowRunWithEvents> {
        Err(BridgeError::Connector(
            "flow execution engine is not attached to this MCP host".to_string(),
        ))
    }

    async fn debug_flow_run(
        &self,
        _run_id: &str,
        _step_id: Option<&str>,
        _agent_id: Option<&str>,
        _force_new: bool,
        _note: Option<&str>,
        _actor_id: &str,
    ) -> BridgeResult<Value> {
        Err(BridgeError::Connector(
            "flow debug engine is not attached to this MCP host".to_string(),
        ))
    }

    async fn test_flow_block(
        &self,
        _project_slug: &str,
        block_id: Option<&str>,
        markdown: Option<&str>,
        inputs: Value,
        _dry_run: bool,
        _actor_id: &str,
    ) -> BridgeResult<Value> {
        let block = if let Some(md) = markdown.map(str::trim).filter(|s| !s.is_empty()) {
            parse_block_markdown(md)?
        } else if let Some(bid) = block_id.map(str::trim).filter(|s| !s.is_empty()) {
            let reg = FlowRegistry::load_embedded()?;
            reg.get_block(bid)
                .cloned()
                .ok_or_else(|| BridgeError::NotFound(format!("flow block '{bid}'")))?
        } else {
            return Err(BridgeError::InvalidInput(
                "either 'block_id' or 'markdown' is required".to_string(),
            ));
        };

        let mut env = bridge_core::FlowEvalEnv::default();
        if let Some(map) = inputs.as_object() {
            for (k, v) in map {
                env.inputs.insert(k.clone(), v.clone());
            }
        }
        let summary = resolve_template_string(&block.dry_run.summary_template, &env)
            .ok()
            .and_then(|v| v.as_str().map(ToString::to_string))
            .unwrap_or_else(|| block.dry_run.summary_template.clone());
        let output = block
            .dry_run
            .mock_output
            .clone()
            .unwrap_or_else(|| json!({ "simulated": true, "summary": summary }));
        Ok(json!({
            "valid": true,
            "block": block,
            "diagnostics": [],
            "errors": [],
            "warnings": [],
            "output": output,
            "dry_run_preview": summary,
            "mutation_plan": [],
            "trace": [{ "kind": "dry_run", "title": "Validated & simulated block", "detail": summary }],
        }))
    }

    async fn crystallize_block(
        &self,
        _project_slug: &str,
        _block_id: &str,
        _actor_id: &str,
        _opts: CrystallizeBlockHookOptions,
    ) -> BridgeResult<bridge_core::CrystallizeResult> {
        Err(BridgeError::Connector(
            "flow crystallization engine is not attached to this MCP host".to_string(),
        ))
    }

    async fn run_flow_fixtures(
        &self,
        _project_slug: &str,
        _flow_id: &str,
        _draft_id: Option<&str>,
        _actor_id: &str,
    ) -> BridgeResult<bridge_core::FlowFixtureSuiteResult> {
        Err(BridgeError::Connector(
            "flow fixture runner is not attached to this MCP host".to_string(),
        ))
    }
}
