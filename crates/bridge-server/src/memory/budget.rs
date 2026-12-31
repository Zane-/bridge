//! Strict ~10K-token pinned memory budget enforcement, Needs You decision card deduplication,
//! automatic decision reconciliation, and direct admin overflow resolution.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::str::FromStr;

use bridge_core::{
    AgentRole, ApprovalFilter, ApprovalKind, ApprovalRequest, ApprovalState, BridgeError,
    BridgeResult, MemoryConfidence, MemoryFilter, MemoryRecallMode, MemorySource, MessageSource,
    PINNED_BUDGET_DECISION_ACTION_KIND, PINNED_BUDGET_OPT_COMPACT, PINNED_BUDGET_OPT_DISCARD,
    PINNED_BUDGET_OPT_EVICT, PINNED_BUDGET_OPT_KEEP_AMBIENT, PinnedBudgetCheck, PostMessage,
    ProjectMemory, ProjectMemorySettings, SYSTEM_AUTHOR_ID, UpdateProjectMemory,
    build_pinned_budget_decision_request, build_pinned_budget_decision_target,
    estimate_memory_pinned_chars, estimate_tokens, evaluate_pinned_budget,
    parse_pinned_budget_decision_target,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::warn;

use crate::state::AppState;

/// Metadata key recording the originally requested recall tier while staged in `NeedsReview`.
pub const REQUESTED_RECALL_META_KEY: &str = "requested_recall_mode";
/// Metadata key flagging a memory staged because pinning would exceed the project pinned budget.
pub const PINNED_BUDGET_BLOCKED_META_KEY: &str = "pinned_budget_blocked";
/// Metadata key storing the deduplicated pending `memory_pinned_budget` decision card ID.
pub const PINNED_BUDGET_APPROVAL_ID_META_KEY: &str = "pinned_budget_approval_id";
/// Metadata key marking a memory created by [`crate::context::AutoCaptureHook`].
pub const AUTO_CAPTURED_META_KEY: &str = "auto_captured";

const DECISION_CHANNEL: &str = "general";
const REPO_ID_PREFIX: &str = "repo:";
const MAX_PENDING_APPROVAL_SCAN: usize = 200;

/// Supported resolution actions for a pinned memory budget overflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PinnedBudgetAction {
    /// Demote selected (or lowest-priority recommended) pinned memories to `Ambient` and pin the candidate.
    Evict,
    /// Post a compaction brief on `#general` and keep the candidate safely staged until room is freed.
    Compact,
    /// Promote the staged candidate directly to `Ambient` + `Confirmed`.
    KeepAmbient,
    /// Permanently delete the staged candidate.
    Discard,
}

impl PinnedBudgetAction {
    /// Canonical `snake_case` action identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Evict => "evict",
            Self::Compact => "compact",
            Self::KeepAmbient => "keep_ambient",
            Self::Discard => "discard",
        }
    }

    /// Parses a Needs You Decision Card option label into a [`PinnedBudgetAction`].
    #[must_use]
    pub fn from_decision_label(raw: &str) -> Option<Self> {
        let clean = raw.trim();
        if clean.is_empty() {
            return None;
        }
        let lower = clean.to_ascii_lowercase();
        let evict_lower = PINNED_BUDGET_OPT_EVICT.to_ascii_lowercase();
        let compact_lower = PINNED_BUDGET_OPT_COMPACT.to_ascii_lowercase();
        let keep_lower = PINNED_BUDGET_OPT_KEEP_AMBIENT.to_ascii_lowercase();
        let discard_lower = PINNED_BUDGET_OPT_DISCARD.to_ascii_lowercase();

        if lower == evict_lower
            || lower.starts_with(&evict_lower)
            || lower == "evict"
            || lower.starts_with("evict ")
        {
            Some(Self::Evict)
        } else if lower == compact_lower
            || lower.starts_with(&compact_lower)
            || lower == "compact"
            || lower.starts_with("compact ")
        {
            Some(Self::Compact)
        } else if lower == keep_lower
            || lower.starts_with(&keep_lower)
            || lower == "keep_ambient"
            || lower == "keep-ambient"
            || lower.starts_with("keep as ambient")
            || lower.starts_with("keep ambient")
        {
            Some(Self::KeepAmbient)
        } else if lower == discard_lower
            || lower.starts_with(&discard_lower)
            || lower == "discard"
            || lower.starts_with("discard ")
        {
            Some(Self::Discard)
        } else {
            None
        }
    }
}

