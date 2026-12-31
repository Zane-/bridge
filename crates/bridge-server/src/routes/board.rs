//! REST handlers for resource locks, channel messages, and forum threads.

use std::sync::atomic::{AtomicU64, Ordering};

use axum::Json;
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use bridge_core::{
    AcquireLock, AgentRole, BridgeError, CreateThread, ForumThread, MemberRole, Message,
    MessageReadEvent, MessageSource, ORCH_STEER_EXTERNAL_REF_PREFIX, PostMessage,
    ReadMessagesFilter, ReleaseLock, ResourceLock, SENDTO_EXTERNAL_REF_PREFIX,
    SUBAGENT_CHANNEL_PREFIX, SUBAGENT_READ_EXTERNAL_REF_PREFIX, SUBAGENT_WORK_EXTERNAL_REF_PREFIX,
    SYSTEM_AUTHOR_ID, SetTyping, THREAD_OP_EXTERNAL_REF_PREFIX, ThreadFilter, TypingIndicator,
    UpdateThread, extract_mentions, now_rfc3339, thread_channel, thread_op_external_ref,
};
use bridge_mcp::{McpCaller, reach};
use serde::Deserialize;
use serde_json::{Value, json};

static SENDTO_NONCE: AtomicU64 = AtomicU64::new(1);

use crate::auth::require_write;
use crate::error::{ApiError, ApiResult};
use crate::routes::assign::defuse_mentions;
use crate::routes::{clean_opt, extract_caller, resolve_actor, resolve_self_actor};
use crate::state::AppState;

const THREAD_REPLIES_LIMIT: usize = 200;

#[derive(Debug, Default, Deserialize)]
pub struct ListLocksQuery {
    #[serde(default, alias = "project_slug")]
    pub project: Option<String>,
}

/// `GET /api/locks`
pub async fn list_locks(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<ListLocksQuery>,
) -> ApiResult<Json<Vec<ResourceLock>>> {
    let caller = extract_caller(caller_ext)?;
    let project = clean_opt(query.project);
    let mut locks = state.store.list_locks(project.as_deref()).await?;
    caller
        .reach(MemberRole::Viewer)
        .retain(&mut locks, |lock| &lock.project_slug);
    Ok(Json(locks))
}

#[derive(Debug, Deserialize)]
pub struct AcquireLockRequest {
    #[serde(alias = "project")]
    pub project_slug: String,
    pub resource: String,
    #[serde(default, alias = "agent_id")]
    pub holder_id: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub ttl_secs: Option<u64>,
    #[serde(default)]
    pub force: bool,
}

/// `POST /api/locks`
pub async fn acquire_lock(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<AcquireLockRequest>,
) -> ApiResult<Json<ResourceLock>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let holder_id = resolve_actor(body.holder_id, &caller)?;

    let lock = state
        .store
        .acquire_lock(AcquireLock {
            project_slug: body.project_slug,
            resource: body.resource,
            holder_id,
            reason: body.reason,
            ttl_secs: body.ttl_secs,
            force: body.force,
        })
        .await?;
    Ok(Json(lock))
}

#[derive(Debug, Default, Deserialize)]
pub struct ReleaseLockQuery {
    #[serde(default, alias = "agent_id")]
    pub holder_id: Option<String>,
    #[serde(default)]
    pub force: Option<bool>,
}

/// `DELETE /api/locks/{project}/{resource}`
pub async fn release_lock(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path((project, resource)): Path<(String, String)>,
    Query(query): Query<ReleaseLockQuery>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let holder_id = resolve_actor(query.holder_id, &caller)?;

    let released = state
        .store
        .release_lock(ReleaseLock {
            project_slug: project.clone(),
            resource: resource.clone(),
            holder_id,
            force: query.force.unwrap_or(false),
        })
        .await?;

    Ok(Json(json!({
        "released": released,
        "project_slug": project,
        "resource": resource,
    })))
}

#[derive(Debug, Default, Deserialize)]
pub struct ListMessagesQuery {
    #[serde(default, alias = "project_slug")]
    pub project: Option<String>,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default, alias = "since_seq")]
    pub since: Option<i64>,
    #[serde(default, alias = "before_seq")]
    pub before: Option<i64>,
    #[serde(default)]
    pub mention: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// `GET /api/messages`
