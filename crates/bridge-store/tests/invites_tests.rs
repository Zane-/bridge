//! Integration tests for project invites.

use bridge_core::{
    BridgeError, BridgeStore, CreateInvite, DEFAULT_INVITE_TTL_SECS, INVITE_PREFIX,
    MAX_INVITE_TTL_SECS, MIN_INVITE_TTL_SECS, MemberRole, UpsertProject, parse_timestamp,
};
use bridge_store::SqliteStore;

type TestResult = Result<(), Box<dyn std::error::Error>>;

async fn store_with_project() -> Result<SqliteStore, Box<dyn std::error::Error>> {
    let store = SqliteStore::open_in_memory()?;
    let input: UpsertProject =
        serde_json::from_value(serde_json::json!({ "slug": "alpha", "name": "alpha" }))?;
    store.upsert_project(input).await?;
    Ok(store)
}

fn invite(slug: &str, expires_in_secs: Option<u64>) -> CreateInvite {
    CreateInvite {
        project_slug: slug.to_string(),
        role: MemberRole::Contributor,
        created_by: "owner".to_string(),
        expires_in_secs,
    }
}

#[tokio::test]
async fn a_code_finds_its_invite_until_it_is_revoked() -> TestResult {
    let store = store_with_project().await?;
    let created = store.create_invite(invite("alpha", None)).await?;

    assert!(created.code.starts_with(INVITE_PREFIX));
    assert!(created.code.starts_with(&created.invite.code_prefix));
    assert!(!format!("{created:?}").contains(&created.code));
    let lifetime = parse_timestamp(&created.invite.expires_at)?.as_second()
        - parse_timestamp(&created.invite.created_at)?.as_second();
    assert_eq!(u64::try_from(lifetime)?, DEFAULT_INVITE_TTL_SECS);

    assert_eq!(
        store.find_active_invite(&created.code).await?,
        Some(created.invite.clone())
    );
    assert_eq!(store.find_active_invite("bri_unknown").await?, None);
    // An invite is not a bearer token.
    assert_eq!(store.authenticate_token(&created.code).await?, None);

    let revoked = store.revoke_invite(&created.invite.id).await?;
    assert!(revoked.revoked_at.is_some());
    assert_eq!(store.revoke_invite(&created.invite.id).await?, revoked);
    assert_eq!(store.find_active_invite(&created.code).await?, None);
    assert_eq!(store.list_invites("alpha").await?, vec![revoked]);
    Ok(())
}

#[tokio::test]
async fn lifetime_and_target_are_checked() -> TestResult {
    let store = store_with_project().await?;
    for ttl in [0, MIN_INVITE_TTL_SECS - 1, MAX_INVITE_TTL_SECS + 1] {
        assert!(matches!(
            store.create_invite(invite("alpha", Some(ttl))).await,
            Err(BridgeError::InvalidInput(_))
        ));
    }
    for ttl in [MIN_INVITE_TTL_SECS, MAX_INVITE_TTL_SECS] {
        store.create_invite(invite("alpha", Some(ttl))).await?;
    }
    assert!(matches!(
        store.create_invite(invite("missing", None)).await,
        Err(BridgeError::NotFound(_))
    ));
    assert!(matches!(
        store.revoke_invite("missing").await,
        Err(BridgeError::NotFound(_))
    ));
    assert_eq!(store.list_invites("alpha").await?.len(), 2);
    Ok(())
}
