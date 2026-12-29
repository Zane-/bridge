//! The hub derives whom a dispatched turn started from over its real HTTP and MCP surfaces.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use anyhow::{Context, Result, ensure};
use bridge_connectors::CommandOutput;
use bridge_core::{
    AgentRole, CreateThread, CreateToken, DISPATCHED_PROFILE_HEADER, DISPATCHED_RUN_HEADER,
    DISPATCHED_SESSION_HEADER, MessageSource, Origin, PostMessage, ReadMessagesFilter,
    thread_channel,
};
use bridge_dispatch::{AgentDispatchConfig, SkipReason, TriggerDecision, evaluate_trigger};
use bridge_server::AuthConfig;
use common::TestServer;
use reqwest::StatusCode;
use serde_json::{Value, json};

const SHA: &str = "e413050aa1b2c3d4e5f60718293a4b5c6d7e8f90";

/// A hub where `opus-mac` is serving two turns at once: one the owner started and one a member did.
struct Hub {
    server: TestServer,
    admin: String,
    opus: String,
    neon: String,
    sam_id: String,
    owners_run: Value,
    members_run: Value,
}

impl Hub {
    async fn spawn(gh_responses: Vec<CommandOutput>) -> Result<Self> {
        let server = TestServer::spawn(AuthConfig::default(), gh_responses).await?;
        let (_, admin) = server.mint_token("zane", AgentRole::Admin).await?;
        let (_, opus) = server.mint_token("opus-mac", AgentRole::Agent).await?;
        let (_, neon) = server.mint_token("neon-mac", AgentRole::Agent).await?;
        server.seed_penny_project(&admin).await?;

        let ask = server
            .post_expect_json(
                "/api/messages",
                Some(&admin),
                json!({ "project_slug": "penny", "channel": "general", "body": "@opus-mac go" }),
                StatusCode::CREATED,
            )
            .await?;
        let owner_seq = ask["seq"].as_i64().context("seq")?;

        // Members can't reach the hub yet, so their message goes in through the store.
        let sam = server.store.create_member("Sam").await?;
        server
            .store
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
        let member_seq = server
            .store
            .post_message(PostMessage {
                project_slug: "penny".to_string(),
                channel: "general".to_string(),
                author_id: "sam".to_string(),
                author_display: None,
                author_role: Some(AgentRole::Agent),
                body: "@opus-mac please".to_string(),
                mentions: Vec::new(),
                source: MessageSource::Web,
                external_ref: None,
            })
            .await?
            .seq;

        let owners_run = claim(&server, &opus, "opus-mac", "a", owner_seq).await?;
        let members_run = claim(&server, &opus, "opus-mac", "b", member_seq).await?;
        Ok(Self {
            server,
            admin,
            opus,
            neon,
            sam_id: sam.id,
            owners_run,
            members_run,
        })
    }

    fn owners_run_id(&self) -> &str {
        self.owners_run["id"].as_str().unwrap()
    }

    fn members_run_id(&self) -> &str {
        self.members_run["id"].as_str().unwrap()
    }

    fn sams(&self) -> Origin {
        Origin::member(&self.sam_id)
    }

    /// What a session that can't name its run is recorded as: either of the two may be behind it.
    fn owner_and_sam(&self) -> Option<Origin> {
        Origin::least(Some(Origin::owner()), Some(self.sams()))
    }

    async fn origin(&self, seq: i64) -> Result<Option<Origin>> {
        Ok(self.server.store.message_origin(seq).await?)
    }

