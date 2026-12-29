//! Live Server-Sent Events stream (`GET /api/events?project=<slug>&since=<seq>`).

use std::convert::Infallible;
use std::future;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Extension, Query, State};
use axum::http::{HeaderName, HeaderValue, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use bridge_core::{HubEvent, MAX_MESSAGE_LIMIT, MemberRole, ReadMessagesFilter};
use bridge_mcp::McpCaller;
use bridge_mcp::reach::{self, member_receives};
use futures_util::stream::{self, StreamExt};
use serde::Deserialize;
use tokio::sync::watch;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::wrappers::errors::BroadcastStreamRecvError;
use tracing::warn;

use crate::error::ApiResult;
use crate::routes::{clean_opt, extract_caller};
use crate::state::AppState;

const KEEP_ALIVE_SECS: u64 = 15;

#[derive(Debug, Default, Deserialize)]
pub struct EventsQuery {
    #[serde(default, alias = "project_slug")]
    pub project: Option<String>,
    #[serde(default, alias = "since_seq")]
    pub since: Option<i64>,
}

/// `GET /api/events?project=<slug>&since=<seq>`
///
/// Subscribes to [`bridge_core::BridgeStore::subscribe`] before reading any missed
/// messages (`seq > since`), replays missed messages without duplication, and streams
/// live [`HubEvent`] JSON frames with periodic `: keep-alive` comments.
pub async fn stream_events(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Query(query): Query<EventsQuery>,
) -> ApiResult<Response> {
    let caller = extract_caller(caller_ext)?;
    let project_filter = clean_opt(query.project);
    // Dispatched sessions read through tools, which check every call. The stream can outlive the
    // turn it was opened in, so it tells them nothing, matching `GET /mcp`.
    let silent = caller.dispatched;
    let member = caller.member.as_ref().map(|m| m.member_id.clone());
    let store = Arc::clone(&state.store);

    // Subscribe BEFORE reading backlog so zero live events are lost in the gap.
    let rx = state.store.subscribe();

    let replayed = if !silent && let Some(since_seq) = query.since {
        reach::read_messages(
            state.store.as_ref(),
            &caller.reach(MemberRole::Viewer),
            ReadMessagesFilter {
                project_slug: project_filter.clone(),
                since: Some(since_seq),
                limit: Some(MAX_MESSAGE_LIMIT),
                ..Default::default()
            },
        )
        .await?
    } else {
        Vec::new()
    };

    let max_replayed_seq = replayed.iter().map(|m| m.seq).max().unwrap_or(0);

    let replay_frames: Vec<Result<Event, Infallible>> = replayed
        .into_iter()
        .map(|msg| Ok(hub_event_to_sse(&HubEvent::MessagePosted(msg))))
        .collect();
    let replay_stream = stream::iter(replay_frames);

    // `None` ends the stream and `Some(None)` skips one event.
    let live_stream = BroadcastStream::new(rx)
        .then(move |item| {
            let project_filter = project_filter.clone();
            let member = member.clone();
            let store = Arc::clone(&store);
            async move {
                match item {
                    _ if silent => Some(None),
                    Ok(event) => {
                        if let HubEvent::MessagePosted(ref msg) = event
                            && msg.seq <= max_replayed_seq
                        {
                            return Some(None);
                        }
                        // Approval cards are human-in-the-loop decisions that must reach the UI
                        // even when the user is currently viewing another project (the client
                        // filters its active-project list itself and tracks global pending
                        // approvals).
                        if !matches!(event, HubEvent::ApprovalUpdated(_))
                            && let Some(ref target_project) = project_filter
                            && let Some(event_project) = event.project_slug()
                            && event_project != target_project
                        {
                            return Some(None);
                        }
                        if let Some(ref id) = member
                            && !member_receives(store.as_ref(), id, &event).await?
                        {
                            return Some(None);
                        }
                        Some(Some(hub_event_to_sse(&event)))
                    }
                    Err(BroadcastStreamRecvError::Lagged(skipped)) => {
                        warn!(skipped, "SSE subscriber lagged behind HubEvent broadcast");
                        Some(None)
                    }
                }
            }
        })
        .take_while(|step| future::ready(step.is_some()))
        .filter_map(|step| future::ready(step.flatten().map(Ok::<_, Infallible>)));

    let combined = replay_stream
        .chain(live_stream)
        .take_until(wait_for_shutdown(state.shutdown_rx.clone()));
    let sse = Sse::new(combined).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(KEEP_ALIVE_SECS))
            .text("keep-alive"),
    );

    let mut resp = sse.into_response();
    let headers = resp.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    headers.insert(
        HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    Ok(resp)
}

async fn wait_for_shutdown(mut rx: watch::Receiver<bool>) {
    loop {
        if *rx.borrow() {
            return;
        }
        if rx.changed().await.is_err() {
            // Standalone `AppState::new` tests drop the sender immediately; keep SSE open there.
            std::future::pending::<()>().await;
        }
    }
}

fn hub_event_to_sse(event: &HubEvent) -> Event {
    let payload = serde_json::to_string(event).unwrap_or_default();
    let mut frame = Event::default().event(event.event_name()).data(payload);
    if let HubEvent::MessagePosted(msg) = event {
        frame = frame.id(msg.seq.to_string());
    }
    frame
}
