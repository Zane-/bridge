//! Playbook-to-Skill (`bridge-skill/v2`) promotion converter.
//!
//! Converts a durable project memory (primarily a `playbook` debugging/operational runbook) into
//! a clean `triggered` [`CreateProjectSkill`], deterministic starter `should_fire` +
//! `must_not_fire` eval cases, and round-trip-safe `bridge-skill/v2` Markdown ready for commit.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use super::v2::{
    DEFAULT_SKILL_MIN_SIMILARITY_BPS, MAX_SKILL_EVAL_CASES, MAX_SKILL_EVAL_QUERY_CHARS,
    MAX_SKILL_SEMANTIC_PHRASES, MAX_SKILL_TRIGGER_CHARS, MAX_SKILL_TRIGGER_PATTERNS,
    SkillActivationConfig, SkillActivationMode, SkillEvalCase, SkillEvals, SkillTriggers,
    render_skill_markdown,
};
use super::{
    CreateProjectSkill, MAX_SKILL_BODY_CHARS, MAX_SKILL_DESCRIPTION_CHARS, MAX_SKILL_NAME_CHARS,
    ProjectSkill, SkillMode, SkillSource, validate_skill_spec,
};
use crate::error::{BridgeError, BridgeResult};
use crate::masking::redact_secrets;
use crate::memory::{PlaybookSections, ProjectMemory, parse_playbook_sections};

const SENTINEL_MUST_NOT_FIRE: [(&str, &str); 4] = [
    (
        "Update README typography and changelog formatting",
        "README.md",
    ),
    (
        "Adjust sidebar icon spacing in unrelated theme settings",
        "docs/theme-notes.txt",
    ),
    (
        "Format holiday calendar dates in localization strings",
        "locales/calendar.txt",
    ),
    (
        "Tune print stylesheet margins for quarterly invoice export",
        "templates/invoice-print.css",
    ),
];

const FILE_EXTENSIONS: [&str; 24] = [
    ".rs", ".ts", ".tsx", ".js", ".jsx", ".swift", ".sql", ".toml", ".json", ".yml", ".yaml",
    ".md", ".py", ".go", ".sh", ".pbxproj", ".plist", ".gradle", ".kt", ".java", ".c", ".h",
    ".cpp", ".css",
];

/// Draft produced by promoting a [`ProjectMemory`] playbook into a `bridge-skill/v2` skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromotedSkillDraft {
    /// Validated admin skill creation payload (`activation.mode = triggered`).
    pub create_input: CreateProjectSkill,
    /// Rendered `bridge-skill/v2` Markdown that round-trips through [`super::parse_skill_markdown`].
    pub markdown: String,
    /// Suggested repository path (`.bridge/skills/<slug>/SKILL.md`).
    pub suggested_repo_path: String,
    /// Total generated starter eval cases (`should_fire.len() + must_not_fire.len()`).
    pub eval_count: usize,
}

fn sanitize_single_line(raw: &str) -> String {
    let scrubbed = redact_secrets(raw);
    scrubbed
        .chars()
        .map(|ch| {
            if matches!(ch, '\r' | '\n' | '\t') {
                ' '
            } else {
                ch
            }
        })
        .filter(|ch| !ch.is_control())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    if max_chars <= 3 {
        return text.chars().take(max_chars).collect();
    }
    let prefix: String = text.chars().take(max_chars - 3).collect();
    format!("{}...", prefix.trim_end())
}

fn first_sentence(text: &str, max_chars: usize) -> String {
    let single = sanitize_single_line(text);
    if single.is_empty() {
        return String::new();
    }
    let candidate = single.split(". ").next().map_or(single.as_str(), str::trim);
    truncate_chars(candidate, max_chars)
}

fn slugify_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_SKILL_NAME_CHARS));
    let mut prev_dash = false;
    for ch in raw.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            out.push(lower);
            prev_dash = false;
        } else if !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
        if out.len() >= MAX_SKILL_NAME_CHARS {
            break;
        }
    }
    out.trim_matches('-').to_string()
}

