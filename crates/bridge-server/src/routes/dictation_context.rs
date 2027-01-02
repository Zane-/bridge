//! Sanitization and best-effort Hub store context enrichment for `POST /api/dictation/polish`.

use std::collections::BTreeSet;

use bridge_core::{AgentPresence, ItemFilter, ItemStatus, MemberRole, ReadMessagesFilter};
use bridge_mcp::{McpCaller, reach};

use super::dictation::{
    DictationPolishRequest, MAX_RAW_TEXT_BYTES, PolishAgentHint, PolishMessageContext,
};
use crate::routes::clean_opt;
use crate::state::AppState;

const MAX_RECENT_MESSAGES: usize = 10;
const MAX_MESSAGE_BODY_CHARS: usize = 320;
const MAX_SENDER_CHARS: usize = 64;
const MAX_DRAFT_PREFIX_CHARS: usize = 400;
const MAX_AGENTS: usize = 64;
const MAX_CANDIDATES: usize = 120;
const MAX_CANDIDATE_CHARS: usize = 120;
const MAX_ALTERNATIVES: usize = 6;
const MAX_OPEN_ITEMS: usize = 12;
const MAX_OPEN_ITEM_CHARS: usize = 160;

/// Sanitized, Hub-enriched context shared across local and LLM polishers.
#[derive(Debug, Default, Clone)]
pub(crate) struct PolishContext {
    pub(crate) draft_prefix: Option<String>,
    pub(crate) project_slug: Option<String>,
    pub(crate) channel: Option<String>,
    pub(crate) recent_messages: Vec<PolishMessageContext>,
    pub(crate) agents: Vec<PolishAgentHint>,
    pub(crate) candidates: Vec<String>,
    pub(crate) alternatives: Vec<String>,
    pub(crate) open_items: Vec<String>,
}

/// Caps, trims, and UTF-8-safely truncates client-supplied context fields.
#[must_use]
pub(crate) fn sanitize_context(req: &DictationPolishRequest) -> PolishContext {
    let start_idx = req
        .recent_messages
        .len()
        .saturating_sub(MAX_RECENT_MESSAGES);
    let recent_messages = req.recent_messages[start_idx..]
        .iter()
        .filter_map(|msg| {
            let body = truncate_chars(msg.body.trim(), MAX_MESSAGE_BODY_CHARS);
            (!body.is_empty()).then(|| PolishMessageContext {
                sender: clean_opt(msg.sender.clone()).map(|s| truncate_chars(&s, MAX_SENDER_CHARS)),
                body,
            })
        })
        .collect();

    let mut agents = Vec::new();
    let mut seen_agents = BTreeSet::new();
    for agent in req.agents.iter().take(MAX_AGENTS) {
        let id = agent.agent_id.trim();
        if !id.is_empty() && seen_agents.insert(id.to_ascii_lowercase()) {
            agents.push(PolishAgentHint {
                agent_id: truncate_chars(id, MAX_SENDER_CHARS),
                display_name: clean_opt(agent.display_name.clone())
                    .map(|d| truncate_chars(&d, MAX_SENDER_CHARS)),
            });
        }
    }

    let mut candidates = Vec::new();
    let mut seen_candidates = BTreeSet::new();
    for cand in &req.candidates {
        push_candidate(&mut candidates, &mut seen_candidates, cand);
    }

    let mut alternatives = Vec::new();
    let mut seen_alts = BTreeSet::new();
    for alt in &req.alternatives {
        if alternatives.len() >= MAX_ALTERNATIVES {
            break;
        }
        let cleaned = truncate_chars(alt.trim(), MAX_RAW_TEXT_BYTES.min(4_096));
        if !cleaned.is_empty() && seen_alts.insert(cleaned.to_ascii_lowercase()) {
            alternatives.push(cleaned);
        }
    }

    PolishContext {
        draft_prefix: clean_opt(req.draft_prefix.clone())
            .map(|p| tail_chars(&p, MAX_DRAFT_PREFIX_CHARS)),
        project_slug: clean_opt(req.project_slug.clone()),
        channel: clean_opt(req.channel.clone()),
        recent_messages,
        agents,
        candidates,
        alternatives,
        open_items: Vec::new(),
    }
}

