//! Raises a deduplicated **Needs You** decision card when an active `auto_drive` milestone has no
//! remaining automated work in flight or ready, and only human-blocked checks remain.

use std::collections::{BTreeMap, BTreeSet};

use bridge_core::{
    AgentRole, ApprovalFilter, ApprovalKind, ApprovalOptionInput, ApprovalOptionSpec,
    ApprovalRequest, ApprovalState, BridgeResult, BridgeStore, CreateApproval, DispatchRunFilter,
    HandoutState, ItemFilter, ItemKind, ItemStatus, MILESTONE_HUMAN_CHECK_ACTION_KIND,
    MILESTONE_HUMAN_CHECK_PAUSE_OPTION, MILESTONE_HUMAN_CHECK_RESUME_OPTION, MessageSource,
    Milestone, MilestoneStatus, SYSTEM_AUTHOR_ID, WorkItem, ac_open_on_merge_children_external_ref,
    ac_open_on_merge_pr_external_ref, has_unchecked_acceptance_criteria, thread_channel,
};
use tracing::{info, warn};

use crate::review_summary::has_open_dependency_blocker;

const HUMAN_CHECK_TTL_SECS: u64 = 7 * 86_400;
const APPROVAL_SCAN_LIMIT: usize = 200;
const RECENT_RUNS_LIMIT: usize = 200;
const MAX_LISTED_ITEMS: usize = 8;
const MAX_MILESTONE_TITLE_CHARS: usize = 120;
const MAX_ITEM_TITLE_CHARS: usize = 100;
const MAX_EXTERNAL_ID_CHARS: usize = 40;
const FALLBACK_CHANNEL: &str = "general";
const CHECKPOINT_PREFIX: &str = "Checkpoint: ";

