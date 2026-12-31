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
    assert_eq!(defaults.pinned_char_budget, 4_000);
    assert_eq!(defaults.ambient_char_budget, 4_000);
    assert_eq!(defaults.ambient_top_k, 5);
    assert_eq!(defaults.min_similarity_bps, 3_500);
    assert!(defaults.require_pin_approval);
    assert!(!defaults.mirror_to_disk);

    let updated = apply_memory_settings_patch(
        defaults.clone(),
        &UpdateProjectMemorySettings {
            pinned_char_budget: Some(6_000),
            ambient_char_budget: Some(5_000),
            ambient_top_k: Some(8),
            min_similarity_bps: Some(4_200),
            require_pin_approval: Some(false),
            mirror_to_disk: Some(true),
            embedding_provider: Some(Some("Ollama".to_string())),
            embedding_model: Some(Some("nomic-embed-text".to_string())),
        },
    )
    .unwrap();
    assert_eq!(updated.pinned_char_budget, 6_000);
    assert_eq!(updated.embedding_provider.as_deref(), Some("ollama"));
    assert_eq!(updated.embedding_model.as_deref(), Some("nomic-embed-text"));
    assert!(!updated.require_pin_approval);
    assert!(updated.mirror_to_disk);

    // Clearing provider/model via JSON null works cleanly.
    let clear_patch: UpdateProjectMemorySettings =
        serde_json::from_str(r#"{"embedding_provider": null, "embedding_model": ""}"#).unwrap();
    let cleared = apply_memory_settings_patch(updated, &clear_patch).unwrap();
    assert_eq!(cleared.embedding_provider, None);
    assert_eq!(cleared.embedding_model, None);

    // Out-of-range values fail validation.
    assert!(
        apply_memory_settings_patch(
            defaults.clone(),
            &UpdateProjectMemorySettings {
                pinned_char_budget: Some(499),
                ..Default::default()
            }
        )
        .is_err()
    );
    assert!(
        apply_memory_settings_patch(
            defaults.clone(),
            &UpdateProjectMemorySettings {
                ambient_top_k: Some(21),
                ..Default::default()
            }
        )
        .is_err()
    );
    assert!(
        apply_memory_settings_patch(
            defaults,
            &UpdateProjectMemorySettings {
                min_similarity_bps: Some(9_600),
                ..Default::default()
            }
        )
        .is_err()
    );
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
