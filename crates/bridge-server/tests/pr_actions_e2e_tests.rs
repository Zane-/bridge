//! End-to-end tests for PR actions: the PR page's `POST /api/items/{id}/pr-actions` and the
//! agents' `bridge_pr_update`, against a fake `gh`.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use anyhow::{Context, Result};
use bridge_connectors::CommandOutput;
use bridge_core::{
    AgentRole, CreateInvite, CreateToken, DISPATCHED_SESSION_HEADER, MemberRole, RedeemInvite,
};
use bridge_server::AuthConfig;
use reqwest::StatusCode;
use serde_json::{Value, json};

use crate::common::TestServer;

const SHA: &str = "e413050aa1b2c3d4e5f60718293a4b5c6d7e8f90";
const BRANCH: &str = "bridge/opus-mac/feature";

fn gh_ok(stdout: String) -> CommandOutput {
    CommandOutput {
        status_code: 0,
        stdout,
        stderr: String::new(),
    }
}

/// The live read before an action.
fn live(state: &str, head: &str, draft: bool) -> CommandOutput {
    live_from(state, head, draft, false)
}

fn live_from(state: &str, head: &str, draft: bool, fork: bool) -> CommandOutput {
    gh_ok(
        json!({
            "number": 7, "state": state, "mergedAt": null, "headRefOid": head, "isDraft": draft,
            "headRefName": BRANCH, "isCrossRepository": fork
        })
        .to_string(),
    )
}

/// The sync after an action.
fn synced(state: &str, head: &str, draft: bool) -> CommandOutput {
    gh_ok(
        json!({
            "number": 7, "title": "PR 7", "url": "https://github.com/acme/penny/pull/7",
            "headRefName": BRANCH, "headRefOid": head, "isDraft": draft, "body": "",
            "statusCheckRollup": [], "comments": [], "reviews": [], "mergeable": "MERGEABLE",
            "isCrossRepository": false, "state": state,
            "mergedAt": (state == "MERGED").then_some("2026-12-30T00:00:00Z")
        })
        .to_string(),
    )
}

struct Hub {
    srv: TestServer,
    zane: String,
    opus: String,
    neon: String,
    item: String,
}

async fn hub() -> Result<Hub> {
    let srv = TestServer::spawn(AuthConfig::default(), Vec::new()).await?;
    let (_, zane) = srv.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus) = srv.mint_token("opus-mac", AgentRole::Agent).await?;
    let (_, neon) = srv.mint_token("neon-mac", AgentRole::Agent).await?;
    srv.seed_penny_project(&zane).await?;
    let created = srv
        .post_expect_json(
            "/api/items",
            Some(&zane),
            json!({
                "project_slug": "penny", "title": "PR 7", "kind": "pr", "status": "in_review",
                "priority": "P2", "author_id": "opus-mac", "pr_number": 7, "head_sha": SHA
            }),
            StatusCode::CREATED,
        )
        .await?;
    let item = created["id"].as_str().context("item id")?.to_string();
    Ok(Hub {
        srv,
        zane,
        opus,
        neon,
        item,
    })
}

impl Hub {
    fn queue(&self, responses: impl IntoIterator<Item = CommandOutput>) {
        for response in responses {
            self.srv.gh_runner.push(response);
        }
    }

    fn path(&self) -> String {
        format!("/api/items/{}/pr-actions", self.item)
    }

    async fn click(&self, body: Value) -> Result<(StatusCode, Value)> {
        let resp = self
            .srv
            .post_json(&self.path(), Some(&self.zane), body)
            .await?;
        Ok((resp.status(), resp.json().await?))
    }

    /// The `gh pr <verb>` calls that change something.
    fn changes(&self) -> Vec<Vec<String>> {
        self.srv
            .gh_runner
            .calls()
            .into_iter()
            .map(|call| call.args)
            .filter(|args| {
                matches!(
                    args.get(1).map(String::as_str),
                    Some("close" | "ready" | "merge")
                )
            })
            .collect()
    }

    async fn item_status(&self) -> Result<Value> {
        let item = self
            .srv
            .get_json(&format!("/api/items/{}", self.item), Some(&self.zane))
            .await?;
        Ok(item["status"].clone())
    }

    async fn bodies(&self, channel: &str) -> Result<Vec<String>> {
        let msgs = self
            .srv
            .get_json(
                &format!("/api/messages?project=penny&channel={channel}&limit=100"),
                Some(&self.zane),
            )
            .await?;
        Ok(msgs
            .as_array()
            .or_else(|| msgs["messages"].as_array())
            .context("messages array")?
            .iter()
            .filter_map(|m| m["body"].as_str().map(str::to_string))
            .collect())
    }
}

