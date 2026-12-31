//! Integration tests for `external_skill_registries` persistence on [`SqliteStore`]:
//! Hub-global vs project-scoped CRUD, tri-state `subdir` clearing, sync metadata recording,
//! strict cross-project isolation, and `__hub__` scope rejection.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use bridge_core::{
    BridgeError, BridgeStore, CreateExternalSkillRegistry, HUB_GLOBAL_SKILL_SCOPE,
    MAX_REGISTRIES_PER_SCOPE, UpdateExternalSkillRegistry,
};
use bridge_store::SqliteStore;

const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn registry_input(project_slug: Option<&str>, name: &str) -> CreateExternalSkillRegistry {
    CreateExternalSkillRegistry {
        project_slug: project_slug.map(ToString::to_string),
        name: name.to_string(),
        repo_url: "https://github.com/example/team-skills.git".to_string(),
        pinned_commit_sha: SHA_A.to_string(),
        subdir: Some("skills/core/".to_string()),
        enabled: true,
        created_by: Some("admin".to_string()),
    }
}

#[tokio::test]
async fn hub_global_and_project_registries_crud_and_isolation() {
    let store = SqliteStore::open_in_memory().expect("open store");

    let global = store
        .create_skill_registry(registry_input(None, "Hub Core Pack"))
        .await
        .expect("create global");
    assert!(global.is_global);
    assert_eq!(global.project_slug, None);
    assert_eq!(global.subdir.as_deref(), Some("skills/core"));
    assert_eq!(global.pinned_commit_sha, SHA_A);
    assert_eq!(global.cached_skill_count, 0);

    let proj_a = store
        .create_skill_registry(registry_input(Some("Alpha"), "Alpha Pack"))
        .await
        .expect("create alpha");
    assert!(!proj_a.is_global);
    assert_eq!(proj_a.project_slug.as_deref(), Some("alpha"));

    // Same name allowed in another project and in global scope, rejected case-insensitively
    // within the same scope.
    let proj_b = store
        .create_skill_registry(registry_input(Some("beta"), "Alpha Pack"))
        .await
        .expect("create beta same name");
    assert_eq!(proj_b.project_slug.as_deref(), Some("beta"));

    let dup_a = store
        .create_skill_registry(registry_input(Some("alpha"), "ALPHA PACK"))
        .await;
    assert!(matches!(dup_a, Err(BridgeError::Conflict(_))));

    let dup_global = store
        .create_skill_registry(registry_input(None, "hub core pack"))
        .await;
    assert!(matches!(dup_global, Err(BridgeError::Conflict(_))));

    // Strict cross-project isolation + include_global behavior.
    let alpha_only = store
        .list_skill_registries(Some("alpha"), false)
        .await
        .expect("list alpha only");
    assert_eq!(alpha_only.len(), 1);
    assert_eq!(alpha_only[0].id, proj_a.id);

    let alpha_with_global = store
        .list_skill_registries(Some("alpha"), true)
        .await
        .expect("list alpha with global");
    let ids: Vec<&str> = alpha_with_global.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, vec![proj_a.id.as_str(), global.id.as_str()]);

    let beta_only = store
        .list_skill_registries(Some("beta"), false)
        .await
        .expect("list beta only");
    assert_eq!(beta_only.len(), 1);
    assert_eq!(beta_only[0].id, proj_b.id);

    let global_only = store
        .list_skill_registries(None, true)
        .await
        .expect("list global only");
    assert_eq!(global_only.len(), 1);
    assert_eq!(global_only[0].id, global.id);

    let none_excluded = store
        .list_skill_registries(None, false)
        .await
        .expect("list none");
    assert_eq!(none_excluded, Vec::new());

    // Get and delete.
    let fetched = store
        .get_skill_registry(&proj_a.id)
        .await
        .expect("get")
        .expect("present");
    assert_eq!(fetched, proj_a);

    assert!(
        store
            .delete_skill_registry(&proj_a.id)
            .await
            .expect("delete")
    );
    assert!(
        !store
            .delete_skill_registry(&proj_a.id)
            .await
            .expect("delete again")
    );
    assert_eq!(
        store.get_skill_registry(&proj_a.id).await.expect("get"),
        None
    );
}

