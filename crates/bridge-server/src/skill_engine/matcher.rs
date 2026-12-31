//! Pure, precision-first skill trigger matching ("no false fires").
//!
//! Everything here is deterministic and I/O-free so it can be unit- and property-tested in
//! isolation:
//!
//! - `paths`: zero-backtracking-blowup glob matching against the turn's touched paths.
//! - `keywords`: case-insensitive matching on word/symbol boundaries (`"go"` never matches
//!   `"good"`, while `"SQLITE_BUSY"` or the multi-word `"code signing"` match cleanly).
//! - `error_patterns`: a bounded, linear-time wildcard matcher (`.*`, `.+`, `*`, `.`, optional
//!   `^`/`$` anchors, `\` escapes). Untrusted patterns are never compiled into a regex engine,
//!   so there is no catastrophic backtracking, no compile-size blowup, and no panic on
//!   malformed input.
//! - Semantic cosine gating with a calibrated, provider-aware threshold.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use bridge_core::{
    DEFAULT_SKILL_MIN_SIMILARITY_BPS, ProjectSkill, SkillActivationMode, SkillMode,
    SkillTriggerMatch,
};

use crate::memory::glob_matches;

/// Empirically calibrated default skill cosine threshold (`0.66`) for `nomic-embed-text` when a
/// skill keeps the untouched [`DEFAULT_SKILL_MIN_SIMILARITY_BPS`] (`0.62`).
///
/// `nomic-embed-text` is anisotropic: unrelated developer requests routinely score `0.45–0.63`
/// against short skill intent texts, while genuine paraphrases score `0.66–0.85` (see the
/// `skill_triggers_e2e_tests` live benchmark). `0.66` keeps the false-fire rate at zero on the
/// benchmark's must-not-fire set while preserving recall.
pub const NOMIC_EMBED_TEXT_DEFAULT_SKILL_MIN_SIMILARITY: f64 = 0.66;

/// Maximum characters of turn text scanned by the keyword and error-pattern matchers.
pub const MAX_TRIGGER_SCAN_CHARS: usize = 16_000;

/// Maximum matched entries listed per trigger kind in a human-readable reason.
const MAX_REASON_ENTRIES_PER_KIND: usize = 3;

/// Ranking weights (deterministic matches always outrank semantic-only matches).
const DETERMINISTIC_BASE_SCORE: f64 = 1.0;
const PATH_HIT_WEIGHT: f64 = 0.25;
const ERROR_HIT_WEIGHT: f64 = 0.20;
const KEYWORD_HIT_WEIGHT: f64 = 0.15;
const COSINE_BONUS_WEIGHT: f64 = 0.5;
const PRIORITY_WEIGHT: f64 = 0.001;
/// Hits counted per kind when scoring (keeps scores bounded for skills with huge trigger lists).
const MAX_SCORED_HITS_PER_KIND: usize = 4;

/// Resolves the effective skill-only cosine threshold (`0.0..=1.0`).
///
/// An admin-customized `min_similarity_bps` is always honored exactly. When a skill keeps the
/// default ([`DEFAULT_SKILL_MIN_SIMILARITY_BPS`]) and the active provider model is
/// `nomic-embed-text`, the empirically calibrated
/// [`NOMIC_EMBED_TEXT_DEFAULT_SKILL_MIN_SIMILARITY`] applies instead.
#[must_use]
pub fn effective_skill_min_similarity(min_similarity_bps: u16, provider_model: &str) -> f64 {
    if min_similarity_bps == DEFAULT_SKILL_MIN_SIMILARITY_BPS
        && provider_model
            .trim()
            .to_ascii_lowercase()
            .contains("nomic-embed-text")
    {
        return NOMIC_EMBED_TEXT_DEFAULT_SKILL_MIN_SIMILARITY;
    }
    (f64::from(min_similarity_bps) / 10_000.0).clamp(0.0, 1.0)
}