fn sanitize_single_line(raw: &str, max_chars: usize) -> String {
    let mut cleaned = String::new();
    for ch in raw.chars() {
        if matches!(ch, '\r' | '\n' | '\t') {
            cleaned.push(' ');
        } else if ch == '`' {
            cleaned.push_str("\\`");
        } else if ch == '@' {
            cleaned.push_str("@\u{200B}");
        } else if !ch.is_control()
            && !matches!(ch, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
        {
            cleaned.push(ch);
        }
    }
    let trimmed = cleaned.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let prefix: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{prefix}…")
}

fn human_check_checkpoint(items: &[&WorkItem]) -> String {
    let mut pairs: Vec<(&str, &str)> = items
        .iter()
        .map(|item| (item.id.as_str(), item.updated_at.as_str()))
        .collect();
    pairs.sort_unstable();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for (id, updated_at) in pairs {
        for byte in id
            .as_bytes()
            .iter()
            .chain(std::iter::once(&0x1f_u8))
            .chain(updated_at.as_bytes().iter())
            .chain(std::iter::once(&0x1e_u8))
        {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    format!("{hash:016x}")
}

fn has_open_subtask(parent_id: &str, all_items: &[WorkItem]) -> bool {
    all_items.iter().any(|item| {
        item.archived_at.is_none()
            && item.parent_id.as_deref() == Some(parent_id)
            && !matches!(item.status, ItemStatus::Merged | ItemStatus::Closed)
    })
}

fn item_has_assignee(item: &WorkItem) -> bool {
    item.assignee_id
        .as_deref()
        .is_some_and(|a| !a.trim().is_empty())
}

struct MergedItemFlags<'a> {
    open_acs_ids: BTreeSet<&'a str>,
    finished_pr_item_ids: BTreeSet<&'a str>,
}

async fn classify_merged_items<'a>(
    store: &dyn BridgeStore,
    milestone_items: &[&'a WorkItem],
    ctx: &ProjectHumanCheckContext<'a>,
) -> BridgeResult<MergedItemFlags<'a>> {
    let mut open_acs_ids = BTreeSet::new();
    let mut finished_pr_item_ids = BTreeSet::new();
    let milestone_open_ids: BTreeSet<&'a str> =
        milestone_items.iter().map(|i| i.id.as_str()).collect();
    for item in milestone_items {
        if item.kind == ItemKind::Pr {
            continue;
        }
        let awaiting_human_acs = has_unchecked_acceptance_criteria(item)
            && !has_open_subtask(&item.id, ctx.all_items)
            && !item_has_assignee(item);
        if let Some(pr_number) = item.pr_number.filter(|&n| n > 0) {
            let marker = ac_open_on_merge_pr_external_ref(&item.id, pr_number);
            if item.pr_state == Some(bridge_core::PrState::Merged)
                || store
                    .message_exists_by_external_ref(MessageSource::System, &marker)
                    .await?
            {
                finished_pr_item_ids.insert(item.id.as_str());
                if awaiting_human_acs {
                    open_acs_ids.insert(item.id.as_str());
                }
            }
        } else if awaiting_human_acs {
            let has_children_marker = store
                .message_exists_by_external_ref(
                    MessageSource::System,
                    &ac_open_on_merge_children_external_ref(&item.id),
                )
                .await?;
            if has_children_marker || ctx.ac_open_pr_ref_item_ids.contains(&item.id) {
                open_acs_ids.insert(item.id.as_str());
            }
        }
    }
    for sub in ctx.all_items {
        if sub.archived_at.is_some()
            || sub.kind == ItemKind::Pr
            || matches!(sub.status, ItemStatus::Merged | ItemStatus::Closed)
            || milestone_open_ids.contains(sub.id.as_str())
            || !sub
                .parent_id
                .as_deref()
                .is_some_and(|pid| milestone_open_ids.contains(pid))
        {
            continue;
        }
        if let Some(pr_number) = sub.pr_number.filter(|&n| n > 0)
            && (sub.pr_state == Some(bridge_core::PrState::Merged)
                || store
                    .message_exists_by_external_ref(
                        MessageSource::System,
                        &ac_open_on_merge_pr_external_ref(&sub.id, pr_number),
                    )
                    .await?)
        {
            finished_pr_item_ids.insert(sub.id.as_str());
        }
    }
    Ok(MergedItemFlags {
        open_acs_ids,
        finished_pr_item_ids,
    })
}

fn item_has_open_pr(item: &WorkItem, finished_pr_item_ids: &BTreeSet<&str>) -> bool {
    item.pr_number.is_some()
        && !item.pr_state.is_some_and(bridge_core::PrState::is_terminal)
        && !finished_pr_item_ids.contains(item.id.as_str())
}

fn item_is_active_automated_work(
    item: &WorkItem,
    ctx: &ProjectHumanCheckContext<'_>,
    merged: &MergedItemFlags<'_>,
) -> bool {
    if ctx.open_handout_item_ids.contains(item.id.as_str())
        || ctx.busy_scopes.contains(&format!("item:{}", item.id))
    {
        return true;
    }
    if item.status != ItemStatus::Blocked && ctx.open_pr_ref_item_ids.contains(&item.id) {
        return true;
    }
    if merged.open_acs_ids.contains(item.id.as_str()) {
        return false;
    }
    let has_open_pr = item_has_open_pr(item, &merged.finished_pr_item_ids);
    if has_open_pr && item.status != ItemStatus::Blocked {
        return true;
    }
    if item.status == ItemStatus::InProgress {
        return item_has_assignee(item);
    }
    item.status == ItemStatus::Ready
        && item.pr_number.is_none()
        && matches!(item.kind, ItemKind::Task | ItemKind::Bug)
        && !has_open_dependency_blocker(item, ctx.status_by_id)
        && !has_open_subtask(&item.id, ctx.all_items)
}

fn has_active_automated_work(
    milestone_items: &[&WorkItem],
    ctx: &ProjectHumanCheckContext<'_>,
    merged: &MergedItemFlags<'_>,
) -> bool {
    for item in milestone_items {
        if item_is_active_automated_work(item, ctx, merged) {
            return true;
        }
        // A follow-up child PR created via `bridge_pr_create` attaches via `parent_id` with
        // `milestone_id = None`; treat any active non-blocked open subtask as automated work.
        for sub in ctx.all_items {
            if sub.archived_at.is_none()
                && sub.parent_id.as_deref() == Some(item.id.as_str())
                && !matches!(sub.status, ItemStatus::Merged | ItemStatus::Closed)
                && item_is_active_automated_work(sub, ctx, merged)
            {
                return true;
            }
        }
    }
    false
}

fn has_existing_card_for_checkpoint(
    cards: &[ApprovalRequest],
    target: &str,
    checkpoint_marker: &str,
) -> bool {
    for card in cards {
        if card.requester_id != SYSTEM_AUTHOR_ID
            || card.action_kind != MILESTONE_HUMAN_CHECK_ACTION_KIND
            || card.target != target
        {
            continue;
        }
        match card.state {
            ApprovalState::Pending => return true,
            ApprovalState::Cancelled if card.details.contains(checkpoint_marker) => return true,
            ApprovalState::Decided if card.details.contains(checkpoint_marker) => {
                // If the operator paused auto-drive earlier and later turned it back on, allow a
                // fresh Needs You card if the milestone is still blocked on the same items.
                let was_paused = card
                    .decision
                    .as_deref()
                    .is_some_and(|d| d.eq_ignore_ascii_case(MILESTONE_HUMAN_CHECK_PAUSE_OPTION));
                if !was_paused {
                    return true;
                }
            }
            ApprovalState::Approved
            | ApprovalState::Rejected
            | ApprovalState::Expired
            | ApprovalState::Decided
            | ApprovalState::Cancelled => {}
        }
    }
    false
}

fn format_item_bullet(item: &WorkItem, merged_for_acs: bool) -> String {
    let label = item
        .external_id
        .as_deref()
        .map(|s| sanitize_single_line(s, MAX_EXTERNAL_ID_CHARS))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| item.id.chars().take(8).collect::<String>());
    let title = sanitize_single_line(&item.title, MAX_ITEM_TITLE_CHARS);
    if merged_for_acs {
        format!("- **{label}**: {title} (PR merged — unchecked acceptance criteria)")
    } else {
        format!("- **{label}**: {title}")
    }
}

