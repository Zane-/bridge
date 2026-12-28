//! External bridges (GitHub PR/review sync and Discord bidirectional mirror) for Bridge.

pub mod discord;
pub mod github;

pub use discord::{
    DEFAULT_BRIDGE_AVATAR_URL, DISCORD_API_BASE, DISCORD_MAX_CONTENT_LEN, DISCORD_MAX_USERNAME_LEN,
    DiscordBridge, DiscordPollReport, format_message_for_discord, format_review_for_discord,
    format_thread_for_discord, format_webhook_message_content, format_webhook_review_content,
    format_webhook_thread_content, format_webhook_username, is_bridge_mirror_message,
    truncate_discord_content,
};
pub use github::{
    CommandOutput, CommandRunner, CreatedPr, GitBranchCreate, GitBranchPush, GitHubBridge,
    ParsedCrossReview, PrDiff, PrMergeState, SyncReport, SystemGhRunner, detect_author_model,
    extract_task_refs, format_cross_review_comment, is_full_sha, normalize_reviewer_identity,
    parse_cross_review_comment, summarize_checks_status, validate_safe_branch_name,
};