fn derive_name_and_slug(
    memory: &ProjectMemory,
    override_name: Option<&str>,
) -> BridgeResult<(String, String)> {
    if let Some(raw) = override_name
        .map(sanitize_single_line)
        .filter(|s| !s.is_empty())
    {
        let name = truncate_chars(&raw, MAX_SKILL_NAME_CHARS);
        let slug = slugify_name(&name);
        let final_slug = if slug.is_empty() {
            "promoted-skill".to_string()
        } else {
            slug
        };
        return Ok((name, final_slug));
    }

    let stripped = memory
        .slug
        .trim()
        .strip_prefix("playbook-")
        .or_else(|| memory.slug.trim().strip_prefix("checkpoint-"))
        .unwrap_or(memory.slug.trim())
        .trim_matches('-');

    let slug = if stripped.is_empty() {
        slugify_name(&memory.title)
    } else {
        slugify_name(stripped)
    };
    if slug.is_empty() {
        return Err(BridgeError::InvalidInput(
            "could not derive a valid skill name from memory slug or title".to_string(),
        ));
    }
    Ok((slug.clone(), slug))
}

fn is_internal_ref_trigger(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    lower.starts_with("milestone:") || lower.starts_with("item:") || lower.starts_with("thread:")
}

fn is_path_trigger(token: &str) -> bool {
    if token.contains('/') || token.contains('*') {
        return true;
    }
    let lower = token.to_ascii_lowercase();
    FILE_EXTENSIONS.iter().any(|ext| lower.ends_with(ext))
}

fn is_error_pattern_trigger(token: &str) -> bool {
    if token.contains(char::is_whitespace) {
        return false;
    }
    let upper = token.to_ascii_uppercase();
    if upper.starts_with("ERR_")
        || upper.starts_with("SQLITE_")
        || upper.starts_with("SQLSTATE")
        || upper.starts_with("ORA-")
        || upper.starts_with("HTTP_4")
        || upper.starts_with("HTTP_5")
        || token.starts_with("errSec")
        || token.starts_with("NSURLError")
    {
        return true;
    }
    // `SCREAMING_SNAKE_CASE` error codes (e.g. `ECONNREFUSED`, `DEADLOCK_DETECTED`).
    if token.contains('_')
        && token.len() >= 5
        && token
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        && token.bytes().filter(u8::is_ascii_uppercase).count() >= 2
    {
        return true;
    }
    // Rust-style compiler error codes like `E0382`, `E0597`.
    if token.len() == 5
        && token.starts_with('E')
        && token.as_bytes()[1..].iter().all(u8::is_ascii_digit)
    {
        return true;
    }
    // CamelCase error/exception types (e.g. `SigningError`, `AuthException`).
    let has_upper = token.chars().any(char::is_uppercase);
    let has_lower = token.chars().any(char::is_lowercase);
    has_upper
        && has_lower
        && ["Error", "Exception", "Failure", "Panic", "Timeout"]
            .iter()
            .any(|suffix| token.ends_with(suffix))
}

fn push_unique_bounded(
    out: &mut Vec<String>,
    seen: &mut BTreeSet<String>,
    raw: &str,
    max_items: usize,
    case_insensitive: bool,
) {
    if out.len() >= max_items {
        return;
    }
    let clean = sanitize_single_line(raw);
    if clean.is_empty() {
        return;
    }
    let bounded = truncate_chars(&clean, MAX_SKILL_TRIGGER_CHARS);
    let key = if case_insensitive {
        bounded.to_lowercase()
    } else {
        bounded.clone()
    };
    if seen.insert(key) {
        out.push(bounded);
    }
}