impl FromStr for PinnedBudgetAction {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "evict" => Ok(Self::Evict),
            "compact" => Ok(Self::Compact),
            "keep_ambient" | "keep-ambient" => Ok(Self::KeepAmbient),
            "discard" => Ok(Self::Discard),
            other => Err(BridgeError::InvalidInput(format!(
                "invalid pinned budget resolution action '{other}' (expected evict, compact, keep_ambient, or discard)"
            ))),
        }
    }
}

/// Structured `409 Conflict` body returned when pinning a memory overflows the project's pinned
/// token budget and stages the memory with a Needs You Decision Card.
#[derive(Debug, Clone, Serialize)]
pub struct StagedBudgetDecision {
    /// Machine-readable status tag (`"staged_for_budget_decision"`).
    pub status: &'static str,
    /// Staged memory record (`recall = hidden`, `confidence = needs_review`).
    pub memory: ProjectMemory,
    /// Deduplicated pending `memory_pinned_budget` Decision Card ID.
    pub approval_id: String,
    /// Detailed token/character budget evaluation and greedy eviction recommendation.
    pub budget: PinnedBudgetCheck,
    /// Projected pinned token usage (convenience mirror for UI clients).
    pub pinned_token_count: usize,
    /// Configured pinned token budget (convenience mirror for UI clients).
    pub pinned_token_budget: usize,
    /// Human-readable summary message.
    pub message: String,
}

impl StagedBudgetDecision {
    /// Serializes this staged budget decision payload into a JSON [`Value`].
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!(self)
    }
}

/// Result of checking a memory against a project's pinned token budget.
#[derive(Debug, Clone)]
pub enum PinnedBudgetOutcome {
    /// Candidate fits within the project's pinned budget and may be pinned directly.
    Fits(PinnedBudgetCheck),
    /// Candidate exceeded the pinned budget and was staged with a Needs You Decision Card.
    Staged(Box<StagedBudgetDecision>),
}

/// Response returned by `POST /api/projects/{slug}/memories/pinned-budget/resolve`.
#[derive(Debug, Clone, Serialize)]
pub struct ResolvePinnedBudgetResponse {
    /// Action executed (`"evict"`, `"compact"`, `"keep_ambient"`, or `"discard"`).
    pub action: String,
    /// Updated memory (`None` when `action == "discard"`).
    pub memory: Option<ProjectMemory>,
    /// Memory IDs demoted to `Ambient` during an `"evict"` resolution.
    pub evicted_ids: Vec<String>,
    /// Concise human-readable resolution summary.
    pub note: String,
}

/// Removes pinned-staging metadata keys after a memory is approved, kept ambient, or re-classified.
pub fn clear_pinned_staging_meta(meta: &mut BTreeMap<String, Value>) {
    meta.remove(REQUESTED_RECALL_META_KEY);
    meta.remove(PINNED_BUDGET_BLOCKED_META_KEY);
    meta.remove(PINNED_BUDGET_APPROVAL_ID_META_KEY);
}

/// Marks `meta` as staged due to a pinned memory budget overflow.
pub fn mark_pinned_budget_staged_meta(meta: &mut BTreeMap<String, Value>) {
    meta.insert(
        REQUESTED_RECALL_META_KEY.to_string(),
        Value::String("pinned".to_string()),
    );
    meta.insert(
        PINNED_BUDGET_BLOCKED_META_KEY.to_string(),
        Value::Bool(true),
    );
}

