//! Governance, provenance, lookup, and duplicate-detection helpers for Project Memory MCP tools.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use bridge_core::{
    AgentRole, ApprovalFilter, ApprovalKind, ApprovalState, BridgeError, BridgeResult,
    DispatchRunState, MAX_MEMORY_PRIORITY, MAX_MEMORY_SLUG_CHARS, MemberRole, MemoryConfidence,
    MemoryFilter, MemoryLink, MemoryLinkRel, MemoryRecallHit, MemoryRecallMode, MemoryScope,
    MemorySource, MessageSource, Origin, PINNED_BUDGET_DECISION_ACTION_KIND, PermissionProfile,
    PinnedBudgetCheck, ProjectMemory, SUBAGENT_CHANNEL_PREFIX, UpdateProjectMemory,
    UpsertRepoMemoryOverride, build_pinned_budget_decision_request,
    build_pinned_budget_decision_target, estimate_memory_pinned_chars, evaluate_pinned_budget,
};
use serde_json::{Value, json};

use crate::state::{McpCaller, McpState};

pub(super) const MAX_SIMILAR_RESULTS: usize = 5;
pub(super) const REQUESTED_RECALL_META_KEY: &str = "requested_recall_mode";
pub(super) const PINNED_BUDGET_BLOCKED_META_KEY: &str = "pinned_budget_blocked";
pub(super) const PINNED_BUDGET_APPROVAL_ID_META_KEY: &str = "pinned_budget_approval_id";
pub(super) const PINNED_BUDGET_STAGED_NOTE: &str = "Pinned memory budget (~10K tokens) exceeded; staged for review and raised a Needs You decision card (Evict / Compact / Keep Ambient / Discard).";

const LEXICAL_STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "by", "for", "from", "has", "have", "in", "is",
    "it", "of", "on", "or", "that", "the", "this", "to", "was", "were", "with",
];

#[derive(Debug, Clone, Copy)]
pub(super) struct MemoryWriteContext {
    /// Direct hub owner/admin (`AgentRole::Admin`, non-member, non-dispatched, non-held).
    pub is_hub_admin: bool,
    /// Verified human-admin turn (either direct hub admin or a human-admin-triggered owner
    /// `WorktreeEdit` dispatched run over `Web`/`Mcp`, never a subagent or member-origin turn).
    pub is_human_admin_turn: bool,
    /// Invited project member (`caller.member.is_some()`).
    pub is_member: bool,
    /// Source stamped on newly created memories (`Human` vs `Agent`).
    pub source: MemorySource,
    /// Default confidence for non-pinned writes.
    pub default_confidence: MemoryConfidence,
}

pub(super) fn clean_opt(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

pub(super) fn is_hub_owner_admin(caller: &McpCaller) -> bool {
    caller.role == AgentRole::Admin
        && !caller.dispatched
        && caller.member.is_none()
        && caller.call.is_none()
        && caller.held_to.is_none()
}

/// Resolves the target project slug from explicit args or caller/session context and verifies
/// the caller's project reach for `needed` role.
pub(super) async fn resolve_project(
    state: &McpState,
    caller: &McpCaller,
    explicit: Option<String>,
    needed: MemberRole,
) -> BridgeResult<String> {
    let raw = if let Some(slug) = clean_opt(explicit.as_deref()) {
        slug
    } else if let Some(ref call) = caller.call {
        call.project_slug.clone()
    } else if let Some(ref held) = caller.held_to
        && held.len() == 1
        && let Some(only) = held.iter().next()
    {
        only.clone()
    } else if let Some(ref run_id) = caller.dispatched_run_id
        && let Some(run) = state.store.get_dispatch_run(run_id).await?
        && run
            .agent_id
            .trim()
            .eq_ignore_ascii_case(caller.agent_id.trim())
    {
        run.project_slug
    } else {
        return Err(BridgeError::InvalidInput(
            "'project' (or 'project_slug') is required when not inferable from session context"
                .to_string(),
        ));
    };

    let normalized = raw.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return Err(BridgeError::InvalidInput(
            "'project' must not be empty".to_string(),
        ));
    }
    if !caller.reach(needed).includes(&normalized) {
        return Err(BridgeError::Forbidden);
    }
    Ok(normalized)
}

