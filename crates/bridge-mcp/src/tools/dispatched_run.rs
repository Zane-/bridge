//! Shared fail-closed active dispatched-run resolution for MCP tool handlers.
//!
//! Dynamic-config harnesses (such as `claude --mcp-config`) attach `X-Bridge-Dispatched-Run`
//! on every `/mcp` call, naming the exact active run. Static-MCP harnesses (such as `agy` using
//! pre-registered `bridge-dispatched-edit`) attach `X-Bridge-Dispatched` and
//! `X-Bridge-Dispatched-Profile` without a per-turn run ID.
//!
//! This module resolves and validates active `WorktreeEdit` runs for both modes while preserving
//! strict anti-poisoning and provenance invariants:
//! - Explicit `X-Bridge-Dispatched-Run` validates that exact run.
//! - Missing `X-Bridge-Dispatched-Run` resolves ONLY active (`Claimed`/`Running`) `WorktreeEdit`
//!   runs owned by `caller.agent_id` whose persisted `runtime` is registered as
//!   `HarnessMcpHeaderMode::StaticProfileConfig` (e.g. `"agy"`). Zero matching runs still fails
//!   closed with [`BridgeError::Forbidden`], so dynamic-config harnesses (`claude`) or stale
//!   dispatched headers outside an active run can never bypass run validation.
//! - Security checks across static-MCP runs take the **strict intersection** over every active
//!   static-MCP `WorktreeEdit` run for `caller.agent_id` so an untrusted (`Discord`/`GitHub`) or
//!   autonomous/subagent turn can never piggyback on a concurrent trusted human-admin turn.

use std::collections::BTreeSet;

use bridge_core::{
    AgentRole, BridgeError, BridgeResult, DispatchRun, DispatchRunFilter, DispatchRunState,
    MessageSource, Origin, PermissionProfile, SUBAGENT_CHANNEL_PREFIX,
    runtime_uses_static_mcp_config,
};

use crate::state::{McpCaller, McpState};

/// Maximum active runs scanned when resolving static-MCP callers without `X-Bridge-Dispatched-Run`.
const STATIC_MCP_RUN_SCAN_LIMIT: usize = 50;

/// Validated active `WorktreeEdit` run(s) backing a dispatched MCP tool call.
#[derive(Debug, Clone)]
pub(super) struct ResolvedDispatchedRuns {
    /// Non-empty set of active (`Claimed` or `Running`) `WorktreeEdit` runs backing this call.
    /// Contains exactly 1 run when `from_static_mcp == false`.
    pub runs: Vec<DispatchRun>,
    /// `true` when resolved via static-MCP active-run lookup (`X-Bridge-Dispatched-Run` omitted).
    pub from_static_mcp: bool,
}

impl ResolvedDispatchedRuns {
    /// Returns the unambiguous active run ID when there is exactly one backing run.
    #[must_use]
    pub fn single_run_id(&self) -> Option<&str> {
        if self.runs.len() == 1 {
            Some(self.runs[0].id.as_str())
        } else {
            None
        }
    }

    /// Returns the unambiguous active run ID scoped to `project_slug`, if exactly one backing
    /// run targets that project.
    #[must_use]
    pub fn single_run_id_for_project(&self, project_slug: &str) -> Option<&str> {
        let mut matched: Option<&str> = None;
        for run in &self.runs {
            if run
                .project_slug
                .trim()
                .eq_ignore_ascii_case(project_slug.trim())
            {
                if matched.is_some() {
                    return None;
                }
                matched = Some(run.id.as_str());
            }
        }
        matched
    }

    /// Returns `true` if any backing active run belongs to `project_slug`.
    #[must_use]
    pub fn includes_project(&self, project_slug: &str) -> bool {
        self.runs.iter().any(|run| {
            run.project_slug
                .trim()
                .eq_ignore_ascii_case(project_slug.trim())
        })
    }

    /// Returns `true` when `run_id` matches any active backing run of this caller.
    #[must_use]
    pub fn contains_run_id(&self, run_id: &str) -> bool {
        self.runs.iter().any(|run| run.id == run_id)
    }
}

#[must_use]
pub(super) fn is_active_run_state(state: DispatchRunState) -> bool {
    matches!(state, DispatchRunState::Claimed | DispatchRunState::Running)
}

/// Returns `true` if `run` is a direct, non-subagent, owner-only `Admin` turn over `Web`/`Mcp`.
#[must_use]
pub(super) fn run_is_owner_admin_web_or_mcp(run: &DispatchRun) -> bool {
    !run.scope_key.trim().starts_with(SUBAGENT_CHANNEL_PREFIX)
        && run.origin.as_ref().is_some_and(Origin::is_owner_only)
        && run.trigger_author_role == Some(AgentRole::Admin)
        && matches!(run.trigger_source, MessageSource::Web | MessageSource::Mcp)
}