/// Lowercases `text`, collapses all whitespace runs to single spaces, and bounds the length.
#[must_use]
pub fn normalize_trigger_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(MAX_TRIGGER_SCAN_CHARS));
    let mut chars = 0_usize;
    for word in text.split_whitespace() {
        if chars >= MAX_TRIGGER_SCAN_CHARS {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
            chars += 1;
        }
        for ch in word.chars().flat_map(char::to_lowercase) {
            if chars >= MAX_TRIGGER_SCAN_CHARS {
                break;
            }
            out.push(ch);
            chars += 1;
        }
    }
    out
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Case-insensitive keyword match on word/symbol boundaries against already-normalized text
/// (see [`normalize_trigger_text`]).
///
/// A boundary is only required on an edge whose keyword character is itself a word character,
/// so `"-D warnings"` or `"C++"` still match naturally.
#[must_use]
pub fn keyword_matches(normalized_text: &str, keyword: &str) -> bool {
    let needle = normalize_trigger_text(keyword);
    let (Some(first), Some(last)) = (needle.chars().next(), needle.chars().next_back()) else {
        return false;
    };
    let check_before = is_word_char(first);
    let check_after = is_word_char(last);
    let mut start = 0_usize;
    while start <= normalized_text.len() {
        let Some(rest) = normalized_text.get(start..) else {
            break;
        };
        let Some(pos) = rest.find(&needle) else {
            break;
        };
        let abs = start + pos;
        let end = abs + needle.len();
        let before_ok = !check_before
            || normalized_text
                .get(..abs)
                .and_then(|s| s.chars().next_back())
                .is_none_or(|c| !is_word_char(c));
        let after_ok = !check_after
            || normalized_text
                .get(end..)
                .and_then(|s| s.chars().next())
                .is_none_or(|c| !is_word_char(c));
        if before_ok && after_ok {
            return true;
        }
        start = abs + first.len_utf8();
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PatternToken {
    Literal(char),
    AnyOne,
    AnyMany,
}

/// A compiled, bounded wildcard error pattern (never a backtracking regex).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorPattern {
    tokens: Vec<PatternToken>,
}

impl ErrorPattern {
    /// Compiles a regex-lite / glob error pattern. Returns `None` when the pattern has no literal
    /// content (e.g. `".*"`), which would otherwise fire on every turn.
    #[must_use]
    pub fn compile(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        let (anchored_start, body) = trimmed
            .strip_prefix('^')
            .map_or((false, trimmed), |rest| (true, rest));
        let (anchored_end, body) = if body.ends_with('$') && !body.ends_with("\\$") {
            (true, &body[..body.len() - 1])
        } else {
            (false, body)
        };
        let mut tokens = Vec::with_capacity(body.len() + 2);
        if !anchored_start {
            tokens.push(PatternToken::AnyMany);
        }
        let mut chars = body.chars().peekable();
        let mut literal_count = 0_usize;
        while let Some(ch) = chars.next() {
            match ch {
                '\\' => {
                    if let Some(escaped) = chars.next() {
                        tokens.push(PatternToken::Literal(escaped.to_ascii_lowercase()));
                        literal_count += 1;
                    }
                }
                '.' => match chars.peek() {
                    Some('*' | '+') => {
                        chars.next();
                        tokens.push(PatternToken::AnyMany);
                    }
                    _ => tokens.push(PatternToken::AnyOne),
                },
                '*' => tokens.push(PatternToken::AnyMany),
                other => {
                    for lower in other.to_lowercase() {
                        tokens.push(PatternToken::Literal(lower));
                    }
                    literal_count += 1;
                }
            }
        }
        if !anchored_end {
            tokens.push(PatternToken::AnyMany);
        }
        tokens.dedup_by(|a, b| *a == PatternToken::AnyMany && *b == PatternToken::AnyMany);
        (literal_count > 0).then_some(Self { tokens })
    }

    /// Matches against already-lowercased text in `O(text * pattern)` worst case with no
    /// exponential backtracking.
    #[must_use]
    pub fn matches(&self, lowercase_text: &str) -> bool {
        let text: Vec<char> = lowercase_text
            .chars()
            .take(MAX_TRIGGER_SCAN_CHARS)
            .collect();
        let pat = &self.tokens;
        let (mut t, mut p) = (0_usize, 0_usize);
        let mut star: Option<(usize, usize)> = None;
        while t < text.len() {
            match pat.get(p) {
                Some(PatternToken::AnyMany) => {
                    star = Some((p, t));
                    p += 1;
                }
                Some(PatternToken::AnyOne) => {
                    t += 1;
                    p += 1;
                }
                Some(PatternToken::Literal(c)) if *c == text[t] => {
                    t += 1;
                    p += 1;
                }
                _ => {
                    let Some((star_p, star_t)) = star else {
                        return false;
                    };
                    p = star_p + 1;
                    t = star_t + 1;
                    star = Some((star_p, star_t + 1));
                }
            }
        }
        pat[p..].iter().all(|tok| *tok == PatternToken::AnyMany)
    }
}

/// Matches one untrusted error pattern against already-normalized (lowercased) turn text.
/// Malformed or content-free patterns never match and never panic.
#[must_use]
pub fn error_pattern_matches(normalized_text: &str, pattern: &str) -> bool {
    ErrorPattern::compile(pattern).is_some_and(|compiled| compiled.matches(normalized_text))
}

/// Returns whether any touched path matches the glob `pattern`.
#[must_use]
pub fn path_trigger_matches(pattern: &str, touched_paths: &[String]) -> bool {
    touched_paths.iter().any(|path| glob_matches(pattern, path))
}

/// A turn prepared once for evaluation against every skill.
#[derive(Debug, Clone, Default)]
pub struct PreparedTurn {
    /// Lowercased, whitespace-collapsed, bounded turn text.
    pub normalized_text: String,
    /// Touched repository paths (trimmed, non-empty).
    pub touched_paths: Vec<String>,
    /// Turn mode, when known (`None` matches every skill mode filter).
    pub mode: Option<SkillMode>,
}

impl PreparedTurn {
    /// Prepares `query`, `touched_paths`, and `mode` for matching.
    #[must_use]
    pub fn new(query: &str, touched_paths: &[String], mode: Option<SkillMode>) -> Self {
        Self {
            normalized_text: normalize_trigger_text(query),
            touched_paths: touched_paths
                .iter()
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .collect(),
            mode,
        }
    }
}

/// Deterministic trigger hits for one skill.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeterministicHits {
    /// Matched `paths` globs.
    pub paths: Vec<String>,
    /// Matched `keywords`.
    pub keywords: Vec<String>,
    /// Matched `error_patterns`.
    pub errors: Vec<String>,
}

