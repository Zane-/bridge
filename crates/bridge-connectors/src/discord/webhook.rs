//! Discord webhook lookup, auto-provisioning, and persona execution with rate-limit retries.

use bridge_core::{BridgeError, BridgeResult, redact_webhook_url, validate_discord_webhook_url};
use reqwest::header::{HeaderMap, HeaderValue, USER_AGENT};
use reqwest::{Client, StatusCode};
use serde::Deserialize;
use tracing::{debug, warn};

use super::DiscordBridge;
use super::format::{DEFAULT_BRIDGE_AVATAR_URL, format_webhook_username};
use super::http::{build_auth_headers, send_with_rate_limit};

/// Canonical webhook name used when Bridge auto-provisions a channel webhook.
pub(crate) const BRIDGE_WEBHOOK_NAME: &str = "Bridge";

pub(super) enum CachedChannelWebhook {
    Ready(String),
    Forbidden,
}

pub(super) struct OutboundTarget {
    pub(super) channel_id: Option<String>,
    pub(super) explicit_webhook_url: Option<String>,
}

/// Outbound persona payload delivered to a Discord webhook endpoint.
#[derive(Debug, Clone)]
pub(super) struct WebhookPayload {
    pub(super) content: String,
    pub(super) username: String,
    pub(super) avatar_url: String,
}

/// Outcome of lazily looking up or provisioning a channel's `"Bridge"` webhook.
pub(super) enum WebhookLookupOutcome {
    /// Full webhook URL ready for execution (never log in plaintext).
    Ready(String),
    /// Bot lacks `Manage Webhooks` (`403 Forbidden`); cache and fall back to bot posts.
    Forbidden,
    /// Temporary error or unsupported endpoint; fall back to bot posts without caching forbidden.
    TransientFallback,
}

/// Failure category when executing a Discord webhook POST.
#[derive(Debug)]
pub(super) enum WebhookExecError {
    /// Webhook was deleted or unauthorized (`401`/`403`/`404`) and should be evicted from cache.
    Invalidated(StatusCode),
    /// Request failed with a redacted error summary.
    Failed(String),
}

#[derive(Debug, Deserialize)]
struct DiscordWebhookRecord {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CreatedMessageId {
    #[serde(default)]
    id: String,
}

fn webhook_url_from_record(api_base: &str, record: &DiscordWebhookRecord) -> Option<String> {
    if let Some(url) = record
        .url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
        && (validate_discord_webhook_url("webhook.url", url).is_ok()
            || url.starts_with(&format!("{api_base}/webhooks/")))
    {
        return Some(url.to_string());
    }
    let id = record.id.trim();
    let token = record
        .token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())?;
    if id.is_empty()
        || !id.bytes().all(|b| b.is_ascii_digit())
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return None;
    }
    Some(format!("{api_base}/webhooks/{id}/{token}"))
}

fn is_loopback_webhook_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.contains('?') || trimmed.contains('#') || trimmed.contains('@') {
        return false;
    }
    let Some(rest) = trimmed
        .get(..7)
        .filter(|s| s.eq_ignore_ascii_case("http://"))
        .map(|s| &trimmed[s.len()..])
    else {
        return false;
    };
    let Some((authority, path)) = rest.split_once('/') else {
        return false;
    };
    let host_ok = authority
        .strip_prefix("127.0.0.1:")
        .or_else(|| authority.strip_prefix("localhost:"))
        .or_else(|| authority.strip_prefix("[::1]:"))
        .is_some_and(|port| !port.is_empty() && port.parse::<u16>().is_ok());
    if !host_ok {
        return false;
    }
    let segments: Vec<&str> = path.split('/').collect();
    matches!(
        segments.as_slice(),
        ["webhooks", id, tok] | ["api", "webhooks", id, tok] | ["api", _, "webhooks", id, tok]
            if !id.is_empty()
                && id.bytes().all(|b| b.is_ascii_digit())
                && !tok.is_empty()
                && tok.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    )
}

