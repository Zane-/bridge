//! Formatting, truncation, and echo-loop detection helpers for the Discord bridge.

use std::cmp::Ordering;

use collab_core::{ForumThread, Message, ReviewRecord, ReviewVerdict};

use crate::github::parse::short_sha;

/// Maximum Unicode character length accepted by Discord channel messages.
pub const DISCORD_MAX_CONTENT_LEN: usize = 2_000;

/// Prefix shared by outbound review banners posted by Collab.
const REVIEW_BANNER_PREFIX: &str = "**[CROSS-REVIEW: ";

/// Prefix shared by outbound new-forum-thread announcements posted by Collab.
const FORUM_THREAD_PREFIX: &str = "**[Forum · #";

/// Truncates `content` to at most `max_chars` Unicode scalar values, appending
/// `"..."` when truncation occurs.
#[must_use]
pub fn truncate_discord_content(content: &str, max_chars: usize) -> String {
    if content.chars().count() <= max_chars {
        return content.to_string();
    }
    if max_chars <= 3 {
        return content.chars().take(max_chars).collect();
    }
    let prefix: String = content.chars().take(max_chars - 3).collect();
    format!("{prefix}...")
}

/// Formats a Collab board [`Message`] for outbound mirroring to Discord.
///
/// Format: `**[author_id · #channel]** body`, truncated to 2000 characters.
#[must_use]
pub fn format_message_for_discord(msg: &Message) -> String {
    let raw = format!("**[{} · #{}]** {}", msg.author_id, msg.channel, msg.body);
    truncate_discord_content(&raw, DISCORD_MAX_CONTENT_LEN)
}

/// Formats a Collab [`ReviewRecord`] into a concise Discord verdict banner.
///
/// Format: `**[CROSS-REVIEW: APPROVED/CHANGES REQUESTED]** <item_id> @ <short-sha> by <reviewer_id> — <summary>`
#[must_use]
pub fn format_review_for_discord(rev: &ReviewRecord) -> String {
    let verdict = match rev.verdict {
        ReviewVerdict::Approved => "APPROVED",
        ReviewVerdict::ChangesRequested => "CHANGES REQUESTED",
        ReviewVerdict::Commented => "COMMENTED",
    };
    let head = short_sha(&rev.head_sha);
    let summary = rev.summary.trim();
    let raw = if summary.is_empty() {
        format!(
            "{REVIEW_BANNER_PREFIX}{verdict}]** {} @ {head} by {}",
            rev.item_id, rev.reviewer_id
        )
    } else {
        format!(
            "{REVIEW_BANNER_PREFIX}{verdict}]** {} @ {head} by {} — {summary}",
            rev.item_id, rev.reviewer_id
        )
    };
    truncate_discord_content(&raw, DISCORD_MAX_CONTENT_LEN)
}

/// Formats a newly created [`ForumThread`] for outbound mirroring to Discord.
///
/// Format: `**[Forum · #<category>] New thread by <author_id>:** <title>\n<body>`,
/// truncated safely to 2000 Unicode characters.
#[must_use]
pub fn format_thread_for_discord(thread: &ForumThread) -> String {
    let raw = if thread.body.trim().is_empty() {
        format!(
            "{FORUM_THREAD_PREFIX}{}] New thread by {}:** {}",
            thread.category, thread.author_id, thread.title
        )
    } else {
        format!(
            "{FORUM_THREAD_PREFIX}{}] New thread by {}:** {}\n{}",
            thread.category, thread.author_id, thread.title, thread.body
        )
    };
    truncate_discord_content(&raw, DISCORD_MAX_CONTENT_LEN)
}

/// Returns `true` when `content` carries Collab's own outbound mirror marker prefix,
/// preventing inbound polling from re-ingesting mirrored messages across restarts.
#[must_use]
pub fn is_collab_mirror_message(content: &str) -> bool {
    let trimmed = content.trim_start();
    if trimmed.starts_with(REVIEW_BANNER_PREFIX) || trimmed.starts_with(FORUM_THREAD_PREFIX) {
        return true;
    }
    if let Some(rest) = trimmed.strip_prefix("**[")
        && let Some((header, _)) = rest.split_once("]**")
        && !header.contains('\n')
        && header.contains(" · #")
    {
        return true;
    }
    false
}

/// Compares two Discord snowflake IDs chronologically (numerically when both parse as `u128`).
#[must_use]
pub(super) fn compare_snowflake_ids(left: &str, right: &str) -> Ordering {
    match (left.parse::<u128>(), right.parse::<u128>()) {
        (Ok(a), Ok(b)) => a.cmp(&b),
        _ => left.cmp(right),
    }
}
