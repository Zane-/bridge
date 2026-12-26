//! External bridges (GitHub PR/review sync and Discord bidirectional mirror) for Bridge.

pub mod discord;
pub mod github;

pub use discord::{
    DISCORD_API_BASE, DISCORD_MAX_CONTENT_LEN, DiscordBridge, DiscordPollReport,
    format_message_for_discord, format_review_for_discord, format_thread_for_discord,
    is_bridge_mirror_message, truncate_discord_content,
};
pub use github::{
    CommandOutput, CommandRunner, GitHubBridge, ParsedCrossReview, SyncReport, SystemGhRunner,
    detect_author_model, format_cross_review_comment, parse_cross_review_comment,
    summarize_checks_status,
};
