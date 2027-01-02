//! Bidirectional Discord channel bridge (outbound event mirror + inbound REST poller).

mod format;
mod http;
mod inbound;
mod webhook;

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use bridge_core::{
    BridgeError, BridgeResult, BridgeStore, HubEvent, MessageSource, SENDTO_EXTERNAL_REF_PREFIX,
    SUBAGENT_CHANNEL_PREFIX,
};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex as AsyncMutex, broadcast, watch};
use tracing::warn;

pub use self::format::{
    DEFAULT_BRIDGE_AVATAR_URL, DISCORD_MAX_CONTENT_LEN, DISCORD_MAX_USERNAME_LEN,
    format_message_for_discord, format_review_for_discord, format_thread_for_discord,
    format_webhook_message_content, format_webhook_review_content, format_webhook_thread_content,
    format_webhook_username, is_bridge_mirror_message, truncate_discord_content,
};
use self::http::{SentIdTracker, post_channel_message};
use self::inbound::InboundCursor;
use self::webhook::{CachedChannelWebhook, WebhookPayload};

/// Default Discord REST API v10 base URL.
pub const DISCORD_API_BASE: &str = "https://discord.com/api/v10";

const DEFAULT_INBOUND_CHANNEL: &str = "general";
const DEFAULT_FALLBACK_PROJECT: &str = "default";

/// Summary of a single [`DiscordBridge::poll_once`] execution across all configured channels.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscordPollReport {
    /// `true` when this poll only seeded initial channel cursors without replaying history.
    pub seeded: bool,
    /// Total number of messages returned by Discord across polled channels.
    pub fetched: usize,
    /// Total number of new messages ingested into Bridge.
    pub ingested: usize,
    /// Total number of fetched messages skipped (self-mirror, duplicate, or empty).
    pub skipped: usize,
    /// Latest Discord snowflake cursor observed during this poll.
    pub last_message_id: Option<String>,
}

/// Bidirectional Discord REST bridge supporting per-project channels, webhook personas, and a global fallback channel.
pub struct DiscordBridge {
    store: Arc<dyn BridgeStore>,
    channel_id: String,
    bot_token: String,
    api_base: String,
    poll_interval_secs: u64,
    default_project: Option<String>,
    inbound_channel: String,
    bot_user_id: Option<String>,
    allow_loopback_webhooks: bool,
    client: Client,
    cursors: AsyncMutex<BTreeMap<String, InboundCursor>>,
    channel_webhooks: AsyncMutex<BTreeMap<String, CachedChannelWebhook>>,
    sent_ids: StdMutex<SentIdTracker>,
    mirrored_threads: StdMutex<HashSet<String>>,
}

impl fmt::Debug for DiscordBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DiscordBridge")
            .field("channel_id", &self.channel_id)
            .field("bot_token", &"[REDACTED]")
            .field("api_base", &self.api_base)
            .field("poll_interval_secs", &self.poll_interval_secs)
            .field("default_project", &self.default_project)
            .field("inbound_channel", &self.inbound_channel)
            .field("bot_user_id", &self.bot_user_id)
            .finish_non_exhaustive()
    }
}

impl DiscordBridge {
    /// Creates a new [`DiscordBridge`].
    ///
    /// `channel_id` acts as the global fallback channel when a project does not specify
    /// `discord_channel_id` (pass `""` to mirror only projects with an explicit channel).
    /// When `api_base` is `None`, defaults to [`DISCORD_API_BASE`].
    #[must_use]
    pub fn new(
        store: Arc<dyn BridgeStore>,
        channel_id: String,
        bot_token: String,
        api_base: Option<String>,
        poll_interval_secs: u64,
    ) -> Self {
        let resolved_base = api_base
            .map(trim_owned)
            .filter(|s| !s.is_empty())
            .map_or_else(
                || DISCORD_API_BASE.to_string(),
                |base| base.trim_end_matches('/').to_string(),
            );

        let client = Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_default();

        Self {
            store,
            channel_id: trim_owned(channel_id),
            bot_token: trim_owned(bot_token),
            api_base: resolved_base,
            poll_interval_secs,
            default_project: None,
            inbound_channel: DEFAULT_INBOUND_CHANNEL.to_string(),
            bot_user_id: None,
            allow_loopback_webhooks: false,
            client,
            cursors: AsyncMutex::new(BTreeMap::new()),
            channel_webhooks: AsyncMutex::new(BTreeMap::new()),
            sent_ids: StdMutex::new(SentIdTracker::default()),
            mirrored_threads: StdMutex::new(HashSet::new()),
        }
    }