    /// Calls an MCP tool as a dispatched edit session, optionally naming its run. Returns the
    /// tool's payload and whether it failed.
    async fn try_call(
        &self,
        token: &str,
        run_id: Option<&str>,
        tool: &str,
        arguments: Value,
    ) -> Result<(bool, Value)> {
        let mut request = self
            .server
            .client
            .post(self.server.url("/mcp"))
            .bearer_auth(token)
            .header(DISPATCHED_SESSION_HEADER, "1")
            .header(DISPATCHED_PROFILE_HEADER, "worktree_edit")
            .json(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": tool, "arguments": arguments }
            }));
        if let Some(run_id) = run_id {
            request = request.header(DISPATCHED_RUN_HEADER, run_id);
        }
        let body: Value = request.send().await?.json().await?;
        let failed = body["result"]["isError"]
            .as_bool()
            .context("missing isError")?;
        let text = body["result"]["content"][0]["text"]
            .as_str()
            .context("missing MCP text content")?;
        Ok((failed, serde_json::from_str(text)?))
    }

    async fn call(
        &self,
        token: &str,
        run_id: Option<&str>,
        tool: &str,
        arguments: Value,
    ) -> Result<Value> {
        let (failed, payload) = self.try_call(token, run_id, tool, arguments).await?;
        ensure!(!failed, "tool error: {payload}");
        Ok(payload)
    }

    /// Calls `bridge_post`, trying to assert an owner origin of its own.
    async fn post(&self, token: &str, run_id: Option<&str>) -> Result<i64> {
        let arguments = json!({
            "project_slug": "penny", "channel": "general", "body": "reply",
            "origin": { "member_ids": [] }
        });
        let message = self.call(token, run_id, "bridge_post", arguments).await?;
        message["seq"].as_i64().context("missing seq")
    }

    /// Raises a card to merge PR #7 as `opus-mac`, trying to name the owner's run in the body.
    async fn merge_card(&self, run_id: Option<&str>) -> Result<Value> {
        let arguments = json!({
            "project": "penny", "action_kind": "merge_pr", "title": "Merge PR #7",
            "target": format!("acme/penny PR #7 @ {SHA}"),
            "session_run_id": self.owners_run_id()
        });
        self.call(&self.opus, run_id, "bridge_approval_request", arguments)
            .await
    }
}

/// Claims a run over REST, trying to assert an owner origin of its own.
async fn claim(
    server: &TestServer,
    token: &str,
    agent: &str,
    scope: &str,
    trigger_seq: i64,
) -> Result<Value> {
    let outcome = server
        .post_expect_json(
            "/api/dispatch/claim",
            Some(token),
            json!({
                "agent_id": agent, "project_slug": "penny", "scope_key": scope,
                "reply_channel": "general", "runtime": "mock", "trigger_seq": trigger_seq,
                "trigger_source": "web", "trigger_author_id": "zane", "worker_id": "w",
                "origin": { "member_ids": [] }
            }),
            StatusCode::OK,
        )
        .await?;
    Ok(outcome["run"].clone())
}

fn gh_ok(stdout: String) -> CommandOutput {
    CommandOutput {
        status_code: 0,
        stdout,
        stderr: String::new(),
    }
}

#[tokio::test]
async fn origin_follows_a_turn_over_http_and_cannot_be_supplied() -> Result<()> {
    let hub = Hub::spawn(vec![]).await?;
    assert_eq!(hub.owners_run["origin"], json!({ "member_ids": [] }));
    let sams_run = json!({ "member_ids": [hub.sam_id] });
    assert_eq!(hub.members_run["origin"], sams_run);

    let named = hub.post(&hub.opus, Some(hub.owners_run_id())).await?;
    assert_eq!(hub.origin(named).await?, Some(Origin::owner()));
    let relay = hub.post(&hub.opus, Some(hub.members_run_id())).await?;
    assert_eq!(hub.origin(relay).await?, Some(hub.sams()));
    for no_run in [None, Some(""), Some(" ")] {
        let unnamed = hub.post(&hub.opus, no_run).await?;
        assert_eq!(
            hub.origin(unnamed).await?,
            hub.owner_and_sam(),
            "run {no_run:?}"
        );
    }
    // Another agent's run leaves the hub no project to hold the session to, so nothing is posted.
    let arguments = json!({ "project_slug": "penny", "channel": "general", "body": "reply" });
    let (failed, error) = hub
        .try_call(
            &hub.neon,
            Some(hub.owners_run_id()),
            "bridge_post",
            arguments,
        )
        .await?;
    assert!(failed && error["code"] == "forbidden", "{error}");

    let relayed = claim(&hub.server, &hub.neon, "neon-mac", "b", relay).await?;
    assert_eq!(relayed["origin"], sams_run);
    Ok(())
}

