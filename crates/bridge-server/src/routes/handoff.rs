//! REST handler for budgeted, provenance-preserving portable handoff packets (`GET /api/handoff`).

use axum::Json;
use axum::extract::{Extension, Query, State};
use bridge_core::{
    BridgeError, HandoffPacket, HandoffScope, ItemFilter, MAX_MESSAGE_LIMIT, Project,
    ReadMessagesFilter, build_handoff_packet, now_rfc3339, thread_channel,
};
use bridge_mcp::McpCaller;
use serde::Deserialize;

use crate::error::ApiResult;
use crate::routes::{clean_opt, extract_caller};
use crate::state::AppState;

#[derive(Debug, Default, Deserialize)]
pub struct HandoffQuery {
    #[serde(default, alias = "project_slug")]
    pub project: Option<String>,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub item_id: Option<String>,
    #[serde(default)]
    pub max_chars: Option<usize>,
}

async fn resolve_project(state: &AppState, slug: &str) -> Result<Project, BridgeError> {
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

/// `GET /api/handoff`
///
/// Builds a portable, char-budgeted markdown handoff packet for a channel, forum thread, or work item.
pub async fn get_handoff(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<HandoffQuery>,
) -> ApiResult<Json<HandoffPacket>> {
    let _caller = extract_caller(caller_ext)?;

    if let Some(item_id) = clean_opt(query.item_id) {
        let item = state
            .store
            .get_item(&item_id)
            .await?
            .ok_or_else(|| BridgeError::NotFound(format!("work item '{item_id}'")))?;
        let project = resolve_project(&state, &item.project_slug).await?;
        let parent = match item.parent_id.as_deref() {
            Some(pid) => state.store.get_item(pid).await?,
            None => None,
        };
        let all_project_items = state
            .store
            .list_items(ItemFilter {
                project_slug: Some(item.project_slug.clone()),
                ..Default::default()
            })
            .await?;
        let subtasks: Vec<_> = all_project_items
            .iter()
            .filter(|cand| cand.parent_id.as_deref() == Some(item.id.as_str()))
            .cloned()
            .collect();
        let blockers: Vec<_> = item
            .blocked_by
            .iter()
            .filter_map(|bid| all_project_items.iter().find(|i| &i.id == bid).cloned())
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
            query.max_chars,
        );
        return Ok(Json(packet));
    }

    if let Some(thread_id) = clean_opt(query.thread_id) {
        let thread = state.store.get_thread(&thread_id).await?;
        let project = resolve_project(&state, &thread.project_slug).await?;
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
            query.max_chars,
        );
        return Ok(Json(packet));
    }

    let project_slug = clean_opt(query.project).ok_or_else(|| {
        BridgeError::InvalidInput(
            "provide 'item_id', 'thread_id', or 'project' (with optional 'channel')".to_string(),
        )
    })?;
    let channel = clean_opt(query.channel).unwrap_or_else(|| "general".to_string());
    let project = resolve_project(&state, &project_slug).await?;
    let messages = state
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some(project_slug),
            channel: Some(channel.clone()),
            limit: Some(MAX_MESSAGE_LIMIT),
            ..Default::default()
        })
        .await?;
    let packet = build_handoff_packet(
        &project,
        &HandoffScope::Channel { channel: &channel },
        &messages,
        query.max_chars,
    );
    Ok(Json(packet))
}
