//! Tool handlers for channel messaging and zero-token blocking `bridge_wait`.

use std::time::Duration;

use bridge_core::{
    AgentRole, BridgeError, BridgeResult, BridgeStore, DEFAULT_MESSAGE_LIMIT, HubEvent,
    MAX_MESSAGE_LIMIT, MessageSource, PostMessage, ReadMessagesFilter, extract_mentions,
    resolve_mentions_against_agents, thread_channel,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::{RecvError, TryRecvError};
use tokio::time::{Instant, timeout_at};

use crate::state::{McpCaller, McpState};
use crate::tools::{parse_args, require_non_empty, resolve_actor};

/// Default `bridge_wait` timeout in seconds.
pub const DEFAULT_WAIT_TIMEOUT_SECS: u64 = 60;
/// Minimum allowed `bridge_wait` timeout in seconds.
pub const MIN_WAIT_TIMEOUT_SECS: u64 = 1;
/// Maximum allowed `bridge_wait` timeout in seconds.
pub const MAX_WAIT_TIMEOUT_SECS: u64 = 300;

const MAX_DRAIN_EVENTS: usize = 50;

const fn default_true() -> bool {
    true
}

fn normalize_mention(raw: Option<String>) -> Option<String> {
    raw.and_then(|value| {
        let cleaned = value.trim().trim_start_matches('@').to_ascii_lowercase();
        if cleaned.is_empty() {
            None
        } else {
            Some(cleaned)
        }
    })
}

#[derive(Debug, Deserialize)]
struct PostArgs {
    #[serde(alias = "project")]
    project_slug: String,
    channel: String,
    body: String,
    #[serde(default)]
    author_id: Option<String>,
    #[serde(default)]
    author_display: Option<String>,
    #[serde(default)]
    mentions: Vec<String>,
    #[serde(default)]
    external_ref: Option<String>,
}

pub(crate) async fn handle_post(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: PostArgs = parse_args(raw)?;
    let project_slug = require_non_empty("project_slug", &args.project_slug)?;
    let channel = require_non_empty("channel", &args.channel)?;
    let body = require_non_empty("body", &args.body)?;
    let author_id = resolve_actor(args.author_id, caller, "author_id")?;
    if !author_id.eq_ignore_ascii_case(&caller.agent_id) && caller.role != AgentRole::Admin {
        return Err(BridgeError::Forbidden);
    }
    let author_role = Some(caller.role);

    let message = state
        .store
        .post_message(PostMessage {
            project_slug,
            channel,
            author_id,
            author_display: args.author_display,
            author_role,
            body,
            mentions: args.mentions,
            source: MessageSource::Mcp,
            external_ref: args.external_ref,
        })
        .await?;

    serde_json::to_value(message).map_err(|err| BridgeError::Storage(err.to_string()))
}

#[derive(Debug, Deserialize)]
struct ReadArgs {
    #[serde(default, alias = "project")]
    project_slug: Option<String>,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default, alias = "since")]
    since_seq: Option<i64>,
    #[serde(default)]
    mention: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

pub(crate) async fn handle_read(state: &McpState, raw: Value) -> BridgeResult<Value> {
    let args: ReadArgs = parse_args(raw)?;
    let limit = args.limit.map(|n| n.clamp(1, MAX_MESSAGE_LIMIT));
    let mention = normalize_mention(args.mention);

    let messages = state
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: args.project_slug,
            channel: args.channel,
            since: args.since_seq,
            mention,
            limit,
        })
        .await?;
    let latest_seq = state.store.latest_seq().await?;

    Ok(json!({
        "count": messages.len(),
        "latest_seq": latest_seq,
        "messages": messages,
    }))
}

#[derive(Debug, Deserialize)]
struct WaitArgs {
    #[serde(default, alias = "since")]
    since_seq: Option<i64>,
    #[serde(default, alias = "project")]
    project_slug: Option<String>,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    mention: Option<String>,
    #[serde(default)]
    mentions_only: bool,
    #[serde(default = "default_true")]
    include_item_events: bool,
    #[serde(default)]
    timeout_secs: Option<u64>,
}

struct WaitMatcher {
    min_seq: Option<i64>,
    project_slug: Option<String>,
    channel: Option<String>,
    mention: Option<String>,
    include_item_events: bool,
}

