#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::str::FromStr;

use serde_json::json;

use super::*;
use crate::skill::SkillMode;

fn sample_memory(id: &str, slug: &str, title: &str, body: &str) -> ProjectMemory {
    let concepts = vec!["ios".to_string(), "xcode".to_string()];
    let triggers = vec!["derivedDataPath".to_string(), "xcodebuild".to_string()];
    let kind = "workflow".to_string();
    let content_hash = compute_memory_content_hash(title, &kind, &concepts, &triggers, body);
    ProjectMemory {
        id: id.to_string(),
        project_slug: "mobile-app".to_string(),
        slug: slug.to_string(),
        title: title.to_string(),
        body: body.to_string(),
        recall: MemoryRecallMode::Pinned,
        kind,
        concepts,
        triggers,
        scope: MemoryScope {
            agents: vec!["mac-builder".to_string()],
            modes: vec![SkillMode::Build, SkillMode::Review],
        },
        priority: 90,
        source: MemorySource::Human,
        repo_path: Some(".bridge/memories/ios-derived-data.md".to_string()),
        author_id: "zane".to_string(),
        confidence: MemoryConfidence::Confirmed,
        links: vec![
            MemoryLink {
                rel: MemoryLinkRel::Supersedes,
                target: "old-xcode-notes".to_string(),
            },
            MemoryLink {
                rel: MemoryLinkRel::Evidence,
                target: "PR#128".to_string(),
            },
        ],
        meta: BTreeMap::from([
            ("ticket".to_string(), json!("OPS-42")),
            ("verified".to_string(), json!(true)),
            ("retries".to_string(), json!(3)),
            ("tags".to_string(), json!(["release", "ci"])),
        ]),
        content_hash,
        recall_count: 12,
        last_recalled_at: Some("2026-12-30T10:00:00Z".to_string()),
        embedded: true,
        created_at: "2026-12-29T00:00:00Z".to_string(),
        updated_at: "2026-12-30T00:00:00Z".to_string(),
    }
}

#[test]
fn enum_display_and_from_str_round_trip() {
    for mode in MemoryRecallMode::ALL {
        let s = mode.to_string();
        assert_eq!(s, mode.as_str());
        assert_eq!(MemoryRecallMode::from_str(&s).unwrap(), mode);
        assert_eq!(
            MemoryRecallMode::from_str(&s.to_ascii_uppercase()).unwrap(),
            mode
        );
    }
    assert!(MemoryRecallMode::from_str("bogus").is_err());

    for source in MemorySource::ALL {
        let s = source.to_string();
        assert_eq!(MemorySource::from_str(&s).unwrap(), source);
    }
    assert!(MemorySource::from_str("external").is_err());

    for conf in MemoryConfidence::ALL {
        let s = conf.to_string();
        assert_eq!(MemoryConfidence::from_str(&s).unwrap(), conf);
    }
    assert_eq!(
        MemoryConfidence::from_str("needs-review").unwrap(),
        MemoryConfidence::NeedsReview
    );
    assert!(MemoryConfidence::from_str("maybe").is_err());

    for rel in MemoryLinkRel::ALL {
        let s = rel.to_string();
        assert_eq!(MemoryLinkRel::from_str(&s).unwrap(), rel);
    }
    assert_eq!(
        MemoryLinkRel::from_str("relates-to").unwrap(),
        MemoryLinkRel::RelatesTo
    );
    assert!(MemoryLinkRel::from_str("blocks").is_err());
}

#[test]
fn scope_matches_agents_and_modes_correctly() {
    let empty = MemoryScope::default();
    assert!(empty.is_empty());
    assert!(empty.matches(None, None));
    assert!(empty.matches(Some("opus"), Some(SkillMode::Build)));

    let scoped = MemoryScope {
        agents: vec!["claude-mac".to_string(), "codex-mac".to_string()],
        modes: vec![SkillMode::Build, SkillMode::Review],
    };
    assert!(!scoped.is_empty());
    assert!(scoped.matches(Some("CLAUDE-MAC"), Some(SkillMode::Build)));
    assert!(scoped.matches(Some("codex-mac"), Some(SkillMode::Review)));
    assert!(!scoped.matches(Some("other-agent"), Some(SkillMode::Build)));
    assert!(!scoped.matches(Some("claude-mac"), Some(SkillMode::Plan)));
    assert!(scoped.matches(None, Some(SkillMode::Build)));
    assert!(scoped.matches(Some("claude-mac"), None));
    assert!(scoped.matches(None, None));
}

#[test]
fn markdown_yaml_round_trip_preserves_all_fields_and_multiline_body() {
    let original = sample_memory(
        "mem-1",
        "ios-release-derived-data",
        "Note: Always isolate Release iOS derivedDataPath (#42)",
        "Line one with `---` inline.\n\n---\n\nSecond paragraph after horizontal rule.\n- Bullet 1\n- Bullet 2",
    );

    let rendered = render_memory_markdown(&original);
    assert!(rendered.starts_with("---\nschema: bridge-memory/v1\n"));

    let parsed = parse_memory_markdown(&rendered, None).expect("round-trip parse");
    assert_eq!(parsed.slug, original.slug);
    assert_eq!(parsed.title, original.title);
    assert_eq!(parsed.body, original.body);
    assert_eq!(parsed.recall, original.recall);
    assert_eq!(parsed.kind, original.kind);
    assert_eq!(parsed.priority, original.priority);
    assert_eq!(parsed.confidence, original.confidence);
    assert_eq!(parsed.source, Some(original.source));
    assert_eq!(parsed.author_id.as_deref(), Some("zane"));
    assert_eq!(parsed.concepts, original.concepts);
    assert_eq!(parsed.triggers, original.triggers);
    assert_eq!(parsed.scope, original.scope);
    assert_eq!(parsed.links, original.links);
    assert_eq!(parsed.meta, original.meta);
    assert_eq!(parsed.content_hash, original.content_hash);
}

