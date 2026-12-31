#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::BTreeMap;

use bridge_core::{
    ApprovalKind, BridgeError, BridgeStore, CheckpointSections, CreateProjectMemory,
    DEFAULT_AUTO_CAPTURE_MAX_PER_TURN, DEFAULT_PINNED_CHAR_BUDGET, DEFAULT_PINNED_TOKEN_BUDGET,
    HubEvent, MAX_AUTO_CAPTURE_MAX_PER_TURN, MAX_PINNED_CHAR_BUDGET, MemoryAutoCapturePolicy,
    MemoryConfidence, MemoryEmbeddingRecord, MemoryFilter, MemoryLink, MemoryLinkRel,
    MemoryRecallMode, MemoryScope, MemorySource, PINNED_BUDGET_DECISION_ACTION_KIND,
    PlaybookSections, RecordMemoryRecall, SkillMode, UpdateProjectMemory,
    UpdateProjectMemorySettings, UpsertRepoMemoryOverride, build_checkpoint_triggers,
    build_pinned_budget_decision_request, cosine_similarity, evaluate_pinned_budget,
    format_checkpoint_body, format_playbook_body, l2_normalize, normalize_checkpoint_slug,
    normalize_playbook_slug, parse_checkpoint_sections, parse_memory_markdown,
    parse_playbook_sections, render_memory_markdown,
};
use bridge_store::SqliteStore;
use serde_json::json;

fn mk_create(project: &str, slug: Option<&str>, title: &str, body: &str) -> CreateProjectMemory {
    CreateProjectMemory {
        project_slug: project.to_string(),
        slug: slug.map(ToString::to_string),
        title: title.to_string(),
        body: body.to_string(),
        recall: MemoryRecallMode::Ambient,
        kind: "workflow".to_string(),
        concepts: vec!["rust".to_string(), "testing".to_string()],
        triggers: vec!["cargo nextest".to_string()],
        scope: MemoryScope::default(),
        priority: 60,
        source: MemorySource::Human,
        repo_path: None,
        author_id: "zane".to_string(),
        confidence: MemoryConfidence::Confirmed,
        links: Vec::new(),
        meta: BTreeMap::new(),
    }
}

#[tokio::test]
async fn crud_slug_uniqueness_secret_redaction_approve_pin_and_events() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let mut rx = store.subscribe();

    // Auto-slugify from title + scrub secrets unconditionally.
    let secret = "ghp_1234567890abcdefghijklmnopqrstuvwxyzABCD";
    let mut input = mk_create(
        "Alpha",
        None,
        "Always isolate Release derivedDataPath",
        &format!("Use a dedicated path and never log Bearer {secret}."),
    );
    input.recall = MemoryRecallMode::Ambient;
    input.confidence = MemoryConfidence::NeedsReview;
    input.meta.insert("ticket".to_string(), json!("OPS-17"));

    let created = store.create_memory(input).await.expect("create memory");
    assert_eq!(created.project_slug, "alpha");
    assert_eq!(created.slug, "always-isolate-release-deriveddatapath");
    assert!(!created.body.contains(secret), "secret must be scrubbed");
    assert_eq!(created.recall_count, 0);
    assert!(!created.embedded);
    assert_eq!(created.meta.get("ticket"), Some(&json!("OPS-17")));

    let ev = rx.try_recv().expect("memory_updated event");
    assert_eq!(
        ev,
        HubEvent::MemoryUpdated {
            project_slug: "alpha".to_string(),
            memory_id: created.id.clone(),
        }
    );

    // Lookup by id and case-insensitive slug, strictly scoped to project.
    assert_eq!(
        store.get_memory(&created.id).await.unwrap(),
        Some(created.clone())
    );
    assert_eq!(
        store
            .get_memory_by_slug("ALPHA", "ALWAYS-ISOLATE-RELEASE-DERIVEDDATAPATH")
            .await
            .unwrap(),
        Some(created.clone())
    );
    assert_eq!(
        store
            .get_memory_by_slug("beta", &created.slug)
            .await
            .unwrap(),
        None
    );

    // Case-insensitive slug collision in same project returns Conflict.
    let dup = mk_create(
        "alpha",
        Some("ALWAYS-ISOLATE-RELEASE-DERIVEDDATAPATH"),
        "Duplicate",
        "Body",
    );
    assert!(matches!(
        store.create_memory(dup).await,
        Err(BridgeError::Conflict(_))
    ));

    // Same slug in a DIFFERENT project succeeds.
    let other_proj = mk_create(
        "beta",
        Some(&created.slug),
        "Beta copy",
        "Different project memory",
    );
    let beta_created = store
        .create_memory(other_proj)
        .await
        .expect("same slug in different project");
    assert_eq!(beta_created.project_slug, "beta");
    let _ = rx.try_recv();

    // Admin approve_pin promotes NeedsReview -> Pinned + Confirmed.
    let approved = store
        .update_memory(
            &created.id,
            UpdateProjectMemory {
                approve_pin: Some(true),
                priority: Some(95),
                ..Default::default()
            },
        )
        .await
        .expect("approve pin");
    assert_eq!(approved.recall, MemoryRecallMode::Pinned);
    assert_eq!(approved.confidence, MemoryConfidence::Confirmed);
    assert_eq!(approved.priority, 95);
    assert_eq!(
        rx.try_recv().expect("update event"),
        HubEvent::MemoryUpdated {
            project_slug: "alpha".to_string(),
            memory_id: created.id.clone(),
        }
    );

    // Delete returns project_slug and emits MemoryDeleted.
    let deleted_slug = store.delete_memory(&created.id).await.expect("delete");
    assert_eq!(deleted_slug, "alpha");
    assert_eq!(store.get_memory(&created.id).await.unwrap(), None);
    assert_eq!(
        rx.try_recv().expect("delete event"),
        HubEvent::MemoryDeleted {
            project_slug: "alpha".to_string(),
            memory_id: created.id.clone(),
        }
    );
}

