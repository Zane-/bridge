//! MCP (Model Context Protocol) JSON-RPC 2.0 Streamable HTTP server and stdio bridge for Bridge.

pub mod access;
pub mod hooks;
pub mod member;
pub mod protocol;
pub mod reach;
pub mod server;
pub mod state;
pub mod stdio;
pub mod throttle;
pub mod tools;

pub use hooks::{
    BranchCreateResult, BranchPushResult, BridgeHooks, CreatePullRequestSpec, CreatedPullRequest,
    CrystallizeBlockHookOptions, FlowDraftDryRunHookOptions, FlowRunHookOptions, FlowRuntimeHooks,
    NoopBridgeHooks, NoopFlowRuntimeHooks, PullRequestDiff, PullRequestState,
};
pub use member::{
    ITEM_GITHUB_FIELDS, MILESTONE_ADMIN_FIELDS, MemberScope, authorize_held_turn, authorize_member,
};
pub use protocol::{
    ContentBlock, JsonRpcError, JsonRpcRequest, JsonRpcResponse, MCP_PROTOCOL_VERSION,
    MCP_SESSION_HEADER, SERVER_NAME, SERVER_VERSION, ToolCallResult, ToolDefinition,
};
pub use reach::ProjectReach;
pub use server::{apply_dispatched_headers, mcp_router};
pub use state::{CallScope, McpCaller, McpState};
pub use stdio::{run_stdio_bridge, run_stdio_bridge_with_io};
pub use throttle::{
    HostMemoryMetrics, MemoryPressureLevel, MemoryThrottler, ThrottleRejection, is_heavy_tool,
    is_throttle_exempt_tool, parse_macos_sysctl_memory, parse_macos_vm_stat, parse_proc_meminfo,
    sample_host_memory,
};
pub use tools::{
    VerifyRequest, WAIT_PRESENCE_HEARTBEAT_INTERVAL, authorize_goal_create,
    authorize_goal_evidence, authorize_goal_update, authorize_project_codepaths,
    authorize_project_default_branch, authorize_project_repo, dispatch_tool_for_flow,
    execute_auto_merge_for_pr, execute_person_merge, execute_pr_state_change, is_mutating_tool,
    normalize_flow_patch_ops, read_item_checks, start_verifications, tool_definitions,
};