fn build_details(
    milestone: &Milestone,
    human_blocked: &[&WorkItem],
    merged_open_acs_ids: &BTreeSet<&str>,
    downstream_blocked_count: usize,
    checkpoint: &str,
) -> String {
    let milestone_title = sanitize_single_line(&milestone.title, MAX_MILESTONE_TITLE_CHARS);
    let mut lines = vec![format!(
        "Auto-drive for **{milestone_title}** has no remaining automated tasks ready or in flight. \
         The remaining work is waiting on your manual check:"
    )];
    for item in human_blocked.iter().take(MAX_LISTED_ITEMS) {
        lines.push(format_item_bullet(
            item,
            merged_open_acs_ids.contains(item.id.as_str()),
        ));
    }
    if human_blocked.len() > MAX_LISTED_ITEMS {
        let extra = human_blocked.len() - MAX_LISTED_ITEMS;
        lines.push(format!("- …and {extra} more blocked item(s)."));
    }
    if downstream_blocked_count > 0 {
        let noun = if downstream_blocked_count == 1 {
            "task sits"
        } else {
            "tasks sit"
        };
        lines.push(format!(
            "\n{downstream_blocked_count} downstream {noun} behind these blocked items."
        ));
    }
    lines.push(
        "\nUpdate or close the blocked items once verified, then choose Resume — or pause \
         auto-drive for this milestone."
            .to_string(),
    );
    lines.push(format!("{CHECKPOINT_PREFIX}{checkpoint}"));
    lines.join("\n")
}

fn card_options() -> Vec<ApprovalOptionInput> {
    vec![
        ApprovalOptionInput::Structured(ApprovalOptionSpec {
            label: MILESTONE_HUMAN_CHECK_RESUME_OPTION.to_string(),
            description: Some(
                "Confirm the check is complete (or blocked tasks were updated) and wake auto-drive."
                    .to_string(),
            ),
            approves: None,
            recommended: true,
        }),
        ApprovalOptionInput::Structured(ApprovalOptionSpec {
            label: MILESTONE_HUMAN_CHECK_PAUSE_OPTION.to_string(),
            description: Some(
                "Turn off auto-drive on this milestone until you re-enable it.".to_string(),
            ),
            approves: None,
            recommended: false,
        }),
    ]
}

