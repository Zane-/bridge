//! Project Admins decide approval cards, and only as far as their role reaches.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use anyhow::{Context, Result};
use bridge_core::{
    AgentRole, CreateInvite, CreateToken, DISPATCHED_SESSION_HEADER, MemberRole, RedeemInvite,
    RedeemedInvite,
};
use bridge_server::AuthConfig;
use reqwest::StatusCode;
use serde_json::{Value, json};

use crate::common::TestServer;

struct Hub {
    server: TestServer,
    owner: String,
    opus: String,
}

impl Hub {
    async fn project(&self, slug: &str, repo: &str) -> Result<()> {
        self.server
            .post_expect_json(
                "/api/projects",
                Some(&self.owner),
                json!({ "slug": slug, "name": slug, "repo": repo }),
                StatusCode::OK,
            )
            .await?;
        Ok(())
    }

    /// Raises a card as the hub owner's agent and returns its ID.
    async fn card(&self, project: &str, kind: &str) -> Result<String> {
        let mut body = json!({
            "project_slug": project,
            "kind": kind,
            "action_kind": "merge_pr",
            "title": "Merge PR #1",
            "target": "acme/penny PR #1 @ 0123456789abcdef0123456789abcdef01234567",
        });
        if kind == "decision" {
            body["options"] = json!(["One", "Two"]);
        }
        let card = self
            .server
            .post_expect_json("/api/approvals", Some(&self.opus), body, StatusCode::OK)
            .await?;
        Ok(card["id"].as_str().context("card id")?.to_string())
    }

    async fn decide(&self, token: &str, card: &str) -> Result<StatusCode> {
        self.server
            .post_status(
                &format!("/api/approvals/{card}/decide"),
                Some(token),
                json!({ "decision": "Approve" }),
            )
            .await
    }

    async fn consume(&self, card: &str) -> Result<StatusCode> {
        self.server
            .post_status(
                &format!("/api/approvals/{card}/consume"),
                Some(&self.opus),
                json!({}),
            )
            .await
    }

    async fn role(&self, member: &RedeemedInvite, project: &str, role: MemberRole) -> Result<()> {
        self.server
            .store
            .set_project_membership(&member.member.id, project, role)
            .await?;
        Ok(())
    }

    async fn approves_in(&self, token: &str) -> Result<Value> {
        let bootstrap: Value = self.server.get_json("/api/bootstrap", Some(token)).await?;
        Ok(bootstrap["caller"]["approves_in"].clone())
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // One teammate, one card, every way it could reach too far.
async fn a_project_admin_decides_that_projects_cards_from_their_own_sign_in() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, owner) = server.mint_token("zane", AgentRole::Admin).await?;
    let (_, opus) = server.mint_token("opus-mac", AgentRole::Agent).await?;
    let hub = Hub {
        server,
        owner,
        opus,
    };
    hub.project("penny", "acme/penny").await?;
    hub.project("secret", "acme/secret").await?;

    let store = &hub.server.store;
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
    // One token for Kim's agent, and one for an agent posting under Kim's own handle.
    let mut agents = Vec::new();
    for handle in ["kim-bot", "kim"] {
        let token = CreateToken {
            name: format!("agent {handle}"),
            agent_id: handle.to_string(),
            role: AgentRole::Agent,
            model: None,
        };
        let created = store.create_member_token(&kim.member.id, token).await?;
        agents.push(created.plaintext);
    }

    let card = hub.card("penny", "approval").await?;
    assert_eq!(
        hub.decide(signed_in, &card).await?,
        StatusCode::FORBIDDEN,
        "contributor"
    );
    hub.role(&kim, "penny", MemberRole::Admin).await?;
    for agent in &agents {
        assert_eq!(hub.decide(agent, &card).await?, StatusCode::FORBIDDEN);
    }
    // Nor from a dispatched session holding the sign-in token, and no runner can start one on it.
    let dispatched = hub
        .server
        .client
        .post(hub.server.url(&format!("/api/approvals/{card}/decide")))
        .bearer_auth(signed_in)
        .header(DISPATCHED_SESSION_HEADER, "1")
        .json(&json!({ "decision": "Approve" }))
        .send()
        .await?;
    assert_eq!(dispatched.status(), StatusCode::FORBIDDEN);
    let claim = json!({
        "agent_id": "kim", "project_slug": "penny", "scope_key": "channel:general",
        "reply_channel": "general", "runtime": "mock", "trigger_seq": 0,
        "trigger_source": "web", "trigger_author_id": "kim", "worker_id": "kims-laptop",
    });
    assert_eq!(
        hub.server
            .post_status("/api/dispatch/claim", Some(signed_in), claim)
            .await?,
        StatusCode::FORBIDDEN
    );
    let elsewhere = hub.card("secret", "approval").await?;
    assert_eq!(
        hub.decide(signed_in, &elsewhere).await?,
        StatusCode::FORBIDDEN
    );
    let question = hub.card("penny", "decision").await?;
    assert_eq!(
        hub.decide(signed_in, &question).await?,
        StatusCode::CONFLICT
    );

    // A second project on the same repository: Admin of one is not enough for its code.
    hub.project("penny-twin", "ACME/Penny").await?;
    assert_eq!(hub.approves_in(signed_in).await?, json!([]));
    assert_eq!(hub.decide(signed_in, &card).await?, StatusCode::CONFLICT);
    hub.role(&kim, "penny-twin", MemberRole::Admin).await?;
    assert_eq!(
        hub.approves_in(signed_in).await?,
        json!(["penny", "penny-twin"])
    );
    assert_eq!(hub.approves_in(&hub.owner).await?, json!([]));
    assert_eq!(hub.decide(signed_in, &card).await?, StatusCode::OK);
    let decided: Value = hub
        .server
        .get_json(&format!("/api/approvals/{card}"), Some(&hub.opus))
        .await?;
    assert_eq!(decided["decided_by"], "kim");
    assert_eq!(decided["state"], "approved");

    // Taking the role back takes the unused approval with it.
    hub.role(&kim, "penny", MemberRole::Contributor).await?;
    assert_eq!(hub.consume(&card).await?, StatusCode::CONFLICT);
    hub.role(&kim, "penny", MemberRole::Admin).await?;
    assert_eq!(hub.consume(&card).await?, StatusCode::OK);
    Ok(())
}
