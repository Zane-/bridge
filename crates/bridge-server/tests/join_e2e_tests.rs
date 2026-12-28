//! Joining with an invite code, and a member's own tokens, end to end.

mod common;

use anyhow::Result;
use bridge_core::{AgentRole, UpsertProject};
use bridge_server::AuthConfig;
use common::TestServer;
use reqwest::StatusCode;
use serde_json::{Value, json};

async fn server_with_projects() -> Result<(TestServer, String)> {
    let server = TestServer::spawn(AuthConfig::fail_closed(), Vec::new()).await?;
    for slug in ["alpha", "beta"] {
        let project: UpsertProject =
            serde_json::from_value(json!({ "slug": slug, "name": slug.to_uppercase() }))?;
        server.store.upsert_project(project).await?;
    }
    let (_, owner) = server.mint_token("owner", AgentRole::Admin).await?;
    Ok((server, owner))
}

async fn invite(server: &TestServer, owner: &str, role: &str) -> Result<String> {
    let created = server
        .post_expect_json(
            "/api/projects/alpha/invites",
            Some(owner),
            json!({ "role": role }),
            StatusCode::CREATED,
        )
        .await?;
    Ok(created["code"].as_str().unwrap_or_default().to_string())
}

async fn join(server: &TestServer, code: &str, handle: &str) -> Result<String> {
    let joined = server
        .post_expect_json(
            "/api/invites/redeem",
            None,
            json!({ "code": code, "handle": handle }),
            StatusCode::CREATED,
        )
        .await?;
    Ok(joined["token"].as_str().unwrap_or_default().to_string())
}