async fn create_card_with_fallback(
    store: &dyn BridgeStore,
    milestone: &Milestone,
    title: String,
    details: String,
) -> Option<ApprovalRequest> {
    let primary_channel = milestone
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| FALLBACK_CHANNEL.to_string(), thread_channel);
    let make_req = |channel: String, post_message: bool| CreateApproval {
        project_slug: milestone.project_slug.clone(),
        channel,
        requester_id: SYSTEM_AUTHOR_ID.to_string(),
        requester_role: Some(AgentRole::Admin),
        kind: ApprovalKind::Decision,
        action_kind: MILESTONE_HUMAN_CHECK_ACTION_KIND.to_string(),
        title: title.clone(),
        target: format!("milestone:{}", milestone.id),
        multi_select: false,
        min_selections: None,
        max_selections: None,
        allow_other: true,
        details: details.clone(),
        options: card_options(),
        ttl_secs: Some(HUMAN_CHECK_TTL_SECS),
        post_message,
        source: MessageSource::System,
        session_run_id: None,
    };

    if let Ok(card) = store
        .create_approval(make_req(primary_channel.clone(), true))
        .await
    {
        return Some(card);
    }
    if primary_channel != FALLBACK_CHANNEL
        && let Ok(card) = store
            .create_approval(make_req(FALLBACK_CHANNEL.to_string(), true))
            .await
    {
        return Some(card);
    }
    match store
        .create_approval(make_req(FALLBACK_CHANNEL.to_string(), false))
        .await
    {
        Ok(card) => Some(card),
        Err(err) => {
            warn!(
                project = %milestone.project_slug,
                milestone = %milestone.id,
                error = %err,
                "failed to create milestone human-check decision card"
            );
            None
        }
    }
}

struct ProjectHumanCheckContext<'a> {
    all_items: &'a [WorkItem],
    status_by_id: &'a BTreeMap<&'a str, ItemStatus>,
    open_handout_item_ids: &'a BTreeSet<&'a str>,
    busy_scopes: &'a BTreeSet<String>,
    open_pr_ref_item_ids: &'a BTreeSet<String>,
    ac_open_pr_ref_item_ids: &'a BTreeSet<String>,
}

async fn evaluate_milestone_human_check(
    store: &dyn BridgeStore,
    ctx: &ProjectHumanCheckContext<'_>,
    milestone: &Milestone,
    existing_cards: &mut Vec<ApprovalRequest>,
) -> BridgeResult<bool> {
    let milestone_open: Vec<&WorkItem> = ctx
        .all_items
        .iter()
        .filter(|item| {
            item.archived_at.is_none()
                && item.milestone_id.as_deref() == Some(milestone.id.as_str())
                && !matches!(item.status, ItemStatus::Merged | ItemStatus::Closed)
        })
        .collect();
    if milestone_open.is_empty() {
        return Ok(false);
    }
    let merged = classify_merged_items(store, &milestone_open, ctx).await?;
    if has_active_automated_work(&milestone_open, ctx, &merged) {
        return Ok(false);
    }

    let mut human_blocked: Vec<&WorkItem> = milestone_open
        .iter()
        .copied()
        .filter(|item| {
            (item.status == ItemStatus::Blocked || merged.open_acs_ids.contains(item.id.as_str()))
                && !has_open_dependency_blocker(item, ctx.status_by_id)
        })
        .collect();
    if human_blocked.is_empty() {
        return Ok(false);
    }
    human_blocked.sort_by(|a, b| {
        a.priority
            .as_str()
            .cmp(b.priority.as_str())
            .then_with(|| a.created_at.cmp(&b.created_at))
            .then_with(|| a.id.cmp(&b.id))
    });

    let human_ids: BTreeSet<&str> = human_blocked.iter().map(|i| i.id.as_str()).collect();
    let downstream_blocked_count = milestone_open
        .iter()
        .filter(|item| {
            !human_ids.contains(item.id.as_str())
                && has_open_dependency_blocker(item, ctx.status_by_id)
        })
        .count();

    let checkpoint = human_check_checkpoint(&human_blocked);
    let checkpoint_marker = format!("{CHECKPOINT_PREFIX}{checkpoint}");
    let target = format!("milestone:{}", milestone.id);
    if has_existing_card_for_checkpoint(existing_cards, &target, &checkpoint_marker) {
        return Ok(false);
    }

    let title = format!(
        "Auto-drive waiting on human check: {}",
        sanitize_single_line(&milestone.title, MAX_MILESTONE_TITLE_CHARS)
    );
    let details = build_details(
        milestone,
        &human_blocked,
        &merged.open_acs_ids,
        downstream_blocked_count,
        &checkpoint,
    );
    let Some(card) = create_card_with_fallback(store, milestone, title, details).await else {
        return Ok(false);
    };
    info!(
        project = %milestone.project_slug,
        milestone = %milestone.id,
        approval = %card.id,
        human_blocked = human_blocked.len(),
        downstream_blocked = downstream_blocked_count,
        "raised Needs You card for auto-drive milestone waiting on human checks"
    );
    existing_cards.push(card);
    Ok(true)
}

