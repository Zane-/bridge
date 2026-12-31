//! Owner-config authority shared by the skill and autopilot write tools.
//!
//! Skills shape every future turn's prompt and autopilots run actions on the hub machine, so only
//! the hub owner (or an agent acting on the owner's direct, untainted request) may change them.

use bridge_core::{
    AgentRole, BridgeError, BridgeResult, DispatchRun, DispatchRunState, HUB_GLOBAL_SKILL_SCOPE,
    MemberRole, MessageSource, Origin, PermissionProfile, SUBAGENT_CHANNEL_PREFIX,
};

use crate::state::{McpCaller, McpState};

/// Proof that a caller may change hub-owner configuration (skills and autopilots).
///
/// Holds the verified dispatched run, if any, so the target project of a write can be checked
/// against it after the target row has been looked up.
#[derive(Debug)]
pub(super) struct OwnerConfigAuthority {
    run: Option<DispatchRun>,
}

impl OwnerConfigAuthority {
    /// Checks that the authority covers `target_project_slug` (`None` = Hub-global).
    ///
    /// A dispatched owner turn may only change the project its run serves (or Hub-global
    /// configuration); a direct owner or interactive owner-trusted session may change any.
    ///
    /// # Errors
    /// Returns [`BridgeError::Forbidden`] when a dispatched run serves another project.
    pub(super) fn ensure_target(&self, target_project_slug: Option<&str>) -> BridgeResult<()> {
        match (&self.run, target_project_slug) {
            (Some(run), Some(slug))
                if !run.project_slug.trim().eq_ignore_ascii_case(slug.trim()) =>
            {
                Err(BridgeError::Forbidden)
            }
            _ => Ok(()),
        }
    }
}

/// Verifies the caller may change hub-owner configuration, without yet naming a target.
///
/// - Rejects remote members, voice call sessions, held turns, and roles other than
///   `Admin`/`Agent`.
/// - Permits direct (non-dispatched) `Admin` and interactive owner-trusted local `Agent` sessions.
/// - For dispatched sessions, requires a live (`Claimed`/`Running`) `worktree_edit` run owned by
///   the caller (or any run for an `Admin` caller), outside any subagent scope, triggered directly
///   by the hub owner over `web`/`mcp` with an owner-only origin and no untrusted (Discord/GitHub)
///   message in its batch.
///
/// # Errors
/// Returns [`BridgeError::Forbidden`] when any check fails, or a store error.
pub(super) async fn owner_config_authority(
    state: &McpState,
    caller: &McpCaller,
) -> BridgeResult<OwnerConfigAuthority> {
    if caller.member.is_some() || caller.call.is_some() || caller.held_to.is_some() {
        return Err(BridgeError::Forbidden);
    }
    if !matches!(caller.role, AgentRole::Admin | AgentRole::Agent) {
        return Err(BridgeError::Forbidden);
    }
    if !caller.dispatched {
        return Ok(OwnerConfigAuthority { run: None });
    }
    if caller.dispatched_profile != Some(PermissionProfile::WorktreeEdit) {
        return Err(BridgeError::Forbidden);
    }
    let Some(run_id) = caller.dispatched_run_id.as_deref() else {
        return Err(BridgeError::Forbidden);
    };
    let Some(run) = state.store.get_dispatch_run(run_id).await? else {
        return Err(BridgeError::Forbidden);
    };
    if !matches!(
        run.state,
        DispatchRunState::Claimed | DispatchRunState::Running
    ) {
        return Err(BridgeError::Forbidden);
    }
    if run.permission_profile != PermissionProfile::WorktreeEdit {
        return Err(BridgeError::Forbidden);
    }
    let owns_run = run
        .agent_id
        .trim()
        .eq_ignore_ascii_case(caller.agent_id.trim());
    if !owns_run && caller.role != AgentRole::Admin {
        return Err(BridgeError::Forbidden);
    }
    if run.scope_key.trim().starts_with(SUBAGENT_CHANNEL_PREFIX) {
        return Err(BridgeError::Forbidden);
    }
    let owner_triggered = run.origin.as_ref().is_some_and(Origin::is_owner_only)
        && run.trigger_author_role == Some(AgentRole::Admin)
        && matches!(run.trigger_source, MessageSource::Web | MessageSource::Mcp);
    if !owner_triggered
        || state
            .store
            .dispatch_run_has_untrusted_trigger(&run.id)
            .await?
    {
        return Err(BridgeError::Forbidden);
    }
    Ok(OwnerConfigAuthority { run: Some(run) })
}

