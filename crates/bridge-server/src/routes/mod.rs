//! Protected REST and SSE route handlers mounted under `/api/*`.

mod agent_voices;
mod approvals;
mod assign;
mod attachments;
mod autopilots;
mod board;
mod cache;
mod call_actions;
mod call_wrapup;
mod calls;
mod context;
mod dictation;
mod dictation_context;
mod dictation_homophones;
mod dictation_llm;
mod dictation_local;
mod dispatch;
pub(crate) mod dispatch_config;
pub(crate) mod events;
mod files;
mod findings;
mod floor;
mod flows;
mod goals;
mod handoff;
mod item_diff;
mod items;
mod leases;
mod me;
mod members;
mod memories;
mod milestones;
mod notifications;
mod pr_actions;
mod proposals;
mod releases;
mod reports;
mod repos;
mod runs;
mod search;
mod skills;
mod stalled;
mod subagents;
mod task_sync;
mod telemetry;
mod update;
mod verifications;
mod voice_settings;
mod work_queue;
mod workspace;

pub(crate) use attachments::MAX_ATTACHMENT_UPLOAD_BODY_BYTES;
use axum::Router;
use axum::extract::{DefaultBodyLimit, Extension};
use axum::routing::{delete, get, patch, post, put};
use bridge_core::BridgeError;
use bridge_mcp::McpCaller;
pub(crate) use me::MAX_PROFILE_AVATAR_BODY_BYTES;

use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

/// Builds the authenticated `/api/*` Axum router.
pub fn api_router() -> Router<AppState> {
    Router::new()
        // Bootstrap, bridges, config snippets, releases, and GitHub sync
        .route("/api/bootstrap", get(workspace::get_bootstrap))
        .route("/api/bridges/status", get(workspace::get_bridges_status))
        .route("/api/config-snippets", get(workspace::get_config_snippets))
        .route("/api/releases", get(releases::get_releases))
        .route(
            "/api/releases/{version}/seen",
            post(releases::mark_release_seen),
        )
        .route("/api/telemetry/agents", get(telemetry::get_agent_telemetry))
        .merge(cache::routes())
        .route("/api/github/sync", post(workspace::post_github_sync))
        // Projects & agents
        .route(
            "/api/projects",
            get(workspace::list_projects).post(workspace::upsert_project),
        )
        .merge(repos::routes())
        .merge(runs::routes())
        .merge(subagents::routes())
        .merge(milestones::routes())
        .merge(stalled::routes())
        .merge(agent_voices::routes())
        .merge(calls::routes())
        .merge(call_actions::routes())
        .merge(voice_settings::routes())
        .merge(floor::routes())
        .merge(proposals::routes())
        .merge(call_wrapup::routes())
        .merge(members::routes())
        .merge(me::routes())
        .merge(verifications::routes())
        .merge(leases::routes())
        .merge(autopilots::routes())
        .merge(flows::routes())
        .merge(skills::routes())
        .merge(memories::routes())
        .merge(context::routes())
        .merge(dictation::routes())
        .merge(files::routes())
        .merge(reports::routes())
        .merge(goals::routes())
        .merge(pr_actions::routes())
        .merge(update::routes())
        .route("/api/projects/{slug}", get(workspace::get_project))
        .route(
            "/api/projects/{slug}/icon",
            get(workspace::get_project_icon)
                .put(workspace::set_project_icon)
                .layer(DefaultBodyLimit::max(MAX_PROFILE_AVATAR_BODY_BYTES)),
        )
        .route(
            "/api/agents",
            get(workspace::list_agents).post(workspace::register_agent),
        )
        .route(
            "/api/agents/{id}/avatar",
            get(workspace::get_agent_avatar)
                .put(workspace::set_agent_avatar)
                .layer(DefaultBodyLimit::max(MAX_PROFILE_AVATAR_BODY_BYTES)),
        )
        // Admin token management
        .route(
            "/api/tokens",
            get(workspace::list_tokens).post(workspace::create_token),
        )
        .route("/api/tokens/{id}", delete(workspace::revoke_token))
        // Work items & reviews
        .route(
            "/api/items",
            get(items::list_items).post(items::create_item),
        )
        .route(
            "/api/items/{id}",
            get(items::get_item)
                .patch(items::update_item)
                .delete(items::delete_item),
        )
        .route("/api/items/{id}/claim", post(items::claim_item))
        .route("/api/items/{id}/release", post(items::release_item))
        .route("/api/items/{id}/assign", post(assign::assign_item))
        .route(
            "/api/items/{id}/reviews",
            get(items::list_reviews).post(items::submit_review),
        )
        .route(
            "/api/items/{id}/reviews/{review_id}/findings/{index}",
            patch(findings::update_finding),
        )
        .route("/api/items/{id}/diff", get(item_diff::get_item_diff))
        .route("/api/items/{id}/checks", get(items::get_item_checks))
        .route("/api/review-queue", get(items::get_review_queue))
        .merge(message_thread_and_attachment_routes())
        .merge(approval_and_dispatch_routes())
        .merge(channels_search_and_notifications_routes())
        // Budgeted portable handoff packets
        .route("/api/handoff", get(handoff::get_handoff))
        // Live Server-Sent Events stream
        .route("/api/events", get(events::stream_events))
}