impl DeterministicHits {
    /// Whether no deterministic trigger fired.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty() && self.keywords.is_empty() && self.errors.is_empty()
    }
}

/// Evaluates every deterministic trigger of `skill` against `turn`.
#[must_use]
pub fn deterministic_hits(skill: &ProjectSkill, turn: &PreparedTurn) -> DeterministicHits {
    let triggers = &skill.triggers;
    let paths = if turn.touched_paths.is_empty() {
        Vec::new()
    } else {
        triggers
            .paths
            .iter()
            .filter(|pattern| path_trigger_matches(pattern, &turn.touched_paths))
            .cloned()
            .collect()
    };
    let (keywords, errors) = if turn.normalized_text.is_empty() {
        (Vec::new(), Vec::new())
    } else {
        (
            triggers
                .keywords
                .iter()
                .filter(|kw| keyword_matches(&turn.normalized_text, kw))
                .cloned()
                .collect(),
            triggers
                .error_patterns
                .iter()
                .filter(|pattern| error_pattern_matches(&turn.normalized_text, pattern))
                .cloned()
                .collect(),
        )
    };
    DeterministicHits {
        paths,
        keywords,
        errors,
    }
}

/// Whether `skill` is enabled (and not opted out by a project override) and applies to `mode`.
#[must_use]
pub fn skill_eligible(skill: &ProjectSkill, mode: Option<SkillMode>) -> bool {
    skill.enabled
        && !skill.overridden_disabled
        && mode.is_none_or(|m| skill.modes.is_empty() || skill.modes.contains(&m))
}

