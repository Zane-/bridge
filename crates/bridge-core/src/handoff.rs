//! Budgeted, provenance-preserving portable handoff packet builder.
//!
//! Guarantees that:
//! - Every quoted message preserves `seq`, `author_id`, `author_role`, `source`, and `created_at`.
//! - Any omitted older messages are explicitly marked as an `[AUTO-SUMMARY — NOT VERBATIM]` block
//!   rather than silently dropped or blended into verbatim quotes.
//! - Final markdown length never exceeds the clamped `char_budget`.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use crate::time::now_rfc3339;
use crate::types::{ForumThread, HandoffPacket, Message, Project, ReviewRecord, WorkItem};

/// Default character budget for a portable handoff packet (12,000 chars).
pub const DEFAULT_HANDOFF_MAX_CHARS: usize = 12_000;

/// Minimum allowed character budget for a handoff packet.
pub const MIN_HANDOFF_MAX_CHARS: usize = 1_000;

/// Maximum allowed character budget for a handoff packet.
pub const MAX_HANDOFF_MAX_CHARS: usize = 32_000;

/// Scope target for [`build_handoff_packet`].
#[derive(Debug, Clone)]
pub enum HandoffScope<'a> {
    /// Project-wide channel (`general`, `reviews`, `merges`, etc.).
    Channel {
        /// Channel name without leading `#`.
        channel: &'a str,
    },
    /// Project forum thread (`thread:<id>`).
    Thread {
        /// Thread metadata and opening post.
        thread: &'a ForumThread,
    },
    /// First-class work item (`item:<id>`) with optional parent, subtasks, and reviews.
    Item {
        /// Target work item.
        item: &'a WorkItem,
        /// Optional parent item when `item.parent_id` is set.
        parent: Option<&'a WorkItem>,
        /// Child subtasks pointing to `item.id`.
        subtasks: &'a [WorkItem],
        /// Blocking items referenced by `item.blocked_by`.
        blockers: &'a [WorkItem],
        /// Reviews recorded against `item.id`.
        reviews: &'a [ReviewRecord],
    },
}

fn truncate_with_marker(text: &str, max_chars: usize, marker: &str) -> String {
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_string();
    }
    let marker_len = marker.chars().count();
    if max_chars <= marker_len {
        return marker.chars().take(max_chars).collect();
    }
    let keep = max_chars - marker_len;
    let mut out: String = text.chars().take(keep).collect();
    out.push_str(marker);
    out
}

fn format_project_header(project: &Project, scope_label: &str, max_conventions: usize) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Bridge Portable Handoff — {scope_label}");
    let _ = writeln!(
        out,
        "Project: {} (`{}`) · Branch: `{}`{}",
        project.name,
        project.slug,
        project.default_branch,
        project
            .repo
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map_or_else(String::new, |r| format!(" · Repo: `{r}`"))
    );
    if !project.goal.trim().is_empty() {
        let goal = truncate_with_marker(project.goal.trim(), 400, " [TRUNCATED]");
        let _ = writeln!(out, "Goal: {goal}");
    }
    if !project.codepaths.is_empty() {
        let _ = writeln!(out, "Codepaths: {}", project.codepaths.join(", "));
    }
    if !project.conventions.trim().is_empty() && max_conventions > 80 {
        let conv = truncate_with_marker(
            project.conventions.trim(),
            max_conventions,
            "\n... [CONVENTIONS TRUNCATED]",
        );
        let _ = writeln!(out, "\n## Project Conventions\n{conv}");
    }
    out
}

