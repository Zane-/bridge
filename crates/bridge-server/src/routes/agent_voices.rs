//! Which voice each agent speaks with in calls, for the hub owner's Settings
//! (`docs/voice-protocol.md`).

use std::time::Duration;

use axum::extract::{Extension, Path, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use bridge_core::{AgentPresence, BridgeError, VoiceSource, validate_voice_id};
use bridge_mcp::McpCaller;
use serde::{Deserialize, Serialize};

use crate::auth::require_admin;
use crate::error::{ApiError, ApiResult};
use crate::routes::calls::{person, voice};
use crate::routes::extract_caller;
use crate::state::AppState;
use crate::voice::voices::PreviewRefused;

/// How long the worker has to make a sample.
const PREVIEW_WAIT: Duration = Duration::from_secs(20);

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/voice/agents", get(list))
        .route("/api/voice/agents/{agent_id}", put(choose))
        .route("/api/voice/agents/{agent_id}/preview", post(preview))
}

#[derive(Debug, Serialize)]
struct Row {
    agent_id: String,
    display_name: String,
    voice_id: Option<String>,
    source: VoiceSource,
    unavailable: Option<String>,
}

#[derive(Debug, Serialize)]
struct Voices {
    worker_connected: bool,
    #[serde(rename = "voices")]
    offered: Vec<String>,
    agents: Vec<Row>,
}

/// Only the owner's agents can be invited to a call, so only they have voices.
async fn find_agent(state: &AppState, agent_id: &str) -> ApiResult<AgentPresence> {
    state
        .store
        .list_owner_agents()
        .await?
        .into_iter()
        .find(|agent| agent.agent_id.eq_ignore_ascii_case(agent_id))
        .ok_or_else(|| ApiError::not_found(format!("agent '{agent_id}'")))
}

async fn voices_of(state: &AppState) -> ApiResult<Voices> {
    let catalog = voice(state)?.voices.catalog();
    let agents = state.store.list_owner_agents().await?;
    let ids = agents.iter().map(|agent| agent.agent_id.clone()).collect();
    let assigned = state.store.agent_voices(catalog.clone(), ids).await?;
    let worker_connected = state.store.voice_speech_status().is_some();
    Ok(Voices {
        worker_connected,
        offered: catalog.voices,
        agents: agents
            .into_iter()
            .zip(assigned)
            .map(|(agent, voice)| Row {
                agent_id: agent.agent_id,
                display_name: agent.display_name,
                voice_id: voice.voice_id,
                source: voice.source,
                unavailable: voice.unavailable,
            })
            .collect(),
    })
}

/// `GET /api/voice/agents`: the voices there are and the one each agent has.
async fn list(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
) -> ApiResult<Json<Voices>> {
    require_admin(&extract_caller(caller_ext)?)?;
    Ok(Json(voices_of(&state).await?))
}

#[derive(Debug, Deserialize)]
struct Choice {
    /// `null` hands the choice back to the hub.
    voice_id: Option<String>,
}

/// `PUT /api/voice/agents/{agent_id}`: the hub owner picks a voice.
async fn choose(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(agent_id): Path<String>,
    Json(body): Json<Choice>,
) -> ApiResult<Json<Voices>> {
    require_admin(&person(caller_ext)?)?;
    let catalog = voice(&state)?.voices.catalog();
    if let Some(wanted) = body.voice_id.as_deref()
        && !catalog.voices.iter().any(|voice| voice == wanted)
    {
        return Err(ApiError::bad_request(
            "the voice worker does not offer that voice",
        ));
    }
    let agent = find_agent(&state, &agent_id).await?;
    state
        .store
        .choose_agent_voice(&agent.agent_id, body.voice_id.as_deref())
        .await?;
    Ok(Json(voices_of(&state).await?))
}

#[derive(Debug, Default, Deserialize)]
struct PreviewBody {
    /// A voice being considered; the agent's own when left out.
    voice_id: Option<String>,
}

fn sample_text(agent: &AgentPresence) -> String {
    let name = agent.display_name.trim();
    let name = if name.is_empty() {
        &agent.agent_id
    } else {
        name
    };
    format!("Hi, this is {name}. This is how I'll sound on a call.")
}

fn refused(message: &str) -> ApiError {
    ApiError(BridgeError::Conflict(message.to_string()))
}

/// `POST /api/voice/agents/{agent_id}/preview`: a WAV of the agent's voice saying a fixed line.
async fn preview(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(agent_id): Path<String>,
    Json(body): Json<PreviewBody>,
) -> ApiResult<Response> {
    require_admin(&person(caller_ext)?)?;
    let runtime = voice(&state)?;
    let agent = find_agent(&state, &agent_id).await?;
    let voice_id = match body.voice_id {
        Some(voice_id) => {
            validate_voice_id(&voice_id)?;
            voice_id
        }
        None => state
            .store
            .agent_voices(runtime.voices.catalog(), vec![agent.agent_id.clone()])
            .await?
            .into_iter()
            .next()
            .and_then(|voice| voice.voice_id)
            .ok_or_else(|| refused("the voice worker has not said which voices it has"))?,
    };
    if state.store.voice_speech_status().is_none() {
        return Err(refused("the voice worker is not running"));
    }
    let mut sample = runtime
        .voices
        .ask(&voice_id, &sample_text(&agent))
        .map_err(|why| match why {
            PreviewRefused::NoWorker => refused("the voice worker is not running"),
            PreviewRefused::Busy => refused("other samples are still being made; try again"),
        })?;
    let audio = tokio::time::timeout(PREVIEW_WAIT, &mut sample.audio).await;
    match audio {
        Ok(Ok(audio)) if !audio.is_empty() => {
            Ok(([(header::CONTENT_TYPE, "audio/wav")], audio).into_response())
        }
        Ok(_) => Err(refused(
            "the voice worker could not say that; see its log for why",
        )),
        Err(_) => Err(ApiError(BridgeError::Connector(
            "the voice worker did not answer".to_string(),
        ))),
    }
}
