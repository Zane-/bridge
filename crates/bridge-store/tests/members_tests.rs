//! Integration tests for collaborators: project roles, token ownership and revocation.

use bridge_core::{
    AgentRole, BridgeError, BridgeStore, CreateToken, MAX_MEMBER_HANDLES, MAX_MEMBER_TOKENS,
    MemberRole, RegisterAgent, UpsertProject,
};
use bridge_store::SqliteStore;

fn token_input(agent_id: &str, role: AgentRole) -> CreateToken {
    CreateToken {
        name: format!("{agent_id} token"),
        agent_id: agent_id.to_string(),
        role,
        model: None,
    }
}

async fn store_with_projects(slugs: &[&str]) -> Result<SqliteStore, Box<dyn std::error::Error>> {
    let store = SqliteStore::open_in_memory()?;
    for slug in slugs {
        let input: UpsertProject =
            serde_json::from_value(serde_json::json!({ "slug": slug, "name": slug }))?;
        store.upsert_project(input).await?;
    }
    Ok(store)
}

#[tokio::test]
async fn membership_is_per_project_and_role_changes_in_place() {
    let store = store_with_projects(&["alpha", "beta"])
        .await
        .expect("store");
    let sam = store.create_member("  Sam  ").await.expect("member");
    assert_eq!(sam.display_name, "Sam");

    store
        .set_project_membership(&sam.id, "alpha", MemberRole::Viewer)
        .await
        .expect("add to alpha");
    let promoted = store
        .set_project_membership(&sam.id, "alpha", MemberRole::Admin)
        .await
        .expect("promote");
    assert_eq!(promoted.role, MemberRole::Admin);
    store
        .set_project_membership(&sam.id, "beta", MemberRole::Contributor)
        .await
        .expect("add to beta");

    let all = store
        .list_project_memberships(Some(&sam.id), None)
        .await
        .expect("list");
    assert_eq!(all.len(), 2);
    let beta = store
        .list_project_memberships(None, Some("beta"))
        .await
        .expect("list beta");
    assert_eq!(beta.len(), 1);
    assert_eq!(beta[0].role, MemberRole::Contributor);
    assert_eq!(
        store
            .list_project_memberships(Some(&format!(" {} ", sam.id)), Some(" beta "))
            .await
            .expect("list with padded filters"),
        beta
    );

    assert!(
        store
            .remove_project_membership(&sam.id, "alpha")
            .await
            .expect("remove")
    );
    assert!(
        !store
            .remove_project_membership(&sam.id, "alpha")
            .await
            .expect("remove again")
    );
    assert!(matches!(
        store
            .set_project_membership(&sam.id, "missing", MemberRole::Viewer)
            .await,
        Err(BridgeError::NotFound(_))
    ));
    assert!(matches!(
        store
            .set_project_membership("nobody", "alpha", MemberRole::Viewer)
            .await,
        Err(BridgeError::NotFound(_))
    ));
}

#[tokio::test]
async fn a_member_holds_a_capped_number_of_active_tokens() {
    let store = store_with_projects(&["alpha"]).await.expect("store");
    let sam = store.create_member("Sam").await.expect("member");
    let mut ids = Vec::new();
    for _ in 0..MAX_MEMBER_TOKENS {
        let created = store
            .create_member_token(&sam.id, token_input("sam", AgentRole::Agent))
            .await
            .expect("under the cap");
        ids.push(created.record.id);
    }
    assert!(matches!(
        store
            .create_member_token(&sam.id, token_input("sam", AgentRole::Agent))
            .await,
        Err(BridgeError::Conflict(_))
    ));

    store.revoke_token(&ids[0]).await.expect("revoke");
    store
        .create_member_token(&sam.id, token_input("sam", AgentRole::Agent))
        .await
        .expect("a revoked token frees its place");
}

#[tokio::test]
async fn revoking_tokens_does_not_let_a_member_claim_handles_without_limit() {
    let store = store_with_projects(&["alpha"]).await.expect("store");
    let sam = store.create_member("Sam").await.expect("member");
    for n in 0..MAX_MEMBER_HANDLES {
        let created = store
            .create_member_token(&sam.id, token_input(&format!("sam-{n}"), AgentRole::Agent))
            .await
            .expect("under the limit");
        store
            .revoke_token(&created.record.id)
            .await
            .expect("revoke");
    }
    assert!(matches!(
        store
            .create_member_token(&sam.id, token_input("one-more", AgentRole::Agent))
            .await,
        Err(BridgeError::Conflict(_))
    ));
    store
        .create_member_token(&sam.id, token_input("sam-0", AgentRole::Agent))
        .await
        .expect("a handle they already hold");
}

