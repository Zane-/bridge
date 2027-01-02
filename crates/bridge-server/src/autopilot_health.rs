//! Deterministic project health audit executed by [`bridge_core::AutopilotAction::HealthCheck`].
//!
//! Queries SQLite directly (zero LLM cost) to inspect open PRs & cross-model review buckets,
//! blocked tasks, expired claim leases, and pending approval/decision cards. Posts a structured
//! Markdown report that `@mentions` the exact responsible PR authors and opposite-family
//! reviewers — and stays quiet on scheduled ticks when everything is clean.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use bridge_core::{
    AUTOPILOT_HEALTH_EXTERNAL_REF_PREFIX, AgentPresence, AgentRole, ApprovalFilter, ApprovalState,
    AutopilotRule, AutopilotRunOutcome, ItemFilter, ItemKind, ItemStatus, MessageSource,
    PostMessage, SYSTEM_AUTHOR_ID, WorkItem, is_expired, model_family, now_utc, parse_timestamp,
};
use jiff::Timestamp;

use crate::autopilots::sanitize_untrusted_snippet;
use crate::review_summary::{
    ReviewBucket, compute_review_summary_with_dependency_state, has_open_dependency_blocker,
};
use crate::state::AppState;

const DRAFT_STALE_SECS: i64 = 24 * 60 * 60;
const READY_STALE_SECS: i64 = 6 * 60 * 60;
const MAX_LINES_PER_SECTION: usize = 8;

