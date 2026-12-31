//! Generic Context Lifecycle Hook engine (`ContextHookRegistry`) and built-in
//! `MemoryRecallHook` implementation.

pub mod memory_hook;
pub mod registry;

pub use memory_hook::{MEMORY_RECALL_HOOK_ID, MEMORY_RECALL_SECTION_TAG, MemoryRecallHook};
pub use registry::ContextHookRegistry;