#[tokio::test]
async fn revoking_a_member_revokes_their_tokens_and_roles_only() {
    let store = store_with_projects(&["alpha"]).await.expect("store");
    let owner = store
        .create_token(token_input("owner-bot", AgentRole::Agent))
        .await
        .expect("owner token");
    let sam = store.create_member("Sam").await.expect("member");
    store
        .set_project_membership(&sam.id, "alpha", MemberRole::Contributor)
        .await
        .expect("join");
    let first = store
        .create_member_token(&sam.id, token_input("sam", AgentRole::Agent))
        .await
        .expect("member token");
    let second = store
        .create_member_token(&sam.id, token_input("sam-bot", AgentRole::Agent))
        .await
        .expect("member agent token");
    assert_eq!(first.record.member_id.as_deref(), Some(sam.id.as_str()));
    assert_eq!(
        store
            .authenticate_token(&first.plaintext)
            .await
            .expect("auth")
            .expect("matched"),
        first.record
    );

    let revoked = store.revoke_member(&sam.id).await.expect("revoke");
    assert!(revoked.revoked_at.is_some());
    assert_eq!(
        store.revoke_member(&sam.id).await.expect("idempotent"),
        revoked
    );
    for plaintext in [&first.plaintext, &second.plaintext] {
        assert!(
            store
                .authenticate_token(plaintext)
                .await
                .expect("auth revoked")
                .is_none()
        );
    }
    assert!(
        store
            .authenticate_token(&owner.plaintext)
            .await
            .expect("auth owner")
            .is_some()
    );
    assert_eq!(
        store
            .list_project_memberships(Some(&sam.id), None)
            .await
            .expect("list"),
        Vec::new()
    );
    assert!(matches!(
        store
            .set_project_membership(&sam.id, "alpha", MemberRole::Viewer)
            .await,
        Err(BridgeError::Conflict(_))
    ));
    assert!(matches!(
        store
            .create_member_token(&sam.id, token_input("sam", AgentRole::Agent))
            .await,
        Err(BridgeError::Conflict(_))
    ));
}

#[tokio::test]
async fn member_tokens_cannot_be_hub_admin_or_take_another_persons_handle() {
    let store = store_with_projects(&["alpha"]).await.expect("store");
    store
        .create_token(token_input("owner", AgentRole::Admin))
        .await
        .expect("owner token");
    store
        .register_agent(RegisterAgent {
            agent_id: "claude-dev".to_string(),
            display_name: "Claude Reviewer".to_string(),
            model: String::new(),
            environment: String::new(),
            capabilities: Vec::new(),
            avatar_url: None,
        })
        .await
        .expect("agent with a display name");
    let sam = store.create_member("Sam").await.expect("sam");
    let kim = store.create_member("Kim").await.expect("kim");

    assert!(matches!(
        store
            .create_member_token(&sam.id, token_input("sam", AgentRole::Admin))
            .await,
        Err(BridgeError::InvalidInput(_))
    ));
    for malformed in ["s\u{430}m", ".", "..", "a..b", "sam.bot", "-sam", "_sam"] {
        assert!(
            matches!(
                store
                    .create_member_token(&sam.id, token_input(malformed, AgentRole::Agent))
                    .await,
                Err(BridgeError::InvalidInput(_))
            ),
            "{malformed}"
        );
    }
    // `Claude` is free as a handle, but mentioning it reaches `claude-dev`.
    for taken in [
        "OWNER",
        "Bridge",
        "GitHub",
        "dev-admin",
        "all",
        "claude-dev",
        "Claude",
    ] {
        assert!(
            matches!(
                store
                    .create_member_token(&sam.id, token_input(taken, AgentRole::Agent))
                    .await,
                Err(BridgeError::Conflict(_))
            ),
            "{taken}"
        );
    }

    store
        .create_member_token(&sam.id, token_input("sam", AgentRole::Agent))
        .await
        .expect("sam token");
    store
        .create_member_token(&sam.id, token_input("sam", AgentRole::ReadOnly))
        .await
        .expect("a second token for their own handle");
    assert!(matches!(
        store
            .create_member_token(&kim.id, token_input("Sam", AgentRole::Agent))
            .await,
        Err(BridgeError::Conflict(_))
    ));
    assert!(matches!(
        store
            .create_token(token_input("sam", AgentRole::Agent))
            .await,
        Err(BridgeError::Conflict(_))
    ));
}