#[tokio::test]
async fn only_a_person_can_use_the_pr_page_actions() -> Result<()> {
    let hub = hub().await?;
    let body = json!({ "action": "close" });
    for token in [&hub.opus, &hub.neon] {
        let status = hub
            .srv
            .post_status(&hub.path(), Some(token), body.clone())
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "an agent token");
    }
    let dispatched = hub
        .srv
        .client
        .post(hub.srv.url(&hub.path()))
        .bearer_auth(&hub.zane)
        .header(DISPATCHED_SESSION_HEADER, "true")
        .json(&body)
        .send()
        .await?;
    assert_eq!(
        dispatched.status(),
        StatusCode::FORBIDDEN,
        "a dispatched session"
    );
    let status = hub.srv.post_status(&hub.path(), None, body).await?;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(
        hub.srv.gh_runner.calls().is_empty(),
        "nothing reached GitHub"
    );
    Ok(())
}

#[tokio::test]
async fn a_member_needs_admin_on_every_project_sharing_the_repository() -> Result<()> {
    let hub = hub().await?;
    let store = &hub.srv.store;
    let invite = store
        .create_invite(CreateInvite {
            project_slug: "penny".to_string(),
            role: MemberRole::Contributor,
            created_by: "zane".to_string(),
            expires_in_secs: None,
        })
        .await?;
    let kim = store
        .redeem_invite(RedeemInvite {
            code: invite.code,
            handle: "kim".to_string(),
            display_name: None,
        })
        .await?;
    let signed_in = kim.token.plaintext.as_str();
    let close = json!({ "action": "close" });
    let status = hub
        .srv
        .post_status(&hub.path(), Some(signed_in), close.clone())
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "a contributor");

    store
        .set_project_membership(&kim.member.id, "penny", MemberRole::Admin)
        .await?;
    let agent = store
        .create_member_token(
            &kim.member.id,
            CreateToken {
                name: "kim's agent".to_string(),
                agent_id: "kim-bot".to_string(),
                role: AgentRole::Agent,
                model: None,
            },
        )
        .await?;
    let status = hub
        .srv
        .post_status(&hub.path(), Some(&agent.plaintext), close.clone())
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "a member's agent");

    // A second project on the same repository: Admin of one is not enough for its code.
    hub.srv
        .post_expect_json(
            "/api/projects",
            Some(&hub.zane),
            json!({ "slug": "penny-twin", "name": "penny-twin", "repo": "ACME/Penny" }),
            StatusCode::OK,
        )
        .await?;
    let status = hub
        .srv
        .post_status(&hub.path(), Some(signed_in), close.clone())
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "admin of one of the two");
    assert!(
        hub.srv.gh_runner.calls().is_empty(),
        "nothing reached GitHub"
    );

    store
        .set_project_membership(&kim.member.id, "penny-twin", MemberRole::Admin)
        .await?;
    hub.queue([
        live("OPEN", SHA, false),
        gh_ok(String::new()),
        synced("CLOSED", SHA, false),
    ]);
    let status = hub
        .srv
        .post_status(&hub.path(), Some(signed_in), close)
        .await?;
    assert_eq!(status, StatusCode::OK, "admin of both");
    assert_eq!(hub.changes().len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_person_drafts_readies_and_closes_a_pr() -> Result<()> {
    let hub = hub().await?;

    hub.queue([
        live("OPEN", SHA, false),
        gh_ok(String::new()),
        synced("OPEN", SHA, true),
    ]);
    let (status, body) = hub.click(json!({ "action": "draft" })).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changed"], true);

    hub.queue([
        live("OPEN", SHA, true),
        gh_ok(String::new()),
        synced("OPEN", SHA, false),
    ]);
    let (status, body) = hub.click(json!({ "action": "ready" })).await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Already ready: nothing to change on GitHub.
    hub.queue([live("OPEN", SHA, false), synced("OPEN", SHA, false)]);
    let (status, body) = hub.click(json!({ "action": "ready" })).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changed"], false);

    hub.queue([
        live("OPEN", SHA, false),
        gh_ok(String::new()),
        synced("CLOSED", SHA, false),
    ]);
    let (status, body) = hub.click(json!({ "action": "close" })).await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(hub.item_status().await?, "closed");

    let changes = hub.changes();
    let verbs: Vec<(&str, bool)> = changes
        .iter()
        .map(|args| (args[1].as_str(), args.iter().any(|a| a == "--undo")))
        .collect();
    assert_eq!(verbs, [("ready", true), ("ready", false), ("close", false)]);
    let audits = hub.bodies(&format!("item:{}", hub.item)).await?;
    for expected in [
        "[PR Back to Draft] acme/penny#7 by zane.",
        "[PR Ready for Review] acme/penny#7 by zane.",
        "[PR Closed] acme/penny#7 by zane.",
    ] {
        assert!(
            audits.iter().any(|b| b == expected),
            "{expected}: {audits:?}"
        );
    }

    // A second close says so instead of running again.
    hub.queue([live("CLOSED", SHA, false), synced("CLOSED", SHA, false)]);
    let (status, body) = hub.click(json!({ "action": "close" })).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(hub.changes().len(), 3);
    Ok(())
}

#[tokio::test]
async fn a_person_merges_only_the_head_they_were_shown() -> Result<()> {
    let hub = hub().await?;
    let moved = "0".repeat(40);

    let (status, _) = hub.click(json!({ "action": "merge" })).await?;
    assert_eq!(status, StatusCode::BAD_REQUEST, "head_sha is required");

    hub.queue([live("OPEN", &moved, false), synced("OPEN", &moved, false)]);
    let (status, body) = hub
        .click(json!({ "action": "merge", "head_sha": SHA }))
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.to_string().contains("has new commits"), "{body}");
    assert_eq!(hub.changes().len(), 0);

    hub.queue([live("OPEN", &moved, true), synced("OPEN", &moved, true)]);
    let (status, body) = hub
        .click(json!({ "action": "merge", "head_sha": moved }))
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "a draft: {body}");

    hub.queue([
        live("OPEN", &moved, false),
        live("OPEN", &moved, false),
        gh_ok(String::new()),
        synced("MERGED", &moved, false),
    ]);
    let (status, body) = hub
        .click(json!({ "action": "merge", "head_sha": moved, "merge_method": "squash" }))
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(hub.item_status().await?, "merged");

    let changes = hub.changes();
    assert_eq!(changes.len(), 1);
    assert!(changes[0].iter().any(|a| a == "--squash"));
    assert!(
        changes[0]
            .windows(2)
            .any(|w| w[0] == "--match-head-commit" && w[1] == moved)
    );
    assert!(!changes[0].iter().any(|a| a == "--admin"));
    let audits = hub.bodies("merges").await?;
    assert!(
        audits
            .iter()
            .any(|b| b.starts_with("[PR Merged] acme/penny#7") && b.contains("by zane")),
        "{audits:?}"
    );
    Ok(())
}