/// Evaluates whether pinning `(title, body)` for optional `candidate_id` fits within
/// `project_slug`'s configured pinned character/token budget across all effective memories
/// (Hub SQLite + trusted `.bridge/memory/`).
///
/// # Errors
/// Returns storage or validation errors from loading project settings or effective memories.
pub async fn evaluate_project_pinned_budget(
    state: &AppState,
    project_slug: &str,
    candidate_id: Option<&str>,
    title: &str,
    body: &str,
) -> BridgeResult<(ProjectMemorySettings, PinnedBudgetCheck)> {
    let clean_slug = project_slug.trim().to_ascii_lowercase();
    let settings = state.store.get_memory_settings(&clean_slug).await?;
    let effective = state
        .memory_engine
        .load_effective_memories(&clean_slug, &MemoryFilter::default(), false)
        .await?;
    let check = evaluate_pinned_budget(
        &effective.memories,
        candidate_id,
        title,
        body,
        settings.pinned_char_budget,
    );
    Ok((settings, check))
}

async fn find_pending_pinned_budget_approval(
    state: &AppState,
    project_slug: &str,
    memory_id: &str,
    hint_approval_id: Option<&str>,
) -> BridgeResult<Option<ApprovalRequest>> {
    let clean_slug = project_slug.trim().to_ascii_lowercase();
    let target = build_pinned_budget_decision_target(&clean_slug, memory_id);

    if let Some(hint_id) = hint_approval_id.map(str::trim).filter(|s| !s.is_empty())
        && let Some(card) = state.store.get_approval(hint_id).await?
        && card.state == ApprovalState::Pending
        && card.project_slug.eq_ignore_ascii_case(&clean_slug)
        && card.action_kind == PINNED_BUDGET_DECISION_ACTION_KIND
        && card.target.eq_ignore_ascii_case(&target)
    {
        return Ok(Some(card));
    }

    let pending = state
        .store
        .list_approvals_with_kind(
            ApprovalFilter {
                project_slug: Some(clean_slug),
                channel: None,
                state: Some(ApprovalState::Pending),
                limit: Some(MAX_PENDING_APPROVAL_SCAN),
            },
            Some(ApprovalKind::Decision),
        )
        .await?;
    Ok(pending.into_iter().find(|card| {
        card.action_kind == PINNED_BUDGET_DECISION_ACTION_KIND
            && card.target.eq_ignore_ascii_case(&target)
    }))
}

async fn ensure_pinned_budget_approval(
    state: &AppState,
    project_slug: &str,
    requester_id: &str,
    staged: &ProjectMemory,
    check: &PinnedBudgetCheck,
) -> BridgeResult<ApprovalRequest> {
    let hint_id = staged
        .meta
        .get(PINNED_BUDGET_APPROVAL_ID_META_KEY)
        .and_then(Value::as_str);
    if let Some(existing) =
        find_pending_pinned_budget_approval(state, project_slug, &staged.id, hint_id).await?
    {
        return Ok(existing);
    }
    let req = build_pinned_budget_decision_request(project_slug, requester_id, staged, check);
    state.store.create_approval(req).await
}