/// Looks up an existing `"Bridge"` webhook (with a token) on `channel_id`, or creates one
/// via `POST /channels/{channel_id}/webhooks`. Gracefully degrades on `403` or errors.
pub(super) async fn lookup_or_create_channel_webhook(
    client: &Client,
    api_base: &str,
    channel_id: &str,
    bot_token: &str,
) -> WebhookLookupOutcome {
    let Ok(headers) = build_auth_headers(bot_token) else {
        return WebhookLookupOutcome::TransientFallback;
    };
    let url = format!("{api_base}/channels/{channel_id}/webhooks");

    let list_resp = match send_with_rate_limit(|| {
        let client = client.clone();
        let headers = headers.clone();
        let req_url = url.clone();
        async move { client.get(req_url).headers(headers).send().await }
    })
    .await
    {
        Ok(resp) => resp,
        Err(err) => {
            warn!(channel_id, error = %err, "discord GET webhooks failed; falling back to bot post");
            return WebhookLookupOutcome::TransientFallback;
        }
    };

    let list_status = list_resp.status();
    if list_status == StatusCode::FORBIDDEN {
        debug!(
            channel_id,
            "discord GET webhooks returned 403; caching bot fallback"
        );
        return WebhookLookupOutcome::Forbidden;
    }
    if !list_status.is_success() {
        debug!(channel_id, status = %list_status, "discord GET webhooks non-success; falling back to bot post");
        return WebhookLookupOutcome::TransientFallback;
    }

    if let Ok(webhooks) = list_resp.json::<Vec<DiscordWebhookRecord>>().await {
        for wh in webhooks {
            let matches_name = wh.name.as_deref() == Some(BRIDGE_WEBHOOK_NAME);
            let has_token = wh.token.as_deref().is_some_and(|t| !t.trim().is_empty());
            if matches_name
                && has_token
                && let Some(resolved) = webhook_url_from_record(api_base, &wh)
            {
                debug!(
                    channel_id,
                    webhook = %redact_webhook_url(&resolved),
                    "reusing existing Bridge Discord webhook"
                );
                return WebhookLookupOutcome::Ready(resolved);
            }
        }
    }

    create_channel_webhook(client, api_base, channel_id, &url, &headers).await
}

async fn create_channel_webhook(
    client: &Client,
    api_base: &str,
    channel_id: &str,
    url: &str,
    headers: &HeaderMap,
) -> WebhookLookupOutcome {
    let create_body = serde_json::json!({ "name": BRIDGE_WEBHOOK_NAME });
    let create_resp = match send_with_rate_limit(|| {
        let client = client.clone();
        let headers = headers.clone();
        let req_url = url.to_string();
        let body = create_body.clone();
        async move {
            client
                .post(req_url)
                .headers(headers)
                .json(&body)
                .send()
                .await
        }
    })
    .await
    {
        Ok(resp) => resp,
        Err(err) => {
            warn!(channel_id, error = %err, "discord POST webhooks failed; falling back to bot post");
            return WebhookLookupOutcome::TransientFallback;
        }
    };

    let create_status = create_resp.status();
    if create_status == StatusCode::FORBIDDEN {
        debug!(
            channel_id,
            "discord POST webhooks returned 403; caching bot fallback"
        );
        return WebhookLookupOutcome::Forbidden;
    }
    if !create_status.is_success() {
        warn!(channel_id, status = %create_status, "discord POST webhooks non-success; falling back to bot post");
        return WebhookLookupOutcome::TransientFallback;
    }

    match create_resp.json::<DiscordWebhookRecord>().await {
        Ok(created) => match webhook_url_from_record(api_base, &created) {
            Some(resolved) => {
                debug!(
                    channel_id,
                    webhook = %redact_webhook_url(&resolved),
                    "provisioned Bridge Discord webhook"
                );
                WebhookLookupOutcome::Ready(resolved)
            }
            None => WebhookLookupOutcome::TransientFallback,
        },
        Err(err) => {
            warn!(
                channel_id,
                error = %err.without_url(),
                "failed to parse created Discord webhook JSON"
            );
            WebhookLookupOutcome::TransientFallback
        }
    }
}

