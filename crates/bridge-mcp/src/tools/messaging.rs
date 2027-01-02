//! Tool handlers for channel messaging and zero-token blocking `bridge_wait`.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use bridge_core::{
    ActingSession, AgentRole, BridgeError, BridgeResult, BridgeStore, DEFAULT_MCP_TYPING_TTL_SECS,
    DEFAULT_MESSAGE_LIMIT, DEFAULT_WAITER_GRACE_SECS, HubEvent, MAX_MESSAGE_LIMIT, MemberRole,
    PostMessage, ReadMessagesFilter, SUBAGENT_CHANNEL_PREFIX, SYSTEM_AUTHOR_ID, SetTyping,
    extract_mentions, resolve_mentions_against_agents, thread_channel,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::broadcast;
use tokio::sync::broadcast::error::{RecvError, TryRecvError};
use tokio::time::{Instant, MissedTickBehavior, interval_at, sleep_until};
use tracing::debug;

use crate::member::MemberScope;
use crate::reach::{self, ProjectReach};
use crate::state::{McpCaller, McpState};
use crate::tools::{parse_args, require_non_empty, resolve_actor};

/// Default `bridge_wait` timeout in seconds.
pub const DEFAULT_WAIT_TIMEOUT_SECS: u64 = 60;
/// Minimum allowed `bridge_wait` timeout in seconds.
pub const MIN_WAIT_TIMEOUT_SECS: u64 = 1;
/// Maximum allowed `bridge_wait` timeout in seconds.
pub const MAX_WAIT_TIMEOUT_SECS: u64 = 300;
/// Periodic presence refresh interval while a caller is parked inside `bridge_wait`.
pub const WAIT_PRESENCE_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(120);

const MAX_DRAIN_EVENTS: usize = 50;
/// Hard ceiling on UTF-8 characters returned per message body when `max_body_chars` is set.
const MAX_READ_BODY_CHARS: usize = 200_000;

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
    #[serde(default = "default_true")]
    wake: bool,
}

pub(crate) async fn handle_post(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: PostArgs = parse_args(raw)?;
    let project_slug = require_non_empty("project_slug", &args.project_slug)?;
    let channel = require_non_empty("channel", &args.channel)?;
    let outside = caller.member.is_some() || caller.call.is_some();
    if outside && channel.starts_with(SUBAGENT_CHANNEL_PREFIX) {
        return Err(BridgeError::Forbidden);
    }
    let body = require_non_empty("body", &args.body)?;
    let author_id = resolve_actor(args.author_id, caller, "author_id")?;
    if !author_id.eq_ignore_ascii_case(&caller.agent_id) && caller.role != AgentRole::Admin {
        return Err(BridgeError::Forbidden);
    }
    if author_id.trim().eq_ignore_ascii_case(SYSTEM_AUTHOR_ID) {
        return Err(BridgeError::InvalidInput(
            "author 'bridge' is reserved for messages Bridge generates".to_string(),
        ));
    }
    for prefix in [
        bridge_core::SENDTO_EXTERNAL_REF_PREFIX,
        bridge_core::THREAD_OP_EXTERNAL_REF_PREFIX,
        bridge_core::SUBAGENT_WORK_EXTERNAL_REF_PREFIX,
        bridge_core::SUBAGENT_READ_EXTERNAL_REF_PREFIX,
        bridge_core::ORCH_STEER_EXTERNAL_REF_PREFIX,
        // The dispatcher's note that the bounce cap stopped a conversation (`BOUNCE_CAP_REF`).
        "bounce-cap:",
    ] {
        if args
            .external_ref
            .as_deref()
            .is_some_and(|r| r.trim().starts_with(prefix))
        {
            return Err(BridgeError::InvalidInput(format!(
                "external_ref prefix '{prefix}' is reserved for messages Bridge posts"
            )));
        }
    }
    let author_role = Some(caller.role);

    let post = PostMessage {
        project_slug,
        channel,
        author_id,
        author_display: args.author_display,
        author_role,
        body,
        mentions: args.mentions,
        source: caller.message_source(),
        external_ref: args.external_ref,
    };
    let message = if args.wake {
        state.post_as(caller, post).await?
    } else {
        state.post_quietly_as(caller, post).await?
    };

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
    #[serde(default, alias = "before")]
    before_seq: Option<i64>,
    #[serde(default)]
    seq: Option<i64>,
    #[serde(default)]
    mention: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    max_body_chars: Option<usize>,
    #[serde(default)]
    body_offset: Option<usize>,
}