/// Classifies write provenance and enforces anti-poisoning boundaries (blocking `ReadOnly`, call
/// sessions, `ReadReviewReply`, missing/unknown/terminal dispatched run IDs, and untrusted external
/// Discord/GitHub dispatched or coalesced triggers).
pub(super) async fn resolve_write_context(
    state: &McpState,
    caller: &McpCaller,
    project_slug: &str,
) -> BridgeResult<MemoryWriteContext> {
    if caller.call.is_some() || !caller.role.can_write() {
        return Err(BridgeError::Forbidden);
    }

    if caller.dispatched {
        if caller.dispatched_profile != Some(PermissionProfile::WorktreeEdit) {
            return Err(BridgeError::Forbidden);
        }
        let Some(ref run_id) = caller.dispatched_run_id else {
            return Err(BridgeError::Forbidden);
        };
        let Some(run) = state.store.get_dispatch_run(run_id).await? else {
            return Err(BridgeError::Forbidden);
        };
        if !run
            .agent_id
            .trim()
            .eq_ignore_ascii_case(caller.agent_id.trim())
        {
            return Err(BridgeError::Forbidden);
        }
        if !matches!(
            run.state,
            DispatchRunState::Claimed | DispatchRunState::Running
        ) {
            return Err(BridgeError::Forbidden);
        }
        if run.permission_profile != PermissionProfile::WorktreeEdit {
            return Err(BridgeError::Forbidden);
        }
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
        let is_subagent = run.scope_key.trim().starts_with(SUBAGENT_CHANNEL_PREFIX);
        let same_project = run
            .project_slug
            .trim()
            .eq_ignore_ascii_case(project_slug.trim());
        let owner_only = run.origin.as_ref().is_some_and(Origin::is_owner_only);
        let human_owner_triggered = !is_subagent
            && same_project
            && caller.member.is_none()
            && caller.held_to.is_none()
            && owner_only
            && run.trigger_author_role == Some(AgentRole::Admin)
            && matches!(run.trigger_source, MessageSource::Web | MessageSource::Mcp);
        return Ok(MemoryWriteContext {
            is_hub_admin: false,
            is_human_admin_turn: human_owner_triggered,
            is_member: caller.member.is_some(),
            source: MemorySource::Agent,
            default_confidence: if human_owner_triggered {
                MemoryConfidence::Confirmed
            } else {
                MemoryConfidence::Inferred
            },
        });
    }

    if caller.member.is_some() {
        let source = if caller.role == AgentRole::Admin {
            MemorySource::Human
        } else {
            MemorySource::Agent
        };
        return Ok(MemoryWriteContext {
            is_hub_admin: false,
            is_human_admin_turn: false,
            is_member: true,
            source,
            default_confidence: MemoryConfidence::Confirmed,
        });
    }

    if caller.role == AgentRole::Admin && caller.held_to.is_none() {
        return Ok(MemoryWriteContext {
            is_hub_admin: true,
            is_human_admin_turn: true,
            is_member: false,
            source: MemorySource::Human,
            default_confidence: MemoryConfidence::Confirmed,
        });
    }

    Ok(MemoryWriteContext {
        is_hub_admin: false,
        is_human_admin_turn: false,
        is_member: false,
        source: MemorySource::Agent,
        default_confidence: MemoryConfidence::Inferred,
    })
}

pub(super) fn can_modify_pinned(ctx: MemoryWriteContext, require_pin_approval: bool) -> bool {
    ctx.is_human_admin_turn || (!ctx.is_member && !require_pin_approval)
}

pub(super) fn is_memory_author(mem: &ProjectMemory, caller: &McpCaller) -> bool {
    mem.author_id
        .trim()
        .eq_ignore_ascii_case(caller.agent_id.trim())
}

/// Returns `true` when `caller` (under `ctx`) is authorized to mutate or merge into an existing
/// Hub-managed [`ProjectMemory`].
pub(super) fn can_mutate_hub_memory(
    mem: &ProjectMemory,
    caller: &McpCaller,
    ctx: MemoryWriteContext,
    require_pin_approval: bool,
) -> bool {
    if mem.source == MemorySource::Repo {
        return false;
    }
    if mem.recall == MemoryRecallMode::Pinned && !can_modify_pinned(ctx, require_pin_approval) {
        return false;
    }
    if ctx.is_member && !is_memory_author(mem, caller) {
        return false;
    }
    if mem.recall == MemoryRecallMode::Hidden
        && !ctx.is_human_admin_turn
        && !is_memory_author(mem, caller)
    {
        return false;
    }
    if !ctx.is_hub_admin && !mem.scope.matches(Some(&caller.agent_id), None) {
        return false;
    }
    true
}

