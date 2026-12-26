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
}

#[derive(Debug, Clone, Serialize)]
pub struct MockDiscordMessage {
    pub id: String,
    pub content: String,
    pub author: MockDiscordAuthor,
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
        }));

        let app = Router::new()
            .route(
                "/api/v10/channels/{channel_id}/messages",
                get(handle_get_messages).post(handle_post_message),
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
            },
        });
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
                },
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
                id: "bot-collab".to_string(),
                username: "collab-bot".to_string(),
                global_name: Some("Collab Bot".to_string()),
            },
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