pub async fn list_messages(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<ListMessagesQuery>,
) -> ApiResult<Json<Vec<Message>>> {
    let caller = extract_caller(caller_ext)?;
    let filter = ReadMessagesFilter {
        project_slug: clean_opt(query.project),
        channel: clean_opt(query.channel),
        since: query.since,
        before: query.before,
        mention: clean_opt(query.mention),
        limit: query.limit,
        exclude_subagent_channels: false,
    };
    let reach = caller.reach(MemberRole::Viewer);
    let messages = reach::read_messages(state.store.as_ref(), &reach, filter).await?;
    Ok(Json(messages))
}

#[derive(Debug, Deserialize)]
pub struct PostMessageRequest {
    #[serde(alias = "project")]
    pub project_slug: String,
    pub channel: String,
    #[serde(default)]
    pub author_id: Option<String>,
    #[serde(default)]
    pub author_display: Option<String>,
    pub body: String,
    #[serde(default)]
    pub mentions: Vec<String>,
    #[serde(default)]
    pub source: Option<MessageSource>,
    #[serde(default)]
    pub external_ref: Option<String>,
    /// Accepted from the Web UI composer; outbound mirroring is handled by the Discord bridge
    /// listening on `HubEvent::MessagePosted` so messages are never duplicated.
    #[serde(default)]
    pub mirror_to_discord: Option<bool>,
    /// `false` posts a message that mentions nobody, so it starts no agent.
    #[serde(default)]
    pub wake: Option<bool>,
}

/// Validates and normalizes a REST message channel name (`general`, `reviews`, `item:<id>`, `thread:<id>`).
pub(crate) fn validate_channel(raw: &str) -> ApiResult<String> {
    let channel = raw.trim();
    if channel.is_empty() || channel.len() > 128 {
        return Err(ApiError::bad_request(
            "channel must be between 1 and 128 characters",
        ));
    }
    if channel
        .bytes()
        .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(ApiError::bad_request(
            "channel must not contain whitespace or control characters",
        ));
    }

    if let Some(target_id) = channel
        .strip_prefix("item:")
        .or_else(|| channel.strip_prefix("thread:"))
        .or_else(|| channel.strip_prefix(SUBAGENT_CHANNEL_PREFIX))
    {
        if target_id.is_empty() || target_id.len() > 96 {
            return Err(ApiError::bad_request(
                "item:/thread:/subagent: channel must include a non-empty identifier",
            ));
        }
        let valid_id = target_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'));
        if !valid_id {
            return Err(ApiError::bad_request(format!(
                "invalid target identifier in channel '{channel}'"
            )));
        }
        return Ok(channel.to_string());
    }

    let first_ok = channel
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric);
    let rest_ok = channel
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'));
    if !first_ok || !rest_ok || channel.len() > 64 {
        return Err(ApiError::bad_request(format!(
            "invalid channel '{channel}': expected lowercase slug, 'item:<id>', 'thread:<id>', or 'subagent:<id>'"
        )));
    }
    Ok(channel.to_string())
}

