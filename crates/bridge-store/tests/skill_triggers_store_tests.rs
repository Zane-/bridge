//! Integration tests for `bridge-skill/v2` persistence on [`SqliteStore`]: legacy `project_skills`
//! migration, Hub-global skill isolation, skill-only embeddings, and per-project overrides.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::fs;
use std::path::PathBuf;

use bridge_core::{
    BridgeError, BridgeStore, CreateProjectSkill, HUB_GLOBAL_SKILL_SCOPE, SkillActivationConfig,
    SkillActivationMode, SkillEmbeddingRecord, SkillEvalCase, SkillEvals, SkillMode, SkillSource,
    SkillTriggers, UpdateProjectSkill, UpsertProject, UpsertProjectSkillOverride,
    compute_skill_intent_hash, encode_vector_f32,
};
use bridge_store::SqliteStore;
use rusqlite::Connection;
use uuid::Uuid;

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("bridge-skill-triggers-{label}-{}", Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn input(project: &str, name: &str) -> CreateProjectSkill {
    CreateProjectSkill {
        project_slug: project.to_string(),
        name: name.to_string(),
        description: format!("{name} description"),
        modes: vec![],
        body: format!("Body for {name}."),
        enabled: true,
        created_by: "admin".to_string(),
        activation: SkillActivationConfig::default(),
        triggers: SkillTriggers::default(),
        evals: SkillEvals::default(),
    }
}

fn triggered_input(project: &str, name: &str) -> CreateProjectSkill {
    CreateProjectSkill {
        activation: SkillActivationConfig {
            mode: SkillActivationMode::Triggered,
            min_similarity_bps: 7_000,
            priority: 80,
            max_inject_chars: Some(1_000),
        },
        triggers: SkillTriggers {
            paths: vec!["ios/**".to_string()],
            keywords: vec!["CodeSign".to_string()],
            error_patterns: vec!["errSecInternalComponent".to_string()],
            semantic_phrases: vec!["iOS release signing failure".to_string()],
        },
        evals: SkillEvals {
            should_fire: vec![SkillEvalCase {
                query: "archive failed with errSecInternalComponent".to_string(),
                touched_paths: vec!["ios/App.xcodeproj/project.pbxproj".to_string()],
                mode: Some(SkillMode::Build),
            }],
            must_not_fire: vec![SkillEvalCase {
                query: "tune FTS ranking".to_string(),
                ..SkillEvalCase::default()
            }],
        },
        ..input(project, name)
    }
}

fn embedding(project: &str, skill_id: &str, dims: usize, seed: f32) -> SkillEmbeddingRecord {
    #[allow(clippy::cast_precision_loss)]
    let vector: Vec<f32> = (0..dims).map(|i| seed + i as f32).collect();
    SkillEmbeddingRecord {
        skill_id: skill_id.to_string(),
        project_slug: project.to_string(),
        provider: "ollama".to_string(),
        model: "nomic-embed-text".to_string(),
        dims,
        intent_hash: format!("hash-{seed}"),
        vector_bytes: encode_vector_f32(&vector),
        updated_at: String::new(),
    }
}

#[tokio::test]
async fn legacy_project_skills_table_migrates_additively() {
    let dir = TempDir::new("legacy");
    let db_path = dir.0.join("bridge.db");
    {
        let conn = Connection::open(&db_path).expect("open raw sqlite");
        conn.execute_batch(
            "CREATE TABLE project_skills (
                id TEXT PRIMARY KEY NOT NULL,
                project_slug TEXT NOT NULL,
                name TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                modes_json TEXT NOT NULL DEFAULT '[]',
                body TEXT NOT NULL,
                enabled INTEGER NOT NULL DEFAULT 1,
                created_by TEXT NOT NULL,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            INSERT INTO project_skills VALUES (
                'legacy-1', 'demo', 'legacy-skill', 'Old skill', '[\"build\"]', 'Legacy body',
                1, 'admin', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'
            );",
        )
        .expect("seed legacy table");
    }
    {
        let _first = SqliteStore::open(&db_path).expect("migrate");
    }
    let store = SqliteStore::open(&db_path).expect("reopen idempotently");

    let conn = Connection::open(&db_path).expect("open raw sqlite");
    let columns: Vec<String> = conn
        .prepare("PRAGMA table_info(project_skills)")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(1))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    for col in [
        "activation_json",
        "triggers_json",
        "evals_json",
        "intent_hash",
        "is_global",
    ] {
        assert!(columns.iter().any(|c| c == col), "missing column {col}");
    }
    for table in ["skill_embeddings", "project_skill_overrides"] {
        let exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [table],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(exists, 1, "missing table {table}");
    }

    let legacy = store
        .get_project_skill("legacy-1")
        .await
        .unwrap()
        .expect("legacy row readable");
    assert_eq!(legacy.source, SkillSource::Admin);
    assert_eq!(legacy.activation, SkillActivationConfig::default());
    assert!(legacy.triggers.is_empty());
    assert!(legacy.evals.is_empty());
    assert_eq!(
        legacy.intent_hash,
        compute_skill_intent_hash("legacy-skill", "Old skill", &[])
    );
    assert_eq!(legacy.modes, vec![SkillMode::Build]);

    // Legacy rows update cleanly into v2.
    let updated = store
        .update_project_skill(
            "legacy-1",
            UpdateProjectSkill {
                activation: Some(SkillActivationConfig {
                    mode: SkillActivationMode::Triggered,
                    ..SkillActivationConfig::default()
                }),
                triggers: Some(SkillTriggers {
                    semantic_phrases: vec!["legacy phrase".to_string()],
                    ..SkillTriggers::default()
                }),
                ..UpdateProjectSkill::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(updated.activation.mode, SkillActivationMode::Triggered);
    assert_eq!(
        updated.intent_hash,
        compute_skill_intent_hash("legacy-skill", "Old skill", &["legacy phrase".to_string()])
    );
}

#[tokio::test]
async fn v2_fields_persist_and_intent_hash_ignores_body_edits() {
    let store = SqliteStore::open_in_memory().unwrap();
    let created = store
        .create_project_skill(triggered_input("demo", "ios-signing"))
        .await
        .unwrap();
    assert_eq!(created.activation.mode, SkillActivationMode::Triggered);
    assert_eq!(created.activation.min_similarity_bps, 7_000);
    assert_eq!(created.triggers.paths, vec!["ios/**"]);
    assert_eq!(created.evals.should_fire.len(), 1);
    assert_eq!(created.evals.must_not_fire.len(), 1);

    let body_only = store
        .update_project_skill(
            &created.id,
            UpdateProjectSkill {
                body: Some("Completely new body.".to_string()),
                ..UpdateProjectSkill::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(body_only.intent_hash, created.intent_hash);
    assert_eq!(body_only.triggers, created.triggers);

    let renamed = store
        .update_project_skill(
            &created.id,
            UpdateProjectSkill {
                description: Some("New intent".to_string()),
                ..UpdateProjectSkill::default()
            },
        )
        .await
        .unwrap();
    assert_ne!(renamed.intent_hash, created.intent_hash);

    let bad = store
        .create_project_skill(CreateProjectSkill {
            activation: SkillActivationConfig {
                min_similarity_bps: 100,
                ..SkillActivationConfig::default()
            },
            ..input("demo", "bad-threshold")
        })
        .await;
    assert!(matches!(bad, Err(BridgeError::InvalidInput(_))));
}

#[tokio::test]
async fn hub_global_skills_are_isolated_from_project_skills() {
    let store = SqliteStore::open_in_memory().unwrap();
    let project = store
        .create_project_skill(input("demo", "shared-name"))
        .await
        .unwrap();
    let global = store
        .create_global_skill(input("ignored-slug", "shared-name"))
        .await
        .expect("same name allowed in hub scope");
    assert_eq!(global.source, SkillSource::HubGlobal);
    assert_eq!(global.project_slug, HUB_GLOBAL_SKILL_SCOPE);

    let dup = store.create_global_skill(input("", "SHARED-NAME")).await;
    assert!(matches!(dup, Err(BridgeError::Conflict(_))));

    let reserved = store
        .create_project_skill(input(HUB_GLOBAL_SKILL_SCOPE, "sneaky"))
        .await;
    assert!(matches!(reserved, Err(BridgeError::InvalidInput(_))));

    let project_list = store.list_project_skills(Some("demo")).await.unwrap();
    assert_eq!(project_list.len(), 1);
    assert_eq!(project_list[0].id, project.id);
    let all_projects = store.list_project_skills(None).await.unwrap();
    assert!(all_projects.iter().all(|s| s.source == SkillSource::Admin));
    assert_eq!(
        store
            .list_project_skills(Some(HUB_GLOBAL_SKILL_SCOPE))
            .await
            .unwrap()
            .len(),
        0_usize
    );

    let globals = store.list_global_skills().await.unwrap();
    assert_eq!(globals.len(), 1);
    assert_eq!(globals[0].id, global.id);

    // get / update / delete work for Hub-global skills and preserve the hub scope.
    let fetched = store.get_project_skill(&global.id).await.unwrap().unwrap();
    assert_eq!(fetched.source, SkillSource::HubGlobal);
    let updated = store
        .update_project_skill(
            &global.id,
            UpdateProjectSkill {
                enabled: Some(false),
                activation: Some(SkillActivationConfig {
                    mode: SkillActivationMode::Manual,
                    ..SkillActivationConfig::default()
                }),
                ..UpdateProjectSkill::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(updated.source, SkillSource::HubGlobal);
    assert_eq!(updated.project_slug, HUB_GLOBAL_SKILL_SCOPE);
    assert!(!updated.enabled);
    assert_eq!(updated.activation.mode, SkillActivationMode::Manual);

    store
        .upsert_skill_embedding(embedding("demo", &global.id, 4, 1.0))
        .await
        .unwrap();
    store
        .upsert_project_skill_override(UpsertProjectSkillOverride {
            project_slug: "demo".to_string(),
            skill_id: global.id.clone(),
            enabled: false,
            updated_by: Some("admin".to_string()),
        })
        .await
        .unwrap();

    let slug = store.delete_project_skill(&global.id).await.unwrap();
    assert_eq!(slug, HUB_GLOBAL_SKILL_SCOPE);
    assert_eq!(store.list_global_skills().await.unwrap().len(), 0_usize);
    // Deleting a skill cascades to its cached embeddings and overrides.
    assert_eq!(
        store.list_skill_embeddings("demo").await.unwrap().len(),
        0_usize
    );
    assert_eq!(
        store
            .list_project_skill_overrides("demo")
            .await
            .unwrap()
            .len(),
        0_usize
    );
    assert_eq!(
        store.list_project_skills(Some("demo")).await.unwrap().len(),
        1
    );
}

#[tokio::test]
async fn skill_embeddings_crud_with_cross_project_isolation() {
    let store = SqliteStore::open_in_memory().unwrap();
    store
        .upsert_skill_embedding(embedding("Alpha", "skill-1", 4, 1.0))
        .await
        .unwrap();
    store
        .upsert_skill_embedding(embedding("alpha", "skill-2", 4, 2.0))
        .await
        .unwrap();
    store
        .upsert_skill_embedding(embedding("beta", "skill-1", 4, 9.0))
        .await
        .unwrap();

    let alpha = store.list_skill_embeddings("alpha").await.unwrap();
    assert_eq!(alpha.len(), 2);
    assert_eq!(alpha[0].skill_id, "skill-1");
    assert_eq!(alpha[0].project_slug, "alpha");
    assert_eq!(alpha[0].intent_hash, "hash-1");
    assert_eq!(alpha[0].vector_bytes.len(), 16);
    assert_ne!(alpha[0].updated_at, "");
    let beta = store.list_skill_embeddings("beta").await.unwrap();
    assert_eq!(beta.len(), 1);
    assert_eq!(beta[0].intent_hash, "hash-9");

    // Upsert replaces in place (re-embed after intent change).
    store
        .upsert_skill_embedding(embedding("alpha", "skill-1", 8, 5.0))
        .await
        .unwrap();
    let alpha = store.list_skill_embeddings("alpha").await.unwrap();
    assert_eq!(alpha.len(), 2);
    assert_eq!(alpha[0].dims, 8);
    assert_eq!(alpha[0].intent_hash, "hash-5");
    assert_eq!(
        store.list_skill_embeddings("beta").await.unwrap()[0].dims,
        4
    );

    // Validation: dims mismatch, zero dims, non-finite values, empty fields.
    let mut mismatch = embedding("alpha", "skill-3", 4, 1.0);
    mismatch.dims = 5;
    assert!(store.upsert_skill_embedding(mismatch).await.is_err());
    let mut zero = embedding("alpha", "skill-3", 4, 1.0);
    zero.dims = 0;
    zero.vector_bytes.clear();
    assert!(store.upsert_skill_embedding(zero).await.is_err());
    let mut nan = embedding("alpha", "skill-3", 2, 1.0);
    nan.vector_bytes = encode_vector_f32(&[f32::NAN, 1.0]);
    assert!(store.upsert_skill_embedding(nan).await.is_err());
    let mut empty_model = embedding("alpha", "skill-3", 2, 1.0);
    empty_model.model = " ".to_string();
    assert!(store.upsert_skill_embedding(empty_model).await.is_err());

    assert!(
        store
            .delete_skill_embedding("alpha", "skill-1")
            .await
            .unwrap()
    );
    assert!(
        !store
            .delete_skill_embedding("alpha", "skill-1")
            .await
            .unwrap()
    );
    assert_eq!(store.list_skill_embeddings("alpha").await.unwrap().len(), 1);
    assert_eq!(store.list_skill_embeddings("beta").await.unwrap().len(), 1);

    // Skill embeddings never leak into memory embeddings.
    assert_eq!(
        store.list_memory_embeddings("alpha").await.unwrap().len(),
        0_usize
    );
}

#[tokio::test]
async fn project_skill_overrides_crud() {
    let store = SqliteStore::open_in_memory().unwrap();
    let first = store
        .upsert_project_skill_override(UpsertProjectSkillOverride {
            project_slug: "Demo".to_string(),
            skill_id: "hub-1".to_string(),
            enabled: false,
            updated_by: Some(" admin ".to_string()),
        })
        .await
        .unwrap();
    assert_eq!(first.project_slug, "demo");
    assert!(!first.enabled);
    assert_eq!(first.updated_by.as_deref(), Some("admin"));
    assert_ne!(first.updated_at, "");

    let flipped = store
        .upsert_project_skill_override(UpsertProjectSkillOverride {
            project_slug: "demo".to_string(),
            skill_id: "hub-1".to_string(),
            enabled: true,
            updated_by: None,
        })
        .await
        .unwrap();
    assert!(flipped.enabled);
    assert_eq!(flipped.updated_by, None);

    store
        .upsert_project_skill_override(UpsertProjectSkillOverride {
            project_slug: "demo".to_string(),
            skill_id: "repo:.bridge/skills/a/SKILL.md".to_string(),
            enabled: false,
            updated_by: None,
        })
        .await
        .unwrap();
    store
        .upsert_project_skill_override(UpsertProjectSkillOverride {
            project_slug: "other".to_string(),
            skill_id: "hub-1".to_string(),
            enabled: false,
            updated_by: None,
        })
        .await
        .unwrap();

    let demo = store.list_project_skill_overrides("demo").await.unwrap();
    assert_eq!(demo.len(), 2);
    assert_eq!(demo[0].skill_id, "hub-1");
    assert!(demo[0].enabled);
    assert_eq!(
        store
            .list_project_skill_overrides("other")
            .await
            .unwrap()
            .len(),
        1
    );

    let reserved = store
        .upsert_project_skill_override(UpsertProjectSkillOverride {
            project_slug: HUB_GLOBAL_SKILL_SCOPE.to_string(),
            skill_id: "hub-1".to_string(),
            enabled: false,
            updated_by: None,
        })
        .await;
    assert!(matches!(reserved, Err(BridgeError::InvalidInput(_))));
    let empty = store
        .upsert_project_skill_override(UpsertProjectSkillOverride {
            project_slug: "demo".to_string(),
            skill_id: " ".to_string(),
            enabled: false,
            updated_by: None,
        })
        .await;
    assert!(matches!(empty, Err(BridgeError::InvalidInput(_))));

    assert!(
        store
            .delete_project_skill_override("demo", "hub-1")
            .await
            .unwrap()
    );
    assert!(
        !store
            .delete_project_skill_override("demo", "hub-1")
            .await
            .unwrap()
    );
    assert_eq!(
        store
            .list_project_skill_overrides("demo")
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn upsert_project_rejects_reserved_hub_scope_slug() {
    let store = SqliteStore::open_in_memory().unwrap();
    for reserved in [HUB_GLOBAL_SKILL_SCOPE, "__HUB__", "  __Hub__  "] {
        let res = store
            .upsert_project(UpsertProject {
                slug: reserved.to_string(),
                name: "Reserved".to_string(),
                repo: None,
                default_branch: None,
                goal: None,
                codepaths: None,
                conventions: None,
                discord_channel_id: None,
                discord_webhook_url: None,
            })
            .await;
        assert!(
            matches!(res, Err(BridgeError::InvalidInput(_))),
            "expected InvalidInput for reserved slug {reserved:?}, got {res:?}"
        );
    }
}