#[tokio::test]
async fn agents_close_only_prs_from_their_own_branches() -> Result<()> {
    let hub = hub().await?;
    let args = json!({ "project_slug": "penny", "pr_number": 7, "action": "close" });

    let sid = hub.srv.mcp_initialize(&hub.neon).await?;
    hub.queue([live("OPEN", SHA, false)]);
    let resp = hub
        .srv
        .mcp_raw(
            Some(&hub.neon),
            Some(&sid),
            json!({
                "jsonrpc": "2.0", "id": 2, "method": "tools/call",
                "params": { "name": "bridge_pr_update", "arguments": args }
            }),
        )
        .await?;
    let refused: Value = resp.json().await?;
    assert_eq!(refused["result"]["isError"], true, "{refused}");
    assert_eq!(hub.changes().len(), 0);

    let sid = hub.srv.mcp_initialize(&hub.opus).await?;
    // A fork can name its branch after this agent, and the item (made by hand) says it isn't one.
    hub.queue([live_from("OPEN", SHA, false, true)]);
    let resp = hub
        .srv
        .mcp_raw(
            Some(&hub.opus),
            Some(&sid),
            json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": "bridge_pr_update", "arguments": args }
            }),
        )
        .await?;
    let refused: Value = resp.json().await?;
    assert_eq!(refused["result"]["isError"], true, "a fork: {refused}");
    assert_eq!(hub.changes().len(), 0);

    hub.queue([
        live("OPEN", SHA, false),
        gh_ok(String::new()),
        synced("CLOSED", SHA, false),
    ]);
    let done = hub
        .srv
        .mcp_tool_call(&hub.opus, &sid, 4, "bridge_pr_update", args)
        .await?;
    assert_eq!(done["changed"], true);
    assert_eq!(hub.changes().len(), 1);
    assert_eq!(hub.item_status().await?, "closed");
    Ok(())
}
