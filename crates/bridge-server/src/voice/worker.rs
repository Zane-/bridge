//! The voice worker's routes. They take the worker's own secret: hub tokens do not open them,
//! and the secret opens nothing else.

use std::convert::Infallible;
use std::future;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path, Query, Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use bridge_core::{
    BridgeError, Call, HeardLine, HubEvent, MAX_WORKER_USAGE_AUDIO_MS, ParticipantKind,
    RouteDecision, SpeechCommand, SpeechEngine, SpeechReport, SpeechState, UsdCost, VendorStatus,
    VoiceCatalog, WorkerCallUsage, WorkerUsageKind,
};
use futures_util::stream::{self, PollNext, StreamExt};
use serde::Deserialize;
use serde_json::json;
use tokio_stream::wrappers::BroadcastStream;
use tracing::warn;

use crate::error::{ApiError, ApiResult};
use crate::routes::events::wait_for_shutdown;
use crate::state::AppState;
use crate::voice::Ticket;
use crate::voice::token::VideoGrant;

/// Most running calls a snapshot holds (one per project).
const MAX_SNAPSHOT_CALLS: u32 = 500;

/// The worker's routes, behind its secret.
pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/voice/worker/events", get(events))
        .route("/api/voice/worker/calls/{id}/token", post(ticket))
        .route(
            "/api/voice/worker/calls/{id}/participants/{handle}/left",
            post(participant_left),
        )
        .route("/api/voice/worker/calls/{id}/transcript", post(transcript))
        .route(
            "/api/voice/worker/calls/{id}/speech/{speech_id}",
            post(speech_report),
        )
        .route("/api/voice/worker/calls/{id}/status", post(vendor_status))
        .route("/api/voice/worker/calls/{id}/usage", post(worker_usage))
        .route(
            "/api/voice/worker/calls/{id}/routes/{route_id}",
            post(route_answer),
        )
        .route("/api/voice/worker/voices", post(voice_catalog))
        .route("/api/voice/worker/previews/{id}", post(preview_audio))
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            require_worker,
        ))
        .with_state(state)
}

async fn require_worker(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let Some(voice) = state.voice.as_ref() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let presented = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    if presented.is_some_and(|secret| voice.is_worker(secret)) {
        next.run(req).await
    } else {
        StatusCode::UNAUTHORIZED.into_response()
    }
}

fn call_event(call: &Call) -> Event {
    Event::default()
        .event("call_updated")
        .data(json!({ "call": call }).to_string())
}

/// The voice an agent is to speak in. Without one the worker uses its own settings.
async fn voice_of(state: &AppState, agent_id: &str) -> Option<String> {
    let catalog = state.voice.as_ref()?.voices.catalog();
    match state
        .store
        .agent_voices(catalog, vec![agent_id.to_string()])
        .await
    {
        Ok(voices) => voices.into_iter().next().and_then(|voice| voice.voice_id),
        Err(error) => {
            warn!(%error, "could not read an agent's voice");
            None
        }
    }
}

async fn speech_event(state: AppState, command: SpeechCommand) -> Event {
    let (name, data) = match command {
        SpeechCommand::Speak(speech) => {
            let voice_id = voice_of(&state, &speech.agent_id).await;
            let mut data = json!(speech);
            if let Some(voice_id) = voice_id {
                data["voice_id"] = json!(voice_id);
            }
            ("speak", data)
        }
        SpeechCommand::Stop { speech_id } => ("stop_speech", json!({ "speech_id": speech_id })),
        SpeechCommand::Route(ask) => ("route", json!(ask)),
    };
    Event::default().event(name).data(data.to_string())
}

#[derive(Debug, Deserialize)]
struct EventsQuery {
    /// The speech engines the worker runs. Text, so that a newer worker's answer is not refused.
    speech: Option<String>,
    /// Vendor of the worker's router, when it has one.
    router: Option<String>,
}