/// A thread's opening post takes its origin from its author, so the author must be the caller.
#[tokio::test]
async fn an_agent_cannot_open_a_thread_as_someone_else() -> Result<()> {
    let hub = Hub::spawn(vec![]).await?;
    let thread = |author: &str| {
        json!({
            "project_slug": "penny", "title": "Plan", "body": "@neon-mac go", "author_id": author
        })
    };
    for (token, author, expected) in [
        (&hub.opus, "zane", StatusCode::FORBIDDEN),
        (&hub.opus, "sam", StatusCode::FORBIDDEN),
        (&hub.admin, "Bridge", StatusCode::BAD_REQUEST),
        (&hub.opus, "opus-mac", StatusCode::CREATED),
        (&hub.admin, "opus-mac", StatusCode::CREATED),
    ] {
        let status = hub
            .server
            .post_status("/api/threads", Some(token), thread(author))
            .await?;
        assert_eq!(status, expected, "author {author}");
    }

    let tool = "bridge_thread_create";
    let (failed, error) = hub.try_call(&hub.opus, None, tool, thread("zane")).await?;
    assert!(failed, "forged author accepted: {error}");
    assert_eq!(error["code"], "forbidden");
    hub.call(&hub.opus, None, tool, thread("OPUS-MAC")).await?;
    Ok(())
}

/// Calls `bridge_thread_update` as an interactive session and returns its error, if any.
async fn update_thread_over_mcp(
    server: &TestServer,
    token: &str,
    id: &str,
    patch: &Value,
) -> Result<Option<String>> {
    let session = server.mcp_initialize(token).await?;
    let mut arguments = patch.clone();
    arguments["thread_id"] = json!(id);
    let outcome = server
        .mcp_tool_call(token, &session, 2, "bridge_thread_update", arguments)
        .await;
    Ok(outcome.err().map(|err| err.to_string()))
}

/// The title and body are shown and quoted as the author's words, so only they or an admin edit them.
#[tokio::test]
async fn thread_text_is_edited_only_by_its_author_or_an_admin() -> Result<()> {
    let hub = Hub::spawn(vec![]).await?;
    let server = &hub.server;
    let new = json!({ "project_slug": "penny", "title": "Ideas", "body": "Some notes." });
    for author in [&hub.admin, &hub.opus] {
        let thread = server
            .post_expect_json(
                "/api/threads",
                Some(author),
                new.clone(),
                StatusCode::CREATED,
            )
            .await?;
        let id = thread["id"].as_str().context("thread id")?;
        let path = format!("/api/threads/{id}");

        for patch in [
            json!({ "title": "Other" }),
            json!({ "body": "Other" }),
            json!({ "body": "Other", "pinned": true }),
        ] {
            let error = update_thread_over_mcp(server, &hub.neon, id, &patch).await?;
            assert!(
                error.as_ref().is_some_and(|e| e.contains("forbidden")),
                "{patch}: {error:?}"
            );
            let status = server.patch_status(&path, Some(&hub.neon), patch).await?;
            assert_eq!(status, StatusCode::FORBIDDEN);
        }
        let kept = server.store.get_thread(id).await?;
        assert_eq!((&*kept.title, &*kept.body), ("Ideas", "Some notes."));
        assert!(!kept.pinned);

        // Anyone who can write may still organize the thread; its author and an admin may edit it.
        let organize = json!({ "pinned": true, "tags": ["plan"], "category": "rfcs" });
        let edit = json!({ "title": "Edited", "body": "Edited" });
        for (token, patch) in [
            (&hub.neon, organize),
            (author, edit.clone()),
            (&hub.admin, edit),
        ] {
            let error = update_thread_over_mcp(server, token, id, &patch).await?;
            assert_eq!(error, None, "{patch}");
            let status = server.patch_status(&path, Some(token), patch).await?;
            assert_eq!(status, StatusCode::OK);
        }
    }
    Ok(())
}