fn append_item_subtasks_and_ac(out: &mut String, item: &WorkItem, subtasks: &[WorkItem]) {
    if !subtasks.is_empty() {
        let _ = writeln!(out, "\n### Subtasks ({})", subtasks.len());
        for sub in subtasks {
            let done_mark = if matches!(
                sub.status,
                crate::ItemStatus::Closed | crate::ItemStatus::Merged | crate::ItemStatus::Approved
            ) {
                "x"
            } else {
                " "
            };
            let _ = writeln!(
                out,
                "- [{done_mark}] `{}` {} ({})",
                sub.id, sub.title, sub.status
            );
        }
    }
    if !item.acceptance_criteria.is_empty() {
        let done = item.acceptance_criteria.iter().filter(|c| c.done).count();
        let _ = writeln!(
            out,
            "\n### Acceptance Criteria ({done}/{})",
            item.acceptance_criteria.len()
        );
        for ac in &item.acceptance_criteria {
            let mark = if ac.done { "x" } else { " " };
            match ac.proof.as_deref().filter(|p| !p.trim().is_empty()) {
                Some(proof) => {
                    let _ = writeln!(out, "- [{mark}] {} *(proof: `{proof}`)*", ac.text);
                }
                None => {
                    let _ = writeln!(out, "- [{mark}] {}", ac.text);
                }
            }
        }
    }
}

fn format_item_section(
    item: &WorkItem,
    parent: Option<&WorkItem>,
    subtasks: &[WorkItem],
    blockers: &[WorkItem],
    reviews: &[ReviewRecord],
    desc_budget: usize,
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "\n## Work Item — {}", item.title);
    let _ = writeln!(
        out,
        "- ID: `{}` · Kind: `{}` · Status: `{}` · Priority: `{}`{}",
        item.id,
        item.kind,
        item.status,
        item.priority,
        if item.external_readonly {
            " · **Mirrored (read-only)**"
        } else {
            ""
        }
    );
    if let Some(ref ext) = item.external_id {
        let _ = writeln!(out, "- External ID: `{ext}`");
    }
    let _ = writeln!(
        out,
        "- Author: `{}`{} · Assignee: {}",
        item.author_id,
        item.author_model
            .as_deref()
            .map_or_else(String::new, |m| format!(" ({m})")),
        item.assignee_id
            .as_deref()
            .map_or_else(|| "Unclaimed".to_string(), |a| format!("`{a}`"))
    );
    if let Some(pr_num) = item.pr_number {
        let _ = writeln!(
            out,
            "- PR: `#{pr_num}`{}{}{}",
            item.branch
                .as_deref()
                .map_or_else(String::new, |b| format!(" · Branch: `{b}`")),
            item.head_sha
                .as_deref()
                .map_or_else(String::new, |s| format!(
                    " · SHA: `{}`",
                    &s[..s.len().min(10)]
                )),
            item.checks_status
                .as_deref()
                .map_or_else(String::new, |c| format!(" · Checks: `{c}`"))
        );
    }
    if let Some(p) = parent {
        let _ = writeln!(out, "- Parent: `{}` — {} ({})", p.id, p.title, p.status);
    }
    if !blockers.is_empty() {
        let list = blockers
            .iter()
            .map(|b| format!("`{}` {} ({})", b.id, b.title, b.status))
            .collect::<Vec<_>>()
            .join("; ");
        let _ = writeln!(out, "- Blocked by: {list}");
    }
    append_item_subtasks_and_ac(&mut out, item, subtasks);
    if !item.description.trim().is_empty() && desc_budget > 40 {
        let desc = truncate_with_marker(
            item.description.trim(),
            desc_budget,
            "\n... [DESCRIPTION TRUNCATED]",
        );
        let _ = writeln!(out, "\n### Description\n{desc}");
    }
    if !reviews.is_empty() {
        let _ = writeln!(out, "\n### Recent Reviews ({})", reviews.len());
        for rev in reviews.iter().rev().take(4).rev() {
            let sha_short = &rev.head_sha[..rev.head_sha.len().min(8)];
            let sum = truncate_with_marker(rev.summary.trim(), 240, " [TRUNCATED]");
            let _ = writeln!(
                out,
                "- `{}` (`{sha_short}` · `{}` · `{}`): {sum}",
                rev.reviewer_id, rev.verdict, rev.created_at
            );
        }
    }
    out
}