    /// Pins the fallback Bridge project slug used for inbound messages on the global channel.
    #[must_use]
    pub fn with_default_project(mut self, project_slug: impl Into<String>) -> Self {
        let slug = trim_owned(project_slug.into());
        if !slug.is_empty() {
            self.default_project = Some(slug);
        }
        self
    }

    /// Overrides the target Bridge channel name for inbound messages (default `"general"`).
    #[must_use]
    pub fn with_inbound_channel(mut self, channel: impl Into<String>) -> Self {
        let ch = trim_owned(channel.into());
        if !ch.is_empty() {
            self.inbound_channel = ch;
        }
        self
    }

    /// Configures the Discord bot's own user ID so inbound polling always skips it.
    #[must_use]
    pub fn with_bot_user_id(mut self, user_id: impl Into<String>) -> Self {
        let id = trim_owned(user_id.into());
        if !id.is_empty() {
            self.bot_user_id = Some(id);
        }
        self
    }

    /// Opt-in test/mock hook allowing explicit `discord_webhook_url` targets on loopback hosts
    /// (`127.0.0.1`, `localhost`, `[::1]`). Never enabled in production.
    #[must_use]
    pub fn with_allow_loopback_webhooks(mut self, allow: bool) -> Self {
        self.allow_loopback_webhooks = allow;
        self
    }

    /// Returns the configured global fallback Discord channel ID.
    #[must_use]
    pub fn channel_id(&self) -> &str {
        &self.channel_id
    }

    /// Returns the configured Discord API base URL.
    #[must_use]
    pub fn api_base(&self) -> &str {
        &self.api_base
    }

