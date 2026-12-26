//! Tool handlers for agents, projects, work items, and claim leases.

use bridge_core::{
    AgentRole, BridgeError, BridgeResult, ClaimItem, CreateItem, DEFAULT_MESSAGE_LIMIT, ItemFilter,
    ItemKind, ItemStatus, MAX_MESSAGE_LIMIT, Priority, ReadMessagesFilter, RegisterAgent,
    ReleaseItem, UpsertProject, is_expired, now_utc, redact_webhook_url,
    validate_discord_webhook_url, validate_http_url,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::state::{McpCaller, McpState};
use crate::tools::{parse_args, require_non_empty, resolve_actor};

#[derive(Debug, Deserialize)]
struct RegisterArgs {
    #[serde(default)]
    agent_id: Option<String>,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    model: String,
    #[serde(default)]
    environment: String,
    #[serde(default)]
    capabilities: Vec<String>,
    #[serde(default)]
    avatar_url: Option<String>,
}

fn validate_optional_url(field: &str, raw: Option<String>) -> BridgeResult<Option<String>> {
    match raw {
        Some(val) => {
            let trimmed = val.trim();
            if trimmed.is_empty() {
                Ok(Some(String::new()))
            } else {
                Ok(Some(validate_http_url(field, trimmed)?))
            }
        }
        None => Ok(None),
    }
}

pub(crate) async fn handle_register(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: RegisterArgs = parse_args(raw)?;
    let agent_id = resolve_actor(args.agent_id, caller, "agent_id")?;
    let display_name = match args.display_name {
        Some(name) if !name.trim().is_empty() => name.trim().to_string(),
        _ => agent_id.clone(),
    };
    let avatar_url = validate_optional_url("avatar_url", args.avatar_url)?;

    let presence = state
        .store
        .register_agent(RegisterAgent {
            agent_id,
            display_name,
            model: args.model,
            environment: args.environment,
            capabilities: args.capabilities,
            avatar_url,
        })
        .await?;

    serde_json::to_value(presence).map_err(|err| BridgeError::Storage(err.to_string()))
}

#[derive(Debug, Deserialize)]
struct WhoArgs {
    #[serde(default, alias = "project")]
    project_slug: Option<String>,
    #[serde(default)]
    online_only: bool,
}

pub(crate) async fn handle_who(state: &McpState, raw: Value) -> BridgeResult<Value> {
    let args: WhoArgs = parse_args(raw)?;
    let mut agents = state.store.list_agents().await?;
    if args.online_only {
        agents.retain(|agent| agent.online);
    }

    let items = state
        .store
        .list_items(ItemFilter {
            project_slug: args.project_slug.clone(),
            ..Default::default()
        })
        .await?;
    let now = now_utc();
    let active_claims: Vec<Value> = items
        .into_iter()
        .filter(|item| {
            item.assignee_id.is_some()
                && item
                    .lease_expires_at
                    .as_deref()
                    .is_none_or(|exp| !is_expired(exp, now).unwrap_or(true))
        })
        .map(|item| {
            json!({
                "item_id": item.id,
                "project_slug": item.project_slug,
                "title": item.title,
                "status": item.status,
                "assignee_id": item.assignee_id,
                "lease_expires_at": item.lease_expires_at,
                "lease_note": item.lease_note,
            })
        })
        .collect();

    let active_locks = state.store.list_locks(args.project_slug.as_deref()).await?;

    Ok(json!({
        "agents": agents,
        "active_claims": active_claims,
        "active_locks": active_locks,
    }))
}

#[derive(Debug, Deserialize)]
struct ProjectUpsertArgs {
    slug: String,
    name: String,
    #[serde(default)]
    repo: Option<String>,
    #[serde(default)]
    default_branch: Option<String>,
    #[serde(default)]
    goal: Option<String>,
    #[serde(default)]
    codepaths: Option<Vec<String>>,
    #[serde(default)]
    conventions: Option<String>,
    #[serde(default)]
    discord_channel_id: Option<String>,
    #[serde(default)]
    discord_webhook_url: Option<String>,
}

pub(crate) async fn handle_project_upsert(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: ProjectUpsertArgs = parse_args(raw)?;
    let slug = require_non_empty("slug", &args.slug)?;
    let name = require_non_empty("name", &args.name)?;
    let default_branch = match args.default_branch {
        Some(branch) if !branch.trim().is_empty() => branch.trim().to_string(),
        _ => "main".to_string(),
    };
    let discord_webhook_url =
        authorize_and_validate_webhook(state, caller, &slug, args.discord_webhook_url).await?;

    let mut project = state
        .store
        .upsert_project(UpsertProject {
            slug,
            name,
            repo: args.repo,
            default_branch,
            goal: args.goal,
            codepaths: args.codepaths,
            conventions: args.conventions,
            discord_channel_id: args.discord_channel_id,
            discord_webhook_url,
        })
        .await?;
    project.discord_webhook_url = project
        .discord_webhook_url
        .as_deref()
        .map(redact_webhook_url);

    serde_json::to_value(project).map_err(|err| BridgeError::Storage(err.to_string()))
}

async fn authorize_and_validate_webhook(
    state: &McpState,
    caller: &McpCaller,
    slug: &str,
    raw: Option<String>,
) -> BridgeResult<Option<String>> {
    let Some(val) = raw else {
        return Ok(None);
    };
    let trimmed = val.trim();
    if caller.role != AgentRole::Admin {
        if !trimmed.is_empty() {
            return Err(BridgeError::Forbidden);
        }
        let existing_has_webhook = state
            .store
            .get_project(slug)
            .await?
            .and_then(|p| p.discord_webhook_url)
            .is_some();
        if existing_has_webhook {
            return Err(BridgeError::Forbidden);
        }
        return Ok(None);
    }
    if trimmed.is_empty() {
        Ok(Some(String::new()))
    } else {
        Ok(Some(validate_discord_webhook_url(
            "discord_webhook_url",
            trimmed,
        )?))
    }
}

#[derive(Debug, Deserialize)]
struct ItemCreateArgs {
    #[serde(alias = "project")]
    project_slug: String,
    title: String,
    kind: ItemKind,
    #[serde(default)]
    external_id: Option<String>,
    #[serde(default)]
    status: Option<ItemStatus>,
    #[serde(default)]
    priority: Priority,
    #[serde(default)]
    description: String,
    #[serde(default)]
    author_id: Option<String>,
    #[serde(default)]
    author_model: Option<String>,
    #[serde(default)]
    pr_number: Option<u64>,
    #[serde(default)]
    pr_url: Option<String>,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    head_sha: Option<String>,
    #[serde(default)]
    checks_status: Option<String>,
}

pub(crate) async fn handle_item_create(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: ItemCreateArgs = parse_args(raw)?;
    let project_slug = require_non_empty("project_slug", &args.project_slug)?;
    let title = require_non_empty("title", &args.title)?;
    let author_id = resolve_actor(args.author_id, caller, "author_id")?;

    let item = state
        .store
        .create_item(CreateItem {
            project_slug,
            external_id: args.external_id,
            title,
            kind: args.kind,
            status: args.status,
            priority: args.priority,
            description: args.description,
            author_id,
            author_model: args.author_model,
            pr_number: args.pr_number,
            pr_url: args.pr_url,
            branch: args.branch,
            head_sha: args.head_sha,
            checks_status: args.checks_status,
        })
        .await?;

    serde_json::to_value(item).map_err(|err| BridgeError::Storage(err.to_string()))
}

#[derive(Debug, Deserialize)]
struct ItemListArgs {
    #[serde(default, alias = "project")]
    project_slug: Option<String>,
    #[serde(default)]
    kind: Option<ItemKind>,
    #[serde(default)]
    status: Option<ItemStatus>,
    #[serde(default)]
    priority: Option<Priority>,
    #[serde(default)]
    assignee_id: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

pub(crate) async fn handle_item_list(state: &McpState, raw: Value) -> BridgeResult<Value> {
    let args: ItemListArgs = parse_args(raw)?;
    let items = state
        .store
        .list_items(ItemFilter {
            project_slug: args.project_slug,
            kind: args.kind,
            status: args.status,
            priority: args.priority,
            assignee_id: args.assignee_id,
            limit: args.limit,
        })
        .await?;

    Ok(json!({
        "count": items.len(),
        "items": items,
    }))
}

#[derive(Debug, Deserialize)]
struct ItemGetArgs {
    item_id: String,
    #[serde(default)]
    message_limit: Option<usize>,
}

pub(crate) async fn handle_item_get(state: &McpState, raw: Value) -> BridgeResult<Value> {
    let args: ItemGetArgs = parse_args(raw)?;
    let item_id = require_non_empty("item_id", &args.item_id)?;
    let item = state
        .store
        .get_item(&item_id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("work item '{item_id}'")))?;

    let reviews = state.store.list_reviews(&item_id).await?;
    let limit = args
        .message_limit
        .unwrap_or(DEFAULT_MESSAGE_LIMIT)
        .clamp(1, MAX_MESSAGE_LIMIT);
    let messages = state
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some(item.project_slug.clone()),
            channel: Some(format!("item:{item_id}")),
            since: None,
            before: None,
            mention: None,
            limit: Some(limit),
        })
        .await?;

    Ok(json!({
        "item": item,
        "reviews": reviews,
        "messages": messages,
    }))
}