#[test]
fn markdown_parser_handles_inline_flow_syntax_comments_and_fallback_slug() {
    let md = "\u{feff}---\n\
schema: bridge-memory/v1\n\
title: 'SQLite WAL tuning: busy_timeout'\n\
recall: ambient # default retrieval\n\
kind: custom:db-tuning\n\
priority: 75 # important\n\
confidence: inferred\n\
concepts: [SQLite, 'WAL', \"busy-timeout\"]\n\
triggers: [\"SQLITE_BUSY\", \"busy_timeout, lock\"]\n\
scope: { agents: [Backend-Agent], modes: [build, health-check] }\n\
links: [{ rel: relates_to, target: storage-layer }, { rel: evidence, target: \"PR#99\" }]\n\
meta: {\"owner\": \"core\", \"limit\": 5000}\n\
---\n\
Always configure `PRAGMA busy_timeout = 5000;`.\n";

    let parsed = parse_memory_markdown(md, Some(".bridge/memories/wal-tuning.md")).unwrap();
    assert_eq!(parsed.slug, "wal-tuning");
    assert_eq!(parsed.title, "SQLite WAL tuning: busy_timeout");
    assert_eq!(parsed.recall, MemoryRecallMode::Ambient);
    assert_eq!(parsed.kind, "custom:db-tuning");
    assert_eq!(parsed.priority, 75);
    assert_eq!(parsed.confidence, MemoryConfidence::Inferred);
    assert_eq!(parsed.concepts, vec!["busy-timeout", "sqlite", "wal"]);
    assert_eq!(parsed.triggers, vec!["SQLITE_BUSY", "busy_timeout, lock"]);
    assert_eq!(parsed.scope.agents, vec!["backend-agent"]);
    assert_eq!(
        parsed.scope.modes,
        vec![SkillMode::Build, SkillMode::HealthCheck]
    );
    assert_eq!(parsed.links.len(), 2);
    assert_eq!(parsed.links[0].rel, MemoryLinkRel::RelatesTo);
    assert_eq!(parsed.links[0].target, "storage-layer");
    assert_eq!(parsed.links[1].rel, MemoryLinkRel::Evidence);
    assert_eq!(parsed.links[1].target, "PR#99");
    assert_eq!(parsed.meta.get("owner"), Some(&json!("core")));
    assert_eq!(parsed.meta.get("limit"), Some(&json!(5000)));
}

#[test]
fn markdown_parser_and_validator_redact_secrets_unconditionally() {
    let secret_token = "ghp_1234567890abcdefghijklmnopqrstuvwxyzABCD";
    let md = format!(
        "---\n\
         schema: bridge-memory/v1\n\
         title: Auth note with {secret_token}\n\
         kind: gotcha\n\
         meta:\n  example: \"API_KEY=supersecretvalue123456789\"\n\
         ---\n\
         Never commit Bearer {secret_token} or https://admin:hunter2pass@example.com/db.\n"
    );

    let parsed = parse_memory_markdown(&md, None).unwrap();
    assert!(!parsed.title.contains(secret_token), "title leaked secret");
    assert!(!parsed.body.contains(secret_token), "body leaked secret");
    assert!(!parsed.body.contains("hunter2pass"), "url password leaked");
    assert!(
        !parsed.meta["example"]
            .as_str()
            .unwrap()
            .contains("supersecretvalue123456789"),
        "meta leaked secret"
    );
}

#[test]
fn validate_memory_links_and_meta_keys_redact_secrets() {
    let ghp_secret = "ghp_1234567890abcdefghijklmnopqrstuvwxyzABCD";
    let brg_secret = "brg_0123456789abcdef0123456789abcdef0123456789abcdef";

    let links = vec![
        MemoryLink {
            rel: MemoryLinkRel::Evidence,
            target: format!("https://admin:hunter2pass@example.com/ci?token={ghp_secret}"),
        },
        MemoryLink {
            rel: MemoryLinkRel::RelatesTo,
            target: format!("note-{brg_secret}"),
        },
        MemoryLink {
            rel: MemoryLinkRel::Supersedes,
            target: "old-xcode-notes".to_string(),
        },
        MemoryLink {
            rel: MemoryLinkRel::Evidence,
            target: "PR#128".to_string(),
        },
    ];

    let mut meta = BTreeMap::new();
    meta.insert(format!("top_{ghp_secret}"), json!("ok"));
    meta.insert(
        "nested".to_string(),
        json!({
            format!("inner_{brg_secret}"): format!("Bearer {ghp_secret}"),
            "safe_key": "safe_val"
        }),
    );

    let spec = validate_memory_spec(
        Some("link-and-meta-scrub"),
        "Secret scrubbing coverage",
        "Verify links and metadata keys are scrubbed.",
        "gotcha",
        &[],
        &[],
        &MemoryScope::default(),
        50,
        &links,
        &meta,
    )
    .expect("validate spec with links and meta secrets");

    let links_json = serde_json::to_string(&spec.links).unwrap();
    assert!(
        !links_json.contains("hunter2pass"),
        "url password leaked in links"
    );
    assert!(
        !links_json.contains(ghp_secret),
        "ghp token leaked in links"
    );
    assert!(
        !links_json.contains(brg_secret),
        "brg token leaked in links"
    );
    assert!(
        spec.links
            .iter()
            .any(|l| l.rel == MemoryLinkRel::Supersedes && l.target == "old-xcode-notes"),
        "normal slug target must be preserved"
    );
    assert!(
        spec.links
            .iter()
            .any(|l| l.rel == MemoryLinkRel::Evidence && l.target == "PR#128"),
        "normal PR evidence target must be preserved"
    );

    let meta_json = serde_json::to_string(&spec.meta).unwrap();
    assert!(
        !meta_json.contains(ghp_secret),
        "ghp token leaked in meta keys/values"
    );
    assert!(
        !meta_json.contains(brg_secret),
        "brg token leaked in nested meta keys"
    );
    assert_eq!(spec.meta["nested"]["safe_key"], json!("safe_val"));

    // Markdown export / re-parse also scrubs links[].target and meta keys.
    let md = format!(
        "---\n\
schema: bridge-memory/v1\n\
title: Link scrub check\n\
links:\n  \
- rel: evidence\n    \
target: \"https://user:s3cr3tpass@example.com/run/{ghp_secret}\"\n\
meta:\n  \
\"{brg_secret}\": \"value\"\n\
---\n\
Body text.\n"
    );
    let parsed = parse_memory_markdown(&md, None).expect("parse md with secret link/meta key");
    let parsed_links = serde_json::to_string(&parsed.links).unwrap();
    let parsed_meta = serde_json::to_string(&parsed.meta).unwrap();
    assert!(!parsed_links.contains("s3cr3tpass"));
    assert!(!parsed_links.contains(ghp_secret));
    assert!(!parsed_meta.contains(brg_secret));
}

