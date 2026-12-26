//! Discord REST wire models, HTTP transport, rate-limit retry handling, and sent-ID tracking.

use std::collections::{BTreeSet, VecDeque};
use std::time::Duration;

use bridge_core::{BridgeError, BridgeResult};
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue, USER_AGENT};
use reqwest::{Client, Response, StatusCode};
use serde::Deserialize;
use tracing::debug;

use super::format::compare_snowflake_ids;

const POLL_FETCH_LIMIT: usize = 25;
const MAX_RATE_LIMIT_RETRIES: usize = 5;
const DEFAULT_RETRY_AFTER_SECS: f64 = 1.0;
const MAX_RETRY_AFTER_SECS: f64 = 60.0;
const MAX_TRACKED_SENT_IDS: usize = 2_048;

#[derive(Debug, Default)]
pub(super) struct SentIdTracker {
    order: VecDeque<String>,
    set: BTreeSet<String>,
}

impl SentIdTracker {
    pub(super) fn record(&mut self, id: String) {
        if id.is_empty() || !self.set.insert(id.clone()) {
            return;
        }
        self.order.push_back(id);
        while self.order.len() > MAX_TRACKED_SENT_IDS {
            if let Some(oldest) = self.order.pop_front() {
                self.set.remove(&oldest);
            }
        }
    }

    pub(super) fn contains(&self, id: &str) -> bool {
        self.set.contains(id)
    }
}

#[derive(Debug, Deserialize)]
struct DiscordCreatedMessage {
    #[serde(default)]
    id: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct DiscordAuthor {
    #[serde(default)]
    pub(super) id: String,
    #[serde(default)]
    pub(super) username: String,
    #[serde(default)]
    pub(super) global_name: Option<String>,
    #[serde(default)]
    pub(super) bot: bool,
}

#[derive(Debug, Deserialize)]
pub(super) struct DiscordMessage {
    pub(super) id: String,
    #[serde(default)]
    pub(super) content: String,
    pub(super) author: DiscordAuthor,
    #[serde(default)]
    pub(super) webhook_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct DiscordRateLimitBody {
    retry_after: Option<f64>,
}

pub(super) async fn post_channel_message(
    client: &Client,
    api_base: &str,
    channel_id: &str,
    bot_token: &str,
    content: &str,
) -> BridgeResult<String> {
    let url = format!("{api_base}/channels/{channel_id}/messages");
    let payload = serde_json::json!({ "content": content });
    let headers = build_auth_headers(bot_token)?;

    let response = send_with_rate_limit(|| {
        let headers = headers.clone();
        let body = payload.clone();
        let req_url = url.clone();
        let client = client.clone();
        async move {
            client
                .post(req_url)
                .headers(headers)
                .json(&body)
                .send()
                .await
        }
    })
    .await?;

    let status = response.status();
    if !status.is_success() {
        let err_body = response.text().await.unwrap_or_default();
        return Err(BridgeError::Connector(format!(
            "discord POST message failed ({status}): {err_body}"
        )));
    }

    let created: DiscordCreatedMessage = response.json().await.map_err(|err| {
        BridgeError::Connector(format!(
            "failed to parse discord POST response JSON: {}",
            err.without_url()
        ))
    })?;
    Ok(created.id)
}

pub(super) async fn fetch_channel_messages(
    client: &Client,
    api_base: &str,
    channel_id: &str,
    bot_token: &str,
    after: Option<&str>,
) -> BridgeResult<Vec<DiscordMessage>> {
    let url = match after {
        Some(last_id) => {
            format!(
                "{api_base}/channels/{channel_id}/messages?limit={POLL_FETCH_LIMIT}&after={last_id}"
            )
        }
        None => format!("{api_base}/channels/{channel_id}/messages?limit={POLL_FETCH_LIMIT}"),
    };
    let headers = build_auth_headers(bot_token)?;

    let response = send_with_rate_limit(|| {
        let headers = headers.clone();
        let req_url = url.clone();
        let client = client.clone();
        async move { client.get(req_url).headers(headers).send().await }
    })
    .await?;

    let status = response.status();
    if !status.is_success() {
        let err_body = response.text().await.unwrap_or_default();
        return Err(BridgeError::Connector(format!(
            "discord GET messages failed ({status}): {err_body}"
        )));
    }

    let mut messages: Vec<DiscordMessage> = response.json().await.map_err(|err| {
        BridgeError::Connector(format!(
            "failed to parse discord GET messages JSON: {}",
            err.without_url()
        ))
    })?;
    messages.sort_by(|a, b| compare_snowflake_ids(&a.id, &b.id));
    Ok(messages)
}

pub(super) fn build_auth_headers(bot_token: &str) -> BridgeResult<HeaderMap> {
    let mut headers = HeaderMap::new();
    let auth_string = if bot_token.starts_with("Bot ") {
        bot_token.to_string()
    } else {
        format!("Bot {bot_token}")
    };
    let value = HeaderValue::from_str(&auth_string).map_err(|err| {
        BridgeError::InvalidInput(format!("invalid discord bot token header: {err}"))
    })?;
    headers.insert(AUTHORIZATION, value);
    headers.insert(USER_AGENT, HeaderValue::from_static("BridgeConnector/0.1"));
    Ok(headers)
}

pub(super) async fn send_with_rate_limit<F, Fut>(mut make_request: F) -> BridgeResult<Response>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<Response, reqwest::Error>>,
{
    for attempt in 0..=MAX_RATE_LIMIT_RETRIES {
        let response = make_request().await.map_err(|err| {
            BridgeError::Connector(format!(
                "discord HTTP request failed: {}",
                err.without_url()
            ))
        })?;

        if response.status() != StatusCode::TOO_MANY_REQUESTS {
            return Ok(response);
        }

        if attempt == MAX_RATE_LIMIT_RETRIES {
            return Err(BridgeError::Connector(
                "discord rate limit persisted after maximum retries".to_string(),
            ));
        }

        let delay = extract_retry_after(response).await;
        debug!(
            attempt = attempt + 1,
            delay_ms = delay.as_millis(),
            "discord returned 429; waiting retry_after"
        );
        tokio::time::sleep(delay).await;
    }

    Err(BridgeError::Connector(
        "discord rate limit retry loop exhausted".to_string(),
    ))
}

async fn extract_retry_after(response: Response) -> Duration {
    let header_retry = response
        .headers()
        .get("retry-after")
        .or_else(|| response.headers().get("x-ratelimit-reset-after"))
        .and_then(|val| val.to_str().ok())
        .and_then(|raw| raw.trim().parse::<f64>().ok());

    let body_retry = response
        .json::<DiscordRateLimitBody>()
        .await
        .ok()
        .and_then(|body| body.retry_after);

    let secs = body_retry
        .or(header_retry)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(DEFAULT_RETRY_AFTER_SECS)
        .min(MAX_RETRY_AFTER_SECS);

    Duration::from_secs_f64(secs)
}
