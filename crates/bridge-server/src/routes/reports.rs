//! Daily reports: list, read and download for anyone who can see the project; generating and
//! scheduling stay with the hub owner.

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Extension, Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use bridge_core::{
    BridgeError, DEFAULT_REPORTS_LIMIT, DailyReport, ReportSettings, StoredAttachment,
    UpdateReportSettings, now_utc,
};
use bridge_mcp::McpCaller;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::require_admin;
use crate::error::{ApiError, ApiResult};
use crate::reports::{generate_report, require_project};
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

async fn list_reports(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
    Query(params): Query<ListParams>,
) -> ApiResult<Json<Value>> {
    extract_caller(caller_ext)?;
    let project = require_project(&state, &slug).await?;
    let reports = state
        .store
        .list_daily_reports(&project.slug, params.limit.unwrap_or(DEFAULT_REPORTS_LIMIT))
        .await?;
    Ok(Json(json!({ "reports": reports })))
}

async fn load_report(
    state: &AppState,
    slug: &str,
    date: &str,
) -> ApiResult<(DailyReport, StoredAttachment)> {
    let project = require_project(state, slug).await?;
    let report = state
        .store
        .get_daily_report(&project.slug, date)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("report for {date}")))?;
    let stored = state.store.get_attachment(&report.attachment_id).await?;
    Ok((report, stored))
}

async fn read_report(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path((slug, date)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    extract_caller(caller_ext)?;
    let (report, stored) = load_report(&state, &slug, &date).await?;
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
    extract_caller(caller_ext)?;
    let (report, stored) = load_report(&state, &slug, &date).await?;
    let disposition =
        HeaderValue::from_str(&format!("attachment; filename=\"{}\"", report.filename))
            .map_err(|err| BridgeError::Storage(format!("report filename: {err}")))?;
    // Unlike an attachment URL, a date's URL changes when the report is regenerated.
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

/// Generates today's report. An empty body means "only if there isn't one yet".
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
        &state,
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
) -> ApiResult<Json<ReportSettings>> {
    extract_caller(caller_ext)?;
    let project = require_project(&state, &slug).await?;
    Ok(Json(state.store.get_report_settings(&project.slug).await?))
}

async fn update_settings(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(slug): Path<String>,
    Json(update): Json<UpdateReportSettings>,
) -> ApiResult<Json<ReportSettings>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;
    let project = require_project(&state, &slug).await?;
    let settings = state
        .store
        .update_report_settings(&project.slug, update)
        .await?;
    Ok(Json(settings))
}