/// Ensures `staged` has a deduplicated pending `memory_pinned_budget` Decision Card, persists
/// `recall = Hidden`, `confidence = NeedsReview`, `meta.requested_recall_mode = "pinned"`,
/// `meta.pinned_budget_blocked = true`, and `meta.pinned_budget_approval_id = approval.id`,
/// notifies `MemoryEngine`, and returns the structured `409 Conflict` decision payload.
///
/// # Errors
/// Returns storage errors if creating the approval card or updating the staged memory fails.
pub async fn stage_memory_for_budget_decision(
    state: &AppState,
    project_slug: &str,
    requester_id: &str,
    staged: ProjectMemory,
    check: PinnedBudgetCheck,
) -> BridgeResult<StagedBudgetDecision> {
    let clean_slug = project_slug.trim().to_ascii_lowercase();
    let approval =
        ensure_pinned_budget_approval(state, &clean_slug, requester_id, &staged, &check).await?;

    let mut next_meta = staged.meta.clone();
    mark_pinned_budget_staged_meta(&mut next_meta);
    next_meta.insert(
        PINNED_BUDGET_APPROVAL_ID_META_KEY.to_string(),
        Value::String(approval.id.clone()),
    );

    let needs_update = staged.recall != MemoryRecallMode::Hidden
        || staged.confidence != MemoryConfidence::NeedsReview
        || staged.meta != next_meta;

    let final_memory = if needs_update {
        state
            .store
            .update_memory(
                &staged.id,
                UpdateProjectMemory {
                    recall: Some(MemoryRecallMode::Hidden),
                    confidence: Some(MemoryConfidence::NeedsReview),
                    meta: Some(next_meta),
                    ..UpdateProjectMemory::default()
                },
            )
            .await?
    } else {
        staged
    };

    state
        .memory_engine
        .on_memory_mutated(&clean_slug, &final_memory.id, false)
        .await;

    let message = format!(
        "Pinned memory budget exceeded (~{} / {} tokens); staged for review with a Needs You decision card.",
        check.projected_tokens, check.budget_tokens
    );

    Ok(StagedBudgetDecision {
        status: "staged_for_budget_decision",
        memory: final_memory,
        approval_id: approval.id,
        pinned_token_count: check.projected_tokens,
        pinned_token_budget: check.budget_tokens,
        budget: check,
        message,
    })
}

/// Evaluates an existing candidate memory against `project_slug`'s pinned token budget and either
/// permits pinning (`PinnedBudgetOutcome::Fits`) or stages the memory with a deduplicated Needs
/// You Decision Card (`PinnedBudgetOutcome::Staged`).
///
/// # Errors
/// Returns storage errors from evaluating budget, creating an approval card, or updating memory.
pub async fn enforce_pinned_budget_or_stage(
    state: &AppState,
    project_slug: &str,
    requester_id: &str,
    candidate: &ProjectMemory,
) -> BridgeResult<PinnedBudgetOutcome> {
    let (_, check) = evaluate_project_pinned_budget(
        state,
        project_slug,
        Some(&candidate.id),
        &candidate.title,
        &candidate.body,
    )
    .await?;
    if !check.exceeds_budget {
        return Ok(PinnedBudgetOutcome::Fits(check));
    }
    let staged = stage_memory_for_budget_decision(
        state,
        project_slug,
        requester_id,
        candidate.clone(),
        check,
    )
    .await?;
    Ok(PinnedBudgetOutcome::Staged(Box::new(staged)))
}

/// Best-effort auto-cancellation of any pending `memory_pinned_budget` Decision Cards targeting
/// `(project_slug, memory_id)` once the overflow is resolved out-of-band.
pub async fn auto_cancel_pinned_budget_approvals(
    state: &AppState,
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
                project_slug: Some(clean_slug.clone()),
                channel: None,
                state: Some(ApprovalState::Pending),
                limit: Some(MAX_PENDING_APPROVAL_SCAN),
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
        if let Err(err) = state.store.auto_cancel_approval(&card_id, note).await {
            warn!(
                project = %clean_slug,
                approval_id = %card_id,
                memory_id = %memory_id,
                error = %err,
                "failed to auto-cancel resolved pinned budget approval card"
            );
        }
    }
}

fn is_repo_memory(memory: &ProjectMemory) -> bool {
    memory.source == MemorySource::Repo || memory.id.starts_with(REPO_ID_PREFIX)
}

fn is_staged_for_pinned_budget(candidate: &ProjectMemory) -> bool {
    candidate.confidence == MemoryConfidence::NeedsReview
        && candidate.meta.get(PINNED_BUDGET_BLOCKED_META_KEY) == Some(&Value::Bool(true))
}