#[test]
fn markdown_parser_rejects_bad_schema_unterminated_frontmatter_and_invalid_fields() {
    assert!(
        parse_memory_markdown("---\nschema: bridge-memory/v99\ntitle: X\n---\nBody", None).is_err()
    );
    assert!(parse_memory_markdown("---\ntitle: Unterminated\nBody", None).is_err());
    assert!(parse_memory_markdown("---\ntitle: Bad kind\nkind: bogus\n---\nBody", None).is_err());
    assert!(parse_memory_markdown("---\ntitle: Bad prio\npriority: 101\n---\nBody", None).is_err());
    assert!(
        parse_memory_markdown("---\nslug: ../escape\ntitle: Bad slug\n---\nBody", None).is_err()
    );

    let too_many_concepts: Vec<String> = (0..=MAX_MEMORY_CONCEPTS)
        .map(|i| format!("concept-{i}"))
        .collect();
    assert!(normalize_memory_concepts(&too_many_concepts).is_err());

    let long_concept = vec!["a".repeat(MAX_MEMORY_CONCEPT_CHARS + 1)];
    assert!(normalize_memory_concepts(&long_concept).is_err());

    let too_long_title = "T".repeat(MAX_MEMORY_TITLE_CHARS + 1);
    assert!(
        validate_memory_spec(
            None,
            &too_long_title,
            "Body",
            "decision",
            &[],
            &[],
            &MemoryScope::default(),
            50,
            &[],
            &BTreeMap::new(),
        )
        .is_err()
    );

    let too_long_body = "B".repeat(MAX_MEMORY_BODY_CHARS + 1);
    assert!(
        validate_memory_spec(
            None,
            "Title",
            &too_long_body,
            "decision",
            &[],
            &[],
            &MemoryScope::default(),
            50,
            &[],
            &BTreeMap::new(),
        )
        .is_err()
    );
}

#[test]
fn vector_encode_decode_l2_normalize_and_cosine_similarity() {
    let raw = vec![3.0_f32, 4.0, 0.0, -5.0];
    let bytes = encode_vector_f32(&raw);
    assert_eq!(bytes.len(), raw.len() * 4);
    let decoded = decode_vector_f32(&bytes).unwrap();
    assert_eq!(decoded, raw);

    // Bad byte length rejected.
    assert!(decode_vector_f32(&[1, 2, 3]).is_err());
    // NaN rejected on decode.
    assert!(decode_vector_f32(&f32::NAN.to_le_bytes()).is_err());

    // L2 normalization gives unit length.
    let norm = l2_normalize(&[3.0, 4.0]);
    assert!((norm[0] - 0.6).abs() < 1e-6);
    assert!((norm[1] - 0.8).abs() < 1e-6);
    let mag: f32 = norm.iter().map(|v| v * v).sum::<f32>().sqrt();
    assert!((mag - 1.0).abs() < 1e-6);

    // Zero vector stays zero.
    assert_eq!(l2_normalize(&[0.0, 0.0]), vec![0.0, 0.0]);

    // Cosine similarity accuracy.
    let sim_same = cosine_similarity(&[1.0, 2.0, 3.0], &[2.0, 4.0, 6.0]);
    assert!((sim_same - 1.0).abs() < 1e-9);

    let sim_ortho = cosine_similarity(&[1.0, 0.0, 0.0], &[0.0, 1.0, 0.0]);
    assert!(sim_ortho.abs() < 1e-9);

    let sim_opp = cosine_similarity(&[1.0, -2.0], &[-1.0, 2.0]);
    assert!((sim_opp + 1.0).abs() < 1e-9);

    assert_eq!(cosine_similarity(&[1.0], &[1.0, 2.0]), 0.0);
    assert_eq!(cosine_similarity(&[], &[]), 0.0);
    assert_eq!(cosine_similarity(&[0.0, 0.0], &[1.0, 0.0]), 0.0);
}