pub(super) fn clear_staging_meta(meta: &mut BTreeMap<String, Value>) {
    meta.remove(REQUESTED_RECALL_META_KEY);
    meta.remove(PINNED_BUDGET_BLOCKED_META_KEY);
    meta.remove(PINNED_BUDGET_APPROVAL_ID_META_KEY);
}

pub(super) fn mark_pinned_budget_staged_meta(meta: &mut BTreeMap<String, Value>) {
    meta.insert(
        REQUESTED_RECALL_META_KEY.to_string(),
        Value::String("pinned".to_string()),
    );
    meta.insert(
        PINNED_BUDGET_BLOCKED_META_KEY.to_string(),
        Value::Bool(true),
    );
}

pub(super) fn extract_pinned_budget_staging_info(
    meta: &BTreeMap<String, Value>,
) -> (Option<String>, bool) {
    let approval_id = meta
        .get(PINNED_BUDGET_APPROVAL_ID_META_KEY)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let was_blocked = meta.get(PINNED_BUDGET_BLOCKED_META_KEY) == Some(&Value::Bool(true));
    (approval_id, was_blocked)
}

pub(super) fn is_still_pinned_budget_blocked(memory: &ProjectMemory) -> bool {
    memory.confidence == MemoryConfidence::NeedsReview
        && memory.meta.get(PINNED_BUDGET_BLOCKED_META_KEY) == Some(&Value::Bool(true))
}

/// Returns `true` when `existing` is already an active `Pinned` memory and the edited
/// `(next_title, next_body)` does not grow its estimated pinned character footprint, allowing
/// compaction edits even while a project is currently over budget.
pub(super) fn is_shrinking_active_pinned_edit(
    existing: &ProjectMemory,
    next_title: &str,
    next_body: &str,
) -> bool {
    existing.recall == MemoryRecallMode::Pinned
        && existing.confidence != MemoryConfidence::NeedsReview
        && estimate_memory_pinned_chars(next_title, next_body)
            <= estimate_memory_pinned_chars(&existing.title, &existing.body)
}

/// Evaluates pinned budget overflow for an update to an existing Hub memory, skipping the check
/// when the memory is already active `Pinned` and its rendered footprint is not growing.
pub(super) async fn check_pinned_budget_for_existing_update(
    state: &McpState,
    existing: &ProjectMemory,
    next_title: &str,
    next_body: &str,
    demoted_ids: &[String],
    budget_chars: usize,
) -> BridgeResult<Option<PinnedBudgetCheck>> {
    if is_shrinking_active_pinned_edit(existing, next_title, next_body) {
        return Ok(None);
    }
    check_pinned_budget_for_write(
        state,
        &existing.project_slug,
        Some(&existing.id),
        next_title,
        next_body,
        demoted_ids,
        budget_chars,
    )
    .await
}

/// Auto-cancels any linked pending `memory_pinned_budget` Decision Cards when a memory that was
/// previously budget-staged is no longer blocked after an MCP update/merge/checkpoint.
pub(super) async fn maybe_cancel_resolved_pinned_budget_approvals(
    state: &McpState,
    project_slug: &str,
    previous_meta: &BTreeMap<String, Value>,
    updated: &ProjectMemory,
    note: &str,
) {
    let (existing_approval_id, was_budget_blocked) =
        extract_pinned_budget_staging_info(previous_meta);
    if (existing_approval_id.is_some() || was_budget_blocked)
        && !is_still_pinned_budget_blocked(updated)
    {
        cancel_pending_pinned_budget_approvals(
            state,
            project_slug,
            &updated.id,
            existing_approval_id.as_deref(),
            note,
        )
        .await;
    }
}