fn build_triggers(
    memory: &ProjectMemory,
    sections: &PlaybookSections,
    skill_name: &str,
) -> SkillTriggers {
    let mut paths = Vec::new();
    let mut seen_paths = BTreeSet::new();
    let mut error_patterns = Vec::new();
    let mut seen_errors = BTreeSet::new();
    let mut keywords = Vec::new();
    let mut seen_keywords = BTreeSet::new();
    let mut semantic_phrases = Vec::new();
    let mut seen_semantic = BTreeSet::new();

    for raw in &memory.triggers {
        let clean = sanitize_single_line(raw);
        if clean.is_empty() || is_internal_ref_trigger(&clean) {
            continue;
        }
        if is_path_trigger(&clean) {
            push_unique_bounded(
                &mut paths,
                &mut seen_paths,
                &clean,
                MAX_SKILL_TRIGGER_PATTERNS,
                false,
            );
        } else if is_error_pattern_trigger(&clean) {
            push_unique_bounded(
                &mut error_patterns,
                &mut seen_errors,
                &clean,
                MAX_SKILL_TRIGGER_PATTERNS,
                false,
            );
        } else {
            push_unique_bounded(
                &mut keywords,
                &mut seen_keywords,
                &clean,
                MAX_SKILL_TRIGGER_PATTERNS,
                true,
            );
        }
    }

    for concept in &memory.concepts {
        let clean = sanitize_single_line(concept);
        if clean.is_empty()
            || matches!(
                clean.to_ascii_lowercase().as_str(),
                "playbook" | "checkpoint" | "auto-capture" | "auto-captured"
            )
        {
            continue;
        }
        push_unique_bounded(
            &mut keywords,
            &mut seen_keywords,
            &clean,
            MAX_SKILL_TRIGGER_PATTERNS,
            true,
        );
    }

    // Ensure at least one deterministic trigger exists so promoted skills pass evals even when
    // semantic embeddings are disabled.
    if paths.is_empty() && error_patterns.is_empty() && keywords.is_empty() {
        push_unique_bounded(
            &mut keywords,
            &mut seen_keywords,
            skill_name,
            MAX_SKILL_TRIGGER_PATTERNS,
            true,
        );
    }

    let title_phrase = first_sentence(&memory.title, MAX_SKILL_TRIGGER_CHARS);
    push_unique_bounded(
        &mut semantic_phrases,
        &mut seen_semantic,
        &title_phrase,
        MAX_SKILL_SEMANTIC_PHRASES,
        true,
    );
    let symptom_phrase = first_sentence(&sections.symptom, MAX_SKILL_TRIGGER_CHARS);
    push_unique_bounded(
        &mut semantic_phrases,
        &mut seen_semantic,
        &symptom_phrase,
        MAX_SKILL_SEMANTIC_PHRASES,
        true,
    );

    SkillTriggers {
        paths,
        keywords,
        error_patterns,
        semantic_phrases,
    }
}

fn materialize_sample_path(glob: &str) -> String {
    let normalized = glob.trim().replace('\\', "/");
    if !normalized.contains('*') && !normalized.contains('?') {
        return normalized;
    }
    let replaced = normalized
        .replace("**/*", "sample/file")
        .replace("**/", "sample/")
        .replace("/**", "/sample.txt")
        .replace('*', "sample")
        .replace('?', "x");
    replaced.trim_start_matches('/').to_string()
}

fn build_body(memory: &ProjectMemory, sections: &PlaybookSections) -> String {
    let rendered = if sections.is_empty() {
        redact_secrets(memory.body.trim())
    } else {
        let mut out = String::new();
        let title = sanitize_single_line(&memory.title);
        if !title.is_empty() {
            let _ = writeln!(out, "# {title}\n");
        }
        if !sections.symptom.trim().is_empty() {
            let _ = writeln!(
                out,
                "## Symptom & Error Signatures\n{}\n",
                redact_secrets(sections.symptom.trim())
            );
        }
        if !sections.root_cause.trim().is_empty() {
            let _ = writeln!(
                out,
                "## Root Cause\n{}\n",
                redact_secrets(sections.root_cause.trim())
            );
        }
        if !sections.diagnostic_steps.is_empty() {
            out.push_str("## Diagnostic Steps\n");
            for (idx, step) in sections.diagnostic_steps.iter().enumerate() {
                let clean = redact_secrets(step.trim());
                if !clean.is_empty() {
                    let _ = writeln!(out, "{}. {clean}", idx + 1);
                }
            }
            out.push('\n');
        }
        if !sections.fix_pattern.trim().is_empty() {
            let _ = writeln!(
                out,
                "## Fix Pattern\n{}\n",
                redact_secrets(sections.fix_pattern.trim())
            );
        }
        if !sections.regression_tests.is_empty() {
            out.push_str("## Regression Verification\n");
            for test in &sections.regression_tests {
                let clean = redact_secrets(test.trim());
                if !clean.is_empty() {
                    let _ = writeln!(out, "- {clean}");
                }
            }
        }
        out.trim().to_string()
    };

    if rendered.chars().count() <= MAX_SKILL_BODY_CHARS {
        rendered
    } else {
        truncate_chars(&rendered, MAX_SKILL_BODY_CHARS)
    }
}