/// `GET /api/voice/worker/events`: the running calls, then every change, reply to speak, reply to
/// stop, question for the router and voice sample to make. Calls show the worker as down while no
/// such stream is open.
async fn events(
    State(state): State<AppState>,
    Query(query): Query<EventsQuery>,
) -> ApiResult<Response> {
    let engine = match query.speech.as_deref() {
        Some("local") => Some(SpeechEngine::Local),
        Some("stand_ins") => Some(SpeechEngine::StandIns),
        _ => None,
    };
    // Subscribe first, so a change made while the snapshot is read is not lost.
    let changes = state.store.subscribe();
    let speech = state.store.subscribe_speech();
    let connection = state.store.connect_voice_worker(engine);
    state.store.set_voice_router(query.router);
    let calls = state
        .store
        .list_calls(None, true, MAX_SNAPSHOT_CALLS)
        .await?;
    let snapshot = Event::default()
        .event("snapshot")
        .data(json!({ "calls": calls }).to_string());
    let changes = BroadcastStream::new(changes).map(|item| {
        item.map(|event| match event {
            HubEvent::CallUpdated(call) => Some(call_event(&call)),
            _ => None,
        })
    });
    let speaker = state.clone();
    // One at a time and in order, so a stop cannot overtake what it stops.
    let speech = BroadcastStream::new(speech).then(move |item| {
        let state = speaker.clone();
        async move {
            match item {
                Ok(command) => Ok(Some(speech_event(state, command).await)),
                Err(lagged) => Err(lagged),
            }
        }
    });
    let samples = state
        .voice
        .as_ref()
        .map(|voice| voice.voices.subscribe())
        .ok_or_else(|| ApiError::not_found("voice"))?;
    // Whoever asked for a missed sample gives up on it, so falling behind loses nothing else.
    let samples = BroadcastStream::new(samples).filter_map(|item| {
        future::ready(item.ok().map(|request| {
            Ok(Some(
                Event::default()
                    .event("preview_voice")
                    .data(json!(request).to_string()),
            ))
        }))
    });
    let changes = stream::select(changes, samples);
    // Speech goes first: it is sent once, so it must be out before a stream that fell behind on
    // calls is closed.
    let live = stream::select_with_strategy(speech, changes, |(): &mut ()| PollNext::Left)
        // A worker that fell behind reconnects and starts from a new snapshot.
        .take_while(|item| future::ready(item.is_ok()))
        .filter_map(|item| future::ready(item.ok().flatten()));
    let frames = stream::once(future::ready(snapshot))
        .chain(live)
        .take_until(wait_for_shutdown(state.shutdown_rx.clone()))
        .map(move |frame| {
            // Held by the stream, so the worker counts as connected until it goes.
            let _connected = &connection;
            Ok::<_, Infallible>(frame)
        });
    Ok(Sse::new(frames)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response())
}

#[derive(Debug, Deserialize)]
struct TicketRequest {
    identity: String,
}

async fn find_call(state: &AppState, id: &str) -> ApiResult<Call> {
    state
        .store
        .get_call(id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("call '{id}'")))
}

/// `POST /api/voice/worker/calls/{id}/token`: the worker's ear, or one invited agent's voice.
async fn ticket(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<TicketRequest>,
) -> ApiResult<Json<Ticket>> {
    let call = find_call(&state, &id).await?;
    if !call.is_active() {
        return Err(ApiError(BridgeError::Conflict(
            "this call has ended".to_string(),
        )));
    }
    let identity = body.identity.as_str();
    let (grant, name) = if identity == "worker" {
        (VideoGrant::Listener, "worker")
    } else {
        let agent = identity
            .strip_prefix("agent:")
            .filter(|agent| call.has_present(agent, ParticipantKind::Agent))
            .ok_or_else(|| {
                ApiError::bad_request("identity must be 'worker' or an agent in this call")
            })?;
        (VideoGrant::Speaker, agent)
    };
    let voice = state
        .voice
        .as_ref()
        .ok_or_else(|| ApiError::not_found("voice"))?;
    Ok(Json(voice.ticket(&call, identity, name, grant)))
}

#[derive(Debug, Deserialize)]
struct TranscriptRequest {
    identity: String,
    utterance_id: String,
    text: String,
    #[serde(rename = "final")]
    is_final: bool,
    started_at_ms: i64,
}

