//! Settings → Voice Calls: whether agents may act, what they are told and the model each takes
//! calls on (`docs/voice-protocol.md`).

use std::collections::BTreeMap;

use axum::extract::{Extension, State};
use axum::routing::get;
use axum::{Json, Router};
use bridge_core::{
    AgentPhaseModelOverrides, ModelSelection, VoiceSettings, VoiceSettingsPatch,
    normalize_model_overrides, validate_model_overrides_against_catalog,
};
use bridge_mcp::McpCaller;

use crate::auth::require_admin;
use crate::error::{ApiError, ApiResult};
use crate::routes::calls::person;
use crate::routes::extract_caller;
use crate::state::AppState;

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/voice/settings", get(read).put(change))
}

/// `GET /api/voice/settings`
async fn read(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
) -> ApiResult<Json<VoiceSettings>> {
    require_admin(&extract_caller(caller_ext)?)?;
    Ok(Json(state.store.voice_settings().await?))
}

/// A call model checked as a project's model routing is, so a typo never reaches a CLI.
fn checked(
    state: &AppState,
    agent_id: &str,
    selection: ModelSelection,
) -> ApiResult<Option<ModelSelection>> {
    let wanted = AgentPhaseModelOverrides {
        default: Some(selection),
        ..AgentPhaseModelOverrides::default()
    };
    let overrides = normalize_model_overrides(BTreeMap::from([(agent_id.to_string(), wanted)]))?;
    validate_model_overrides_against_catalog(&overrides, &state.dispatch_baseline.model_catalog())?;
    Ok(overrides
        .into_values()
        .next()
        .and_then(|agent| agent.default))
}

/// `PUT /api/voice/settings`: the hub owner, as a person, changes what is named in the body.
async fn change(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Json(body): Json<VoiceSettingsPatch>,
) -> ApiResult<Json<VoiceSettings>> {
    require_admin(&person(caller_ext)?)?;
    let mut patch = body.normalized()?;
    if !patch.models.is_empty() {
        let agents = state.store.list_owner_agents().await?;
        let mut models = BTreeMap::new();
        for (wanted, selection) in patch.models {
            let selection = match selection {
                // One that is gone can still have its model cleared.
                None => None,
                Some(selection) => {
                    if !agents
                        .iter()
                        .any(|agent| agent.agent_id.eq_ignore_ascii_case(&wanted))
                    {
                        return Err(ApiError::not_found(format!("agent '{wanted}'")));
                    }
                    checked(&state, &wanted, selection)?
                }
            };
            models.insert(wanted.to_ascii_lowercase(), selection);
        }
        patch.models = models;
    }
    Ok(Json(state.store.update_voice_settings(patch).await?))
}