/// Sending an old thread to an agent wakes it once, for the sender, not for the thread's author.
#[tokio::test]
async fn sending_a_thread_asks_as_the_sender_only() -> Result<()> {
    let hub = Hub::spawn(vec![]).await?;
    let thread = hub
        .server
        .store
        .create_thread(CreateThread {
            project_slug: "penny".to_string(),
            title: "Ideas".to_string(),
            body: "@opus-mac take a look".to_string(),
            category: None,
            author_id: "zane".to_string(),
            author_model: None,
            tags: Vec::new(),
            pinned: false,
        })
        .await?;
    hub.server
        .post_expect_json(
            &format!("/api/threads/{}/send-to", thread.id),
            Some(&hub.neon),
            json!({ "targets": ["opus-mac"] }),
            StatusCode::OK,
        )
        .await?;

    let messages = hub
        .server
        .store
        .read_messages(ReadMessagesFilter {
            project_slug: Some("penny".to_string()),
            channel: Some(thread_channel(&thread.id)),
            ..Default::default()
        })
        .await?;
    let config: AgentDispatchConfig = serde_json::from_value(json!({
        "agent_id": "opus-mac", "runtime": "claude", "enabled": true,
        "allowed_projects": ["penny"]
    }))?;
    let [opening, request] = messages.as_slice() else {
        anyhow::bail!("expected two messages: {messages:?}");
    };
    assert_eq!(opening.author_id, "zane");
    assert_eq!(opening.author_role, Some(AgentRole::ReadOnly));
    assert_eq!(
        evaluate_trigger(opening, &config),
        TriggerDecision::Skip(SkipReason::UntrustedAuthorRole)
    );
    assert_eq!(request.author_id, "neon-mac");
    assert_eq!(request.author_role, Some(AgentRole::Agent));
    assert!(matches!(
        evaluate_trigger(request, &config),
        TriggerDecision::Dispatch {
            human_triggered: false,
            ..
        }
    ));
    Ok(())
}

#[tokio::test]
async fn only_the_hub_names_a_message_as_a_threads_opening_post() -> Result<()> {
    let hub = Hub::spawn(vec![]).await?;
    let server = &hub.server;
    let session = server.mcp_initialize(&hub.neon).await?;
    for reference in ["thread_op:t1", " thread_op:t1", "sendto:1:x", " sendto:1:x"] {
        let message = json!({
            "project_slug": "penny", "channel": "general", "body": "hi", "external_ref": reference
        });
        let status = server
            .post_status("/api/messages", Some(&hub.neon), message.clone())
            .await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{reference}");
        let error = server
            .mcp_tool_call(&hub.neon, &session, 2, "bridge_post", message)
            .await
            .expect_err(reference)
            .to_string();
        assert!(error.contains("reserved"), "{error}");
    }
    // Agents can't pass a post off as the dispatcher's note either, which it posts over REST.
    let note = json!({
        "project_slug": "penny", "channel": "general", "body": "hi", "external_ref": "bounce-cap:r"
    });
    let error = server
        .mcp_tool_call(&hub.neon, &session, 2, "bridge_post", note)
        .await
        .expect_err("the prefix is reserved")
        .to_string();
    assert!(error.contains("reserved"), "{error}");

    // A message stored before that rule is not taken for the thread's opening post.
    for elsewhere in [true, false] {
        let new = json!({ "project_slug": "penny", "title": "Ideas", "body": "Some notes." });
        let thread = server
            .post_expect_json("/api/threads", Some(&hub.admin), new, StatusCode::CREATED)
            .await?;
        let id = thread["id"].as_str().context("thread id")?;
        let channel = if elsewhere {
            "general".to_string()
        } else {
            thread_channel(id)
        };
        server
            .store
            .post_message(PostMessage {
                project_slug: "penny".to_string(),
                channel,
                author_id: "neon-mac".to_string(),
                author_display: None,
                author_role: Some(AgentRole::Agent),
                body: "Something else".to_string(),
                mentions: Vec::new(),
                source: MessageSource::Web,
                external_ref: Some(format!("thread_op:{id}")),
            })
            .await?;
        let before = server.store.latest_seq().await?;
        let status = server
            .post_status(
                &format!("/api/threads/{id}/send-to"),
                Some(&hub.admin),
                json!({ "targets": ["opus-mac"] }),
            )
            .await?;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(server.store.latest_seq().await?, before);
    }
    Ok(())
}