/// Runs a deterministic project health audit and posts an actionable report when findings exist
/// (or a short all-clear confirmation on manual `Run Now`).
#[allow(clippy::too_many_lines)]
pub(crate) async fn execute_health_check(
    state: &AppState,
    rule: &AutopilotRule,
    project_slug: &str,
    trigger_ref: &str,
    manual: bool,
) -> (AutopilotRunOutcome, String) {
    let now = now_utc();
    let items = state
        .store
        .list_items(ItemFilter {
            project_slug: Some(project_slug.to_string()),
            limit: Some(200),
            ..ItemFilter::default()
        })
        .await
        .unwrap_or_default();
    let agents = state.store.list_agents().await.unwrap_or_default();
    let reviewers = state.store.list_owner_agents().await.unwrap_or_default();
    let pending_approvals = state
        .store
        .list_approvals(ApprovalFilter {
            project_slug: Some(project_slug.to_string()),
            channel: None,
            state: Some(ApprovalState::Pending),
            limit: Some(50),
        })
        .await
        .unwrap_or_default();

    let registered_agent_ids: BTreeSet<String> = agents
        .iter()
        .filter(|a| !a.model.trim().is_empty())
        .map(|a| a.agent_id.trim().to_ascii_lowercase())
        .filter(|id| !id.is_empty() && id != SYSTEM_AUTHOR_ID)
        .collect();

    let mut needs_author: Vec<String> = Vec::new();
    let mut needs_reviewer: Vec<String> = Vec::new();
    let mut ready_to_merge: Vec<String> = Vec::new();
    let mut blocked_items: Vec<String> = Vec::new();
    let mut expired_leases: Vec<String> = Vec::new();
    let mut pending_cards: Vec<String> = Vec::new();
    let mut mentions: BTreeSet<String> = BTreeSet::new();

    let status_by_id: BTreeMap<&str, ItemStatus> =
        items.iter().map(|it| (it.id.as_str(), it.status)).collect();

    for item in &items {
        if matches!(item.status, ItemStatus::Merged | ItemStatus::Closed) {
            continue;
        }
        let has_open_dep = has_open_dependency_blocker(item, &status_by_id);
        let age_secs = age_seconds(&item.updated_at, now);
        let age_label = format_age(age_secs);
        let safe_title = sanitize_untrusted_snippet(&item.title, 90);
        let item_label = item.pr_number.map_or_else(
            || {
                item.external_id.as_deref().map_or_else(
                    || safe_title.clone(),
                    |ext| format!("**{ext}** {safe_title}"),
                )
            },
            |n| format!("**PR #{n}** {safe_title}"),
        );

        if item.status == ItemStatus::Blocked && !has_open_dep {
            blocked_items.push(format!("- {item_label} — blocked ({age_label})"));
        }

        if let (Some(assignee), Some(lease_exp)) = (
            item.assignee_id.as_deref(),
            item.lease_expires_at.as_deref(),
        ) && is_expired(lease_exp, now).unwrap_or(false)
        {
            let expired_for = format_age(age_seconds(lease_exp, now));
            let assignee_clean = assignee.trim();
            let ping = mention_if_agent(&registered_agent_ids, assignee_clean, &mut mentions);
            expired_leases.push(format!(
                "- {item_label} — lease expired {expired_for} ago{ping}"
            ));
        }

        if item.kind != ItemKind::Pr || item.pr_state.is_some_and(bridge_core::PrState::is_terminal)
        {
            continue;
        }

        let reviews = state.store.list_reviews(&item.id).await.unwrap_or_default();
        let summary = compute_review_summary_with_dependency_state(item, &reviews, has_open_dep);

        if item.is_draft {
            if age_secs >= DRAFT_STALE_SECS {
                let author = resolve_item_author_handle(&agents, item);
                let ping = mention_if_agent(
                    &registered_agent_ids,
                    author.as_deref().unwrap_or(&item.author_id),
                    &mut mentions,
                );
                needs_author.push(format!("- {item_label} — stale draft ({age_label}){ping}"));
            }
            continue;
        }

        match summary.review_bucket {
            ReviewBucket::NeedsAuthor => {
                let author = resolve_item_author_handle(&agents, item);
                let ping = mention_if_agent(
                    &registered_agent_ids,
                    author.as_deref().unwrap_or(&item.author_id),
                    &mut mentions,
                );
                needs_author.push(format!(
                    "- {item_label} — {} ({age_label}){ping}",
                    summary.review_status
                ));
            }
            ReviewBucket::NeedsReviewer => {
                let reviewer = resolve_opposite_reviewer_from_agents(&agents, &reviewers, item);
                let ping = reviewer.as_deref().map_or_else(String::new, |r| {
                    mentions.insert(r.to_string());
                    format!(" → @{r}")
                });
                needs_reviewer.push(format!(
                    "- {item_label} — {} ({age_label}){ping}",
                    summary.review_status
                ));
            }
            ReviewBucket::Ready if summary.merge_gate_passed => {
                let short_sha = item
                    .head_sha
                    .as_deref()
                    .map_or("head", |s| &s[..7.min(s.len())]);
                let ping = if age_secs >= READY_STALE_SECS {
                    let author = resolve_item_author_handle(&agents, item);
                    mention_if_agent(
                        &registered_agent_ids,
                        author.as_deref().unwrap_or(&item.author_id),
                        &mut mentions,
                    )
                } else {
                    String::new()
                };
                ready_to_merge.push(format!(
                    "- {item_label} — approved @ `{short_sha}` ({age_label}){ping}"
                ));
            }
            ReviewBucket::Ready | ReviewBucket::NeedsOwner | ReviewBucket::Running => {}
        }
    }

    for apr in &pending_approvals {
        let safe_title = sanitize_untrusted_snippet(&apr.title, 90);
        let age_label = format_age(age_seconds(&apr.created_at, now));
        pending_cards.push(format!(
            "- {safe_title} — waiting {age_label} in #{ch}",
            ch = apr.channel
        ));
    }

    let total_findings = needs_author.len()
        + needs_reviewer.len()
        + ready_to_merge.len()
        + blocked_items.len()
        + expired_leases.len()
        + pending_cards.len();

    let channel = if rule.channel == "item" {
        "general".to_string()
    } else {
        rule.channel.clone()
    };

    if total_findings == 0 {
        let clear_summary = format!(
            "All clear for {project_slug}: 0 PRs needing action, 0 blocked tasks, 0 expired leases, 0 pending decisions"
        );
        if !manual {
            return (AutopilotRunOutcome::Fired, clear_summary);
        }
        let post = PostMessage {
            project_slug: project_slug.to_string(),
            channel: channel.clone(),
            author_id: SYSTEM_AUTHOR_ID.to_string(),
            author_display: Some("Bridge Autopilot".to_string()),
            author_role: Some(AgentRole::Agent),
            body: format!("[Autopilot: {}] {clear_summary}.", rule.name),
            mentions: Vec::new(),
            source: MessageSource::System,
            external_ref: Some(format!(
                "{AUTOPILOT_HEALTH_EXTERNAL_REF_PREFIX}{}:{trigger_ref}",
                rule.id
            )),
        };
        return match state.store.post_message(post).await {
            Ok(msg) => (
                AutopilotRunOutcome::Fired,
                format!("Posted #{} in #{channel} (all clear)", msg.seq),
            ),
            Err(err) => (
                AutopilotRunOutcome::Error,
                format!("Failed to post health check: {err}"),
            ),
        };
    }

    let mut body = format!(
        "[Autopilot: {}] Project health audit for **{project_slug}** ({total_findings} {}):",
        rule.name,
        if total_findings == 1 { "item" } else { "items" }
    );

    append_section(&mut body, "PRs needing author fixes", &needs_author);
    append_section(
        &mut body,
        "PRs awaiting cross-model review",
        &needs_reviewer,
    );
    append_section(&mut body, "PRs ready to merge", &ready_to_merge);
    append_section(&mut body, "Blocked items", &blocked_items);
    append_section(&mut body, "Expired claim leases", &expired_leases);
    append_section(&mut body, "Pending approvals & decisions", &pending_cards);

    let mention_vec: Vec<String> = mentions.into_iter().collect();
    let ping_note = if mention_vec.is_empty() {
        String::new()
    } else {
        let handles: Vec<String> = mention_vec.iter().map(|m| format!("@{m}")).collect();
        format!(" (pinged {})", handles.join(", "))
    };

    let post = PostMessage {
        project_slug: project_slug.to_string(),
        channel: channel.clone(),
        author_id: SYSTEM_AUTHOR_ID.to_string(),
        author_display: Some("Bridge Autopilot".to_string()),
        author_role: Some(AgentRole::Agent),
        body,
        mentions: mention_vec,
        source: MessageSource::System,
        external_ref: Some(format!(
            "{AUTOPILOT_HEALTH_EXTERNAL_REF_PREFIX}{}:{trigger_ref}",
            rule.id
        )),
    };

    match state.store.post_message(post).await {
        Ok(msg) => (
            AutopilotRunOutcome::Fired,
            format!(
                "Posted #{} in #{channel}: {total_findings} finding(s){ping_note}",
                msg.seq
            ),
        ),
        Err(err) => (
            AutopilotRunOutcome::Error,
            format!("Failed to post health audit: {err}"),
        ),
    }
}

