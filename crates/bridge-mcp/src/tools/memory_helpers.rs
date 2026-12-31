//! Governance, provenance, lookup, and duplicate-detection helpers for Project Memory MCP tools.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

use bridge_core::{
    AgentRole, BridgeError, BridgeResult, DispatchRunState, MAX_MEMORY_PRIORITY,
    MAX_MEMORY_SLUG_CHARS, MemberRole, MemoryConfidence, MemoryFilter, MemoryLink, MemoryLinkRel,
    MemoryRecallHit, MemoryRecallMode, MemorySource, MessageSource, Origin, PermissionProfile,
    ProjectMemory, SUBAGENT_CHANNEL_PREFIX, UpsertRepoMemoryOverride,
};
use serde_json::{Value, json};

use crate::state::{McpCaller, McpState};

pub(super) const MAX_SIMILAR_RESULTS: usize = 5;
pub(super) const REQUESTED_RECALL_META_KEY: &str = "requested_recall_mode";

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
        if ctx.is_human_admin_turn {
            meta.remove(REQUESTED_RECALL_META_KEY);
        }
        return Ok((requested, ctx.default_confidence, false, meta));
    }

    if ctx.is_human_admin_turn {
        meta.remove(REQUESTED_RECALL_META_KEY);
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

    Ok((
        MemoryRecallMode::Pinned,
        ctx.default_confidence,
        false,
        meta,
    ))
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
