//! REST handlers for daily project reports and their per-project schedule settings.
//!
//! Anyone who can view a project may list, read, and download its Viewer-safe reports. Reports
//! that include agent run or goal turn data (and pre-migration rows) are withheld from Viewers by
//! these endpoints; gating `GET /api/attachments/{id}` and `GET /api/projects/{slug}/files` for
//! pre-upgrade and superseded report files is tracked separately. Generating on demand posts to the
//! project and report settings configure hub scheduling, so both stay owner-only.

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use bridge_core::{
    BridgeError, DEFAULT_REPORTS_LIMIT, DailyReport, MAX_REPORTS_LIMIT, MemberRole, Project,
    ReportSettings, StoredAttachment, UpdateReportSettings, now_utc,
};
use bridge_mcp::McpCaller;
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::auth::require_admin;
use crate::daily_report::generate_report;
use crate::error::{ApiError, ApiResult};
use crate::routes::extract_caller;
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/projects/{slug}/reports",
            get(list_reports).post(generate_now),
        )
        .route("/api/projects/{slug}/reports/{date}", get(read_report))
        .route(
            "/api/projects/{slug}/reports/{date}/download",
            get(download_report),
        )
        .route(
            "/api/projects/{slug}/report-settings",
            get(get_settings).patch(update_settings),
        )
}

#[derive(Debug, Deserialize)]
struct ListParams {
    limit: Option<usize>,
}

#[derive(Debug, Serialize)]
struct ReportSettingsView {
    #[serde(flatten)]
    settings: ReportSettings,
    /// Whether the hub's scheduled daily report worker is running (`false` with
    /// `--no-daily-report`).
    worker_enabled: bool,
    /// Hub-wide default local hour used when `time_utc` is `null`.
    default_hour_local: i8,
    /// IANA name of the hub's local time zone, when known.
    hub_time_zone: String,
}

impl ReportSettingsView {
    fn from_state(state: &AppState, settings: ReportSettings) -> Self {
        let zone = TimeZone::system();
        Self {
            settings,
            worker_enabled: state.daily_report_enabled,
            default_hour_local: state.daily_report_hour,
            hub_time_zone: zone.iana_name().unwrap_or("local").to_string(),
        }
    }
}

fn can_see_private_activity(caller: &McpCaller, project_slug: &str) -> bool {
    caller.reach(MemberRole::Contributor).includes(project_slug)
}

async fn require_project(state: &AppState, slug: &str) -> ApiResult<Project> {
    let clean = slug.trim().to_ascii_lowercase();
    state
        .store
        .get_project(&clean)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("project '{clean}'")).into())
}

async fn load_report(
    state: &AppState,
    caller: &McpCaller,
    slug: &str,
    date: &str,
) -> ApiResult<(DailyReport, StoredAttachment)> {
    let project = require_project(state, slug).await?;
    let report = state
        .store
        .get_daily_report(&project.slug, date)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("report for {date}")))?;
    if report.includes_private_activity && !can_see_private_activity(caller, &project.slug) {
        return Err(BridgeError::Forbidden.into());
    }
    let stored = state.store.get_attachment(&report.attachment_id).await?;
    Ok((report, stored))
}

async fn list_reports(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
    Query(params): Query<ListParams>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    let project = require_project(&state, &slug).await?;
    let limit = params
        .limit
        .unwrap_or(DEFAULT_REPORTS_LIMIT)
        .clamp(1, MAX_REPORTS_LIMIT);
    let can_see_private = can_see_private_activity(&caller, &project.slug);
    let fetch_limit = if can_see_private {
        limit
    } else {
        MAX_REPORTS_LIMIT
    };
    let mut reports = state
        .store
        .list_daily_reports(&project.slug, fetch_limit)
        .await?;
    if !can_see_private {
        reports.retain(|report| !report.includes_private_activity);
        reports.truncate(limit);
    }
    Ok(Json(json!({ "reports": reports })))
}

async fn read_report(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path((slug, date)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    let (report, stored) = load_report(&state, &caller, &slug, &date).await?;
    Ok(Json(json!({
        "report": report,
        "markdown": String::from_utf8_lossy(&stored.data),
    })))
}

async fn download_report(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path((slug, date)): Path<(String, String)>,
) -> ApiResult<Response> {
    let caller = extract_caller(caller_ext)?;
    let (report, stored) = load_report(&state, &caller, &slug, &date).await?;
    let safe_name = report.filename.replace(['"', '\\', '\r', '\n'], "_");
    let disposition = HeaderValue::from_str(&format!("attachment; filename=\"{safe_name}\""))
        .map_err(|err| BridgeError::Storage(format!("report filename: {err}")))?;
    // Unlike an attachment URL, a date's URL updates when the report is regenerated.
    let headers = [
        (
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/markdown; charset=utf-8"),
        ),
        (header::CONTENT_DISPOSITION, disposition),
        (
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ),
        (
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("sandbox; default-src 'none'"),
        ),
        (
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-cache"),
        ),
    ];
    Ok((headers, stored.data).into_response())
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct GenerateRequest {
    #[serde(default)]
    regenerate: bool,
}

/// Generates (or regenerates) the current day's report. An empty body means "only if there is
/// none yet".
async fn generate_now(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<DailyReport>)> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let request: GenerateRequest = if body.is_empty() {
        GenerateRequest::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|err| ApiError::bad_request(format!("invalid report request: {err}")))?
    };
    let project = require_project(&state, &slug).await?;
    let (report, created) = generate_report(
        state.store.as_ref(),
        &project,
        now_utc(),
        &caller.agent_id,
        request.regenerate,
    )
    .await?;
    let status = if created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(report)))
}

async fn get_settings(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
) -> ApiResult<Json<ReportSettingsView>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let project = require_project(&state, &slug).await?;
    let settings = state.store.get_report_settings(&project.slug).await?;
    Ok(Json(ReportSettingsView::from_state(&state, settings)))
}

async fn update_settings(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
    Json(update): Json<UpdateReportSettings>,
) -> ApiResult<Json<ReportSettingsView>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let project = require_project(&state, &slug).await?;
    let settings = state
        .store
        .update_report_settings(&project.slug, update)
        .await?;
    Ok(Json(ReportSettingsView::from_state(&state, settings)))
}
