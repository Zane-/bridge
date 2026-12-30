//! A collaborator runs `bridge dispatch` with only their own tokens against the shared hub.

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use anyhow::{Context, Result, ensure};
use bridge_core::{
    AgentRole, ClaimDispatch, CreateInvite, CreateToken, DISPATCHED_SESSION_HEADER,
    DispatchRouteFilter, DispatchRunState, MemberRole, MessageSource, PermissionProfile,
    ProjectDispatchSettingsPatch, RedeemInvite, RedeemedInvite,
};
use bridge_dispatch::{
    AgentDispatchConfig, AgentDriver, DispatchConfig, DispatcherRunner, DriverRuntime, MockDriver,
    ProjectDispatchConfig, RunOptions,
};
use bridge_server::AuthConfig;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

use crate::common::TestServer;

const AGENT: &str = "sam-claude";

/// A scratch directory standing in for the collaborator's machine, removed on drop.
struct Laptop(PathBuf);

impl Laptop {
    fn new() -> Result<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let nth = NEXT.fetch_add(1, Ordering::Relaxed);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "bridge-e2e-remote-{}-{nonce}-{nth}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Laptop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Hub {
    server: TestServer,
    owner: String,
    /// The member's own token, from joining.
    sam: String,
    /// The token for the member's agent.
    agent: String,
}

/// A hub with projects `penny` and `secret`. Sam contributes to `penny` only.
async fn hub() -> Result<Hub> {
    let server = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let (_, owner) = server.mint_token("zane", AgentRole::Admin).await?;
    for slug in ["penny", "secret"] {
        server
            .post_expect_json(
                "/api/projects",
                Some(&owner),
                json!({ "slug": slug, "name": slug }),
                StatusCode::OK,
            )
            .await?;
    }
    let member = server.store.create_member("Sam Doe").await?;
    server
        .store
        .set_project_membership(&member.id, "penny", MemberRole::Contributor)
        .await?;
    let mut tokens = Vec::new();
    for handle in ["sam", AGENT] {
        let created = server
            .store
            .create_member_token(
                &member.id,
                CreateToken {
                    name: handle.to_string(),
                    agent_id: handle.to_string(),
                    role: AgentRole::Agent,
                    model: None,
                },
            )
            .await?;
        tokens.push(created.plaintext);
    }
    let agent = tokens.pop().context("agent token")?;
    let sam = tokens.pop().context("member token")?;
    Ok(Hub {
        server,
        owner,
        sam,
        agent,
    })
}

fn init_checkout(repo: &Path) -> Result<()> {
    std::fs::create_dir_all(repo)?;
    std::fs::write(repo.join("README.md"), "# checkout\n")?;
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.name", "Sam"][..],
        &["config", "user.email", "sam@example.invalid"][..],
        &["add", "README.md"][..],
        &["commit", "-q", "-m", "init"][..],
    ] {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(repo)
            .status()?;
        ensure!(status.success(), "git {args:?} failed");
    }
    Ok(())
}

/// Sam's machine: their own checkout, their own agent and only that agent's token.
fn sams_runner(
    hub: &Hub,
    base: &Path,
    max_agent_bounces: i64,
) -> Result<(DispatcherRunner, Arc<MockDriver>)> {
    runner_for(hub, base, AGENT, &hub.agent, &hub.agent, max_agent_bounces)
}

