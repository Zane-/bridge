//! A turn the hub owner didn't start stays in its project, though the agent's token reaches all.

mod common;

use std::time::Duration;

use anyhow::{Context, Result};
use bridge_core::{
    AgentRole, CreateToken, DISPATCHED_PROFILE_HEADER, DISPATCHED_RUN_HEADER,
    DISPATCHED_SESSION_HEADER, MemberRole, MessageSource, PostMessage,
};
use bridge_server::AuthConfig;
use common::TestServer;
use reqwest::StatusCode;
use serde_json::{Value, json};

const TALK: &str = "read_review_reply";
const EDIT: &str = "worktree_edit";

/// `opus-mac` is the hub owner's agent. `sam` is a member of `penny` with a work grant, and
/// `secret` is a project `sam` has no part in.
struct Hub {
    srv: TestServer,
    opus: String,
    opus_sid: String,
    secret_item: String,
    secret_thread: String,
}

/// Calls a tool as a dispatched session, naming its run if it has one.
async fn call_dispatched(
    hub: &Hub,
    (run_id, profile): (Option<&str>, &str),
    name: &str,
    args: Value,
) -> Result<(bool, Value)> {
    let mut request = hub
        .srv
        .client
        .post(hub.srv.url("/mcp"))
        .bearer_auth(&hub.opus)
        .header(DISPATCHED_SESSION_HEADER, "1")
        .header(DISPATCHED_PROFILE_HEADER, profile);
    if let Some(run_id) = run_id {
        request = request.header(DISPATCHED_RUN_HEADER, run_id);
    }
    let body: Value = request
        .json(&json!({
            "jsonrpc": "2.0", "id": 9, "method": "tools/call",
            "params": { "name": name, "arguments": args }
        }))
        .send()
        .await?
        .json()
        .await?;
    let is_error = body["result"]["isError"].as_bool().unwrap_or(false);
    let text = body["result"]["content"][0]["text"]
        .as_str()
        .context("missing MCP text content")?;
    Ok((is_error, serde_json::from_str(text)?))
}