#[tokio::test]
async fn fts5_bm25_ranking_project_isolation_and_scope() {
    let store = SqliteStore::open_in_memory().expect("open store");

    let mut m_best = mk_create(
        "alpha",
        Some("ios-derived-data"),
        "Isolate Release derivedDataPath in xcodebuild",
        "Always pass -derivedDataPath when running xcodebuild for Release archives.",
    );
    m_best.concepts = vec!["ios".to_string(), "xcode".to_string()];
    m_best.triggers = vec!["derivedDataPath".to_string(), "xcodebuild".to_string()];
    let best = store.create_memory(m_best).await.unwrap();

    let mut m_body = mk_create(
        "alpha",
        Some("ci-disk-cleanup"),
        "Clean old CI caches weekly",
        "Weekly cleanup removes old build artifacts including derivedDataPath folders.",
    );
    m_body.concepts = vec!["ci".to_string(), "cleanup".to_string()];
    m_body.recall = MemoryRecallMode::Indexed;
    let body_hit = store.create_memory(m_body).await.unwrap();

    let mut m_hidden = mk_create(
        "alpha",
        Some("old-derived-data"),
        "Old derivedDataPath rule",
        "Superseded xcodebuild derivedDataPath note.",
    );
    m_hidden.recall = MemoryRecallMode::Hidden;
    let hidden = store.create_memory(m_hidden).await.unwrap();

    let mut m_scoped = mk_create(
        "alpha",
        Some("mac-builder-signing"),
        "xcodebuild code signing keychain",
        "Unlock login keychain before running xcodebuild.",
    );
    m_scoped.scope = MemoryScope {
        agents: vec!["mac-builder".to_string()],
        modes: vec![SkillMode::Build],
    };
    let scoped = store.create_memory(m_scoped).await.unwrap();

    // Same keywords in a different project must never leak into "alpha" results.
    store
        .create_memory(mk_create(
            "beta",
            Some("beta-derived-data"),
            "Beta derivedDataPath xcodebuild rule",
            "Beta project xcodebuild derivedDataPath rule.",
        ))
        .await
        .unwrap();

    // Natural-language query with FTS5 special chars ranks title+concept+trigger above body-only.
    let hits = store
        .search_memories_fts(
            "alpha",
            "Hey agent: how do we fix xcodebuild \"derivedDataPath\" (Release) NOT failing?",
            &[],
            Some("linux-agent"),
            Some(SkillMode::Build),
            10,
        )
        .await
        .expect("fts search");
    let hit_ids: Vec<&str> = hits.iter().map(|(m, _)| m.id.as_str()).collect();
    assert_eq!(hit_ids, vec![best.id.as_str(), body_hit.id.as_str()]);
    assert!(hits[0].1 > hits[1].1);

    // Scoped agent matches Build mode (case-insensitive) and is excluded in Review mode.
    let mac_build = store
        .search_memories_fts(
            "alpha",
            "xcodebuild keychain",
            &[],
            Some("MAC-BUILDER"),
            Some(SkillMode::Build),
            10,
        )
        .await
        .unwrap();
    assert!(mac_build.iter().any(|(m, _)| m.id == scoped.id));
    let mac_review = store
        .search_memories_fts(
            "alpha",
            "xcodebuild keychain",
            &[],
            Some("mac-builder"),
            Some(SkillMode::Review),
            10,
        )
        .await
        .unwrap();
    assert!(!mac_review.iter().any(|(m, _)| m.id == scoped.id));
    assert_eq!(hidden.recall, MemoryRecallMode::Hidden);
}

#[tokio::test]
async fn fts5_recall_mode_filters_and_punctuation_safety() {
    let store = SqliteStore::open_in_memory().expect("open store");

    let mut m_idx = mk_create(
        "alpha",
        Some("idx-cache"),
        "Indexed cache rule",
        "Remove derivedDataPath artifacts on schedule.",
    );
    m_idx.recall = MemoryRecallMode::Indexed;
    let indexed = store.create_memory(m_idx).await.unwrap();

    let mut m_hid = mk_create(
        "alpha",
        Some("hid-cache"),
        "Hidden cache rule",
        "Legacy derivedDataPath note.",
    );
    m_hid.recall = MemoryRecallMode::Hidden;
    let hidden = store.create_memory(m_hid).await.unwrap();

    let indexed_only = store
        .search_memories_fts(
            "alpha",
            "derivedDataPath",
            &[MemoryRecallMode::Indexed],
            None,
            None,
            10,
        )
        .await
        .unwrap();
    assert_eq!(indexed_only.len(), 1);
    assert_eq!(indexed_only[0].0.id, indexed.id);

    let hidden_only = store
        .search_memories_fts(
            "alpha",
            "derivedDataPath",
            &[MemoryRecallMode::Hidden],
            None,
            None,
            10,
        )
        .await
        .unwrap();
    assert_eq!(hidden_only.len(), 1);
    assert_eq!(hidden_only[0].0.id, hidden.id);

    let punct = store
        .search_memories_fts("alpha", "   --- *** \"\"\" ", &[], None, None, 10)
        .await
        .unwrap();
    assert_eq!(punct.len(), 0);
}