/// A dispatcher for one agent on `penny`, with peer agents left unable to start edits
/// (`allow_agent_worktree_edit = false`).
fn runner_for(
    hub: &Hub,
    base: &Path,
    agent_id: &str,
    hub_token: &str,
    agent_token: &str,
    max_agent_bounces: i64,
) -> Result<(DispatcherRunner, Arc<MockDriver>)> {
    let repo = base.join("checkout");
    if !repo.exists() {
        init_checkout(&repo)?;
    }
    let config = DispatchConfig {
        enabled: true,
        hub_url: hub.server.base_url.clone(),
        worker_id: Some("sams-laptop".to_string()),
        token_file: None,
        poll_interval_secs: 5,
        waiter_grace_secs: 120,
        projects: BTreeMap::from([(
            "penny".to_string(),
            ProjectDispatchConfig {
                enabled: true,
                cwd: repo,
                allow_agent_worktree_edit: false,
                allow_approval_gated_merge: false,
                lead_agent: None,
                ..ProjectDispatchConfig::default()
            },
        )]),
        agents: vec![AgentDispatchConfig {
            agent_id: agent_id.to_string(),
            display_name: None,
            runtime: DriverRuntime::Mock,
            enabled: true,
            binary: None,
            token_file: None,
            allowed_projects: vec!["penny".to_string()],
            permission_profile: PermissionProfile::WorktreeEdit,
            model: None,
            max_concurrent: 1,
            turn_timeout_secs: 60,
            daily_turn_cap: 50,
            rotate_after_turns: 25,
            rotate_after_idle_secs: 14_400,
            max_agent_bounces,
            allowed_tools: vec![],
            extra_args: vec![],
        }],
    };
    let mock = Arc::new(MockDriver::new(true));
    let drivers: BTreeMap<String, Arc<dyn AgentDriver>> = BTreeMap::from([(
        agent_id.to_string(),
        Arc::clone(&mock) as Arc<dyn AgentDriver>,
    )]);
    let tokens = BTreeMap::from([(agent_id.to_string(), agent_token.to_string())]);
    let runner =
        DispatcherRunner::with_tokens_and_drivers(config, hub_token, &tokens, &drivers, false)?
            .with_worktree_root(base.join("worktrees"));
    Ok((runner, mock))
}

impl Hub {
    /// Posts through REST, so the hub records the author, role and origin itself.
    async fn post(&self, token: &str, project: &str, channel: &str, body: &str) -> Result<i64> {
        let message = self
            .server
            .post_json(
                "/api/messages",
                Some(token),
                json!({ "project_slug": project, "channel": channel, "body": body }),
            )
            .await?;
        ensure!(message.status().is_success(), "post: {}", message.status());
        let value: Value = message.json().await?;
        value["seq"].as_i64().context("seq")
    }

    async fn status_of(&self, method: Method, path: &str, body: Value) -> Result<StatusCode> {
        let mut request = self
            .server
            .client
            .request(method.clone(), self.server.url(path))
            .bearer_auth(&self.agent);
        if method != Method::GET {
            request = request.json(&body);
        }
        Ok(request.send().await?.status())
    }

    /// An in-flight run of the owner's agent in `project`.
    async fn owner_run(&self, project: &str) -> Result<(String, String)> {
        let outcome = self
            .server
            .store
            .claim_dispatch(ClaimDispatch {
                agent_id: "opus-mac".to_string(),
                project_slug: project.to_string(),
                scope_key: "channel:general".to_string(),
                reply_channel: "general".to_string(),
                runtime: "mock".to_string(),
                cwd: "/Users/owner/checkout".to_string(),
                worktree_branch: None,
                permission_profile: PermissionProfile::ReadReviewReply,
                preassigned_session_id: None,
                trigger_seq: 0,
                trigger_source: MessageSource::Web,
                trigger_author_id: "zane".to_string(),
                trigger_author_role: Some(AgentRole::Admin),
                coalesced_seqs: Vec::new(),
                worker_id: "owner-hub".to_string(),
                force_rotate: false,
                streams_events: false,
            })
            .await?;
        let run = outcome.run.context("owner run")?;
        let route = outcome.route.context("owner route")?;
        Ok((run.id, route.id))
    }
}

const ONCE: RunOptions = RunOptions {
    dry_run: false,
    once: true,
    since_seq: None,
};

#[tokio::test]
async fn a_collaborators_runner_edits_in_their_own_checkout_for_their_own_messages() -> Result<()> {
    let hub = hub().await?;
    let base = Laptop::new()?;
    // One agent turn in a row would trip the cap, so only messages counted as human get through.
    let (runner, mock) = sams_runner(&hub, base.path(), 1)?;
    // The first pass only records where this runner starts from.
    runner.run(ONCE).await?;

    for turn in 1..=3 {
        hub.post(&hub.sam, "penny", "general", "@sam-claude fix the typo")
            .await?;
        runner.run(ONCE).await?;
        assert_eq!(mock.recorded_calls().len(), turn, "turn {turn}");
    }

    let calls = mock.recorded_calls();
    assert_eq!(calls[0].permission_profile, PermissionProfile::WorktreeEdit);
    let worktrees: PathBuf = base.path().join("worktrees").canonicalize()?;
    assert!(calls[0].cwd.canonicalize()?.starts_with(worktrees));
    // The hub's git tools are the owner's, so the agent is told to use this machine's.
    assert!(calls[0].prompt.contains("gh pr create"));
    assert!(!calls[0].prompt.contains("prefer `bridge_git_push`"));

    let runs = hub
        .server
        .store
        .list_dispatch_runs(None, Some(AGENT), 10)
        .await?;
    assert_eq!(runs.len(), 3);
    assert!(runs.iter().all(|r| r.state == DispatchRunState::Succeeded));
    Ok(())
}