/// `POST /api/messages`
pub async fn post_message(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<PostMessageRequest>,
) -> ApiResult<(StatusCode, Json<Message>)> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;

    let channel = validate_channel(&body.channel)?;
    if caller.member.is_some() && channel.starts_with(SUBAGENT_CHANNEL_PREFIX) {
        return Err(ApiError(BridgeError::Forbidden));
    }
    if body.body.trim().is_empty() {
        return Err(ApiError::bad_request("message body must not be empty"));
    }
    let author_id = resolve_actor(body.author_id, &caller)?;
    if !author_id.eq_ignore_ascii_case(&caller.agent_id) && caller.role != AgentRole::Admin {
        return Err(ApiError(BridgeError::Forbidden));
    }
    let author_role = Some(caller.role);
    let _mirror_requested = body.mirror_to_discord.unwrap_or(false);
    // Hub-generated messages (`source = system`, author `bridge`) are trusted by the dispatcher;
    // never let REST callers forge them.
    if body.source == Some(MessageSource::System)
        || author_id.eq_ignore_ascii_case(SYSTEM_AUTHOR_ID)
    {
        return Err(ApiError::bad_request(
            "source 'system' and author 'bridge' are reserved for messages Bridge generates",
        ));
    }
    for prefix in [
        SENDTO_EXTERNAL_REF_PREFIX,
        THREAD_OP_EXTERNAL_REF_PREFIX,
        SUBAGENT_WORK_EXTERNAL_REF_PREFIX,
        SUBAGENT_READ_EXTERNAL_REF_PREFIX,
        ORCH_STEER_EXTERNAL_REF_PREFIX,
    ] {
        if body
            .external_ref
            .as_deref()
            .is_some_and(|r| r.trim().starts_with(prefix))
        {
            return Err(ApiError::bad_request(format!(
                "external_ref prefix '{prefix}' is reserved for messages Bridge posts"
            )));
        }
    }

    let source = if caller.dispatched {
        MessageSource::Dispatched
    } else {
        body.source.unwrap_or(MessageSource::Web)
    };
    let author_display = match body.author_display {
        Some(display) => Some(display),
        None if source == MessageSource::Web => {
            let profile_name = state
                .store
                .get_user_profile(&author_id)
                .await?
                .and_then(|p| p.display_name);
            profile_name.or_else(|| caller.member.as_deref().map(|m| m.display_name.clone()))
        }
        None => None,
    };

    let post = PostMessage {
        project_slug: body.project_slug,
        channel,
        author_id,
        author_display,
        author_role,
        body: body.body,
        mentions: body.mentions,
        source,
        external_ref: body.external_ref,
    };
    let msg = if body.wake.unwrap_or(true) {
        match &caller.dispatched_run_id {
            Some(run_id) => state.store.post_session_message(post, run_id).await?,
            None => state.store.post_message(post).await?,
        }
    } else {
        state
            .store
            .post_quiet_message(post, caller.dispatched_run_id.as_deref())
            .await?
    };
    Ok((StatusCode::CREATED, Json(msg)))
}

#[derive(Debug, Deserialize)]
pub struct PinMessageRequest {
    pub pinned: bool,
}

/// `PATCH /api/messages/{seq}/pin`
pub async fn pin_message(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(seq): Path<i64>,
    Json(body): Json<PinMessageRequest>,
) -> ApiResult<Json<Message>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;

    let updated = state.store.set_message_pinned(seq, body.pinned).await?;
    Ok(Json(updated))
}

#[derive(Debug, Deserialize)]
pub struct SendMessageToRequest {
    pub targets: Vec<String>,
}

async fn send_message_to_seq(
    state: &AppState,
    caller: &McpCaller,
    seq: i64,
    targets: Vec<String>,
) -> ApiResult<Json<Value>> {
    let (updated, resolved_targets) = state.store.add_message_mentions(seq, targets).await?;

    let mention_prefix = resolved_targets
        .iter()
        .map(|h| format!("@{h}"))
        .collect::<Vec<_>>()
        .join(" ");
    let orig_author = updated
        .author_display
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&updated.author_id);
    // Only the chosen targets may wake: handles in the quoted text must not mention again.
    let quoted_body: String = updated.body.chars().take(3_000).collect();
    let wakeup_body = format!(
        "{mention_prefix} (sent message #{} from {}):\n{}",
        updated.seq,
        defuse_mentions(orig_author),
        defuse_mentions(&quoted_body)
    );

    let caller_display = state
        .store
        .get_user_profile(&caller.agent_id)
        .await?
        .and_then(|p| p.display_name)
        .or_else(|| caller.member.as_deref().map(|m| m.display_name.clone()));

    let nonce = SENDTO_NONCE.fetch_add(1, Ordering::Relaxed);
    let wakeup_post = PostMessage {
        project_slug: updated.project_slug.clone(),
        channel: updated.channel.clone(),
        author_id: caller.agent_id.clone(),
        author_display: caller_display,
        author_role: Some(caller.role),
        body: wakeup_body,
        mentions: resolved_targets.clone(),
        source: if caller.dispatched {
            MessageSource::Dispatched
        } else {
            MessageSource::Web
        },
        external_ref: Some(format!(
            "{SENDTO_EXTERNAL_REF_PREFIX}{seq}:{}:{nonce}",
            now_rfc3339()
        )),
    };
    let wakeup = match &caller.dispatched_run_id {
        Some(run_id) => {
            state
                .store
                .post_session_message(wakeup_post, run_id)
                .await?
        }
        None => state.store.post_message(wakeup_post).await?,
    };

    Ok(Json(json!({
        "message": updated,
        "targets": resolved_targets,
        "wakeup_seq": wakeup.seq,
    })))
}

