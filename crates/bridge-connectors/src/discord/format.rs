//! Formatting, truncation, and echo-loop detection helpers for the Discord bridge.

use std::cmp::Ordering;

use bridge_core::{ForumThread, Message, MessageSource, ReviewRecord, ReviewVerdict};

use crate::github::parse::short_sha;

/// Maximum Unicode character length accepted by Discord channel messages.
pub const DISCORD_MAX_CONTENT_LEN: usize = 2_000;

/// Maximum Unicode character length accepted by Discord webhook usernames.
pub const DISCORD_MAX_USERNAME_LEN: usize = 80;

/// Default avatar URL used for Discord webhook personas when an agent has no custom `avatar_url`.
pub const DEFAULT_BRIDGE_AVATAR_URL: &str =
    "https://raw.githubusercontent.com/Zane-/bridge/main/assets/avatars/bridge.png";

/// Prefix shared by outbound review banners posted by Bridge.
const REVIEW_BANNER_PREFIX: &str = "**[CROSS-REVIEW: ";

/// Prefix shared by outbound new-forum-thread announcements posted by Bridge.
const FORUM_THREAD_PREFIX: &str = "**[Forum · #";

/// Marks posts of a session that the dispatcher started.
const DISPATCHED_PREFIX: &str = "*(dispatched session)* ";

fn dispatched_prefix(msg: &Message) -> &'static str {
    if msg.source == MessageSource::Dispatched {
        DISPATCHED_PREFIX
    } else {
        ""
    }
}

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

/// Formats a Bridge board [`Message`] for outbound mirroring to Discord.
///
/// Format: `**[author_id · #channel]** body`, truncated to 2000 characters.
#[must_use]
pub fn format_message_for_discord(msg: &Message) -> String {
    let raw = format!(
        "**[{} · #{}]** {}{}",
        msg.author_id,
        msg.channel,
        dispatched_prefix(msg),
        msg.body
    );
    truncate_discord_content(&raw, DISCORD_MAX_CONTENT_LEN)
}

/// Formats a Bridge [`ReviewRecord`] into a concise Discord verdict banner.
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

/// Minimum Discord webhook username length.
const DISCORD_MIN_USERNAME_LEN: usize = 2;

const FORBIDDEN_USERNAME_SUBSTRINGS: [&str; 2] = ["discord", "clyde"];
const RESERVED_EXACT_USERNAMES: [&str; 2] = ["everyone", "here"];

fn strip_ascii_case_insensitive(input: &str, needle_lower: &str) -> String {
    let mut current = input.to_string();
    loop {
        let lower = current.to_ascii_lowercase();
        let Some(pos) = lower.find(needle_lower) else {
            return current;
        };
        let end = pos + needle_lower.len();
        let mut next = String::with_capacity(current.len());
        next.push_str(&current[..pos]);
        next.push_str(&current[end..]);
        current = next;
    }
}

fn sanitize_username_segment(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if matches!(ch, '\r' | '\n' | '\t') {
            cleaned.push(' ');
        } else if !ch.is_control() {
            cleaned.push(ch);
        }
    }

    while cleaned.contains("```") {
        cleaned = cleaned.replace("```", "");
    }
    for forbidden in FORBIDDEN_USERNAME_SUBSTRINGS {
        cleaned = strip_ascii_case_insensitive(&cleaned, forbidden);
    }

    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed
        .trim_end_matches([' ', '#', '·'])
        .trim_start_matches([' ', '·'])
        .trim()
        .to_string()
}

fn is_reserved_exact_username(candidate: &str) -> bool {
    RESERVED_EXACT_USERNAMES
        .iter()
        .any(|reserved| candidate.eq_ignore_ascii_case(reserved))
}

