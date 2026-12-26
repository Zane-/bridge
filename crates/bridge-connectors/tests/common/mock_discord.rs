//! Real loopback Axum mock Discord REST API v10 server (`127.0.0.1:0`).

use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

#[derive(Debug, Clone, Serialize)]
pub struct MockDiscordAuthor {
    pub id: String,
    pub username: String,
    pub global_name: Option<String>,
    pub bot: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct MockDiscordMessage {
    pub id: String,
    pub content: String,
    pub author: MockDiscordAuthor,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub webhook_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MockDiscordWebhook {
    pub id: String,
    pub name: String,
    pub token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RecordedWebhookPost {
    pub webhook_id: String,
    pub token: String,
    pub content: String,
    pub username: Option<String>,
    pub avatar_url: Option<String>,
    pub assigned_id: String,
}

#[derive(Debug, Clone)]
pub struct RecordedPost {
    pub channel_id: String,
    pub authorization: Option<String>,
    pub content: String,
    pub assigned_id: String,
}

#[derive(Debug, Clone)]
pub struct RecordedGet {
    pub channel_id: String,
    pub authorization: Option<String>,
    pub limit: Option<usize>,
    pub after: Option<String>,
}

#[derive(Debug, Clone, Copy)]
enum RateLimitMode {
    JsonBody(f64),
    HeaderOnly(f64),
}

struct MockState {
    next_snowflake: u64,
    messages: Vec<MockDiscordMessage>,
    channel_messages: BTreeMap<String, Vec<MockDiscordMessage>>,
    posts: Vec<RecordedPost>,
    gets: Vec<RecordedGet>,
    post_rate_limits: VecDeque<RateLimitMode>,
    get_rate_limits: VecDeque<RateLimitMode>,
    webhooks_enabled: bool,
    webhook_list_status: Option<StatusCode>,
    webhook_create_status: Option<StatusCode>,
    channel_webhooks: BTreeMap<String, Vec<MockDiscordWebhook>>,
    webhook_list_calls: usize,
    webhook_create_calls: usize,
    webhook_posts: Vec<RecordedWebhookPost>,
    next_webhook_id: u64,
}

fn lock_state(state: &Mutex<MockState>) -> MutexGuard<'_, MockState> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Running loopback Axum mock Discord API server handle.
pub struct MockDiscordServer {
    base_url: String,
    state: Arc<Mutex<MockState>>,
    task: JoinHandle<()>,
}

impl MockDiscordServer {
    pub async fn spawn() -> io::Result<Self> {
        let state = Arc::new(Mutex::new(MockState {
            next_snowflake: 1_000,
            messages: Vec::new(),
            channel_messages: BTreeMap::new(),
            posts: Vec::new(),
            gets: Vec::new(),
            post_rate_limits: VecDeque::new(),
            get_rate_limits: VecDeque::new(),
            webhooks_enabled: false,
            webhook_list_status: None,
            webhook_create_status: None,
            channel_webhooks: BTreeMap::new(),
            webhook_list_calls: 0,
            webhook_create_calls: 0,
            webhook_posts: Vec::new(),
            next_webhook_id: 9_000,
        }));

        let app = Router::new()
            .route(
                "/api/v10/channels/{channel_id}/messages",
                get(handle_get_messages).post(handle_post_message),
            )
            .route(
                "/api/v10/channels/{channel_id}/webhooks",
                get(handle_get_webhooks).post(handle_create_webhook),
            )
            .route(
                "/api/v10/webhooks/{webhook_id}/{token}",
                axum::routing::post(handle_execute_webhook),
            )
            .with_state(Arc::clone(&state));

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        Ok(Self {
            base_url: format!("http://{addr}/api/v10"),
            state,
            task,
        })
    }

    #[must_use]
    pub fn base_url(&self) -> String {
        self.base_url.clone()
    }

    pub fn push_message(
        &self,
        id: &str,
        author_id: &str,
        username: &str,
        global_name: Option<&str>,
        content: &str,
    ) {
        let mut guard = lock_state(&self.state);
        if let Ok(parsed) = id.parse::<u64>()
            && parsed >= guard.next_snowflake
        {
            guard.next_snowflake = parsed + 1;
        }
        guard.messages.push(MockDiscordMessage {
            id: id.to_string(),
            content: content.to_string(),
            author: MockDiscordAuthor {
                id: author_id.to_string(),
                username: username.to_string(),
                global_name: global_name.map(str::to_string),
                bot: false,
            },
            webhook_id: None,
        });
    }

    pub fn push_webhook_message(
        &self,
        channel_id: &str,
        id: &str,
        webhook_id: &str,
        username: &str,
        content: &str,
    ) {
        self.push_channel_msg(
            channel_id,
            MockDiscordMessage {
                id: id.to_string(),
                content: content.to_string(),
                author: MockDiscordAuthor {
                    id: webhook_id.to_string(),
                    username: username.to_string(),
                    global_name: None,
                    bot: false,
                },
                webhook_id: Some(webhook_id.to_string()),
            },
        );
    }

    pub fn push_bot_message(
        &self,
        channel_id: &str,
        id: &str,
        author_id: &str,
        username: &str,
        content: &str,
    ) {
        self.push_channel_msg(
            channel_id,
            MockDiscordMessage {
                id: id.to_string(),
                content: content.to_string(),
                author: MockDiscordAuthor {
                    id: author_id.to_string(),
                    username: username.to_string(),
                    global_name: None,
                    bot: true,
                },
                webhook_id: None,
            },
        );
    }

    fn push_channel_msg(&self, channel_id: &str, msg: MockDiscordMessage) {
        let mut guard = lock_state(&self.state);
        if let Ok(parsed) = msg.id.parse::<u64>()
            && parsed >= guard.next_snowflake
        {
            guard.next_snowflake = parsed + 1;
        }
        guard
            .channel_messages
            .entry(channel_id.to_string())
            .or_default()
            .push(msg);
    }

    pub fn enable_webhooks(&self) {
        lock_state(&self.state).webhooks_enabled = true;
    }

    pub fn set_webhook_list_status(&self, status: StatusCode) {
        let mut guard = lock_state(&self.state);
        guard.webhooks_enabled = true;
        guard.webhook_list_status = Some(status);
    }

    pub fn seed_channel_webhook(
        &self,
        channel_id: &str,
        id: &str,
        name: &str,
        token: Option<&str>,
    ) {
        let mut guard = lock_state(&self.state);
        guard.webhooks_enabled = true;
        guard
            .channel_webhooks
            .entry(channel_id.to_string())
            .or_default()
            .push(MockDiscordWebhook {
                id: id.to_string(),
                name: name.to_string(),
                token: token.map(str::to_string),
                url: None,
            });
    }

    pub fn recorded_webhook_posts(&self) -> Vec<RecordedWebhookPost> {
        lock_state(&self.state).webhook_posts.clone()
    }

    pub fn webhook_call_counts(&self) -> (usize, usize) {
        let guard = lock_state(&self.state);
        (guard.webhook_list_calls, guard.webhook_create_calls)
    }

    pub fn push_message_in_channel(
        &self,
        channel_id: &str,
        id: &str,
        author_id: &str,
        username: &str,
        global_name: Option<&str>,
        content: &str,
    ) {
        let mut guard = lock_state(&self.state);
        if let Ok(parsed) = id.parse::<u64>()
            && parsed >= guard.next_snowflake
        {
            guard.next_snowflake = parsed + 1;
        }
        guard
            .channel_messages
            .entry(channel_id.to_string())
            .or_default()
            .push(MockDiscordMessage {
                id: id.to_string(),
                content: content.to_string(),
                author: MockDiscordAuthor {
                    id: author_id.to_string(),
                    username: username.to_string(),
                    global_name: global_name.map(str::to_string),
                    bot: false,
                },
                webhook_id: None,
            });
    }

    pub fn queue_post_429_json(&self, retry_after: f64) {
        lock_state(&self.state)
            .post_rate_limits
            .push_back(RateLimitMode::JsonBody(retry_after));
    }

    pub fn queue_post_429_header(&self, retry_after: f64) {
        lock_state(&self.state)
            .post_rate_limits
            .push_back(RateLimitMode::HeaderOnly(retry_after));
    }

    pub fn queue_get_429_json(&self, retry_after: f64) {
        lock_state(&self.state)
            .get_rate_limits
            .push_back(RateLimitMode::JsonBody(retry_after));
    }

    pub fn recorded_posts(&self) -> Vec<RecordedPost> {
        lock_state(&self.state).posts.clone()
    }

    pub fn recorded_gets(&self) -> Vec<RecordedGet> {
        lock_state(&self.state).gets.clone()
    }
}

impl Drop for MockDiscordServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Debug, Deserialize)]
struct GetQuery {
    limit: Option<usize>,
    after: Option<String>,
}

#[derive(Debug, Deserialize)]
struct PostBody {
    content: String,
}

fn rate_limit_response(mode: RateLimitMode) -> Response {
    match mode {
        RateLimitMode::JsonBody(secs) => (
            StatusCode::TOO_MANY_REQUESTS,
            Json(serde_json::json!({
                "message": "You are being rate limited.",
                "retry_after": secs,
                "global": false
            })),
        )
            .into_response(),
        RateLimitMode::HeaderOnly(secs) => {
            let mut resp = (StatusCode::TOO_MANY_REQUESTS, "rate limited").into_response();
            if let Ok(val) = secs.to_string().parse() {
                resp.headers_mut().insert("retry-after", val);
            }
            resp
        }
    }
}

async fn handle_get_messages(
    State(state): State<Arc<Mutex<MockState>>>,
    Path(channel_id): Path<String>,
    Query(query): Query<GetQuery>,
    headers: HeaderMap,
) -> Response {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    let mut guard = lock_state(&state);
    guard.gets.push(RecordedGet {
        channel_id: channel_id.clone(),
        authorization: auth,
        limit: query.limit,
        after: query.after.clone(),
    });

    if let Some(mode) = guard.get_rate_limits.pop_front() {
        return rate_limit_response(mode);
    }

    let after_num = query
        .after
        .as_deref()
        .and_then(|raw| raw.parse::<u128>().ok());

    let per_channel = guard
        .channel_messages
        .get(&channel_id)
        .map_or(&[][..], Vec::as_slice);
    let mut filtered: Vec<MockDiscordMessage> = guard
        .messages
        .iter()
        .chain(per_channel.iter())
        .filter(|msg| match after_num {
            Some(after_id) => msg.id.parse::<u128>().map_or(true, |id| id > after_id),
            None => true,
        })
        .cloned()
        .collect();

    filtered.sort_by(|a, b| {
        let left = a.id.parse::<u128>().unwrap_or(0);
        let right = b.id.parse::<u128>().unwrap_or(0);
        right.cmp(&left)
    });
    if let Some(limit) = query.limit {
        filtered.truncate(limit);
    }

    (StatusCode::OK, Json(filtered)).into_response()
}

async fn handle_post_message(
    State(state): State<Arc<Mutex<MockState>>>,
    Path(channel_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<PostBody>,
) -> Response {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    let mut guard = lock_state(&state);
    if let Some(mode) = guard.post_rate_limits.pop_front() {
        return rate_limit_response(mode);
    }

    let assigned_id = guard.next_snowflake.to_string();
    guard.next_snowflake += 1;

    guard.posts.push(RecordedPost {
        channel_id: channel_id.clone(),
        authorization: auth,
        content: body.content.clone(),
        assigned_id: assigned_id.clone(),
    });

    guard
        .channel_messages
        .entry(channel_id)
        .or_default()
        .push(MockDiscordMessage {
            id: assigned_id.clone(),
            content: body.content.clone(),
            author: MockDiscordAuthor {
                id: "bot-bridge".to_string(),
                username: "bridge-bot".to_string(),
                global_name: Some("Bridge Bot".to_string()),
                bot: true,
            },
            webhook_id: None,
        });

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "id": assigned_id,
            "content": body.content
        })),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
