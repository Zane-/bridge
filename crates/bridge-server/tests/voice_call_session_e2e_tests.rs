//! Agents in calls: who may invite one, and what its call credential can and cannot do.

mod call_hub;
mod common;

use anyhow::{Result, ensure};
use bridge_core::{
    CreateInvite, DISPATCHED_PROFILE_HEADER, DISPATCHED_SESSION_HEADER, MemberRole, RedeemInvite,
};
use bridge_mcp::tools::{CALL_ACTION_TOOLS, CALL_SESSION_TOOLS, TOOL_NAMES};
use bridge_server::AuthConfig;
use call_hub::{hub, hub_with, invite, item, mint, send, session, tool};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

#[tokio::test]
async fn only_the_owner_brings_agents_into_a_call() -> Result<()> {
    let hub = hub().await?;
    let store = &hub.server.store;
    let invitation = store
        .create_invite(CreateInvite {
            project_slug: "alpha".to_string(),
            role: MemberRole::Admin,
            created_by: "owner".to_string(),
            expires_in_secs: None,
        })
        .await?;
    let member = store
        .redeem_invite(RedeemInvite {
            code: invitation.code,
            handle: "kim".to_string(),
            display_name: None,
        })
        .await?
        .token
        .plaintext;

    // Neither a teammate, however senior, nor an agent may direct an agent through a call.
    for token in [&member, &hub.agent] {
        let (status, _) = invite(&hub, token, "builder").await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let (status, _) = mint(&hub, &member).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = invite(&hub, &hub.person, "nobody").await?;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A runner gets a credential only for its own agent, once it is invited.
    let (status, _) = mint(&hub, &hub.agent).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, call) = invite(&hub, &hub.person, "Builder").await?;
    assert_eq!(status, StatusCode::OK, "{call}");
    assert_eq!(call["participants"][0]["handle"], "builder");
    assert_eq!(call["participants"][0]["kind"], "agent");
    let (status, _) = mint(&hub, &hub.other_agent).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // A dispatched session may be held to another project, so it mints nothing.
    let held = hub
        .server
        .client
        .post(hub.server.url(&format!("/api/calls/{}/session", hub.call)))
        .bearer_auth(&hub.agent)
        .header(DISPATCHED_SESSION_HEADER, "1")
        .json(&json!({}))
        .send()
        .await?;
    assert_eq!(held.status(), StatusCode::FORBIDDEN);
    Ok(())
}

#[tokio::test]
async fn a_call_credential_changes_nothing() -> Result<()> {
    let hub = hub().await?;
    let token = session(&hub).await?;
    let id = item(&hub, "alpha", "one").await?;
    let before = hub.server.store.subscribe();

    // Headers that would widen an ordinary dispatched session widen nothing here.
    let claimed: [&[(&str, &str)]; 2] = [
        &[],
        &[
            (DISPATCHED_SESSION_HEADER, "1"),
            (DISPATCHED_PROFILE_HEADER, "worktree_edit"),
        ],
    ];
    for headers in claimed {
        for name in TOOL_NAMES {
            if CALL_SESSION_TOOLS.contains(&name) {
                continue;
            }
            let (failed, text) = tool(
                &hub,
                &token,
                headers,
                name,
                json!({ "project_slug": "alpha", "channel": "general", "body": "hi", "item_id": id }),
            )
            .await?;
            assert!(failed && text.contains("call session"), "{name}: {text}");
        }
    }
    assert!(before.is_empty(), "a refused call changed something");

    // The REST API is closed to it altogether.
    for (method, path) in [
        (Method::GET, "/api/projects".to_string()),
        (Method::GET, format!("/api/items/{id}")),
        (Method::GET, "/api/events".to_string()),
        (Method::POST, "/api/messages".to_string()),
        (Method::POST, format!("/api/calls/{}/session", hub.call)),
    ] {
        let (status, _) = send(&hub.server, method.clone(), &path, &token, Some(json!({}))).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
    }

    let response = hub
        .server
        .client
        .post(hub.server.url("/mcp"))
        .bearer_auth(&token)
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))
        .send()
        .await?;
    let listed: Value = response.json().await?;
    let mut names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("no tools"))?
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    // The action tools are listed, and were refused above with actions off.
    let mut expected = [CALL_SESSION_TOOLS, CALL_ACTION_TOOLS].concat();
    names.sort_unstable();
    expected.sort_unstable();
    assert_eq!(names, expected);
    Ok(())
}