#[tokio::test]
async fn concepts_inverted_index_and_fts_sync_on_update() {
    let store = SqliteStore::open_in_memory().expect("open store");

    let mut m1 = mk_create("alpha", Some("a1"), "Xcode rule", "Use workspace");
    m1.concepts = vec!["ios".to_string(), "xcode".to_string()];
    let c1 = store.create_memory(m1).await.unwrap();

    let mut m2 = mk_create("alpha", Some("a2"), "Signing rule", "Unlock keychain");
    m2.concepts = vec!["ios".to_string(), "signing".to_string()];
    let c2 = store.create_memory(m2).await.unwrap();

    let mut m_hidden = mk_create("alpha", Some("a3"), "Old rule", "Hidden body");
    m_hidden.concepts = vec!["deprecated-only".to_string()];
    m_hidden.recall = MemoryRecallMode::Hidden;
    store.create_memory(m_hidden).await.unwrap();

    let mut m_beta = mk_create("beta", Some("b1"), "Beta rule", "Other project");
    m_beta.concepts = vec!["beta-only".to_string()];
    store.create_memory(m_beta).await.unwrap();

    let alpha_concepts = store.list_memory_concepts("alpha").await.unwrap();
    assert_eq!(alpha_concepts, vec!["ios", "signing", "xcode"]);

    let by_concept = store
        .list_memories(MemoryFilter {
            project_slug: Some("alpha".to_string()),
            concept: Some("IOS".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    let concept_ids: Vec<&str> = by_concept.iter().map(|m| m.id.as_str()).collect();
    assert!(concept_ids.contains(&c1.id.as_str()));
    assert!(concept_ids.contains(&c2.id.as_str()));
    assert_eq!(concept_ids.len(), 2);

    // Updating title/body refreshes FTS5 index immediately.
    store
        .update_memory(
            &c1.id,
            UpdateProjectMemory {
                title: Some("Compress artifacts with zstd".to_string()),
                body: Some("Use zstd level 6 before cache upload.".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let zstd_hits = store
        .search_memories_fts("alpha", "zstd", &[], None, None, 10)
        .await
        .unwrap();
    assert_eq!(zstd_hits.len(), 1);
    assert_eq!(zstd_hits[0].0.id, c1.id);
}

#[tokio::test]
async fn supersedes_auto_demotes_same_project_and_never_crosses_projects() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let mut rx = store.subscribe();

    let mut old_alpha_input = mk_create("alpha", Some("old-rule"), "Old alpha rule", "Legacy way");
    old_alpha_input.recall = MemoryRecallMode::Pinned;
    let old_alpha = store.create_memory(old_alpha_input).await.unwrap();

    let mut old_beta_input = mk_create("beta", Some("old-rule"), "Old beta rule", "Beta active");
    old_beta_input.recall = MemoryRecallMode::Pinned;
    let old_beta = store.create_memory(old_beta_input).await.unwrap();

    let mut target_by_id_input = mk_create(
        "alpha",
        Some("legacy-by-id"),
        "Legacy by ID",
        "Will be replaced",
    );
    target_by_id_input.recall = MemoryRecallMode::Ambient;
    let target_by_id = store.create_memory(target_by_id_input).await.unwrap();

    // Drain initial create events.
    while rx.try_recv().is_ok() {}

    // Creating a new memory in "alpha" that supersedes "old-rule" (slug) and beta's ID:
    // - old_alpha MUST become Hidden
    // - old_beta MUST remain Pinned (strict project isolation!)
    let mut replacement = mk_create("alpha", Some("new-rule"), "New alpha rule", "Modern way");
    replacement.recall = MemoryRecallMode::Pinned;
    replacement.links = vec![
        MemoryLink {
            rel: MemoryLinkRel::Supersedes,
            target: "OLD-RULE".to_string(),
        },
        MemoryLink {
            rel: MemoryLinkRel::Supersedes,
            target: old_beta.id.clone(),
        },
    ];
    let created_new = store.create_memory(replacement).await.unwrap();

    let old_alpha_after = store.get_memory(&old_alpha.id).await.unwrap().unwrap();
    assert_eq!(old_alpha_after.recall, MemoryRecallMode::Hidden);

    let old_beta_after = store.get_memory(&old_beta.id).await.unwrap().unwrap();
    assert_eq!(
        old_beta_after.recall,
        MemoryRecallMode::Pinned,
        "supersedes must NEVER touch memories in another project"
    );

    // Both demoted target and newly created memory emitted HubEvent::MemoryUpdated.
    let mut emitted_ids = Vec::new();
    while let Ok(HubEvent::MemoryUpdated {
        project_slug,
        memory_id,
    }) = rx.try_recv()
    {
        assert_eq!(project_slug, "alpha");
        emitted_ids.push(memory_id);
    }
    assert!(emitted_ids.contains(&old_alpha.id));
    assert!(emitted_ids.contains(&created_new.id));

    // Updating an existing memory to add a Supersedes link (by ID) also auto-demotes.
    store
        .update_memory(
            &created_new.id,
            UpdateProjectMemory {
                links: Some(vec![MemoryLink {
                    rel: MemoryLinkRel::Supersedes,
                    target: target_by_id.id.clone(),
                }]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let by_id_after = store.get_memory(&target_by_id.id).await.unwrap().unwrap();
    assert_eq!(by_id_after.recall, MemoryRecallMode::Hidden);

    // Self-supersedes does NOT hide the memory itself.
    let self_ref = store
        .update_memory(
            &created_new.id,
            UpdateProjectMemory {
                links: Some(vec![MemoryLink {
                    rel: MemoryLinkRel::Supersedes,
                    target: created_new.slug.clone(),
                }]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(self_ref.recall, MemoryRecallMode::Pinned);
}

#[tokio::test]
async fn embeddings_round_trip_staleness_and_project_isolation() {
    let store = SqliteStore::open_in_memory().expect("open store");

    let m1 = store
        .create_memory(mk_create("alpha", Some("m1"), "Memory 1", "Vector body 1"))
        .await
        .unwrap();
    let mut m_hidden = mk_create("alpha", Some("m-hidden"), "Hidden", "Should not embed");
    m_hidden.recall = MemoryRecallMode::Hidden;
    store.create_memory(m_hidden).await.unwrap();
    let m_beta = store
        .create_memory(mk_create("beta", Some("m1"), "Beta 1", "Beta body"))
        .await
        .unwrap();

    // Initially m1 is stale; hidden is excluded from stale list.
    let stale = store
        .list_stale_memories_for_embedding("alpha", "ollama", "nomic-embed-text", 50)
        .await
        .unwrap();
    assert_eq!(stale.len(), 1);
    assert_eq!(stale[0].id, m1.id);

    let vec_norm = l2_normalize(&[1.0, 2.0, 3.0, 4.0]);
    let mk_rec = |project: &str| MemoryEmbeddingRecord {
        memory_id: m1.id.clone(),
        project_slug: project.to_string(),
        provider: "ollama".to_string(),
        model: "nomic-embed-text".to_string(),
        dims: vec_norm.len(),
        content_hash: m1.content_hash.clone(),
        vector: vec_norm.clone(),
        updated_at: String::new(),
    };

    // Cross-project embedding upsert is rejected.
    assert!(matches!(
        store.upsert_memory_embedding(mk_rec("beta")).await,
        Err(BridgeError::InvalidInput(_))
    ));

    // Valid embedding upsert marks `embedded == true` and clears stale queue.
    store
        .upsert_memory_embedding(mk_rec("alpha"))
        .await
        .unwrap();
    assert!(store.get_memory(&m1.id).await.unwrap().unwrap().embedded);

    let embeddings = store.list_memory_embeddings("alpha").await.unwrap();
    assert_eq!(embeddings.len(), 1);
    assert_eq!(embeddings[0].memory_id, m1.id);
    assert!((cosine_similarity(&embeddings[0].vector, &vec_norm) - 1.0).abs() < 1e-6);
    assert_eq!(store.list_memory_embeddings("beta").await.unwrap().len(), 0);
    assert_eq!(
        store
            .list_stale_memories_for_embedding("alpha", "ollama", "nomic-embed-text", 50)
            .await
            .unwrap()
            .len(),
        0
    );

    // Switching model or editing body marks m1 stale again.
    let stale_model = store
        .list_stale_memories_for_embedding("alpha", "ollama", "mxbai-embed-large", 50)
        .await
        .unwrap();
    assert_eq!(stale_model.len(), 1);

    let updated = store
        .update_memory(
            &m1.id,
            UpdateProjectMemory {
                body: Some("Edited vector body 2".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_ne!(updated.content_hash, m1.content_hash);
    assert!(!updated.embedded);
    assert_eq!(
        store
            .list_stale_memories_for_embedding("alpha", "ollama", "nomic-embed-text", 50)
            .await
            .unwrap()
            .len(),
        1
    );

    store.delete_memory_embedding(&m1.id).await.unwrap();
    assert_eq!(
        store.list_memory_embeddings("alpha").await.unwrap().len(),
        0
    );
    assert!(store.get_memory(&m_beta.id).await.unwrap().is_some());
}

#[tokio::test]
async fn recall_telemetry_increments_counts_and_lists_by_run() {
    let store = SqliteStore::open_in_memory().expect("open store");

    let mut m1_in = mk_create("alpha", Some("pin-rule"), "Pinned rule", "Always run fmt");
    m1_in.recall = MemoryRecallMode::Pinned;
    let m1 = store.create_memory(m1_in).await.unwrap();

    let m2 = store
        .create_memory(mk_create(
            "alpha",
            Some("amb-rule"),
            "Ambient rule",
            "Check WAL",
        ))
        .await
        .unwrap();

    let recorded = store
        .record_memory_recalls(vec![
            RecordMemoryRecall {
                project_slug: "alpha".to_string(),
                memory_id: m1.id.clone(),
                memory_title: String::new(), // auto-filled from DB
                memory_slug: String::new(),  // auto-filled from DB
                run_id: Some("run-100".to_string()),
                agent_id: "claude-mac".to_string(),
                recall_mode: MemoryRecallMode::Pinned,
                score: None,
                reason: "pinned".to_string(),
            },
            RecordMemoryRecall {
                project_slug: "alpha".to_string(),
                memory_id: m2.id.clone(),
                memory_title: String::new(),
                memory_slug: String::new(),
                run_id: Some("run-100".to_string()),
                agent_id: "claude-mac".to_string(),
                recall_mode: MemoryRecallMode::Ambient,
                score: Some(0.84),
                reason: "hybrid 0.84".to_string(),
            },
            RecordMemoryRecall {
                project_slug: "alpha".to_string(),
                memory_id: "repo:.bridge/memories/readme.md".to_string(),
                memory_title: "Repo note".to_string(),
                memory_slug: "readme".to_string(),
                run_id: Some("run-100".to_string()),
                agent_id: "claude-mac".to_string(),
                recall_mode: MemoryRecallMode::Ambient,
                score: Some(0.61),
                reason: "lexical".to_string(),
            },
        ])
        .await
        .expect("record recalls");

    assert_eq!(recorded.len(), 3);
    assert_eq!(recorded[0].memory_title, "Pinned rule");
    assert_eq!(recorded[0].memory_slug, "pin-rule");
    assert_eq!(recorded[1].memory_title, "Ambient rule");
    assert_eq!(recorded[2].memory_title, "Repo note");

    // Verify recall_count and last_recalled_at updated on project_memories.
    let m1_after = store.get_memory(&m1.id).await.unwrap().unwrap();
    assert_eq!(m1_after.recall_count, 1);
    assert!(m1_after.last_recalled_at.is_some());

    // Record a second recall of m1 on another run.
    store
        .record_memory_recalls(vec![RecordMemoryRecall {
            project_slug: "alpha".to_string(),
            memory_id: m1.id.clone(),
            memory_title: String::new(),
            memory_slug: String::new(),
            run_id: Some("run-200".to_string()),
            agent_id: "codex-mac".to_string(),
            recall_mode: MemoryRecallMode::Pinned,
            score: None,
            reason: "pinned".to_string(),
        }])
        .await
        .unwrap();
    let m1_twice = store.get_memory(&m1.id).await.unwrap().unwrap();
    assert_eq!(m1_twice.recall_count, 2);

    // list_run_memory_recalls returns exact run trace in order.
    let run_100 = store.list_run_memory_recalls("run-100").await.unwrap();
    assert_eq!(run_100.len(), 3);
    assert_eq!(run_100[0].memory_id, m1.id);
    assert_eq!(run_100[1].score, Some(0.84));
    assert_eq!(run_100[2].memory_slug, "readme");

    // Deleting m2 preserves its historical recall log snapshot for run-100.
    store.delete_memory(&m2.id).await.unwrap();
    let run_100_after_delete = store.list_run_memory_recalls("run-100").await.unwrap();
    assert_eq!(run_100_after_delete.len(), 3);
    assert_eq!(run_100_after_delete[1].memory_title, "Ambient rule");
    assert_eq!(run_100_after_delete[1].memory_slug, "amb-rule");
}

fn mk_recall(
    memory_id: &str,
    run_id: &str,
    recall_mode: MemoryRecallMode,
    score: Option<f64>,
    reason: &str,
) -> RecordMemoryRecall {
    RecordMemoryRecall {
        project_slug: "alpha".to_string(),
        memory_id: memory_id.to_string(),
        memory_title: String::new(),
        memory_slug: String::new(),
        run_id: Some(run_id.to_string()),
        agent_id: "claude-mac".to_string(),
        recall_mode,
        score,
        reason: reason.to_string(),
    }
}

async fn recall_count_of(store: &SqliteStore, id: &str) -> u64 {
    store.get_memory(id).await.unwrap().unwrap().recall_count
}

#[tokio::test]
async fn record_memory_recalls_deduplicates_run_memory_pairs_without_double_counting() {
    let store = SqliteStore::open_in_memory().expect("open store");

    let mut m_pin_in = mk_create("alpha", Some("pin-rule"), "Pinned rule", "Always run fmt");
    m_pin_in.recall = MemoryRecallMode::Pinned;
    let m_pin = store.create_memory(m_pin_in).await.unwrap();
    let m_amb = store
        .create_memory(mk_create(
            "alpha",
            Some("amb-rule"),
            "Ambient rule",
            "Check WAL",
        ))
        .await
        .unwrap();

    // Attempt 1 (resumed session): logs only ambient m_amb for run-retry-1.
    let attempt1 = store
        .record_memory_recalls(vec![mk_recall(
            &m_amb.id,
            "run-retry-1",
            MemoryRecallMode::Ambient,
            Some(0.65),
            "attempt-1",
        )])
        .await
        .expect("record attempt 1");
    assert_eq!(attempt1.len(), 1);
    assert_eq!(recall_count_of(&store, &m_amb.id).await, 1);
    assert_eq!(recall_count_of(&store, &m_pin.id).await, 0);

    // Attempt 2 (cold retry after session_missing): logs m_pin + re-recalled m_amb for same run_id.
    let attempt2 = store
        .record_memory_recalls(vec![
            mk_recall(
                &m_pin.id,
                "run-retry-1",
                MemoryRecallMode::Pinned,
                None,
                "pinned",
            ),
            mk_recall(
                &m_amb.id,
                "run-retry-1",
                MemoryRecallMode::Ambient,
                Some(0.88),
                "cold-retry",
            ),
        ])
        .await
        .expect("record attempt 2");
    assert_eq!(attempt2.len(), 2);

    // Trace has 2 rows (no duplicate m_amb row), and m_amb's row was updated in place.
    let trace = store.list_run_memory_recalls("run-retry-1").await.unwrap();
    assert_eq!(trace.len(), 2, "expected deduped trace rows: {trace:?}");
    let amb_row = trace.iter().find(|e| e.memory_id == m_amb.id).unwrap();
    assert_eq!(amb_row.id, attempt1[0].id);
    assert_eq!(amb_row.score, Some(0.88));
    assert_eq!(amb_row.reason, "cold-retry");
    assert!(
        trace
            .iter()
            .any(|e| e.memory_id == m_pin.id && e.recall_mode == MemoryRecallMode::Pinned)
    );
    assert_eq!(recall_count_of(&store, &m_amb.id).await, 1);
    assert_eq!(recall_count_of(&store, &m_pin.id).await, 1);

    // Duplicate `(run_id, memory_id)` within the same batch also deduplicates and increments once.
    let same_batch = store
        .record_memory_recalls(vec![
            mk_recall(
                &m_amb.id,
                "run-same-batch",
                MemoryRecallMode::Ambient,
                Some(0.70),
                "first",
            ),
            mk_recall(
                &m_amb.id,
                "run-same-batch",
                MemoryRecallMode::Ambient,
                Some(0.91),
                "second",
            ),
        ])
        .await
        .expect("record same-batch duplicate");
    assert_eq!(same_batch.len(), 1);
    assert_eq!(same_batch[0].score, Some(0.91));
    assert_eq!(same_batch[0].reason, "second");
    assert_eq!(
        store
            .list_run_memory_recalls("run-same-batch")
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(recall_count_of(&store, &m_amb.id).await, 2);
}

#[tokio::test]
async fn settings_defaults_persistence_validation_and_repo_overrides() {
    let store = SqliteStore::open_in_memory().expect("open store");

    let defaults = store.get_memory_settings("Alpha").await.unwrap();
    assert_eq!(defaults.project_slug, "alpha");
    assert_eq!(defaults.pinned_char_budget, DEFAULT_PINNED_CHAR_BUDGET);
    assert_eq!(defaults.pinned_token_budget(), DEFAULT_PINNED_TOKEN_BUDGET);
    assert_eq!(defaults.ambient_char_budget, 4_000);
    assert_eq!(defaults.ambient_top_k, 5);
    assert_eq!(defaults.min_similarity_bps, 3_500);
    assert!(defaults.require_pin_approval);
    assert_eq!(
        defaults.auto_capture_policy,
        MemoryAutoCapturePolicy::AgentDiscretion
    );
    assert_eq!(
        defaults.auto_capture_max_per_turn,
        DEFAULT_AUTO_CAPTURE_MAX_PER_TURN
    );
    assert!(!defaults.mirror_to_disk);
    assert_eq!(defaults.embedding_provider, None);
    assert_eq!(defaults.embedding_model, None);

    let saved = store
        .upsert_memory_settings(
            "alpha",
            UpdateProjectMemorySettings {
                pinned_char_budget: Some(50_000),
                ambient_char_budget: Some(5_500),
                ambient_top_k: Some(8),
                min_similarity_bps: Some(4_000),
                require_pin_approval: Some(false),
                auto_capture_policy: Some(MemoryAutoCapturePolicy::RequireApproval),
                auto_capture_max_per_turn: Some(4),
                mirror_to_disk: Some(true),
                embedding_provider: Some(Some("ollama".to_string())),
                embedding_model: Some(Some("nomic-embed-text".to_string())),
            },
        )
        .await
        .expect("upsert settings");
    assert_ne!(saved.updated_at, "");
    assert_eq!(saved.pinned_char_budget, 50_000);
    assert_eq!(saved.pinned_token_budget(), 12_500);
    assert!(!saved.require_pin_approval);
    assert_eq!(
        saved.auto_capture_policy,
        MemoryAutoCapturePolicy::RequireApproval
    );
    assert_eq!(saved.auto_capture_max_per_turn, 4);
    assert!(saved.mirror_to_disk);

    let loaded = store.get_memory_settings("alpha").await.unwrap();
    assert_eq!(loaded, saved);

    // Other projects remain unaffected at defaults.
    let beta_defaults = store.get_memory_settings("beta").await.unwrap();
    assert_eq!(beta_defaults.pinned_char_budget, DEFAULT_PINNED_CHAR_BUDGET);
    assert!(beta_defaults.require_pin_approval);
    assert_eq!(
        beta_defaults.auto_capture_policy,
        MemoryAutoCapturePolicy::AgentDiscretion
    );
    assert_eq!(
        beta_defaults.auto_capture_max_per_turn,
        DEFAULT_AUTO_CAPTURE_MAX_PER_TURN
    );
    assert!(!beta_defaults.mirror_to_disk);

    // Out-of-bounds settings rejected.
    for bad in [
        UpdateProjectMemorySettings {
            pinned_char_budget: Some(100),
            ..Default::default()
        },
        UpdateProjectMemorySettings {
            pinned_char_budget: Some(MAX_PINNED_CHAR_BUDGET + 1),
            ..Default::default()
        },
        UpdateProjectMemorySettings {
            auto_capture_max_per_turn: Some(MAX_AUTO_CAPTURE_MAX_PER_TURN + 1),
            ..Default::default()
        },
    ] {
        assert!(matches!(
            store.upsert_memory_settings("alpha", bad).await,
            Err(BridgeError::InvalidInput(_))
        ));
    }
}

#[tokio::test]
async fn legacy_memory_settings_schema_migrates_idempotently_via_store_open() {
    let db_path = std::env::temp_dir().join(format!(
        "bridge-m3-legacy-settings-{}.db",
        uuid::Uuid::new_v4()
    ));

    {
        let conn = rusqlite::Connection::open(&db_path).expect("open raw sqlite");
        conn.execute_batch(
            "CREATE TABLE project_memory_settings (
                project_slug TEXT PRIMARY KEY NOT NULL,
                pinned_char_budget INTEGER NOT NULL DEFAULT 4000,
                ambient_char_budget INTEGER NOT NULL DEFAULT 4000,
                ambient_top_k INTEGER NOT NULL DEFAULT 5,
                min_similarity_bps INTEGER NOT NULL DEFAULT 3500,
                require_pin_approval INTEGER NOT NULL DEFAULT 1,
                mirror_to_disk INTEGER NOT NULL DEFAULT 0,
                embedding_provider TEXT,
                embedding_model TEXT,
                updated_at TEXT NOT NULL
            );
            INSERT INTO project_memory_settings (
                project_slug, pinned_char_budget, ambient_char_budget, ambient_top_k,
                min_similarity_bps, require_pin_approval, mirror_to_disk,
                embedding_provider, embedding_model, updated_at
            ) VALUES (
                'alpha', 8000, 4000, 5, 3500, 1, 0, NULL, NULL, '2026-12-30T00:00:00Z'
            );",
        )
        .expect("seed legacy schema");
    }

    {
        let store = SqliteStore::open(&db_path).expect("migrate legacy store");
        let alpha = store.get_memory_settings("alpha").await.unwrap();
        assert_eq!(alpha.pinned_char_budget, 8_000);
        assert_eq!(
            alpha.auto_capture_policy,
            MemoryAutoCapturePolicy::AgentDiscretion
        );
        assert_eq!(alpha.auto_capture_max_per_turn, 2);

        assert!(matches!(
            store
                .upsert_memory_settings(
                    "alpha",
                    UpdateProjectMemorySettings {
                        auto_capture_max_per_turn: Some(0),
                        ..Default::default()
                    },
                )
                .await,
            Err(BridgeError::InvalidInput(_))
        ));

        let updated = store
            .upsert_memory_settings(
                "alpha",
                UpdateProjectMemorySettings {
                    auto_capture_policy: Some(MemoryAutoCapturePolicy::Disabled),
                    auto_capture_max_per_turn: Some(1),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(updated.pinned_char_budget, 8_000);
        assert_eq!(
            updated.auto_capture_policy,
            MemoryAutoCapturePolicy::Disabled
        );
        assert_eq!(updated.auto_capture_max_per_turn, 1);

        let fresh_beta = store.get_memory_settings("beta").await.unwrap();
        assert_eq!(fresh_beta.pinned_char_budget, DEFAULT_PINNED_CHAR_BUDGET);
    }

    // Second open must be idempotent and preserve updated M3 settings.
    {
        let reopened = SqliteStore::open(&db_path).expect("reopen migrated store");
        let alpha = reopened.get_memory_settings("alpha").await.unwrap();
        assert_eq!(alpha.pinned_char_budget, 8_000);
        assert_eq!(alpha.auto_capture_policy, MemoryAutoCapturePolicy::Disabled);
        assert_eq!(alpha.auto_capture_max_per_turn, 1);
    }

    let _ = std::fs::remove_file(&db_path);
    let _ = std::fs::remove_file(db_path.with_extension("db-wal"));
    let _ = std::fs::remove_file(db_path.with_extension("db-shm"));
}

#[tokio::test]
async fn checkpoint_playbook_persistence_and_pinned_budget_decision_card() {
    let store = SqliteStore::open_in_memory().expect("open store");

    let cp_sections = CheckpointSections {
        goal: "Deliver M3 checkpoints".to_string(),
        current_state: "Core store ready".to_string(),
        key_decisions: vec!["10K token pinned budget".to_string()],
        touched_files: vec!["crates/bridge-core/src/memory.rs".to_string()],
        open_risks: vec!["Keep legacy DBs compatible".to_string()],
        next_steps: vec!["Wire MCP checkpoint tool".to_string()],
    };
    let mut cp_in = mk_create(
        "alpha",
        Some(&normalize_checkpoint_slug("Milestone M3").unwrap()),
        "Checkpoint: Milestone M3",
        &format_checkpoint_body(&cp_sections),
    );
    cp_in.kind = "checkpoint".to_string();
    cp_in.triggers = build_checkpoint_triggers(
        "Milestone M3",
        &cp_sections.touched_files,
        Some("ms-3"),
        None,
        Some("th-1"),
        &[],
    );
    let cp_saved = store.create_memory(cp_in).await.expect("create checkpoint");
    assert_eq!(cp_saved.kind, "checkpoint");
    assert_eq!(cp_saved.slug, "checkpoint-milestone-m3");
    assert_eq!(parse_checkpoint_sections(&cp_saved.body), cp_sections);

    let pb_sections = PlaybookSections {
        symptom: "Lock contention error".to_string(),
        root_cause: "Missing WAL pragma".to_string(),
        diagnostic_steps: vec!["Check PRAGMA journal_mode".to_string()],
        fix_pattern: "Set WAL + busy_timeout".to_string(),
        regression_tests: vec!["memories_tests".to_string()],
    };
    let mut pb_in = mk_create(
        "alpha",
        Some(&normalize_playbook_slug("SQLite Lock Contention").unwrap()),
        "Playbook: SQLite Lock Contention",
        &format_playbook_body(&pb_sections),
    );
    pb_in.kind = "playbook".to_string();
    let pb_saved = store.create_memory(pb_in).await.expect("create playbook");
    assert_eq!(pb_saved.kind, "playbook");
    assert_eq!(parse_playbook_sections(&pb_saved.body), pb_sections);

    // Verify decision card built by build_pinned_budget_decision_request persists cleanly.
    let mut existing_in = mk_create(
        "alpha",
        Some("existing-low"),
        "Existing low priority rule",
        &"Rule detail ".repeat(50),
    );
    existing_in.recall = MemoryRecallMode::Pinned;
    existing_in.priority = 20;
    let existing = store.create_memory(existing_in).await.unwrap();

    let mut cand_in = mk_create(
        "alpha",
        Some("new-high"),
        "New high priority rule",
        &"Important rule ".repeat(40),
    );
    cand_in.recall = MemoryRecallMode::Ambient;
    cand_in.confidence = MemoryConfidence::NeedsReview;
    cand_in.priority = 95;
    let candidate = store.create_memory(cand_in).await.unwrap();

    let check = evaluate_pinned_budget(
        std::slice::from_ref(&existing),
        None,
        &candidate.title,
        &candidate.body,
        800,
    );
    assert!(check.exceeds_budget);
    assert_eq!(check.recommended_eviction_ids, vec![existing.id.clone()]);

    let req = build_pinned_budget_decision_request("alpha", "claude-mac", &candidate, &check);
    let created_card = store
        .create_approval(req)
        .await
        .expect("persist pinned budget decision card");
    assert_eq!(created_card.kind, ApprovalKind::Decision);
    assert_eq!(created_card.action_kind, PINNED_BUDGET_DECISION_ACTION_KIND);
    assert_eq!(created_card.options.len(), 4);
}

#[tokio::test]
async fn repo_memory_overrides_crud_and_events() {
    let store = SqliteStore::open_in_memory().expect("open store");
    let mut rx = store.subscribe();
    let ov = store
        .upsert_repo_memory_override(UpsertRepoMemoryOverride {
            project_slug: "alpha".to_string(),
            repo_path: ".bridge/memories/build-rule.md".to_string(),
            recall_mode: Some(MemoryRecallMode::Hidden),
            priority: Some(10),
            updated_by: "zane".to_string(),
        })
        .await
        .expect("upsert override");
    assert_eq!(ov.recall_mode, Some(MemoryRecallMode::Hidden));
    assert_eq!(ov.priority, Some(10));
    assert_eq!(
        rx.try_recv().expect("upsert override memory_updated event"),
        HubEvent::MemoryUpdated {
            project_slug: "alpha".to_string(),
            memory_id: "repo:alpha:build-rule".to_string(),
        }
    );

    let list_alpha = store.list_repo_memory_overrides("alpha").await.unwrap();
    assert_eq!(list_alpha.len(), 1);
    assert_eq!(list_alpha[0].repo_path, ".bridge/memories/build-rule.md");
    assert_eq!(
        store
            .list_repo_memory_overrides("beta")
            .await
            .unwrap()
            .len(),
        0
    );

    assert!(
        store
            .delete_repo_memory_override("alpha", ".bridge/memories/build-rule.md")
            .await
            .unwrap()
    );
    assert_eq!(
        rx.try_recv().expect("delete override memory_updated event"),
        HubEvent::MemoryUpdated {
            project_slug: "alpha".to_string(),
            memory_id: "repo:alpha:build-rule".to_string(),
        }
    );
    assert!(
        !store
            .delete_repo_memory_override("alpha", ".bridge/memories/build-rule.md")
            .await
            .unwrap()
    );
    assert!(
        rx.try_recv().is_err(),
        "deleting a non-existent repo override must not emit an event"
    );
}

#[tokio::test]
async fn markdown_export_and_reimport_round_trip_through_sqlite() {
    let store = SqliteStore::open_in_memory().expect("open store");

    let mut input = mk_create(
        "alpha",
        Some("sql-wal-rule"),
        "SQLite WAL concurrency: busy_timeout",
        "Always open SQLite with WAL mode and busy_timeout = 5000.\n\nNever hold locks across awaits.",
    );
    input.recall = MemoryRecallMode::Pinned;
    input.kind = "architecture".to_string();
    input.concepts = vec!["sqlite".to_string(), "wal".to_string()];
    input.triggers = vec!["SQLITE_BUSY".to_string(), "rusqlite".to_string()];
    input.scope = MemoryScope {
        agents: vec!["claude-mac".to_string()],
        modes: vec![SkillMode::Build, SkillMode::Review],
    };
    input.links = vec![MemoryLink {
        rel: MemoryLinkRel::Evidence,
        target: "PR#77".to_string(),
    }];
    input.meta.insert("layer".to_string(), json!("storage"));

    let saved = store.create_memory(input).await.unwrap();
    let exported_md = render_memory_markdown(&saved);
    let parsed = parse_memory_markdown(&exported_md, None).expect("parse exported markdown");
    let reimport = parsed.into_create_input("beta", MemorySource::Import, "importer", None);
    let imported = store
        .create_memory(reimport)
        .await
        .expect("reimport into beta");

    assert_eq!(imported.slug, saved.slug);
    assert_eq!(imported.title, saved.title);
    assert_eq!(imported.body, saved.body);
    assert_eq!(imported.recall, saved.recall);
    assert_eq!(imported.kind, saved.kind);
    assert_eq!(imported.concepts, saved.concepts);
    assert_eq!(imported.triggers, saved.triggers);
    assert_eq!(imported.scope, saved.scope);
    assert_eq!(imported.priority, saved.priority);
    assert_eq!(imported.links, saved.links);
    assert_eq!(imported.meta, saved.meta);
    assert_eq!(imported.content_hash, saved.content_hash);
}