/// Best-effort auto-cancellation of pending `memory_pinned_budget` Decision Cards targeting
/// `(project_slug, memory_id)` once an MCP mutation resolves, demotes, or deletes the memory.
pub(super) async fn cancel_pending_pinned_budget_approvals(
    state: &McpState,
    project_slug: &str,
    memory_id: &str,
    hint_approval_id: Option<&str>,
    note: &str,
) {
    let clean_slug = project_slug.trim().to_ascii_lowercase();
    let target = build_pinned_budget_decision_target(&clean_slug, memory_id);
    let mut ids = BTreeSet::new();

    if let Some(hint_id) = hint_approval_id.map(str::trim).filter(|s| !s.is_empty())
        && let Ok(Some(card)) = state.store.get_approval(hint_id).await
        && card.state == ApprovalState::Pending
        && card.project_slug.eq_ignore_ascii_case(&clean_slug)
        && card.action_kind == PINNED_BUDGET_DECISION_ACTION_KIND
        && card.target.eq_ignore_ascii_case(&target)
    {
        ids.insert(card.id);
    }

    if let Ok(pending) = state
        .store
        .list_approvals_with_kind(
            ApprovalFilter {
                project_slug: Some(clean_slug),
                channel: None,
                state: Some(ApprovalState::Pending),
                limit: Some(200),
            },
            Some(ApprovalKind::Decision),
        )
        .await
    {
        for card in pending {
            if card.action_kind == PINNED_BUDGET_DECISION_ACTION_KIND
                && card.target.eq_ignore_ascii_case(&target)
            {
                ids.insert(card.id);
            }
        }
    }

    for card_id in ids {
        let _ = state.store.auto_cancel_approval(&card_id, note).await;
    }
}

/// Resolves effective `(recall_mode, confidence, staged, meta)` for a requested recall mode.
pub(super) fn apply_pin_governance(
    requested: MemoryRecallMode,
    ctx: MemoryWriteContext,
    require_pin_approval: bool,
    mut meta: BTreeMap<String, Value>,
) -> BridgeResult<(
    MemoryRecallMode,
    MemoryConfidence,
    bool,
    BTreeMap<String, Value>,
)> {
    if requested != MemoryRecallMode::Pinned {
        if ctx.default_confidence != MemoryConfidence::NeedsReview {
            clear_staging_meta(&mut meta);
        }
        return Ok((requested, ctx.default_confidence, false, meta));
    }

    if ctx.is_human_admin_turn {
        clear_staging_meta(&mut meta);
        return Ok((
            MemoryRecallMode::Pinned,
            MemoryConfidence::Confirmed,
            false,
            meta,
        ));
    }

    if require_pin_approval {
        meta.insert(
            REQUESTED_RECALL_META_KEY.to_string(),
            Value::String("pinned".to_string()),
        );
        meta.remove(PINNED_BUDGET_BLOCKED_META_KEY);
        meta.remove(PINNED_BUDGET_APPROVAL_ID_META_KEY);
        return Ok((
            MemoryRecallMode::Hidden,
            MemoryConfidence::NeedsReview,
            true,
            meta,
        ));
    }

    if ctx.is_member {
        return Err(BridgeError::Forbidden);
    }

    clear_staging_meta(&mut meta);
    Ok((
        MemoryRecallMode::Pinned,
        ctx.default_confidence,
        false,
        meta,
    ))
}

/// Evaluates the project's pinned memory budget before a direct `Pinned` write.
///
/// Returns `Ok(Some(check))` when saving/promoting the candidate would exceed `budget_chars`.
/// When `demoted_ids` are superseded in the same write, checks whether demoting them frees enough
/// room; if the candidate still overflows (and will therefore be staged as `Hidden` without
/// demoting anything), returns the live check against all currently active pinned memories.
pub(super) async fn check_pinned_budget_for_write(
    state: &McpState,
    project_slug: &str,
    candidate_id: Option<&str>,
    candidate_title: &str,
    candidate_body: &str,
    demoted_ids: &[String],
    budget_chars: usize,
) -> BridgeResult<Option<PinnedBudgetCheck>> {
    let filter = MemoryFilter {
        project_slug: Some(project_slug.to_string()),
        recall: Some(MemoryRecallMode::Pinned),
        exclude_hidden: true,
        ..Default::default()
    };
    let mut existing = list_effective_or_store(state, project_slug, &filter).await?;
    existing.retain(|m| m.project_slug == project_slug);

    if !demoted_ids.is_empty() {
        let demoted_set: BTreeSet<&str> = demoted_ids.iter().map(String::as_str).collect();
        let after_demote: Vec<ProjectMemory> = existing
            .iter()
            .filter(|m| !demoted_set.contains(m.id.as_str()))
            .cloned()
            .collect();
        let check_after_demote = evaluate_pinned_budget(
            &after_demote,
            candidate_id,
            candidate_title,
            candidate_body,
            budget_chars,
        );
        if !check_after_demote.exceeds_budget {
            return Ok(None);
        }
    }

    let check = evaluate_pinned_budget(
        &existing,
        candidate_id,
        candidate_title,
        candidate_body,
        budget_chars,
    );
    Ok(check.exceeds_budget.then_some(check))
}

