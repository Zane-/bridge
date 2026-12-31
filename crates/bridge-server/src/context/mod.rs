//! Generic Context Lifecycle Hook engine (`ContextHookRegistry`) and built-in
//! `MemoryRecallHook`, `CheckpointHook`, and `AutoCaptureHook` implementations (the
//! `SkillTriggerHook` lives in [`crate::skill_engine`]).

use std::sync::Arc;

use tracing::warn;

use crate::memory::MemoryEngine;
use crate::skill_engine::{SKILL_TRIGGER_HOOK_ID, SkillEngine, SkillTriggerHook};

pub mod capture_hook;
pub mod checkpoint_hook;
pub mod memory_hook;
pub mod registry;

pub use capture_hook::{
    AUTO_CAPTURE_HOOK_ID, AutoCaptureHook, CaptureCandidate, CaptureClassifier,
    RuleBasedCaptureClassifier,
};
pub use checkpoint_hook::{CHECKPOINT_HOOK_ID, CheckpointHook};
pub use memory_hook::{MEMORY_RECALL_HOOK_ID, MEMORY_RECALL_SECTION_TAG, MemoryRecallHook};
pub use registry::ContextHookRegistry;

/// Registers the built-in context hooks (`skills.trigger`, `memory.recall`,
/// `memory.checkpoint`, and `memory.auto_capture`) onto `registry` in deterministic order.
pub fn register_builtin_context_hooks(
    registry: &ContextHookRegistry,
    memory_engine: Arc<MemoryEngine>,
    skill_engine: Arc<SkillEngine>,
) {
    let builtins: [(&str, Arc<dyn bridge_core::ContextHook>); 4] = [
        (
            SKILL_TRIGGER_HOOK_ID,
            Arc::new(SkillTriggerHook::new(skill_engine)),
        ),
        (
            MEMORY_RECALL_HOOK_ID,
            Arc::new(MemoryRecallHook::new(Arc::clone(&memory_engine))),
        ),
        (
            CHECKPOINT_HOOK_ID,
            Arc::new(CheckpointHook::new(Arc::clone(&memory_engine))),
        ),
        (
            AUTO_CAPTURE_HOOK_ID,
            Arc::new(AutoCaptureHook::new(memory_engine)),
        ),
    ];
    for (hook_id, hook) in builtins {
        if let Err(err) = registry.register(hook) {
            warn!(
                hook_id = %hook_id,
                error = %err,
                "failed to register built-in context hook"
            );
        }
    }
}