async fn validate_eviction_targets(
    state: &AppState,
    clean_slug: &str,
    candidate_id: &str,
    raw_ids: &[String],
    check: &PinnedBudgetCheck,
) -> BridgeResult<Vec<String>> {
    let mut seen = BTreeSet::new();
    let mut validated_ids = Vec::new();
    let mut freed_chars = 0_usize;

    for raw in raw_ids {
        let id = raw.trim();
        if id.is_empty() {
            return Err(BridgeError::InvalidInput(
                "evict_memory_ids must not contain empty IDs".to_string(),
            ));
        }
        if id == candidate_id {
            return Err(BridgeError::InvalidInput(
                "cannot evict the staged candidate memory itself".to_string(),
            ));
        }
        if id.starts_with(REPO_ID_PREFIX) {
            return Err(BridgeError::InvalidInput(format!(
                "repository-managed memory '{id}' cannot be evicted"
            )));
        }
        if !seen.insert(id.to_string()) {
            continue;
        }
        let Some(mem) = state.store.get_memory(id).await? else {
            return Err(BridgeError::InvalidInput(format!(
                "eviction target memory '{id}' was not found"
            )));
        };
        if !mem.project_slug.eq_ignore_ascii_case(clean_slug) {
            return Err(BridgeError::InvalidInput(format!(
                "eviction target memory '{id}' does not belong to project '{clean_slug}'"
            )));
        }
        if is_repo_memory(&mem) {
            return Err(BridgeError::InvalidInput(format!(
                "repository-managed memory '{id}' cannot be evicted"
            )));
        }
        if mem.recall != MemoryRecallMode::Pinned || mem.confidence == MemoryConfidence::NeedsReview
        {
            return Err(BridgeError::InvalidInput(format!(
                "eviction target memory '{id}' is not an active pinned memory"
            )));
        }
        freed_chars =
            freed_chars.saturating_add(estimate_memory_pinned_chars(&mem.title, &mem.body));
        validated_ids.push(mem.id);
    }

    let remaining_chars = check.projected_chars.saturating_sub(freed_chars);
    if remaining_chars > check.budget_chars {
        return Err(BridgeError::InvalidInput(format!(
            "evicting the selected memories still exceeds the pinned budget (~{} / {} tokens)",
            estimate_tokens(remaining_chars),
            check.budget_tokens
        )));
    }

    Ok(validated_ids)
}

async fn post_system_general_message(
    state: &AppState,
    project_slug: &str,
    body: String,
) -> BridgeResult<()> {
    let _ = state
        .store
        .post_message(PostMessage {
            project_slug: project_slug.to_string(),
            channel: DECISION_CHANNEL.to_string(),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge".to_string()),
            author_role: Some(AgentRole::Admin),
            body,
            mentions: Vec::new(),
            source: MessageSource::System,
            external_ref: None,
        })
        .await?;
    Ok(())
}

async fn post_compaction_notice(
    state: &AppState,
    project_slug: &str,
    candidate: &ProjectMemory,
    check: &PinnedBudgetCheck,
) -> BridgeResult<()> {
    let mut body = String::new();
    let _ = writeln!(
        body,
        "**Pinned Memory Compaction Requested** (`{project_slug}`)\n"
    );
    let _ = writeln!(
        body,
        "- **Current pinned:** ~{} / {} tokens ({} / {} chars across {} memories)",
        check.current_tokens,
        check.budget_tokens,
        check.current_chars,
        check.budget_chars,
        check.existing_pinned.len(),
    );
    let _ = writeln!(
        body,
        "- **Staged candidate (kept safely staged):** `{}` — {} (+~{} tokens, projected ~{} / {} tokens)",
        candidate.slug,
        candidate.title,
        check.proposed_tokens,
        check.projected_tokens,
        check.budget_tokens,
    );
    if !check.existing_pinned.is_empty() {
        let _ = writeln!(body, "\n**Active pinned memories to condense:**");
        for entry in &check.existing_pinned {
            let repo_tag = if entry.is_repo { " [repo]" } else { "" };
            let _ = writeln!(
                body,
                "- `{}` — {} (priority {}, ~{} tokens){repo_tag}",
                entry.slug, entry.title, entry.priority, entry.estimated_tokens
            );
        }
    }
    let _ = write!(
        body,
        "\nCompact existing pinned memories under the ~{} token budget, then approve and pin `{}`.",
        check.budget_tokens, candidate.slug
    );
    post_system_general_message(state, project_slug, body).await
}

