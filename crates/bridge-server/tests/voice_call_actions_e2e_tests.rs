//! Letting one call's agents act: who may turn it on, what it opens and when it closes again.

mod call_hub;
mod common;

use anyhow::{Context, Result, ensure};
use bridge_core::{CreateInvite, DISPATCHED_SESSION_HEADER, MemberRole, Origin, RedeemInvite};
use call_hub::{Hub, hub, invite, item, send, session, tool};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

async fn set_actions(hub: &Hub, token: &str, enabled: bool) -> Result<(StatusCode, Value)> {
    send(
        &hub.server,
        Method::POST,
        &format!("/api/calls/{}/actions", hub.call),
        token,
        Some(json!({ "enabled": enabled })),
    )
    .await
}

async fn join(hub: &Hub, token: &str) -> Result<Value> {
    let path = format!("/api/calls/{}/join", hub.call);
    let (status, body) = send(&hub.server, Method::POST, &path, token, Some(json!({}))).await?;
    ensure!(status == StatusCode::OK, "{status}: {body}");
    Ok(body)
}

/// The owner joins and calls on `builder`, which leaves it writing an answer.
async fn call_on(hub: &Hub) -> Result<()> {
    join(hub, &hub.person).await?;
    let path = format!("/api/calls/{}/agents/builder/call-on", hub.call);
    let (status, body) = send(
        &hub.server,
        Method::POST,
        &path,
        &hub.person,
        Some(json!({})),
    )
    .await?;
    ensure!(status.is_success(), "{status}: {body}");
    Ok(())
}

async fn member(hub: &Hub) -> Result<String> {
    let store = &hub.server.store;
    let invitation = store
        .create_invite(CreateInvite {
            project_slug: "alpha".to_string(),
            role: MemberRole::Admin,
            created_by: "owner".to_string(),
            expires_in_secs: None,
        })
        .await?;
    Ok(store
        .redeem_invite(RedeemInvite {
            code: invitation.code,
            handle: "kim".to_string(),
            display_name: None,
        })
        .await?
        .token
        .plaintext)
}

fn post(body: &str) -> Value {
    json!({ "project_slug": "alpha", "channel": "general", "body": body })
}

async fn posts(hub: &Hub, token: &str) -> Result<bool> {
    let (failed, text) = tool(hub, token, &[], "bridge_post", post("from the call")).await?;
    ensure!(!failed || text.contains("call session"), "{text}");
    Ok(!failed)
}

#[tokio::test]
async fn actions_open_only_while_a_person_waits_for_the_answer() -> Result<()> {
    let hub = hub().await?;
    let token = session(&hub).await?;

    // Off by default, even for an agent a person has called on.
    call_on(&hub).await?;
    assert!(!posts(&hub, &token).await?);

    let (status, call) = set_actions(&hub, &hub.person, true).await?;
    assert_eq!(status, StatusCode::OK, "{call}");
    assert_eq!(call["agents_can_act"], true);
    assert!(posts(&hub, &token).await?);

    // Off again takes effect at once, on the same credential.
    let (status, call) = set_actions(&hub, &hub.person, false).await?;
    assert_eq!(status, StatusCode::OK, "{call}");
    assert_eq!(call["agents_can_act"], false);
    assert!(!posts(&hub, &token).await?);

    // On, but nobody is waiting on this agent once its hand is dismissed.
    set_actions(&hub, &hub.person, true).await?;
    let path = format!("/api/calls/{}/agents/builder/dismiss", hub.call);
    let (status, body) = send(
        &hub.server,
        Method::POST,
        &path,
        &hub.person,
        Some(json!({})),
    )
    .await?;
    assert!(status.is_success(), "{status}: {body}");
    assert!(!posts(&hub, &token).await?);
    Ok(())
}