/// Kim joins `penny` as a contributor through an invite, as a person does.
async fn join_kim(hub: &Hub) -> Result<RedeemedInvite> {
    join(hub, "kim").await
}

async fn join(hub: &Hub, handle: &str) -> Result<RedeemedInvite> {
    let store = &hub.server.store;
    let invite = store
        .create_invite(CreateInvite {
            project_slug: "penny".to_string(),
            role: MemberRole::Contributor,
            created_by: "zane".to_string(),
            expires_in_secs: None,
        })
        .await?;
    Ok(store
        .redeem_invite(RedeemInvite {
            code: invite.code,
            handle: handle.to_string(),
            display_name: None,
        })
        .await?)
}

#[tokio::test]
async fn a_teammate_past_their_daily_limit_is_held_not_dropped() -> Result<()> {
    let hub = hub().await?;
    let base = Laptop::new()?;
    let (_, opus) = hub.server.mint_token("opus-mac", AgentRole::Agent).await?;
    let kim = join_kim(&hub).await?;
    let (runner, mock) = runner_for(&hub, base.path(), "opus-mac", &hub.owner, &opus, 4)?;
    runner.run(ONCE).await?;

    let limit = hub
        .server
        .url(&format!("/api/members/{}/daily-turn-limit", kim.member.id));
    let set = async |token: &str| {
        hub.server
            .client
            .put(&limit)
            .bearer_auth(token)
            .json(&json!({ "limit": 1 }))
            .send()
            .await
    };
    assert_eq!(
        set(&kim.token.plaintext).await?.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(set(&hub.owner).await?.status(), StatusCode::OK);

    for _ in 0..2 {
        hub.post(&kim.token.plaintext, "penny", "general", "@opus-mac hello")
            .await?;
        runner.run(ONCE).await?;
    }
    assert_eq!(mock.recorded_calls().len(), 1);

    let cleared = hub
        .server
        .client
        .delete(&limit)
        .bearer_auth(&hub.owner)
        .send()
        .await?;
    assert_eq!(cleared.status(), StatusCode::OK);
    runner.run(ONCE).await?;
    assert_eq!(mock.recorded_calls().len(), 2);
    Ok(())
}

#[tokio::test]
async fn a_teammates_sign_in_counts_as_a_person_to_the_owners_runner() -> Result<()> {
    let hub = hub().await?;
    let base = Laptop::new()?;
    let store = &hub.server.store;
    let (_, opus) = hub.server.mint_token("opus-mac", AgentRole::Agent).await?;
    let kim = join_kim(&hub).await?;
    let kims_agent = store
        .create_member_token(
            &kim.member.id,
            CreateToken {
                name: "kim-bot".to_string(),
                agent_id: "kim-bot".to_string(),
                role: AgentRole::Agent,
                model: None,
            },
        )
        .await?;
    // One agent turn in a row trips the cap, so only messages counted as human keep getting through.
    let (runner, mock) = runner_for(&hub, base.path(), "opus-mac", &hub.owner, &opus, 1)?;
    runner.run(ONCE).await?;

    let ask = "@opus-mac fix the typo";
    let profiles = || -> Vec<PermissionProfile> {
        mock.recorded_calls()
            .iter()
            .map(|call| call.permission_profile)
            .collect()
    };
    let (talk, work) = (
        PermissionProfile::ReadReviewReply,
        PermissionProfile::WorktreeEdit,
    );
    for _ in 0..2 {
        hub.post(&kim.token.plaintext, "penny", "general", ask)
            .await?;
        runner.run(ONCE).await?;
    }
    assert_eq!(profiles(), [talk, talk], "no grant yet");

    store.set_delegation_grant(&kim.member.id, "penny").await?;
    hub.post(&kim.token.plaintext, "penny", "general", ask)
        .await?;
    runner.run(ONCE).await?;
    assert_eq!(profiles(), [talk, talk, work]);

    // Kim's agent is not Kim: it can't start edits here, and the bounce cap stops it.
    for _ in 0..2 {
        hub.post(&kims_agent.plaintext, "penny", "general", ask)
            .await?;
        runner.run(ONCE).await?;
    }
    assert_eq!(profiles(), [talk, talk, work, talk]);

    for (token, expected) in [
        (&hub.owner, json!(["kim"])),
        (&kim.token.plaintext, json!([])),
    ] {
        let status = hub
            .server
            .client
            .get(hub.server.url("/api/dispatch/status"))
            .bearer_auth(token)
            .send()
            .await?;
        let status: Value = status.json().await?;
        assert_eq!(status["teammates"], expected);
    }

    store.revoke_member(&kim.member.id).await?;
    let none: [&str; 0] = [];
    assert_eq!(store.list_member_sign_in_handles().await?, none);
    Ok(())
}

#[tokio::test]
async fn the_hub_owner_can_only_talk_to_a_collaborators_agent() -> Result<()> {
    let hub = hub().await?;
    let base = Laptop::new()?;
    let (runner, mock) = sams_runner(&hub, base.path(), 4)?;
    runner.run(ONCE).await?;

    hub.post(&hub.owner, "penny", "general", "@sam-claude fix the typo")
        .await?;
    runner.run(ONCE).await?;

    let calls = mock.recorded_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].permission_profile,
        PermissionProfile::ReadReviewReply
    );
    Ok(())
}