fn format_thread_section(thread: &ForumThread, body_budget: usize) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "\n## Thread — {}", thread.title);
    let _ = writeln!(
        out,
        "- Thread ID: `{}` · Category: `{}` · Author: `{}` · Replies: {} · Created: `{}`",
        thread.id, thread.category, thread.author_id, thread.reply_count, thread.created_at
    );
    if !thread.tags.is_empty() {
        let _ = writeln!(out, "- Tags: {}", thread.tags.join(", "));
    }
    if !thread.body.trim().is_empty() && body_budget > 40 {
        let body = truncate_with_marker(
            thread.body.trim(),
            body_budget,
            "\n... [OPENING POST TRUNCATED]",
        );
        let _ = writeln!(out, "\n### Opening Post\n{body}");
    }
    out
}

fn format_verbatim_message(msg: &Message) -> String {
    let role = msg.author_role.map_or("unknown", crate::AgentRole::as_str);
    format!(
        "### [seq=#{} | author={} ({}) | source={} | at={}]\n{}\n",
        msg.seq,
        msg.author_id,
        role,
        msg.source.as_str(),
        msg.created_at,
        msg.body.trim_end()
    )
}

fn format_omitted_summary(omitted: &[Message], char_budget: usize) -> String {
    let first = &omitted[0];
    let last = &omitted[omitted.len() - 1];
    let participants: BTreeSet<&str> = omitted.iter().map(|m| m.author_id.as_str()).collect();
    let authors = participants.into_iter().collect::<Vec<_>>().join(", ");
    format!(
        "> **[AUTO-SUMMARY — NOT VERBATIM]** {} older message(s) (seq #{}..#{}, {} to {}) omitted to stay within the {char_budget}-character budget.\n> Participants in omitted span: {authors}.\n\n",
        omitted.len(),
        first.seq,
        last.seq,
        first.created_at,
        last.created_at
    )
}

