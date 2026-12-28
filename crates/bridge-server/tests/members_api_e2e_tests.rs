//! The hub admin's invite and member routes, end to end.

mod common;

use anyhow::Result;
use bridge_core::{AgentRole, CreateToken, MemberRole, ProjectInvite, UpsertProject};
use bridge_server::AuthConfig;
use common::TestServer;
use reqwest::StatusCode;
use serde_json::json;

async fn server_with_project() -> Result<TestServer> {
    let server = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    let project: UpsertProject = serde_json::from_value(json!({ "slug": "alpha", "name": "A" }))?;
    server.store.upsert_project(project).await?;
    Ok(server)
}

#[tokio::test]
async fn invites_are_created_listed_and_revoked_without_exposing_the_code() -> Result<()> {
    let server = server_with_project().await?;
    let (_, owner) = server.mint_token("owner", AgentRole::Admin).await?;
    let owner = Some(owner.as_str());

    let created = server
        .post_expect_json(
            "/api/projects/alpha/invites",
            owner,
            json!({ "role": "viewer", "expires_in_secs": 3600 }),
            StatusCode::CREATED,
        )
        .await?;
    let code = created["code"].as_str().unwrap_or_default().to_string();
    assert!(code.starts_with("bri_"));
    assert_eq!(created["invite"]["role"], "viewer");
    assert_eq!(created["invite"]["created_by"], "owner");

    let listed = server
        .get_json("/api/projects/alpha/invites", owner)
        .await?;
    assert_eq!(listed, json!([created["invite"]]));
    assert!(!listed.to_string().contains(&code));
    // The code cannot be used to sign in.
    assert_eq!(
        server.get_status("/api/projects", Some(&code)).await?,
        StatusCode::UNAUTHORIZED
    );

    let id = created["invite"]["id"].as_str().unwrap_or_default();
    let path = format!("/api/invites/{id}");
    assert_eq!(server.delete_status(&path, owner).await?, StatusCode::OK);
    assert!(server.store.find_active_invite(&code).await?.is_none());

    assert_eq!(
        server
            .get_status("/api/projects/missing/invites", owner)
            .await?,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        server
            .post_status(
                "/api/projects/alpha/invites",
                owner,
                json!({ "role": "viewer", "expires_in_secs": 1 }),
            )
            .await?,
        StatusCode::BAD_REQUEST
    );
    Ok(())
}

#[tokio::test]
async fn the_admin_lists_members_changes_roles_and_revokes_access() -> Result<()> {
    let server = server_with_project().await?;
    let (_, owner_token) = server.mint_token("owner", AgentRole::Admin).await?;
    let owner = Some(owner_token.as_str());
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
    let membership = format!("/api/projects/alpha/members/{}", sam.id);

    assert_eq!(
        server.get_json("/api/members?project=alpha", owner).await?,
        json!([])
    );
    let set = server
        .client
        .put(server.url(&membership))
        .bearer_auth(&owner_token)
        .json(&json!({ "role": "contributor" }))
        .send()
        .await?;
    assert_eq!(set.status(), StatusCode::OK);

    let members = server.get_json("/api/members?project=alpha", owner).await?;
    assert_eq!(members[0]["display_name"], "Sam");
    assert_eq!(members[0]["agent_ids"], json!(["sam"]));
    assert_eq!(members[0]["projects"][0]["role"], "contributor");

    assert_eq!(
        server.delete_status(&membership, owner).await?,
        StatusCode::OK
    );
    assert_eq!(
        server.delete_status(&membership, owner).await?,
        StatusCode::NOT_FOUND
    );

    server
        .store
        .set_project_membership(&sam.id, "alpha", MemberRole::Viewer)
        .await?;
    assert_eq!(
        server
            .delete_status(&format!("/api/members/{}", sam.id), owner)
            .await?,
        StatusCode::OK
    );
    let members = server.get_json("/api/members", owner).await?;
    assert!(members[0]["revoked_at"].is_string());
    assert_eq!(members[0]["agent_ids"], json!([]));
    assert_eq!(members[0]["projects"], json!([]));
    Ok(())
}

#[tokio::test]
async fn only_the_hub_admin_may_grant_work_on_the_owners_agents() -> Result<()> {
    let server = server_with_project().await?;
    let (_, owner_token) = server.mint_token("owner", AgentRole::Admin).await?;
    let (_, agent_token) = server.mint_token("owner-bot", AgentRole::Agent).await?;
    let owner = Some(owner_token.as_str());
    let sam = server.store.create_member("Sam").await?;
    server
        .store
        .set_project_membership(&sam.id, "alpha", MemberRole::Admin)
        .await?;
    let sams = server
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
        .await?
        .plaintext;
    let list = "/api/projects/alpha/delegation";
    let grant = format!("{list}/{}", sam.id);

    // Neither the owner's agent nor a project Admin can grant it.
    for token in [&agent_token, &sams] {
        let refused = server
            .client
            .put(server.url(&grant))
            .bearer_auth(token)
            .send()
            .await?;
        assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    }

    let set = server
        .client
        .put(server.url(&grant))
        .bearer_auth(&owner_token)
        .send()
        .await?;
    assert_eq!(set.status(), StatusCode::OK);
    let grants = server.get_json(list, owner).await?;
    assert_eq!(grants[0]["member_id"], json!(sam.id));

    assert_eq!(server.delete_status(&grant, owner).await?, StatusCode::OK);
    assert_eq!(
        server.delete_status(&grant, owner).await?,
        StatusCode::NOT_FOUND
    );
    assert_eq!(server.get_json(list, owner).await?, json!([]));

    let missing = server
        .client
        .put(server.url(&format!("/api/projects/nope/delegation/{}", sam.id)))
        .bearer_auth(&owner_token)
        .send()
        .await?;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    Ok(())
}

#[tokio::test]
async fn only_the_hub_admin_may_manage_invites_and_members() -> Result<()> {
    let server = server_with_project().await?;
    let (_, agent_token) = server.mint_token("owner-bot", AgentRole::Agent).await?;
    let agent = Some(agent_token.as_str());

    for path in ["/api/projects/alpha/invites", "/api/members"] {
        assert_eq!(server.get_status(path, agent).await?, StatusCode::FORBIDDEN);
    }
    assert_eq!(
        server
            .post_status(
                "/api/projects/alpha/invites",
                agent,
                json!({ "role": "admin" }),
            )
            .await?,
        StatusCode::FORBIDDEN
    );
    for path in [
        "/api/invites/x",
        "/api/members/x",
        "/api/projects/alpha/members/x",
    ] {
        assert_eq!(
            server.delete_status(path, agent).await?,
            StatusCode::FORBIDDEN
        );
    }
    let set = server
        .client
        .put(server.url("/api/projects/alpha/members/x"))
        .bearer_auth(&agent_token)
        .json(&json!({ "role": "admin" }))
        .send()
        .await?;
    assert_eq!(set.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        server.store.list_invites("alpha").await?,
        Vec::<ProjectInvite>::new()
    );
    Ok(())
}