async fn promote_staged_memory(
    state: &AppState,
    clean_slug: &str,
    candidate: &ProjectMemory,
    target_recall: MemoryRecallMode,
) -> BridgeResult<ProjectMemory> {
    let mut clean_meta = candidate.meta.clone();
    clear_pinned_staging_meta(&mut clean_meta);
    let updated = state
        .store
        .update_memory(
            &candidate.id,
            UpdateProjectMemory {
                recall: Some(target_recall),
                confidence: Some(MemoryConfidence::Confirmed),
                meta: Some(clean_meta),
                ..UpdateProjectMemory::default()
            },
        )
        .await?;
    state
        .memory_engine
        .on_memory_mutated(clean_slug, &updated.id, false)
        .await;
    Ok(updated)
}

/// Executes a pinned memory budget resolution (`evict`, `compact`, `keep_ambient`, or `discard`)
/// for a staged Hub memory inside `project_slug`.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] on invalid IDs, cross-project/repo/non-pinned eviction
/// targets, or evictions that do not free enough budget; [`BridgeError::NotFound`] if the target
/// memory does not exist in `project_slug`; or storage errors.
pub async fn resolve_pinned_budget_overflow(
    state: &AppState,
    project_slug: &str,
    memory_id: &str,
    action: PinnedBudgetAction,
    evict_memory_ids: &[String],
    cancel_pending_approvals: bool,
) -> BridgeResult<ResolvePinnedBudgetResponse> {
    let clean_slug = project_slug.trim().to_ascii_lowercase();
    let clean_id = memory_id.trim();
    if clean_slug.is_empty() {
        return Err(BridgeError::InvalidInput(
            "project_slug must not be empty".to_string(),
        ));
    }
    if clean_id.is_empty() {
        return Err(BridgeError::InvalidInput(
            "memory_id must not be empty".to_string(),
        ));
    }
    if clean_id.starts_with(REPO_ID_PREFIX) {
        return Err(BridgeError::InvalidInput(
            "repository-managed memories cannot be resolved via pinned-budget staging".to_string(),
        ));
    }

    let Some(candidate) = state.store.get_memory(clean_id).await? else {
        return Err(BridgeError::NotFound(format!(
            "project memory '{clean_id}'"
        )));
    };
    if !candidate.project_slug.eq_ignore_ascii_case(&clean_slug) {
        return Err(BridgeError::NotFound(format!(
            "project memory '{clean_id}' in project '{clean_slug}'"
        )));
    }
    if !is_staged_for_pinned_budget(&candidate) {
        return Err(BridgeError::Conflict(
            "memory is no longer staged for pinned budget resolution".to_string(),
        ));
    }

    let candidate_id = candidate.id.clone();
    let hint_approval_id = candidate
        .meta
        .get(PINNED_BUDGET_APPROVAL_ID_META_KEY)
        .and_then(Value::as_str)
        .map(ToString::to_string);

    let response = match action {
        PinnedBudgetAction::Evict => {
            resolve_evict_action(state, &clean_slug, &candidate, evict_memory_ids).await?
        }
        PinnedBudgetAction::Compact => {
            resolve_compact_action(state, &clean_slug, candidate).await?
        }
        PinnedBudgetAction::KeepAmbient => {
            let updated =
                promote_staged_memory(state, &clean_slug, &candidate, MemoryRecallMode::Ambient)
                    .await?;
            let note = format!("Kept '{}' as an Ambient memory (Confirmed).", updated.slug);
            ResolvePinnedBudgetResponse {
                action: PinnedBudgetAction::KeepAmbient.as_str().to_string(),
                memory: Some(updated),
                evicted_ids: Vec::new(),
                note,
            }
        }
        PinnedBudgetAction::Discard => {
            let slug = candidate.slug.clone();
            let _ = state.store.delete_memory(&candidate.id).await?;
            state
                .memory_engine
                .on_memory_mutated(&clean_slug, &candidate.id, true)
                .await;
            ResolvePinnedBudgetResponse {
                action: PinnedBudgetAction::Discard.as_str().to_string(),
                memory: None,
                evicted_ids: Vec::new(),
                note: format!("Discarded staged pinned memory proposal '{slug}'."),
            }
        }
    };

    if cancel_pending_approvals {
        let cancel_note = format!("Resolved via pinned-budget/resolve ({})", action.as_str());
        auto_cancel_pinned_budget_approvals(
            state,
            &clean_slug,
            &candidate_id,
            hint_approval_id.as_deref(),
            &cancel_note,
        )
        .await;
    }

    Ok(response)
}