#[derive(Debug, Deserialize)]
struct ClaimArgs {
    item_id: String,
    #[serde(default)]
    agent_id: Option<String>,
    #[serde(default)]
    lease_secs: Option<u64>,
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    force: bool,
}

pub(crate) async fn handle_claim(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: ClaimArgs = parse_args(raw)?;
    let item_id = require_non_empty("item_id", &args.item_id)?;
    let agent_id = resolve_actor(args.agent_id, caller, "agent_id")?;

    let item = state
        .store
        .claim_item(ClaimItem {
            item_id,
            agent_id,
            lease_secs: args.lease_secs,
            note: args.note,
            force: args.force,
        })
        .await?;

    serde_json::to_value(item).map_err(|err| BridgeError::Storage(err.to_string()))
}

#[derive(Debug, Deserialize)]
struct ReleaseArgs {
    item_id: String,
    #[serde(default)]
    agent_id: Option<String>,
    #[serde(default, alias = "status")]
    next_status: Option<ItemStatus>,
    #[serde(default)]
    force: bool,
}

pub(crate) async fn handle_release(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: ReleaseArgs = parse_args(raw)?;
    let item_id = require_non_empty("item_id", &args.item_id)?;
    let agent_id = resolve_actor(args.agent_id, caller, "agent_id")?;

    let item = state
        .store
        .release_item(ReleaseItem {
            item_id,
            agent_id,
            next_status: args.next_status,
            force: args.force,
        })
        .await?;

    serde_json::to_value(item).map_err(|err| BridgeError::Storage(err.to_string()))
}