#[tokio::test]
async fn rejects_reserved_hub_scope_on_project_creation_and_enforces_validation() {
    let store = SqliteStore::open_in_memory().expect("open store");

    let reserved = store
        .create_skill_registry(registry_input(Some(HUB_GLOBAL_SKILL_SCOPE), "Sneaky"))
        .await;
    assert!(matches!(reserved, Err(BridgeError::InvalidInput(_))));

    let blank_slug = store
        .create_skill_registry(registry_input(Some("   "), "Blank"))
        .await;
    assert!(matches!(blank_slug, Err(BridgeError::InvalidInput(_))));

    let mut bad_sha = registry_input(Some("alpha"), "Bad SHA");
    bad_sha.pinned_commit_sha = "main".to_string();
    assert!(matches!(
        store.create_skill_registry(bad_sha).await,
        Err(BridgeError::InvalidInput(_))
    ));

    let mut flag_url = registry_input(Some("alpha"), "Flag URL");
    flag_url.repo_url = "--upload-pack=sh".to_string();
    assert!(matches!(
        store.create_skill_registry(flag_url).await,
        Err(BridgeError::InvalidInput(_))
    ));
}

#[tokio::test]
async fn update_supports_tri_state_subdir_clear_and_sync_recording() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let created = store
        .create_skill_registry(registry_input(Some("alpha"), "Pack"))
        .await
        .expect("create");
    assert_eq!(created.subdir.as_deref(), Some("skills/core"));

    // Patching without subdir leaves subdir intact.
    let updated_sha = store
        .update_skill_registry(
            &created.id,
            UpdateExternalSkillRegistry {
                pinned_commit_sha: Some(SHA_B.to_ascii_uppercase()),
                enabled: Some(false),
                ..UpdateExternalSkillRegistry::default()
            },
        )
        .await
        .expect("update sha");
    assert_eq!(updated_sha.pinned_commit_sha, SHA_B);
    assert!(!updated_sha.enabled);
    assert_eq!(updated_sha.subdir.as_deref(), Some("skills/core"));

    // Tri-state Some(None) explicitly clears subdir.
    let cleared = store
        .update_skill_registry(
            &created.id,
            UpdateExternalSkillRegistry {
                subdir: Some(None),
                ..UpdateExternalSkillRegistry::default()
            },
        )
        .await
        .expect("clear subdir");
    assert_eq!(cleared.subdir, None);

    // Tri-state Some(Some(...)) sets subdir again.
    let reset = store
        .update_skill_registry(
            &created.id,
            UpdateExternalSkillRegistry {
                subdir: Some(Some("packs/v2/".to_string())),
                ..UpdateExternalSkillRegistry::default()
            },
        )
        .await
        .expect("set subdir");
    assert_eq!(reset.subdir.as_deref(), Some("packs/v2"));

    // Record successful sync, then failed sync, then recovery.
    let synced = store
        .record_skill_registry_sync(&created.id, "2026-12-31T10:00:00Z", 7, None)
        .await
        .expect("record sync ok");
    assert_eq!(
        synced.last_synced_at.as_deref(),
        Some("2026-12-31T10:00:00Z")
    );
    assert_eq!(synced.cached_skill_count, 7);
    assert_eq!(synced.last_sync_error, None);

    let failed = store
        .record_skill_registry_sync(
            &created.id,
            "2026-12-31T11:00:00Z",
            0,
            Some("git fetch failed: connection refused"),
        )
        .await
        .expect("record sync error");
    assert_eq!(
        failed.last_synced_at.as_deref(),
        Some("2026-12-31T11:00:00Z")
    );
    assert_eq!(failed.cached_skill_count, 0);
    assert_eq!(
        failed.last_sync_error.as_deref(),
        Some("git fetch failed: connection refused")
    );

    let missing = store
        .record_skill_registry_sync("nonexistent-id", "2026-12-31T12:00:00Z", 0, None)
        .await;
    assert!(matches!(missing, Err(BridgeError::NotFound(_))));
}

#[tokio::test]
async fn enforces_max_registries_per_scope() {
    let store = SqliteStore::open_in_memory().expect("open store");
    for i in 0..MAX_REGISTRIES_PER_SCOPE {
        store
            .create_skill_registry(registry_input(Some("alpha"), &format!("Pack {i}")))
            .await
            .expect("within limit");
    }
    let overflow = store
        .create_skill_registry(registry_input(Some("alpha"), "One Too Many"))
        .await;
    assert!(matches!(overflow, Err(BridgeError::InvalidInput(_))));

    // Separate scope still has full capacity.
    store
        .create_skill_registry(registry_input(None, "Global Still Allowed"))
        .await
        .expect("global scope independent");
}
