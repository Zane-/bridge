//! Bridge HTTP/REST/SSE server, embedded Web UI, MCP host, bridge runner, and CLI.

#![forbid(unsafe_code)]

pub mod access;
pub mod assets;
pub mod auth;
mod autopilot_health;
pub mod autopilots;
pub mod cli;
pub mod daily_report;
pub mod error;
pub mod goal_checkins;
pub mod health_watchdog;
pub mod hooks;
pub mod http;
pub mod item_diff;
mod join;
mod member_gate;
pub mod push;
pub mod releases;
pub mod review_summary;
pub mod routes;
pub mod skills;
pub mod snippets;
pub mod state;
pub mod task_sync;
pub mod telemetry;
mod verify;
pub mod voice;
pub mod work_queue;

pub use auth::{AuthConfig, is_loopback_host, validate_startup_security};
pub use error::ApiError;
pub use hooks::{
    BridgeRuntimeStatus, BridgesStatusResponse, DiscordBridgeStatus, GitHubBridgeHooks,
    GitHubBridgeStatus, check_gh_available,
};
pub use http::build_router;
pub use snippets::{ConfigSnippet, ConfigSnippetsResponse, build_config_snippets};
pub use state::{AppState, DispatchBaseline};