struct CreateWebhookBody {
    name: String,
}

#[derive(Debug, Deserialize)]
struct ExecuteWebhookBody {
    content: String,
    username: Option<String>,
    avatar_url: Option<String>,
}

async fn handle_get_webhooks(
    State(state): State<Arc<Mutex<MockState>>>,
    Path(channel_id): Path<String>,
) -> Response {
    let mut guard = lock_state(&state);
    if !guard.webhooks_enabled {
        return StatusCode::FORBIDDEN.into_response();
    }
    guard.webhook_list_calls += 1;
    if let Some(status) = guard.webhook_list_status {
        return status.into_response();
    }
    let list = guard
        .channel_webhooks
        .get(&channel_id)
        .cloned()
        .unwrap_or_default();
    (StatusCode::OK, Json(list)).into_response()
}

async fn handle_create_webhook(
    State(state): State<Arc<Mutex<MockState>>>,
    Path(channel_id): Path<String>,
    Json(body): Json<CreateWebhookBody>,
) -> Response {
    let mut guard = lock_state(&state);
    if !guard.webhooks_enabled {
        return StatusCode::FORBIDDEN.into_response();
    }
    guard.webhook_create_calls += 1;
    if let Some(status) = guard.webhook_create_status {
        return status.into_response();
    }
    let id = guard.next_webhook_id.to_string();
    guard.next_webhook_id += 1;
    let token = format!("wh_tok_{id}");
    let created = MockDiscordWebhook {
        id,
        name: body.name,
        token: Some(token),
        url: None,
    };
    guard
        .channel_webhooks
        .entry(channel_id)
        .or_default()
        .push(created.clone());
    (StatusCode::OK, Json(created)).into_response()
}

async fn handle_execute_webhook(
    State(state): State<Arc<Mutex<MockState>>>,
    Path((webhook_id, token)): Path<(String, String)>,
    Json(body): Json<ExecuteWebhookBody>,
) -> Response {
    let mut guard = lock_state(&state);
    let assigned_id = guard.next_snowflake.to_string();
    guard.next_snowflake += 1;
    guard.webhook_posts.push(RecordedWebhookPost {
        webhook_id,
        token,
        content: body.content.clone(),
        username: body.username,
        avatar_url: body.avatar_url,
        assigned_id: assigned_id.clone(),
    });
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "id": assigned_id,
            "content": body.content
        })),
    )
        .into_response()
}