fn message_thread_and_attachment_routes() -> Router<AppState> {
    Router::new()
        // Locks, messages, and forum threads
        .route(
            "/api/locks",
            get(board::list_locks).post(board::acquire_lock),
        )
        .route(
            "/api/locks/{project}/{resource}",
            delete(board::release_lock),
        )
        .route(
            "/api/messages",
            get(board::list_messages).post(board::post_message),
        )
        .route("/api/messages/ack", post(board::ack_messages))
        .route("/api/messages/reads", get(board::list_message_reads))
        .route("/api/messages/{seq}/ack", post(board::ack_single_message))
        .route("/api/messages/{seq}/pin", patch(board::pin_message))
        .route("/api/messages/{seq}/send-to", post(board::send_message_to))
        .route(
            "/api/typing",
            get(board::list_typing).post(board::set_typing),
        )
        .route(
            "/api/attachments",
            post(attachments::upload_attachment).layer(DefaultBodyLimit::max(
                attachments::MAX_ATTACHMENT_UPLOAD_BODY_BYTES,
            )),
        )
        .route(
            "/api/attachments/{id}",
            get(attachments::get_attachment)
                .patch(attachments::update_attachment)
                .delete(attachments::delete_attachment),
        )
        .route(
            "/api/threads",
            get(board::list_threads).post(board::create_thread),
        )
        .route(
            "/api/threads/{id}",
            get(board::get_thread)
                .patch(board::update_thread)
                .delete(board::delete_thread),
        )
        .route(
            "/api/threads/{id}/follow",
            post(approvals::set_thread_follow),
        )
        .route("/api/threads/{id}/send-to", post(board::send_thread_to))
}

fn channels_search_and_notifications_routes() -> Router<AppState> {
    Router::new()
        // Task file sync status, "Sync now" and reset
        .merge(task_sync::routes())
        // Custom project chat channels
        .route(
            "/api/channels",
            get(notifications::list_channels).post(notifications::create_channel),
        )
        // Scalable cross-channel & cross-thread FTS5 + fuzzy search
        .route("/api/search", get(search::search_chat))
        // Push notifications & per-user notification preferences
        .route(
            "/api/notifications/prefs",
            get(notifications::get_notification_prefs)
                .patch(notifications::update_notification_prefs),
        )
        .route(
            "/api/push/devices",
            post(notifications::register_push_device).delete(notifications::unregister_push_device),
        )
        .route("/api/push/test", post(notifications::send_test_push))
}