/// A thread opened over MCP keeps its opening post however many replies follow it.
#[tokio::test]
async fn a_long_thread_opened_over_mcp_can_still_be_sent() -> Result<()> {
    let hub = Hub::spawn(vec![]).await?;
    let server = &hub.server;
    let session = server.mcp_initialize(&hub.opus).await?;
    let new = json!({ "project_slug": "penny", "title": "Plan", "body": "@neon-mac look" });
    let thread = server
        .mcp_tool_call(&hub.opus, &session, 2, "bridge_thread_create", new)
        .await?;
    let id = thread["id"].as_str().context("thread id")?;
    let opening = server
        .store
        .message_by_external_ref(&format!("thread_op:{id}"))
        .await?
        .context("opening post")?;
    assert_eq!(opening.source, MessageSource::Mcp);
    // One more than the replies a thread view loads.
    for n in 0..201 {
        server
            .store
            .post_message(PostMessage {
                project_slug: "penny".to_string(),
                channel: thread_channel(id),
                author_id: "opus-mac".to_string(),
                author_display: None,
                author_role: Some(AgentRole::Agent),
                body: format!("reply {n}"),
                mentions: Vec::new(),
                source: MessageSource::Mcp,
                external_ref: None,
            })
            .await?;
    }
    let sent = server
        .post_expect_json(
            &format!("/api/threads/{id}/send-to"),
            Some(&hub.admin),
            json!({ "targets": ["neon-mac"] }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(sent["message"]["seq"], opening.seq);
    Ok(())
}

#[tokio::test]
async fn approval_cards_and_merge_audits_keep_the_sessions_run() -> Result<()> {
    let live = json!({
        "number": 7, "state": "OPEN", "mergedAt": null, "headRefOid": SHA, "isDraft": false
    })
    .to_string();
    let hub = Hub::spawn(vec![gh_ok(live.clone()), gh_ok(live), gh_ok(String::new())]).await?;

    let unnamed = hub.merge_card(None).await?;
    let seq = unnamed["message_seq"].as_i64().context("message_seq")?;
    assert_eq!(hub.origin(seq).await?, hub.owner_and_sam());
    let run_id = Some(hub.owners_run_id());
    let card = hub.merge_card(run_id).await?;
    let seq = card["message_seq"].as_i64().context("message_seq")?;
    assert_eq!(hub.origin(seq).await?, Some(Origin::owner()));

    let card_id = card["approval"]["id"].as_str().context("approval id")?;
    hub.server
        .post_expect_json(
            &format!("/api/approvals/{card_id}/decide"),
            Some(&hub.admin),
            json!({ "decision": "approve" }),
            StatusCode::OK,
        )
        .await?;
    let merge = json!({ "approval_id": card_id, "pr_number": 7, "head_sha": SHA });
    hub.call(&hub.opus, run_id, "bridge_pr_merge", merge)
        .await?;

    let read = json!({ "project_slug": "penny", "channel": "general" });
    let read = hub.call(&hub.opus, run_id, "bridge_read", read).await?;
    let audit = read["messages"]
        .as_array()
        .context("messages")?
        .iter()
        .find(|m| {
            m["body"]
                .as_str()
                .is_some_and(|b| b.starts_with("[PR Merged]"))
        })
        .context("missing merge audit")?;
    let seq = audit["seq"].as_i64().context("audit seq")?;
    assert_eq!(hub.origin(seq).await?, Some(Origin::owner()));
    Ok(())
}