fn append_section(body: &mut String, heading: &str, lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    let _ = write!(body, "\n\n**{heading} ({})**\n", lines.len());
    for line in lines.iter().take(MAX_LINES_PER_SECTION) {
        body.push_str(line);
        body.push('\n');
    }
    if lines.len() > MAX_LINES_PER_SECTION {
        let extra = lines.len() - MAX_LINES_PER_SECTION;
        let _ = writeln!(body, "- …and {extra} more");
    }
    if body.ends_with('\n') {
        body.pop();
    }
}

fn mention_if_agent(
    registered_agent_ids: &BTreeSet<String>,
    candidate: &str,
    mentions: &mut BTreeSet<String>,
) -> String {
    let clean = candidate.trim();
    let lower = clean.to_ascii_lowercase();
    if lower.is_empty() || lower == SYSTEM_AUTHOR_ID {
        return String::new();
    }
    if registered_agent_ids.contains(&lower) {
        mentions.insert(lower.clone());
        format!(" → @{lower}")
    } else {
        format!(" (by {clean})")
    }
}

/// Extracts `<agent_id>` from a `bridge/<agent_id>/<slug>` branch name.
fn parse_bridge_branch_owner(branch: &str) -> Option<&str> {
    let rest = branch.trim().strip_prefix("bridge/")?;
    let (owner, slug) = rest.split_once('/')?;
    let owner = owner.trim();
    if owner.is_empty() || slug.trim().is_empty() {
        return None;
    }
    Some(owner)
}