/// `POST /api/voice/worker/calls/{id}/transcript`: what a person is saying, or said.
async fn transcript(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<TranscriptRequest>,
) -> ApiResult<StatusCode> {
    // Only people are transcribed. What an agent said comes from its speech reports.
    let speaker = body
        .identity
        .strip_prefix("user:")
        .ok_or_else(|| ApiError::bad_request("identity must be 'user:<handle>'"))?;
    state
        .store
        .heard_call_line(
            &id,
            HeardLine {
                speaker: speaker.to_string(),
                utterance_id: body.utterance_id,
                text: body.text,
                is_final: body.is_final,
                started_at_ms: body.started_at_ms,
            },
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
struct SpeechRequest {
    state: SpeechState,
    played_chars: Option<usize>,
}

/// `POST /api/voice/worker/calls/{id}/speech/{speech_id}`: how speaking a reply went.
async fn speech_report(
    State(state): State<AppState>,
    Path((id, speech_id)): Path<(String, String)>,
    Json(body): Json<SpeechRequest>,
) -> ApiResult<StatusCode> {
    let report = SpeechReport {
        state: body.state,
        played_chars: body.played_chars,
    };
    state.store.report_speech(&id, &speech_id, report).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/voice/worker/calls/{id}/status`: whether the speech vendors are working.
async fn vendor_status(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<VendorStatus>,
) -> ApiResult<StatusCode> {
    state.store.report_voice_status(&id, body).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
struct UsageRequest {
    kind: WorkerUsageKind,
    #[serde(default)]
    audio_seconds: Option<f64>,
    #[serde(default)]
    characters: i64,
    #[serde(default)]
    input_tokens: i64,
    #[serde(default)]
    output_tokens: i64,
    #[serde(default)]
    cost_usd: Option<f64>,
}

fn parse_cost(cost_usd: Option<f64>) -> ApiResult<UsdCost> {
    match cost_usd {
        None => Ok(UsdCost(0)),
        Some(usd) if usd.is_finite() && (0.0..=1.0e9).contains(&usd) => Ok(UsdCost::from_usd(usd)),
        Some(_) => Err(ApiError::bad_request(
            "cost_usd must be a finite non-negative number",
        )),
    }
}

/// `POST /api/voice/worker/calls/{id}/usage`: adds STT, TTS, or router usage to a call's totals.
#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
async fn worker_usage(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<UsageRequest>,
) -> ApiResult<StatusCode> {
    let max_secs = MAX_WORKER_USAGE_AUDIO_MS as f64 / 1000.0;
    let audio_ms = match body.audio_seconds {
        None => 0,
        Some(secs) if secs.is_finite() && secs >= 0.0 && secs <= max_secs => {
            (secs * 1000.0).round() as i64
        }
        Some(_) => {
            return Err(ApiError::bad_request(format!(
                "audio_seconds must be between 0 and {max_secs}"
            )));
        }
    };
    let cost_usd = parse_cost(body.cost_usd)?;
    state
        .store
        .record_worker_call_usage(
            &id,
            WorkerCallUsage {
                kind: body.kind,
                audio_ms,
                characters: body.characters,
                input_tokens: body.input_tokens,
                output_tokens: body.output_tokens,
                cost_usd,
            },
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Default, Deserialize)]
struct RouterTokens {
    #[serde(default)]
    input_tokens: i64,
    #[serde(default)]
    output_tokens: i64,
}

#[derive(Debug, Deserialize)]
struct RouteAnswer {
    #[serde(flatten)]
    decision: RouteDecision,
    #[serde(default)]
    usage: Option<RouterTokens>,
    #[serde(default)]
    cost_usd: Option<f64>,
}

/// `POST /api/voice/worker/calls/{id}/routes/{route_id}`: what the router picked, and what asking
/// it used.
async fn route_answer(
    State(state): State<AppState>,
    Path((id, route_id)): Path<(String, String)>,
    Json(body): Json<RouteAnswer>,
) -> ApiResult<StatusCode> {
    // Counted whether or not the answer is still wanted: the vendor was asked.
    let tokens = body.usage.unwrap_or_default();
    let usage = WorkerCallUsage {
        kind: WorkerUsageKind::Router,
        audio_ms: 0,
        characters: 0,
        input_tokens: tokens.input_tokens,
        output_tokens: tokens.output_tokens,
        cost_usd: parse_cost(body.cost_usd)?,
    };
    state.store.record_worker_call_usage(&id, usage).await?;
    state
        .store
        .answer_call_route(&id, &route_id, body.decision)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/voice/worker/voices`: which voices the worker can speak with.
async fn voice_catalog(
    State(state): State<AppState>,
    Json(catalog): Json<VoiceCatalog>,
) -> ApiResult<StatusCode> {
    catalog.validate()?;
    let voice = state
        .voice
        .as_ref()
        .ok_or_else(|| ApiError::not_found("voice"))?;
    voice.voices.set_catalog(catalog);
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/voice/worker/previews/{id}`: a voice sample, or nothing when it could not be made.
async fn preview_audio(
    State(state): State<AppState>,
    Path(id): Path<String>,
    audio: Bytes,
) -> ApiResult<StatusCode> {
    let voice = state
        .voice
        .as_ref()
        .ok_or_else(|| ApiError::not_found("voice"))?;
    if voice.voices.answer(&id, audio.into()) {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found(format!("preview '{id}'")))
    }
}

/// `POST /api/voice/worker/calls/{id}/participants/{handle}/left`: a person's connection dropped.
async fn participant_left(
    State(state): State<AppState>,
    Path((id, handle)): Path<(String, String)>,
) -> ApiResult<Json<Call>> {
    let was_running = find_call(&state, &id).await?.is_active();
    let call = state
        .store
        .leave_call(&id, &handle, ParticipantKind::Human)
        .await?;
    if was_running
        && !call.is_active()
        && let Some(voice) = state.voice.as_ref()
    {
        voice.close_room(&call.id);
    }
    Ok(Json(call))
}
