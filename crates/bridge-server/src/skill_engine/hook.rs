//! Built-in [`SkillTriggerHook`] (`skills.trigger`): injects relevant `triggered` skills before
//! a turn via YAML `paths` / `keywords` / `error_patterns` and dedicated skill embeddings.
//!
//! `always` skills are injected by the mode selector (`select_skills_for_mode`), so this hook
//! skips them (zero duplication); `manual` skills never auto-fire. When nothing fires the hook
//! returns `Ok(None)`, adding zero prompt clutter to unrelated turns.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bridge_core::{
    BridgeResult, ContextHook, ContextInjection, DEFAULT_SKILLS_PROMPT_CHAR_BUDGET, HookPhase,
    HookTraceItem, PreTurnContext,
};
use serde_json::json;

use crate::skill_engine::{SkillEngine, SkillTurnInput};

/// Stable registered identifier for the built-in skill trigger context hook.
pub const SKILL_TRIGGER_HOOK_ID: &str = "skills.trigger";

/// Prompt section tag emitted by [`SkillTriggerHook`].
pub const SKILL_TRIGGER_SECTION_TAG: &str = "TRIGGERED SKILLS";

const SKILL_TRIGGER_DEFAULT_PRIORITY: u16 = 80;
const SKILL_TRIGGER_DEFAULT_TIMEOUT_MS: u64 = 2_500;
const SKILL_TRIGGER_PHASES: &[HookPhase] = &[HookPhase::PreTurn];

/// First-party [`ContextHook`] activating relevant `triggered` skills for a turn.
#[derive(Debug, Clone)]
pub struct SkillTriggerHook {
    engine: Arc<SkillEngine>,
}

impl SkillTriggerHook {
    /// Creates a [`SkillTriggerHook`] backed by `engine`.
    #[must_use]
    pub const fn new(engine: Arc<SkillEngine>) -> Self {
        Self { engine }
    }
}

#[async_trait]
impl ContextHook for SkillTriggerHook {
    fn id(&self) -> &'static str {
        SKILL_TRIGGER_HOOK_ID
    }

    fn display_name(&self) -> &'static str {
        "Triggered Skills"
    }

    fn description(&self) -> &'static str {
        "Activates relevant triggered skills via YAML paths, keywords, error patterns, and \
         dedicated skill embeddings."
    }

    fn phases(&self) -> &'static [HookPhase] {
        SKILL_TRIGGER_PHASES
    }

    fn default_priority(&self) -> u16 {
        SKILL_TRIGGER_DEFAULT_PRIORITY
    }

    fn default_timeout(&self) -> Duration {
        Duration::from_millis(SKILL_TRIGGER_DEFAULT_TIMEOUT_MS)
    }

    fn default_char_budget(&self) -> usize {
        DEFAULT_SKILLS_PROMPT_CHAR_BUDGET
    }

    async fn pre_turn(&self, ctx: &PreTurnContext) -> BridgeResult<Option<ContextInjection>> {
        if ctx.query.trim().is_empty() && ctx.touched_paths.is_empty() {
            return Ok(None);
        }
        let input = SkillTurnInput {
            query: ctx.query.clone(),
            mode: ctx.mode,
            touched_paths: ctx.touched_paths.clone(),
            max_triggered: None,
            include_always: false,
        };
        let evaluation = self
            .engine
            .evaluate(&ctx.project_slug, &input, false)
            .await?;
        if evaluation.triggered.is_empty() || evaluation.triggered_prompt_section.trim().is_empty()
        {
            return Ok(None);
        }

        let trace_items: Vec<HookTraceItem> = evaluation
            .triggered
            .iter()
            .map(|m| HookTraceItem {
                item_id: m.skill_id.clone(),
                title: m.name.clone(),
                kind: "skill".to_string(),
                score: Some(m.score),
                reason: m.reason.clone(),
            })
            .collect();
        let triggered_ids: Vec<&str> = evaluation
            .triggered
            .iter()
            .map(|m| m.skill_id.as_str())
            .collect();
        let meta = json!({
            "triggered_skill_ids": triggered_ids,
            "triggered_count": evaluation.triggered.len(),
            "evaluated_count": evaluation.response.evaluated_count,
            "embedding_mode": evaluation.response.embedding_mode,
        });

        Ok(Some(ContextInjection {
            hook_id: SKILL_TRIGGER_HOOK_ID.to_string(),
            section_tag: SKILL_TRIGGER_SECTION_TAG.to_string(),
            priority: self.default_priority(),
            char_budget: self.default_char_budget(),
            content: evaluation.triggered_prompt_section,
            trace_items,
            cache_hit: evaluation.cache_hit,
            meta,
        }))
    }
}