async fn resolve_evict_action(
    state: &AppState,
    clean_slug: &str,
    candidate: &ProjectMemory,
    evict_memory_ids: &[String],
) -> BridgeResult<ResolvePinnedBudgetResponse> {
    let (_, check) = evaluate_project_pinned_budget(
        state,
        clean_slug,
        Some(&candidate.id),
        &candidate.title,
        &candidate.body,
    )
    .await?;

    let ids_to_evict = if !evict_memory_ids.is_empty() {
        validate_eviction_targets(state, clean_slug, &candidate.id, evict_memory_ids, &check)
            .await?
    } else if check.exceeds_budget {
        if check.recommended_eviction_ids.is_empty() {
            return Err(BridgeError::InvalidInput(format!(
                "cannot automatically evict enough non-repo pinned memories to fit '{}' within the ~{} token budget",
                candidate.slug, check.budget_tokens
            )));
        }
        validate_eviction_targets(
            state,
            clean_slug,
            &candidate.id,
            &check.recommended_eviction_ids,
            &check,
        )
        .await?
    } else {
        Vec::new()
    };

    for evict_id in &ids_to_evict {
        let _ = state
            .store
            .update_memory(
                evict_id,
                UpdateProjectMemory {
                    recall: Some(MemoryRecallMode::Ambient),
                    ..UpdateProjectMemory::default()
                },
            )
            .await?;
        state
            .memory_engine
            .on_memory_mutated(clean_slug, evict_id, false)
            .await;
    }

    let promoted =
        promote_staged_memory(state, clean_slug, candidate, MemoryRecallMode::Pinned).await?;
    let note = if ids_to_evict.is_empty() {
        format!(
            "Pinned '{}' within budget (no evictions needed).",
            promoted.slug
        )
    } else {
        let noun = if ids_to_evict.len() == 1 {
            "memory"
        } else {
            "memories"
        };
        format!(
            "Demoted {} pinned {noun} to Ambient and pinned '{}'.",
            ids_to_evict.len(),
            promoted.slug
        )
    };

    Ok(ResolvePinnedBudgetResponse {
        action: PinnedBudgetAction::Evict.as_str().to_string(),
        memory: Some(promoted),
        evicted_ids: ids_to_evict,
        note,
    })
}

async fn resolve_compact_action(
    state: &AppState,
    clean_slug: &str,
    candidate: ProjectMemory,
) -> BridgeResult<ResolvePinnedBudgetResponse> {
    let (_, check) = evaluate_project_pinned_budget(
        state,
        clean_slug,
        Some(&candidate.id),
        &candidate.title,
        &candidate.body,
    )
    .await?;
    post_compaction_notice(state, clean_slug, &candidate, &check).await?;
    let note = format!(
        "Posted compaction notice to #{DECISION_CHANNEL}; '{}' remains safely staged until pinned memories fit under ~{} tokens.",
        candidate.slug, check.budget_tokens
    );
    Ok(ResolvePinnedBudgetResponse {
        action: PinnedBudgetAction::Compact.as_str().to_string(),
        memory: Some(candidate),
        evicted_ids: Vec::new(),
        note,
    })
}

fn matches_active_staged_approval(
    candidate: &ProjectMemory,
    target_project: &str,
    approval_id: &str,
) -> bool {
    candidate.project_slug.eq_ignore_ascii_case(target_project)
        && is_staged_for_pinned_budget(candidate)
        && candidate
            .meta
            .get(PINNED_BUDGET_APPROVAL_ID_META_KEY)
            .and_then(Value::as_str)
            == Some(approval_id)
}

