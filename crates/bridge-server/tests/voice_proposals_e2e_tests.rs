//! Tasks proposed in a call: who may propose, revise and decide, and what approval files.

mod common;

use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use bridge_core::{
    AgentRole, CreateInvite, DISPATCHED_SESSION_HEADER, HubEvent, ItemStatus, MemberRole,
    NewProposal, ParticipantKind, ProposalKind, RedeemInvite, RegisterAgent, VoiceConfig,
};
use bridge_server::AuthConfig;
use bridge_server::voice::VoiceRuntime;
use common::TestServer;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

/// A hub with a call running in `alpha`, its owner in it, and two registered agents.
struct Hub {
    server: TestServer,
    person: String,
    agent: String,
    other_agent: String,
    call: String,
}

impl Hub {
    async fn send(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<Value>,
    ) -> Result<(StatusCode, Value)> {
        send(&self.server, method, path, token, body).await
    }

    async fn post(&self, path: &str, token: &str, body: Value) -> Result<(StatusCode, Value)> {
        self.send(Method::POST, path, token, Some(body)).await
    }

    fn proposals(&self) -> String {
        format!("/api/calls/{}/proposals", self.call)
    }

    /// The route for one thing done to one proposal.
    fn action(&self, proposal: &Value, action: &str) -> Result<String> {
        let id = proposal["id"].as_str().context("no proposal id")?;
        Ok(format!("{}/{id}/{action}", self.proposals()))
    }

    /// Adds a proposal and returns it.
    async fn add(&self, token: &str, title: &str) -> Result<Value> {
        let body = json!({ "kind": "task", "title": title, "description": "Why it matters." });
        let (status, proposal) = self.post(&self.proposals(), token, body).await?;
        ensure!(status == StatusCode::CREATED, "{status}: {proposal}");
        Ok(proposal)
    }

    /// Approves or denies `proposal` as it was seen.
    async fn decide(
        &self,
        token: &str,
        proposal: &Value,
        decision: &str,
    ) -> Result<(StatusCode, Value)> {
        let path = self.action(proposal, decision)?;
        self.post(&path, token, json!({ "version": proposal["version"] }))
            .await
    }

    async fn items(&self) -> Result<Vec<bridge_core::WorkItem>> {
        let (status, body) = self
            .send(
                Method::GET,
                "/api/items?project_slug=alpha",
                &self.person,
                None,
            )
            .await?;
        ensure!(status == StatusCode::OK, "{status}: {body}");
        let items = body.get("items").cloned().unwrap_or(body);
        Ok(serde_json::from_value(items)?)
    }

    /// Invites `builder`, the agent whose token is `self.agent`.
    async fn invite_builder(&self) -> Result<()> {
        let path = format!("/api/calls/{}/agents", self.call);
        let (status, body) = self
            .post(&path, &self.person, json!({ "agent_id": "builder" }))
            .await?;
        ensure!(status == StatusCode::OK, "{status}: {body}");
        Ok(())
    }

    async fn end(&self) -> Result<()> {
        let path = format!("/api/calls/{}/end", self.call);
        let (status, body) = self.post(&path, &self.person, json!({})).await?;
        ensure!(status == StatusCode::OK, "{status}: {body}");
        Ok(())
    }

    /// A teammate's sign-in, with `role` on `alpha`.
    async fn member(&self, handle: &str, role: MemberRole) -> Result<String> {
        let store = &self.server.store;
        let invitation = store
            .create_invite(CreateInvite {
                project_slug: "alpha".to_string(),
                role,
                created_by: "owner".to_string(),
                expires_in_secs: None,
            })
            .await?;
        Ok(store
            .redeem_invite(RedeemInvite {
                code: invitation.code,
                handle: handle.to_string(),
                display_name: None,
            })
            .await?
            .token
            .plaintext)
    }
}

async fn send(
    server: &TestServer,
    method: Method,
    path: &str,
    token: &str,
    body: Option<Value>,
) -> Result<(StatusCode, Value)> {
    let mut request = server
        .client
        .request(method, server.url(path))
        .bearer_auth(token);
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await?;
    let status = response.status();
    let value = serde_json::from_str(&response.text().await?).unwrap_or(Value::Null);
    Ok((status, value))
}