impl WaitMatcher {
    async fn matches(&self, store: &dyn BridgeStore, event: &HubEvent) -> BridgeResult<bool> {
        match event {
            HubEvent::MessagePosted(msg) => Ok(self.matches_message(msg)),
            HubEvent::ItemUpdated(item) => {
                if !self.include_item_events || self.mention.is_some() {
                    return Ok(false);
                }
                if let Some(ref project) = self.project_slug
                    && item.project_slug != *project
                {
                    return Ok(false);
                }
                if let Some(ref channel) = self.channel
                    && *channel != format!("item:{}", item.id)
                {
                    return Ok(false);
                }
                Ok(true)
            }
            HubEvent::ReviewSubmitted(review) => {
                if !self.include_item_events || self.mention.is_some() {
                    return Ok(false);
                }
                if let Some(ref channel) = self.channel
                    && *channel != "reviews"
                    && *channel != format!("item:{}", review.item_id)
                {
                    return Ok(false);
                }
                if let Some(ref project) = self.project_slug {
                    let Some(item) = store.get_item(&review.item_id).await? else {
                        return Ok(false);
                    };
                    if item.project_slug != *project {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            HubEvent::ThreadUpdated(thread) => {
                if let Some(ref project) = self.project_slug
                    && thread.project_slug != *project
                {
                    return Ok(false);
                }
                if let Some(ref channel) = self.channel
                    && *channel != thread_channel(&thread.id)
                {
                    return Ok(false);
                }
                if let Some(ref target) = self.mention {
                    let raw_mentions = extract_mentions(&thread.body);
                    let agents = store.list_agents().await?;
                    let mentions = resolve_mentions_against_agents(&raw_mentions, &agents);
                    let has_match = mentions
                        .iter()
                        .any(|m| m.eq_ignore_ascii_case(target) || m.eq_ignore_ascii_case("all"));
                    return Ok(has_match);
                }
                Ok(self.include_item_events)
            }
            HubEvent::LockChanged { .. } | HubEvent::AgentUpdated(_) => Ok(false),
        }
    }

    fn matches_message(&self, msg: &bridge_core::Message) -> bool {
        if let Some(min_seq) = self.min_seq
            && msg.seq <= min_seq
        {
            return false;
        }
        if let Some(ref project) = self.project_slug
            && msg.project_slug != *project
        {
            return false;
        }
        if let Some(ref channel) = self.channel
            && msg.channel != *channel
        {
            return false;
        }
        if let Some(ref mention) = self.mention {
            let has_match = msg
                .mentions
                .iter()
                .any(|m| m.eq_ignore_ascii_case(mention) || m.eq_ignore_ascii_case("all"));
            if !has_match {
                return false;
            }
        }
        true
    }
}

fn max_event_seq(events: &[HubEvent], fallback: i64) -> i64 {
    events
        .iter()
        .filter_map(|ev| match ev {
            HubEvent::MessagePosted(msg) => Some(msg.seq),
            _ => None,
        })
        .fold(fallback, i64::max)
}

async fn read_missed_messages(
    store: &dyn BridgeStore,
    matcher: &WaitMatcher,
    since_seq: i64,
) -> BridgeResult<Vec<HubEvent>> {
    let msgs = store
        .read_messages(ReadMessagesFilter {
            project_slug: matcher.project_slug.clone(),
            channel: matcher.channel.clone(),
            since: Some(since_seq),
            mention: matcher.mention.clone(),
            limit: Some(DEFAULT_MESSAGE_LIMIT),
        })
        .await?;
    Ok(msgs.into_iter().map(HubEvent::MessagePosted).collect())
}

pub(crate) async fn handle_wait(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: WaitArgs = parse_args(raw)?;
    let timeout_secs = args
        .timeout_secs
        .unwrap_or(DEFAULT_WAIT_TIMEOUT_SECS)
        .clamp(MIN_WAIT_TIMEOUT_SECS, MAX_WAIT_TIMEOUT_SECS);

    let mention = match normalize_mention(args.mention) {
        Some(handle) => Some(handle),
        None if args.mentions_only => normalize_mention(Some(caller.agent_id.clone())),
        None => None,
    };

    let matcher = WaitMatcher {
        min_seq: args.since_seq,
        project_slug: args.project_slug,
        channel: args.channel,
        mention,
        include_item_events: args.include_item_events,
    };

    // CRITICAL ORDERING: subscribe to live events FIRST, then read persisted backlog
    // so zero messages posted in the gap can ever be missed.
    let mut rx = state.store.subscribe();

    let lag_fallback_seq = if let Some(since_seq) = args.since_seq {
        let existing = read_missed_messages(state.store.as_ref(), &matcher, since_seq).await?;
        if !existing.is_empty() {
            let store_latest = state.store.latest_seq().await?;
            let latest_seq = max_event_seq(&existing, store_latest.max(since_seq));
            return Ok(json!({
                "woke": true,
                "latest_seq": latest_seq,
                "events": existing,
            }));
        }
        since_seq
    } else {
        state.store.latest_seq().await?
    };

    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    loop {
        match timeout_at(deadline, rx.recv()).await {
            Ok(Ok(event)) => {
                if matcher.matches(state.store.as_ref(), &event).await? {
                    let mut events = vec![event];
                    while events.len() < MAX_DRAIN_EVENTS {
                        match rx.try_recv() {
                            Ok(extra) => {
                                if matcher.matches(state.store.as_ref(), &extra).await? {
                                    events.push(extra);
                                }
                            }
                            Err(TryRecvError::Empty | TryRecvError::Closed) => break,
                            Err(TryRecvError::Lagged(_)) => {}
                        }
                    }
                    let store_latest = state.store.latest_seq().await?;
                    let latest_seq = max_event_seq(&events, store_latest);
                    return Ok(json!({
                        "woke": true,
                        "latest_seq": latest_seq,
                        "events": events,
                    }));
                }
            }
            Ok(Err(RecvError::Lagged(_))) => {
                let missed =
                    read_missed_messages(state.store.as_ref(), &matcher, lag_fallback_seq).await?;
                if !missed.is_empty() {
                    let store_latest = state.store.latest_seq().await?;
                    let latest_seq = max_event_seq(&missed, store_latest);
                    return Ok(json!({
                        "woke": true,
                        "latest_seq": latest_seq,
                        "events": missed,
                    }));
                }
            }
            Err(_) | Ok(Err(RecvError::Closed)) => {
                let latest_seq = state.store.latest_seq().await?;
                return Ok(json!({
                    "woke": false,
                    "latest_seq": latest_seq,
                    "events": Vec::<HubEvent>::new(),
                }));
            }
        }
    }
}