/// Ensures a single deduplicated pending `memory_pinned_budget` Decision Card exists for `saved`
/// and persists `meta.pinned_budget_approval_id` on the staged memory record.
pub(super) async fn ensure_pinned_budget_decision_card(
    state: &McpState,
    project_slug: &str,
    requester_id: &str,
    saved: ProjectMemory,
    check: &PinnedBudgetCheck,
) -> BridgeResult<(ProjectMemory, String)> {
    let target = build_pinned_budget_decision_target(project_slug, &saved.id);
    let pending = state
        .store
        .list_approvals_with_kind(
            ApprovalFilter {
                project_slug: Some(project_slug.to_string()),
                state: Some(ApprovalState::Pending),
                limit: Some(200),
                ..Default::default()
            },
            Some(ApprovalKind::Decision),
        )
        .await?;

    let approval_id = if let Some(existing) = pending.into_iter().find(|apr| {
        apr.project_slug.eq_ignore_ascii_case(project_slug)
            && apr.state == ApprovalState::Pending
            && apr.action_kind == PINNED_BUDGET_DECISION_ACTION_KIND
            && apr.target == target
    }) {
        existing.id
    } else {
        let req = build_pinned_budget_decision_request(project_slug, requester_id, &saved, check);
        state.store.create_approval(req).await?.id
    };

    let already_linked = saved
        .meta
        .get(PINNED_BUDGET_APPROVAL_ID_META_KEY)
        .and_then(Value::as_str)
        == Some(approval_id.as_str())
        && saved
            .meta
            .get(PINNED_BUDGET_BLOCKED_META_KEY)
            .and_then(Value::as_bool)
            == Some(true)
        && saved
            .meta
            .get(REQUESTED_RECALL_META_KEY)
            .and_then(Value::as_str)
            == Some("pinned");

    let final_memory = if already_linked {
        saved
    } else {
        let mut next_meta = saved.meta.clone();
        mark_pinned_budget_staged_meta(&mut next_meta);
        next_meta.insert(
            PINNED_BUDGET_APPROVAL_ID_META_KEY.to_string(),
            Value::String(approval_id.clone()),
        );
        state
            .store
            .update_memory(
                &saved.id,
                UpdateProjectMemory {
                    meta: Some(next_meta),
                    ..Default::default()
                },
            )
            .await?
    };

    Ok((final_memory, approval_id))
}

/// Merges optional incoming scope vectors over an existing [`MemoryScope`], keeping the existing
/// list whenever the incoming list is empty.
pub(super) fn merge_memory_scope(
    existing: &MemoryScope,
    agents: Vec<String>,
    modes: Vec<bridge_core::SkillMode>,
) -> MemoryScope {
    MemoryScope {
        agents: if agents.is_empty() {
            existing.agents.clone()
        } else {
            agents
        },
        modes: if modes.is_empty() {
            existing.modes.clone()
        } else {
            modes
        },
    }
}

/// Ensures the deduplicated pinned-budget Decision Card exists, persists its ID on `saved`,
/// notifies mutation hooks, and builds the structured `staged_for_budget_decision` response.
pub(super) async fn finalize_staged_budget_decision(
    state: &McpState,
    project_slug: &str,
    requester_id: &str,
    saved: ProjectMemory,
    check: &PinnedBudgetCheck,
    merged_into: Option<&str>,
) -> BridgeResult<Value> {
    let (staged_mem, approval_id) =
        ensure_pinned_budget_decision_card(state, project_slug, requester_id, saved, check).await?;
    notify_memory_mutations(state, project_slug, &staged_mem.id, &[]).await;
    Ok(staged_budget_decision_response(
        &staged_mem,
        &approval_id,
        check,
        merged_into,
    ))
}

/// Builds the structured MCP response returned when a direct `Pinned` write overflows the pinned
/// token budget and is staged with a Needs You Decision Card.
pub(super) fn staged_budget_decision_response(
    memory: &ProjectMemory,
    approval_id: &str,
    check: &PinnedBudgetCheck,
    merged_into: Option<&str>,
) -> Value {
    let mut payload = json!({
        "status": "staged_for_budget_decision",
        "memory": memory,
        "approval_id": approval_id,
        "budget": check,
        "note": PINNED_BUDGET_STAGED_NOTE,
    });
    if let Some(target_id) = merged_into
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert(
            "merged_into".to_string(),
            Value::String(target_id.to_string()),
        );
    }
    payload
}