/// Executes a Discord webhook with `username` and `avatar_url` persona overrides.
pub(super) async fn execute_webhook(
    client: &Client,
    webhook_url: &str,
    payload: &WebhookPayload,
) -> Result<String, WebhookExecError> {
    let trimmed = webhook_url.trim();
    let exec_url = if trimmed.contains('?') {
        format!("{trimmed}&wait=true")
    } else {
        format!("{trimmed}?wait=true")
    };

    let mut headers = HeaderMap::new();
    headers.insert(USER_AGENT, HeaderValue::from_static("BridgeConnector/0.1"));

    let body = serde_json::json!({
        "content": payload.content,
        "username": payload.username,
        "avatar_url": payload.avatar_url,
    });

    let response = send_with_rate_limit(|| {
        let client = client.clone();
        let headers = headers.clone();
        let req_url = exec_url.clone();
        let body = body.clone();
        async move {
            client
                .post(req_url)
                .headers(headers)
                .json(&body)
                .send()
                .await
        }
    })
    .await
    .map_err(|err| {
        WebhookExecError::Failed(format!(
            "discord webhook {} request failed: {err}",
            redact_webhook_url(trimmed)
        ))
    })?;

    let status = response.status();
    if matches!(
        status,
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
    ) {
        return Err(WebhookExecError::Invalidated(status));
    }
    if !status.is_success() {
        return Err(WebhookExecError::Failed(format!(
            "discord webhook {} failed ({status})",
            redact_webhook_url(trimmed)
        )));
    }
    if status == StatusCode::NO_CONTENT {
        return Ok(String::new());
    }

    let text = response.text().await.unwrap_or_default();
    if text.trim().is_empty() {
        return Ok(String::new());
    }
    let parsed = serde_json::from_str::<CreatedMessageId>(&text).map_or_default(|m| m.id);
    Ok(parsed)
}

impl DiscordBridge {
    pub(super) async fn resolve_outbound_target(
        &self,
        project_slug: Option<&str>,
    ) -> BridgeResult<Option<OutboundTarget>> {
        let mut explicit_webhook_url = None;
        let mut project_channel = None;

        if let Some(slug) = project_slug.map(str::trim).filter(|s| !s.is_empty())
            && let Some(project) = self.store.get_project(slug).await?
        {
            explicit_webhook_url = project
                .discord_webhook_url
                .as_deref()
                .map(str::trim)
                .filter(|u| !u.is_empty())
                .map(ToString::to_string);
            project_channel = project
                .discord_channel_id
                .as_deref()
                .map(str::trim)
                .filter(|c| !c.is_empty())
                .map(ToString::to_string);
        }

        let channel_id = project_channel
            .or_else(|| (!self.channel_id.is_empty()).then(|| self.channel_id.clone()));

        if channel_id.is_none() && explicit_webhook_url.is_none() {
            Ok(None)
        } else {
            Ok(Some(OutboundTarget {
                channel_id,
                explicit_webhook_url,
            }))
        }
    }

    pub(super) async fn resolve_persona(
        &self,
        author_id: &str,
        author_display: Option<&str>,
        channel: Option<&str>,
    ) -> (String, String) {
        let agent = self.store.get_agent(author_id).await.ok().flatten();
        let base_name = agent
            .as_ref()
            .map(|a| a.display_name.trim())
            .filter(|name| !name.is_empty())
            .or_else(|| {
                author_display
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
            })
            .unwrap_or(author_id);
        let username = format_webhook_username(base_name, channel);
        let avatar_url = agent
            .and_then(|a| a.avatar_url)
            .map(|u| u.trim().to_string())
            .filter(|u| {
                let lower = u.to_ascii_lowercase();
                lower.starts_with("https://") || lower.starts_with("http://")
            })
            .unwrap_or_else(|| DEFAULT_BRIDGE_AVATAR_URL.to_string());
        (username, avatar_url)
    }