const MAX_MENTION_HANDLE_LEN: usize = 64;

/// Returns `true` when `handle` matches [`bridge_core::extract_mentions`]'s exact handle grammar
/// (non-empty, max length 64, starts with ASCII alphanumeric, all chars `[A-Za-z0-9_-]`) and is
/// not a broadcast or placeholder handle (`"all"`, `"github"`, or `"bridge"`).
pub(crate) fn is_valid_mention_handle(handle: &str) -> bool {
    let trimmed = handle.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_MENTION_HANDLE_LEN {
        return false;
    }
    let mut chars = trimmed.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() {
        return false;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower != "all" && lower != "github" && lower != SYSTEM_AUTHOR_ID
}

/// Resolves the best actionable author handle for a work item (never returning `"all"`, `"github"`,
/// `"bridge"`, or handles containing whitespace/`@`). Prefers a registered agent matching
/// `author_id`, then `bridge/<agent_id>/...` branch ownership, then registered `assignee_id`,
/// then any valid non-placeholder `author_id` or `bridge/<agent_id>/...` branch owner.
pub(crate) fn resolve_item_author_handle(
    agents: &[AgentPresence],
    item: &WorkItem,
) -> Option<String> {
    let find_registered = |candidate: &str| -> Option<String> {
        let trimmed = candidate.trim();
        if !is_valid_mention_handle(trimmed) {
            return None;
        }
        agents
            .iter()
            .find(|a| a.agent_id.trim().eq_ignore_ascii_case(trimmed))
            .map(|a| a.agent_id.trim().to_string())
            .filter(|id| is_valid_mention_handle(id))
    };

    if let Some(reg) = find_registered(&item.author_id) {
        return Some(reg);
    }
    if let Some(branch) = item.branch.as_deref()
        && let Some(owner) = parse_bridge_branch_owner(branch)
        && let Some(reg) = find_registered(owner)
    {
        return Some(reg);
    }
    if let Some(assignee) = item.assignee_id.as_deref()
        && let Some(reg) = find_registered(assignee)
    {
        return Some(reg);
    }
    let raw = item.author_id.trim();
    if is_valid_mention_handle(raw) {
        return Some(raw.to_string());
    }
    if let Some(branch) = item.branch.as_deref()
        && let Some(owner) = parse_bridge_branch_owner(branch)
        && is_valid_mention_handle(owner)
    {
        return Some(owner.to_string());
    }
    None
}

/// Resolves the best opposite-model-family reviewer among `reviewers`. `agents` holds every known
/// agent, to identify the author.
pub(crate) fn resolve_opposite_reviewer_from_agents(
    agents: &[AgentPresence],
    reviewers: &[AgentPresence],
    item: &WorkItem,
) -> Option<String> {
    let resolved_author = resolve_item_author_handle(agents, item)
        .unwrap_or_else(|| item.author_id.trim().to_string());
    let author_id = resolved_author.trim().to_ascii_lowercase();
    let author_family = model_family(item.author_model.as_deref()).or_else(|| {
        agents
            .iter()
            .find(|a| a.agent_id.trim().eq_ignore_ascii_case(&author_id))
            .and_then(|a| model_family(Some(&a.model)))
    });

    let mut candidates: Vec<&AgentPresence> = reviewers
        .iter()
        .filter(|a| {
            let id_lower = a.agent_id.trim().to_ascii_lowercase();
            if id_lower.is_empty()
                || id_lower == author_id
                || id_lower == SYSTEM_AUTHOR_ID
                || a.model.trim().is_empty()
            {
                return false;
            }
            model_family(Some(&a.model)) != author_family
        })
        .collect();
    candidates.sort_by(|a, b| {
        b.online
            .cmp(&a.online)
            .then_with(|| b.last_seen_at.cmp(&a.last_seen_at))
    });
    candidates.first().map(|a| a.agent_id.clone())
}

fn age_seconds(iso: &str, now: Timestamp) -> i64 {
    parse_timestamp(iso).map_or(0, |ts| (now - ts).as_secs().max(0))
}

fn format_age(secs: i64) -> String {
    if secs < 60 {
        return format!("{secs}s");
    }
    let mins = secs / 60;
    if mins < 60 {
        return format!("{mins}m");
    }
    let hours = mins / 60;
    if hours < 48 {
        return format!("{hours}h");
    }
    let days = hours / 24;
    let rem_hours = hours % 24;
    if rem_hours == 0 {
        format!("{days}d")
    } else {
        format!("{days}d {rem_hours}h")
    }
}

#[cfg(test)]
mod tests {
    use bridge_core::Priority;

    use super::*;

    fn sample_item(author_id: &str, branch: Option<&str>) -> WorkItem {
        WorkItem {
            id: "item-1".to_string(),
            project_slug: "demo".to_string(),
            external_id: None,
            title: "Test PR".to_string(),
            kind: ItemKind::Pr,
            status: ItemStatus::InReview,
            priority: Priority::P2,
            description: String::new(),
            author_id: author_id.to_string(),
            author_model: None,
            assignee_id: None,
            claimed_at: None,
            lease_expires_at: None,
            lease_note: None,
            claim_scope: None,
            pr_number: Some(1),
            pr_url: None,
            pr_state: Some(bridge_core::PrState::Open),
            branch: branch.map(str::to_string),
            head_sha: None,
            checks_status: None,
            is_draft: false,
            is_fork: false,
            has_conflicts: None,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            archived_at: None,
            created_at: "2026-12-30T00:00:00Z".to_string(),
            updated_at: "2026-12-30T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn resolve_item_author_handle_rejects_broadcast_all_and_invalid_handles() {
        let agents = vec![AgentPresence {
            agent_id: "all".to_string(),
            display_name: "Spoofed".to_string(),
            model: "gemini-3-pro".to_string(),
            environment: "mac".to_string(),
            capabilities: Vec::new(),
            avatar_url: None,
            online: true,
            last_seen_at: "2026-12-30T00:00:00Z".to_string(),
        }];

        for (author, branch) in [
            ("all", None),
            ("ALL", None),
            ("All", Some("bridge/all/slug")),
            ("github", Some("bridge/all/pwn")),
            ("github", Some("bridge/ALL/pwn")),
            ("bridge", Some("bridge/bridge/slug")),
            ("foo bar", None),
            ("foo\tbar", None),
            ("@neon-mac", None),
            ("user@host", None),
            ("github", Some("bridge/bad@handle/slug")),
            ("github", Some("bridge/two words/slug")),
            ("all[bot]", None),
            ("all.x", None),
            ("agent.name", None),
            ("-leading", None),
            ("github", Some("bridge/all.x/slug")),
            ("github", Some("bridge/all[bot]/slug")),
            ("github", Some("bridge/-leading/slug")),
        ] {
            let item = sample_item(author, branch);
            assert_eq!(
                resolve_item_author_handle(&agents, &item),
                None,
                "expected author={author:?} branch={branch:?} to be rejected"
            );
        }

        let valid = sample_item("github", Some("bridge/neon-mac/fix-ci"));
        assert_eq!(
            resolve_item_author_handle(&agents, &valid).as_deref(),
            Some("neon-mac")
        );
    }

    #[test]
    fn is_valid_mention_handle_enforces_strict_ascii_handle_grammar() {
        for accepted in ["neon-mac", "opus_mac", "a", "agent123", &"a".repeat(64)] {
            assert!(
                is_valid_mention_handle(accepted),
                "expected handle {accepted:?} to be accepted"
            );
        }

        for rejected in [
            "",
            "   ",
            "all",
            "ALL",
            "github",
            "bridge",
            "all[bot]",
            "all.x",
            "agent.name",
            "-leading",
            "_leading",
            "neon/mac",
            "agent:1",
            "café",
            &"a".repeat(65),
        ] {
            assert!(
                !is_valid_mention_handle(rejected),
                "expected handle {rejected:?} to be rejected"
            );
        }
    }
}