/// `POST /api/messages/{seq}/send-to` — adds after-the-fact mentions onto an existing message and
/// posts a durable, caller-attributed wakeup trigger so selected agents respond cleanly without
/// requiring the user to resend or quote their message.
pub async fn send_message_to(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(seq): Path<i64>,
    Json(body): Json<SendMessageToRequest>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    send_message_to_seq(&state, &caller, seq, body.targets).await
}

#[derive(Debug, Default, Deserialize)]
pub struct AckMessagesRequest {
    #[serde(default)]
    pub seq: Option<i64>,
    #[serde(default)]
    pub seqs: Vec<i64>,
    #[serde(default)]
    pub reader_id: Option<String>,
}

/// `POST /api/messages/ack`
pub async fn ack_messages(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<AckMessagesRequest>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;

    let reader_id = resolve_actor(body.reader_id, &caller)?;
    if !reader_id.eq_ignore_ascii_case(&caller.agent_id) && caller.role != AgentRole::Admin {
        return Err(ApiError(BridgeError::Forbidden));
    }

    let mut seqs = body.seqs;
    if let Some(single) = body.seq {
        seqs.push(single);
    }
    if seqs.is_empty() {
        return Err(ApiError::bad_request("provide at least one message seq"));
    }

    let updated = state.store.ack_messages(&reader_id, &seqs).await?;
    Ok(Json(json!({
        "reader_id": reader_id,
        "acked": updated.len(),
        "messages": updated,
    })))
}

/// `POST /api/messages/{seq}/ack`
pub async fn ack_single_message(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(seq): Path<i64>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;

    let reader_id = resolve_actor(None, &caller)?;
    let updated = state.store.ack_messages(&reader_id, &[seq]).await?;
    Ok(Json(json!({
        "reader_id": reader_id,
        "acked": updated.len(),
        "messages": updated,
    })))
}