async fn hub() -> Result<Hub> {
    let config = VoiceConfig {
        enabled: true,
        livekit_url: Some("ws://127.0.0.1:1".to_string()),
        ..VoiceConfig::default()
    };
    let voice =
        VoiceRuntime::from_config(&config, |name| Some(format!("{name}-{}", "x".repeat(32))))
            .map_err(anyhow::Error::msg)?
            .context("voice is off")?;
    let server = TestServer::spawn_with(AuthConfig::fail_closed(), Vec::new(), |state| {
        state.with_voice(Some(Arc::new(voice)))
    })
    .await?;
    let (_, person) = server.mint_token("owner", AgentRole::Admin).await?;
    let (_, agent) = server.mint_token("builder", AgentRole::Agent).await?;
    let (_, other_agent) = server.mint_token("reviewer", AgentRole::Agent).await?;
    for handle in ["builder", "reviewer"] {
        server
            .store
            .register_agent(RegisterAgent {
                agent_id: handle.to_string(),
                display_name: handle.to_string(),
                model: String::new(),
                environment: String::new(),
                capabilities: Vec::new(),
                avatar_url: None,
            })
            .await?;
    }
    let (status, body) = send(
        &server,
        Method::POST,
        "/api/projects",
        &person,
        Some(json!({ "slug": "alpha", "name": "alpha" })),
    )
    .await?;
    ensure!(status.is_success(), "{status}: {body}");
    let (status, call) = send(
        &server,
        Method::POST,
        "/api/projects/alpha/calls",
        &person,
        Some(json!({})),
    )
    .await?;
    ensure!(status == StatusCode::CREATED, "{status}: {call}");
    let call = call["id"].as_str().context("no call id")?.to_string();
    let (status, body) = send(
        &server,
        Method::POST,
        &format!("/api/calls/{call}/join"),
        &person,
        Some(json!({})),
    )
    .await?;
    ensure!(status == StatusCode::OK, "{status}: {body}");
    Ok(Hub {
        server,
        person,
        agent,
        other_agent,
        call,
    })
}

