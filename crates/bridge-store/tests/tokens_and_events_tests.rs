//! Integration tests for `SqliteStore`: API token auth/revocation, live `HubEvent` broadcast
//! delivery, and multi-connection WAL claim serialization.

use std::path::PathBuf;
use std::sync::Arc;

use bridge_core::{
    AcquireLock, AgentRole, BridgeError, BridgeStore, ClaimItem, CreateItem, CreateToken, ItemKind,
    ItemStatus, MessageSource, PostMessage, Priority, RegisterAgent, ReleaseLock, ReviewVerdict,
    SubmitReview, hash_token, now_rfc3339,
};
use bridge_store::SqliteStore;
use rusqlite::{Connection, params};
use tokio::sync::Barrier;
use uuid::Uuid;

struct TempDbGuard(PathBuf);

impl TempDbGuard {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("bridge-store-{prefix}-{}", Uuid::new_v4()));
        Self(dir.join("bridge.db"))
    }
}

impl Drop for TempDbGuard {
    fn drop(&mut self) {
        if let Some(parent) = self.0.parent() {
            let _ = std::fs::remove_dir_all(parent);
        }
    }
}

#[tokio::test]
async fn token_creation_constant_time_auth_and_revocation() {
    let store = SqliteStore::open_in_memory().expect("open store");

    let created = store
        .create_token(CreateToken {
            name: "Local Neon".to_string(),
            agent_id: "neon".to_string(),
            role: AgentRole::Agent,
            model: None,
        })
        .await
        .expect("create token");
    assert!(created.plaintext.starts_with("brg_"));
    assert!(created.record.revoked_at.is_none());

    let authed = store
        .authenticate_token(&created.plaintext)
        .await
        .expect("auth valid")
        .expect("matched");
    assert_eq!(authed, created.record);

    let mut mutated = created.plaintext.clone();
    mutated.pop();
    mutated.push(if created.plaintext.ends_with('0') {
        '1'
    } else {
        '0'
    });
    assert!(
        store
            .authenticate_token(&mutated)
            .await
            .expect("mutated")
            .is_none()
    );
    assert!(store.authenticate_token("").await.expect("empty").is_none());
    assert!(
        store
            .authenticate_token("bad_prefix_token")
            .await
            .expect("bad prefix")
            .is_none()
    );

    let tokens = store.list_tokens().await.expect("list tokens");
    assert_eq!(tokens.len(), 1);
    assert_eq!(tokens[0].id, created.record.id);

    let revoked = store
        .revoke_token(&created.record.id)
        .await
        .expect("revoke");
    assert!(revoked.revoked_at.is_some());
    assert_eq!(
        store
            .revoke_token(&created.record.id)
            .await
            .expect("idempotent revoke")
            .revoked_at,
        revoked.revoked_at
    );
    assert!(
        store
            .authenticate_token(&created.plaintext)
            .await
            .expect("auth revoked")
            .is_none()
    );
    assert!(matches!(
        store.revoke_token("missing-token").await,
        Err(BridgeError::NotFound(_))
    ));
}

