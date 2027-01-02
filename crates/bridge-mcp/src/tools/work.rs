//! Tool handlers for agents, projects, work items, and claim leases.

use bridge_core::{
    AcceptanceCriterion, AgentRole, BridgeError, BridgeResult, BridgeStore, ClaimItem, CreateItem,
    CreateMilestone, DEFAULT_MESSAGE_LIMIT, HandoffScope, ItemFilter, ItemKind, ItemStatus,
    MAX_MESSAGE_LIMIT, MemberRole, MilestoneStatus, Priority, Project, ReadMessagesFilter,
    RegisterAgent, ReleaseItem, UpdateItem, UpdateMilestone, UpsertProject, build_handoff_packet,
    is_expired, now_rfc3339, now_utc, redact_webhook_url, thread_channel,
    validate_discord_webhook_url, validate_http_url,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::reach;
use crate::state::{McpCaller, McpState};
use crate::tools::{parse_args, require_non_empty, resolve_actor, resolve_self_actor};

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
    let model = caller
        .effective_model(&agent_id, Some(args.model))
        .unwrap_or_default();

    let presence = state
        .store
        .register_agent(RegisterAgent {
            agent_id,
            display_name,
            model,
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

pub(crate) async fn handle_who(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: WhoArgs = parse_args(raw)?;
    let reach = caller.reach(MemberRole::Viewer);
    let mut agents = state.store.list_agents().await?;
    if args.online_only {
        agents.retain(|agent| agent.online);
    }

    let filter = ItemFilter {
        project_slug: args.project_slug.clone(),
        ..Default::default()
    };
    let items = reach::list_items(state.store.as_ref(), &reach, filter).await?;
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
                "claim_scope": item.claim_scope,
            })
        })
        .collect();

    let mut active_locks = state.store.list_locks(args.project_slug.as_deref()).await?;
    reach.retain(&mut active_locks, |lock| &lock.project_slug);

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
    let discord_webhook_url =
        authorize_and_validate_webhook(state, caller, &slug, args.discord_webhook_url).await?;
    let repo = authorize_project_repo(state.store.as_ref(), caller, &slug, args.repo).await?;
    let default_branch =
        authorize_project_default_branch(state.store.as_ref(), caller, &slug, args.default_branch)
            .await?;
    let codepaths =
        authorize_project_codepaths(state.store.as_ref(), caller, &slug, args.codepaths).await?;

    let mut project = state
        .store
        .upsert_project(UpsertProject {
            slug,
            name,
            repo,
            default_branch,
            goal: args.goal,
            codepaths,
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

#[derive(Debug, Deserialize)]
struct ProjectIconSetArgs {
    project_slug: String,
    #[serde(default)]
    icon_base64: Option<String>,
    #[serde(default)]
    attachment_id: Option<String>,
    #[serde(default)]
    file_path: Option<String>,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    remove: Option<bool>,
}

pub(crate) async fn handle_project_icon_set(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: ProjectIconSetArgs = parse_args(raw)?;
    let slug = require_non_empty("project_slug", &args.project_slug)?;
    let b64 = crate::tools::attachments::clean_opt(args.icon_base64);
    let att_raw = crate::tools::attachments::clean_opt(args.attachment_id);
    let file_path = crate::tools::attachments::clean_opt(args.file_path);
    let remove = args.remove == Some(true);
    let icon_bytes = match (remove, b64, att_raw, file_path) {
        (true, None, None, None) => None,
        (false, Some(raw_b64), None, None) => Some(crate::tools::attachments::decode_base64(
            &raw_b64,
            bridge_core::MAX_PROJECT_ICON_BYTES,
        )?),
        (false, None, Some(att_raw), None) => {
            let att_id = crate::tools::attachments::normalize_attachment_id(&att_raw);
            let stored = state.store.get_attachment(att_id).await?;
            if !stored.meta.project_slug.eq_ignore_ascii_case(&slug) {
                return Err(BridgeError::InvalidInput(format!(
                    "attachment '{att_id}' belongs to project '{}', not '{slug}'",
                    stored.meta.project_slug
                )));
            }
            Some(stored.data)
        }
        (false, None, None, Some(path)) => {
            let (bytes, _) = crate::tools::local_files::read_local_upload_file(
                state,
                caller,
                Some(&slug),
                args.branch.as_deref(),
                &path,
                bridge_core::MAX_PROJECT_ICON_BYTES,
            )
            .await?;
            Some(bytes)
        }
        (false, None, None, None) => {
            return Err(BridgeError::InvalidInput(
                "provide file_path, icon_base64, attachment_id, or remove=true".to_string(),
            ));
        }
        _ => {
            return Err(BridgeError::InvalidInput(
                "provide only one of file_path, icon_base64, attachment_id, or remove=true"
                    .to_string(),
            ));
        }
    };

    let mut project = state.store.set_project_icon(&slug, icon_bytes).await?;
    project.discord_webhook_url = project
        .discord_webhook_url
        .as_deref()
        .map(redact_webhook_url);
    serde_json::to_value(project).map_err(|err| BridgeError::Storage(err.to_string()))
}

#[derive(Debug, Deserialize)]
struct AgentAvatarSetArgs {
    #[serde(default)]
    agent_id: Option<String>,
    #[serde(default)]
    avatar_base64: Option<String>,
    #[serde(default)]
    attachment_id: Option<String>,
    #[serde(default)]
    file_path: Option<String>,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    remove: Option<bool>,
}

pub(crate) async fn handle_agent_avatar_set(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    if caller.member.is_some() || caller.call.is_some() || caller.held_to.is_some() {
        return Err(BridgeError::Forbidden);
    }
    let args: AgentAvatarSetArgs = parse_args(raw)?;
    let agent_id = resolve_self_actor(args.agent_id, caller, "agent_id")?;
    let b64 = crate::tools::attachments::clean_opt(args.avatar_base64);
    let att_raw = crate::tools::attachments::clean_opt(args.attachment_id);
    let file_path = crate::tools::attachments::clean_opt(args.file_path);
    let remove = args.remove == Some(true);
    let avatar_bytes = match (remove, b64, att_raw, file_path) {
        (true, None, None, None) => None,
        (false, Some(raw_b64), None, None) => Some(crate::tools::attachments::decode_base64(
            &raw_b64,
            bridge_core::MAX_AGENT_AVATAR_BYTES,
        )?),
        (false, None, Some(att_raw), None) => {
            let att_id = crate::tools::attachments::normalize_attachment_id(&att_raw);
            let stored = state.store.get_attachment(att_id).await?;
            Some(stored.data)
        }
        (false, None, None, Some(path)) => {
            let (bytes, _) = crate::tools::local_files::read_local_upload_file(
                state,
                caller,
                None,
                args.branch.as_deref(),
                &path,
                bridge_core::MAX_AGENT_AVATAR_BYTES,
            )
            .await?;
            Some(bytes)
        }
        (false, None, None, None) => {
            return Err(BridgeError::InvalidInput(
                "provide file_path, avatar_base64, attachment_id, or remove=true".to_string(),
            ));
        }
        _ => {
            return Err(BridgeError::InvalidInput(
                "provide only one of file_path, avatar_base64, attachment_id, or remove=true"
                    .to_string(),
            ));
        }
    };

    let presence = state
        .store
        .set_agent_avatar(&agent_id, avatar_bytes)
        .await?;
    serde_json::to_value(presence).map_err(|err| BridgeError::Storage(err.to_string()))
}

/// Checks who may set `project.repo` and returns the value to store (`None` keeps the current one).
///
/// The hub reads and merges PRs in that repo with its own GitHub credentials, so only admins may
/// set, change or clear it. Other callers may omit it or send back the current value.
///
/// # Errors
/// Returns [`BridgeError::Forbidden`] when a non-admin would change the repo, or a store error.
pub async fn authorize_project_repo(
    store: &dyn BridgeStore,
    caller: &McpCaller,
    slug: &str,
    requested: Option<String>,
) -> BridgeResult<Option<String>> {
    let Some(requested) = requested else {
        return Ok(None);
    };
    if caller.role == AgentRole::Admin {
        return Ok(Some(requested));
    }
    let current = store.get_project(slug.trim()).await?.and_then(|p| p.repo);
    if current.as_deref().unwrap_or_default().trim() == requested.trim() {
        // Not written back, so a concurrent admin change can't be undone by a stale value.
        Ok(None)
    } else {
        Err(BridgeError::Forbidden)
    }
}

/// Checks who may set `project.default_branch` and returns the value to store (`None` keeps the
/// current branch on update, or falls back to `"main"` on create).
///
/// Trusted repository skills, new worktrees, and local diffs are anchored to `default_branch`, so
/// only admins may change it (or create a project with a non-`"main"` default branch). Other
/// callers may omit it, leave it blank, or send back the current value unchanged.
///
/// # Errors
/// Returns [`BridgeError::Forbidden`] when a non-admin would change `default_branch`, or a store
/// error.
pub async fn authorize_project_default_branch(
    store: &dyn BridgeStore,
    caller: &McpCaller,
    slug: &str,
    requested: Option<String>,
) -> BridgeResult<Option<String>> {
    let Some(requested) = requested else {
        return Ok(None);
    };
    let trimmed = requested.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if caller.role == AgentRole::Admin {
        return Ok(Some(trimmed.to_string()));
    }
    let current = store
        .get_project(slug.trim())
        .await?
        .map_or_else(|| "main".to_string(), |p| p.default_branch);
    if current.trim() == trimmed {
        // Not written back, so a concurrent admin change can't be undone by a stale value.
        Ok(None)
    } else {
        Err(BridgeError::Forbidden)
    }
}

/// Checks who may set `project.codepaths` and returns the value to store (`None` keeps the current
/// list).
///
/// When `dispatch.toml` omits `repo_path`, `project.codepaths` selects which local git checkout
/// the hub reads and operates on, so only admins may set, change, reorder or clear it. Other
/// callers may omit it or send back the current list unchanged.
///
/// # Errors
/// Returns [`BridgeError::Forbidden`] when a non-admin would change `codepaths`, or a store error.
pub async fn authorize_project_codepaths(
    store: &dyn BridgeStore,
    caller: &McpCaller,
    slug: &str,
    requested: Option<Vec<String>>,
) -> BridgeResult<Option<Vec<String>>> {
    let Some(requested) = requested else {
        return Ok(None);
    };
    if caller.role == AgentRole::Admin {
        return Ok(Some(requested));
    }
    let current = store
        .get_project(slug.trim())
        .await?
        .map_or_default(|p| p.codepaths);
    let unchanged = current.len() == requested.len()
        && current
            .iter()
            .zip(requested.iter())
            .all(|(a, b)| a.trim() == b.trim());
    if unchanged {
        // Not written back, so a concurrent admin change can't be undone by a stale value.
        Ok(None)
    } else {
        Err(BridgeError::Forbidden)
    }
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
    #[serde(default)]
    parent_id: Option<String>,
    #[serde(default)]
    blocked_by: Vec<String>,
    #[serde(default)]
    acceptance_criteria: Vec<AcceptanceCriterion>,
    #[serde(default)]
    external_readonly: bool,
    #[serde(default)]
    needs_human: bool,
    #[serde(default)]
    milestone_id: Option<String>,
}

pub(crate) async fn handle_item_create(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: ItemCreateArgs = parse_args(raw)?;
    let project_slug = require_non_empty("project_slug", &args.project_slug)?;
    let title = require_non_empty("title", &args.title)?;
    let author_id = resolve_self_actor(args.author_id, caller, "author_id")?;
    let author_model = caller.effective_model(&author_id, args.author_model);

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
            author_model,
            pr_number: args.pr_number,
            pr_url: args.pr_url,
            branch: args.branch,
            head_sha: args.head_sha,
            checks_status: args.checks_status,
            is_draft: false,
            is_fork: false,
            parent_id: args.parent_id,
            blocked_by: args.blocked_by,
            acceptance_criteria: args.acceptance_criteria,
            external_readonly: args.external_readonly,
            needs_human: args.needs_human,
            milestone_id: args.milestone_id,
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await?;

    serde_json::to_value(item).map_err(|err| BridgeError::Storage(err.to_string()))
}

#[derive(Debug, Deserialize)]
struct ItemUpdateArgs {
    item_id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    kind: Option<ItemKind>,
    #[serde(default)]
    status: Option<ItemStatus>,
    #[serde(default)]
    priority: Option<Priority>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    external_id: Option<String>,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    head_sha: Option<String>,
    #[serde(default)]
    checks_status: Option<String>,
    #[serde(default)]
    parent_id: Option<String>,
    #[serde(default)]
    clear_parent: bool,
    #[serde(default)]
    blocked_by: Option<Vec<String>>,
    #[serde(default)]
    acceptance_criteria: Option<Vec<AcceptanceCriterion>>,
    #[serde(default)]
    needs_human: Option<bool>,
    #[serde(default)]
    milestone_id: Option<String>,
    #[serde(default)]
    clear_milestone: bool,
}

pub(crate) async fn handle_item_update(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: ItemUpdateArgs = parse_args(raw)?;
    let item_id = require_non_empty("item_id", &args.item_id)?;
    let updated = state
        .store
        .update_item(
            &item_id,
            UpdateItem {
                title: args.title,
                kind: args.kind,
                status: args.status,
                priority: args.priority,
                description: args.description,
                external_id: args.external_id,
                pr_number: None,
                pr_url: None,
                pr_state: None,
                branch: args.branch,
                head_sha: args.head_sha,
                checks_status: args.checks_status,
                is_draft: None,
                is_fork: None,
                has_conflicts: None,
                wake_author_on_conflicts: false,
                parent_id: args.parent_id,
                clear_parent: args.clear_parent,
                blocked_by: args.blocked_by,
                acceptance_criteria: args.acceptance_criteria,
                milestone_id: args.milestone_id,
                clear_milestone: args.clear_milestone,
                archived: None,
                needs_human: args.needs_human,
                author_id: None,
                author_model: bridge_core::AuthorModelPatch::Unchanged,
                from_github_sync: false,
                allow_checks_event: false,
                actor: Some(caller.session()),
            },
        )
        .await?;
    serde_json::to_value(updated).map_err(|err| BridgeError::Storage(err.to_string()))
}

#[derive(Debug, Default, Deserialize)]
struct HandoffArgs {
    #[serde(default, alias = "project_slug")]
    project: Option<String>,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    item_id: Option<String>,
    #[serde(default)]
    max_chars: Option<usize>,
}

async fn resolve_project_for_handoff(state: &McpState, slug: &str) -> BridgeResult<Project> {
    if let Some(proj) = state.store.get_project(slug).await? {
        return Ok(proj);
    }
    Ok(Project {
        id: format!("implicit-{slug}"),
        slug: slug.to_string(),
        name: slug.to_string(),
        repo: None,
        default_branch: "main".to_string(),
        goal: String::new(),
        codepaths: Vec::new(),
        conventions: String::new(),
        discord_channel_id: None,
        discord_webhook_url: None,
        icon_url: None,
        created_at: now_rfc3339(),
    })
}

async fn build_item_handoff_value(
    state: &McpState,
    item_id: &str,
    max_chars: Option<usize>,
) -> BridgeResult<Value> {
    let item = state
        .store
        .get_item(item_id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("work item '{item_id}'")))?;
    let project = resolve_project_for_handoff(state, &item.project_slug).await?;
    let parent = match item.parent_id.as_deref() {
        Some(pid) => state.store.get_item(pid).await?,
        None => None,
    };
    let all_items = state
        .store
        .list_items(ItemFilter {
            project_slug: Some(item.project_slug.clone()),
            ..Default::default()
        })
        .await?;
    let subtasks: Vec<_> = all_items
        .iter()
        .filter(|i| i.parent_id.as_deref() == Some(item.id.as_str()))
        .cloned()
        .collect();
    let blockers: Vec<_> = item
        .blocked_by
        .iter()
        .filter_map(|bid| all_items.iter().find(|i| &i.id == bid).cloned())
        .collect();
    let reviews = state.store.list_reviews(&item.id).await?;
    let messages = state
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some(item.project_slug.clone()),
            channel: Some(format!("item:{}", item.id)),
            limit: Some(MAX_MESSAGE_LIMIT),
            ..Default::default()
        })
        .await?;
    let packet = build_handoff_packet(
        &project,
        &HandoffScope::Item {
            item: &item,
            parent: parent.as_ref(),
            subtasks: &subtasks,
            blockers: &blockers,
            reviews: &reviews,
        },
        &messages,
        max_chars,
    );
    serde_json::to_value(packet).map_err(|err| BridgeError::Storage(err.to_string()))
}