#[test]
fn settings_patch_enforces_bounds_and_defaults() {
    let defaults = ProjectMemorySettings::default_for_project("Bridge");
    assert_eq!(defaults.project_slug, "bridge");
    assert_eq!(defaults.pinned_char_budget, DEFAULT_PINNED_CHAR_BUDGET);
    assert_eq!(defaults.pinned_char_budget, 40_000);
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

    let updated = apply_memory_settings_patch(
        defaults.clone(),
        &UpdateProjectMemorySettings {
            pinned_char_budget: Some(50_000),
            ambient_char_budget: Some(5_000),
            ambient_top_k: Some(8),
            min_similarity_bps: Some(4_200),
            require_pin_approval: Some(false),
            auto_capture_policy: Some(MemoryAutoCapturePolicy::RequireApproval),
            auto_capture_max_per_turn: Some(4),
            mirror_to_disk: Some(true),
            embedding_provider: Some(Some("Ollama".to_string())),
            embedding_model: Some(Some("nomic-embed-text".to_string())),
        },
    )
    .unwrap();
    assert_eq!(updated.pinned_char_budget, 50_000);
    assert_eq!(updated.pinned_token_budget(), 12_500);
    assert_eq!(
        updated.auto_capture_policy,
        MemoryAutoCapturePolicy::RequireApproval
    );
    assert_eq!(updated.auto_capture_max_per_turn, 4);
    assert_eq!(updated.embedding_provider.as_deref(), Some("ollama"));
    assert_eq!(updated.embedding_model.as_deref(), Some("nomic-embed-text"));
    assert!(!updated.require_pin_approval);
    assert!(updated.mirror_to_disk);

    let clear_patch: UpdateProjectMemorySettings =
        serde_json::from_str(r#"{"embedding_provider": null, "embedding_model": ""}"#).unwrap();
    let cleared = apply_memory_settings_patch(updated, &clear_patch).unwrap();
    assert_eq!(cleared.embedding_provider, None);
    assert_eq!(cleared.embedding_model, None);

    for bad in [
        UpdateProjectMemorySettings {
            pinned_char_budget: Some(499),
            ..Default::default()
        },
        UpdateProjectMemorySettings {
            pinned_char_budget: Some(MAX_PINNED_CHAR_BUDGET + 1),
            ..Default::default()
        },
        UpdateProjectMemorySettings {
            auto_capture_max_per_turn: Some(0),
            ..Default::default()
        },
        UpdateProjectMemorySettings {
            auto_capture_max_per_turn: Some(MAX_AUTO_CAPTURE_MAX_PER_TURN + 1),
            ..Default::default()
        },
        UpdateProjectMemorySettings {
            ambient_top_k: Some(21),
            ..Default::default()
        },
        UpdateProjectMemorySettings {
            min_similarity_bps: Some(9_600),
            ..Default::default()
        },
    ] {
        assert!(apply_memory_settings_patch(defaults.clone(), &bad).is_err());
    }
}

#[test]
fn legacy_memory_json_payloads_deserialize_with_m3_defaults() {
    let legacy_settings: ProjectMemorySettings = serde_json::from_str(
        r#"{"project_slug":"legacy","pinned_char_budget":8000,"ambient_char_budget":4000,"ambient_top_k":5,"min_similarity_bps":3500,"require_pin_approval":true,"mirror_to_disk":false,"updated_at":""}"#,
    )
    .unwrap();
    assert_eq!(legacy_settings.pinned_char_budget, 8_000);
    assert_eq!(legacy_settings.pinned_token_budget(), 2_000);
    assert_eq!(
        legacy_settings.auto_capture_policy,
        MemoryAutoCapturePolicy::AgentDiscretion
    );
    assert_eq!(legacy_settings.auto_capture_max_per_turn, 2);

    let legacy_list: ProjectMemoriesResponse = serde_json::from_str(
        r#"{"project_slug":"legacy","settings":{"project_slug":"legacy"},"counts":{"pinned":0,"ambient":0,"indexed":0,"hidden":0,"needs_review":0},"pinned_chars_used":0,"embedding_status":{"provider":"none","available":false,"embedded_count":0,"total_embeddable":0,"mode":"lexical_fallback"}}"#,
    )
    .unwrap();
    assert_eq!(legacy_list.pinned_token_count, 0);
    assert_eq!(legacy_list.pinned_token_budget, 0);

    let legacy_recall: MemoryRecallResponse = serde_json::from_str(
        r#"{"project_slug":"legacy","pinned_chars":0,"pinned_budget":4000,"pinned_dropped":0,"pinned_revision":"abc","ambient_chars":0,"ambient_budget":4000,"indexed_count":0,"retrieval_mode":"lexical_fallback","embedding_provider":"none","prompt_section":""}"#,
    )
    .unwrap();
    assert_eq!(legacy_recall.pinned_token_count, 0);
    assert_eq!(legacy_recall.pinned_token_budget, 0);
}

#[test]
fn prompt_formatter_budgets_sections_skips_unchanged_pinned_and_caps_index() {
    let mut p1 = sample_memory("m1", "rule-high", "High priority rule", &"A".repeat(120));
    p1.priority = 95;
    let mut p2 = sample_memory("m2", "rule-low", "Low priority rule", &"B".repeat(120));
    p2.priority = 20;

    let mut a1 = sample_memory(
        "m3",
        "ambient-hit",
        "SQLite WAL note",
        "Set busy_timeout=5000.",
    );
    a1.recall = MemoryRecallMode::Ambient;
    let ambient_hits = vec![MemoryRecallHit {
        memory: a1,
        score: 0.87,
        vector_score: Some(0.82),
        lexical_score: Some(0.75),
        trigger_boost: 0.1,
        reason: "hybrid 0.87".to_string(),
    }];

    let many_concepts: Vec<String> = (0..40).map(|i| format!("concept-topic-{i:02}")).collect();

    // Budget fits only p1 (not p2).
    let first = format_memory_prompt_section(&MemoryPromptInput {
        pinned: &[p2.clone(), p1.clone()],
        ambient: &ambient_hits,
        indexed_concepts: &many_concepts,
        indexed_count: 40,
        pinned_char_budget: 260,
        ambient_char_budget: 1_000,
        skip_pinned_if_revision: None,
    });
    assert_eq!(first.included_pinned.len(), 1);
    assert_eq!(first.included_pinned[0].slug, "rule-high");
    assert_eq!(first.pinned_dropped, 1);
    assert!(!first.pinned_skipped);
    assert!(first.pinned_chars <= 260);
    assert!(first.prompt_section.contains("[PINNED MEMORIES]"));
    assert!(first.prompt_section.contains("[RECALLED MEMORIES]"));
    assert!(first.prompt_section.contains("score:0.87 · hybrid 0.87"));
    assert!(first.prompt_section.contains("[MEMORY INDEX]"));

    // Verify [MEMORY INDEX] is capped at MAX_MEMORY_INDEX_PROMPT_CHARS (400).
    let index_part = first.prompt_section.split("[MEMORY INDEX]").nth(1).unwrap();
    assert!("[MEMORY INDEX]".len() + index_part.chars().count() <= MAX_MEMORY_INDEX_PROMPT_CHARS);
    assert!(index_part.contains("more)"));

    // Resumed session with matching pinned_revision skips [PINNED MEMORIES].
    let resumed = format_memory_prompt_section(&MemoryPromptInput {
        pinned: &[p1.clone(), p2.clone()],
        ambient: &ambient_hits,
        indexed_concepts: &many_concepts,
        indexed_count: 40,
        pinned_char_budget: 260,
        ambient_char_budget: 1_000,
        skip_pinned_if_revision: Some(&first.pinned_revision),
    });
    assert!(resumed.pinned_skipped);
    assert_eq!(resumed.pinned_chars, 0);
    assert_eq!(resumed.pinned_revision, first.pinned_revision);
    assert!(!resumed.prompt_section.contains("[PINNED MEMORIES]"));
    assert!(resumed.prompt_section.contains("[RECALLED MEMORIES]"));
    assert!(resumed.prompt_section.contains("[MEMORY INDEX]"));

    // Changing p1 body changes pinned_revision so resumed session re-injects it.
    let mut p1_edited = p1;
    p1_edited.body = "Updated pinned rule body.".to_string();
    p1_edited.content_hash = compute_memory_content_hash(
        &p1_edited.title,
        &p1_edited.kind,
        &p1_edited.concepts,
        &p1_edited.triggers,
        &p1_edited.body,
    );
    let refreshed = format_memory_prompt_section(&MemoryPromptInput {
        pinned: &[p1_edited, p2],
        ambient: &[],
        indexed_concepts: &[],
        indexed_count: 0,
        pinned_char_budget: 1_000,
        ambient_char_budget: 1_000,
        skip_pinned_if_revision: Some(&first.pinned_revision),
    });
    assert!(!refreshed.pinned_skipped);
    assert_ne!(refreshed.pinned_revision, first.pinned_revision);
    assert!(refreshed.prompt_section.contains("[PINNED MEMORIES]"));
}

#[test]
fn auto_capture_policy_and_builtin_checkpoint_playbook_kinds() {
    for policy in MemoryAutoCapturePolicy::ALL {
        let s = policy.to_string();
        assert_eq!(s, policy.as_str());
        assert_eq!(MemoryAutoCapturePolicy::from_str(&s).unwrap(), policy);
        assert_eq!(
            MemoryAutoCapturePolicy::from_str(&s.to_ascii_uppercase()).unwrap(),
            policy
        );
        let json = serde_json::to_string(&policy).unwrap();
        let parsed: MemoryAutoCapturePolicy = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, policy);
    }
    assert_eq!(
        MemoryAutoCapturePolicy::from_str("agent-discretion").unwrap(),
        MemoryAutoCapturePolicy::AgentDiscretion
    );
    assert_eq!(
        MemoryAutoCapturePolicy::from_str("require-approval").unwrap(),
        MemoryAutoCapturePolicy::RequireApproval
    );
    assert!(MemoryAutoCapturePolicy::from_str("auto").is_err());

    assert!(BUILTIN_MEMORY_KINDS.contains(&"checkpoint"));
    assert!(BUILTIN_MEMORY_KINDS.contains(&"playbook"));
    assert_eq!(validate_memory_kind("checkpoint").unwrap(), "checkpoint");
    assert_eq!(validate_memory_kind("  PLAYBOOK ").unwrap(), "playbook");

    let md = "---\nschema: bridge-memory/v1\ntitle: M3 Workstream\nkind: checkpoint\n---\n## Goal\nShip M3\n";
    let parsed = parse_memory_markdown(md, None).unwrap();
    assert_eq!(parsed.kind, "checkpoint");
}