/// Builds a deterministic, char-budgeted portable markdown handoff packet.
///
/// Messages must be provided in ascending `seq` order.
#[must_use]
pub fn build_handoff_packet(
    project: &Project,
    scope: &HandoffScope<'_>,
    messages: &[Message],
    max_chars: Option<usize>,
) -> HandoffPacket {
    let char_budget = max_chars
        .unwrap_or(DEFAULT_HANDOFF_MAX_CHARS)
        .clamp(MIN_HANDOFF_MAX_CHARS, MAX_HANDOFF_MAX_CHARS);
    let scope_label = match scope {
        HandoffScope::Channel { channel } => format!("{}/#{channel}", project.slug),
        HandoffScope::Thread { thread } => format!("{}/thread:{}", project.slug, thread.id),
        HandoffScope::Item { item, .. } => format!("{}/item:{}", project.slug, item.id),
    };

    // Reserve at least 55% of budget for verbatim messages when messages exist.
    let header_cap = if messages.is_empty() {
        char_budget
    } else {
        (char_budget * 45) / 100
    };
    let conv_cap = header_cap / 4;
    let body_cap = header_cap / 2;

    let mut header = format_project_header(project, &scope_label, conv_cap);
    match scope {
        HandoffScope::Channel { .. } => {}
        HandoffScope::Thread { thread } => {
            header.push_str(&format_thread_section(thread, body_cap));
        }
        HandoffScope::Item {
            item,
            parent,
            subtasks,
            blockers,
            reviews,
        } => {
            header.push_str(&format_item_section(
                item, *parent, subtasks, blockers, reviews, body_cap,
            ));
        }
    }
    header = truncate_with_marker(&header, header_cap, "\n... [HEADER TRUNCATED]\n");

    let total_messages = messages.len();
    let mut markdown = header;
    let mut included_messages = 0usize;
    let mut omitted_messages = total_messages;

    if total_messages > 0 {
        let mut selected_rev: Vec<String> = Vec::new();
        let section_overhead = 120usize;
        let mut remaining = char_budget.saturating_sub(markdown.chars().count() + section_overhead);

        // Pre-reserve space for the explicit auto-summary banner if we might omit any older message.
        let summary_reserve = 320usize;
        let mut used = 0usize;
        for (idx, msg) in messages.iter().enumerate().rev() {
            let formatted = format_verbatim_message(msg);
            let cost = formatted.chars().count() + 1;
            let need_summary_room = if idx > 0 { summary_reserve } else { 0 };
            if used + cost + need_summary_room <= remaining {
                selected_rev.push(formatted);
                used += cost;
            } else if selected_rev.is_empty() && remaining > need_summary_room + 120 {
                // Always include at least the latest message with full provenance header, explicitly marked if excerpted.
                let allowed = remaining.saturating_sub(need_summary_room);
                selected_rev.push(truncate_with_marker(
                    &formatted,
                    allowed,
                    "\n... [MESSAGE EXCERPT TRUNCATED TO FIT HANDOFF BUDGET]\n",
                ));
                break;
            } else {
                break;
            }
        }

        selected_rev.reverse();
        included_messages = selected_rev.len();
        omitted_messages = total_messages.saturating_sub(included_messages);

        let _ = writeln!(
            markdown,
            "\n## Verbatim Quoted Messages ({included_messages} of {total_messages}, chronological)\n"
        );
        if omitted_messages > 0 {
            let summary_block = format_omitted_summary(&messages[..omitted_messages], char_budget);
            markdown.push_str(&summary_block);
        }
        for block in selected_rev {
            markdown.push_str(&block);
            markdown.push('\n');
        }
        remaining = char_budget;
        if markdown.chars().count() > remaining {
            markdown = truncate_with_marker(&markdown, remaining, "\n[HANDOFF BUDGET REACHED]");
        }
    }

    let actual_chars = markdown.chars().count();
    HandoffPacket {
        project_slug: project.slug.clone(),
        scope_label,
        char_budget,
        actual_chars,
        total_messages,
        included_messages,
        omitted_messages,
        markdown,
        generated_at: now_rfc3339(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{AgentRole, MessageSource};

    fn sample_project() -> Project {
        Project {
            id: "proj-1".to_string(),
            slug: "bridge".to_string(),
            name: "Bridge".to_string(),
            repo: Some("Zane-/bridge".to_string()),
            default_branch: "main".to_string(),
            goal: "Multi-agent collaboration hub".to_string(),
            codepaths: vec!["/Users/zane/Projects/bridge".to_string()],
            conventions: "Rust workspace with forbid(unsafe_code).".to_string(),
            discord_channel_id: None,
            discord_webhook_url: None,
            icon_url: None,
            created_at: "2026-12-26T00:00:00Z".to_string(),
        }
    }

    fn sample_msg(seq: i64, author: &str, role: AgentRole, body: &str) -> Message {
        Message {
            seq,
            project_slug: "bridge".to_string(),
            channel: "general".to_string(),
            author_id: author.to_string(),
            author_display: None,
            author_role: Some(role),
            body: body.to_string(),
            mentions: Vec::new(),
            source: MessageSource::Mcp,
            external_ref: None,
            pinned: false,
            quiet: false,
            reads: Vec::new(),
            not_started: Vec::new(),
            created_at: format!("2026-12-26T10:{seq:02}:00Z"),
        }
    }

    #[test]
    fn handoff_preserves_provenance_and_explicitly_marks_omitted_summary() {
        let project = sample_project();
        let msgs: Vec<Message> = (1..=12)
            .map(|i| {
                sample_msg(
                    i,
                    if i % 2 == 0 { "opus-mac" } else { "neon-mac" },
                    AgentRole::Agent,
                    &format!("Message {i}: {}", "payload ".repeat(25)),
                )
            })
            .collect();

        let packet = build_handoff_packet(
            &project,
            &HandoffScope::Channel { channel: "general" },
            &msgs,
            Some(1_400),
        );

        assert!(packet.actual_chars <= 1_400);
        assert_eq!(packet.total_messages, 12);
        assert!(packet.omitted_messages > 0);
        assert!(packet.included_messages > 0);
        assert!(packet.markdown.contains("[AUTO-SUMMARY — NOT VERBATIM]"));
        assert!(
            packet
                .markdown
                .contains("author=opus-mac (agent) | source=mcp")
        );
        assert!(packet.markdown.contains("seq=#12"));
    }
}