#[tokio::test]
#[allow(clippy::too_many_lines)] // One agent, lent and taken back.
async fn a_collaborator_lets_the_owner_and_a_teammate_hand_their_agent_work() -> Result<()> {
    let hub = hub().await?;
    let base = Laptop::new()?;
    let kim = join_kim(&hub).await?;
    let lee = join(&hub, "lee").await?;
    let bot = hub
        .server
        .store
        .create_member_token(
            &kim.member.id,
            CreateToken {
                name: "kim-bot".to_string(),
                agent_id: "kim-bot".to_string(),
                role: AgentRole::Agent,
                model: None,
            },
        )
        .await?
        .plaintext;
    // One agent turn in a row trips the cap, so only messages counted as human keep getting through.
    let (runner, mock) = runner_for(&hub, base.path(), "kim-bot", &bot, &bot, 1)?;
    runner.run(ONCE).await?;

    let grant = async |method: Method, token: &str, grantee: &str| -> Result<StatusCode> {
        let path = format!("/api/me/work-grants/penny/{grantee}");
        let response = hub
            .server
            .client
            .request(method, hub.server.url(&path))
            .bearer_auth(token)
            .send()
            .await?;
        Ok(response.status())
    };
    let ask = async |token: &str| -> Result<PermissionProfile> {
        let before = mock.recorded_calls().len();
        hub.post(token, "penny", "general", "@kim-bot fix the typo")
            .await?;
        runner.run(ONCE).await?;
        let calls = mock.recorded_calls();
        ensure!(calls.len() == before + 1, "expected one turn");
        Ok(calls[before].permission_profile)
    };
    let (talk, work) = (
        PermissionProfile::ReadReviewReply,
        PermissionProfile::WorktreeEdit,
    );
    let signed_in = kim.token.plaintext.as_str();

    // Kim's agent cannot widen who may use it, and the hub owner cannot do it for Kim.
    assert_eq!(
        grant(Method::PUT, &bot, "owner").await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        grant(Method::PUT, &hub.owner, "owner").await?,
        StatusCode::BAD_REQUEST
    );

    assert_eq!(ask(&hub.owner).await?, talk, "no grant yet");
    assert_eq!(
        grant(Method::PUT, signed_in, "owner").await?,
        StatusCode::OK
    );
    assert_eq!(ask(&hub.owner).await?, work);

    assert_eq!(ask(&lee.token.plaintext).await?, talk, "no grant yet");
    assert_eq!(
        grant(Method::PUT, signed_in, &lee.member.id).await?,
        StatusCode::OK
    );
    // Twice, because a teammate with a grant counts as a person.
    assert_eq!(ask(&lee.token.plaintext).await?, work);
    assert_eq!(ask(&lee.token.plaintext).await?, work);

    let get = async |path: &str, token: &str| -> Result<Value> {
        let response = hub
            .server
            .client
            .get(hub.server.url(path))
            .bearer_auth(token)
            .send()
            .await?;
        Ok(response.error_for_status()?.json().await?)
    };
    assert_eq!(
        get("/api/me/work-grants", signed_in).await?,
        json!([{
            "project_slug": "penny",
            "people": [
                { "id": "owner", "display_name": null, "allowed": true },
                // Sam was added without an invite, so is listed but not allowed.
                { "id": hub_sam_id(&hub).await?, "display_name": "Sam Doe", "allowed": false },
                { "id": lee.member.id, "display_name": "lee", "allowed": true },
            ],
        }])
    );
    assert_eq!(
        get("/api/dispatch/status", &bot).await?["teammates"],
        json!(["lee"])
    );

    assert_eq!(
        grant(Method::DELETE, signed_in, &lee.member.id).await?,
        StatusCode::OK
    );
    assert_eq!(ask(&lee.token.plaintext).await?, talk);
    assert_eq!(
        grant(Method::DELETE, signed_in, &lee.member.id).await?,
        StatusCode::NOT_FOUND
    );
    Ok(())
}