fn build_description(memory: &ProjectMemory, sections: &PlaybookSections) -> String {
    let title = sanitize_single_line(&memory.title);
    let root = first_sentence(&sections.root_cause, 140);
    let combined = match (title.is_empty(), root.is_empty()) {
        (false, false) => format!("{title} — {root}"),
        (false, true) => title,
        (true, false) => root,
        (true, true) => format!("Playbook skill promoted from {}", memory.slug),
    };
    truncate_chars(&combined, MAX_SKILL_DESCRIPTION_CHARS)
}

fn sentinel_collides_with_triggers(query: &str, path: &str, triggers: &SkillTriggers) -> bool {
    let q_lower = query.to_ascii_lowercase();
    let p_lower = path.to_ascii_lowercase();
    if triggers
        .keywords
        .iter()
        .any(|k| !k.is_empty() && q_lower.contains(&k.to_ascii_lowercase()))
    {
        return true;
    }
    if triggers
        .error_patterns
        .iter()
        .any(|e| !e.is_empty() && q_lower.contains(&e.to_ascii_lowercase()))
    {
        return true;
    }
    triggers.paths.iter().any(|pat| {
        let pat_clean = pat.trim_matches('*').trim_matches('/').to_ascii_lowercase();
        !pat_clean.is_empty() && p_lower.contains(&pat_clean)
    })
}

fn build_positive_evals(
    memory: &ProjectMemory,
    sections: &PlaybookSections,
    triggers: &SkillTriggers,
    default_mode: Option<SkillMode>,
) -> Vec<SkillEvalCase> {
    let symptom_lead = {
        let s = first_sentence(&sections.symptom, 180);
        if s.is_empty() {
            first_sentence(&memory.title, 180)
        } else {
            s
        }
    };
    let title_lead = first_sentence(&memory.title, 180);

    let sample_paths: Vec<String> = triggers
        .paths
        .iter()
        .take(2)
        .map(|p| materialize_sample_path(p))
        .filter(|p| !p.is_empty())
        .collect();

    // Case 1: primary symptom/title reinforced with primary error pattern or keyword + primary path.
    let mut query1 = if symptom_lead.is_empty() {
        "Investigate failure".to_string()
    } else {
        symptom_lead
    };
    if let Some(err) = triggers.error_patterns.first()
        && !query1
            .to_ascii_lowercase()
            .contains(&err.to_ascii_lowercase())
    {
        let _ = write!(query1, " ({err})");
    } else if let Some(kw) = triggers.keywords.first()
        && !query1
            .to_ascii_lowercase()
            .contains(&kw.to_ascii_lowercase())
    {
        let _ = write!(query1, " involving {kw}");
    }
    let case1 = SkillEvalCase {
        query: truncate_chars(&query1, MAX_SKILL_EVAL_QUERY_CHARS),
        touched_paths: sample_paths.first().cloned().into_iter().collect(),
        mode: default_mode,
    };

    // Case 2: distinct phrasing exercising secondary keyword/error/path triggers so the promoted
    // skill has at least 2 deterministic positive eval cases out of the box.
    let mut query2 = if let Some(kw) = triggers
        .keywords
        .get(1)
        .or_else(|| triggers.keywords.first())
    {
        format!(
            "Help debug {kw} issue related to {}",
            if title_lead.is_empty() {
                "this failure"
            } else {
                &title_lead
            }
        )
    } else if let Some(err) = triggers
        .error_patterns
        .get(1)
        .or_else(|| triggers.error_patterns.first())
    {
        format!("Build hit {err}; how do we resolve it?")
    } else if let Some(path) = sample_paths.last() {
        format!("Troubleshoot regression while editing {path}")
    } else {
        format!("Diagnose and fix: {title_lead}")
    };
    if query2.eq_ignore_ascii_case(&case1.query) {
        query2.push_str(" in CI");
    }
    let case2_paths = sample_paths
        .get(1)
        .or_else(|| sample_paths.first())
        .cloned()
        .into_iter()
        .collect();
    let case2 = SkillEvalCase {
        query: truncate_chars(&query2, MAX_SKILL_EVAL_QUERY_CHARS),
        touched_paths: case2_paths,
        mode: default_mode,
    };

    vec![case1, case2]
}