fn validate_read_args(args: &ReadArgs) -> BridgeResult<()> {
    if let Some(target_seq) = args.seq {
        if target_seq < 1 {
            return Err(BridgeError::InvalidInput("'seq' must be >= 1".to_string()));
        }
        if args.since_seq.is_some() || args.before_seq.is_some() {
            return Err(BridgeError::InvalidInput(
                "cannot combine 'seq' with 'since_seq' or 'before_seq'".to_string(),
            ));
        }
        return Ok(());
    }
    if let Some(since) = args.since_seq
        && since < 0
    {
        return Err(BridgeError::InvalidInput(
            "'since_seq' must be >= 0".to_string(),
        ));
    }
    if let Some(before) = args.before_seq
        && before < 1
    {
        return Err(BridgeError::InvalidInput(
            "'before_seq' must be >= 1".to_string(),
        ));
    }
    if let (Some(since), Some(before)) = (args.since_seq, args.before_seq)
        && before <= since
    {
        return Err(BridgeError::InvalidInput(
            "'before_seq' must be greater than 'since_seq'".to_string(),
        ));
    }
    Ok(())
}

/// Slices `text` by UTF-8 character offset and optional char limit without breaking multi-byte
/// characters. Returns `(slice, returned_chars, total_chars)`.
fn slice_utf8_chars(text: &str, offset: usize, max_chars: Option<usize>) -> (&str, usize, usize) {
    let mut total_chars = 0usize;
    let mut start_byte = text.len();
    let mut end_byte = text.len();
    let mut returned_chars = 0usize;
    let mut start_found = false;
    let mut end_found = false;

    for (byte_idx, _) in text.char_indices() {
        if total_chars == offset {
            start_byte = byte_idx;
            start_found = true;
        }
        if start_found && !end_found {
            if max_chars.is_some_and(|limit| returned_chars >= limit) {
                end_byte = byte_idx;
                end_found = true;
            } else {
                returned_chars += 1;
            }
        }
        total_chars += 1;
    }

    let slice = if start_found {
        text.get(start_byte..end_byte).unwrap_or("")
    } else {
        ""
    };
    (slice, returned_chars, total_chars)
}

fn serialize_read_messages(
    messages: Vec<bridge_core::Message>,
    body_offset: Option<usize>,
    max_body_chars: Option<usize>,
) -> BridgeResult<Vec<Value>> {
    if body_offset.is_none() && max_body_chars.is_none() {
        return messages
            .into_iter()
            .map(|msg| {
                serde_json::to_value(msg).map_err(|err| BridgeError::Storage(err.to_string()))
            })
            .collect();
    }

    let offset = body_offset.unwrap_or(0);
    let max_chars = max_body_chars.map(|n| n.clamp(1, MAX_READ_BODY_CHARS));
    let mut out = Vec::with_capacity(messages.len());

    for mut msg in messages {
        let (sliced, returned_chars, total_chars) = slice_utf8_chars(&msg.body, offset, max_chars);
        let next_offset = offset.saturating_add(returned_chars);
        let truncated = next_offset < total_chars;
        let next_body_offset = truncated.then_some(next_offset);
        msg.body = sliced.to_string();

        let mut value =
            serde_json::to_value(msg).map_err(|err| BridgeError::Storage(err.to_string()))?;
        if let Some(obj) = value.as_object_mut() {
            obj.insert("body_truncated".to_string(), Value::Bool(truncated));
            obj.insert("body_offset".to_string(), json!(offset));
            obj.insert("body_returned_chars".to_string(), json!(returned_chars));
            obj.insert("body_total_chars".to_string(), json!(total_chars));
            obj.insert("next_body_offset".to_string(), json!(next_body_offset));
        }
        out.push(value);
    }

    Ok(out)
}