pub(crate) async fn handle_handoff(state: &McpState, raw: Value) -> BridgeResult<Value> {
    let args: HandoffArgs = parse_args(raw)?;
    if let Some(item_id) = args
        .item_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return build_item_handoff_value(state, item_id, args.max_chars).await;
    }

    if let Some(thread_id) = args
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let thread = state.store.get_thread(thread_id).await?;
        let project = resolve_project_for_handoff(state, &thread.project_slug).await?;
        let messages = state
            .store
            .read_messages(ReadMessagesFilter {
                project_slug: Some(thread.project_slug.clone()),
                channel: Some(thread_channel(&thread.id)),
                limit: Some(MAX_MESSAGE_LIMIT),
                ..Default::default()
            })
            .await?;
        let packet = build_handoff_packet(
            &project,
            &HandoffScope::Thread { thread: &thread },
            &messages,
            args.max_chars,
        );
        return serde_json::to_value(packet).map_err(|err| BridgeError::Storage(err.to_string()));
    }

    let project_slug = args
        .project
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            BridgeError::InvalidInput(
                "provide 'item_id', 'thread_id', or 'project' (with optional 'channel')"
                    .to_string(),
            )
        })?;
    let channel = args
        .channel
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("general");
    let project = resolve_project_for_handoff(state, project_slug).await?;
    let messages = state
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some(project_slug.to_string()),
            channel: Some(channel.to_string()),
            limit: Some(MAX_MESSAGE_LIMIT),
            ..Default::default()
        })
        .await?;
    let packet = build_handoff_packet(
        &project,
        &HandoffScope::Channel { channel },
        &messages,
        args.max_chars,
    );
    serde_json::to_value(packet).map_err(|err| BridgeError::Storage(err.to_string()))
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
    milestone_id: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    compact: bool,
}