#[tokio::test]
async fn a_call_credential_reads_only_the_calls_project() -> Result<()> {
    let hub = hub().await?;
    let token = session(&hub).await?;
    let ours = item(&hub, "alpha", "alpha-only-title").await?;
    let theirs = item(&hub, "beta", "beta-only-title").await?;

    let (failed, text) = tool(
        &hub,
        &token,
        &[],
        "bridge_item_get",
        json!({ "item_id": ours }),
    )
    .await?;
    assert!(!failed && text.contains("alpha-only-title"), "{text}");

    for (name, arguments) in [
        ("bridge_item_get", json!({ "item_id": theirs })),
        ("bridge_project_get", json!({ "slug": "beta" })),
        ("bridge_item_list", json!({ "project_slug": "beta" })),
        ("bridge_read", json!({ "project_slug": "beta" })),
        (
            "bridge_read",
            json!({ "channel": format!("item:{theirs}") }),
        ),
        ("bridge_file_list", json!({ "project_slug": "beta" })),
    ] {
        let (failed, text) = tool(&hub, &token, &[], name, arguments.clone()).await?;
        assert!(
            failed && !text.contains("beta-only-title"),
            "{name} {arguments}: {text}"
        );
    }
    // The refusal gives the call session's own reason, not a held turn's.
    let (_, text) = tool(
        &hub,
        &token,
        &[],
        "bridge_item_list",
        json!({ "project_slug": "beta" }),
    )
    .await?;
    assert!(
        text.contains("a call session reaches only its call's project"),
        "{text}"
    );

    // A list that names no project is narrowed to the call's.
    let (failed, text) = tool(&hub, &token, &[], "bridge_item_list", json!({})).await?;
    assert!(
        !failed && text.contains("alpha-only-title") && !text.contains("beta-only-title"),
        "{text}"
    );
    Ok(())
}

#[tokio::test]
async fn a_call_credential_ends_with_its_agents_part_in_the_call() -> Result<()> {
    let hub = hub().await?;
    let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" });
    let status_of = async |token: &str| -> Result<StatusCode> {
        let (status, _) =
            send(&hub.server, Method::POST, "/mcp", token, Some(ping.clone())).await?;
        Ok(status)
    };

    let first = session(&hub).await?;
    assert_eq!(status_of(&first).await?, StatusCode::OK);
    // One session per agent per call: a second credential replaces the first.
    let second = session(&hub).await?;
    assert_eq!(status_of(&first).await?, StatusCode::UNAUTHORIZED);
    assert_eq!(status_of(&second).await?, StatusCode::OK);

    let remove = format!("/api/calls/{}/agents/builder", hub.call);
    let (status, _) = send(&hub.server, Method::DELETE, &remove, &hub.agent, None).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, call) = send(&hub.server, Method::DELETE, &remove, &hub.person, None).await?;
    assert_eq!(status, StatusCode::OK, "{call}");
    assert!(call["participants"][0]["left_at"].is_string(), "{call}");
    assert_eq!(status_of(&second).await?, StatusCode::UNAUTHORIZED);

    let third = session(&hub).await?;
    let end = format!("/api/calls/{}/end", hub.call);
    let (status, _) = send(
        &hub.server,
        Method::POST,
        &end,
        &hub.person,
        Some(json!({})),
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(status_of(&third).await?, StatusCode::UNAUTHORIZED);
    let (status, _) = mint(&hub, &hub.agent).await?;
    assert_eq!(status, StatusCode::CONFLICT);
    Ok(())
}

/// The credential is never presented again here, so only ending the call can have dropped it.
#[tokio::test]
async fn an_ended_call_forgets_its_credentials() -> Result<()> {
    // The owner ends it, the last person leaves, or the worker reports their connection dropped.
    for route in ["end", "leave", "dropped"] {
        let hub = hub().await?;
        let (status, body) = send(
            &hub.server,
            Method::POST,
            &format!("/api/calls/{}/join", hub.call),
            &hub.person,
            Some(json!({})),
        )
        .await?;
        ensure!(status == StatusCode::OK, "{status}: {body}");
        let token = session(&hub).await?;
        assert!(hub.voice.sessions.grant(&token).is_some(), "{route}");

        let (path, bearer) = if route == "dropped" {
            (
                format!(
                    "/api/voice/worker/calls/{}/participants/owner/left",
                    hub.call
                ),
                // What `hub_with` sets the worker's secret to.
                format!("BRIDGE_VOICE_WORKER_TOKEN-{}", "x".repeat(32)),
            )
        } else {
            (
                format!("/api/calls/{}/{route}", hub.call),
                hub.person.clone(),
            )
        };
        let (status, call) =
            send(&hub.server, Method::POST, &path, &bearer, Some(json!({}))).await?;
        ensure!(status == StatusCode::OK, "{route} {status}: {call}");
        assert!(call["ended_at"].is_string(), "{route}: {call}");
        assert_eq!(hub.voice.sessions.grant(&token), None, "{route}");
    }
    Ok(())
}

#[tokio::test]
async fn a_call_credential_is_no_admin_without_auth() -> Result<()> {
    let hub = hub_with(AuthConfig::dev_no_auth()).await?;
    let (status, _) = send(
        &hub.server,
        Method::GET,
        "/api/projects",
        "bcall_made-up",
        None,
    )
    .await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    Ok(())
}