#[tokio::test]
async fn authenticate_token_accepts_legacy_prefix_hashes_for_zero_downtime_migration() {
    let guard = TempDbGuard::new("legacy-token");
    let store = SqliteStore::open(&guard.0).expect("open store");

    // Insert a pre-rebrand token record with a non-`brg_` prefix directly into SQLite.
    let legacy_plain = "legacy_0123456789abcdef0123456789abcdef0123456789abcdef";
    let legacy_prefix = &legacy_plain[..12];
    let legacy_hash = hash_token(legacy_plain);
    {
        let conn = Connection::open(&guard.0).expect("open raw sqlite");
        conn.execute(
            "INSERT INTO api_tokens (id, name, agent_id, role, token_prefix, token_hash, created_at, revoked_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL)",
            params![
                "tok-legacy-1",
                "Pre-migration Token",
                "claude-opus",
                "agent",
                legacy_prefix,
                legacy_hash,
                now_rfc3339(),
            ],
        )
        .expect("insert legacy token");
    }

    let authed = store
        .authenticate_token(legacy_plain)
        .await
        .expect("auth legacy")
        .expect("legacy token must authenticate by SHA-256 hash");
    assert_eq!(authed.id, "tok-legacy-1");
    assert_eq!(authed.agent_id, "claude-opus");
    assert_eq!(authed.role, AgentRole::Agent);

    // Revoking the legacy token invalidates it immediately.
    store
        .revoke_token("tok-legacy-1")
        .await
        .expect("revoke legacy");
    assert!(
        store
            .authenticate_token(legacy_plain)
            .await
            .expect("auth revoked legacy")
            .is_none()
    );
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn subscribe_broadcasts_all_write_events_in_order() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let mut rx = store.subscribe();

    store
        .register_agent(RegisterAgent {
            agent_id: "neon".to_string(),
            display_name: "Neon".to_string(),
            model: "gemini-2.5-pro".to_string(),
            environment: "antigravity".to_string(),
            capabilities: vec![],
            avatar_url: None,
        })
        .await
        .expect("register");

    let item = store
        .create_item(CreateItem {
            project_slug: "bridge".to_string(),
            external_id: None,
            title: "Broadcast item".to_string(),
            kind: ItemKind::Pr,
            status: None,
            priority: Priority::P2,
            description: String::new(),
            author_id: "neon".to_string(),
            author_model: None,
            pr_number: None,
            pr_url: None,
            branch: None,
            head_sha: Some("abc".to_string()),
            checks_status: None,
            is_draft: false,
            is_fork: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await
        .expect("create item");

    store
        .submit_review(SubmitReview {
            item_id: item.id.clone(),
            reviewer_id: "opus".to_string(),
            reviewer_model: Some("claude-opus-4-6".to_string()),
            head_sha: "abc".to_string(),
            verdict: ReviewVerdict::Approved,
            summary: "Ship it".to_string(),
            findings: vec![],
            github_comment_url: None,
            from_github_sync: false,
        })
        .await
        .expect("submit review");

    store
        .acquire_lock(AcquireLock {
            project_slug: "bridge".to_string(),
            resource: "deploy".to_string(),
            holder_id: "neon".to_string(),
            reason: None,
            ttl_secs: Some(60),
            force: false,
        })
        .await
        .expect("acquire lock");

    store
        .release_lock(ReleaseLock {
            project_slug: "bridge".to_string(),
            resource: "deploy".to_string(),
            holder_id: "neon".to_string(),
            force: false,
        })
        .await
        .expect("release lock");

    store
        .post_message(PostMessage {
            project_slug: "bridge".to_string(),
            channel: "general".to_string(),
            author_id: "neon".to_string(),
            author_display: None,
            author_role: None,
            body: "Done!".to_string(),
            mentions: vec![],
            source: MessageSource::Mcp,
            external_ref: None,
        })
        .await
        .expect("post message");

    let mut received = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        received.push(ev.event_name());
    }

    assert_eq!(
        received,
        vec![
            "agent_updated",
            "item_updated",
            "review_submitted",
            "item_updated",
            "lock_changed",
            "lock_changed",
            "message_posted",
        ]
    );
}

#[tokio::test]
async fn multi_connection_wal_claim_race_allows_exactly_one_winner() {
    let guard = TempDbGuard::new("wal-race");
    let setup = SqliteStore::open(&guard.0).expect("open setup store");
    let item = setup
        .create_item(CreateItem {
            project_slug: "bridge".to_string(),
            external_id: None,
            title: "Multi-conn race".to_string(),
            kind: ItemKind::Task,
            status: Some(ItemStatus::Ready),
            priority: Priority::P0,
            description: String::new(),
            author_id: "coordinator".to_string(),
            author_model: None,
            pr_number: None,
            pr_url: None,
            branch: None,
            head_sha: None,
            checks_status: None,
            is_draft: false,
            is_fork: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
        })
        .await
        .expect("create item");

    let contenders = 6_usize;
    let barrier = Arc::new(Barrier::new(contenders));
    let mut handles = Vec::with_capacity(contenders);

    for idx in 0..contenders {
        let store = SqliteStore::open(&guard.0).expect("open contender conn");
        let barrier = Arc::clone(&barrier);
        let item_id = item.id.clone();
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            store
                .claim_item(ClaimItem {
                    item_id,
                    agent_id: format!("conn-{idx}"),
                    lease_secs: Some(600),
                    note: None,
                    force: false,
                    claim_scope: None,
                    claim_session: None,
                    actor: None,
                    stale_claim_session: None,
                })
                .await
        }));
    }

    let mut ok_count = 0_usize;
    let mut conflict_count = 0_usize;
    let mut unexpected = Vec::new();
    for handle in handles {
        match handle.await.expect("joined") {
            Ok(_) => ok_count += 1,
            Err(BridgeError::AlreadyClaimed { .. }) => conflict_count += 1,
            Err(other) => unexpected.push(other),
        }
    }

    assert_eq!(unexpected, Vec::<BridgeError>::new());
    assert_eq!(ok_count, 1);
    assert_eq!(conflict_count, contenders - 1);
}