    /// Processes a single [`HubEvent`] for outbound Discord mirroring.
    ///
    /// Routes to the event project's `discord_channel_id` when configured, falling back to
    /// the global `channel_id` (or skipping cleanly with `Ok(None)` when neither is set).
    /// Mirrors non-Discord `MessagePosted`, Bridge-authored `ReviewSubmitted` (skipping
    /// GitHub-imported backfill reviews), and newly created `ThreadUpdated` (`reply_count == 0`,
    /// mirrored at most once per thread ID).
    ///
    /// # Errors
    /// Returns [`BridgeError::Connector`] if posting to Discord fails after retries, or any
    /// underlying storage error while resolving the target project.
    #[allow(clippy::too_many_lines)] // exhaustive HubEvent match; the tail is one no-op arm
    pub async fn handle_hub_event(&self, event: &HubEvent) -> BridgeResult<Option<String>> {
        match event {
            HubEvent::MessagePosted(msg) => {
                if msg.source == MessageSource::Discord
                    || msg.channel.starts_with(SUBAGENT_CHANNEL_PREFIX)
                    || msg
                        .external_ref
                        .as_deref()
                        .is_some_and(|r| r.starts_with(SENDTO_EXTERNAL_REF_PREFIX))
                {
                    return Ok(None);
                }
                let Some(target) = self
                    .resolve_outbound_target(Some(&msg.project_slug))
                    .await?
                else {
                    return Ok(None);
                };
                let (username, avatar_url) = self
                    .resolve_persona(
                        &msg.author_id,
                        msg.author_display.as_deref(),
                        Some(&msg.channel),
                    )
                    .await;
                let payload = WebhookPayload {
                    content: format_webhook_message_content(msg),
                    username,
                    avatar_url,
                };
                let bot_content = format_message_for_discord(msg);
                let id = self
                    .send_outbound_with_persona(&target, &payload, &bot_content)
                    .await?;
                Ok(Some(id))
            }
            HubEvent::ReviewSubmitted(rev) => {
                // Skip GitHub-imported reviews (backfill/sync) so syncing existing PR comments
                // and reviews never spams Discord channels.
                if rev.from_github_sync
                    || rev
                        .github_comment_url
                        .as_deref()
                        .is_some_and(|url| !url.trim().is_empty())
                {
                    return Ok(None);
                }
                let project_slug = self
                    .store
                    .get_item(&rev.item_id)
                    .await?
                    .map(|item| item.project_slug);
                let Some(target) = self
                    .resolve_outbound_target(project_slug.as_deref())
                    .await?
                else {
                    return Ok(None);
                };
                let (username, avatar_url) = self
                    .resolve_persona(&rev.reviewer_id, None, Some("reviews"))
                    .await;
                let payload = WebhookPayload {
                    content: format_webhook_review_content(rev),
                    username,
                    avatar_url,
                };
                let bot_content = format_review_for_discord(rev);
                let id = self
                    .send_outbound_with_persona(&target, &payload, &bot_content)
                    .await?;
                Ok(Some(id))
            }
            HubEvent::ThreadUpdated(thread) => {
                if thread.reply_count != 0
                    || thread.archived_at.is_some()
                    || self.is_thread_mirrored(&thread.id)
                {
                    return Ok(None);
                }
                let Some(target) = self
                    .resolve_outbound_target(Some(&thread.project_slug))
                    .await?
                else {
                    return Ok(None);
                };
                let (username, avatar_url) = self
                    .resolve_persona(&thread.author_id, None, Some("thread:forum"))
                    .await;
                let payload = WebhookPayload {
                    content: format_webhook_thread_content(thread),
                    username,
                    avatar_url,
                };
                let bot_content = format_thread_for_discord(thread);
                let id = self
                    .send_outbound_with_persona(&target, &payload, &bot_content)
                    .await?;
                self.record_mirrored_thread(&thread.id);
                Ok(Some(id))
            }
            HubEvent::MessageUpdated(_)
            | HubEvent::ItemDeleted { .. }
            | HubEvent::ThreadDeleted { .. }
            | HubEvent::ItemUpdated(_)
            | HubEvent::LockChanged { .. }
            | HubEvent::AgentUpdated(_)
            | HubEvent::TypingUpdated { .. }
            | HubEvent::SessionUpdated(_)
            | HubEvent::ApprovalUpdated(_)
            | HubEvent::RunUpdated(_)
            | HubEvent::RunEvent { .. }
            | HubEvent::MilestoneUpdated(_)
            | HubEvent::MilestoneDeleted { .. }
            | HubEvent::VerificationUpdated(_)
            | HubEvent::AutopilotUpdated(_)
            | HubEvent::AutopilotDeleted { .. }
            | HubEvent::GoalUpdated { .. }
            | HubEvent::GoalDeleted { .. }
            | HubEvent::GoalEvidenceRecorded { .. }
            | HubEvent::GoalEvent { .. }
            | HubEvent::DispatchControlUpdated(_)
            | HubEvent::UserProfileUpdated(_)
            | HubEvent::ProjectUpdated(_)
            | HubEvent::CallUpdated(_)
            | HubEvent::ProposalUpdated(_)
            | HubEvent::BuildLeasesUpdated(_)
            | HubEvent::SubagentUpdated(_)
            | HubEvent::PrChecksChanged { .. }
            | HubEvent::MemoryUpdated { .. }
            | HubEvent::MemoryDeleted { .. }
            | HubEvent::FlowUpdated(_)
            | HubEvent::FlowDeleted { .. }
            | HubEvent::FlowDraftUpdated(_)
            | HubEvent::FlowRunUpdated(_)
            | HubEvent::FlowStepEventRecorded { .. }
            | HubEvent::FlowBlockUpdated { .. }
            | HubEvent::FlowStepTraceAppended { .. }
            | HubEvent::FlowFixProposalUpdated(_) => Ok(None),
        }
    }