async fn fetch_read_messages(
    store: &dyn BridgeStore,
    reach: &ProjectReach,
    args: &ReadArgs,
    mention: Option<String>,
) -> BridgeResult<(Vec<bridge_core::Message>, bool, Option<i64>)> {
    if let Some(target_seq) = args.seq {
        let filter = ReadMessagesFilter {
            project_slug: args.project_slug.clone(),
            channel: args.channel.clone(),
            since: target_seq.checked_sub(1),
            before: target_seq.checked_add(1),
            mention,
            limit: Some(1),
            exclude_subagent_channels: false,
        };
        let mut messages = reach::read_messages(store, reach, filter).await?;
        messages.retain(|msg| msg.seq == target_seq);
        return Ok((messages, false, None));
    }

    let effective_limit = args
        .limit
        .unwrap_or(DEFAULT_MESSAGE_LIMIT)
        .clamp(1, MAX_MESSAGE_LIMIT);
    let probe_plus_one = effective_limit < MAX_MESSAGE_LIMIT;
    let query_limit = if probe_plus_one {
        effective_limit + 1
    } else {
        MAX_MESSAGE_LIMIT
    };

    let base_filter = ReadMessagesFilter {
        project_slug: args.project_slug.clone(),
        channel: args.channel.clone(),
        since: args.since_seq,
        before: args.before_seq,
        mention,
        limit: Some(query_limit),
        exclude_subagent_channels: false,
    };
    let mut messages = reach::read_messages(store, reach, base_filter.clone()).await?;

    let has_more = if probe_plus_one {
        if messages.len() > effective_limit {
            if args.since_seq.is_some() {
                messages.truncate(effective_limit);
            } else {
                let excess = messages.len() - effective_limit;
                messages.drain(..excess);
            }
            true
        } else {
            false
        }
    } else if messages.len() == MAX_MESSAGE_LIMIT {
        let probe_filter = if args.since_seq.is_some() {
            ReadMessagesFilter {
                since: messages.last().map(|msg| msg.seq),
                limit: Some(1),
                ..base_filter
            }
        } else {
            ReadMessagesFilter {
                before: messages.first().map(|msg| msg.seq),
                limit: Some(1),
                ..base_filter
            }
        };
        !reach::read_messages(store, reach, probe_filter)
            .await?
            .is_empty()
    } else {
        false
    };

    let next_before_seq = if has_more && args.since_seq.is_none() {
        messages.first().map(|msg| msg.seq)
    } else {
        None
    };
    Ok((messages, has_more, next_before_seq))
}

pub(crate) async fn handle_read(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: ReadArgs = parse_args(raw)?;
    validate_read_args(&args)?;
    let mention = normalize_mention(args.mention.clone());
    let reach = caller.reach(MemberRole::Viewer);

    let (messages, has_more, next_before_seq) =
        fetch_read_messages(state.store.as_ref(), &reach, &args, mention).await?;
    let serialized = serialize_read_messages(messages, args.body_offset, args.max_body_chars)?;
    let latest_seq = state.store.latest_seq().await?;

    Ok(json!({
        "count": serialized.len(),
        "latest_seq": latest_seq,
        "has_more": has_more,
        "next_before_seq": next_before_seq,
        "messages": serialized,
    }))
}

#[derive(Debug, Default, Deserialize)]
struct AckArgs {
    #[serde(default)]
    seq: Option<i64>,
    #[serde(default)]
    seqs: Vec<i64>,
    #[serde(default)]
    reader_id: Option<String>,
}

pub(crate) async fn handle_ack(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: AckArgs = parse_args(raw)?;
    let reader_id = resolve_actor(args.reader_id, caller, "reader_id")?;
    if !reader_id.eq_ignore_ascii_case(&caller.agent_id)
        && caller.role != bridge_core::AgentRole::Admin
    {
        return Err(BridgeError::Forbidden);
    }
    let mut seqs = args.seqs;
    if let Some(single) = args.seq {
        seqs.push(single);
    }
    if seqs.is_empty() {
        return Err(BridgeError::InvalidInput(
            "provide 'seq' or non-empty 'seqs'".to_string(),
        ));
    }
    let updated = state.store.ack_messages(&reader_id, &seqs).await?;
    Ok(json!({
        "reader_id": reader_id,
        "acked": updated.len(),
        "messages": updated,
    }))
}

#[derive(Debug, Deserialize)]
struct TypingArgs {
    #[serde(alias = "project")]
    project_slug: String,
    channel: String,
    #[serde(default = "default_true")]
    typing: bool,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    ttl_secs: Option<u64>,
    #[serde(default)]
    agent_id: Option<String>,
}

