//! First-class **"Debug with Agent"** workflow (`POST /api/flows/runs/{run_id}/debug` &
//! `bridge_flow_run_debug`).
//!
//! Assembles a secret-redacted [`bridge_core::FlowDebugContext`] for a failed/inspected run,
//! creates (or reuses an open) Bridge [`bridge_core::ForumThread`] in `category = "flows"` tagged
//! `flow-debug`, posts a rich diagnostic prompt instructing the agent to analyze and either patch
//! the Flow draft or doctor a code fix, records `debug_thread_id` on `flow_runs`, and wakes the
//! target agent via `@mention`.

use bridge_core::{
    AgentRole, BridgeError, BridgeResult, CreateThread, FLOW_DEBUG_EXTERNAL_REF_PREFIX,
    FlowRegistry, MessageSource, PostMessage, SYSTEM_AUTHOR_ID, THREAD_CATEGORY_FLOWS,
    THREAD_TAG_FLOW_DEBUG, now_utc, redact_secrets, thread_channel,
};
use serde::{Deserialize, Serialize};

use crate::state::AppState;

/// Input parameters for [`debug_failed_run`].
#[derive(Debug, Clone, Default, Deserialize)]
pub struct DebugRunRequest {
    /// Optional explicit step ID to focus on (defaults to `run.failed_step_id`).
    #[serde(default)]
    pub step_id: Option<String>,
    /// Optional explicit agent handle to `@mention` and wake.
    #[serde(default)]
    pub agent_id: Option<String>,
    /// When `true`, always opens a brand-new debug thread even if `run.debug_thread_id` exists.
    #[serde(default)]
    pub force_new: bool,
    /// Optional operator context appended to the diagnostic prompt.
    #[serde(default)]
    pub note: Option<String>,
}

/// Structured response returned by `POST /api/flows/runs/{run_id}/debug` and
/// `bridge_flow_run_debug`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DebugRunResult {
    /// Linked Bridge debug thread ID (`/thread/<thread_id>`).
    pub thread_id: String,
    /// Diagnosed `FlowRun` ID.
    pub run_id: String,
    /// String message ID (`seq`) of the diagnostic post in `thread:<thread_id>`.
    pub message_id: String,
    /// Numeric sequence number of the diagnostic post.
    pub message_seq: i64,
    /// `true` when an existing open debug thread on this run was reused.
    pub reused: bool,
    /// Resolved agent handle pinged in the thread, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
}