async fn load_reconcilable_staged_memory(
    state: &AppState,
    approval: &ApprovalRequest,
    target_project: &str,
    memory_id: &str,
) -> Option<ProjectMemory> {
    let Ok(Some(candidate)) = state.store.get_memory(memory_id).await else {
        return None;
    };
    if !candidate.project_slug.eq_ignore_ascii_case(target_project) {
        warn!(
            approval_id = %approval.id,
            target_project = %target_project,
            memory_project = %candidate.project_slug,
            memory_id = %memory_id,
            "ignoring memory_pinned_budget decision card with cross-project memory mismatch"
        );
        return None;
    }
    if !is_staged_for_pinned_budget(&candidate) {
        return None;
    }
    if candidate
        .meta
        .get(PINNED_BUDGET_APPROVAL_ID_META_KEY)
        .and_then(Value::as_str)
        != Some(approval.id.as_str())
    {
        warn!(
            approval_id = %approval.id,
            project = %target_project,
            memory_id = %memory_id,
            "ignoring stale or mismatched memory_pinned_budget decision card"
        );
        return None;
    }
    Some(candidate)
}

/// Automatically applies a decided `memory_pinned_budget` Needs You Decision Card.
///
/// Validates target format (`memory:<project_slug>:<memory_id>`), same-project isolation, active
/// staged state, and matching `meta.pinned_budget_approval_id`, executes the chosen option
/// (`Evict`, `Compact`, `Keep Ambient`, or `Discard`), and cleanly no-ops if the staged memory
/// was already resolved, deleted, or superseded by a different card.
pub async fn reconcile_pinned_budget_decision(state: &AppState, approval: &ApprovalRequest) {
    if approval.action_kind != PINNED_BUDGET_DECISION_ACTION_KIND
        || approval.state != ApprovalState::Decided
    {
        return;
    }

    let Some((target_project, memory_id)) = parse_pinned_budget_decision_target(&approval.target)
    else {
        warn!(
            approval_id = %approval.id,
            target = %approval.target,
            "ignoring memory_pinned_budget decision card with malformed target"
        );
        return;
    };

    if !target_project.eq_ignore_ascii_case(approval.project_slug.trim()) {
        warn!(
            approval_id = %approval.id,
            approval_project = %approval.project_slug,
            target_project = %target_project,
            "ignoring memory_pinned_budget decision card with cross-project target mismatch"
        );
        return;
    }

    let chosen_label = approval
        .selected_options
        .first()
        .map(String::as_str)
        .or(approval.decision.as_deref())
        .unwrap_or("");
    let Some(action) = PinnedBudgetAction::from_decision_label(chosen_label) else {
        warn!(
            approval_id = %approval.id,
            decision = %chosen_label,
            "ignoring memory_pinned_budget decision card with unrecognized option"
        );
        return;
    };

    if load_reconcilable_staged_memory(state, approval, target_project, memory_id)
        .await
        .is_none()
    {
        return;
    }

    if let Err(err) =
        resolve_pinned_budget_overflow(state, target_project, memory_id, action, &[], false).await
    {
        if matches!(err, BridgeError::Conflict(_) | BridgeError::NotFound(_)) {
            return;
        }
        warn!(
            approval_id = %approval.id,
            project = %target_project,
            memory_id = %memory_id,
            action = %action.as_str(),
            error = %err,
            "failed to apply memory_pinned_budget decision automatically"
        );
        if action == PinnedBudgetAction::Evict
            && let Ok(Some(current)) = state.store.get_memory(memory_id).await
            && matches_active_staged_approval(&current, target_project, &approval.id)
        {
            let _ = post_system_general_message(
                state,
                target_project,
                format!(
                    "Could not automatically evict enough pinned memories to pin `{}` ({err}). The memory remains staged for review.",
                    current.slug
                ),
            )
            .await;
        }
    }
}