#[tokio::test]
async fn a_dispatched_session_cannot_reach_a_members_work_grants() -> Result<()> {
    let hub = hub().await?;
    let kim = join_kim(&hub).await?;
    let signed_in = kim.token.plaintext.as_str();
    // An agent under Kim's own handle, so that only the token differs.
    let agent = hub
        .server
        .store
        .create_member_token(
            &kim.member.id,
            CreateToken {
                name: "kim agent".to_string(),
                agent_id: "kim".to_string(),
                role: AgentRole::Agent,
                model: None,
            },
        )
        .await?
        .plaintext;

    let grant = async |token: &str, dispatched: bool| -> Result<StatusCode> {
        let mut request = hub
            .server
            .client
            .put(hub.server.url("/api/me/work-grants/penny/owner"))
            .bearer_auth(token);
        if dispatched {
            request = request.header(DISPATCHED_SESSION_HEADER, "1");
        }
        Ok(request.send().await?.status())
    };
    assert_eq!(grant(&agent, false).await?, StatusCode::FORBIDDEN);
    assert_eq!(grant(signed_in, true).await?, StatusCode::FORBIDDEN);
    assert_eq!(grant(signed_in, false).await?, StatusCode::OK);

    // No runner can start a session on the sign-in token.
    let seq = hub
        .post(signed_in, "penny", "general", "@kim hello")
        .await?;
    let claim = async |token: &str| -> Result<StatusCode> {
        let body = json!({
            "agent_id": "kim", "project_slug": "penny", "scope_key": "channel:general",
            "reply_channel": "general", "runtime": "mock", "trigger_seq": seq,
            "trigger_source": "web", "trigger_author_id": "kim", "worker_id": "kims-laptop",
        });
        let response = hub
            .server
            .post_json("/api/dispatch/claim", Some(token), body)
            .await?;
        Ok(response.status())
    };
    assert_eq!(claim(signed_in).await?, StatusCode::FORBIDDEN);
    assert_eq!(claim(&agent).await?, StatusCode::OK);
    Ok(())
}

/// The ID of the member [`hub`] starts with.
async fn hub_sam_id(hub: &Hub) -> Result<String> {
    let members = hub.server.store.list_members().await?;
    let sam = members.iter().find(|m| m.display_name == "Sam Doe");
    Ok(sam.context("Sam")?.id.clone())
}

#[tokio::test]
async fn a_collaborators_runner_keeps_its_own_place_and_catches_up() -> Result<()> {
    let hub = hub().await?;
    let base = Laptop::new()?;
    hub.server.store.set_dispatch_cursor(1).await?;
    let (runner, mock) = sams_runner(&hub, base.path(), 4)?;
    runner.run(ONCE).await?;

    // Sent while the laptop is shut.
    hub.post(&hub.sam, "penny", "general", "@sam-claude are you there?")
        .await?;
    let (restarted, later) = sams_runner(&hub, base.path(), 4)?;
    restarted.run(ONCE).await?;

    assert!(mock.recorded_calls().is_empty());
    assert_eq!(later.recorded_calls().len(), 1);
    let owners = hub.server.store.get_dispatch_control().await?;
    assert_eq!(owners.cursor_seq, Some(1), "the owner's cursor moved");
    Ok(())
}