#[derive(Debug, Serialize)]
struct CompactWorkItem {
    id: String,
    project_slug: String,
    kind: ItemKind,
    status: ItemStatus,
    priority: Priority,
    title: String,
    assignee_id: Option<String>,
    pr_number: Option<u64>,
    pr_state: Option<bridge_core::PrState>,
    checks_status: Option<String>,
    has_conflicts: Option<bool>,
    milestone_id: Option<String>,
    parent_id: Option<String>,
    updated_at: String,
}

pub(crate) async fn handle_item_list(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: ItemListArgs = parse_args(raw)?;
    let filter = ItemFilter {
        project_slug: args.project_slug,
        kind: args.kind,
        status: args.status,
        priority: args.priority,
        assignee_id: args.assignee_id,
        milestone_id: args.milestone_id,
        limit: args.limit,
    };
    let reach = caller.reach(MemberRole::Viewer);
    let items = reach::list_items(state.store.as_ref(), &reach, filter).await?;

    if args.compact {
        let compact_items: Vec<CompactWorkItem> = items
            .into_iter()
            .map(|item| CompactWorkItem {
                id: item.id,
                project_slug: item.project_slug,
                kind: item.kind,
                status: item.status,
                priority: item.priority,
                title: item.title,
                assignee_id: item.assignee_id,
                pr_number: item.pr_number,
                pr_state: item.pr_state,
                checks_status: item.checks_status,
                has_conflicts: item.has_conflicts,
                milestone_id: item.milestone_id,
                parent_id: item.parent_id,
                updated_at: item.updated_at,
            })
            .collect();
        return Ok(json!({
            "count": compact_items.len(),
            "compact": true,
            "items": compact_items,
        }));
    }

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
            exclude_subagent_channels: false,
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

async fn caller_claim_session_and_stale(
    state: &McpState,
    caller: &McpCaller,
    item_id: &str,
) -> BridgeResult<(Option<String>, Option<String>)> {
    let claim_session = caller
        .mcp_session_id
        .as_deref()
        .map(|sid| format!("mcp:{sid}"));
    // Record an existing `mcp:<sid>` only if the transport has already closed it; matching it
    // inside the store transaction avoids a TOCTOU race if another session claims in between.
    let stale_claim_session = state
        .store
        .item_claim_session(item_id)
        .await?
        .filter(|sess| {
            sess.strip_prefix("mcp:")
                .is_some_and(|sid| !state.has_session(sid))
        });
    Ok((claim_session, stale_claim_session))
}

pub(crate) async fn handle_claim(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: ClaimArgs = parse_args(raw)?;
    let item_id = require_non_empty("item_id", &args.item_id)?;
    let agent_id = resolve_actor(args.agent_id, caller, "agent_id")?;
    let (claim_session, stale_claim_session) =
        caller_claim_session_and_stale(state, caller, &item_id).await?;

    let item = state
        .store
        .claim_item(ClaimItem {
            item_id,
            agent_id,
            lease_secs: args.lease_secs,
            note: args.note,
            force: args.force,
            claim_scope: None,
            claim_session,
            actor: Some(caller.session()),
            stale_claim_session,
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
    let (claim_session, stale_claim_session) =
        caller_claim_session_and_stale(state, caller, &item_id).await?;

    let item = state
        .store
        .release_item(ReleaseItem {
            item_id,
            agent_id,
            next_status: args.next_status,
            force: args.force,
            actor: Some(caller.session()),
            claim_session,
            stale_claim_session,
        })
        .await?;

    serde_json::to_value(item).map_err(|err| BridgeError::Storage(err.to_string()))
}

#[derive(Debug, Deserialize)]
struct MilestoneListArgs {
    #[serde(alias = "project")]
    project_slug: String,
}

pub(crate) async fn handle_milestone_list(state: &McpState, raw: Value) -> BridgeResult<Value> {
    let args: MilestoneListArgs = parse_args(raw)?;
    let project_slug = require_non_empty("project_slug", &args.project_slug)?;
    let milestones = state.store.list_milestones(&project_slug).await?;
    Ok(json!({
        "count": milestones.len(),
        "milestones": milestones,
    }))
}

#[derive(Debug, Deserialize)]
struct MilestoneUpsertArgs {
    #[serde(default)]
    milestone_id: Option<String>,
    #[serde(default, alias = "project")]
    project_slug: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    status: Option<MilestoneStatus>,
    #[serde(default)]
    target_date: Option<String>,
    #[serde(default)]
    sort_order: Option<i64>,
    #[serde(default)]
    auto_drive: Option<bool>,
}

pub(crate) async fn handle_milestone_upsert(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: MilestoneUpsertArgs = parse_args(raw)?;
    let is_owner_admin = caller.role.is_admin() && caller.member.is_none();
    let existing_id = args
        .milestone_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let milestone = if let Some(id) = existing_id {
        if args.auto_drive.is_some() && !is_owner_admin {
            return Err(BridgeError::Forbidden);
        }
        let clear_target_date = args
            .target_date
            .as_deref()
            .is_some_and(|d| d.trim().is_empty());
        state
            .store
            .update_milestone(
                &id,
                UpdateMilestone {
                    title: args.title,
                    description: args.description,
                    status: args.status,
                    target_date: args.target_date.filter(|_| !clear_target_date),
                    clear_target_date,
                    sort_order: args.sort_order,
                    auto_drive: args.auto_drive,
                },
            )
            .await?
    } else {
        if args.auto_drive == Some(true) && !is_owner_admin {
            return Err(BridgeError::Forbidden);
        }
        let project_slug =
            require_non_empty("project_slug", args.project_slug.as_deref().unwrap_or(""))?;
        let title = require_non_empty("title", args.title.as_deref().unwrap_or(""))?;
        state
            .store
            .create_milestone(CreateMilestone {
                project_slug,
                title,
                description: args.description.unwrap_or_default(),
                status: args.status,
                target_date: args.target_date,
                sort_order: args.sort_order,
                auto_drive: args.auto_drive.unwrap_or(false),
                created_by: caller.agent_id.clone(),
            })
            .await?
    };
    serde_json::to_value(milestone).map_err(|err| BridgeError::Storage(err.to_string()))
}
