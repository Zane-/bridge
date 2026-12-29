//! Agent text is masked on every way in, and what a person types stays as typed.

mod common;

use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use bridge_connectors::{CommandOutput, CommandRunner, GitHubBridge};
use bridge_core::{
    AgentRole, BridgeResult, BridgeStore, CreateInvite, CreateToken, HubEvent, MemberRole,
    RedeemInvite, RegisterAgent, UpdateItem, typed_by_person,
};
use bridge_server::AuthConfig;
use bridge_store::SqliteStore;
use common::TestServer;
use serde_json::{Value, json};

const TYPED: &str = "the key is API_KEY=hunter2hunter2";
const MASKED: &str = "the key is API_KEY=***";

/// Posts over REST and returns the stored body.
async fn post(server: &TestServer, token: &str, dispatched: bool) -> Result<String> {
    let mut request = server
        .client
        .post(server.url("/api/messages"))
        .bearer_auth(token)
        .json(&json!({ "project_slug": "penny", "channel": "general", "body": TYPED }));
    if dispatched {
        request = request.header("x-bridge-dispatched", "1");
    }
    let response = request.send().await?;
    ensure!(response.status().is_success(), "{}", response.text().await?);
    let message: Value = response.json().await?;
    Ok(message["body"].as_str().context("body")?.to_string())
}

#[tokio::test]
async fn a_person_keeps_their_text_and_an_agent_does_not() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, owner) = server.mint_token("zane", AgentRole::Admin).await?;
    server.seed_penny_project(&owner).await?;
    let (_, agent) = server.mint_token("opus-mac", AgentRole::Agent).await?;

    assert_eq!(post(&server, &owner, false).await?, TYPED);
    assert_eq!(post(&server, &owner, true).await?, MASKED);
    assert_eq!(post(&server, &agent, false).await?, MASKED);

    // An agent that was given the owner's token still arrives over MCP.
    let session = server.mcp_initialize(&owner).await?;
    server
        .mcp_tool_call(
            &owner,
            &session,
            2,
            "bridge_post",
            json!({ "project_slug": "penny", "channel": "mcp", "body": TYPED }),
        )
        .await?;
    let posted = server
        .get_json("/api/messages?project=penny&channel=mcp", Some(&owner))
        .await?;
    let text = posted.to_string();
    assert!(text.contains(MASKED), "{text}");
    assert!(!text.contains("hunter2"), "{text}");

    // The dispatcher posts over REST without the header, and names its source.
    let note = server
        .post_json(
            "/api/messages",
            Some(&owner),
            json!({
                "project_slug": "penny", "channel": "general", "body": TYPED, "source": "mcp",
                "external_ref": "dispatch:note"
            }),
        )
        .await?;
    let note: Value = note.json().await?;
    assert_eq!(note["body"], MASKED);

    // An admin token of a registered agent isn't a person's.
    let (_, lead) = server.mint_token("lead-bot", AgentRole::Admin).await?;
    server
        .store
        .register_agent(RegisterAgent {
            agent_id: "lead-bot".into(),
            display_name: String::new(),
            model: String::new(),
            environment: String::new(),
            capabilities: Vec::new(),
            avatar_url: None,
        })
        .await?;
    assert_eq!(post(&server, &lead, false).await?, MASKED);
    for (token, name, body) in [(&lead, "by-agent", MASKED), (&owner, "by-owner", TYPED)] {
        let skill = server
            .post_json(
                "/api/projects/penny/skills",
                Some(token),
                json!({ "name": name, "description": "d", "modes": ["build"], "body": TYPED }),
            )
            .await?;
        ensure!(skill.status().is_success(), "{}", skill.text().await?);
        let id = skill.json::<Value>().await?["id"]
            .as_str()
            .context("skill id")?
            .to_string();
        let stored = server.store.get_project_skill(&id).await?;
        assert_eq!(stored.context("skill")?.body, body);
    }
    Ok(())
}

