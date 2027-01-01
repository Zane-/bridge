//! Bridge Auto-Routing Session Dispatcher (`bridge-dispatch`).
//!
//! Routes authenticated Bridge messages (`web`/`mcp` from `admin`/`agent`) to scoped, resumable
//! CLI sessions (`ClaudeDriver`, `AgyDriver`, `MockDriver`) with strict provenance gating,
//! record-first Hub claims, interactive waiter stand-down, bounce caps, and turn/idle rotation.

pub mod agy_stream;
pub mod call_output;
pub mod call_session;
pub mod call_session_agy;
pub mod config;
pub mod driver;
pub mod hub_client;
pub mod lease_shims;
pub mod models;
pub mod prompt;
pub mod router;
mod run_live;
pub mod run_stream;
pub mod runner;
pub mod worktree;

pub use agy_stream::{
    AgyTranscriptParser, default_agy_brain_dir, prompt_fingerprint, transcript_path_for_session,
};
pub use config::{
    AgentDispatchConfig, CLAUDE_WORKTREE_EDIT_CORE_TOOLS, ConfigError,
    DEFAULT_CLAUDE_READ_REVIEW_TOOLS, DEFAULT_CLAUDE_WORKTREE_EDIT_TOOLS, DEFAULT_DAILY_TURN_CAP,
    DEFAULT_DISPATCH_HUB_URL, DEFAULT_DISPATCH_WAITER_GRACE_SECS, DEFAULT_MAX_AGENT_BOUNCES,
    DEFAULT_MAX_CONCURRENT, DEFAULT_POLL_INTERVAL_SECS, DEFAULT_ROTATE_AFTER_IDLE_SECS,
    DEFAULT_ROTATE_AFTER_TURNS, DEFAULT_TURN_TIMEOUT_SECS, DispatchConfig, DriverRuntime,
    EffectiveProjectPolicy, PERMITTED_READ_REVIEW_TOOLS, PERMITTED_WORKTREE_EDIT_TOOLS,
    ProjectDispatchConfig, ProjectMergePolicy, registered_dispatch_harnesses, starter_config_toml,
};
pub use driver::{
    AgentDriver, AgyDriver, CLAUDE_READ_ONLY_DISALLOWED_TOOLS, CLAUDE_READ_ONLY_TOOLS,
    CLAUDE_WORKTREE_EDIT_DISALLOWED_TOOLS, CLAUDE_WORKTREE_EDIT_TOOLS, ClaudeDriver, CommandSpec,
    DriverError, DriverTurnOutput, DriverTurnRequest, MockDriver, ParsedCliOutput, TurnHooks,
    build_agy_read_only_settings_json, build_agy_read_only_settings_json_with_git_dir,
    build_agy_worktree_edit_settings_json, build_agy_worktree_edit_settings_json_with_extra_dirs,
    build_agy_worktree_edit_settings_json_with_git_dir,
    build_agy_worktree_edit_settings_json_with_options,
    build_agy_worktree_edit_settings_json_with_toolchains, build_bridge_only_mcp_json,
    build_bridge_only_mcp_json_for_profile, build_bridge_only_mcp_json_for_run, driver_for_agent,
    execute_command_spec, execute_command_spec_with_hooks, parse_cli_json_output,
    usage_from_result,
};
pub use hub_client::{
    CallCredential, DispatchSnapshot, DispatchedHeaders, HubClient, PreTurnContextOutcome,
    RecallProjectMemoriesRequest, WORKER_ID_HEADER, parse_sse_frame,
};
pub use lease_shims::{
    LEASE_SHIM_TOOLS, LEASE_SHIM_UNITS, TurnLeaseEnv, ensure_lease_shims,
    lease_shim_dir_for_worktree_root, lease_socket_path_for_worktree_root, prepend_path_dir,
    resolve_bridge_binary,
};
pub use models::{curated_model_catalog_for_config, discover_model_catalog};
pub use prompt::{TurnPromptInput, build_turn_prompt};
pub use router::{
    LeadRouting, ResolvedScope, RoutePolicyDecision, SkipReason, TriggerDecision, WaiterStandDown,
    evaluate_route_policy, evaluate_trigger, evaluate_trigger_with_wake_mode,
    evaluate_waiter_standdown, extract_pr_numbers, has_active_waiter, infer_turn_skill_mode,
    is_bridge_system_message, is_bridge_system_orch_steer, is_bridge_system_subagent_read_wakeup,
    is_bridge_system_work_wakeup, is_trusted_role, is_trusted_source, message_names_agent,
    message_requests_read_only_mode, message_targets_agent, resolve_lead_routing, resolve_scope,
    resolve_turn_model_selection, resolve_turn_permission_profile,
    resolve_turn_permission_profile_for_message, resolve_turn_permission_profile_for_project,
    resolve_turn_phase, skill_mode_for_turn_phase,
};
pub use run_stream::{claude_stream_events, final_usage};
pub use runner::{
    AgentMessageProgress, DispatchReloader, DispatchStats, DispatcherRunner,
    MAX_MEMORY_RECALL_QUERY_CHARS, MAX_POST_TURN_SUMMARY_CHARS, MAX_RECENTLY_INJECTED_MEMORY_IDS,
    MEMORY_RECALL_HOOK_ID, MemoryInjectionMeta, ReloadOutcome, RunOptions, SessionMemoryState,
    TurnContextOutcome, apply_subagent_model_overrides, build_memory_recall_query,
    build_post_turn_trigger_summary, build_tool_command_approval_options,
    classify_agent_message_progress, effective_agent_config, extract_memory_injection_meta,
    extract_touched_paths_from_turn, format_session_lifecycle_reason, has_fresh_custom_typing,
    legacy_recall_request_from_pre_turn, post_ack_typing_status, truncate_utf8_summary,
    validate_token_files,
};
pub use worktree::{
    CARGO_TARGET_LAST_USED_MARKER, PruneReport, WorktreeError, WorktreeInfo, WorktreeLocation,
    WorktreeLock, WorktreeLockHandle, cargo_target_dir_for_worktree_path,
    cleanup_worktree_if_clean, default_worktree_root, ensure_worktree,
    ensure_worktree_cargo_target_dir, ensure_worktree_for_branch, existing_worktree,
    process_group_has_live_members, process_group_matches_recorded, process_start_time,
    prune_merged_ephemeral_worktrees, read_worktree_lock_holder, resolve_git_common_dir,
    resolve_symlinked_node_modules_dirs, resolve_worktree_cargo_target_dir,
    resolve_worktree_location, resolve_worktree_lock_path, terminate_and_wait_process_group,
    try_acquire_worktree_lock, try_acquire_worktree_lock_at, worktree_lock_path_for_scope,
};
