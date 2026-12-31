//! A hub that fails to take a reply: the same reply is sent again, and no second turn is paid for.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::{StatusCode as Status, header};
use axum::response::{IntoResponse, Response};

use super::*;

const PROPOSING_CLAUDE: &str = r#"#!/bin/sh
printf '%s\n' '{"type":"system","subtype":"init","tools":["Read","Grep","Glob"]}'
while IFS= read -r line; do
  printf '%s\n' "$line" >> turns.jsonl
  printf '%s\n' '{"type":"result","is_error":false,"result":"The build is green.<bridge-proposal>{\"action\":\"propose\",\"kind\":\"task\",\"title\":\"Keep it green\",\"description\":\"D\"}</bridge-proposal>"}'
done
"#;

/// Passes a request on to the hub at `base`.
async fn forward(client: reqwest::Client, base: String, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let path = parts.uri.path_and_query().map_or("", |p| p.as_str());
    let Ok(body) = to_bytes(body, 1 << 20).await else {
        return Status::BAD_REQUEST.into_response();
    };
    let mut headers = parts.headers.clone();
    headers.remove(header::HOST);
    headers.remove(header::CONTENT_LENGTH);
    let sent = client
        .request(parts.method, format!("{base}{path}"))
        .headers(headers)
        .body(body)
        .send()
        .await;
    let Ok(answer) = sent else {
        return Status::BAD_GATEWAY.into_response();
    };
    let status = answer.status();
    let kind = answer.headers().get(header::CONTENT_TYPE).cloned();
    let body = answer.bytes().await.unwrap_or_default();
    let mut response = (status, Body::from(body)).into_response();
    if let Some(kind) = kind {
        response.headers_mut().insert(header::CONTENT_TYPE, kind);
    }
    response
}

/// A front for the hub that answers the first `failures` replies with a server error. Returns its
/// URL and how many replies have been sent to it.
async fn flaky(call: &Call, failures: usize) -> Result<(String, Arc<AtomicUsize>)> {
    let replies = Arc::new(AtomicUsize::new(0));
    let (seen, client) = (Arc::clone(&replies), reqwest::Client::new());
    let base = call.server.base_url.clone();
    let app = Router::new().fallback(move |request: Request| {
        let (seen, client, base) = (Arc::clone(&seen), client.clone(), base.clone());
        async move {
            let path = request.uri().path();
            // The live stream never ends, so it can't be passed on whole.
            if path == "/api/events"
                || (path.ends_with("/speech") && seen.fetch_add(1, Ordering::SeqCst) < failures)
            {
                return Status::SERVICE_UNAVAILABLE.into_response();
            }
            forward(client, base, request).await
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok((url, replies))
}

fn turns(dir: &Path) -> usize {
    std::fs::read_to_string(dir.join("turns.jsonl")).map_or(0, |turns| turns.lines().count())
}

#[tokio::test]
async fn a_reply_the_hub_fails_to_take_is_sent_again_not_rewritten() -> Result<()> {
    let call = call_with_an_agent().await?;
    let dir = std::env::temp_dir().join(format!("bridge-call-resend-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    let mut speech = call.server.store.subscribe_speech();
    let (hub, replies) = flaky(&call, 1).await?;
    let runner = call.dispatcher_at(&hub, &dir, "claude", PROPOSING_CLAUDE)?;
    let (stop, stopped) = watch::channel(false);
    let running = tokio::spawn(async move {
        runner
            .run_until_shutdown(RunOptions::default(), stopped)
            .await
    });

    call.hear("u1", "Builder, is the build green?").await?;
    assert_eq!(spoken(&call, &mut speech).await?.1, "The build is green.");
    assert_eq!(replies.load(Ordering::SeqCst), 2);
    assert_eq!(turns(&dir), 1);
    wait_for_proposal(&call, |p| p["title"] == "Keep it green").await?;

    stop.send(true)?;
    timeout(WAIT, running).await???;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[tokio::test]
async fn a_reply_the_hub_never_takes_is_given_up_after_one_turn() -> Result<()> {
    let call = call_with_an_agent().await?;
    let dir = std::env::temp_dir().join(format!("bridge-call-lost-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    let mut speech = call.server.store.subscribe_speech();
    let (hub, replies) = flaky(&call, usize::MAX).await?;
    let runner = call.dispatcher_at(&hub, &dir, "claude", PROPOSING_CLAUDE)?;
    let (stop, stopped) = watch::channel(false);
    let running = tokio::spawn(async move {
        runner
            .run_until_shutdown(RunOptions::default(), stopped)
            .await
    });

    call.hear("u1", "Builder, is the build green?").await?;
    timeout(WAIT, async {
        while replies.load(Ordering::SeqCst) < 3 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await?;
    wait_for_hand(&call, Value::is_null).await?;
    // The turn was paid for, so it is counted.
    wait_for_replies_used(&call, 1).await?;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(turns(&dir), 1, "it was asked to write the reply again");
    assert_eq!(replies.load(Ordering::SeqCst), 3);
    assert!(speech.try_recv().is_err());
    let path = format!("/api/calls/{}/proposals", call.id);
    let (_, filed) = send(&call.server, Method::GET, &path, &call.person, json!({})).await?;
    assert_eq!(filed, json!([]), "a reply nobody took filed its proposal");

    stop.send(true)?;
    timeout(WAIT, running).await???;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}