#[test]
fn normalize_checkpoint_and_playbook_slugs() {
    assert_eq!(
        normalize_checkpoint_slug("Milestone M3 / Auto-Capture").unwrap(),
        "checkpoint-milestone-m3-auto-capture"
    );
    assert_eq!(
        normalize_checkpoint_slug("checkpoint-milestone-m3").unwrap(),
        "checkpoint-milestone-m3"
    );
    assert_eq!(
        normalize_checkpoint_slug("CHECKPOINT: auth_flow").unwrap(),
        "checkpoint-auth-flow"
    );
    assert_eq!(
        normalize_checkpoint_slug("../unsafe/path:name!!").unwrap(),
        "checkpoint-unsafe-path-name"
    );
    assert!(normalize_checkpoint_slug("   ").is_err());
    assert!(normalize_checkpoint_slug("!!!---///").is_err());

    let long_ws = format!("milestone-{}", "segment-".repeat(20));
    let long_slug = normalize_checkpoint_slug(&long_ws).unwrap();
    assert!(long_slug.starts_with("checkpoint-"));
    assert!(long_slug.len() <= MAX_MEMORY_SLUG_CHARS);
    assert!(!long_slug.ends_with('-'));
    assert!(validate_memory_slug(&long_slug).is_ok());

    assert_eq!(
        normalize_playbook_slug("SQLite WAL SQLITE_BUSY").unwrap(),
        "playbook-sqlite-wal-sqlite-busy"
    );
    assert_eq!(
        normalize_playbook_slug("playbook-sqlite-wal").unwrap(),
        "playbook-sqlite-wal"
    );
    assert!(normalize_playbook_slug("").is_err());
}