/// Whether `skill` takes part in automatic trigger evaluation (`triggered` activation only;
/// `always` skills are injected by the mode selector and `manual` skills never auto-fire).
#[must_use]
pub fn is_auto_triggered(skill: &ProjectSkill) -> bool {
    skill.activation.mode == SkillActivationMode::Triggered
}

/// Deduplicates skills by lowercase name: a higher-precedence source (`Admin > Repo >
/// HubGlobal`) shadows a same-named lower one regardless of activation mode or enabled flag;
/// among equal sources the later entry wins (matching `select_skills_for_mode`).
#[must_use]
pub fn dedupe_by_precedence(skills: &[ProjectSkill]) -> Vec<&ProjectSkill> {
    let mut by_name: BTreeMap<String, &ProjectSkill> = BTreeMap::new();
    for skill in skills {
        let key = skill.name.trim().to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        match by_name.get(&key) {
            Some(existing) if existing.source.precedence() < skill.source.precedence() => {}
            _ => {
                by_name.insert(key, skill);
            }
        }
    }
    by_name.into_values().collect()
}

fn usize_to_f64(value: usize) -> f64 {
    u32::try_from(value).map_or(f64::from(u32::MAX), f64::from)
}

/// Scores one triggered skill. Returns `None` when neither a deterministic trigger nor the
/// semantic gate (`cosine >= min_similarity`) fires.
///
/// Deterministic matches score `1.0 + 0.25·paths + 0.20·errors + 0.15·keywords +
/// 0.5·cosine (when it clears the gate) + 0.001·priority`, always above any semantic-only match
/// (`cosine + 0.001·priority <= 1.1 < 1.15`).
#[must_use]
pub fn score_triggered_skill(
    hits: &DeterministicHits,
    cosine: Option<f64>,
    min_similarity: f64,
    priority: u8,
) -> Option<f64> {
    let semantic = cosine.filter(|c| c.is_finite() && *c >= min_similarity);
    let priority_bonus = f64::from(priority) * PRIORITY_WEIGHT;
    if hits.is_empty() {
        return semantic.map(|c| c + priority_bonus);
    }
    let count = |n: usize| usize_to_f64(n.min(MAX_SCORED_HITS_PER_KIND));
    Some(
        DETERMINISTIC_BASE_SCORE
            + PATH_HIT_WEIGHT * count(hits.paths.len())
            + ERROR_HIT_WEIGHT * count(hits.errors.len())
            + KEYWORD_HIT_WEIGHT * count(hits.keywords.len())
            + semantic.map_or(0.0, |c| c * COSINE_BONUS_WEIGHT)
            + priority_bonus,
    )
}

/// Formats a concise trigger explanation, e.g. `"path: ios/**, keyword: CodeSign,
/// cosine=0.74"`. The cosine is listed only when it cleared the semantic gate.
#[must_use]
pub fn format_trigger_reason(
    hits: &DeterministicHits,
    cosine: Option<f64>,
    min_similarity: f64,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    for (label, values) in [
        ("path", &hits.paths),
        ("keyword", &hits.keywords),
        ("error", &hits.errors),
    ] {
        for value in values.iter().take(MAX_REASON_ENTRIES_PER_KIND) {
            parts.push(format!("{label}: {value}"));
        }
        if values.len() > MAX_REASON_ENTRIES_PER_KIND {
            parts.push(format!(
                "+{} more {label}s",
                values.len() - MAX_REASON_ENTRIES_PER_KIND
            ));
        }
    }
    if let Some(c) = cosine.filter(|c| c.is_finite() && *c >= min_similarity) {
        let mut s = String::new();
        let _ = write!(s, "cosine={c:.2}");
        parts.push(s);
    }
    parts.join(", ")
}

/// Estimated injected characters for a skill body (respecting `max_inject_chars`).
#[must_use]
pub fn estimated_inject_chars(skill: &ProjectSkill) -> usize {
    let body_chars = skill.body.trim().chars().count();
    skill
        .activation
        .max_inject_chars
        .map_or(body_chars, |max| body_chars.min(max))
}

