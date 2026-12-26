//! Inbound Discord channel polling, per-channel cursor tracking, and deduplicated ingestion.

use std::collections::BTreeMap;
use std::time::Duration;

use bridge_core::{BridgeResult, MessageSource, PostMessage, extract_mentions};
use tokio::sync::watch;
use tracing::{debug, warn};

use super::format::{compare_snowflake_ids, is_bridge_mirror_message};
use super::http::{DiscordMessage, fetch_channel_messages};
use super::{DEFAULT_FALLBACK_PROJECT, DiscordBridge, DiscordPollReport};

#[derive(Debug, Default)]
pub(super) struct InboundCursor {
    seeded: bool,
    last_message_id: Option<String>,
}

impl DiscordBridge {
    /// Executes one inbound polling cycle across every project's configured
    /// `discord_channel_id` plus the global fallback channel (when set and distinct).
    ///
    /// Each channel maintains its own snowflake cursor; on a channel's first poll the
    /// cursor is seeded without replaying history, and subsequent polls ingest human
    /// messages directly into the matching project's inbound channel (`"general"`).
    ///
    /// # Errors
    /// Returns [`bridge_core::BridgeError::Connector`] on Discord HTTP/JSON failures or storage errors.
    pub async fn poll_once(&self) -> BridgeResult<DiscordPollReport> {
        let targets = self.resolve_poll_targets().await?;
        if targets.is_empty() {
            return Ok(DiscordPollReport::default());
        }

        let mut cursors = self.cursors.lock().await;
        let mut report = DiscordPollReport::default();
        let mut any_seeded = false;
        let mut any_polled = false;

        for (channel_id, project_slug) in targets {
            let cursor = cursors.entry(channel_id.clone()).or_default();
            let after = cursor
                .seeded
                .then_some(cursor.last_message_id.as_deref())
                .flatten();
            let messages = fetch_channel_messages(
                &self.client,
                &self.api_base,
                &channel_id,
                &self.bot_token,
                after,
            )
            .await?;

            if !cursor.seeded {
                cursor.seeded = true;
                any_seeded = true;
                if let Some(latest) = messages.last() {
                    cursor.last_message_id = Some(latest.id.clone());
                    advance_cursor(&mut report.last_message_id, &latest.id);
                }
                report.fetched += messages.len();
                report.skipped += messages.len();
                continue;
            }

            any_polled = true;
            report.fetched += messages.len();
            for msg in messages {
                let msg_id = msg.id.clone();
                if self.ingest_discord_message(&project_slug, msg).await? {
                    report.ingested += 1;
                } else {
                    report.skipped += 1;
                }
                advance_cursor(&mut cursor.last_message_id, &msg_id);
                advance_cursor(&mut report.last_message_id, &msg_id);
            }
        }

        report.seeded = any_seeded && !any_polled;
        Ok(report)
    }

    /// Runs the inbound polling loop continuously every `poll_interval_secs` seconds.
    ///
    /// # Errors
    /// Returns [`bridge_core::BridgeError::Connector`] only on unrecoverable setup errors.
    pub async fn run_inbound(&self) -> BridgeResult<()> {
        let (_tx, rx) = watch::channel(false);
        self.run_inbound_until(rx).await
    }

    /// Like [`Self::run_inbound`], stopping gracefully when `shutdown` becomes `true`.
    ///
    /// # Errors
    /// Returns [`bridge_core::BridgeError::Connector`] only on unrecoverable setup errors.
    pub async fn run_inbound_until(&self, mut shutdown: watch::Receiver<bool>) -> BridgeResult<()> {
        let cadence = Duration::from_secs(self.poll_interval_secs.max(1));
        let mut ticker = tokio::time::interval(cadence);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        return Ok(());
                    }
                }
                _ = ticker.tick() => {
                    match self.poll_once().await {
                        Ok(report) => debug!(
                            seeded = report.seeded,
                            ingested = report.ingested,
                            skipped = report.skipped,
                            "discord inbound poll complete"
                        ),
                        Err(err) => warn!(error = %err, "discord inbound poll failed"),
                    }
                }
            }
        }
    }

    async fn resolve_poll_targets(&self) -> BridgeResult<BTreeMap<String, String>> {
        let projects = self.store.list_projects().await?;
        let mut targets = BTreeMap::new();
        for project in &projects {
            if let Some(ch) = project
                .discord_channel_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                targets
                    .entry(ch.to_string())
                    .or_insert_with(|| project.slug.clone());
            }
        }

        if !self.channel_id.is_empty() && !targets.contains_key(&self.channel_id) {
            let fallback_slug = if let Some(ref slug) = self.default_project {
                slug.clone()
            } else {
                projects
                    .first()
                    .map_or_else(|| DEFAULT_FALLBACK_PROJECT.to_string(), |p| p.slug.clone())
            };
            targets.insert(self.channel_id.clone(), fallback_slug);
        }

        Ok(targets)
    }

    async fn ingest_discord_message(
        &self,
        project_slug: &str,
        msg: DiscordMessage,
    ) -> BridgeResult<bool> {
        let external_ref = format!("discord:{}", msg.id);
        let is_bot_or_webhook = msg.author.bot
            || msg
                .webhook_id
                .as_deref()
                .is_some_and(|id| !id.trim().is_empty());
        let skip = msg.content.trim().is_empty()
            || is_bot_or_webhook
            || self.is_sent_id(&msg.id)
            || self
                .bot_user_id
                .as_deref()
                .is_some_and(|bot_id| bot_id == msg.author.id)
            || is_bridge_mirror_message(&msg.content)
            || self
                .store
                .message_exists_by_external_ref(MessageSource::Discord, &external_ref)
                .await?;
        if skip {
            return Ok(false);
        }

        let author_id = if !msg.author.username.trim().is_empty() {
            msg.author.username.trim().to_string()
        } else if !msg.author.id.trim().is_empty() {
            msg.author.id.trim().to_string()
        } else {
            "discord-user".to_string()
        };
        let author_display = msg
            .author
            .global_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| Some(author_id.clone()));

        let mentions = extract_mentions(&msg.content);
        self.store
            .post_message(PostMessage {
                project_slug: project_slug.to_string(),
                channel: self.inbound_channel.clone(),
                author_id,
                author_display,
                author_role: None,
                body: msg.content,
                mentions,
                source: MessageSource::Discord,
                external_ref: Some(external_ref),
            })
            .await?;

        Ok(true)
    }
}

fn advance_cursor(current: &mut Option<String>, candidate: &str) {
    let should_replace = match current.as_deref() {
        None => true,
        Some(existing) => compare_snowflake_ids(candidate, existing).is_gt(),
    };
    if should_replace {
        *current = Some(candidate.to_string());
    }
}