#[test]
fn checkpoint_and_playbook_sections_format_parse_round_trip() {
    let checkpoint = CheckpointSections {
        goal: "Ship deterministic M3 checkpointing & 10K token pinned budget.".to_string(),
        current_state: "Core types implemented.\n\n```bash\n# Next Steps\necho ok\n```".to_string(),
        key_decisions: vec![
            "Default pinned budget set to 10,000 tokens (40,000 chars)".to_string(),
            "Evict lowest-priority non-repo memories first".to_string(),
        ],
        touched_files: vec![
            "crates/bridge-core/src/memory.rs".to_string(),
            "crates/bridge-core/src/memory/checkpoint.rs".to_string(),
        ],
        open_risks: vec!["Legacy SQLite DBs must preserve customized budgets".to_string()],
        next_steps: vec!["Wire MCP checkpoint tool in Wave M3-B".to_string()],
    };
    assert!(!checkpoint.is_empty());
    let rendered = format_checkpoint_body(&checkpoint);
    assert!(rendered.contains("## Goal"));
    assert!(rendered.contains("## Touched Files"));
    let parsed = parse_checkpoint_sections(&rendered);
    assert_eq!(parsed, checkpoint);

    // Partial checkpoint omits empty sections and round-trips cleanly.
    let partial = CheckpointSections {
        goal: "Fix race".to_string(),
        ..Default::default()
    };
    let partial_md = format_checkpoint_body(&partial);
    assert_eq!(partial_md, "## Goal\nFix race");
    assert_eq!(parse_checkpoint_sections(&partial_md), partial);
    assert!(CheckpointSections::default().is_empty());

    // Alias headings and numbered lists parse cleanly.
    let alias_md = "\
### Objective:\nShip handoff\n\n\
## Touched Files & Symbols\n1. crates/bridge-core/src/memory.rs\n* crates/bridge-store/src/schema.rs\n\n\
## Open Risks & Blockers\n- Pending review\n";
    let parsed_alias = parse_checkpoint_sections(alias_md);
    assert_eq!(parsed_alias.goal, "Ship handoff");
    assert_eq!(
        parsed_alias.touched_files,
        vec![
            "crates/bridge-core/src/memory.rs",
            "crates/bridge-store/src/schema.rs"
        ]
    );
    assert_eq!(parsed_alias.open_risks, vec!["Pending review"]);

    let playbook = PlaybookSections {
        symptom: "SQLITE_BUSY under concurrent writes".to_string(),
        root_cause: "Connection opened without WAL mode and busy_timeout.".to_string(),
        diagnostic_steps: vec![
            "Run PRAGMA journal_mode;".to_string(),
            "Inspect PRAGMA busy_timeout;".to_string(),
        ],
        fix_pattern: "Enable WAL and set busy_timeout = 5000 before transactions.".to_string(),
        regression_tests: vec!["cargo test -p bridge-store memories_tests".to_string()],
    };
    assert!(!playbook.is_empty());
    let pb_md = format_playbook_body(&playbook);
    assert_eq!(parse_playbook_sections(&pb_md), playbook);
    assert!(PlaybookSections::default().is_empty());

    // Secrets are scrubbed during formatting.
    let secret = "ghp_1234567890abcdefghijklmnopqrstuvwxyzABCD";
    let leaky = CheckpointSections {
        goal: format!("Rotate token {secret}"),
        ..Default::default()
    };
    assert!(!format_checkpoint_body(&leaky).contains(secret));
}

#[test]
fn build_checkpoint_triggers_dedupes_bounds_and_redacts_secrets() {
    let secret = "ghp_1234567890abcdefghijklmnopqrstuvwxyzABCD";
    let long_path = format!(
        "crates/very-long-workspace-subdir/{}/src/memory/checkpoint.rs",
        "nested/".repeat(12)
    );
    let mut touched = vec![
        "./crates\\bridge-core\\src\\memory.rs".to_string(),
        "crates/bridge-core/src/memory.rs".to_string(), // duplicate after normalization
        long_path,
    ];
    for i in 0..30 {
        touched.push(format!("crates/mod-{i:02}/src/file_{i:02}.rs"));
    }

    let triggers = build_checkpoint_triggers(
        "Milestone M3",
        &touched,
        Some("ms-3"),
        Some("item:it-9"),
        Some("th-42"),
        &[
            format!("error with {secret}"),
            "MILESTONE M3".to_string(), // duplicate case-insensitively
            "SQLITE_BUSY\nline2".to_string(),
        ],
    );

    assert!(triggers.len() <= MAX_MEMORY_TRIGGERS);
    assert!(triggers.contains(&"Milestone M3".to_string()));
    assert!(triggers.contains(&"checkpoint-milestone-m3".to_string()));
    assert!(triggers.contains(&"milestone:ms-3".to_string()));
    assert!(triggers.contains(&"item:it-9".to_string()));
    assert!(triggers.contains(&"thread:th-42".to_string()));
    assert!(triggers.contains(&"crates/bridge-core/src/memory.rs".to_string()));
    assert!(triggers.contains(&"SQLITE_BUSY line2".to_string()));
    assert!(
        triggers
            .iter()
            .any(|t| t.starts_with("**/") && t.ends_with("src/memory/checkpoint.rs")),
        "long path should preserve trailing glob: {triggers:?}"
    );
    assert!(
        !triggers.iter().any(|t| t.contains(secret)),
        "secret leaked in triggers"
    );
    assert!(
        triggers
            .iter()
            .all(|t| t.chars().count() <= MAX_MEMORY_TRIGGER_CHARS)
    );
    // Must pass canonical trigger validation cleanly.
    assert!(normalize_memory_triggers(&triggers).is_ok());
}