#[tokio::test]
async fn a_person_proposes_edits_and_approves_one_backlog_item() -> Result<()> {
    let hub = hub().await?;
    let mut events = hub.server.store.subscribe();
    let secret = format!("ghp_{}", "a1B2".repeat(9));
    let added = hub
        .add(&hub.person, &format!("Rotate the token {secret}"))
        .await?;
    assert_eq!(added["state"], "proposed", "{added}");
    assert_eq!(added["version"], 1);
    assert_eq!(added["proposed_by"], "owner");
    assert_eq!(added["proposed_by_kind"], "human");
    assert!(!added.to_string().contains(&secret), "{added}");

    let edit = format!(
        "{}/{}",
        hub.proposals(),
        added["id"].as_str().context("id")?
    );
    let (status, edited) = hub
        .send(
            Method::PATCH,
            &edit,
            &hub.person,
            Some(json!({ "version": 1, "kind": "bug", "title": "Rotate the CI token" })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{edited}");
    assert_eq!(edited["version"], 2);
    assert_eq!(edited["kind"], "bug");
    assert_eq!(edited["description"], "Why it matters.");

    // What was seen before the edit can be neither approved, denied nor rewritten.
    for decision in ["approve", "deny"] {
        let (status, body) = hub.decide(&hub.person, &added, decision).await?;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
    }
    let (status, _) = hub
        .send(
            Method::PATCH,
            &edit,
            &hub.person,
            Some(json!({ "version": 1, "title": "Stale" })),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(hub.items().await?, Vec::new());

    let (status, approved) = hub.decide(&hub.person, &edited, "approve").await?;
    assert_eq!(status, StatusCode::OK, "{approved}");
    assert_eq!(approved["state"], "approved");
    assert_eq!(approved["decided_by"], "owner");
    // A second tap, from the same or a stale screen, files nothing more.
    for seen in [&edited, &approved] {
        let (status, again) = hub.decide(&hub.person, seen, "approve").await?;
        assert_eq!(status, StatusCode::OK, "{again}");
        assert_eq!(again, approved);
    }
    let (status, _) = hub.decide(&hub.person, &approved, "deny").await?;
    assert_eq!(status, StatusCode::CONFLICT);

    let items = hub.items().await?;
    assert_eq!(items.len(), 1, "{items:?}");
    let item = items.first().context("no item")?;
    assert_eq!(Some(item.id.as_str()), approved["item_id"].as_str());
    assert_eq!(item.status, ItemStatus::Backlog);
    assert_eq!(item.title, "Rotate the CI token");
    assert_eq!(item.kind.as_str(), "bug");
    assert_eq!(item.assignee_id, None);

    let (status, listed) = hub
        .send(Method::GET, &hub.proposals(), &hub.person, None)
        .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed, json!([approved]));

    // Live: one event per change, then the item, and no message that could wake an agent.
    let mut versions = Vec::new();
    let mut filed = 0;
    let mut posted = 0;
    while let Ok(event) = events.try_recv() {
        match event {
            HubEvent::ProposalUpdated(proposal) => versions.push(proposal.version),
            HubEvent::ItemUpdated(_) => filed += 1,
            HubEvent::MessagePosted(_) => posted += 1,
            _ => {}
        }
    }
    assert_eq!(versions, [1, 2, 3]);
    assert_eq!((filed, posted), (1, 0));
    Ok(())
}

#[tokio::test]
async fn only_a_person_with_contributor_access_decides() -> Result<()> {
    let hub = hub().await?;
    hub.invite_builder().await?;
    let proposal = hub.add(&hub.person, "Add a changelog").await?;
    let (status, session) = hub
        .post(
            &format!("/api/calls/{}/session", hub.call),
            &hub.agent,
            json!({}),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{session}");
    let credential = session["token"].as_str().context("no token")?;
    let viewer = hub.member("vee", MemberRole::Viewer).await?;

    for token in [hub.agent.as_str(), credential, viewer.as_str()] {
        for decision in ["approve", "deny"] {
            let (status, _) = hub.decide(token, &proposal, decision).await?;
            assert_eq!(status, StatusCode::FORBIDDEN, "{decision}");
        }
    }
    // The owner's own token, used by a session the dispatcher started, is not a person.
    for decision in ["approve", "deny"] {
        let path = hub.action(&proposal, decision)?;
        let response = hub
            .server
            .client
            .post(hub.server.url(&path))
            .bearer_auth(&hub.person)
            .header(DISPATCHED_SESSION_HEADER, "1")
            .json(&json!({ "version": 1 }))
            .send()
            .await?;
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "{decision}");
    }
    let (status, listed) = hub
        .send(Method::GET, &hub.proposals(), &viewer, None)
        .await?;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed[0]["state"], "proposed");

    let contributor = hub.member("kim", MemberRole::Contributor).await?;
    let (status, denied) = hub.decide(&contributor, &proposal, "deny").await?;
    assert_eq!(status, StatusCode::OK, "{denied}");
    assert_eq!(denied["decided_by"], "kim");
    let (status, again) = hub.decide(&contributor, &proposal, "deny").await?;
    assert_eq!((status, &again), (StatusCode::OK, &denied));
    let (status, _) = hub.decide(&hub.person, &denied, "approve").await?;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(hub.items().await?, Vec::new());

    // Contributors propose once they are in the call, and may approve.
    let body = json!({ "kind": "bug", "title": "Captions lag" });
    let (status, _) = hub
        .post(&hub.proposals(), &contributor, body.clone())
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "not in the call yet");
    let join = format!("/api/calls/{}/join", hub.call);
    let (status, _) = hub.post(&join, &contributor, json!({})).await?;
    assert_eq!(status, StatusCode::OK);
    let (status, theirs) = hub.post(&hub.proposals(), &contributor, body).await?;
    assert_eq!(status, StatusCode::CREATED, "{theirs}");
    let (status, approved) = hub.decide(&contributor, &theirs, "approve").await?;
    assert_eq!(status, StatusCode::OK, "{approved}");
    assert_eq!(hub.items().await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn feedback_reaches_the_agent_and_its_revision_updates_the_same_proposal() -> Result<()> {
    let hub = hub().await?;
    let body = json!({ "kind": "task", "title": "Cache the diff" });
    let (status, _) = hub.post(&hub.proposals(), &hub.agent, body.clone()).await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "not invited");
    hub.invite_builder().await?;
    let dispatched = hub
        .server
        .client
        .post(hub.server.url(&hub.proposals()))
        .bearer_auth(&hub.agent)
        .header(DISPATCHED_SESSION_HEADER, "1")
        .json(&body)
        .send()
        .await?;
    assert_eq!(dispatched.status(), StatusCode::FORBIDDEN);

    let proposal = hub.add(&hub.agent, "Cache the diff").await?;
    assert_eq!(proposal["proposed_by"], "builder");
    assert_eq!(proposal["proposed_by_kind"], "agent");
    // The same title again is a revision, not a second proposal.
    let (status, refused) = hub
        .post(
            &hub.proposals(),
            &hub.agent,
            json!({ "kind": "task", "title": "cache the diff " }),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT);
    let id = proposal["id"].as_str().context("id")?;
    assert!(refused.to_string().contains(id), "{refused}");

    let mut events = hub.server.store.subscribe();
    let (status, asked) = hub
        .post(
            &hub.action(&proposal, "feedback")?,
            &hub.person,
            json!({ "version": 1, "feedback": "Only for merged PRs" }),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{asked}");
    assert_eq!(asked["state"], "revising");
    assert_eq!(asked["version"], 2);
    assert_eq!(asked["feedback_by"], "owner");
    // The agent's runner hears of it on the event stream, or by listing. The call, whose floor
    // now holds the agent's hand, is sent too.
    let event = std::iter::from_fn(|| events.try_recv().ok())
        .find(|event| !matches!(event, HubEvent::CallUpdated(_)))
        .context("no event")?;
    ensure!(
        matches!(&event, HubEvent::ProposalUpdated(p) if p.feedback.as_deref() == Some("Only for merged PRs")),
        "{event:?}"
    );
    let (status, listed) = hub
        .send(Method::GET, &hub.proposals(), &hub.agent, None)
        .await?;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed, json!([asked]));
    // Someone who saw it before the feedback has not seen what was asked.
    let (status, _) = hub.decide(&hub.person, &proposal, "approve").await?;
    assert_eq!(status, StatusCode::CONFLICT);

    let revise = hub.action(&proposal, "revise")?;
    let revision = |version: i64| json!({ "version": version, "title": "Cache merged PR diffs" });
    for token in [&hub.other_agent, &hub.person] {
        let (status, _) = hub.post(&revise, token, revision(2)).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "only the proposer revises");
    }
    let (status, _) = hub.post(&revise, &hub.agent, revision(1)).await?;
    assert_eq!(status, StatusCode::CONFLICT, "made before the feedback");
    let (status, revised) = hub.post(&revise, &hub.agent, revision(2)).await?;
    assert_eq!(status, StatusCode::OK, "{revised}");
    assert_eq!(revised["id"], proposal["id"]);
    assert_eq!(revised["title"], "Cache merged PR diffs");
    assert_eq!(revised["version"], 3);
    assert_eq!(revised["state"], "proposed");
    assert_eq!(revised["feedback"], Value::Null);

    // An agent neither edits as a person does nor asks for changes.
    let edit = format!("{}/{id}", hub.proposals());
    let (status, _) = hub
        .send(Method::PATCH, &edit, &hub.agent, Some(revision(3)))
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = hub
        .post(
            &hub.action(&proposal, "feedback")?,
            &hub.agent,
            json!({ "version": 3, "feedback": "more" }),
        )
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Nobody revises what a person wrote, so there is nobody to send feedback to.
    let typed = hub.add(&hub.person, "Typed by hand").await?;
    let (status, _) = hub
        .post(
            &hub.action(&typed, "feedback")?,
            &hub.person,
            json!({ "version": 1, "feedback": "shorter" }),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT);
    Ok(())
}