/// Resolves and validates active `WorktreeEdit` run(s) for a dispatched caller.
///
/// # Errors
/// Returns [`BridgeError::Forbidden`] if the caller is not in `WorktreeEdit`, the explicit run ID
/// is unknown/terminal/unowned/wrong-profile, or a static-MCP caller has zero active static-MCP
/// `WorktreeEdit` runs.
pub(super) async fn resolve_active_worktree_runs(
    state: &McpState,
    caller: &McpCaller,
    allow_admin_any_agent: bool,
) -> BridgeResult<ResolvedDispatchedRuns> {
    if !caller.dispatched || caller.dispatched_profile != Some(PermissionProfile::WorktreeEdit) {
        return Err(BridgeError::Forbidden);
    }

    if let Some(run_id) = caller.dispatched_run_id.as_deref() {
        let Some(run) = state.store.get_dispatch_run(run_id).await? else {
            return Err(BridgeError::Forbidden);
        };
        if !is_active_run_state(run.state) {
            return Err(BridgeError::Forbidden);
        }
        if run.permission_profile != PermissionProfile::WorktreeEdit {
            return Err(BridgeError::Forbidden);
        }
        let owns_run = run
            .agent_id
            .trim()
            .eq_ignore_ascii_case(caller.agent_id.trim());
        let admin_override = allow_admin_any_agent && caller.role == AgentRole::Admin;
        if !owns_run && !admin_override {
            return Err(BridgeError::Forbidden);
        }
        return Ok(ResolvedDispatchedRuns {
            runs: vec![run],
            from_static_mcp: false,
        });
    }

    // Static-MCP fallback (e.g. `agy` via `bridge-dispatched-edit`): only active `WorktreeEdit`
    // runs whose persisted runtime is registered as `StaticProfileConfig` qualify.
    let active: Vec<DispatchRun> = state
        .store
        .query_dispatch_runs(DispatchRunFilter {
            agent_id: Some(caller.agent_id.clone()),
            limit: Some(STATIC_MCP_RUN_SCAN_LIMIT),
            ..DispatchRunFilter::default()
        })
        .await?
        .into_iter()
        .filter(|run| {
            run.agent_id
                .trim()
                .eq_ignore_ascii_case(caller.agent_id.trim())
                && is_active_run_state(run.state)
                && run.permission_profile == PermissionProfile::WorktreeEdit
                && runtime_uses_static_mcp_config(&run.runtime)
        })
        .collect();

    if active.is_empty() {
        return Err(BridgeError::Forbidden);
    }

    Ok(ResolvedDispatchedRuns {
        runs: active,
        from_static_mcp: true,
    })
}

/// Fails closed with [`BridgeError::Forbidden`] if ANY run in `runs` originated from or coalesced
/// an untrusted external transport (`Discord` or `GitHub`).
pub(super) async fn ensure_all_runs_trusted(
    state: &McpState,
    runs: &[DispatchRun],
) -> BridgeResult<()> {
    for run in runs {
        if matches!(
            run.trigger_source,
            MessageSource::Discord | MessageSource::GitHub
        ) || state
            .store
            .dispatch_run_has_untrusted_trigger(&run.id)
            .await?
        {
            return Err(BridgeError::Forbidden);
        }
    }
    Ok(())
}

/// Infers a unique project slug for a dispatched caller when the tool call omitted `project`.
///
/// - With explicit `X-Bridge-Dispatched-Run`: returns that run's project if owned by the caller.
/// - Without `X-Bridge-Dispatched-Run` (static-MCP): returns the project only when all active
///   static-MCP `WorktreeEdit` runs for `caller.agent_id` target a single unique project.
pub(super) async fn infer_dispatched_project(
    state: &McpState,
    caller: &McpCaller,
) -> BridgeResult<Option<String>> {
    if let Some(run_id) = caller.dispatched_run_id.as_deref() {
        if let Some(run) = state.store.get_dispatch_run(run_id).await?
            && run
                .agent_id
                .trim()
                .eq_ignore_ascii_case(caller.agent_id.trim())
        {
            return Ok(Some(run.project_slug));
        }
        return Ok(None);
    }

    if !caller.dispatched || caller.dispatched_profile != Some(PermissionProfile::WorktreeEdit) {
        return Ok(None);
    }

    let projects: BTreeSet<String> = state
        .store
        .query_dispatch_runs(DispatchRunFilter {
            agent_id: Some(caller.agent_id.clone()),
            limit: Some(STATIC_MCP_RUN_SCAN_LIMIT),
            ..DispatchRunFilter::default()
        })
        .await?
        .into_iter()
        .filter(|run| {
            run.agent_id
                .trim()
                .eq_ignore_ascii_case(caller.agent_id.trim())
                && is_active_run_state(run.state)
                && run.permission_profile == PermissionProfile::WorktreeEdit
                && runtime_uses_static_mcp_config(&run.runtime)
        })
        .map(|run| run.project_slug.trim().to_ascii_lowercase())
        .filter(|slug| !slug.is_empty())
        .collect();

    if projects.len() == 1 {
        Ok(projects.into_iter().next())
    } else {
        Ok(None)
    }
}