#[tokio::test]
async fn a_code_lets_one_person_join_one_project_with_its_role() -> Result<()> {
    let (server, owner) = server_with_projects().await?;
    let code = invite(&server, &owner, "contributor").await?;

    let preview = server
        .post_expect_json(
            "/api/invites/preview",
            None,
            json!({ "code": code }),
            StatusCode::OK,
        )
        .await?;
    assert_eq!(preview["project_name"], "ALPHA");
    assert_eq!(preview["role"], "contributor");

    let joined = server
        .post_expect_json(
            "/api/invites/redeem",
            None,
            json!({ "code": code, "handle": "Sam", "display_name": "Sam @owner [x]" }),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(joined["handle"], "sam");
    assert_eq!(joined["project_slug"], "alpha");
    let token = joined["token"].as_str().unwrap_or_default();
    let sam = Some(token);

    // The role applies to the invite's project and no other.
    assert_eq!(
        server.get_status("/api/projects/alpha", sam).await?,
        StatusCode::OK
    );
    assert_eq!(
        server.get_status("/api/projects/beta", sam).await?,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        server.get_status("/api/members", sam).await?,
        StatusCode::FORBIDDEN
    );

    // The announcement cannot mention anyone through the chosen name.
    let messages = server
        .get_json("/api/messages?project=alpha&channel=general", Some(&owner))
        .await?;
    let messages = serde_json::to_string(&messages)?;
    assert!(messages.contains("Sam owner x"), "{messages}");
    assert!(!messages.contains("@owner"), "{messages}");

    // The code is spent.
    for path in ["/api/invites/preview", "/api/invites/redeem"] {
        assert_eq!(
            server
                .post_status(path, None, json!({ "code": code, "handle": "alex" }))
                .await?,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    let listed = server
        .get_json("/api/projects/alpha/invites", Some(&owner))
        .await?;
    assert!(listed[0]["redeemed_at"].is_string());
    assert_eq!(listed[0]["redeemed_member_id"], joined["member"]["id"]);
    Ok(())
}

#[tokio::test]
async fn a_refused_handle_leaves_the_invite_usable_and_adds_nobody() -> Result<()> {
    let (server, owner) = server_with_projects().await?;
    let code = invite(&server, &owner, "viewer").await?;

    for (handle, status) in [
        ("owner", StatusCode::CONFLICT),
        ("all", StatusCode::CONFLICT),
        ("sam smith", StatusCode::BAD_REQUEST),
        ("", StatusCode::BAD_REQUEST),
        (
            "a123456789012345678901234567890123",
            StatusCode::BAD_REQUEST,
        ),
    ] {
        assert_eq!(
            server
                .post_status(
                    "/api/invites/redeem",
                    None,
                    json!({ "code": code, "handle": handle })
                )
                .await?,
            status,
            "{handle}"
        );
    }
    assert_eq!(server.store.list_members().await?, Vec::new());
    join(&server, &code, "sam").await?;
    Ok(())
}

#[tokio::test]
async fn unusable_codes_are_refused_without_saying_which_handles_exist() -> Result<()> {
    let (server, owner) = server_with_projects().await?;
    let revoked = invite(&server, &owner, "viewer").await?;
    let listed = server
        .get_json("/api/projects/alpha/invites", Some(&owner))
        .await?;
    let id = listed[0]["id"].as_str().unwrap_or_default();
    server
        .delete_status(&format!("/api/invites/{id}"), Some(&owner))
        .await?;

    for code in [revoked.as_str(), "bri_nope", ""] {
        assert_eq!(
            server
                .post_status(
                    "/api/invites/redeem",
                    None,
                    json!({ "code": code, "handle": "owner" })
                )
                .await?,
            StatusCode::NOT_FOUND,
            "{code}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_name_cannot_take_over_mentions_of_someone_else() -> Result<()> {
    let (server, owner) = server_with_projects().await?;
    let code = invite(&server, &owner, "viewer").await?;
    let joined = server
        .post_expect_json(
            "/api/invites/redeem",
            None,
            json!({ "code": code, "handle": "sam", "display_name": "Owner" }),
            StatusCode::CREATED,
        )
        .await?;
    let sam = joined["token"].as_str();

    assert_eq!(
        server
            .post_status("/api/agents", sam, json!({ "display_name": "Owner" }))
            .await?,
        StatusCode::FORBIDDEN
    );
    server
        .post_expect_json("/api/agents", sam, json!({}), StatusCode::OK)
        .await?;
    let posted = server
        .post_expect_json(
            "/api/messages",
            Some(&owner),
            json!({ "project_slug": "alpha", "channel": "general", "body": "@owner" }),
            StatusCode::CREATED,
        )
        .await?;
    assert_eq!(posted["mentions"], json!(["owner"]));
    Ok(())
}

#[tokio::test]
async fn a_name_with_nothing_printable_is_announced_as_the_handle() -> Result<()> {
    let (server, owner) = server_with_projects().await?;
    let code = invite(&server, &owner, "viewer").await?;
    server
        .post_expect_json(
            "/api/invites/redeem",
            None,
            json!({ "code": code, "handle": "sam", "display_name": "@@ **" }),
            StatusCode::CREATED,
        )
        .await?;
    let messages = server
        .get_json("/api/messages?project=alpha&channel=general", Some(&owner))
        .await?;
    let messages = serde_json::to_string(&messages)?;
    assert!(messages.contains("**sam** joined as viewer"), "{messages}");
    Ok(())
}

#[tokio::test]
async fn members_connect_their_own_agents_and_revoke_only_their_own_tokens() -> Result<()> {
    let (server, owner) = server_with_projects().await?;
    let sam = join(
        &server,
        &invite(&server, &owner, "contributor").await?,
        "sam",
    )
    .await?;
    let alex = join(&server, &invite(&server, &owner, "viewer").await?, "alex").await?;
    let (sam, alex, owner) = (
        Some(sam.as_str()),
        Some(alex.as_str()),
        Some(owner.as_str()),
    );

    let created = server
        .post_expect_json(
            "/api/me/agents",
            sam,
            json!({ "handle": "sam-claude", "model": "claude-test" }),
            StatusCode::CREATED,
        )
        .await?;
    let agent = created["token"].as_str().unwrap_or_default();
    let id = created["record"]["id"].as_str().unwrap_or_default();
    assert_eq!(created["record"]["agent_id"], "sam-claude");
    assert_eq!(
        server.get_status("/api/projects/beta", Some(agent)).await?,
        StatusCode::FORBIDDEN
    );

    let me = server.get_json("/api/me", sam).await?;
    // Names the token in use, so the app can offer to revoke every other one.
    assert_eq!(me["current_token_id"], me["member"]["tokens"][0]["id"]);
    assert_eq!(
        server.get_json("/api/me", Some(agent)).await?["current_token_id"],
        created["record"]["id"]
    );
    let handles: Vec<&Value> = me["member"]["tokens"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|token| &token["agent_id"])
        .collect();
    assert_eq!(handles, [&json!("sam"), &json!("sam-claude")]);
    assert!(!me.to_string().contains(agent));
    assert_eq!(
        server.get_json("/api/me", owner).await?["member"],
        Value::Null
    );

    // Another member's token reads as missing, and the owner manages tokens elsewhere.
    let path = format!("/api/me/agents/{id}");
    assert_eq!(
        server.delete_status(&path, alex).await?,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        server.delete_status(&path, owner).await?,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(server.delete_status(&path, sam).await?, StatusCode::OK);
    assert_eq!(
        server.get_status("/api/me", Some(agent)).await?,
        StatusCode::UNAUTHORIZED
    );
    Ok(())
}
