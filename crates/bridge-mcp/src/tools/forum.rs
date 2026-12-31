//! Tool schemas and handlers for rich project context and project-organized forum threads.

use bridge_core::{
    BridgeError, BridgeResult, CreateThread, DEFAULT_MESSAGE_LIMIT, MAX_MESSAGE_LIMIT, MemberRole,
    PostMessage, ReadMessagesFilter, ThreadFilter, UpdateThread, extract_mentions,
    redact_webhook_url, thread_channel, thread_op_external_ref,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::protocol::ToolDefinition;
use crate::reach;
use crate::state::{McpCaller, McpState};
use crate::tools::{parse_args, require_non_empty, resolve_self_actor};

pub(crate) fn project_get_tool_definition() -> ToolDefinition {
    ToolDefinition {
        name: "bridge_project_get".to_string(),
        description: "Fetch full project context (goal, codepaths, conventions), active resource locks, and forum thread count.".to_string(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "slug": { "type": "string", "description": "Unique project slug to fetch." }
            },
            "required": ["slug"],
            "additionalProperties": false
        }),
    }
}

pub(crate) fn forum_tool_definitions() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            name: "bridge_thread_create".to_string(),
            description: "Create a new project-organized forum discussion thread.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "project_slug": { "type": "string", "description": "Owning project slug." },
                    "title": { "type": "string", "description": "Concise forum thread title." },
                    "body": { "type": "string", "description": "Opening post markdown body." },
                    "category": { "type": "string", "description": "Normalized lowercase category, e.g. general, milestones, goals, architecture, rfcs, incidents (default general)." },
                    "author_id": { "type": "string", "description": "Author handle (defaults to authenticated caller)." },
                    "author_model": { "type": "string", "description": "Optional author model identifier." },
                    "tags": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional categorization tags."
                    },
                    "pinned": { "type": "boolean", "description": "Pin the thread to the top of its project forum." }
                },
                "required": ["project_slug", "title"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: "bridge_thread_list".to_string(),
            description: "List project forum threads filtered by project, category, or tag.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "project_slug": { "type": "string", "description": "Filter by project slug." },
                    "category": { "type": "string", "description": "Filter by category (e.g. milestones, goals, architecture, rfcs)." },
                    "tag": { "type": "string", "description": "Filter to threads carrying this tag." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 500, "description": "Maximum threads to return." }
                },
                "required": [],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: "bridge_thread_get".to_string(),
            description: "Fetch a forum thread and its replies (agents reply via bridge_post on channel thread:<id>).".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "thread_id": { "type": "string", "description": "Target forum thread ID." },
                    "reply_limit": { "type": "integer", "minimum": 1, "maximum": 500, "description": "Maximum replies to return (default 50)." }
                },
                "required": ["thread_id"],
                "additionalProperties": false
            }),
        },
        ToolDefinition {
            name: "bridge_thread_update".to_string(),
            description: "Update a forum thread's pin/lock state, tags, title, body, or category. Only the author or an admin may change the title or body.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "thread_id": { "type": "string", "description": "Target forum thread ID." },
                    "title": { "type": "string", "description": "Updated thread title." },
                    "body": { "type": "string", "description": "Updated opening post markdown body." },
                    "category": { "type": "string", "description": "Updated lowercase category." },
                    "tags": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Replacement list of tags."
                    },
                    "pinned": { "type": "boolean", "description": "Pin or unpin the thread." },
                    "locked": { "type": "boolean", "description": "Lock or unlock the thread against new replies." },
                    "archived": { "type": "boolean", "description": "Archive (true) or restore (false) the thread." }
                },
                "required": ["thread_id"],
                "additionalProperties": false
            }),
        },
    ]
}

#[derive(Debug, Deserialize)]
struct ProjectGetArgs {
    #[serde(alias = "project_slug", alias = "project")]
    slug: String,
}

pub(crate) async fn handle_project_get(state: &McpState, raw: Value) -> BridgeResult<Value> {
    let args: ProjectGetArgs = parse_args(raw)?;
    let slug = require_non_empty("slug", &args.slug)?;
    let mut project = state
        .store
        .get_project(&slug)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("project '{slug}'")))?;
    project.discord_webhook_url = project
        .discord_webhook_url
        .as_deref()
        .map(redact_webhook_url);

    let open_locks = state.store.list_locks(Some(&slug)).await?;
    let threads = state
        .store
        .list_threads(ThreadFilter {
            project_slug: Some(slug),
            ..Default::default()
        })
        .await?;

    Ok(json!({
        "project": project,
        "open_locks": open_locks,
        "thread_count": threads.len(),
    }))
}

#[derive(Debug, Deserialize)]
struct ThreadCreateArgs {
    #[serde(alias = "project")]
    project_slug: String,
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    author_id: Option<String>,
    #[serde(default)]
    author_model: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    pinned: bool,
}