#[derive(Debug, Default, Deserialize)]
pub struct ListReadsQuery {
    #[serde(default, alias = "project_slug")]
    pub project: Option<String>,
    #[serde(default, alias = "since_ts")]
    pub since: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// `GET /api/messages/reads`
pub async fn list_message_reads(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<ListReadsQuery>,
) -> ApiResult<Json<Vec<MessageReadEvent>>> {
    let caller = extract_caller(caller_ext)?;
    let project = clean_opt(query.project);
    let since = clean_opt(query.since);
    let reads = reach::list_message_reads(
        state.store.as_ref(),
        &caller.reach(MemberRole::Viewer),
        project,
        since.as_deref(),
        query.limit.unwrap_or(200),
    )
    .await?;
    Ok(Json(reads))
}

const fn default_typing_true() -> bool {
    true
}

#[derive(Debug, Default, Deserialize)]
pub struct ListTypingQuery {
    #[serde(default, alias = "project_slug")]
    pub project: Option<String>,
    #[serde(default)]
    pub channel: Option<String>,
}

/// `GET /api/typing?project=<slug>&channel=<optional>`
pub async fn list_typing(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<ListTypingQuery>,
) -> ApiResult<Json<Vec<TypingIndicator>>> {
    let caller = extract_caller(caller_ext)?;
    let project = clean_opt(query.project);
    let channel = clean_opt(query.channel);
    let mut active = state
        .store
        .list_typing(project.as_deref(), channel.as_deref())
        .await?;
    caller
        .reach(MemberRole::Viewer)
        .retain(&mut active, |typing| &typing.project_slug);
    if caller.member.is_some() {
        active.retain(|typing| !typing.channel.starts_with(SUBAGENT_CHANNEL_PREFIX));
    }
    Ok(Json(active))
}

#[derive(Debug, Deserialize)]
pub struct SetTypingRequest {
    #[serde(alias = "project")]
    pub project_slug: String,
    pub channel: String,
    #[serde(default = "default_typing_true")]
    pub typing: bool,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub ttl_secs: Option<u64>,
    #[serde(default)]
    pub agent_id: Option<String>,
}

/// `POST /api/typing`
pub async fn set_typing(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<SetTypingRequest>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;

    let project_slug = clean_opt(Some(body.project_slug))
        .ok_or_else(|| ApiError::bad_request("project_slug must not be empty"))?;
    let channel = validate_channel(&body.channel)?;
    if caller.member.is_some() && channel.starts_with(SUBAGENT_CHANNEL_PREFIX) {
        return Err(ApiError(BridgeError::Forbidden));
    }
    let agent_id = resolve_actor(body.agent_id, &caller)?;
    if !agent_id.eq_ignore_ascii_case(&caller.agent_id) && caller.role != AgentRole::Admin {
        return Err(ApiError(BridgeError::Forbidden));
    }

    let indicator = state
        .store
        .set_typing(SetTyping {
            project_slug,
            channel,
            agent_id,
            typing: body.typing,
            status: body.status,
            ttl_secs: body.ttl_secs,
        })
        .await?;

    Ok(Json(json!({
        "typing": indicator.is_some(),
        "indicator": indicator,
    })))
}

#[derive(Debug, Default, Deserialize)]
pub struct ListThreadsQuery {
    #[serde(default, alias = "project_slug")]
    pub project: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// `GET /api/threads`
pub async fn list_threads(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<ListThreadsQuery>,
) -> ApiResult<Json<Vec<ForumThread>>> {
    let caller = extract_caller(caller_ext)?;
    let filter = ThreadFilter {
        project_slug: clean_opt(query.project),
        category: clean_opt(query.category),
        tag: clean_opt(query.tag),
        limit: query.limit,
    };
    let reach = caller.reach(MemberRole::Viewer);
    let threads = reach::list_threads(state.store.as_ref(), &reach, filter).await?;
    Ok(Json(threads))
}

#[derive(Debug, Deserialize)]
pub struct CreateThreadRequest {
    #[serde(alias = "project")]
    pub project_slug: String,
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub author_id: Option<String>,
    #[serde(default)]
    pub author_model: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub pinned: bool,
}

/// `POST /api/threads`
pub async fn create_thread(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<CreateThreadRequest>,
) -> ApiResult<(StatusCode, Json<ForumThread>)> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    // The opening post counts as coming from this handle's person, so it can't be someone else's.
    let author_id = resolve_self_actor(body.author_id, &caller)?;
    if author_id.eq_ignore_ascii_case(SYSTEM_AUTHOR_ID) {
        return Err(ApiError::bad_request(
            "author 'bridge' is reserved for messages Bridge generates",
        ));
    }

    let thread = state
        .store
        .create_thread(CreateThread {
            project_slug: body.project_slug,
            title: body.title,
            body: body.body,
            category: body.category,
            author_model: caller.effective_model(&author_id, body.author_model),
            author_id,
            tags: body.tags,
            pinned: body.pinned,
        })
        .await?;

    // If the opening post (or title) explicitly `@mentions` an agent or `@all`, record a
    // tagged opening message in `thread:<id>` so auto-routing, `bridge_wait`, and read
    // receipts fire immediately without incrementing `reply_count` or duplicating UI replies.
    let combined = format!("{} {}", thread.title, thread.body);
    if !extract_mentions(&combined).is_empty() {
        let op_body = if thread.body.trim().is_empty() {
            format!("**{}**", thread.title.trim())
        } else {
            format!("**{}**\n\n{}", thread.title.trim(), thread.body.trim())
        };
        let post = PostMessage {
            project_slug: thread.project_slug.clone(),
            channel: thread_channel(&thread.id),
            author_id: thread.author_id.clone(),
            author_display: None,
            author_role: Some(caller.role),
            body: op_body,
            mentions: Vec::new(),
            source: if caller.dispatched {
                MessageSource::Dispatched
            } else {
                MessageSource::Web
            },
            external_ref: Some(thread_op_external_ref(&thread.id)),
        };
        let _ = match &caller.dispatched_run_id {
            Some(run_id) => state.store.post_session_message(post, run_id).await,
            None => state.store.post_message(post).await,
        };
    }

    Ok((StatusCode::CREATED, Json(thread)))
}

/// `GET /api/threads/{id}`
pub async fn get_thread(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let _caller = extract_caller(caller_ext)?;
    let thread = state.store.get_thread(id.trim()).await?;
    let replies = state
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some(thread.project_slug.clone()),
            channel: Some(thread_channel(&thread.id)),
            limit: Some(THREAD_REPLIES_LIMIT),
            ..Default::default()
        })
        .await?;
    Ok(Json(json!({
        "thread": thread,
        "replies": replies,
    })))
}