/// Verifies the caller may change hub-owner configuration for `target_project_slug`
/// (`None` = Hub-global).
///
/// # Errors
/// Returns [`BridgeError::Forbidden`] when the caller lacks owner-config authority or a
/// dispatched owner turn targets another project, or a store error.
pub(super) async fn require_owner_config_authority(
    state: &McpState,
    caller: &McpCaller,
    target_project_slug: Option<&str>,
) -> BridgeResult<()> {
    owner_config_authority(state, caller)
        .await?
        .ensure_target(target_project_slug)
}

fn clean(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

/// Resolves the project a skill/autopilot tool targets: the explicit `project` argument, else the
/// call session's project, the single project a held turn is held to, or the caller's own
/// dispatched run's project. Returns `None` when nothing names one.
///
/// The slug is lowercased; the reserved Hub-global skill scope is never accepted as a project.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] for the reserved Hub-global scope, or a store error.
pub(super) async fn infer_project(
    state: &McpState,
    caller: &McpCaller,
    explicit: Option<&str>,
) -> BridgeResult<Option<String>> {
    let raw = if let Some(slug) = clean(explicit) {
        Some(slug)
    } else if let Some(call) = &caller.call {
        Some(call.project_slug.clone())
    } else if let Some(held) = &caller.held_to
        && held.len() == 1
    {
        held.iter().next().cloned()
    } else if let Some(run_id) = caller.dispatched_run_id.as_deref()
        && let Some(run) = state.store.get_dispatch_run(run_id).await?
        && run
            .agent_id
            .trim()
            .eq_ignore_ascii_case(caller.agent_id.trim())
    {
        Some(run.project_slug)
    } else {
        None
    };
    let Some(slug) = raw.map(|s| s.trim().to_ascii_lowercase()) else {
        return Ok(None);
    };
    if slug.is_empty() {
        return Ok(None);
    }
    if slug == HUB_GLOBAL_SKILL_SCOPE {
        return Err(BridgeError::InvalidInput(format!(
            "'{HUB_GLOBAL_SKILL_SCOPE}' is reserved for Hub-global skills and is not a project slug"
        )));
    }
    Ok(Some(slug))
}

/// Errors with [`BridgeError::InvalidInput`] naming the missing `project` argument.
pub(super) fn project_required() -> BridgeError {
    BridgeError::InvalidInput(
        "'project' (or 'project_slug') is required when not inferable from session context"
            .to_string(),
    )
}

/// Checks the caller may read `slug` (`Viewer` reach) and that the project exists.
///
/// # Errors
/// Returns [`BridgeError::Forbidden`] when out of reach, [`BridgeError::NotFound`] when the
/// project does not exist, or a store error.
pub(super) async fn require_readable_project(
    state: &McpState,
    caller: &McpCaller,
    slug: &str,
) -> BridgeResult<()> {
    if !caller.reach(MemberRole::Viewer).includes(slug) {
        return Err(BridgeError::Forbidden);
    }
    require_existing_project(state, slug).await
}

/// Checks that project `slug` exists.
///
/// # Errors
/// Returns [`BridgeError::NotFound`] when it does not, or a store error.
pub(super) async fn require_existing_project(state: &McpState, slug: &str) -> BridgeResult<()> {
    if state.store.get_project(slug).await?.is_none() {
        return Err(BridgeError::NotFound(format!("project '{slug}'")));
    }
    Ok(())
}