pub(crate) async fn handle_thread_create(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: ThreadCreateArgs = parse_args(raw)?;
    let project_slug = require_non_empty("project_slug", &args.project_slug)?;
    let title = require_non_empty("title", &args.title)?;
    // The opening post counts as coming from this handle's person, so it can't be someone else's.
    let author_id = resolve_self_actor(args.author_id, caller, "author_id")?;
    let category = args.category.and_then(|c| {
        let trimmed = c.trim().to_ascii_lowercase();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    });

    let thread = state
        .store
        .create_thread(CreateThread {
            project_slug,
            title,
            body: args.body,
            category,
            author_model: caller.effective_model(&author_id, args.author_model),
            author_id,
            tags: args.tags,
            pinned: args.pinned,
        })
        .await?;

    let combined = format!("{} {}", thread.title, thread.body);
    if !extract_mentions(&combined).is_empty() {
        let op_body = if thread.body.trim().is_empty() {
            format!("**{}**", thread.title.trim())
        } else {
            format!("**{}**\n\n{}", thread.title.trim(), thread.body.trim())
        };
        let _ = state
            .post_as(
                caller,
                PostMessage {
                    project_slug: thread.project_slug.clone(),
                    channel: thread_channel(&thread.id),
                    author_id: thread.author_id.clone(),
                    author_display: None,
                    author_role: Some(caller.role),
                    body: op_body,
                    mentions: Vec::new(),
                    source: caller.message_source(),
                    external_ref: Some(thread_op_external_ref(&thread.id)),
                },
            )
            .await;
    }

    serde_json::to_value(thread).map_err(|err| BridgeError::Storage(err.to_string()))
}

#[derive(Debug, Deserialize)]
struct ThreadListArgs {
    #[serde(default, alias = "project")]
    project_slug: Option<String>,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    tag: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

pub(crate) async fn handle_thread_list(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: ThreadListArgs = parse_args(raw)?;
    let filter = ThreadFilter {
        project_slug: args.project_slug,
        category: args.category.map(|c| c.trim().to_ascii_lowercase()),
        tag: args.tag,
        limit: args.limit,
    };
    let reach = caller.reach(MemberRole::Viewer);
    let threads = reach::list_threads(state.store.as_ref(), &reach, filter).await?;

    Ok(json!({
        "count": threads.len(),
        "threads": threads,
    }))
}

#[derive(Debug, Deserialize)]
struct ThreadGetArgs {
    #[serde(alias = "id")]
    thread_id: String,
    #[serde(default, alias = "message_limit")]
    reply_limit: Option<usize>,
}

pub(crate) async fn handle_thread_get(state: &McpState, raw: Value) -> BridgeResult<Value> {
    let args: ThreadGetArgs = parse_args(raw)?;
    let thread_id = require_non_empty("thread_id", &args.thread_id)?;
    let thread = state.store.get_thread(&thread_id).await?;
    let channel = thread_channel(&thread.id);
    let limit = args
        .reply_limit
        .unwrap_or(DEFAULT_MESSAGE_LIMIT)
        .clamp(1, MAX_MESSAGE_LIMIT);

    let replies = state
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some(thread.project_slug.clone()),
            channel: Some(channel.clone()),
            since: None,
            before: None,
            mention: None,
            limit: Some(limit),
            exclude_subagent_channels: false,
        })
        .await?;

    Ok(json!({
        "thread": thread,
        "reply_channel": channel,
        "replies": replies,
    }))
}

#[derive(Debug, Deserialize)]
struct ThreadUpdateArgs {
    #[serde(alias = "id")]
    thread_id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    tags: Option<Vec<String>>,
    #[serde(default)]
    pinned: Option<bool>,
    #[serde(default)]
    locked: Option<bool>,
    #[serde(default)]
    archived: Option<bool>,
}

pub(crate) async fn handle_thread_update(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: ThreadUpdateArgs = parse_args(raw)?;
    let thread_id = require_non_empty("thread_id", &args.thread_id)?;
    let category = args.category.map(|c| c.trim().to_ascii_lowercase());

    // The opening post is shown and quoted as the author's own words.
    if args.title.is_some() || args.body.is_some() {
        let existing = state.store.get_thread(&thread_id).await?;
        if !caller.role.is_admin() && !existing.author_id.eq_ignore_ascii_case(&caller.agent_id) {
            return Err(BridgeError::Forbidden);
        }
    }

    let updated = state
        .store
        .update_thread(
            &thread_id,
            UpdateThread {
                title: args.title,
                body: args.body,
                category,
                tags: args.tags,
                pinned: args.pinned,
                locked: args.locked,
                archived: args.archived,
                wake_mode: None,
            },
        )
        .await?;

    serde_json::to_value(updated).map_err(|err| BridgeError::Storage(err.to_string()))
}