pub(crate) async fn handle_typing(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: TypingArgs = parse_args(raw)?;
    let project_slug = require_non_empty("project_slug", &args.project_slug)?;
    let channel = require_non_empty("channel", &args.channel)?;
    if caller.member.is_some() && channel.starts_with(SUBAGENT_CHANNEL_PREFIX) {
        return Err(BridgeError::Forbidden);
    }
    let agent_id = resolve_actor(args.agent_id, caller, "agent_id")?;
    if !agent_id.eq_ignore_ascii_case(&caller.agent_id) && caller.role != AgentRole::Admin {
        return Err(BridgeError::Forbidden);
    }

    let indicator = state
        .store
        .set_typing(SetTyping {
            project_slug,
            channel,
            agent_id,
            typing: args.typing,
            status: args.status,
            ttl_secs: Some(args.ttl_secs.unwrap_or(DEFAULT_MCP_TYPING_TTL_SECS)),
        })
        .await?;

    Ok(json!({
        "typing": indicator.is_some(),
        "indicator": indicator,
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
    /// Set for a member, who only wakes on what their projects hold.
    member_id: Option<String>,
    /// Set for a turn held to its project, which only wakes on what that project holds.
    held_to: Option<Arc<BTreeSet<String>>>,
    /// Set for a dispatched session. One that can't name its run may come to be held mid-wait,
    /// when someone else's turn starts.
    session: Option<ActingSession>,
}

impl WaitMatcher {
    /// What the turn is held to right now, on top of what it was held to when the wait began.
    async fn held_reach(&self, store: &dyn BridgeStore) -> BridgeResult<ProjectReach> {
        let mut reach = ProjectReach::All;
        if let Some(projects) = &self.held_to {
            reach = reach.held_to(projects);
        }
        if let Some(session) = &self.session
            && let Some(projects) = store.session_projects(session.clone()).await?
        {
            reach = reach.held_to(&projects);
        }
        Ok(reach)
    }

    #[allow(clippy::too_many_lines)]
    async fn matches(&self, store: &dyn BridgeStore, event: &HubEvent) -> BridgeResult<bool> {
        if let Some(ref member_id) = self.member_id
            && !MemberScope::load(store, member_id)
                .await?
                .sees(store, event)
                .await?
        {
            return Ok(false);
        }
        let held = self.held_reach(store).await?;
        if !held.is_all()
            && !event_project(store, event)
                .await?
                .is_some_and(|project| held.includes(&project))
        {
            return Ok(false);
        }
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
                // Brand-new active forum threads (reply_count == 0) always wake listeners even
                // when include_item_events is false; edits/pins/archives still respect include_item_events.
                Ok(self.include_item_events
                    || (thread.reply_count == 0 && thread.archived_at.is_none()))
            }
            HubEvent::ApprovalUpdated(approval) => {
                if let Some(ref project) = self.project_slug
                    && approval.project_slug != *project
                {
                    return Ok(false);
                }
                if let Some(ref channel) = self.channel
                    && approval.channel != *channel
                {
                    return Ok(false);
                }
                if let Some(ref target) = self.mention {
                    return Ok(approval.requester_id.eq_ignore_ascii_case(target));
                }
                Ok(true)
            }
            // Finished hub verification runs wake unscoped item-event listeners, so an agent
            // waiting on `bridge_verify` resumes as soon as a suite passes or fails.
            HubEvent::VerificationUpdated(run) => Ok(run.state.is_terminal()
                && self.include_item_events
                && self.mention.is_none()
                && self.channel.is_none()
                && self
                    .project_slug
                    .as_ref()
                    .is_none_or(|p| *p == run.project_slug)),
            HubEvent::MessageUpdated(_)
            | HubEvent::ItemDeleted { .. }
            | HubEvent::ThreadDeleted { .. }
            | HubEvent::LockChanged { .. }
            | HubEvent::AgentUpdated(_)
            | HubEvent::TypingUpdated { .. }
            | HubEvent::SessionUpdated(_)
            | HubEvent::RunUpdated(_)
            | HubEvent::RunEvent { .. }
            | HubEvent::MilestoneUpdated(_)
            | HubEvent::MilestoneDeleted { .. }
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
            | HubEvent::FlowStepTraceAppended { .. }
            | HubEvent::FlowFixProposalUpdated(_)
            | HubEvent::FlowBlockUpdated { .. } => Ok(false),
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
        if let Some(ref channel) = self.channel {
            if msg.channel != *channel {
                return false;
            }
        } else if msg.channel.trim().starts_with(SUBAGENT_CHANNEL_PREFIX) {
            // Unscoped interactive bridge_wait listeners must never hijack internal subagent traffic.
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

/// The project an event belongs to, when it has one.
async fn event_project(store: &dyn BridgeStore, event: &HubEvent) -> BridgeResult<Option<String>> {
    Ok(match event {
        HubEvent::ReviewSubmitted(review) => store
            .get_item(&review.item_id)
            .await?
            .map(|item| item.project_slug),
        other => other.project_slug().map(str::to_string),
    })
}

async fn read_missed_messages(
    store: &dyn BridgeStore,
    matcher: &WaitMatcher,
    since_seq: i64,
) -> BridgeResult<Vec<HubEvent>> {
    let filter = ReadMessagesFilter {
        project_slug: matcher.project_slug.clone(),
        channel: matcher.channel.clone(),
        since: Some(since_seq),
        before: None,
        mention: matcher.mention.clone(),
        limit: Some(DEFAULT_MESSAGE_LIMIT),
        exclude_subagent_channels: false,
    };
    // Read again here, so a role lost during the wait already applies.
    let mut reach = match matcher.member_id {
        Some(ref member_id) => MemberScope::load(store, member_id)
            .await?
            .reach(MemberRole::Viewer),
        None => ProjectReach::All,
    };
    if let ProjectReach::Only(projects) = matcher.held_reach(store).await? {
        reach = reach.held_to(&projects);
    }
    let mut msgs = reach::read_messages(store, &reach, filter).await?;
    if matcher.channel.is_none() {
        msgs.retain(|msg| !msg.channel.trim().starts_with(SUBAGENT_CHANNEL_PREFIX));
    }
    Ok(msgs.into_iter().map(HubEvent::MessagePosted).collect())
}

fn wait_response(woke: bool, latest_seq: i64, events: &[HubEvent]) -> Value {
    json!({
        "woke": woke,
        "latest_seq": latest_seq,
        "events": events,
    })
}

async fn drain_matching_events(
    store: &dyn BridgeStore,
    matcher: &WaitMatcher,
    rx: &mut broadcast::Receiver<HubEvent>,
    first: HubEvent,
) -> BridgeResult<Vec<HubEvent>> {
    let mut events = vec![first];
    while events.len() < MAX_DRAIN_EVENTS {
        match rx.try_recv() {
            Ok(extra) => {
                if matcher.matches(store, &extra).await? {
                    events.push(extra);
                }
            }
            Err(TryRecvError::Empty | TryRecvError::Closed) => break,
            Err(TryRecvError::Lagged(_)) => {}
        }
    }
    Ok(events)
}

struct WaiterGuard {
    store: Arc<dyn BridgeStore>,
    waiter_id: Option<String>,
}

impl Drop for WaiterGuard {
    fn drop(&mut self) {
        if let Some(id) = self.waiter_id.take() {
            self.store.release_waiter(&id, DEFAULT_WAITER_GRACE_SECS);
        }
    }
}

#[allow(clippy::too_many_lines)]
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

    // The dispatcher drops messages it takes a listener to have seen. A dispatched session may be
    // held to one project, so it never counts as that listener.
    let waiter_id = if caller.dispatched {
        None
    } else {
        state.store.register_waiter(
            &caller.agent_id,
            args.project_slug.as_deref(),
            args.channel.as_deref(),
        )
    };
    let _waiter_guard = WaiterGuard {
        store: Arc::clone(&state.store),
        waiter_id,
    };

    let matcher = WaitMatcher {
        min_seq: args.since_seq,
        project_slug: args.project_slug,
        channel: args.channel,
        mention,
        include_item_events: args.include_item_events,
        member_id: caller.member.as_ref().map(|m| m.member_id.clone()),
        held_to: caller.held_to.clone(),
        session: caller.dispatched.then(|| caller.session()),
    };

    // CRITICAL ORDERING: subscribe to live events FIRST, then read persisted backlog
    // so zero messages posted in the gap can ever be missed.
    let mut rx = state.store.subscribe();

    let lag_fallback_seq = if let Some(since_seq) = args.since_seq {
        let existing = read_missed_messages(state.store.as_ref(), &matcher, since_seq).await?;
        if !existing.is_empty() {
            let store_latest = state.store.latest_seq().await?;
            let latest_seq = max_event_seq(&existing, store_latest.max(since_seq));
            return Ok(wait_response(true, latest_seq, &existing));
        }
        since_seq
    } else {
        state.store.latest_seq().await?
    };

    let now = Instant::now();
    let deadline = now + Duration::from_secs(timeout_secs);
    let sleep = sleep_until(deadline);
    tokio::pin!(sleep);

    let heartbeat_interval = state
        .wait_presence_heartbeat_interval()
        .clamp(Duration::from_millis(1), Duration::from_hours(24));
    let mut heartbeat = interval_at(now + heartbeat_interval, heartbeat_interval);
    heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            biased;
            () = &mut sleep => {
                let latest_seq = state.store.latest_seq().await?;
                return Ok(wait_response(false, latest_seq, &[]));
            }
            recv_res = rx.recv() => {
                match recv_res {
                    Ok(event) => {
                        if matcher.matches(state.store.as_ref(), &event).await? {
                            let events = drain_matching_events(
                                state.store.as_ref(),
                                &matcher,
                                &mut rx,
                                event,
                            )
                            .await?;
                            let store_latest = state.store.latest_seq().await?;
                            let latest_seq = max_event_seq(&events, store_latest);
                            return Ok(wait_response(true, latest_seq, &events));
                        }
                    }
                    Err(RecvError::Lagged(_)) => {
                        let missed =
                            read_missed_messages(state.store.as_ref(), &matcher, lag_fallback_seq)
                                .await?;
                        if !missed.is_empty() {
                            let store_latest = state.store.latest_seq().await?;
                            let latest_seq = max_event_seq(&missed, store_latest);
                            return Ok(wait_response(true, latest_seq, &missed));
                        }
                    }
                    Err(RecvError::Closed) => {
                        let latest_seq = state.store.latest_seq().await?;
                        return Ok(wait_response(false, latest_seq, &[]));
                    }
                }
            }
            _ = heartbeat.tick() => {
                if let Err(err) = state.store.touch_agent(&caller.agent_id).await {
                    debug!(
                        agent_id = %caller.agent_id,
                        error = %err,
                        "failed to refresh agent presence during bridge_wait"
                    );
                }
                heartbeat.reset();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use async_trait::async_trait;
    use bridge_core::{
        AcquireLock, AgentPresence, AgentRole, BridgeError, BridgeResult, BridgeStore, ClaimItem,
        CreateItem, CreateThread, CreateToken, CreatedToken, ForumThread, HubEvent, ItemFilter,
        Message, MessageSource, PostMessage, Project, ReadMessagesFilter, RegisterAgent,
        ReleaseItem, ReleaseLock, ResourceLock, ReviewQueueFilter, ReviewRecord, SubmitReview,
        ThreadFilter, TokenRecord, UpdateItem, UpdateThread, UpsertProject, WorkItem,
    };
    use serde_json::json;
    use tokio::sync::broadcast;
    use tokio::time::Instant;

    use super::{WAIT_PRESENCE_HEARTBEAT_INTERVAL, handle_wait};
    use crate::state::{McpCaller, McpState};
    use crate::tools::dispatch_tool;

    struct WaitTestStore {
        start: Instant,
        touches: Mutex<Vec<(Duration, String)>>,
        messages: Mutex<Vec<Message>>,
        fail_touch: AtomicBool,
        touch_delay: Mutex<Duration>,
        tx: broadcast::Sender<HubEvent>,
    }

    impl WaitTestStore {
        fn new(capacity: usize) -> Arc<Self> {
            let (tx, _rx) = broadcast::channel(capacity);
            Arc::new(Self {
                start: Instant::now(),
                touches: Mutex::new(Vec::new()),
                messages: Mutex::new(Vec::new()),
                fail_touch: AtomicBool::new(false),
                touch_delay: Mutex::new(Duration::ZERO),
                tx,
            })
        }

        fn push_message(&self, seq: i64, body: &str) -> Message {
            let msg = Message {
                seq,
                project_slug: "penny".to_string(),
                channel: "general".to_string(),
                author_id: "zane".to_string(),
                author_display: None,
                author_role: None,
                body: body.to_string(),
                mentions: vec!["opus-mac".to_string()],
                source: MessageSource::Web,
                external_ref: None,
                pinned: false,
                quiet: false,
                reads: Vec::new(),
                not_started: Vec::new(),
                created_at: "2026-12-26T10:00:00.000Z".to_string(),
            };
            self.messages.lock().unwrap().push(msg.clone());
            let _ = self.tx.send(HubEvent::MessagePosted(msg.clone()));
            msg
        }

        fn touch_records(&self) -> Vec<(Duration, String)> {
            self.touches.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl BridgeStore for WaitTestStore {
        async fn upsert_project(&self, _: UpsertProject) -> BridgeResult<Project> {
            Err(BridgeError::Storage("unused".to_string()))
        }
        async fn list_projects(&self) -> BridgeResult<Vec<Project>> {
            Ok(Vec::new())
        }
        async fn get_project(&self, _: &str) -> BridgeResult<Option<Project>> {
            Ok(None)
        }
        async fn register_agent(&self, _: RegisterAgent) -> BridgeResult<AgentPresence> {
            Err(BridgeError::Storage("unused".to_string()))
        }
        async fn touch_agent(&self, agent_id: &str) -> BridgeResult<Option<AgentPresence>> {
            self.touches
                .lock()
                .unwrap()
                .push((self.start.elapsed(), agent_id.to_string()));
            let delay = *self.touch_delay.lock().unwrap();
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            if self.fail_touch.load(Ordering::SeqCst) {
                return Err(BridgeError::Storage("touch failed".to_string()));
            }
            Ok(None)
        }
        async fn get_agent(&self, _: &str) -> BridgeResult<Option<AgentPresence>> {
            Ok(None)
        }
        async fn list_agents(&self) -> BridgeResult<Vec<AgentPresence>> {
            Ok(Vec::new())
        }
        async fn create_item(&self, _: CreateItem) -> BridgeResult<WorkItem> {
            Err(BridgeError::Storage("unused".to_string()))
        }
        async fn update_item(&self, _: &str, _: UpdateItem) -> BridgeResult<WorkItem> {
            Err(BridgeError::Storage("unused".to_string()))
        }
        async fn get_item(&self, _: &str) -> BridgeResult<Option<WorkItem>> {
            Ok(None)
        }
        async fn find_item_by_pr(&self, _: &str, _: u64) -> BridgeResult<Option<WorkItem>> {
            Ok(None)
        }
        async fn list_items(&self, _: ItemFilter) -> BridgeResult<Vec<WorkItem>> {
            Ok(Vec::new())
        }
        async fn claim_item(&self, _: ClaimItem) -> BridgeResult<WorkItem> {
            Err(BridgeError::Storage("unused".to_string()))
        }
        async fn release_item(&self, _: ReleaseItem) -> BridgeResult<WorkItem> {
            Err(BridgeError::Storage("unused".to_string()))
        }
        async fn submit_review(&self, _: SubmitReview) -> BridgeResult<ReviewRecord> {
            Err(BridgeError::Storage("unused".to_string()))
        }
        async fn list_reviews(&self, _: &str) -> BridgeResult<Vec<ReviewRecord>> {
            Ok(Vec::new())
        }
        async fn review_queue(&self, _: ReviewQueueFilter) -> BridgeResult<Vec<WorkItem>> {
            Ok(Vec::new())
        }
        async fn acquire_lock(&self, _: AcquireLock) -> BridgeResult<ResourceLock> {
            Err(BridgeError::Storage("unused".to_string()))
        }
        async fn release_lock(&self, _: ReleaseLock) -> BridgeResult<bool> {
            Ok(false)
        }
        async fn list_locks(&self, _: Option<&str>) -> BridgeResult<Vec<ResourceLock>> {
            Ok(Vec::new())
        }
        async fn post_message(&self, _: PostMessage) -> BridgeResult<Message> {
            Err(BridgeError::Storage("unused".to_string()))
        }
        async fn read_messages(&self, filter: ReadMessagesFilter) -> BridgeResult<Vec<Message>> {
            let msgs = self.messages.lock().unwrap();
            Ok(msgs
                .iter()
                .filter(|m| filter.since.is_none_or(|s| m.seq > s))
                .cloned()
                .collect())
        }
        async fn latest_seq(&self) -> BridgeResult<i64> {
            Ok(self
                .messages
                .lock()
                .unwrap()
                .iter()
                .map(|m| m.seq)
                .max()
                .unwrap_or(0))
        }
        async fn message_exists_by_external_ref(
            &self,
            _: MessageSource,
            _: &str,
        ) -> BridgeResult<bool> {
            Ok(false)
        }
        async fn create_thread(&self, _: CreateThread) -> BridgeResult<ForumThread> {
            Err(BridgeError::Storage("unused".to_string()))
        }
        async fn get_thread(&self, id: &str) -> BridgeResult<ForumThread> {
            Err(BridgeError::NotFound(id.to_string()))
        }
        async fn list_threads(&self, _: ThreadFilter) -> BridgeResult<Vec<ForumThread>> {
            Ok(Vec::new())
        }
        async fn update_thread(&self, id: &str, _: UpdateThread) -> BridgeResult<ForumThread> {
            Err(BridgeError::NotFound(id.to_string()))
        }
        async fn create_token(&self, _: CreateToken) -> BridgeResult<CreatedToken> {
            Err(BridgeError::Storage("unused".to_string()))
        }
        async fn authenticate_token(&self, _: &str) -> BridgeResult<Option<TokenRecord>> {
            Ok(None)
        }
        async fn list_tokens(&self) -> BridgeResult<Vec<TokenRecord>> {
            Ok(Vec::new())
        }
        async fn revoke_token(&self, id: &str) -> BridgeResult<TokenRecord> {
            Err(BridgeError::NotFound(id.to_string()))
        }
        fn subscribe(&self) -> broadcast::Receiver<HubEvent> {
            self.tx.subscribe()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn bridge_wait_heartbeats_every_120s_during_300s_wait() {
        assert_eq!(WAIT_PRESENCE_HEARTBEAT_INTERVAL, Duration::from_secs(120));
        let store = WaitTestStore::new(16);
        let state = McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>);
        let caller = McpCaller::new("opus-mac", AgentRole::Agent);

        let result = dispatch_tool(
            &state,
            &caller,
            "bridge_wait",
            Some(json!({ "timeout_secs": 300 })),
        )
        .await
        .expect("dispatch succeeded");
        assert!(!result.is_error);

        let payload: serde_json::Value =
            serde_json::from_str(result.content[0].text.as_deref().unwrap_or(""))
                .expect("valid json payload");
        assert_eq!(payload["woke"], false);
        assert_eq!(store.start.elapsed(), Duration::from_secs(300));
        assert_eq!(
            store.touch_records(),
            vec![
                (Duration::ZERO, "opus-mac".to_string()),
                (Duration::from_secs(120), "opus-mac".to_string()),
                (Duration::from_secs(240), "opus-mac".to_string()),
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn handle_wait_at_120s_deadline_exits_without_trailing_heartbeat() {
        let store = WaitTestStore::new(16);
        let state = McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>);
        let caller = McpCaller::new("opus-mac", AgentRole::Agent);

        let payload = handle_wait(&state, &caller, json!({ "timeout_secs": 120 }))
            .await
            .expect("wait succeeded");
        assert_eq!(payload["woke"], false);
        assert_eq!(store.start.elapsed(), Duration::from_secs(120));
        assert_eq!(store.touch_records(), Vec::new());
    }

    #[tokio::test(start_paused = true)]
    async fn handle_wait_ignores_heartbeat_errors_and_wakes_on_event() {
        let store = WaitTestStore::new(16);
        store.fail_touch.store(true, Ordering::SeqCst);
        let state = McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>);
        let caller = McpCaller::new("opus-mac", AgentRole::Agent);

        let store_bg = Arc::clone(&store);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(150)).await;
            store_bg.push_message(1, "@opus-mac ping");
        });

        let payload = handle_wait(
            &state,
            &caller,
            json!({ "since_seq": 0, "timeout_secs": 300 }),
        )
        .await
        .expect("wait must not fail on touch error");
        assert_eq!(payload["woke"], true);
        assert_eq!(payload["latest_seq"], 1);
        assert_eq!(store.start.elapsed(), Duration::from_secs(150));
        assert_eq!(
            store.touch_records(),
            vec![(Duration::from_secs(120), "opus-mac".to_string())]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn handle_wait_preserves_lag_recovery_after_heartbeat() {
        // Capacity 2 so pushing 4 events forces RecvError::Lagged.
        let store = WaitTestStore::new(2);
        let state = McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>);
        let caller = McpCaller::new("opus-mac", AgentRole::Agent);

        let store_bg = Arc::clone(&store);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(130)).await;
            for seq in 1..=4 {
                store_bg.push_message(seq, &format!("@opus-mac burst {seq}"));
            }
        });

        let payload = handle_wait(
            &state,
            &caller,
            json!({ "since_seq": 0, "timeout_secs": 300 }),
        )
        .await
        .expect("wait lag recovery succeeded");
        assert_eq!(payload["woke"], true);
        assert_eq!(payload["latest_seq"], 4);
        assert_eq!(payload["events"].as_array().unwrap().len(), 4);
        assert_eq!(
            store.touch_records(),
            vec![(Duration::from_secs(120), "opus-mac".to_string())]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn handle_wait_slow_heartbeat_never_starves_incoming_events() {
        let store = WaitTestStore::new(16);
        *store.touch_delay.lock().unwrap() = Duration::from_millis(5);
        let state = McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>)
            .with_wait_presence_heartbeat_interval(Duration::ZERO);
        let caller = McpCaller::new("opus-mac", AgentRole::Agent);

        let store_bg = Arc::clone(&store);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            store_bg.push_message(1, "@opus-mac prompt wake");
        });

        let payload = handle_wait(
            &state,
            &caller,
            json!({ "since_seq": 0, "timeout_secs": 5 }),
        )
        .await
        .expect("wait must wake promptly even when touch_agent exceeds heartbeat interval");
        assert_eq!(payload["woke"], true);
        assert_eq!(payload["latest_seq"], 1);
        assert!(
            store.start.elapsed() < Duration::from_millis(100),
            "expected prompt wake, elapsed={:?}",
            store.start.elapsed()
        );
        // Heartbeat at 1ms (takes 5ms -> ends at 6ms), reset waits 1ms -> next at 7ms (takes 5ms -> ends at 12ms);
        // at 12ms the message pushed at 10ms is immediately preferred over any further tick.
        assert_eq!(
            store.touch_records(),
            vec![
                (Duration::from_millis(1), "opus-mac".to_string()),
                (Duration::from_millis(7), "opus-mac".to_string()),
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn handle_wait_clamps_huge_heartbeat_interval_without_panicking() {
        let store = WaitTestStore::new(16);
        let state = McpState::new(Arc::clone(&store) as Arc<dyn BridgeStore>)
            .with_wait_presence_heartbeat_interval(Duration::MAX);
        let caller = McpCaller::new("opus-mac", AgentRole::Agent);

        let payload = handle_wait(&state, &caller, json!({ "timeout_secs": 1 }))
            .await
            .expect("wait must clamp huge heartbeat interval without overflow");
        assert_eq!(payload["woke"], false);
        assert_eq!(store.start.elapsed(), Duration::from_secs(1));
        assert_eq!(store.touch_records(), Vec::new());
    }
}