pub(super) struct SupersedesCheck<'a> {
    pub project_slug: &'a str,
    pub links: &'a [MemoryLink],
    pub caller: &'a McpCaller,
    pub ctx: MemoryWriteContext,
    pub require_pin_approval: bool,
    pub source_id: Option<&'a str>,
}

/// Ensures any `Supersedes` links target only memories the caller is permitted to demote, and
/// returns the IDs of same-project active memories that will be demoted so hooks can be notified.
pub(super) async fn check_supersedes_links(
    state: &McpState,
    check: &SupersedesCheck<'_>,
) -> BridgeResult<Vec<String>> {
    let mut demoted_ids = BTreeSet::new();
    for link in check.links {
        if link.rel != MemoryLinkRel::Supersedes {
            continue;
        }
        let target_ref = link.target.trim();
        if target_ref.is_empty() {
            continue;
        }
        if let Some(mem) = find_hub_memory_in_project(state, check.project_slug, target_ref).await?
        {
            if check.source_id.is_some_and(|sid| mem.id == sid) {
                continue;
            }
            if mem.recall == MemoryRecallMode::Pinned
                && !can_modify_pinned(check.ctx, check.require_pin_approval)
            {
                return Err(BridgeError::Forbidden);
            }
            if check.ctx.is_member && !is_memory_author(&mem, check.caller) {
                return Err(BridgeError::Forbidden);
            }
            if !check.ctx.is_hub_admin && !mem.scope.matches(Some(&check.caller.agent_id), None) {
                return Err(BridgeError::Forbidden);
            }
            if mem.recall != MemoryRecallMode::Hidden {
                demoted_ids.insert(mem.id);
            }
        }
    }
    Ok(demoted_ids.into_iter().collect())
}

pub(super) async fn find_hub_memory_in_project(
    state: &McpState,
    project_slug: &str,
    id_or_slug: &str,
) -> BridgeResult<Option<ProjectMemory>> {
    let needle = id_or_slug.trim();
    if needle.is_empty() {
        return Ok(None);
    }
    if let Some(mem) = state.store.get_memory(needle).await?
        && mem.project_slug == project_slug
    {
        return Ok(Some(mem));
    }
    state.store.get_memory_by_slug(project_slug, needle).await
}

pub(super) async fn find_effective_memory_in_project(
    state: &McpState,
    project_slug: &str,
    id: Option<&str>,
    slug: Option<&str>,
) -> BridgeResult<Option<ProjectMemory>> {
    if let Some(mem_id) = id
        && let Some(mem) = state.store.get_memory(mem_id).await?
    {
        return Ok((mem.project_slug == project_slug).then_some(mem));
    }
    if let Some(mem_slug) = slug
        && let Some(mem) = state
            .store
            .get_memory_by_slug(project_slug, mem_slug)
            .await?
    {
        return Ok(Some(mem));
    }
    let filter = MemoryFilter {
        project_slug: Some(project_slug.to_string()),
        ..Default::default()
    };
    if let Some(effective) = state
        .hooks
        .list_effective_project_memories(project_slug, &filter)
        .await?
    {
        let found = effective.into_iter().find(|m| {
            m.project_slug == project_slug
                && (id.is_some_and(|needle| m.id == needle)
                    || slug.is_some_and(|needle| m.slug.eq_ignore_ascii_case(needle)))
        });
        return Ok(found);
    }
    Ok(None)
}

pub(super) async fn list_effective_or_store(
    state: &McpState,
    project_slug: &str,
    filter: &MemoryFilter,
) -> BridgeResult<Vec<ProjectMemory>> {
    if let Some(memories) = state
        .hooks
        .list_effective_project_memories(project_slug, filter)
        .await?
    {
        return Ok(memories);
    }
    state.store.list_memories(filter.clone()).await
}

pub(super) async fn resolve_auto_unique_slug(
    state: &McpState,
    project_slug: &str,
    base_slug: &str,
) -> BridgeResult<String> {
    if state
        .store
        .get_memory_by_slug(project_slug, base_slug)
        .await?
        .is_none()
    {
        return Ok(base_slug.to_string());
    }
    for n in 2..=1000u32 {
        let suffix = format!("-{n}");
        let max_prefix = MAX_MEMORY_SLUG_CHARS.saturating_sub(suffix.len());
        let prefix = base_slug
            .get(..base_slug.len().min(max_prefix))
            .unwrap_or(base_slug)
            .trim_end_matches('-');
        let candidate = if prefix.is_empty() {
            format!("memory{suffix}")
        } else {
            format!("{prefix}{suffix}")
        };
        if state
            .store
            .get_memory_by_slug(project_slug, &candidate)
            .await?
            .is_none()
        {
            return Ok(candidate);
        }
    }
    Ok(base_slug.to_string())
}