/// Creates (or reuses) a Bridge agent debug thread for `run_id` preloaded with secret-redacted
/// failed-run context (Flow YAML, failed step definition, raw expressions vs resolved inputs,
/// error payload, execution trace, and upstream outputs) and wakes the assigned agent.
///
/// # Errors
/// Returns [`BridgeError::NotFound`] if `run_id` does not exist, or store errors.
#[allow(clippy::too_many_lines)]
pub async fn debug_failed_run(
    state: &AppState,
    run_id: &str,
    actor_id: &str,
    req: DebugRunRequest,
) -> BridgeResult<DebugRunResult> {
    let clean_run_id = run_id.trim();
    if clean_run_id.is_empty() {
        return Err(BridgeError::InvalidInput("run_id is required".to_string()));
    }

    let step_filter = req
        .step_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut ctx = state
        .store
        .build_flow_run_debug_context(clean_run_id, step_filter)
        .await?;

    // Enrich with embedded/project YAML+Markdown block source if missing from store context.
    if ctx.failed_block_markdown.is_none()
        && let Some(ref block_id) = ctx.failed_block_id
        && let Ok(mut reg) = FlowRegistry::load_embedded()
    {
        if let Ok(stored) = state
            .store
            .list_flow_blocks(&ctx.run.project_slug, None)
            .await
        {
            reg.overlay_stored_blocks(&stored);
        }
        if let Some(def) = reg.get_block(block_id) {
            ctx.failed_block_markdown = Some(redact_secrets(&def.markdown));
        }
    }

    let resolved_agent =
        resolve_debug_agent(state, &ctx.run.project_slug, req.agent_id.as_deref()).await;
    let mentions: Vec<String> = resolved_agent.clone().into_iter().collect();

    let mut prompt = ctx.format_diagnostic_prompt(resolved_agent.as_deref());
    if let Some(ref block_md) = ctx.failed_block_markdown
        && !block_md.trim().is_empty()
    {
        prompt.push_str("\n### Failed Block Definition (YAML+Markdown)\n```markdown\n");
        prompt.push_str(block_md.trim());
        prompt.push_str("\n```\n");
    }
    if let Some(note) = req.note.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        prompt.push_str("\n### Operator Note\n");
        prompt.push_str(&redact_secrets(note));
        prompt.push('\n');
    }
    let prompt = redact_secrets(&prompt);

    // Reuse an existing open debug thread unless `force_new` is requested.
    if !req.force_new
        && let Some(existing_tid) = ctx
            .run
            .debug_thread_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        && let Ok(existing_thread) = state.store.get_thread(existing_tid).await
        && !existing_thread.locked
    {
        let followup_body = if req.note.is_some() || step_filter.is_some() {
            prompt
        } else {
            let ping = resolved_agent
                .as_deref()
                .map_or_else(String::new, |a| format!("@{a} "));
            format!(
                "{ping}Re-opening diagnostic focus on failed run `{}` (step `{}`).",
                ctx.run.id, ctx.failed_step_id
            )
        };
        let msg = state
            .store
            .post_message(PostMessage {
                project_slug: ctx.run.project_slug.clone(),
                channel: thread_channel(&existing_thread.id),
                author_id: resolve_thread_author(actor_id),
                author_display: None,
                author_role: Some(AgentRole::Admin),
                body: followup_body,
                mentions,
                source: MessageSource::Web,
                external_ref: Some(format!(
                    "{}{}:reopen:{}",
                    FLOW_DEBUG_EXTERNAL_REF_PREFIX,
                    ctx.run.id,
                    now_utc().as_nanosecond()
                )),
            })
            .await?;
        return Ok(DebugRunResult {
            thread_id: existing_thread.id,
            run_id: ctx.run.id,
            message_id: msg.seq.to_string(),
            message_seq: msg.seq,
            reused: true,
            agent_id: resolved_agent,
        });
    }

    let thread_title = format!(
        "Debug Flow Failure: {} ({})",
        ctx.flow_name, ctx.failed_step_id
    );
    let author_id = resolve_thread_author(actor_id);
    let thread = state
        .store
        .create_thread(CreateThread {
            project_slug: ctx.run.project_slug.clone(),
            title: thread_title,
            body: prompt.clone(),
            category: Some(THREAD_CATEGORY_FLOWS.to_string()),
            author_id: author_id.clone(),
            author_model: None,
            tags: vec![
                THREAD_TAG_FLOW_DEBUG.to_string(),
                ctx.run.flow_id.clone(),
                ctx.run.id.clone(),
            ],
            pinned: false,
        })
        .await?;

    let msg = state
        .store
        .post_message(PostMessage {
            project_slug: ctx.run.project_slug.clone(),
            channel: thread_channel(&thread.id),
            author_id,
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: prompt,
            mentions,
            source: MessageSource::Web,
            external_ref: Some(format!(
                "{}{}:{}:{}",
                FLOW_DEBUG_EXTERNAL_REF_PREFIX,
                ctx.run.id,
                ctx.failed_step_id,
                now_utc().as_nanosecond()
            )),
        })
        .await?;

    state
        .store
        .set_flow_run_debug_thread(&ctx.run.id, &thread.id)
        .await?;

    Ok(DebugRunResult {
        thread_id: thread.id,
        run_id: ctx.run.id,
        message_id: msg.seq.to_string(),
        message_seq: msg.seq,
        reused: false,
        agent_id: resolved_agent,
    })
}

fn resolve_thread_author(actor_id: &str) -> String {
    let trimmed = actor_id.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(SYSTEM_AUTHOR_ID) {
        "bridge-flows".to_string()
    } else {
        trimmed.to_string()
    }
}

async fn resolve_debug_agent(
    state: &AppState,
    project_slug: &str,
    explicit: Option<&str>,
) -> Option<String> {
    if let Some(agent) = explicit
        .map(str::trim)
        .map(|a| a.trim_start_matches('@'))
        .filter(|a| !a.is_empty())
    {
        return Some(agent.to_string());
    }
    if let Ok(settings) = state.store.list_project_dispatch_settings().await
        && let Some(lead) = settings
            .into_iter()
            .find(|s| s.project_slug.eq_ignore_ascii_case(project_slug))
            .and_then(|s| s.lead_agent)
            .map(|a| a.trim().to_string())
            .filter(|a| !a.is_empty())
    {
        return Some(lead);
    }
    if let Ok(agents) = state.store.list_agents().await
        && let Some(found) = agents.into_iter().find(|a| {
            !a.agent_id.trim().is_empty()
                && !a.agent_id.eq_ignore_ascii_case(SYSTEM_AUTHOR_ID)
                && !a.model.trim().is_empty()
        })
    {
        return Some(found.agent_id);
    }
    None
}