fn build_negative_evals(
    triggers: &SkillTriggers,
    default_mode: Option<SkillMode>,
    extra_must_not_fire: &[SkillEvalCase],
    max_neg: usize,
) -> Vec<SkillEvalCase> {
    let mut must_not_fire = Vec::new();
    let mut seen_neg = BTreeSet::new();
    for (query, path) in SENTINEL_MUST_NOT_FIRE {
        if must_not_fire.len() >= 2.min(max_neg) {
            break;
        }
        if sentinel_collides_with_triggers(query, path, triggers) {
            continue;
        }
        if seen_neg.insert(query.to_ascii_lowercase()) {
            must_not_fire.push(SkillEvalCase {
                query: query.to_string(),
                touched_paths: vec![path.to_string()],
                mode: default_mode,
            });
        }
    }
    if must_not_fire.is_empty() && max_neg > 0 {
        must_not_fire.push(SkillEvalCase {
            query: "Unrelated documentation formatting polish".to_string(),
            touched_paths: Vec::new(),
            mode: default_mode,
        });
    }

    for extra in extra_must_not_fire {
        if must_not_fire.len() >= max_neg {
            break;
        }
        let clean_query = truncate_chars(
            &sanitize_single_line(&extra.query),
            MAX_SKILL_EVAL_QUERY_CHARS,
        );
        if clean_query.is_empty() || !seen_neg.insert(clean_query.to_ascii_lowercase()) {
            continue;
        }
        must_not_fire.push(SkillEvalCase {
            query: clean_query,
            touched_paths: extra
                .touched_paths
                .iter()
                .map(|p| sanitize_single_line(p))
                .filter(|p| !p.is_empty())
                .take(MAX_SKILL_TRIGGER_PATTERNS)
                .collect(),
            mode: extra.mode.or(default_mode),
        });
    }

    must_not_fire
}

fn build_evals(
    memory: &ProjectMemory,
    sections: &PlaybookSections,
    triggers: &SkillTriggers,
    default_mode: Option<SkillMode>,
    extra_must_not_fire: &[SkillEvalCase],
) -> SkillEvals {
    let should_fire = build_positive_evals(memory, sections, triggers, default_mode);
    let max_neg = MAX_SKILL_EVAL_CASES.saturating_sub(should_fire.len());
    let must_not_fire = build_negative_evals(triggers, default_mode, extra_must_not_fire, max_neg);
    SkillEvals {
        should_fire,
        must_not_fire,
    }
}