#[test]
fn token_estimation_and_pinned_budget_consistency() {
    assert_eq!(estimate_tokens(0), 0);
    assert_eq!(estimate_tokens(1), 1);
    assert_eq!(estimate_tokens(4), 1);
    assert_eq!(estimate_tokens(5), 2);
    assert_eq!(
        estimate_tokens(DEFAULT_PINNED_CHAR_BUDGET),
        DEFAULT_PINNED_TOKEN_BUDGET
    );
    assert_eq!(estimate_memory_pinned_chars("", "   "), 0);
    assert_eq!(estimate_memory_pinned_tokens("", ""), 0);

    let mem = sample_memory(
        "m-est",
        "always-run-fmt",
        "Always run fmt",
        &"Rule body text. ".repeat(40),
    );
    let est = estimate_memory_pinned_chars(&mem.title, &mem.body);
    assert_eq!(
        estimate_memory_pinned_tokens(&mem.title, &mem.body),
        estimate_tokens(est)
    );

    // Verify consistency with format_memory_prompt_section's rendered pinned item size.
    let formatted = format_memory_prompt_section(&MemoryPromptInput {
        pinned: &[mem],
        ambient: &[],
        indexed_concepts: &[],
        indexed_count: 0,
        pinned_char_budget: DEFAULT_PINNED_CHAR_BUDGET,
        ambient_char_budget: DEFAULT_AMBIENT_CHAR_BUDGET,
        skip_pinned_if_revision: None,
    });
    let section_header_len = "[PINNED MEMORIES]\nAlways follow these project rules:\n\n"
        .chars()
        .count();
    let rendered_item_chars = formatted.pinned_chars.saturating_sub(section_header_len);
    let diff = est.abs_diff(rendered_item_chars);
    assert!(
        diff <= 16,
        "estimate ({est}) should closely match rendered pinned item size ({rendered_item_chars})"
    );
}

fn pinned_mem(
    id: &str,
    slug: &str,
    priority: u8,
    updated_at: &str,
    body_len: usize,
    source: MemorySource,
) -> ProjectMemory {
    let mut m = sample_memory(id, slug, slug, &"x".repeat(body_len));
    m.recall = MemoryRecallMode::Pinned;
    m.confidence = MemoryConfidence::Confirmed;
    m.priority = priority;
    m.updated_at = updated_at.to_string();
    m.source = source;
    m
}

fn sample_pinned_pool() -> Vec<ProjectMemory> {
    let m_high = pinned_mem(
        "m-high",
        "rule-high",
        90,
        "2026-12-30T10:00:00Z",
        200,
        MemorySource::Human,
    );
    let m_low_old = pinned_mem(
        "m-low-old",
        "rule-low-old",
        20,
        "2026-12-28T10:00:00Z",
        180,
        MemorySource::Human,
    );
    let m_low_new = pinned_mem(
        "m-low-new",
        "rule-low-new",
        20,
        "2026-12-29T10:00:00Z",
        220,
        MemorySource::Agent,
    );
    let m_repo = pinned_mem(
        "repo:alpha:fixed",
        "fixed",
        10,
        "2026-12-20T00:00:00Z",
        200,
        MemorySource::Repo,
    );
    let mut m_needs_review = pinned_mem(
        "m-pending",
        "pending-rule",
        10,
        "2026-12-21T00:00:00Z",
        500,
        MemorySource::Agent,
    );
    m_needs_review.confidence = MemoryConfidence::NeedsReview;
    let mut m_ambient = pinned_mem(
        "m-amb",
        "amb-rule",
        10,
        "2026-12-21T00:00:00Z",
        500,
        MemorySource::Human,
    );
    m_ambient.recall = MemoryRecallMode::Ambient;
    vec![
        m_high,
        m_low_old,
        m_low_new,
        m_repo,
        m_needs_review,
        m_ambient,
    ]
}

#[test]
fn evaluate_pinned_budget_exact_fit_and_update_exclusion() {
    let existing = sample_pinned_pool();
    let m_high = &existing[0];
    let sum_active: usize = existing[..4]
        .iter()
        .map(|m| estimate_memory_pinned_chars(&m.title, &m.body))
        .sum();
    let c_high = estimate_memory_pinned_chars(&m_high.title, &m_high.body);

    let cand_body = "y".repeat(250);
    let c_cand = estimate_memory_pinned_chars("New rule", &cand_body);
    let exact =
        evaluate_pinned_budget(&existing, None, "New rule", &cand_body, sum_active + c_cand);
    assert_eq!(exact.current_chars, sum_active);
    assert_eq!(exact.existing_pinned.len(), 4);
    assert!(!exact.exceeds_budget);
    assert_eq!(exact.overflow_tokens, 0);
    assert_eq!(exact.recommended_eviction_ids, Vec::<String>::new());

    let update_check = evaluate_pinned_budget(
        &existing,
        Some(&m_high.id),
        &m_high.title,
        &m_high.body,
        sum_active,
    );
    assert_eq!(update_check.current_chars, sum_active - c_high);
    assert_eq!(update_check.projected_chars, sum_active);
    assert!(!update_check.exceeds_budget);
    assert!(
        !update_check
            .existing_pinned
            .iter()
            .any(|e| e.id == m_high.id)
    );
}

