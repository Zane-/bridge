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