/// Sorts matches by score (desc), priority (desc), then name and id (asc), and keeps at most
/// `cap` entries.
pub fn rank_and_cap(matches: &mut Vec<SkillTriggerMatch>, cap: usize) {
    matches.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.priority.cmp(&a.priority))
            .then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
            .then_with(|| a.skill_id.cmp(&b.skill_id))
    });
    matches.truncate(cap);
}

#[cfg(test)]
mod tests {
    use bridge_core::{SkillActivationConfig, SkillSource, SkillTriggers};

    use super::*;

    fn norm(s: &str) -> String {
        normalize_trigger_text(s)
    }

    #[test]
    fn keywords_respect_word_and_symbol_boundaries() {
        assert!(!keyword_matches(&norm("this looks good to me"), "go"));
        assert!(keyword_matches(&norm("rewrite the parser in Go"), "go"));
        assert!(keyword_matches(
            &norm("got SQLITE_BUSY: database is locked"),
            "SQLITE_BUSY"
        ));
        assert!(!keyword_matches(
            &norm("SQLITE_BUSY_RECOVERY"),
            "SQLITE_BUSY"
        ));
        assert!(keyword_matches(
            &norm("CodeSign failed for target"),
            "CodeSign"
        ));
        assert!(!keyword_matches(&norm("codesigning identity"), "CodeSign"));
        assert!(keyword_matches(
            &norm("the  Code\nSigning step broke"),
            "code signing"
        ));
        assert!(keyword_matches(
            &norm("cargo clippy -D warnings"),
            "-D warnings"
        ));
        assert!(keyword_matches(&norm("modern C++ build"), "C++"));
        assert!(!keyword_matches(&norm("anything"), "   "));
        assert!(keyword_matches(&norm("ünïcode café crash"), "CAFÉ"));
    }

    #[test]
    fn error_patterns_are_safe_wildcards() {
        let text = norm("error: No profiles for 'com.acme.app' were found in the keychain");
        assert!(error_pattern_matches(
            &text,
            "No profiles for .* were found"
        ));
        assert!(error_pattern_matches(&text, "no PROFILES for * were found"));
        assert!(!error_pattern_matches(
            &text,
            "No profiles for .* were deleted"
        ));
        assert!(error_pattern_matches(
            &norm("x509: certificate has expired"),
            "certificate has expired"
        ));
        assert!(error_pattern_matches(
            &norm("errSecInternalComponent"),
            "^errsec"
        ));
        assert!(!error_pattern_matches(
            &norm("an errSecInternalComponent"),
            "^errsec"
        ));
        assert!(error_pattern_matches(&norm("exit code 137"), "code 137$"));
        assert!(error_pattern_matches(&norm("cost was $5"), "cost was \\$5"));
        // Content-free patterns never fire on every turn.
        assert!(!error_pattern_matches(&text, ".*"));
        assert!(!error_pattern_matches(&text, "^$"));
        assert!(!error_pattern_matches(&text, ""));
        // Regex classes are treated literally (graceful, never a panic).
        assert!(!error_pattern_matches(&text, "[0-9]+ errors"));
    }