#[tokio::test]
async fn a_repeated_title_names_revising_only_to_its_proposer() -> Result<()> {
    let hub = hub().await?;
    hub.invite_builder().await?;
    let path = format!("/api/calls/{}/agents", hub.call);
    let (status, body) = hub
        .post(&path, &hub.person, json!({ "agent_id": "reviewer" }))
        .await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    let typed = hub.add(&hub.person, "Fix the header").await?;
    let theirs = hub.add(&hub.other_agent, "Trim the logs").await?;
    for proposal in [&typed, &theirs] {
        let body = json!({ "kind": "task", "title": proposal["title"] });
        let (status, refused) = hub.post(&hub.proposals(), &hub.agent, body).await?;
        assert_eq!(status, StatusCode::CONFLICT, "{refused}");
        let refused = refused.to_string();
        assert!(refused.contains("already proposed"), "{refused}");
        assert!(!refused.contains("revise"), "{refused}");
    }

    // A person's rewrite can give an earlier proposal the same title: the agent's own still counts.
    let mine = hub.add(&hub.agent, "Cache the diff").await?;
    let edit = format!(
        "{}/{}",
        hub.proposals(),
        typed["id"].as_str().context("id")?
    );
    let (status, edited) = hub
        .send(
            Method::PATCH,
            &edit,
            &hub.person,
            Some(json!({ "version": 1, "title": "Cache the diff" })),
        )
        .await?;
    assert_eq!(status, StatusCode::OK, "{edited}");
    let body = json!({ "kind": "task", "title": "cache the diff" });
    let (status, refused) = hub.post(&hub.proposals(), &hub.agent, body).await?;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    let refused = refused.to_string();
    assert!(refused.contains("revise it instead"), "{refused}");
    assert!(
        refused.contains(mine["id"].as_str().context("id")?),
        "{refused}"
    );
    Ok(())
}