/// `PATCH /api/threads/{id}` — only the author or an admin may change the title or body, because
/// the opening post is shown and quoted as the author's own words.
pub async fn update_thread(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(patch): Json<UpdateThread>,
) -> ApiResult<Json<ForumThread>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    if patch.wake_mode.is_some() && caller.role != AgentRole::Admin {
        return Err(ApiError(BridgeError::Forbidden));
    }
    if patch.title.is_some() || patch.body.is_some() {
        let existing = state.store.get_thread(id.trim()).await?;
        if caller.role != AgentRole::Admin
            && !existing.author_id.eq_ignore_ascii_case(&caller.agent_id)
        {
            return Err(ApiError(BridgeError::Forbidden));
        }
    }
    let updated = state.store.update_thread(id.trim(), patch).await?;
    Ok(Json(updated))
}

/// Whether `message` is the opening post of `thread` in its own channel, by its own author.
fn is_opening_post(message: &Message, thread: &ForumThread) -> bool {
    message.external_ref.as_deref() == Some(thread_op_external_ref(&thread.id).as_str())
        && message.project_slug == thread.project_slug
        && message.channel == thread_channel(&thread.id)
        && message.author_id.eq_ignore_ascii_case(&thread.author_id)
}

/// `POST /api/threads/{id}/send-to` — ensures the opening post has a `thread_op:<id>` anchor
/// message (even when the thread was created without `@mentions`) and wakes the selected agents.
pub async fn send_thread_to(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(body): Json<SendMessageToRequest>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;

    let thread = state.store.get_thread(id.trim()).await?;
    if thread.locked {
        return Err(ApiError(BridgeError::Forbidden));
    }

    let op_ref = thread_op_external_ref(&thread.id);
    let existing = state.store.message_by_external_ref(&op_ref).await?;
    let opening = if let Some(message) = existing {
        message
    } else {
        let op_body = if thread.body.trim().is_empty() {
            format!("**{}**", thread.title.trim())
        } else {
            format!("**{}**\n\n{}", thread.title.trim(), thread.body.trim())
        };
        state
            .store
            .post_message(PostMessage {
                project_slug: thread.project_slug.clone(),
                channel: thread_channel(&thread.id),
                author_id: thread.author_id.clone(),
                author_display: None,
                // The caller wrote none of this, so it must not start a turn. The message
                // below wakes the chosen agents under the caller's own name.
                author_role: Some(AgentRole::ReadOnly),
                body: op_body,
                mentions: Vec::new(),
                source: MessageSource::Web,
                external_ref: Some(op_ref),
            })
            .await?
    };
    if !is_opening_post(&opening, &thread) {
        return Err(ApiError(BridgeError::Conflict(format!(
            "message #{} holds the opening-post reference of thread '{}'",
            opening.seq, thread.id
        ))));
    }

    send_message_to_seq(&state, &caller, opening.seq, body.targets).await
}

/// `DELETE /api/threads/{id}` — permanently removes a forum thread (admin or original author).
pub async fn delete_thread(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;

    let existing = state.store.get_thread(id.trim()).await?;
    let is_owner = existing.author_id.eq_ignore_ascii_case(&caller.agent_id);
    if caller.role != AgentRole::Admin && !is_owner {
        return Err(ApiError(BridgeError::Forbidden));
    }

    state.store.delete_thread(&existing.id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::validate_channel;

    #[test]
    fn channel_validation_accepts_valid_channels_and_rejects_bad_ones() {
        assert_eq!(validate_channel("general").unwrap(), "general");
        assert_eq!(validate_channel("reviews").unwrap(), "reviews");
        assert_eq!(validate_channel("item:abc-123").unwrap(), "item:abc-123");
        assert_eq!(validate_channel("thread:thr_01").unwrap(), "thread:thr_01");

        assert!(validate_channel("").is_err());
        assert!(validate_channel("   ").is_err());
        assert!(validate_channel("item:").is_err());
        assert!(validate_channel("thread:").is_err());
        assert!(validate_channel("bad channel").is_err());
        assert!(validate_channel("../etc").is_err());
        assert!(validate_channel("UPPER").is_err());
    }
}