#[test]
fn evaluate_pinned_budget_greedy_eviction_and_repo_protection() {
    let existing = sample_pinned_pool();
    let m_low_old = &existing[1];
    let m_repo = &existing[3];
    let sum_active: usize = existing[..4]
        .iter()
        .map(|m| estimate_memory_pinned_chars(&m.title, &m.body))
        .sum();
    let c_low_old = estimate_memory_pinned_chars(&m_low_old.title, &m_low_old.body);
    let c_repo = estimate_memory_pinned_chars(&m_repo.title, &m_repo.body);

    let cand_body = "y".repeat(250);
    let c_cand = estimate_memory_pinned_chars("New rule", &cand_body);

    // Overflow of 100 chars skips repo memory (prio 10) and picks m-low-old (prio 20, older).
    let overflow_1 = evaluate_pinned_budget(
        &existing,
        None,
        "New rule",
        &cand_body,
        sum_active + c_cand - 100,
    );
    assert!(overflow_1.exceeds_budget);
    assert_eq!(overflow_1.overflow_tokens, estimate_tokens(100));
    assert_eq!(overflow_1.recommended_eviction_ids, vec!["m-low-old"]);
    assert!(
        overflow_1
            .existing_pinned
            .iter()
            .find(|e| e.id == m_repo.id)
            .unwrap()
            .is_repo
    );

    // Larger overflow selects both m-low-old and m-low-new (still never repo).
    let overflow_2 = evaluate_pinned_budget(
        &existing,
        None,
        "New rule",
        &cand_body,
        sum_active + c_cand - (c_low_old + 50),
    );
    assert!(overflow_2.exceeds_budget);
    assert_eq!(
        overflow_2.recommended_eviction_ids,
        vec!["m-low-old", "m-low-new"]
    );

    // Repo-only pinned memories cannot be evicted -> empty eviction list.
    let repo_only = evaluate_pinned_budget(
        std::slice::from_ref(m_repo),
        None,
        "New rule",
        &cand_body,
        c_repo + c_cand - 10,
    );
    assert!(repo_only.exceeds_budget);
    assert_eq!(repo_only.recommended_eviction_ids, Vec::<String>::new());

    // Single proposed memory exceeding entire budget -> empty eviction list.
    let single_too_big = evaluate_pinned_budget(&existing, None, "Huge", &"z".repeat(600), 400);
    assert!(single_too_big.exceeds_budget);
    assert_eq!(
        single_too_big.recommended_eviction_ids,
        Vec::<String>::new()
    );
}

#[test]
fn pinned_budget_decision_target_round_trip() {
    let target = build_pinned_budget_decision_target("Alpha", "mem-123");
    assert_eq!(target, "memory:alpha:mem-123");
    assert_eq!(
        parse_pinned_budget_decision_target(&target),
        Some(("alpha", "mem-123"))
    );
    assert_eq!(
        parse_pinned_budget_decision_target("memory:alpha:repo:alpha:my-rule"),
        Some(("alpha", "repo:alpha:my-rule"))
    );
    assert_eq!(parse_pinned_budget_decision_target("goal:123"), None);
    assert_eq!(parse_pinned_budget_decision_target("memory:alpha:"), None);
    assert_eq!(parse_pinned_budget_decision_target("memory::mem-1"), None);
    assert_eq!(parse_pinned_budget_decision_target("memory:alpha"), None);
}

#[test]
fn pinned_budget_decision_card_with_and_without_evictions() {
    let m_low = pinned_mem(
        "m-low",
        "legacy-lint-rule",
        20,
        "2026-12-20T00:00:00Z",
        400,
        MemorySource::Human,
    );
    let m_repo = pinned_mem(
        "repo:alpha:core",
        "core-rule",
        80,
        "2026-12-25T00:00:00Z",
        400,
        MemorySource::Repo,
    );
    let candidate = pinned_mem(
        "m-new",
        "new-deploy-rule",
        90,
        "2026-12-30T00:00:00Z",
        300,
        MemorySource::Agent,
    );

    let budget = estimate_memory_pinned_chars(&m_low.title, &m_low.body)
        + estimate_memory_pinned_chars(&m_repo.title, &m_repo.body)
        + 100;
    let check = evaluate_pinned_budget(
        &[m_low, m_repo.clone()],
        None,
        &candidate.title,
        &candidate.body,
        budget,
    );
    assert_eq!(check.recommended_eviction_ids, vec!["m-low"]);

    let card = build_pinned_budget_decision_request("Alpha", "claude-mac", &candidate, &check);
    assert_eq!(card.project_slug, "alpha");
    assert_eq!(card.channel, "general");
    assert_eq!(card.requester_id, "claude-mac");
    assert_eq!(card.kind, crate::ApprovalKind::Decision);
    assert_eq!(card.action_kind, PINNED_BUDGET_DECISION_ACTION_KIND);
    assert_eq!(card.target, "memory:alpha:m-new");
    assert_eq!(card.options.len(), 4);

    let option_specs: Vec<&crate::ApprovalOptionSpec> = card
        .options
        .iter()
        .map(|o| match o {
            crate::ApprovalOptionInput::Structured(spec) => Some(spec),
            crate::ApprovalOptionInput::Label(_) => None,
        })
        .map(|opt| opt.expect("expected structured option"))
        .collect();
    assert_eq!(option_specs[0].label, PINNED_BUDGET_OPT_EVICT);
    assert!(option_specs[0].recommended);
    let evict_desc = option_specs[0].description.as_deref().unwrap();
    assert!(evict_desc.contains("legacy-lint-rule"));
    assert!(evict_desc.contains("tokens"));
    assert_eq!(option_specs[1].label, PINNED_BUDGET_OPT_COMPACT);
    assert_eq!(option_specs[2].label, PINNED_BUDGET_OPT_KEEP_AMBIENT);
    assert_eq!(option_specs[3].label, PINNED_BUDGET_OPT_DISCARD);
    assert_eq!(option_specs.iter().filter(|s| s.recommended).count(), 1);
    assert!(card.details.contains("legacy-lint-rule"));
    assert!(card.details.contains("core-rule"));
    assert!(card.details.contains("evict to ambient"));

    let huge_check =
        evaluate_pinned_budget(&[m_repo], None, &candidate.title, &candidate.body, 100);
    assert_eq!(huge_check.recommended_eviction_ids, Vec::<String>::new());
    let no_evict_card = build_pinned_budget_decision_request("alpha", "", &candidate, &huge_check);
    assert_eq!(no_evict_card.requester_id, crate::SYSTEM_AUTHOR_ID);
    let labels: Vec<&str> = no_evict_card
        .options
        .iter()
        .map(|o| match o {
            crate::ApprovalOptionInput::Structured(spec) => spec.label.as_str(),
            crate::ApprovalOptionInput::Label(l) => l.as_str(),
        })
        .collect();
    assert_eq!(
        labels,
        vec![
            PINNED_BUDGET_OPT_COMPACT,
            PINNED_BUDGET_OPT_KEEP_AMBIENT,
            PINNED_BUDGET_OPT_DISCARD
        ]
    );
}