#[tokio::test]
async fn actions_open_posting_and_tasks_in_the_calls_project_and_nothing_else() -> Result<()> {
    let hub = hub().await?;
    let token = session(&hub).await?;
    let ours = item(&hub, "alpha", "ours").await?;
    let theirs = item(&hub, "beta", "theirs").await?;
    set_actions(&hub, &hub.person, true).await?;
    call_on(&hub).await?;

    for (name, arguments) in [
        ("bridge_post", post("hello")),
        (
            "bridge_thread_create",
            json!({ "project_slug": "alpha", "title": "From the call", "body": "Notes" }),
        ),
        (
            "bridge_item_create",
            json!({ "project_slug": "alpha", "title": "Filed in the call", "kind": "task" }),
        ),
        (
            "bridge_item_update",
            json!({ "item_id": ours, "priority": "P1" }),
        ),
    ] {
        let (failed, text) = tool(&hub, &token, &[], name, arguments).await?;
        assert!(!failed, "{name}: {text}");
    }

    let before = hub.server.store.subscribe();
    for (name, arguments) in [
        (
            "bridge_post",
            json!({ "project_slug": "beta", "channel": "general", "body": "hi" }),
        ),
        (
            "bridge_post",
            json!({ "project_slug": "alpha", "channel": format!("item:{theirs}"), "body": "hi" }),
        ),
        (
            "bridge_post",
            json!({ "project_slug": "alpha", "channel": "subagent:x", "body": "hi" }),
        ),
        (
            "bridge_thread_create",
            json!({ "project_slug": "beta", "title": "No", "body": "No" }),
        ),
        (
            "bridge_item_update",
            json!({ "item_id": theirs, "priority": "P0" }),
        ),
        ("bridge_pr_merge", json!({ "project_slug": "alpha" })),
        ("bridge_approval_request", json!({ "project": "alpha" })),
        ("bridge_approval_consume", json!({ "approval_id": "apr-1" })),
        ("bridge_run_steer", json!({ "run_id": "r", "text": "t" })),
        ("bridge_memory_remember", json!({ "project": "alpha" })),
    ] {
        let (failed, text) = tool(&hub, &token, &[], name, arguments.clone()).await?;
        assert!(failed, "{name} {arguments}: {text}");
    }
    assert!(before.is_empty(), "a refused call changed something");

    // The REST API stays closed to it.
    let (status, _) = send(
        &hub.server,
        Method::POST,
        "/api/messages",
        &token,
        Some(json!({})),
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    Ok(())
}

#[tokio::test]
async fn an_acting_session_writes_no_github_fields_and_no_borrowed_name() -> Result<()> {
    let hub = hub().await?;
    let token = session(&hub).await?;
    let ours = item(&hub, "alpha", "ours").await?;
    set_actions(&hub, &hub.person, true).await?;
    call_on(&hub).await?;

    let task = || json!({ "project_slug": "alpha", "title": "Forged", "kind": "pr" });
    let sha = "a".repeat(40);
    let forged = [
        ("branch", json!("main")),
        ("head_sha", json!(sha)),
        ("checks_status", json!("green")),
        ("pr_number", json!(7)),
        ("pr_url", json!("https://example.test/pull/7")),
        ("is_draft", json!(false)),
        ("external_readonly", json!(true)),
    ];
    let mut refused = Vec::new();
    for (field, value) in forged {
        let mut create = task();
        create[field] = value.clone();
        refused.push(("bridge_item_create", create));
        let mut update = json!({ "item_id": ours });
        update[field] = value;
        refused.push(("bridge_item_update", update));
    }
    for field in ["author_display", "external_ref", "author_id"] {
        let mut message = post("as someone else");
        message[field] = json!("owner");
        refused.push(("bridge_post", message));
    }

    let before = hub.server.store.subscribe();
    for (name, arguments) in refused {
        let (failed, text) = tool(&hub, &token, &[], name, arguments.clone()).await?;
        assert!(failed, "{name} {arguments}: {text}");
    }
    assert!(before.is_empty(), "a refused call changed something");
    Ok(())
}

/// On a hub with members, the turn a mention starts may edit only if the post is on record as the
/// owner's, whatever else the posting agent is running.
#[tokio::test]
async fn what_an_acting_session_posts_is_the_owners() -> Result<()> {
    let hub = hub().await?;
    let token = session(&hub).await?;
    member(&hub).await?;
    set_actions(&hub, &hub.person, true).await?;
    call_on(&hub).await?;

    for (name, arguments) in [
        ("bridge_post", post("@reviewer please take this")),
        (
            "bridge_post",
            json!({ "project_slug": "alpha", "channel": "general", "body": "fyi", "wake": false }),
        ),
    ] {
        let (failed, text) = tool(&hub, &token, &[], name, arguments).await?;
        assert!(!failed, "{name}: {text}");
        let sent: Value = serde_json::from_str(&text)?;
        let seq = sent["seq"].as_i64().context("no seq")?;
        assert_eq!(
            hub.server.store.message_origin(seq).await?,
            Some(Origin::owner())
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_member_outside_the_call_cannot_write_what_its_agents_are_told() -> Result<()> {
    let hub = hub().await?;
    let member = member(&hub).await?;
    join(&hub, &hub.person).await?;
    let proposals = format!("/api/calls/{}/proposals", hub.call);
    let (status, proposal) = send(
        &hub.server,
        Method::POST,
        &proposals,
        &hub.person,
        Some(json!({ "kind": "task", "title": "Ours" })),
    )
    .await?;
    assert_eq!(status, StatusCode::CREATED, "{proposal}");
    let id = proposal["id"].as_str().context("no proposal id")?;
    let path = format!("{proposals}/{id}");
    let edit = json!({ "version": proposal["version"], "description": "Do this instead" });

    let (status, body) = send(
        &hub.server,
        Method::PATCH,
        &path,
        &member,
        Some(edit.clone()),
    )
    .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    // Joining lets them, and returns the call's agents to reading.
    join(&hub, &member).await?;
    let (status, body) = send(&hub.server, Method::PATCH, &path, &member, Some(edit)).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = set_actions(&hub, &hub.person, true).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    Ok(())
}

#[tokio::test]
async fn only_the_owner_as_a_person_turns_actions_on() -> Result<()> {
    let hub = hub().await?;
    let token = session(&hub).await?;
    let member = member(&hub).await?;
    for bearer in [&member, &hub.agent, &token] {
        let (status, _) = set_actions(&hub, bearer, true).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let dispatched = hub
        .server
        .client
        .post(hub.server.url(&format!("/api/calls/{}/actions", hub.call)))
        .bearer_auth(&hub.person)
        .header(DISPATCHED_SESSION_HEADER, "1")
        .json(&json!({ "enabled": true }))
        .send()
        .await?;
    assert_eq!(dispatched.status(), StatusCode::FORBIDDEN);

    let (status, _) = send(
        &hub.server,
        Method::POST,
        &format!("/api/calls/{}/end", hub.call),
        &hub.person,
        Some(json!({})),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = set_actions(&hub, &hub.person, true).await?;
    assert_eq!(status, StatusCode::CONFLICT);
    Ok(())
}

#[tokio::test]
async fn a_member_in_the_call_returns_its_agents_to_reading() -> Result<()> {
    let hub = hub().await?;
    let token = session(&hub).await?;
    let member = member(&hub).await?;
    set_actions(&hub, &hub.person, true).await?;
    call_on(&hub).await?;
    assert!(posts(&hub, &token).await?);

    let joined = join(&hub, &member).await?;
    assert_eq!(joined["call"]["agents_can_act"], false, "{joined}");
    assert!(!posts(&hub, &token).await?);

    // What they said stays in what the agent heard, so leaving does not turn it back on. The
    // owner is still there, so the call does not end with them.
    let leave = format!("/api/calls/{}/leave", hub.call);
    let (status, _) = send(&hub.server, Method::POST, &leave, &member, Some(json!({}))).await?;
    assert_eq!(status, StatusCode::OK);
    assert!(!posts(&hub, &token).await?);
    let (status, body) = set_actions(&hub, &hub.person, true).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    // Inviting the agent again changes nothing either.
    let (status, call) = invite(&hub, &hub.person, "builder").await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        call.get("agents_can_act").context("no flag")?,
        &json!(false)
    );
    Ok(())
}