#[tokio::test]
async fn a_members_agent_token_changes_no_proposal() -> Result<()> {
    let hub = hub().await?;
    let contributor = hub.member("kim", MemberRole::Contributor).await?;
    let (status, minted) = hub
        .post(
            "/api/me/agents",
            &contributor,
            json!({ "handle": "kim-bot" }),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED, "{minted}");
    let theirs = minted["token"].as_str().context("no token")?;
    // Only the owner's agents can be invited, so the store puts theirs in the call with a proposal
    // of its own. Nothing but whose token it is then stands in the way.
    hub.server
        .store
        .join_call(&hub.call, "kim-bot", ParticipantKind::Agent)
        .await?;
    let proposal = hub
        .server
        .store
        .add_call_proposal(
            &hub.call,
            NewProposal {
                kind: ProposalKind::Task,
                title: "Ship it".to_string(),
                description: String::new(),
                screenshots: Vec::new(),
                proposed_by: "kim-bot".to_string(),
                proposed_by_kind: ParticipantKind::Agent,
            },
        )
        .await?;
    let proposal = serde_json::to_value(proposal)?;

    let edit = format!(
        "{}/{}",
        hub.proposals(),
        proposal["id"].as_str().context("id")?
    );
    let changes = [
        (
            Method::POST,
            hub.proposals(),
            json!({ "kind": "task", "title": "Another" }),
        ),
        (
            Method::PATCH,
            edit,
            json!({ "version": 1, "title": "Rewritten" }),
        ),
        (
            Method::POST,
            hub.action(&proposal, "feedback")?,
            json!({ "version": 1, "feedback": "shorter" }),
        ),
        (
            Method::POST,
            hub.action(&proposal, "revise")?,
            json!({ "version": 1, "title": "Revised" }),
        ),
        (
            Method::POST,
            hub.action(&proposal, "approve")?,
            json!({ "version": 1 }),
        ),
        (
            Method::POST,
            hub.action(&proposal, "deny")?,
            json!({ "version": 1 }),
        ),
    ];
    for (method, path, body) in changes {
        let (status, refused) = hub.send(method, &path, theirs, Some(body)).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {refused}");
    }

    let (status, listed) = hub
        .send(Method::GET, &hub.proposals(), &hub.person, None)
        .await?;
    assert_eq!(status, StatusCode::OK, "{listed}");
    assert_eq!(listed, json!([proposal]));
    assert_eq!(hub.items().await?, Vec::new());
    Ok(())
}

#[tokio::test]
async fn undecided_proposals_outlive_the_call() -> Result<()> {
    let hub = hub().await?;
    hub.invite_builder().await?;
    let by_agent = hub.add(&hub.agent, "Trim the logs").await?;
    let by_person = hub.add(&hub.person, "Fix the header").await?;
    hub.end().await?;

    let body = json!({ "kind": "task", "title": "Too late" });
    for token in [&hub.person, &hub.agent] {
        let (status, _) = hub.post(&hub.proposals(), token, body.clone()).await?;
        assert!(!status.is_success(), "added to an ended call: {status}");
    }
    let (status, _) = hub
        .post(
            &hub.action(&by_agent, "feedback")?,
            &hub.person,
            json!({ "version": 1, "feedback": "and rotate them" }),
        )
        .await?;
    assert_eq!(status, StatusCode::CONFLICT, "the agent has left");
    let (status, _) = hub
        .post(
            &hub.action(&by_agent, "revise")?,
            &hub.agent,
            json!({ "version": 1, "title": "Later" }),
        )
        .await?;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, approved) = hub.decide(&hub.person, &by_agent, "approve").await?;
    assert_eq!(status, StatusCode::OK, "{approved}");
    let (status, denied) = hub.decide(&hub.person, &by_person, "deny").await?;
    assert_eq!(status, StatusCode::OK, "{denied}");
    assert_eq!(hub.items().await?.len(), 1);
    Ok(())
}