pub(super) async fn handle_repo_memory_override(
    state: &McpState,
    caller: &McpCaller,
    ctx: MemoryWriteContext,
    project_slug: &str,
    mem: &ProjectMemory,
    recall_mode: Option<MemoryRecallMode>,
    priority: Option<u8>,
) -> BridgeResult<Value> {
    if !ctx.is_hub_admin {
        return Err(BridgeError::Forbidden);
    }
    if let Some(p) = priority
        && p > MAX_MEMORY_PRIORITY
    {
        return Err(BridgeError::InvalidInput(format!(
            "memory priority must be between 0 and {MAX_MEMORY_PRIORITY}"
        )));
    }
    let repo_path = mem
        .repo_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            BridgeError::InvalidInput("repository memory is missing repo_path".to_string())
        })?;

    let was_active_pinned =
        mem.recall == MemoryRecallMode::Pinned && mem.confidence != MemoryConfidence::NeedsReview;
    if recall_mode == Some(MemoryRecallMode::Pinned) && !was_active_pinned {
        let settings = state.store.get_memory_settings(project_slug).await?;
        if let Some(check) = check_pinned_budget_for_write(
            state,
            project_slug,
            Some(&mem.id),
            &mem.title,
            &mem.body,
            &[],
            settings.pinned_char_budget,
        )
        .await?
        {
            return Err(BridgeError::Conflict(format!(
                "pinning repository memory '{}' would exceed the pinned memory budget (~{} / {} tokens); demote or compact existing pinned memories first",
                mem.slug, check.projected_tokens, check.budget_tokens
            )));
        }
    }

    let ov = state
        .store
        .upsert_repo_memory_override(UpsertRepoMemoryOverride {
            project_slug: project_slug.to_string(),
            repo_path: repo_path.to_string(),
            recall_mode,
            priority,
            updated_by: caller.agent_id.clone(),
        })
        .await?;
    state
        .hooks
        .on_memory_mutated(project_slug, &mem.id, false)
        .await;
    Ok(json!({
        "status": "repo_override_updated",
        "memory_id": mem.id,
        "override": ov,
    }))
}

fn lexical_tokens(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .map(str::to_ascii_lowercase)
        .filter(|tok| tok.chars().count() >= 2 && !LEXICAL_STOPWORDS.contains(&tok.as_str()))
        .collect()
}

fn token_jaccard(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count();
    let union = a.union(b).count();
    if union == 0 {
        return 0.0;
    }
    let inter_f = f64::from(u32::try_from(inter).unwrap_or(u32::MAX));
    let union_f = f64::from(u32::try_from(union).unwrap_or(u32::MAX));
    inter_f / union_f
}

pub(super) async fn find_similar_memories(
    state: &McpState,
    project_slug: &str,
    slug: &str,
    title: &str,
    body: &str,
    concepts: &[String],
    exclude_id: Option<&str>,
) -> BridgeResult<Vec<MemoryRecallHit>> {
    if let Some(mut hits) = state
        .hooks
        .find_similar_project_memories(project_slug, title, body, concepts, exclude_id)
        .await?
    {
        hits.retain(|hit| {
            hit.memory.project_slug == project_slug
                && hit.memory.recall != MemoryRecallMode::Hidden
                && exclude_id.is_none_or(|ex| hit.memory.id != ex)
        });
        hits.truncate(MAX_SIMILAR_RESULTS);
        return Ok(hits);
    }

    let query_text = format!("{title} {body} {}", concepts.join(" "));
    let active_modes = [
        MemoryRecallMode::Pinned,
        MemoryRecallMode::Ambient,
        MemoryRecallMode::Indexed,
    ];
    let fts_hits = state
        .store
        .search_memories_fts(project_slug, &query_text, &active_modes, None, None, 12)
        .await?;

    let mut candidates: BTreeMap<String, (ProjectMemory, Option<f64>)> = BTreeMap::new();
    for (mem, bm25) in fts_hits {
        if mem.project_slug == project_slug
            && mem.recall != MemoryRecallMode::Hidden
            && exclude_id.is_none_or(|ex| mem.id != ex)
        {
            candidates.insert(mem.id.clone(), (mem, Some(bm25)));
        }
    }
    if let Some(same_slug) = state.store.get_memory_by_slug(project_slug, slug).await?
        && same_slug.recall != MemoryRecallMode::Hidden
        && exclude_id.is_none_or(|ex| same_slug.id != ex)
    {
        candidates
            .entry(same_slug.id.clone())
            .or_insert((same_slug, None));
    }

    Ok(rank_lexical_similar(slug, title, &query_text, candidates))
}

