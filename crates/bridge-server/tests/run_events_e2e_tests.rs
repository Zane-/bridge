//! End-to-end tests for the run events API: ingest, SSE fan-out, replay paging, reply linking,
//! cancel RBAC, completion usage/duration, and per-agent stats.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use std::time::Duration;

use anyhow::Result;
use bridge_core::AgentRole;
use bridge_server::AuthConfig;
use reqwest::StatusCode;
use serde_json::{Value, json};

use crate::common::TestServer;

fn claim_body(trigger_seq: i64, scope: &str) -> Value {
    json!({
        "agent_id": "opus-mac",
        "project_slug": "penny",
        "scope_key": scope,
        "reply_channel": "general",
        "runtime": "claude",
        "cwd": "/tmp/penny",
        "permission_profile": "worktree_edit",
        "preassigned_session_id": format!("sess-{trigger_seq}"),
        "trigger_seq": trigger_seq,
        "trigger_source": "web",
        "trigger_author_id": "zane",
        "trigger_author_role": "admin",
        "worker_id": "worker-a",
        "streams_events": true
    })
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn run_events_ingest_stream_replay_cancel_and_stats() -> Result<()> {
    let srv = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await?;
    let (_, viewer) = srv.mint_token("observer", AgentRole::ReadOnly).await?;
    srv.seed_penny_project(&admin).await?;

    let claim = srv
        .post_expect_json(
            "/api/dispatch/claim",
            Some(&opus),
            claim_body(500, "channel:general"),
            StatusCode::OK,
        )
        .await?;
    let run_id = claim["run"]["id"].as_str().unwrap().to_string();
    assert_eq!(claim["run"]["streams_events"], true);
    assert_eq!(claim["run"]["reply_channel"], "general");
    assert_eq!(claim["run"]["permission_profile"], "worktree_edit");
    assert_eq!(claim["run"]["event_count"], 0);

    let mut sse = srv.open_sse("/api/events?project=penny", &viewer).await?;

    // Another agent cannot append to opus-mac's run; read-only cannot append at all.
    let batch = json!({ "events": [
        { "kind": "state", "data": { "state": "running" } },
        { "kind": "text", "data": { "text": "Looking at the failing test with token=hunter2hunter2" } },
        { "kind": "tool_call", "data": {
            "call_id": "t1", "tool": "Bash", "summary": "cargo test -p bridge-store",
            "files": ["crates/bridge-store/src/runs.rs", "/repo/.env"] } },
        { "kind": "tool_result", "data": { "call_id": "t1", "ok": true, "exit_code": 0 } },
        { "kind": "usage", "data": { "input_tokens": 1200, "output_tokens": 300, "cost_usd": 0.0125, "cost_is_per_turn": true } }
    ]});
    let events_path = format!("/api/dispatch/runs/{run_id}/events");
    assert_eq!(
        srv.post_status(&events_path, Some(&neon), batch.clone())
            .await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        srv.post_status(&events_path, Some(&viewer), batch.clone())
            .await?,
        StatusCode::FORBIDDEN
    );
    // Agents can't finish a run through the event stream.
    assert_eq!(
        srv.post_status(
            &events_path,
            Some(&opus),
            json!({ "events": [{ "kind": "state", "data": { "state": "succeeded" } }] })
        )
        .await?,
        StatusCode::BAD_REQUEST
    );

    let ingest = srv
        .post_expect_json(&events_path, Some(&opus), batch, StatusCode::OK)
        .await?;
    assert_eq!(ingest["stored"], 5);
    assert_eq!(ingest["last_seq"], 5);
    assert_eq!(ingest["run"]["state"], "running");
    assert_eq!(ingest["run"]["input_tokens"], 1200);
    assert!((ingest["run"]["cost_usd"].as_f64().unwrap() - 0.0125).abs() < 1e-9);

    let streamed = TestServer::read_sse_until(
        &mut sse,
        &[
            "event: run_event",
            "event: run_updated",
            "cargo test -p bridge-store",
        ],
        Duration::from_secs(3),
    )
    .await?;
    assert!(!streamed.contains("hunter2"), "secret leaked over SSE");

    // Replay paging: has_more and after_seq.
    let page1 = srv
        .get_json(&format!("/api/runs/{run_id}?limit=2"), Some(&viewer))
        .await?;
    assert_eq!(page1["events"].as_array().unwrap().len(), 2);
    assert_eq!(page1["has_more"], true);
    assert_eq!(page1["truncated"], false);
    assert_eq!(page1["events"][0]["kind"], "state");
    assert_eq!(page1["events"][1]["seq"], 2);
    assert!(
        !page1["events"][1]["data"]["text"]
            .as_str()
            .unwrap()
            .contains("hunter2")
    );
    let page2 = srv
        .get_json(&format!("/api/runs/{run_id}?after_seq=2"), Some(&viewer))
        .await?;
    let rest = page2["events"].as_array().unwrap();
    assert_eq!(rest.len(), 3);
    assert_eq!(page2["has_more"], false);
    assert_eq!(
        rest[0]["data"]["files"],
        json!(["crates/bridge-store/src/runs.rs"])
    );

    // The agent's first post in the reply channel links to the run.
    let msg = srv
        .post_expect_json(
            "/api/messages",
            Some(&opus),
            json!({ "project_slug": "penny", "channel": "general", "body": "Fixed it." }),
            StatusCode::CREATED,
        )
        .await?;
    let run_now = srv
        .get_json(&format!("/api/runs/{run_id}"), Some(&viewer))
        .await?;
    assert_eq!(run_now["run"]["reply_message_seq"], msg["seq"]);

    // List filters + bootstrap active_runs.
    let listed = srv
        .get_json(
            "/api/runs?project=penny&scope_key=channel:general&active=true",
            Some(&viewer),
        )
        .await?;
    assert_eq!(listed["runs"].as_array().unwrap().len(), 1);
    let boot = srv
        .get_json("/api/bootstrap?project=penny", Some(&admin))
        .await?;
    assert_eq!(boot["dispatch"]["active_runs"][0]["id"], run_id.as_str());
    assert_eq!(boot["dispatch"]["recent_runs"][0]["id"], run_id.as_str());

    // Cancel: other agents and read-only are refused; the triggering human (admin here) succeeds.
    let cancel_path = format!("/api/runs/{run_id}/cancel");
    assert_eq!(
        srv.post_status(&cancel_path, Some(&neon), json!({}))
            .await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        srv.post_status(&cancel_path, Some(&viewer), json!({}))
            .await?,
        StatusCode::FORBIDDEN
    );
    let cancelled = srv
        .post_expect_json(&cancel_path, Some(&admin), json!({}), StatusCode::ACCEPTED)
        .await?;
    assert_eq!(cancelled["run"]["cancel_requested_by"], "zane");
    assert!(cancelled["run"]["cancel_requested_at"].is_string());

    // Dispatcher finishes the run as cancelled with final usage.
    let done = srv
        .post_expect_json(
            &format!("/api/dispatch/runs/{run_id}/complete"),
            Some(&opus),
            json!({
                "run_state": "cancelled",
                "session_state": "idle",
                "human_triggered": true,
                "error": "cancelled by zane",
                "usage": { "input_tokens": 1500, "output_tokens": 410, "cost_usd": 0.02, "cost_is_per_turn": true }
            }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(done["run"]["state"], "cancelled");
    assert_eq!(done["run"]["output_tokens"], 410);
    assert!(done["run"]["duration_ms"].is_i64());
    assert_eq!(done["run"]["event_count"], 7);

    // Bootstrap immediately drops the completed run from active_runs while surfacing it in recent_runs.
    let boot_after = srv
        .get_json("/api/bootstrap?project=penny", Some(&admin))
        .await?;
    assert_eq!(
        boot_after["dispatch"]["active_runs"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        boot_after["dispatch"]["recent_runs"][0]["id"],
        run_id.as_str()
    );
    assert_eq!(
        boot_after["dispatch"]["recent_runs"][0]["state"],
        "cancelled"
    );

    // Finished runs reject more events and further cancels.
    assert_eq!(
        srv.post_status(
            &events_path,
            Some(&opus),
            json!({ "events": [{ "kind": "text", "data": { "text": "late" } }] })
        )
        .await?,
        StatusCode::CONFLICT
    );
    assert_eq!(
        srv.post_status(&cancel_path, Some(&admin), json!({}))
            .await?,
        StatusCode::CONFLICT
    );

    // A second, successful run for stats.
    let claim2 = srv
        .post_expect_json(
            "/api/dispatch/claim",
            Some(&opus),
            claim_body(501, "channel:general"),
            StatusCode::OK,
        )
        .await?;
    let run2 = claim2["run"]["id"].as_str().unwrap().to_string();
    srv.post_expect_json(
        &format!("/api/dispatch/runs/{run2}/complete"),
        Some(&opus),
        json!({
            "run_state": "succeeded",
            "session_state": "idle",
            "human_triggered": true,
            "usage": { "input_tokens": 100, "output_tokens": 50, "cost_usd": 0.005, "cost_is_per_turn": true }
        }),
        StatusCode::OK,
    )
    .await?;

    let stats = srv
        .get_json("/api/agents/opus-mac/stats?days=7", Some(&viewer))
        .await?;
    assert_eq!(stats["runs"], 2);
    assert_eq!(stats["succeeded"], 1);
    assert_eq!(stats["cancelled"], 1);
    // Cancelled runs don't count against the agent.
    assert!((stats["success_rate"].as_f64().unwrap() - 1.0).abs() < 1e-9);
    assert_eq!(stats["input_tokens"], 1600);
    assert!((stats["cost_usd"].as_f64().unwrap() - 0.025).abs() < 1e-9);
    assert!(stats["p50_duration_ms"].is_i64());
    let by_reason = stats["by_reason"].as_array().unwrap();
    assert_eq!(by_reason.len(), 1);
    assert_eq!(by_reason[0]["reason"], "person");
    assert_eq!(by_reason[0]["runs"], 2);
    assert_eq!(by_reason[0]["cost_reported_runs"], 2);
    assert_eq!(by_reason[0]["cost_usd"], stats["cost_usd"]);

    // Unknown run → 404.
    assert_eq!(
        srv.get_status("/api/runs/drun-missing", Some(&viewer))
            .await?,
        StatusCode::NOT_FOUND
    );
    Ok(())
}

#[tokio::test]
async fn steer_records_event_posts_mention_and_interrupt_requests_cancel() -> Result<()> {
    let srv = TestServer::spawn(AuthConfig::default(), vec![]).await?;
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await?;
    srv.seed_penny_project(&admin).await?;

    let claim = srv
        .post_expect_json(
            "/api/dispatch/claim",
            Some(&opus),
            claim_body(600, "channel:general"),
            StatusCode::OK,
        )
        .await?;
    let run_id = claim["run"]["id"].as_str().unwrap().to_string();
    let steer_path = format!("/api/runs/{run_id}/steer");

    // RBAC + validation.
    assert_eq!(
        srv.post_status(&steer_path, Some(&neon), json!({ "text": "stop" }))
            .await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        srv.post_status(&steer_path, Some(&admin), json!({ "text": "   " }))
            .await?,
        StatusCode::BAD_REQUEST
    );

    // Queue steer on a live run: event + mention message, no cancel.
    let queued = srv
        .post_expect_json(
            &steer_path,
            Some(&admin),
            json!({ "text": "also update the docs" }),
            StatusCode::ACCEPTED,
        )
        .await?;
    assert!(queued["queued_run"].is_null());
    assert!(queued["run"]["cancel_requested_at"].is_null());
    assert_eq!(queued["message"]["author_id"], "zane");
    assert_eq!(queued["message"]["channel"], "general");
    assert_eq!(
        queued["message"]["body"],
        "@opus-mac [steer] also update the docs"
    );
    // The human's steer message must not be linked as the agent's reply.
    let after_queue = srv
        .get_json(&format!("/api/runs/{run_id}"), Some(&admin))
        .await?;
    assert!(after_queue["run"]["reply_message_seq"].is_null());

    // Interrupt steer requests a cancel.
    let interrupt = srv
        .post_expect_json(
            &steer_path,
            Some(&admin),
            json!({ "text": "wrong file, use runs.rs", "mode": "interrupt" }),
            StatusCode::ACCEPTED,
        )
        .await?;
    assert_eq!(interrupt["run"]["cancel_requested_by"], "zane");

    let detail = srv
        .get_json(&format!("/api/runs/{run_id}"), Some(&admin))
        .await?;
    let events = detail["events"].as_array().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["kind"], "steer");
    assert_eq!(events[0]["data"]["mode"], "queue");
    assert_eq!(events[1]["data"]["mode"], "interrupt");
    assert_eq!(events[1]["data"]["author_id"], "zane");

    srv.post_expect_json(
        &format!("/api/dispatch/runs/{run_id}/complete"),
        Some(&opus),
        json!({
            "run_state": "cancelled",
            "session_state": "idle",
            "human_triggered": true,
            "error": "cancelled by operator"
        }),
        StatusCode::OK,
    )
    .await?;

    // Finished run: interrupt is a conflict, queue still delivers a follow-up message.
    assert_eq!(
        srv.post_status(
            &steer_path,
            Some(&admin),
            json!({ "text": "x", "mode": "interrupt" })
        )
        .await?,
        StatusCode::CONFLICT
    );
    srv.post_expect_json(
        &steer_path,
        Some(&admin),
        json!({ "text": "follow-up after cancel" }),
        StatusCode::ACCEPTED,
    )
    .await?;
    Ok(())
}