#[tokio::test]
async fn restarting_one_runner_leaves_the_other_runners_turns_alone() -> Result<()> {
    let hub = hub().await?;
    let (owner_run, _) = hub.owner_run("penny").await?;
    let claim: Value = hub
        .server
        .post_json(
            "/api/dispatch/claim",
            Some(&hub.agent),
            json!({
                "agent_id": AGENT, "project_slug": "penny", "scope_key": "channel:general",
                "reply_channel": "general", "runtime": "mock", "trigger_seq": 0,
                "trigger_source": "web", "trigger_author_id": "sam", "worker_id": "sams-last-process",
            }),
        )
        .await?
        .json()
        .await?;
    let members_run = claim["run"]["id"].as_str().context("member run")?;

    // The owner's hub restarts.
    hub.server
        .post_expect_json(
            "/api/dispatch/runs/retire-stale",
            Some(&hub.owner),
            json!({ "exclude_worker_id": "new-hub-process" }),
            StatusCode::OK,
        )
        .await?;

    let state = async |id: &str| -> Result<DispatchRunState> {
        let run = hub.server.store.get_dispatch_run(id).await?;
        Ok(run.context("run")?.state)
    };
    assert_eq!(state(&owner_run).await?, DispatchRunState::Retired);
    assert_eq!(state(members_run).await?, DispatchRunState::Claimed);

    // The member's restart retires only their own.
    let (owner_run, _) = hub.owner_run("secret").await?;
    let laptop = Laptop::new()?;
    let (runner, _) = sams_runner(&hub, laptop.path(), 4)?;
    runner.run(ONCE).await?;
    assert_eq!(state(&owner_run).await?, DispatchRunState::Claimed);
    assert_eq!(state(members_run).await?, DispatchRunState::Retired);
    Ok(())
}

/// A claim by Sam's agent in `penny`, with `overrides` laid over an otherwise valid body.
fn sams_claim(overrides: Value) -> Value {
    let mut body = json!({
        "agent_id": AGENT, "project_slug": "penny", "scope_key": "channel:general",
        "reply_channel": "general", "runtime": "mock", "trigger_seq": 0,
        "trigger_source": "web", "trigger_author_id": "sam", "worker_id": "w",
    });
    if let (Some(body), Value::Object(overrides)) = (body.as_object_mut(), overrides) {
        body.extend(overrides);
    }
    body
}

#[tokio::test]
async fn a_claim_cannot_probe_messages_in_another_project() -> Result<()> {
    let hub = hub().await?;
    let secret = hub.post(&hub.owner, "secret", "general", "hidden").await?;
    let own = hub.post(&hub.sam, "penny", "general", "mine").await?;

    // Another project's message and one that doesn't exist answer the same way.
    for body in [
        json!({ "trigger_seq": secret }),
        json!({ "trigger_seq": secret + 1000 }),
        json!({ "trigger_seq": own, "coalesced_seqs": [secret] }),
        json!({ "coalesced_seqs": [secret] }),
    ] {
        let status = hub
            .status_of(
                Method::POST,
                "/api/dispatch/claim",
                sams_claim(body.clone()),
            )
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    }
    Ok(())
}

#[tokio::test]
async fn a_claim_takes_its_trigger_author_from_the_hub() -> Result<()> {
    let hub = hub().await?;
    for body in [
        json!({ "trigger_author_id": "someone-else" }),
        json!({ "trigger_author_role": "admin" }),
    ] {
        let status = hub
            .status_of(
                Method::POST,
                "/api/dispatch/claim",
                sams_claim(body.clone()),
            )
            .await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    }

    let seq = hub.post(&hub.sam, "penny", "general", "mine").await?;
    let claim: Value = hub
        .server
        .post_json(
            "/api/dispatch/claim",
            Some(&hub.agent),
            sams_claim(json!({
                "trigger_seq": seq,
                "trigger_author_id": "someone-else",
                "trigger_author_role": "admin",
                "trigger_source": "mcp",
            })),
        )
        .await?
        .json()
        .await?;
    assert_eq!(claim["run"]["trigger_author_id"], "sam", "{claim}");
    assert_eq!(claim["run"]["trigger_author_role"], "agent");
    assert_eq!(claim["run"]["trigger_source"], "web");
    Ok(())
}