fn approval_and_dispatch_routes() -> Router<AppState> {
    Router::new()
        // First-class approvals & decisions
        .route(
            "/api/approvals",
            get(approvals::list_approvals).post(approvals::create_approval),
        )
        .route("/api/approvals/{id}", get(approvals::get_approval))
        .route(
            "/api/approvals/{id}/decide",
            post(approvals::decide_approval),
        )
        .route(
            "/api/approvals/{id}/consume",
            post(approvals::consume_approval),
        )
        .route(
            "/api/approvals/{id}/cancel",
            post(approvals::cancel_approval),
        )
        // Auto-routing session dispatcher control, waiters, routes, and record-first claims
        .route("/api/dispatch/status", get(dispatch::get_dispatch_status))
        .route("/api/dispatch/models", get(dispatch::list_model_catalog))
        .route(
            "/api/dispatch/config",
            get(dispatch_config::get_dispatch_config).put(dispatch_config::save_dispatch_config),
        )
        .route(
            "/api/dispatch/config/validate",
            post(dispatch_config::validate_dispatch_config),
        )
        .route("/api/dispatch/agents", get(dispatch::list_agent_settings))
        .route(
            "/api/dispatch/agents/{agent_id}",
            patch(dispatch::update_agent_settings),
        )
        .route(
            "/api/dispatch/projects",
            get(dispatch::list_project_settings),
        )
        .route(
            "/api/dispatch/projects/{slug}",
            patch(dispatch::update_project_settings),
        )
        .route("/api/dispatch/pause", post(dispatch::set_dispatch_paused))
        .route("/api/dispatch/cursor", post(dispatch::set_dispatch_cursor))
        .route("/api/dispatch/waiters", get(dispatch::list_waiters))
        .route(
            "/api/dispatch/queue",
            get(work_queue::get_queue)
                .put(work_queue::start_shift)
                .delete(work_queue::stop_shift),
        )
        .route(
            "/api/dispatch/queue/agents/{id}",
            put(work_queue::set_agent_opt_in),
        )
        .route("/api/dispatch/goal-autonomy", get(dispatch::goal_autonomy))
        .route("/api/dispatch/routes", get(dispatch::list_routes))
        .route(
            "/api/dispatch/routes/{id}/reset",
            post(dispatch::reset_route),
        )
        .route(
            "/api/dispatch/routes/{id}/state",
            post(dispatch::set_route_state),
        )
        .route("/api/dispatch/claim", post(dispatch::claim_dispatch))
        .route(
            "/api/dispatch/not-started",
            post(dispatch::report_not_started),
        )
        .route("/api/dispatch/runs", get(dispatch::list_runs))
        .route(
            "/api/dispatch/runs/retire-stale",
            post(dispatch::retire_stale_runs),
        )
        .route(
            "/api/dispatch/runs/{id}/workspace",
            patch(dispatch::update_run_workspace),
        )
        .route(
            "/api/dispatch/runs/{id}/complete",
            post(dispatch::complete_run),
        )
        .route("/api/dispatch/daily-count", get(dispatch::daily_count))
}

/// Extracts the authenticated [`McpCaller`] inserted by auth middleware, failing closed if absent.
pub(crate) fn extract_caller(ext: Option<Extension<McpCaller>>) -> ApiResult<McpCaller> {
    ext.map(|Extension(caller)| caller)
        .ok_or(ApiError(BridgeError::Unauthorized))
}

/// Normalizes an optional query/body string by trimming and dropping empty values.
pub(crate) fn clean_opt(value: Option<String>) -> Option<String> {
    value
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Like [`resolve_actor`], but only an admin may act as someone else (review `reviewer_id` and
/// item `author_id` feed the auto-merge policy, so agents must not forge them).
pub(crate) fn resolve_self_actor(
    explicit: Option<String>,
    caller: &McpCaller,
) -> ApiResult<String> {
    let actor = resolve_actor(explicit, caller)?;
    if !caller.role.is_admin() && !actor.eq_ignore_ascii_case(caller.agent_id.trim()) {
        return Err(ApiError(BridgeError::Forbidden));
    }
    Ok(actor)
}

/// Resolves an optional actor override, falling back to `caller.agent_id`.
pub(crate) fn resolve_actor(explicit: Option<String>, caller: &McpCaller) -> ApiResult<String> {
    let actor = clean_opt(explicit).unwrap_or_else(|| caller.agent_id.trim().to_string());
    if actor.is_empty() {
        return Err(ApiError::bad_request("actor identifier must not be empty"));
    }
    Ok(actor)
}
