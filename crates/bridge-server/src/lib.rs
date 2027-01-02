//! Bridge HTTP/REST/SSE server, embedded Web UI, MCP host, bridge runner, and CLI.

#![forbid(unsafe_code)]

pub mod access;
pub mod assets;
pub mod auth;
mod autopilot_checks;
mod autopilot_health;
pub mod autopilot_maintenance;
pub mod autopilot_maintenance_caches;
mod autopilot_maintenance_worktrees;
pub mod autopilots;
pub mod build_lease;
pub mod build_lease_sock;
pub mod cache;
pub mod cli;
pub mod context;
pub mod daily_report;
mod default_branch_ci;
pub mod error;
pub mod flows;
pub mod goal_checkins;
pub mod goal_meetings;
pub mod health_watchdog;
pub mod hooks;
pub mod http;
pub mod item_diff;
mod join;
mod member_gate;
pub mod memory;
mod milestone_human_check;
pub mod push;
pub mod releases;
pub mod review_summary;
pub mod routes;
pub mod self_update;
pub mod skill_engine;
pub mod skills;
pub mod snippets;
pub mod stall_watchdog;
pub mod state;
pub mod task_sync;
pub mod telemetry;
mod verify;
pub mod voice;
pub mod work_queue;

pub use auth::{AuthConfig, is_loopback_host, validate_startup_security};
pub use build_lease::{
    BuildLeaseGuard, BuildLeaseService, LEASE_TOKEN_PREFIX, TurnLeaseToken, WaitLeaseOutcome,
};
#[cfg(unix)]
pub use build_lease_sock::spawn_lease_socket_server;
pub use build_lease_sock::{
    LeaseSockRequest, LeaseSockResponse, LeaseSocketContext, default_lease_socket_path,
};
pub use error::ApiError;
pub use hooks::{
    BridgeRuntimeStatus, BridgesStatusResponse, DiscordBridgeStatus, GitHubBridgeHooks,
    GitHubBridgeStatus, check_gh_available,
};
pub use http::build_router;
pub use snippets::{ConfigSnippet, ConfigSnippetsResponse, build_config_snippets};
pub use state::{AppState, DispatchBaseline};