    #[test]
    fn pathological_patterns_stay_linear() {
        let haystack = "a".repeat(MAX_TRIGGER_SCAN_CHARS * 2);
        let pattern = format!("{}b", "a*".repeat(90));
        let started = std::time::Instant::now();
        assert!(!error_pattern_matches(&haystack, &pattern));
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn calibrated_threshold_only_applies_to_untouched_nomic_default() {
        let nomic =
            effective_skill_min_similarity(DEFAULT_SKILL_MIN_SIMILARITY_BPS, "nomic-embed-text");
        assert!((nomic - NOMIC_EMBED_TEXT_DEFAULT_SKILL_MIN_SIMILARITY).abs() < f64::EPSILON);
        let custom = effective_skill_min_similarity(7_100, "nomic-embed-text:latest");
        assert!((custom - 0.71).abs() < 1e-9);
        let other = effective_skill_min_similarity(
            DEFAULT_SKILL_MIN_SIMILARITY_BPS,
            "text-embedding-3-small",
        );
        assert!((other - 0.62).abs() < 1e-9);
    }

    #[test]
    fn deterministic_scores_outrank_semantic_only() {
        let kw = DeterministicHits {
            keywords: vec!["x".into()],
            ..DeterministicHits::default()
        };
        let det = score_triggered_skill(&kw, None, 0.62, 0).unwrap_or_default();
        let sem = score_triggered_skill(&DeterministicHits::default(), Some(1.0), 0.62, 100)
            .unwrap_or_default();
        assert!(det > sem, "{det} vs {sem}");
        assert!(
            score_triggered_skill(&DeterministicHits::default(), Some(0.61), 0.62, 50).is_none()
        );
        assert!(score_triggered_skill(&DeterministicHits::default(), None, 0.62, 50).is_none());
        let reason = format_trigger_reason(
            &DeterministicHits {
                paths: vec!["ios/**".into()],
                keywords: vec!["CodeSign".into()],
                errors: Vec::new(),
            },
            Some(0.744),
            0.62,
        );
        assert_eq!(reason, "path: ios/**, keyword: CodeSign, cosine=0.74");
    }

    #[test]
    fn eligibility_and_precedence() {
        let mk = |name: &str, source: SkillSource, enabled: bool| ProjectSkill {
            id: format!("{source}:{name}"),
            name: name.to_string(),
            source,
            enabled,
            modes: vec![SkillMode::Build],
            activation: SkillActivationConfig {
                mode: SkillActivationMode::Triggered,
                ..SkillActivationConfig::default()
            },
            triggers: SkillTriggers::default(),
            ..ProjectSkill::default()
        };
        let skills = vec![
            mk("deploy", SkillSource::HubGlobal, true),
            mk("deploy", SkillSource::Admin, false),
            mk("lint", SkillSource::HubGlobal, true),
            mk("Lint", SkillSource::Repo, true),
        ];
        let deduped = dedupe_by_precedence(&skills);
        let ids: Vec<&str> = deduped.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["admin:deploy", "repo:Lint"]);
        assert!(!skill_eligible(deduped[0], Some(SkillMode::Build)));
        assert!(skill_eligible(deduped[1], Some(SkillMode::Build)));
        assert!(skill_eligible(deduped[1], None));
        assert!(!skill_eligible(deduped[1], Some(SkillMode::Review)));
        let mut opted_out = deduped[1].clone();
        opted_out.overridden_disabled = true;
        assert!(!skill_eligible(&opted_out, None));
    }

    /// Deterministic xorshift generator for dependency-free randomized invariant checks.
    struct XorShift(u64);

    impl XorShift {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn string(&mut self, alphabet: &[char], max_len: u64) -> String {
            let len = self.next() % (max_len + 1);
            (0..len)
                .map(|_| {
                    let idx = usize::try_from(self.next() % alphabet.len() as u64).unwrap_or(0);
                    alphabet[idx]
                })
                .collect()
        }
    }

    #[test]
    fn randomized_matchers_never_panic_and_literals_self_match() {
        let alphabet: Vec<char> = "aZ09 _-.*+?^$\\[](){}|/\u{e9}\u{1f600}\t\n"
            .chars()
            .collect();
        let letters: Vec<char> = ('a'..='z').collect();
        let mut rng = XorShift(0x9e37_79b9_7f4a_7c15);
        for _ in 0..4_000 {
            let text = rng.string(&alphabet, 300);
            let pattern = rng.string(&alphabet, 64);
            let normalized = normalize_trigger_text(&text);
            let _ = error_pattern_matches(&normalized, &pattern);
            let _ = keyword_matches(&normalized, &pattern);

            let mut word = rng.string(&letters, 12);
            if word.len() < 3 {
                word.push_str("abc");
            }
            let haystack = normalize_trigger_text(&format!("prefix {word} suffix"));
            assert!(error_pattern_matches(&haystack, &word), "{word}");
            assert!(keyword_matches(&haystack, &word), "{word}");
        }
    }
}