#[tokio::test]
async fn a_member_counts_as_a_person_only_with_their_own_sign_in() -> Result<()> {
    let server = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, owner) = server.mint_token("zane", AgentRole::Admin).await?;
    server.seed_penny_project(&owner).await?;
    let invite = server
        .store
        .create_invite(CreateInvite {
            project_slug: "penny".into(),
            role: MemberRole::Contributor,
            created_by: "zane".into(),
            expires_in_secs: None,
        })
        .await?;
    let kim = server
        .store
        .redeem_invite(RedeemInvite {
            code: invite.code,
            handle: "kim".into(),
            display_name: None,
        })
        .await?;
    let for_agent = server
        .store
        .create_member_token(
            &kim.member.id,
            CreateToken {
                name: "agent".into(),
                agent_id: "kim".into(),
                role: AgentRole::Agent,
                model: None,
            },
        )
        .await?;
    assert_eq!(post(&server, &kim.token.plaintext, false).await?, TYPED);
    assert_eq!(post(&server, &for_agent.plaintext, false).await?, MASKED);
    Ok(())
}

/// Lists one PR, and records what was sent to GitHub.
#[derive(Default)]
struct FakeGh {
    sent: Mutex<Vec<String>>,
}

#[async_trait]
impl CommandRunner for FakeGh {
    async fn run(
        &self,
        _program: &str,
        args: &[String],
        stdin: Option<&str>,
    ) -> BridgeResult<CommandOutput> {
        if let Ok(mut sent) = self.sent.lock() {
            sent.push(format!("{} {}", args.join(" "), stdin.unwrap_or_default()));
        }
        let creates = args.iter().any(|arg| arg == "create");
        let by_head = args.iter().any(|arg| arg == "--head");
        let stdout = if creates {
            "https://github.com/o/r/pull/7".to_string()
        } else if by_head {
            "[]".to_string()
        } else {
            json!([{
                "number": 7, "title": TYPED, "url": "https://github.com/o/r/pull/7",
                "headRefName": "bridge/opus-mac/x", "headRefOid": "aaaa1111", "isDraft": false,
                "body": TYPED, "statusCheckRollup": [], "comments": [], "reviews": [],
                "mergeable": "MERGEABLE", "isCrossRepository": false,
            }])
            .to_string()
        };
        Ok(CommandOutput {
            status_code: 0,
            stdout,
            stderr: String::new(),
        })
    }
}

#[tokio::test]
async fn github_gets_masked_text_and_a_masked_pr_is_not_rewritten_by_every_sync() -> Result<()> {
    let store = Arc::new(SqliteStore::open_in_memory()?);
    let gh = Arc::new(FakeGh::default());
    let bridge = GitHubBridge::new(store.clone(), gh.clone());

    bridge.sync_open_prs("bridge", "o/r", None).await?;
    let item = store
        .find_item_by_pr("bridge", 7)
        .await?
        .context("synced item")?;
    assert_eq!(
        (item.title.as_str(), item.description.as_str()),
        (MASKED, MASKED)
    );

    // A person can press the sync button. The pull request still isn't their text.
    let by_hand = Arc::new(SqliteStore::open_in_memory()?);
    let pressed = GitHubBridge::new(by_hand.clone(), gh.clone());
    typed_by_person("opus-mac".to_string(), async {
        pressed.sync_open_prs("bridge", "o/r", None).await?;
        let item = by_hand
            .find_item_by_pr("bridge", 7)
            .await?
            .context("item synced by hand")?;
        assert_eq!(item.description, MASKED);
        let earlier = UpdateItem {
            description: Some("before".into()),
            ..UpdateItem::default()
        };
        by_hand.update_item(&item.id, earlier).await?;
        pressed.sync_open_prs("bridge", "o/r", None).await?;
        let item = by_hand.get_item(&item.id).await?.context("item")?;
        assert_eq!(item.description, MASKED);
        anyhow::Ok(())
    })
    .await?;

    let mut events = store.subscribe();
    bridge.sync_open_prs("bridge", "o/r", None).await?;
    while let Ok(event) = events.try_recv() {
        ensure!(!matches!(event, HubEvent::ItemUpdated(_)), "{event:?}");
    }

    // The fake's answer to the lookup after creation doesn't matter here.
    let _ = bridge
        .create_pr("o/r", "bridge/opus-mac/x", "main", TYPED, TYPED, false)
        .await;
    let sent = gh.sent.lock().map_err(|_| anyhow::anyhow!("poisoned"))?;
    let created = sent
        .iter()
        .find(|call| call.contains("create"))
        .context("gh pr create")?;
    assert!(created.contains(MASKED), "{created}");
    assert!(!created.contains("hunter2"), "{created}");
    drop(sent);
    Ok(())
}