#[tokio::test]
async fn a_collaborator_does_not_see_the_owners_verification_settings() -> Result<()> {
    let hub = hub().await?;
    let patch: ProjectDispatchSettingsPatch = serde_json::from_value(json!({
        "auto_merge": true,
        "verify_suites": [{
            "name": "rust",
            "command": ["cargo", "test"],
            "env": { "DEPLOY_KEY": "owner-only-value" },
        }],
        "task_sync": { "command": ["export"], "env": { "TRACKER_KEY": "owner-only-value" } },
        "model_overrides": {
            "opus-mac": { "default": { "model": "owner-model" } },
            AGENT: { "default": { "model": "sams-model" } },
        },
    }))?;
    hub.server
        .store
        .patch_project_dispatch_settings("penny", patch, "zane")
        .await?;

    let status = hub
        .server
        .get_json("/api/dispatch/status", Some(&hub.agent))
        .await?;
    let settings = &status["project_settings"][0];
    assert_eq!(settings["project_slug"], "penny", "{status}");
    for field in [
        "auto_merge",
        "verify_suites",
        "task_sync",
        "updated_at",
        "updated_by",
    ] {
        assert_eq!(settings[field], Value::Null, "{field}");
    }
    assert_eq!(
        settings["model_overrides"][AGENT]["default"]["model"],
        "sams-model"
    );
    let shown = status.to_string();
    assert!(!shown.contains("owner-only-value"), "{shown}");
    assert!(!shown.contains("owner-model"), "{shown}");
    assert_eq!(status["control"]["updated_by"], Value::Null);
    Ok(())
}

#[tokio::test]
async fn a_collaborators_dispatcher_reaches_only_their_own_agents() -> Result<()> {
    let hub = hub().await?;
    let (run, route) = hub.owner_run("penny").await?;

    let status = hub
        .server
        .get_json("/api/dispatch/status", Some(&hub.agent))
        .await?;
    assert_eq!(status["routes"], json!([]));
    assert_eq!(status["recent_runs"], json!([]));
    assert!(!status.to_string().contains("/Users/owner/checkout"));
    assert_eq!(
        hub.server
            .store
            .list_session_routes(DispatchRouteFilter::default())
            .await?
            .len(),
        1
    );

    let claim = |agent: &str, project: &str| {
        json!({
            "agent_id": agent, "project_slug": project, "scope_key": "channel:x",
            "reply_channel": "x", "runtime": "mock", "trigger_seq": 0,
            "trigger_source": "web", "trigger_author_id": "sam", "worker_id": "w",
        })
    };
    for (method, path, body) in [
        (
            Method::POST,
            "/api/dispatch/claim".to_string(),
            claim("opus-mac", "penny"),
        ),
        (
            Method::POST,
            "/api/dispatch/claim".to_string(),
            claim(AGENT, "secret"),
        ),
        (
            Method::POST,
            format!("/api/dispatch/runs/{run}/complete"),
            json!({ "run_state": "succeeded", "session_state": "idle" }),
        ),
        (
            Method::PATCH,
            format!("/api/dispatch/runs/{run}/workspace"),
            json!({ "cwd": "/tmp/x", "permission_profile": "read_review_reply" }),
        ),
        (
            Method::POST,
            format!("/api/dispatch/runs/{run}/events"),
            json!({ "events": [] }),
        ),
        (
            Method::POST,
            format!("/api/dispatch/routes/{route}/state"),
            json!({ "state": "idle" }),
        ),
        (
            Method::GET,
            "/api/dispatch/daily-count?agent_id=opus-mac&since=2000".to_string(),
            Value::Null,
        ),
        (Method::GET, "/api/dispatch/config".to_string(), Value::Null),
    ] {
        let status = hub.status_of(method.clone(), &path, body).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
    }
    Ok(())
}