/// Converts a [`ProjectMemory`] (primarily a `playbook` debugging or operational runbook) into a
/// validated, round-trip-safe `bridge-skill/v2` [`PromotedSkillDraft`] complete with extracted
/// triggers and deterministic starter `evals`.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if the memory body is empty, a valid skill name cannot be
/// derived, or any generated field fails skill validation.
pub fn build_skill_from_playbook(
    memory: &ProjectMemory,
    skill_name_override: Option<&str>,
    modes_override: Option<Vec<SkillMode>>,
    extra_must_not_fire: &[SkillEvalCase],
) -> BridgeResult<PromotedSkillDraft> {
    if memory.body.trim().is_empty() {
        return Err(BridgeError::InvalidInput(
            "cannot promote memory with an empty body into a skill".to_string(),
        ));
    }

    let (name, skill_slug) = derive_name_and_slug(memory, skill_name_override)?;
    let sections = parse_playbook_sections(&memory.body);
    let description = build_description(memory, &sections);
    let modes = modes_override.unwrap_or_else(|| {
        if memory.scope.modes.is_empty() {
            vec![SkillMode::Build]
        } else {
            memory.scope.modes.clone()
        }
    });
    let activation = SkillActivationConfig {
        mode: SkillActivationMode::Triggered,
        min_similarity_bps: DEFAULT_SKILL_MIN_SIMILARITY_BPS,
        priority: memory.priority.clamp(50, 90),
        max_inject_chars: None,
    };
    let triggers = build_triggers(memory, &sections, &name);
    let body = build_body(memory, &sections);
    let evals = build_evals(
        memory,
        &sections,
        &triggers,
        modes.first().copied(),
        extra_must_not_fire,
    );

    let validated = validate_skill_spec(&name, &description, &modes, &body, true)?.with_v2(
        &activation,
        &triggers,
        &evals,
    )?;

    let create_input = CreateProjectSkill {
        project_slug: memory.project_slug.trim().to_ascii_lowercase(),
        name: validated.name.clone(),
        description: validated.description.clone(),
        modes: validated.modes.clone(),
        body: validated.body.clone(),
        enabled: true,
        created_by: memory.author_id.trim().to_string(),
        activation: validated.activation.clone(),
        triggers: validated.triggers.clone(),
        evals: validated.evals.clone(),
    };

    let preview_skill = ProjectSkill {
        id: format!("promoted:{skill_slug}"),
        project_slug: create_input.project_slug.clone(),
        name: validated.name,
        description: validated.description,
        modes: validated.modes,
        body: validated.body,
        enabled: true,
        source: SkillSource::Repo,
        path: Some(format!(".bridge/skills/{skill_slug}/SKILL.md")),
        created_by: (!create_input.created_by.is_empty()).then(|| create_input.created_by.clone()),
        created_at: None,
        updated_at: None,
        activation: validated.activation,
        triggers: validated.triggers,
        evals: validated.evals,
        intent_hash: validated.intent_hash,
        overridden_disabled: false,
    };

    let markdown = render_skill_markdown(&preview_skill);
    let eval_count = create_input.evals.should_fire.len() + create_input.evals.must_not_fire.len();

    Ok(PromotedSkillDraft {
        create_input,
        markdown,
        suggested_repo_path: format!(".bridge/skills/{skill_slug}/SKILL.md"),
        eval_count,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::memory::{
        MemoryConfidence, MemoryRecallMode, MemoryScope, MemorySource, format_playbook_body,
    };
    use crate::skill::parse_skill_markdown;

    fn sample_playbook_memory() -> ProjectMemory {
        let body = format_playbook_body(&PlaybookSections {
            symptom: "Release archive fails with errSecInternalComponent during CodeSign."
                .to_string(),
            root_cause: "Keychain partition list missing codesign ACL after login keychain lock."
                .to_string(),
            diagnostic_steps: vec![
                "Check security find-identity -v -p codesigning".to_string(),
                "Verify derivedDataPath isolation".to_string(),
            ],
            fix_pattern: "Unlock login keychain and pass explicit provisioning profile."
                .to_string(),
            regression_tests: vec!["Run scripts/verify_signing.sh".to_string()],
        });

        ProjectMemory {
            id: "mem-1".to_string(),
            project_slug: "demo-app".to_string(),
            slug: "playbook-ios-signing-fix".to_string(),
            title: "iOS Release Signing Failure".to_string(),
            body,
            recall: MemoryRecallMode::Ambient,
            kind: "playbook".to_string(),
            concepts: vec![
                "ios".to_string(),
                "signing".to_string(),
                "playbook".to_string(),
            ],
            triggers: vec![
                "ios/**".to_string(),
                "project.pbxproj".to_string(),
                "errSecInternalComponent".to_string(),
                "SQLITE_BUSY".to_string(),
                "CodeSign".to_string(),
                "milestone:m4".to_string(),
            ],
            scope: MemoryScope::default(),
            priority: 95,
            source: MemorySource::Agent,
            repo_path: None,
            author_id: "claude-dev".to_string(),
            confidence: MemoryConfidence::Confirmed,
            links: Vec::new(),
            meta: BTreeMap::new(),
            content_hash: "abc".to_string(),
            recall_count: 3,
            last_recalled_at: None,
            embedded: true,
            created_at: "2026-12-31T00:00:00Z".to_string(),
            updated_at: "2026-12-31T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn builds_triggered_skill_and_round_trips_through_markdown_parser() {
        let memory = sample_playbook_memory();
        let extra_neg = [SkillEvalCase {
            query: "Tune SQLite vacuum checkpoint cadence".to_string(),
            touched_paths: vec!["crates/store/src/backup.rs".to_string()],
            mode: None,
        }];

        let draft =
            build_skill_from_playbook(&memory, None, None, &extra_neg).expect("promote playbook");

        assert_eq!(draft.create_input.name, "ios-signing-fix");
        assert_eq!(
            draft.suggested_repo_path,
            ".bridge/skills/ios-signing-fix/SKILL.md"
        );
        assert_eq!(draft.create_input.modes, vec![SkillMode::Build]);
        assert_eq!(
            draft.create_input.activation.mode,
            SkillActivationMode::Triggered
        );
        assert_eq!(
            draft.create_input.activation.min_similarity_bps,
            DEFAULT_SKILL_MIN_SIMILARITY_BPS
        );
        // Priority clamped to [50, 90].
        assert_eq!(draft.create_input.activation.priority, 90);

        // Triggers split cleanly by category and strip milestone: metadata refs.
        assert_eq!(
            draft.create_input.triggers.paths,
            vec!["ios/**", "project.pbxproj"]
        );
        assert_eq!(
            draft.create_input.triggers.error_patterns,
            vec!["errSecInternalComponent", "SQLITE_BUSY"]
        );
        assert!(
            draft
                .create_input
                .triggers
                .keywords
                .contains(&"CodeSign".to_string())
        );
        assert!(
            draft
                .create_input
                .triggers
                .keywords
                .contains(&"ios".to_string())
        );
        assert!(
            !draft
                .create_input
                .triggers
                .keywords
                .iter()
                .any(|k| k.starts_with("milestone:"))
        );
        assert!(
            !draft
                .create_input
                .triggers
                .keywords
                .iter()
                .any(|k| k == "playbook")
        );

        // Starter evals: 2 positive + 2 sentinel negative + 1 extra negative = 5.
        assert_eq!(draft.create_input.evals.should_fire.len(), 2);
        assert_eq!(draft.create_input.evals.must_not_fire.len(), 3);
        assert_eq!(draft.eval_count, 5);

        // Round-trip rendered bridge-skill/v2 Markdown cleanly through parse_skill_markdown.
        let parsed = parse_skill_markdown(&draft.markdown, Some(&draft.suggested_repo_path))
            .expect("round-trip parse");
        assert_eq!(parsed.name, draft.create_input.name);
        assert_eq!(parsed.description, draft.create_input.description);
        assert_eq!(parsed.modes, draft.create_input.modes);
        assert_eq!(parsed.activation, draft.create_input.activation);
        assert_eq!(parsed.triggers, draft.create_input.triggers);
        assert_eq!(parsed.evals, draft.create_input.evals);
        assert_eq!(parsed.body, draft.create_input.body);
    }

    #[test]
    fn supports_overrides_and_unstructured_memories() {
        let mut memory = sample_playbook_memory();
        memory.kind = "gotcha".to_string();
        memory.body = "Always flush the WAL before cloning the test SQLite file.".to_string();
        memory.triggers.clear();
        memory.concepts.clear();
        memory.priority = 10;

        let draft = build_skill_from_playbook(
            &memory,
            Some("sqlite-wal-clone-guard"),
            Some(vec![SkillMode::Build, SkillMode::Review]),
            &[],
        )
        .expect("promote unstructured memory");

        assert_eq!(draft.create_input.name, "sqlite-wal-clone-guard");
        assert_eq!(
            draft.suggested_repo_path,
            ".bridge/skills/sqlite-wal-clone-guard/SKILL.md"
        );
        assert_eq!(
            draft.create_input.modes,
            vec![SkillMode::Build, SkillMode::Review]
        );
        assert_eq!(draft.create_input.activation.priority, 50);
        assert_eq!(
            draft.create_input.triggers.keywords,
            vec!["sqlite-wal-clone-guard"]
        );
        assert_eq!(draft.create_input.evals.should_fire.len(), 2);
        assert!(draft.create_input.evals.must_not_fire.len() >= 2);

        let parsed = parse_skill_markdown(&draft.markdown, Some(&draft.suggested_repo_path))
            .expect("parse unstructured draft");
        assert_eq!(parsed.evals, draft.create_input.evals);
    }

    #[test]
    fn rejects_empty_body_memory() {
        let mut memory = sample_playbook_memory();
        memory.body = "   ".to_string();
        assert!(build_skill_from_playbook(&memory, None, None, &[]).is_err());
    }
}
