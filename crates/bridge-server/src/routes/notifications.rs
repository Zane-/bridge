//! REST handlers for notification preferences, native push device registration, test pushes,
//! and custom project chat channels.

use axum::Json;
use axum::extract::{Extension, Query, State};
use axum::http::StatusCode;
use bridge_core::{
    BridgeError, NotificationPreferences, ProjectChannel, PushDevice, RegisterPushDevice,
    UpdateNotificationPreferences,
};
use bridge_mcp::McpCaller;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::auth::require_write;
use crate::error::{ApiError, ApiResult};
use crate::push::{ApnsStatus, TestPushReport, redact_device_token};
use crate::routes::{clean_opt, extract_caller};
use crate::state::AppState;

/// Non-secret device registration view returned to Settings UI.
#[derive(Debug, Clone, Serialize)]
pub struct RedactedPushDevice {
    pub id: String,
    pub platform: String,
    pub token_preview: String,
    pub bundle_id: String,
    pub sandbox: bool,
    pub device_name: Option<String>,
    pub updated_at: String,
}

impl From<PushDevice> for RedactedPushDevice {
    fn from(d: PushDevice) -> Self {
        Self {
            id: d.id,
            platform: d.platform,
            token_preview: redact_device_token(&d.device_token),
            bundle_id: d.bundle_id,
            sandbox: d.sandbox,
            device_name: d.device_name,
            updated_at: d.updated_at,
        }
    }
}

/// Combined response for `GET /api/notifications/prefs` and `PATCH /api/notifications/prefs`.
#[derive(Debug, Clone, Serialize)]
pub struct NotificationsSettingsResponse {
    pub prefs: NotificationPreferences,
    pub apns: ApnsStatus,
    pub devices: Vec<RedactedPushDevice>,
}

async fn load_settings_response(
    state: &AppState,
    agent_id: &str,
) -> ApiResult<NotificationsSettingsResponse> {
    let prefs = state.store.get_notification_prefs(agent_id).await?;
    let devices = state
        .store
        .list_push_devices(Some(agent_id))
        .await?
        .into_iter()
        .map(RedactedPushDevice::from)
        .collect();
    Ok(NotificationsSettingsResponse {
        prefs,
        apns: state.push.status(),
        devices,
    })
}

/// `GET /api/notifications/prefs`
pub async fn get_notification_prefs(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
) -> ApiResult<Json<NotificationsSettingsResponse>> {
    let caller = extract_caller(caller_ext)?;
    Ok(Json(
        load_settings_response(&state, &caller.agent_id).await?,
    ))
}

#[derive(Debug, Default, Deserialize)]
pub struct PatchNotificationPrefsBody {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub direct_mentions: Option<bool>,
    #[serde(default)]
    pub followed_threads: Option<bool>,
    #[serde(default)]
    pub prs_merged: Option<bool>,
    #[serde(default)]
    pub needs_you: Option<bool>,
}

/// `PATCH /api/notifications/prefs`
pub async fn update_notification_prefs(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<PatchNotificationPrefsBody>,
) -> ApiResult<Json<NotificationsSettingsResponse>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;

    let _ = state
        .store
        .update_notification_prefs(UpdateNotificationPreferences {
            agent_id: caller.agent_id.clone(),
            enabled: body.enabled,
            direct_mentions: body.direct_mentions,
            followed_threads: body.followed_threads,
            prs_merged: body.prs_merged,
            needs_you: body.needs_you,
        })
        .await?;

    Ok(Json(
        load_settings_response(&state, &caller.agent_id).await?,
    ))
}

#[derive(Debug, Deserialize)]
pub struct RegisterPushDeviceBody {
    pub platform: String,
    pub device_token: String,
    pub bundle_id: String,
    #[serde(default = "default_sandbox_true")]
    pub sandbox: bool,
    #[serde(default)]
    pub device_name: Option<String>,
}

const fn default_sandbox_true() -> bool {
    true
}

/// `POST /api/push/devices`
pub async fn register_push_device(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<RegisterPushDeviceBody>,
) -> ApiResult<(StatusCode, Json<RedactedPushDevice>)> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    if caller.held_to.is_some() {
        return Err(ApiError(BridgeError::Forbidden));
    }

    let saved = state
        .store
        .register_push_device(RegisterPushDevice {
            agent_id: caller.agent_id,
            platform: body.platform,
            device_token: body.device_token,
            bundle_id: body.bundle_id,
            sandbox: body.sandbox,
            device_name: body.device_name,
        })
        .await?;
    Ok((StatusCode::CREATED, Json(RedactedPushDevice::from(saved))))
}

#[derive(Debug, Default, Deserialize)]
pub struct UnregisterPushDeviceQuery {
    #[serde(default)]
    pub device_token: Option<String>,
}

/// `DELETE /api/push/devices?device_token=<token>`
pub async fn unregister_push_device(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<UnregisterPushDeviceQuery>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let Some(token) = clean_opt(query.device_token) else {
        return Err(ApiError::bad_request(
            "device_token query parameter is required",
        ));
    };
    let removed = state
        .store
        .unregister_push_device(Some(&caller.agent_id), &token)
        .await?;
    Ok(Json(json!({ "removed": removed })))
}

/// `POST /api/push/test`
pub async fn send_test_push(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
) -> ApiResult<Json<TestPushReport>> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;
    let report = state
        .push
        .send_test_to_agent(&*state.store, &caller.agent_id)
        .await;
    Ok(Json(report))
}

#[derive(Debug, Default, Deserialize)]
pub struct ListChannelsQuery {
    #[serde(default, alias = "project_slug")]
    pub project: Option<String>,
}

/// `GET /api/channels?project=<slug>`
pub async fn list_channels(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<ListChannelsQuery>,
) -> ApiResult<Json<Vec<ProjectChannel>>> {
    let _caller = extract_caller(caller_ext)?;
    let Some(project) = clean_opt(query.project) else {
        return Err(ApiError::bad_request("project query parameter is required"));
    };
    let channels = state.store.list_channels(&project).await?;
    Ok(Json(channels))
}

#[derive(Debug, Deserialize)]
pub struct CreateChannelBody {
    #[serde(alias = "project")]
    pub project_slug: String,
    pub name: String,
}

/// `POST /api/channels`
pub async fn create_channel(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<CreateChannelBody>,
) -> ApiResult<(StatusCode, Json<ProjectChannel>)> {
    let caller = extract_caller(caller_ext)?;
    require_write(&caller)?;

    let created = state
        .store
        .create_channel(&body.project_slug, &body.name, &caller.agent_id)
        .await?;
    Ok((StatusCode::CREATED, Json(created)))
}