/// Checks each active `auto_drive` milestone in `project_slug` and creates a deduplicated
/// Needs You decision card when no automated work remains and only human-blocked items are left.
pub(crate) async fn maybe_raise_milestone_human_check_cards(
    store: &dyn BridgeStore,
    project_slug: &str,
    milestones: &[Milestone],
) -> BridgeResult<usize> {
    let active_milestones: Vec<&Milestone> = milestones
        .iter()
        .filter(|m| {
            m.status == MilestoneStatus::Active
                && m.auto_drive
                && m.project_slug.eq_ignore_ascii_case(project_slug)
        })
        .collect();
    if active_milestones.is_empty() {
        return Ok(0);
    }

    let all_items = store
        .list_items(ItemFilter {
            project_slug: Some(project_slug.to_string()),
            ..ItemFilter::default()
        })
        .await?;
    let status_by_id: BTreeMap<&str, ItemStatus> = all_items
        .iter()
        .map(|item| (item.id.as_str(), item.status))
        .collect();
    let open_handouts = store
        .list_work_queue_handouts(Some(project_slug), None)
        .await?;
    let open_handout_item_ids: BTreeSet<&str> = open_handouts
        .iter()
        .filter(|h| h.state == HandoutState::Open)
        .map(|h| h.item_id.as_str())
        .collect();
    let busy_scopes: BTreeSet<String> = store
        .query_dispatch_runs(DispatchRunFilter {
            project_slug: Some(project_slug.to_string()),
            active_only: true,
            limit: Some(RECENT_RUNS_LIMIT),
            ..DispatchRunFilter::default()
        })
        .await?
        .into_iter()
        .map(|run| run.scope_key)
        .collect();
    let open_pr_ref_item_ids = store.list_items_with_open_pr_refs(project_slug).await?;
    let ac_open_pr_ref_item_ids = store
        .list_items_with_ac_open_on_merge_pr_ref(project_slug)
        .await?;
    let mut existing_cards = store
        .list_approvals_with_kind(
            ApprovalFilter {
                project_slug: Some(project_slug.to_string()),
                state: None,
                limit: Some(APPROVAL_SCAN_LIMIT),
                ..ApprovalFilter::default()
            },
            Some(ApprovalKind::Decision),
        )
        .await?;

    let ctx = ProjectHumanCheckContext {
        all_items: &all_items,
        status_by_id: &status_by_id,
        open_handout_item_ids: &open_handout_item_ids,
        busy_scopes: &busy_scopes,
        open_pr_ref_item_ids: &open_pr_ref_item_ids,
        ac_open_pr_ref_item_ids: &ac_open_pr_ref_item_ids,
    };
    let mut created_count = 0;
    for milestone in active_milestones {
        if evaluate_milestone_human_check(store, &ctx, milestone, &mut existing_cards).await? {
            created_count += 1;
        }
    }
    Ok(created_count)
}