/// Best-effort Hub store context enrichment respecting caller project reach.
pub(crate) async fn enrich_context(state: &AppState, caller: &McpCaller, ctx: &mut PolishContext) {
    let Some(project_slug) = ctx.project_slug.clone() else {
        return;
    };
    let reach = caller.reach(MemberRole::Viewer);
    if !reach.includes(&project_slug) {
        return;
    }

    let need_messages = ctx.recent_messages.is_empty();
    let store = state.store.as_ref();
    let msg_filter = ReadMessagesFilter {
        project_slug: Some(project_slug.clone()),
        channel: ctx.channel.clone(),
        limit: Some(MAX_RECENT_MESSAGES),
        exclude_subagent_channels: true,
        ..Default::default()
    };
    let item_filter = ItemFilter {
        project_slug: Some(project_slug.clone()),
        limit: Some(50),
        ..Default::default()
    };

    let (agents_res, project_res, messages_res, items_res) = tokio::join!(
        store.list_agents(),
        store.get_project(&project_slug),
        async {
            if need_messages {
                reach::read_messages(store, &reach, msg_filter).await
            } else {
                Ok(Vec::new())
            }
        },
        reach::list_items(store, &reach, item_filter),
    );

    if let Ok(hub_agents) = agents_res {
        merge_hub_agents(&mut ctx.agents, hub_agents);
    }

    let mut seen: BTreeSet<String> = ctx
        .candidates
        .iter()
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if let Ok(Some(project)) = project_res {
        push_candidate(&mut ctx.candidates, &mut seen, &project.default_branch);
        push_candidate(&mut ctx.candidates, &mut seen, &project.slug);
        for path in &project.codepaths {
            push_candidate(&mut ctx.candidates, &mut seen, path);
        }
    }
    if need_messages && let Ok(messages) = messages_res {
        let start = messages.len().saturating_sub(MAX_RECENT_MESSAGES);
        for msg in &messages[start..] {
            let body = truncate_chars(msg.body.trim(), MAX_MESSAGE_BODY_CHARS);
            if !body.is_empty() {
                let sender = clean_opt(msg.author_display.clone())
                    .or_else(|| (!msg.author_id.trim().is_empty()).then(|| msg.author_id.clone()))
                    .map(|s| truncate_chars(&s, MAX_SENDER_CHARS));
                ctx.recent_messages
                    .push(PolishMessageContext { sender, body });
            }
        }
    }
    if let Ok(items) = items_res {
        for item in items
            .into_iter()
            .filter(|it| !matches!(it.status, ItemStatus::Merged | ItemStatus::Closed))
        {
            if let Some(ref branch) = item.branch {
                push_candidate(&mut ctx.candidates, &mut seen, branch);
            }
            if let Some(ref ext_id) = item.external_id {
                push_candidate(&mut ctx.candidates, &mut seen, ext_id);
            }
            if ctx.open_items.len() < MAX_OPEN_ITEMS {
                let summary = match item
                    .branch
                    .as_deref()
                    .map(str::trim)
                    .filter(|b| !b.is_empty())
                {
                    Some(branch) => format!("{} ({branch})", item.title.trim()),
                    None => item.title.trim().to_string(),
                };
                let summary = truncate_chars(&summary, MAX_OPEN_ITEM_CHARS);
                if !summary.is_empty() {
                    ctx.open_items.push(summary);
                }
            }
        }
    }
}

fn merge_hub_agents(dest: &mut Vec<PolishAgentHint>, hub_agents: Vec<AgentPresence>) {
    for agent in hub_agents {
        let id = agent.agent_id.trim();
        if id.is_empty() {
            continue;
        }
        let display = (!agent.display_name.trim().is_empty())
            .then(|| truncate_chars(agent.display_name.trim(), MAX_SENDER_CHARS));
        if let Some(existing) = dest
            .iter_mut()
            .find(|a| a.agent_id.eq_ignore_ascii_case(id))
        {
            if existing.display_name.is_none() {
                existing.display_name = display;
            }
            continue;
        }
        if dest.len() >= MAX_AGENTS {
            break;
        }
        dest.push(PolishAgentHint {
            agent_id: truncate_chars(id, MAX_SENDER_CHARS),
            display_name: display,
        });
    }
}

fn push_candidate(candidates: &mut Vec<String>, seen: &mut BTreeSet<String>, raw: &str) {
    if candidates.len() >= MAX_CANDIDATES {
        return;
    }
    let trimmed = truncate_chars(raw.trim(), MAX_CANDIDATE_CHARS);
    if !trimmed.is_empty() && seen.insert(trimmed.to_ascii_lowercase()) {
        candidates.push(trimmed);
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        Some((idx, _)) => text[..idx].to_string(),
        None => text.to_string(),
    }
}

fn tail_chars(text: &str, max_chars: usize) -> String {
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_string();
    }
    match text.char_indices().nth(total - max_chars) {
        Some((idx, _)) => text[idx..].to_string(),
        None => String::new(),
    }
}