    async fn resolve_channel_webhook(&self, channel_id: &str) -> Option<String> {
        {
            let guard = self.channel_webhooks.lock().await;
            if let Some(cached) = guard.get(channel_id) {
                return match cached {
                    CachedChannelWebhook::Ready(url) => Some(url.clone()),
                    CachedChannelWebhook::Forbidden => None,
                };
            }
        }

        match lookup_or_create_channel_webhook(
            &self.client,
            &self.api_base,
            channel_id,
            &self.bot_token,
        )
        .await
        {
            WebhookLookupOutcome::Ready(url) => {
                self.channel_webhooks.lock().await.insert(
                    channel_id.to_string(),
                    CachedChannelWebhook::Ready(url.clone()),
                );
                Some(url)
            }
            WebhookLookupOutcome::Forbidden => {
                self.channel_webhooks
                    .lock()
                    .await
                    .insert(channel_id.to_string(), CachedChannelWebhook::Forbidden);
                None
            }
            WebhookLookupOutcome::TransientFallback => None,
        }
    }

    fn is_allowed_explicit_webhook_url(&self, url: &str) -> bool {
        validate_discord_webhook_url("discord_webhook_url", url).is_ok()
            || (self.allow_loopback_webhooks && is_loopback_webhook_url(url))
    }

    pub(super) async fn send_outbound_with_persona(
        &self,
        target: &OutboundTarget,
        payload: &WebhookPayload,
        bot_fallback_content: &str,
    ) -> BridgeResult<String> {
        if let Some(ref explicit_url) = target.explicit_webhook_url {
            if !self.is_allowed_explicit_webhook_url(explicit_url) {
                warn!(
                    webhook = %redact_webhook_url(explicit_url),
                    "refusing disallowed explicit Discord webhook URL"
                );
                if let Some(ref ch) = target.channel_id {
                    return self.send_channel_message_to(ch, bot_fallback_content).await;
                }
                return Err(BridgeError::InvalidInput(format!(
                    "disallowed explicit Discord webhook URL: {}",
                    redact_webhook_url(explicit_url)
                )));
            }

            match execute_webhook(&self.client, explicit_url, payload).await {
                Ok(id) => {
                    if !id.is_empty() {
                        self.record_sent_id(&id);
                    }
                    return Ok(id);
                }
                Err(err) => {
                    warn!(
                        webhook = %redact_webhook_url(explicit_url),
                        error = ?err,
                        "explicit Discord webhook post failed"
                    );
                    if let Some(ref ch) = target.channel_id {
                        return self.send_channel_message_to(ch, bot_fallback_content).await;
                    }
                    return Err(BridgeError::Connector(format!(
                        "discord webhook {} post failed: {err:?}",
                        redact_webhook_url(explicit_url)
                    )));
                }
            }
        }

        let Some(ref channel_id) = target.channel_id else {
            return Err(BridgeError::InvalidInput(
                "discord channel_id must not be empty".to_string(),
            ));
        };

        if let Some(webhook_url) = self.resolve_channel_webhook(channel_id).await {
            match execute_webhook(&self.client, &webhook_url, payload).await {
                Ok(id) => {
                    if !id.is_empty() {
                        self.record_sent_id(&id);
                    }
                    return Ok(id);
                }
                Err(WebhookExecError::Invalidated(status)) => {
                    warn!(
                        channel_id,
                        status = %status,
                        webhook = %redact_webhook_url(&webhook_url),
                        "cached Discord webhook invalidated; falling back to bot post"
                    );
                    self.channel_webhooks.lock().await.remove(channel_id);
                }
                Err(WebhookExecError::Failed(msg)) => {
                    warn!(channel_id, error = %msg, "Discord webhook post failed; falling back to bot post");
                }
            }
        }

        self.send_channel_message_to(channel_id, bot_fallback_content)
            .await
    }
}