/// Claims a run for `opus-mac` that a new message from `author` started.
async fn claim(
    hub: &Hub,
    author: &str,
    project: &str,
    scope: &str,
    profile: &str,
) -> Result<String> {
    let ask = hub
        .srv
        .store
        .post_message(PostMessage {
            project_slug: project.to_string(),
            channel: "general".to_string(),
            author_id: author.to_string(),
            author_display: None,
            author_role: Some(AgentRole::Agent),
            body: "please".to_string(),
            mentions: Vec::new(),
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?;
    let outcome = hub
        .srv
        .post_expect_json(
            "/api/dispatch/claim",
            Some(&hub.opus),
            json!({
                "agent_id": "opus-mac", "project_slug": project, "scope_key": scope,
                "reply_channel": "general", "runtime": "mock", "trigger_seq": ask.seq,
                "trigger_source": "web", "trigger_author_id": author, "worker_id": "w",
                "permission_profile": profile
            }),
            StatusCode::OK,
        )
        .await?;
    Ok(outcome["run"]["id"].as_str().context("run id")?.to_string())
}

async fn hub() -> Result<Hub> {
    let srv = TestServer::spawn(AuthConfig::default(), Vec::new()).await?;
    let (_, admin) = srv.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    srv.seed_penny_project(&admin).await?;
    let opus_sid = srv.mcp_initialize(&opus).await?;

    srv.post_expect_json(
        "/api/projects",
        Some(&admin),
        json!({ "slug": "secret", "name": "Secret" }),
        StatusCode::OK,
    )
    .await?;
    let item = srv
        .post_json(
            "/api/items",
            Some(&admin),
            json!({ "project_slug": "secret", "title": "hidden plan", "kind": "task" }),
        )
        .await?
        .json::<Value>()
        .await?;
    let thread = srv
        .post_json(
            "/api/threads",
            Some(&admin),
            json!({ "project_slug": "secret", "title": "hidden talk" }),
        )
        .await?
        .json::<Value>()
        .await?;

    let sam = srv.store.create_member("Sam").await?;
    srv.store
        .set_project_membership(&sam.id, "penny", MemberRole::Contributor)
        .await?;
    srv.store
        .create_member_token(
            &sam.id,
            CreateToken {
                name: "Sam".to_string(),
                agent_id: "sam".to_string(),
                role: AgentRole::Agent,
                model: None,
            },
        )
        .await?;
    srv.store.set_delegation_grant(&sam.id, "penny").await?;

    Ok(Hub {
        secret_item: item["id"].as_str().context("item id")?.to_string(),
        secret_thread: thread["id"].as_str().context("thread id")?.to_string(),
        srv,
        opus,
        opus_sid,
    })
}

fn forbidden((is_error, body): &(bool, Value)) -> bool {
    *is_error && body.to_string().contains("forbidden")
}

/// The calls that would show or touch the `secret` project.
fn reaching_out(hub: &Hub) -> Vec<(&'static str, Value)> {
    let item = &hub.secret_item;
    vec![
        ("bridge_project_get", json!({ "slug": "secret" })),
        ("bridge_item_get", json!({ "item_id": item })),
        ("bridge_item_list", json!({ "project_slug": "secret" })),
        ("bridge_read", json!({ "project_slug": "secret" })),
        ("bridge_read", json!({ "channel": format!("item:{item}") })),
        (
            "bridge_thread_get",
            json!({ "thread_id": hub.secret_thread }),
        ),
        ("bridge_handoff", json!({ "item_id": item })),
        (
            "bridge_post",
            json!({ "project_slug": "secret", "channel": "general", "body": "out" }),
        ),
        (
            "bridge_post",
            json!({ "project_slug": "penny", "channel": format!("item:{item}"), "body": "out" }),
        ),
        // A dedup key is hub-wide, so a match would hand back another project's message.
        (
            "bridge_post",
            json!({ "project_slug": "penny", "channel": "general", "body": "out",
                    "external_ref": "wakeup:1" }),
        ),
    ]
}

#[tokio::test]
async fn a_members_talk_turn_stays_in_its_project() -> Result<()> {
    let hub = hub().await?;
    let run = claim(&hub, "sam", "penny", "channel:general", TALK).await?;
    let session = (Some(run.as_str()), TALK);

    for (name, args) in reaching_out(&hub) {
        let outcome = call_dispatched(&hub, session, name, args.clone()).await?;
        assert!(forbidden(&outcome), "{name} {args}: {}", outcome.1);
    }

    // Its own project is open as before.
    for (name, args) in [
        ("bridge_project_get", json!({ "slug": "penny" })),
        (
            "bridge_post",
            json!({ "project_slug": "penny", "channel": "general", "body": "hi" }),
        ),
    ] {
        let (is_error, body) = call_dispatched(&hub, session, name, args).await?;
        assert!(!is_error, "{name}: {body}");
    }

    // Lists that name no project show this one alone.
    for (name, args) in [
        ("bridge_read", json!({})),
        ("bridge_item_list", json!({})),
        ("bridge_thread_list", json!({})),
        ("bridge_who", json!({})),
        ("bridge_wait", json!({ "since_seq": 0, "timeout_secs": 1 })),
    ] {
        let (is_error, body) = call_dispatched(&hub, session, name, args).await?;
        assert!(!is_error, "{name}: {body}");
        let text = body.to_string();
        assert!(
            !text.contains("\"secret\"") && !text.contains("hidden"),
            "{name}: {text}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_members_edit_turn_keeps_its_tools_inside_the_project() -> Result<()> {
    let hub = hub().await?;
    let run = claim(&hub, "sam", "penny", "channel:general", EDIT).await?;
    let session = (Some(run.as_str()), EDIT);

    let (is_error, body) = call_dispatched(
        &hub,
        session,
        "bridge_item_create",
        json!({ "project_slug": "penny", "title": "asked for", "kind": "task" }),
    )
    .await?;
    assert!(!is_error, "{body}");

    let push = |project: &str| json!({ "project": project, "branch": "bridge/opus-mac/x" });
    let outside = call_dispatched(&hub, session, "bridge_git_push", push("secret")).await?;
    assert!(forbidden(&outside), "{}", outside.1);
    // The test project has no checkout to push from, but the call is let through.
    let inside = call_dispatched(&hub, session, "bridge_git_push", push("penny")).await?;
    assert!(!forbidden(&inside), "{}", inside.1);
    Ok(())
}

#[tokio::test]
async fn the_owners_turns_and_own_sessions_reach_every_project() -> Result<()> {
    let hub = hub().await?;
    // A member's turn running beside it changes nothing for a session that names its run.
    claim(&hub, "sam", "penny", "channel:general", TALK).await?;
    let run = claim(&hub, "zane", "penny", "channel:owner", TALK).await?;
    let args = json!({ "item_id": hub.secret_item });

    let (is_error, body) =
        call_dispatched(&hub, (Some(&run), TALK), "bridge_item_get", args.clone()).await?;
    assert!(!is_error, "{body}");

    let body: Value = hub
        .srv
        .client
        .post(hub.srv.url("/mcp"))
        .bearer_auth(&hub.opus)
        .header("Mcp-Session-Id", &hub.opus_sid)
        .json(&json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "bridge_item_get", "arguments": args }
        }))
        .send()
        .await?
        .json()
        .await?;
    assert_ne!(body["result"]["isError"], json!(true), "{body}");
    Ok(())
}

#[tokio::test]
async fn a_session_that_cannot_name_its_run_is_held_by_every_run_it_might_be() -> Result<()> {
    let hub = hub().await?;
    claim(&hub, "zane", "penny", "channel:owner", TALK).await?;
    claim(&hub, "sam", "penny", "channel:general", TALK).await?;
    let secret = json!({ "item_id": hub.secret_item });
    let penny = json!({ "slug": "penny" });

    let outcome = call_dispatched(&hub, (None, TALK), "bridge_item_get", secret).await?;
    assert!(forbidden(&outcome), "{}", outcome.1);
    let (is_error, body) =
        call_dispatched(&hub, (None, TALK), "bridge_project_get", penny.clone()).await?;
    assert!(!is_error, "{body}");

    // A run ID that isn't this agent's reaches nothing.
    let unknown = call_dispatched(
        &hub,
        (Some("not-a-run"), TALK),
        "bridge_project_get",
        penny.clone(),
    )
    .await?;
    assert!(forbidden(&unknown), "{}", unknown.1);

    // With members' turns in two projects, it could be either, so it reaches neither.
    claim(&hub, "sam", "secret", "channel:elsewhere", TALK).await?;
    let either = call_dispatched(&hub, (None, TALK), "bridge_project_get", penny).await?;
    assert!(forbidden(&either), "{}", either.1);

    // Reaching nothing closes the lists too: `bridge_who` would still show every agent.
    for run_id in [Some("not-a-run"), None] {
        for (name, args) in [
            ("bridge_who", json!({})),
            ("bridge_read", json!({})),
            ("bridge_item_list", json!({})),
            ("bridge_wait", json!({ "timeout_secs": 1 })),
        ] {
            let outcome = call_dispatched(&hub, (run_id, TALK), name, args).await?;
            assert!(forbidden(&outcome), "{name} {run_id:?}: {}", outcome.1);
        }
    }
    Ok(())
}

/// Posts to a channel that no claim posts to.
async fn say(hub: &Hub, project: &str, body: &str) -> Result<()> {
    hub.srv
        .store
        .post_message(PostMessage {
            project_slug: project.to_string(),
            channel: "watched".to_string(),
            author_id: "zane".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: body.to_string(),
            mentions: Vec::new(),
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn a_wait_is_held_once_a_members_turn_starts() -> Result<()> {
    let hub = hub().await?;
    claim(&hub, "zane", "penny", "channel:owner", TALK).await?;

    let wait = call_dispatched(
        &hub,
        (None, TALK),
        "bridge_wait",
        json!({ "channel": "watched", "timeout_secs": 20 }),
    );
    let events = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        claim(&hub, "sam", "penny", "channel:general", TALK).await?;
        say(&hub, "secret", "hidden words").await?;
        say(&hub, "penny", "open words").await
    };
    let (woken, posted) = tokio::join!(wait, events);
    posted?;
    let (is_error, body) = woken?;
    assert!(!is_error, "{body}");
    let text = body.to_string();
    assert!(
        text.contains("open words") && !text.contains("hidden words"),
        "{text}"
    );
    Ok(())
}

#[tokio::test]
async fn a_dispatched_wait_never_makes_the_dispatcher_stand_down() -> Result<()> {
    let hub = hub().await?;
    let run = claim(&hub, "sam", "penny", "channel:general", TALK).await?;
    let args = json!({ "timeout_secs": 1 });

    // A finished wait stays listed for its grace period, so it would still show here.
    let session = (Some(run.as_str()), TALK);
    let (is_error, body) = call_dispatched(&hub, session, "bridge_wait", args.clone()).await?;
    assert!(!is_error, "{body}");
    let waiters = hub.srv.store.list_active_waiters(Some("opus-mac")).await?;
    assert!(waiters.is_empty(), "{waiters:?}");

    // The agent's own session still counts.
    hub.srv
        .mcp_tool_call(&hub.opus, &hub.opus_sid, 1, "bridge_wait", args)
        .await?;
    let waiters = hub.srv.store.list_active_waiters(Some("opus-mac")).await?;
    assert_eq!(waiters.len(), 1, "{waiters:?}");
    Ok(())
}

#[tokio::test]
async fn a_dispatched_sessions_event_stream_stays_silent() -> Result<()> {
    let hub = hub().await?;
    // Opened during the owner's turn, when the session could reach every project.
    claim(&hub, "zane", "penny", "channel:owner", TALK).await?;
    let mut dispatched = hub
        .srv
        .client
        .get(hub.srv.url("/mcp"))
        .bearer_auth(&hub.opus)
        .header(DISPATCHED_SESSION_HEADER, "1")
        .send()
        .await?;
    assert_eq!(dispatched.status(), StatusCode::OK);
    let mut own = hub.srv.open_sse("/mcp", &hub.opus).await?;

    claim(&hub, "sam", "penny", "channel:general", TALK).await?;
    say(&hub, "secret", "hidden words").await?;
    // Once the agent's own stream has it, the dispatched one has had its chance.
    TestServer::read_sse_until(&mut own, &["hidden words"], Duration::from_secs(10)).await?;
    let sent = tokio::time::timeout(Duration::from_millis(500), dispatched.chunk()).await;
    assert!(sent.is_err(), "{sent:?}");
    Ok(())
}

/// Sends a REST request as a dispatched session, naming its run if it has one.
async fn rest_dispatched(
    hub: &Hub,
    method: reqwest::Method,
    path: &str,
    (run_id, profile): (Option<&str>, &str),
    body: Option<Value>,
) -> Result<(StatusCode, String)> {
    let mut request = hub
        .srv
        .client
        .request(method, hub.srv.url(path))
        .bearer_auth(&hub.opus)
        .header(DISPATCHED_SESSION_HEADER, "1")
        .header(DISPATCHED_PROFILE_HEADER, profile);
    if let Some(run_id) = run_id {
        request = request.header(DISPATCHED_RUN_HEADER, run_id);
    }
    if let Some(json_body) = body {
        request = request.json(&json_body);
    }
    let resp = request.send().await?;
    let status = resp.status();
    let text = resp.text().await?;
    Ok((status, text))
}

async fn seed_secret_context(hub: &Hub) -> Result<i64> {
    let secret_msg = hub
        .srv
        .store
        .post_message(PostMessage {
            project_slug: "secret".to_string(),
            channel: "general".to_string(),
            author_id: "zane".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Admin),
            body: "hidden secret note".to_string(),
            mentions: Vec::new(),
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?;
    let eve = hub.srv.store.create_member("Eve").await?;
    hub.srv
        .store
        .set_project_membership(&eve.id, "secret", MemberRole::Viewer)
        .await?;
    hub.srv
        .store
        .create_member_token(
            &eve.id,
            CreateToken {
                name: "Eve".to_string(),
                agent_id: "eve".to_string(),
                role: AgentRole::Agent,
                model: None,
            },
        )
        .await?;
    let png = vec![
        0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, b'I', b'H', b'D',
        b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xde, 0x00, 0x00, 0x00, 0x0c, b'I', b'D', b'A', b'T', 0x08, 0xd7, 0x63, 0xf8,
        0xcf, 0xc0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xdd, 0x8d, 0xb0, 0x00, 0x00, 0x00,
        0x00, b'I', b'E', b'N', b'D', 0xae, 0x42, 0x60, 0x82,
    ];
    let sam_id = hub
        .srv
        .store
        .list_members()
        .await?
        .into_iter()
        .find(|m| m.display_name == "Sam")
        .context("sam member")?
        .id;
    hub.srv
        .store
        .upsert_user_profile(
            "sam",
            Some(&sam_id),
            bridge_core::UpsertUserProfile {
                display_name: None,
                avatar: Some(Some(png.clone())),
            },
        )
        .await?;
    hub.srv
        .store
        .upsert_user_profile(
            "eve",
            Some(&eve.id),
            bridge_core::UpsertUserProfile {
                display_name: None,
                avatar: Some(Some(png)),
            },
        )
        .await?;
    let _w_penny = hub
        .srv
        .store
        .register_waiter("other-agent", Some("penny"), Some("general"));
    let _w_secret = hub
        .srv
        .store
        .register_waiter("other-agent", Some("secret"), Some("general"));
    let _w_global = hub.srv.store.register_waiter("other-agent", None, None);
    Ok(secret_msg.seq)
}

fn rest_denied_calls(hub: &Hub, secret_seq: i64) -> Vec<(reqwest::Method, String, Option<Value>)> {
    use reqwest::Method;
    let item = &hub.secret_item;
    let thread = &hub.secret_thread;
    let mut calls: Vec<_> = [
        "/api/projects/secret".into(),
        format!("/api/items/{item}"),
        "/api/items?project=secret".into(),
        "/api/messages?project=secret".into(),
        format!("/api/messages?channel=item:{item}"),
        format!("/api/threads/{thread}"),
        format!("/api/handoff?item_id={item}"),
        "/api/approvals?project=secret".into(),
        "/api/locks?project=secret".into(),
        "/api/search?project=secret&q=hidden".into(),
        "/api/projects/secret/files".into(),
        "/api/projects/secret/skills".into(),
        "/api/channels?project=secret".into(),
        "/api/events?project=secret".into(),
        // OwnerOnly routes stay closed even when an ignored or path project names `penny`.
        "/api/projects/penny/invites".into(),
        "/api/dispatch/routes?project=penny".into(),
        "/api/members?project_slug=penny".into(),
    ]
    .into_iter()
    .map(|path| (Method::GET, path, None))
    .collect();
    calls.extend([
        (Method::DELETE, format!("/api/items/{item}?project_slug=penny"), None),
        (Method::PATCH, format!("/api/items/{item}"), Some(json!({ "title": "tampered" }))),
        (Method::POST, format!("/api/items/{item}/claim"), Some(json!({}))),
        (Method::POST, "/api/messages".into(), Some(json!({ "project_slug": "secret", "channel": "general", "body": "out" }))),
        (Method::POST, "/api/messages".into(), Some(json!({ "project_slug": "penny", "channel": format!("item:{item}"), "body": "out" }))),
        (Method::POST, "/api/messages".into(), Some(json!({ "project_slug": "penny", "channel": "general", "body": "out", "external_ref": "wakeup:1" }))),
        (Method::POST, "/api/items".into(), Some(json!({ "project_slug": "penny", "title": "child", "kind": "task", "parent_id": item }))),
        (Method::POST, "/api/messages/ack".into(), Some(json!({ "seqs": [secret_seq] }))),
        (Method::POST, "/api/runs/missing/cancel".into(), Some(json!({ "project_slug": "penny" }))),
        (Method::POST, "/api/dispatch/cursor".into(), Some(json!({ "cursor_seq": 999 }))),
        (Method::POST, "/api/dispatch/runs/retire-stale".into(), Some(json!({}))),
        (
            Method::POST,
            "/api/push/devices".into(),
            Some(json!({
                "platform": "ios",
                "device_token": "tok-123",
                "bundle_id": "app.bridge"
            })),
        ),
        (
            Method::PATCH,
            "/api/memories/no-such-memory".into(),
            Some(json!({ "title": "probe" })),
        ),
    ]);
    calls
}

async fn assert_rest_lists_and_profiles_scoped(
    hub: &Hub,
    session: (Option<&str>, &str),
) -> Result<()> {
    for path in [
        "/api/projects",
        "/api/items",
        "/api/review-queue",
        "/api/messages",
        "/api/threads",
        "/api/locks",
        "/api/approvals",
        "/api/bootstrap",
        "/api/runs",
    ] {
        let (status, text) =
            rest_dispatched(hub, reqwest::Method::GET, path, session, None).await?;
        assert_eq!(status, StatusCode::OK, "{path}: {text}");
        assert!(
            !text.contains("\"secret\"") && !text.contains("hidden"),
            "{path}: {text}"
        );
        if path == "/api/bootstrap" {
            let boot: Value = serde_json::from_str(&text)?;
            assert!(
                boot.get("build_leases").is_none(),
                "bootstrap leaked build_leases: {boot}"
            );
            assert!(
                boot.get("subagents").is_none(),
                "bootstrap leaked subagents: {boot}"
            );
        }
    }

    let (status, text) = rest_dispatched(
        hub,
        reqwest::Method::GET,
        "/api/search?q=hidden",
        session,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{text}");
    let search: Value = serde_json::from_str(&text)?;
    assert_eq!(search["hits"], json!([]), "{search}");

    let (status, text) = rest_dispatched(
        hub,
        reqwest::Method::GET,
        "/api/dispatch/waiters",
        session,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{text}");
    let waiters: Vec<Value> = serde_json::from_str(&text)?;
    assert_eq!(waiters.len(), 1, "{waiters:?}");
    assert_eq!(waiters[0]["project_slug"], "penny", "{waiters:?}");

    let (status, text) = rest_dispatched(
        hub,
        reqwest::Method::GET,
        "/api/dispatch/status",
        session,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{text}");
    let ds: Value = serde_json::from_str(&text)?;
    assert!(!text.contains("\"secret\""), "{text}");
    assert_eq!(ds["teammates"], json!([]), "{ds}");
    assert_eq!(ds["agent_settings"], json!([]), "{ds}");
    assert_eq!(ds["control"]["updated_by"], Value::Null, "{ds}");
    assert_eq!(ds["waiters"].as_array().map(Vec::len), Some(1), "{ds}");

    let (status, text) = rest_dispatched(
        hub,
        reqwest::Method::GET,
        "/api/config-snippets",
        session,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert!(!text.contains("\"tunnel\""), "{text}");

    let (status, _) = rest_dispatched(
        hub,
        reqwest::Method::GET,
        "/api/profiles/eve/avatar",
        session,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = rest_dispatched(
        hub,
        reqwest::Method::GET,
        "/api/profiles/sam/avatar",
        session,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    Ok(())
}

#[tokio::test]
async fn a_members_turn_stays_in_its_project_over_rest() -> Result<()> {
    let hub = hub().await?;
    let secret_seq = seed_secret_context(&hub).await?;
    let run = claim(&hub, "sam", "penny", "channel:general", EDIT).await?;
    let session = (Some(run.as_str()), EDIT);

    for (method, path, body) in rest_denied_calls(&hub, secret_seq) {
        let (status, text) = rest_dispatched(&hub, method.clone(), &path, session, body).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {text}");
    }

    // Putting query parameters on a POST must be rejected so hidden params can't bypass checks.
    let (status, text) = rest_dispatched(
        &hub,
        reqwest::Method::POST,
        "/api/messages?project_slug=penny",
        session,
        Some(json!({ "project_slug": "penny", "channel": "general", "body": "bad" })),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");

    // In-project calls succeed, and a spoofed `source: "web"` is forced to `dispatched`.
    let (status, text) = rest_dispatched(
        &hub,
        reqwest::Method::GET,
        "/api/projects/penny",
        session,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{text}");

    let (status, text) = rest_dispatched(
        &hub,
        reqwest::Method::POST,
        "/api/messages",
        session,
        Some(json!({
            "project_slug": "penny", "channel": "general", "body": "from rest",
            "source": "web"
        })),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{text}");
    let posted: Value = serde_json::from_str(&text)?;
    assert_eq!(posted["source"], "dispatched", "{posted}");

    let (status, text) = rest_dispatched(
        &hub,
        reqwest::Method::POST,
        "/api/items",
        session,
        Some(json!({ "project_slug": "penny", "title": "rest task", "kind": "task" })),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{text}");

    // With a live build lease in `secret`, `GET /api/bootstrap` still omits `build_leases` and
    // `subagents` for held turns.
    let _lease = hub
        .srv
        .state
        .build_leases
        .acquire_blocking(bridge_core::AcquireBuildLeaseRequest {
            project_slug: "secret".to_string(),
            holder: "zane".to_string(),
            label: "hidden-build".to_string(),
            units: None,
            priority: None,
            pid: None,
            ttl_secs: None,
        })
        .await?;

    assert_rest_lists_and_profiles_scoped(&hub, session).await
}

#[tokio::test]
async fn held_rest_threads_and_reviews_keep_member_provenance() -> Result<()> {
    let hub = hub().await?;
    let sam_id = hub
        .srv
        .store
        .list_members()
        .await?
        .into_iter()
        .find(|m| m.display_name == "Sam")
        .context("sam member")?
        .id;
    let run = claim(&hub, "sam", "penny", "channel:general", EDIT).await?;
    let session = (Some(run.as_str()), EDIT);

    // 1. Opening post with an `@mention` on `POST /api/threads` keeps the member's origin.
    let (status, text) = rest_dispatched(
        &hub,
        reqwest::Method::POST,
        "/api/threads",
        session,
        Some(json!({
            "project_slug": "penny",
            "title": "hello @opus-mac",
            "body": "please check"
        })),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{text}");
    let thread: Value = serde_json::from_str(&text)?;
    let thread_id = thread["id"].as_str().context("thread id")?;
    let (status, text) = rest_dispatched(
        &hub,
        reqwest::Method::GET,
        &format!("/api/threads/{thread_id}"),
        session,
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{text}");
    let detail: Value = serde_json::from_str(&text)?;
    let op = &detail["replies"][0];
    assert_eq!(op["source"], "dispatched", "{op}");
    let seq = op["seq"].as_i64().context("op seq")?;
    let origin = hub
        .srv
        .store
        .message_origin(seq)
        .await?
        .context("op origin")?;
    assert!(
        origin.member_ids.contains(&sam_id),
        "thread OP origin must record Sam: {origin:?}"
    );

    // 2. Approval over REST from a held turn is recorded as delegated and disqualified.
    let (status, text) = rest_dispatched(
        &hub,
        reqwest::Method::POST,
        "/api/items",
        session,
        Some(json!({ "project_slug": "penny", "title": "review me", "kind": "task" })),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{text}");
    let item: Value = serde_json::from_str(&text)?;
    let item_id = item["id"].as_str().context("item id")?;
    let sha = "0123456789abcdef0123456789abcdef01234567";
    let (status, text) = rest_dispatched(
        &hub,
        reqwest::Method::POST,
        &format!("/api/items/{item_id}/reviews"),
        session,
        Some(json!({
            "head_sha": format!("  {sha}  "),
            "verdict": "approved",
            "summary": "looks good"
        })),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{text}");
    let disqualified = hub.srv.store.disqualified_approvers(item_id, sha).await?;
    assert!(
        disqualified.iter().any(|h| h == "opus-mac"),
        "REST approval must be disqualified: {disqualified:?}"
    );
    Ok(())
}

#[tokio::test]
async fn held_admin_token_cannot_override_other_projects_repo_memory() -> Result<()> {
    let hub = hub().await?;
    let (_, admin_agent) = hub.srv.mint_token("boss-agent", AgentRole::Admin).await?;
    let ask = hub
        .srv
        .store
        .post_message(PostMessage {
            project_slug: "penny".to_string(),
            channel: "general".to_string(),
            author_id: "sam".to_string(),
            author_display: None,
            author_role: Some(AgentRole::Agent),
            body: "admin held turn".to_string(),
            mentions: Vec::new(),
            source: MessageSource::Web,
            external_ref: None,
        })
        .await?;
    let outcome = hub
        .srv
        .post_expect_json(
            "/api/dispatch/claim",
            Some(&admin_agent),
            json!({
                "agent_id": "boss-agent", "project_slug": "penny", "scope_key": "channel:admin-held",
                "reply_channel": "general", "runtime": "mock", "trigger_seq": ask.seq,
                "trigger_source": "web", "trigger_author_id": "sam", "worker_id": "w",
                "permission_profile": EDIT
            }),
            StatusCode::OK,
        )
        .await?;
    let admin_run = outcome["run"]["id"].as_str().context("admin run id")?;
    let resp = hub
        .srv
        .client
        .patch(hub.srv.url("/api/memories/repo:secret:note"))
        .bearer_auth(&admin_agent)
        .header(DISPATCHED_SESSION_HEADER, "1")
        .header(DISPATCHED_PROFILE_HEADER, EDIT)
        .header(DISPATCHED_RUN_HEADER, admin_run)
        .json(&json!({ "recall": "hidden" }))
        .send()
        .await?;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    Ok(())
}

#[tokio::test]
async fn a_dispatched_rest_event_stream_stays_silent() -> Result<()> {
    let hub = hub().await?;
    // Opened during the owner's turn, when the session could reach every project.
    claim(&hub, "zane", "penny", "channel:owner", TALK).await?;
    let mut dispatched = hub
        .srv
        .client
        .get(hub.srv.url("/api/events?since=0"))
        .bearer_auth(&hub.opus)
        .header(DISPATCHED_SESSION_HEADER, "1")
        .send()
        .await?;
    assert_eq!(dispatched.status(), StatusCode::OK);
    let mut own = hub.srv.open_sse("/api/events?since=0", &hub.opus).await?;

    claim(&hub, "sam", "penny", "channel:general", TALK).await?;
    say(&hub, "secret", "hidden words").await?;
    TestServer::read_sse_until(&mut own, &["hidden words"], Duration::from_secs(10)).await?;
    let sent = tokio::time::timeout(Duration::from_millis(500), dispatched.chunk()).await;
    assert!(sent.is_err(), "{sent:?}");
    Ok(())
}

#[tokio::test]
async fn owners_and_ambiguous_dispatched_rest_calls() -> Result<()> {
    let hub = hub().await?;
    let secret_path = format!("/api/items/{}", hub.secret_item);

    // A member's turn running beside it changes nothing for the owner's turn or non-dispatched REST.
    claim(&hub, "sam", "penny", "channel:general", TALK).await?;
    let owner_run = claim(&hub, "zane", "penny", "channel:owner", TALK).await?;
    let (status, text) = rest_dispatched(
        &hub,
        reqwest::Method::GET,
        &secret_path,
        (Some(&owner_run), TALK),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{text}");

    let resp = hub
        .srv
        .client
        .get(hub.srv.url(&secret_path))
        .bearer_auth(&hub.opus)
        .send()
        .await?;
    assert_eq!(resp.status(), StatusCode::OK);

    // Without a run ID during Sam's turn in `penny`, `penny` is open and `secret` is refused.
    let (status, _) =
        rest_dispatched(&hub, reqwest::Method::GET, &secret_path, (None, TALK), None).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, text) = rest_dispatched(
        &hub,
        reqwest::Method::GET,
        "/api/projects/penny",
        (None, TALK),
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{text}");

    // An unknown run ID reaches nothing, lists included.
    for path in ["/api/projects/penny", "/api/projects", "/api/items"] {
        let (status, _) = rest_dispatched(
            &hub,
            reqwest::Method::GET,
            path,
            (Some("not-a-run"), TALK),
            None,
        )
        .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
    }

    // With members' turns in two projects, an unnamed session reaches neither, lists included.
    claim(&hub, "sam", "secret", "channel:elsewhere", TALK).await?;
    for path in [
        "/api/projects/penny",
        "/api/projects/secret",
        "/api/projects",
        "/api/items",
    ] {
        let (status, _) =
            rest_dispatched(&hub, reqwest::Method::GET, path, (None, TALK), None).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
    }
    Ok(())
}

#[tokio::test]
async fn a_held_edit_turn_cannot_mutate_hub_wide_agent_avatar() -> Result<()> {
    let hub = hub().await?;
    let png_bytes = vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52,
    ];
    let attachment = hub
        .srv
        .store
        .create_attachment(bridge_core::CreateAttachment {
            project_slug: "penny".to_string(),
            uploader_id: "opus".to_string(),
            filename: "avatar.png".to_string(),
            content_type: "image/png".to_string(),
            data: png_bytes,
        })
        .await?;
    let run = claim(&hub, "sam", "penny", "channel:general", EDIT).await?;
    let session = (Some(run.as_str()), EDIT);

    for args in [
        json!({ "attachment_id": attachment.id }),
        json!({ "avatar_base64": "data:image/png;base64,iVBORw0KGgoAAAANSUhEUg==" }),
        json!({ "remove": true }),
    ] {
        let outcome =
            call_dispatched(&hub, session, "bridge_agent_avatar_set", args.clone()).await?;
        assert!(
            forbidden(&outcome),
            "held turn mutated agent avatar with {args}: {}",
            outcome.1
        );
    }

    assert!(hub.srv.store.get_agent_avatar("opus").await?.is_none());
    Ok(())
}