fn rank_lexical_similar(
    slug: &str,
    title: &str,
    query_text: &str,
    candidates: BTreeMap<String, (ProjectMemory, Option<f64>)>,
) -> Vec<MemoryRecallHit> {
    let query_title_tokens = lexical_tokens(title);
    let query_all_tokens = lexical_tokens(query_text);

    let mut similar: Vec<MemoryRecallHit> = Vec::new();
    for (_, (mem, bm25)) in candidates {
        let same_slug = mem.slug.eq_ignore_ascii_case(slug);
        let cand_title_tokens = lexical_tokens(&mem.title);
        let cand_all_text = format!("{} {} {}", mem.title, mem.body, mem.concepts.join(" "));
        let cand_all_tokens = lexical_tokens(&cand_all_text);

        let title_sim = token_jaccard(&query_title_tokens, &cand_title_tokens);
        let full_sim = token_jaccard(&query_all_tokens, &cand_all_tokens);
        let combined = (0.45 * title_sim + 0.55 * full_sim).max(title_sim * 0.9);
        let score = if same_slug { 1.0 } else { combined };

        if same_slug || title_sim >= 0.60 || full_sim >= 0.50 || combined >= 0.52 {
            let reason = if same_slug {
                "exact slug match".to_string()
            } else {
                format!("lexical similarity {score:.2}")
            };
            similar.push(MemoryRecallHit {
                memory: mem,
                score,
                vector_score: None,
                lexical_score: bm25,
                trigger_boost: 0.0,
                reason,
            });
        }
    }

    similar.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(Ordering::Equal)
            .then_with(|| a.memory.id.cmp(&b.memory.id))
    });
    similar.truncate(MAX_SIMILAR_RESULTS);
    similar
}

pub(super) fn union_strings(existing: &[String], extra: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for item in existing.iter().chain(extra.iter()) {
        let clean = item.trim();
        if clean.is_empty() {
            continue;
        }
        if seen.insert(clean.to_ascii_lowercase()) {
            out.push(clean.to_string());
        }
    }
    out
}

pub(super) fn union_links(existing: &[MemoryLink], extra: &[MemoryLink]) -> Vec<MemoryLink> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for link in existing.iter().chain(extra.iter()) {
        let target = link.target.trim();
        if target.is_empty() {
            continue;
        }
        if seen.insert((link.rel, target.to_ascii_lowercase())) {
            out.push(MemoryLink {
                rel: link.rel,
                target: target.to_string(),
            });
        }
    }
    out
}

pub(super) fn ensure_supersedes_link(links: &mut Vec<MemoryLink>, target_id: &str) {
    let already = links.iter().any(|l| {
        l.rel == MemoryLinkRel::Supersedes && l.target.trim().eq_ignore_ascii_case(target_id)
    });
    if !already {
        links.push(MemoryLink {
            rel: MemoryLinkRel::Supersedes,
            target: target_id.to_string(),
        });
    }
}

pub(super) fn memory_matches_facets(
    mem: &ProjectMemory,
    concepts: &[String],
    kinds: &[String],
) -> bool {
    let concept_ok = concepts.is_empty()
        || concepts
            .iter()
            .any(|want| mem.concepts.iter().any(|c| c.eq_ignore_ascii_case(want)));
    let kind_ok = kinds.is_empty() || kinds.iter().any(|want| mem.kind.eq_ignore_ascii_case(want));
    concept_ok && kind_ok
}

pub(super) async fn notify_memory_mutations(
    state: &McpState,
    project_slug: &str,
    primary_id: &str,
    demoted_ids: &[String],
) {
    state
        .hooks
        .on_memory_mutated(project_slug, primary_id, false)
        .await;
    for demoted in demoted_ids {
        state
            .hooks
            .on_memory_mutated(project_slug, demoted, false)
            .await;
    }
}
