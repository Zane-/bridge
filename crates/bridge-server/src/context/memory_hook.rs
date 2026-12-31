//! Built-in [`MemoryRecallHook`] adapting [`MemoryEngine`] into the generic [`ContextHook`]
//! contract (`memory.recall`).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bridge_core::{
    BridgeResult, ContextHook, ContextInjection, HookPhase, HookTraceItem, PreTurnContext,
    SessionLifecycleEvent, SessionLifecycleKind,
};
use serde_json::json;
use tracing::debug;

use crate::memory::{MemoryEngine, RecallRequest};

/// Stable registered identifier for the built-in Project Memory recall context hook.
pub const MEMORY_RECALL_HOOK_ID: &str = "memory.recall";

/// Prompt section header tag emitted by [`MemoryRecallHook`].
pub const MEMORY_RECALL_SECTION_TAG: &str = "PROJECT MEMORY";

const MEMORY_RECALL_DEFAULT_PRIORITY: u16 = 100;
const MEMORY_RECALL_DEFAULT_TIMEOUT_MS: u64 = 3_500;
const MEMORY_RECALL_DEFAULT_CHAR_BUDGET: usize = 10_000;
const MEMORY_RECALL_PHASES: &[HookPhase] = &[HookPhase::PreTurn, HookPhase::SessionEvent];

/// First-party [`ContextHook`] injecting pinned rules, hybrid-recalled ambient memories, and the
/// compact `[MEMORY INDEX]` directory before each agent turn.
#[derive(Debug, Clone)]
pub struct MemoryRecallHook {
    engine: Arc<MemoryEngine>,
}

impl MemoryRecallHook {
    /// Creates a [`MemoryRecallHook`] wrapping `engine`.
    #[must_use]
    pub fn new(engine: Arc<MemoryEngine>) -> Self {
        Self { engine }
    }
}

#[async_trait]
impl ContextHook for MemoryRecallHook {
    fn id(&self) -> &'static str {
        MEMORY_RECALL_HOOK_ID
    }

    fn display_name(&self) -> &'static str {
        "Project Memory Recall"
    }

    fn description(&self) -> &'static str {
        "Injects pinned and hybrid-recalled project memories before turn start."
    }

    fn phases(&self) -> &'static [HookPhase] {
        MEMORY_RECALL_PHASES
    }

    fn default_priority(&self) -> u16 {
        MEMORY_RECALL_DEFAULT_PRIORITY
    }

    fn default_timeout(&self) -> Duration {
        Duration::from_millis(MEMORY_RECALL_DEFAULT_TIMEOUT_MS)
    }

    fn default_char_budget(&self) -> usize {
        MEMORY_RECALL_DEFAULT_CHAR_BUDGET
    }

    async fn pre_turn(&self, ctx: &PreTurnContext) -> BridgeResult<Option<ContextInjection>> {
        let req = RecallRequest {
            project_slug: ctx.project_slug.clone(),
            query: ctx.query.clone(),
            agent_id: ctx.agent_id.clone(),
            mode: ctx.mode,
            touched_paths: ctx.touched_paths.clone(),
            known_pinned_revision: ctx.known_pinned_revision.clone(),
            recently_injected_ids: ctx.recently_injected_ids.clone(),
            run_id: ctx.run_id.clone(),
            record_telemetry: ctx.record_telemetry,
            refresh_repo_origin: false,
            include_hidden: false,
            ..RecallRequest::default()
        };

        let (resp, cache_hit) = self.engine.recall_with_cache_hit(&req).await?;

        let mut trace_items = Vec::with_capacity(resp.pinned.len() + resp.ambient.len());
        for pinned in &resp.pinned {
            trace_items.push(HookTraceItem {
                item_id: pinned.id.clone(),
                title: pinned.title.clone(),
                kind: "pinned".to_string(),
                score: None,
                reason: "pinned".to_string(),
            });
        }
        for hit in &resp.ambient {
            trace_items.push(HookTraceItem {
                item_id: hit.memory.id.clone(),
                title: hit.memory.title.clone(),
                kind: "ambient".to_string(),
                score: Some(hit.score),
                reason: hit.reason.clone(),
            });
        }

        let injected_memory_ids: Vec<String> = resp
            .ambient
            .iter()
            .map(|hit| hit.memory.id.clone())
            .collect();
        let meta = json!({
            "pinned_revision": resp.pinned_revision,
            "injected_memory_ids": injected_memory_ids,
            "pinned_count": resp.pinned.len(),
            "ambient_count": resp.ambient.len(),
        });

        let has_prompt = !resp.prompt_section.trim().is_empty();
        let has_items = !resp.pinned.is_empty() || !resp.ambient.is_empty();
        let preserving_resume_revision = ctx
            .known_pinned_revision
            .as_deref()
            .is_some_and(|rev| !rev.trim().is_empty());

        if !has_prompt && !has_items && !preserving_resume_revision {
            return Ok(None);
        }

        Ok(Some(ContextInjection {
            hook_id: MEMORY_RECALL_HOOK_ID.to_string(),
            section_tag: MEMORY_RECALL_SECTION_TAG.to_string(),
            priority: self.default_priority(),
            char_budget: self.default_char_budget(),
            content: if has_prompt {
                resp.prompt_section
            } else {
                String::new()
            },
            trace_items,
            cache_hit,
            meta,
        }))
    }

    async fn on_session_event(&self, event: &SessionLifecycleEvent) -> BridgeResult<()> {
        match event.kind {
            SessionLifecycleKind::Shutdown => {
                // Query-embedding cache flush is orchestrated by `CacheLifecycleRegistry`.
                Ok(())
            }
            other => {
                debug!(
                    hook_id = MEMORY_RECALL_HOOK_ID,
                    event = %other,
                    project = %event.project_slug,
                    session_id = ?event.session_id,
                    agent_id = ?event.agent_id,
                    run_id = ?event.run_id,
                    reason = ?event.reason,
                    "memory.recall observed session lifecycle event"
                );
                Ok(())
            }
        }
    }
}