    /// Posts `content` (truncated to 2000 chars) to the global default channel.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] if `channel_id` is empty, or
    /// [`BridgeError::Connector`] on HTTP/rate-limit failure.
    pub async fn send_channel_message(&self, content: &str) -> BridgeResult<String> {
        self.send_channel_message_to(&self.channel_id, content)
            .await
    }

    /// Posts `content` (truncated to 2000 chars) to an explicit Discord `channel_id`,
    /// honoring HTTP `429` `retry_after`.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] if `channel_id` is empty, or
    /// [`BridgeError::Connector`] on HTTP/rate-limit failure.
    pub async fn send_channel_message_to(
        &self,
        channel_id: &str,
        content: &str,
    ) -> BridgeResult<String> {
        let target = channel_id.trim();
        if target.is_empty() {
            return Err(BridgeError::InvalidInput(
                "discord channel_id must not be empty".to_string(),
            ));
        }

        let truncated = truncate_discord_content(content, DISCORD_MAX_CONTENT_LEN);
        let id = post_channel_message(
            &self.client,
            &self.api_base,
            target,
            &self.bot_token,
            &truncated,
        )
        .await?;
        self.record_sent_id(&id);
        Ok(id)
    }

    /// Subscribes to [`BridgeStore::subscribe`] and mirrors outbound events until closed.
    ///
    /// # Errors
    /// Returns [`BridgeError::Connector`] only on unrecoverable setup errors.
    pub async fn run_outbound(&self) -> BridgeResult<()> {
        let (_tx, rx) = watch::channel(false);
        self.run_outbound_until(rx).await
    }

    /// Like [`Self::run_outbound`], stopping gracefully when `shutdown` becomes `true`.
    ///
    /// # Errors
    /// Returns [`BridgeError::Connector`] only on unrecoverable setup errors.
    pub async fn run_outbound_until(
        &self,
        mut shutdown: watch::Receiver<bool>,
    ) -> BridgeResult<()> {
        let mut rx = self.store.subscribe();

        loop {
            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        return Ok(());
                    }
                }
                recv = rx.recv() => {
                    match recv {
                        Ok(event) => {
                            if let Err(err) = self.handle_hub_event(&event).await {
                                warn!(event = event.event_name(), error = %err, "discord outbound mirror failed");
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            warn!(skipped, "discord outbound mirror lagged behind hub events");
                        }
                        Err(broadcast::error::RecvError::Closed) => return Ok(()),
                    }
                }
            }
        }
    }

    pub(super) fn record_sent_id(&self, id: &str) {
        if let Ok(mut guard) = self.sent_ids.lock() {
            guard.record(id.to_string());
        }
    }

    fn is_sent_id(&self, id: &str) -> bool {
        self.sent_ids.lock().is_ok_and(|guard| guard.contains(id))
    }

    fn record_mirrored_thread(&self, thread_id: &str) {
        if let Ok(mut guard) = self.mirrored_threads.lock() {
            guard.insert(thread_id.to_string());
        }
    }

    fn is_thread_mirrored(&self, thread_id: &str) -> bool {
        self.mirrored_threads
            .lock()
            .is_ok_and(|guard| guard.contains(thread_id))
    }
}

fn trim_owned(mut value: String) -> String {
    let trimmed = value.trim();
    if trimmed.len() == value.len() {
        value
    } else {
        let owned = trimmed.to_string();
        value.clear();
        owned
    }
}