/// Formats a webhook persona `username` with a clean channel suffix for non-`general` channels,
/// sanitized against Discord's forbidden substrings/names/control chars and clamped safely to
/// Discord's 2–80 character limit without exposing raw thread/item UUIDs.
#[must_use]
pub fn format_webhook_username(base_name: &str, channel: Option<&str>) -> String {
    let clean_base = sanitize_username_segment(base_name);
    let name = if clean_base.is_empty() || is_reserved_exact_username(&clean_base) {
        "Bridge".to_string()
    } else {
        clean_base
    };

    let raw = match channel.map(str::trim).filter(|c| !c.is_empty()) {
        None => name,
        Some(ch) if ch.eq_ignore_ascii_case("general") => name,
        Some(ch) if ch.starts_with("thread:") => format!("{name} · Forum"),
        Some(ch) if ch.starts_with("item:") => format!("{name} · Review"),
        Some(ch) => {
            let clean_ch = sanitize_username_segment(ch.trim_start_matches('#'));
            if clean_ch.is_empty() {
                name
            } else {
                format!("{name} · #{clean_ch}")
            }
        }
    };

    let sanitized = sanitize_username_segment(&raw);
    let clamped = truncate_discord_content(&sanitized, DISCORD_MAX_USERNAME_LEN);
    if clamped.chars().count() < DISCORD_MIN_USERNAME_LEN || is_reserved_exact_username(&clamped) {
        "Bridge".to_string()
    } else {
        clamped
    }
}

/// Formats a Bridge board [`Message`] for outbound Discord webhook delivery (omits redundant author prefix).
#[must_use]
pub fn format_webhook_message_content(msg: &Message) -> String {
    let raw = format!("{}{}", dispatched_prefix(msg), msg.body);
    truncate_discord_content(&raw, DISCORD_MAX_CONTENT_LEN)
}

/// Formats a Bridge [`ReviewRecord`] for outbound Discord webhook delivery.
#[must_use]
pub fn format_webhook_review_content(rev: &ReviewRecord) -> String {
    let verdict = match rev.verdict {
        ReviewVerdict::Approved => "APPROVED",
        ReviewVerdict::ChangesRequested => "CHANGES REQUESTED",
        ReviewVerdict::Commented => "COMMENTED",
    };
    let head = short_sha(&rev.head_sha);
    let summary = rev.summary.trim();
    let raw = if summary.is_empty() {
        format!(
            "{REVIEW_BANNER_PREFIX}{verdict}]** {} @ {head}",
            rev.item_id
        )
    } else {
        format!(
            "{REVIEW_BANNER_PREFIX}{verdict}]** {} @ {head} — {summary}",
            rev.item_id
        )
    };
    truncate_discord_content(&raw, DISCORD_MAX_CONTENT_LEN)
}

/// Formats a newly created [`ForumThread`] for outbound Discord webhook delivery.
#[must_use]
pub fn format_webhook_thread_content(thread: &ForumThread) -> String {
    let raw = if thread.body.trim().is_empty() {
        format!(
            "{FORUM_THREAD_PREFIX}{}]** {}",
            thread.category, thread.title
        )
    } else {
        format!(
            "{FORUM_THREAD_PREFIX}{}]** {}\n{}",
            thread.category, thread.title, thread.body
        )
    };
    truncate_discord_content(&raw, DISCORD_MAX_CONTENT_LEN)
}

/// Returns `true` when `content` carries Bridge's own outbound mirror marker prefix,
/// preventing inbound polling from re-ingesting mirrored messages across restarts.
#[must_use]
pub fn is_bridge_mirror_message(content: &str) -> bool {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn message(source: &str) -> Message {
        serde_json::from_value(serde_json::json!({
            "seq": 1,
            "project_slug": "bridge",
            "channel": "general",
            "author_id": "opus-mac",
            "body": "hi",
            "mentions": [],
            "source": source,
            "created_at": "2026-12-26T00:00:00Z",
        }))
        .unwrap()
    }

    #[test]
    fn only_a_dispatched_session_is_marked() {
        assert_eq!(format_webhook_message_content(&message("mcp")), "hi");
        assert_eq!(
            format_webhook_message_content(&message("dispatched")),
            "*(dispatched session)* hi"
        );
        assert_eq!(
            format_message_for_discord(&message("dispatched")),
            "**[opus-mac · #general]** *(dispatched session)* hi"
        );
    }
}
