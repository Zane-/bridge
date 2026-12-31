//! Pure scoring, hybrid `RRF` fusion, glob/keyword trigger matching, memory filtering, and
//! lexical similarity helpers used by [`crate::memory::recall::MemoryEngine`].

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};

use bridge_core::{MemoryFilter, MemoryRecallHit, MemoryRecallMode, ProjectMemory};

/// Reciprocal Rank Fusion smoothing constant (`k = 60`).
pub const RRF_K: f64 = 60.0;
/// Hybrid `RRF` weight assigned to dense vector cosine ranking.
pub const RRF_WEIGHT_VECTOR: f64 = 0.55;
/// Hybrid `RRF` weight assigned to lexical `FTS5` `BM25` ranking.
pub const RRF_WEIGHT_BM25: f64 = 0.30;
/// Hybrid `RRF` weight assigned to glob/keyword trigger ranking.
pub const RRF_WEIGHT_TRIGGER: f64 = 0.15;
/// Tiny priority tie-breaker added to combined `RRF` scores (`priority * 0.0001`).
pub const PRIORITY_TIEBREAK_WEIGHT: f64 = 0.0001;
/// Cosine similarity threshold for semantic duplicate detection (`>= 0.88`).
pub const SIMILAR_COSINE_THRESHOLD: f64 = 0.88;
/// Token-overlap Jaccard threshold for lexical duplicate fallback (`>= 0.55`).
pub const SIMILAR_LEXICAL_JACCARD_THRESHOLD: f64 = 0.55;

const STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "by", "for", "from", "has", "have", "in", "is",
    "it", "of", "on", "or", "that", "the", "this", "to", "was", "were", "with",
];

pub(crate) fn rank_to_f64(rank: usize) -> f64 {
    f64::from(u32::try_from(rank).unwrap_or(u32::MAX))
}

pub(crate) fn resolve_recall_modes(
    requested: Option<&[MemoryRecallMode]>,
    include_hidden: bool,
    default_modes: &[MemoryRecallMode],
) -> Vec<MemoryRecallMode> {
    let base = requested
        .filter(|slice| !slice.is_empty())
        .unwrap_or(default_modes);
    base.iter()
        .copied()
        .filter(|mode| include_hidden || *mode != MemoryRecallMode::Hidden)
        .collect()
}

pub(crate) fn matches_concepts_and_kinds(
    memory: &ProjectMemory,
    concepts: &[String],
    kinds: &[String],
) -> bool {
    let concept_ok = concepts.is_empty()
        || concepts.iter().any(|wanted| {
            let clean = wanted.trim().to_ascii_lowercase();
            !clean.is_empty()
                && memory
                    .concepts
                    .iter()
                    .any(|c| c.eq_ignore_ascii_case(&clean))
        });
    let kind_ok = kinds.is_empty()
        || kinds.iter().any(|wanted| {
            let clean = wanted.trim();
            !clean.is_empty() && memory.kind.eq_ignore_ascii_case(clean)
        });
    concept_ok && kind_ok
}

pub(crate) fn memory_matches_filter(memory: &ProjectMemory, filter: &MemoryFilter) -> bool {
    if let Some(ref slug) = filter.project_slug {
        let clean = slug.trim();
        if !clean.is_empty() && !memory.project_slug.eq_ignore_ascii_case(clean) {
            return false;
        }
    }
    if let Some(recall) = filter.recall
        && memory.recall != recall
    {
        return false;
    }
    if !filter.recall_modes.is_empty() && !filter.recall_modes.contains(&memory.recall) {
        return false;
    }
    if filter.exclude_hidden && memory.recall == MemoryRecallMode::Hidden {
        return false;
    }
    if let Some(ref kind) = filter.kind {
        let clean = kind.trim();
        if !clean.is_empty() && !memory.kind.eq_ignore_ascii_case(clean) {
            return false;
        }
    }
    if let Some(ref concept) = filter.concept {
        let clean = concept.trim();
        if !clean.is_empty()
            && !memory
                .concepts
                .iter()
                .any(|c| c.eq_ignore_ascii_case(clean))
        {
            return false;
        }
    }
    if let Some(source) = filter.source
        && memory.source != source
    {
        return false;
    }
    if let Some(confidence) = filter.confidence
        && memory.confidence != confidence
    {
        return false;
    }
    let agent_filter = filter
        .agent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if !memory.scope.matches(agent_filter, filter.mode) {
        return false;
    }
    if let Some(ref q) = filter.query {
        let needle = q.trim().to_ascii_lowercase();
        if !needle.is_empty() && !memory_contains_substring(memory, &needle) {
            return false;
        }
    }
    true
}

fn memory_contains_substring(memory: &ProjectMemory, needle_lower: &str) -> bool {
    memory.title.to_ascii_lowercase().contains(needle_lower)
        || memory.body.to_ascii_lowercase().contains(needle_lower)
        || memory.slug.to_ascii_lowercase().contains(needle_lower)
        || memory
            .concepts
            .iter()
            .any(|c| c.to_ascii_lowercase().contains(needle_lower))
        || memory
            .triggers
            .iter()
            .any(|t| t.to_ascii_lowercase().contains(needle_lower))
}

pub(crate) fn sort_memories_canonical(memories: &mut [ProjectMemory]) {
    memories.sort_by(|a, b| {
        b.priority
            .cmp(&a.priority)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| {
                a.slug
                    .to_ascii_lowercase()
                    .cmp(&b.slug.to_ascii_lowercase())
            })
            .then_with(|| a.id.cmp(&b.id))
    });
}

pub(crate) fn extract_substantive_tokens(raw: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut all = Vec::new();
    for piece in raw.split(|c: char| !c.is_alphanumeric()) {
        let lower = piece.to_ascii_lowercase();
        if !lower.is_empty() && seen.insert(lower.clone()) {
            all.push(lower);
        }
    }
    let substantive: Vec<String> = all
        .iter()
        .filter(|tok| tok.chars().count() >= 2 && !STOPWORDS.contains(&tok.as_str()))
        .cloned()
        .collect();
    if substantive.is_empty() {
        all
    } else {
        substantive
    }
}

fn text_has_token_prefix(haystack_lower: &str, token: &str) -> bool {
    haystack_lower
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| !word.is_empty() && word.starts_with(token))
}

pub(crate) fn score_repo_memory_lexical(memory: &ProjectMemory, query_tokens: &[String]) -> f64 {
    let title_l = memory.title.to_ascii_lowercase();
    let body_l = memory.body.to_ascii_lowercase();
    let concepts_l = memory.concepts.join(" ").to_ascii_lowercase();
    let triggers_l = memory.triggers.join(" ").to_ascii_lowercase();

    let mut score = 0.0_f64;
    for tok in query_tokens {
        if text_has_token_prefix(&title_l, tok) {
            score += 3.0;
        }
        if text_has_token_prefix(&concepts_l, tok) {
            score += 2.5;
        }
        if text_has_token_prefix(&triggers_l, tok) {
            score += 2.5;
        }
        if text_has_token_prefix(&body_l, tok) {
            score += 1.0;
        }
    }
    score
}

/// Additional deterministic boost applied when an authored glob or path-segment trigger
/// matches a turn's `touched_paths` directly.
const DIRECT_PATH_TRIGGER_BONUS: f64 = 0.25;

/// Extracts explicit compound technical identifiers (`_` or `::` separated symbols like
/// `SQLITE_BUSY_SNAPSHOT`, `BRIDGE_MEMORY_EMBEDDING_URL`, `std::fs`) from a raw query.
fn extract_compound_identifiers(raw: &str) -> (Vec<String>, bool) {
    let mut compounds = Vec::new();
    let mut seen = BTreeSet::new();
    let mut total_substantive_words = 0_usize;
    let mut compound_words = 0_usize;

    for piece in raw.split_whitespace() {
        let cleaned = piece.trim_matches(|c: char| !c.is_alphanumeric() && c != '_' && c != ':');
        if cleaned.is_empty() {
            continue;
        }
        let lower = cleaned.to_ascii_lowercase();
        let is_stopword = lower.chars().count() < 2 || STOPWORDS.contains(&lower.as_str());
        if !is_stopword {
            total_substantive_words += 1;
        }
        let has_sep = lower.contains('_') || lower.contains("::");
        let segs = lower
            .split(|c: char| !c.is_alphanumeric())
            .filter(|s| !s.is_empty())
            .count();
        if has_sep && segs >= 2 {
            compound_words += 1;
            if seen.insert(lower.clone()) {
                compounds.push(lower);
            }
        }
    }

    let compound_only = !compounds.is_empty()
        && total_substantive_words > 0
        && compound_words == total_substantive_words;
    (compounds, compound_only)
}

fn memory_matches_compound_identifier(
    title_l: &str,
    concepts_l: &str,
    triggers_l: &str,
    body_l: &str,
    compound_ids: &[String],
) -> bool {
    compound_ids.iter().any(|sym| {
        contains_phrase_with_boundaries(title_l, sym)
            || contains_phrase_with_boundaries(triggers_l, sym)
            || contains_phrase_with_boundaries(concepts_l, sym)
            || contains_phrase_with_boundaries(body_l, sym)
    })
}

/// Evaluates whether a lexical `BM25` hit represents a genuine match rather than a stray 1-token
/// `FTS5 OR` collision, returning `Some(quality)` in `[0.25, 1.0]` when accepted.
fn evaluate_lexical_match(
    memory: &ProjectMemory,
    query_tokens: &[String],
    compound_ids: &[String],
    compound_only: bool,
) -> Option<f64> {
    if query_tokens.is_empty() {
        return None;
    }
    let title_l = memory.title.to_ascii_lowercase();
    let concepts_l = memory.concepts.join(" ").to_ascii_lowercase();
    let triggers_l = memory.triggers.join(" ").to_ascii_lowercase();
    let body_l = memory.body.to_ascii_lowercase();

    let exact_compound_hit = !compound_ids.is_empty()
        && memory_matches_compound_identifier(
            &title_l,
            &concepts_l,
            &triggers_l,
            &body_l,
            compound_ids,
        );
    if compound_only {
        return exact_compound_hit.then_some(1.0);
    }
    if exact_compound_hit {
        return Some(1.0);
    }

    let mut matched_distinct = 0_usize;
    let mut high_value_hits = 0_usize;
    for tok in query_tokens {
        let in_high = text_has_token_prefix(&title_l, tok)
            || text_has_token_prefix(&concepts_l, tok)
            || text_has_token_prefix(&triggers_l, tok);
        if in_high {
            high_value_hits += 1;
            matched_distinct += 1;
        } else if text_has_token_prefix(&body_l, tok) {
            matched_distinct += 1;
        }
    }

    let passed = if query_tokens.len() <= 2 {
        matched_distinct >= 1
    } else if query_tokens.len() <= 5 {
        matched_distinct >= 2
    } else {
        (matched_distinct >= 2 && high_value_hits >= 1) || matched_distinct >= 3
    };
    if !passed {
        return None;
    }

    let coverage = rank_to_f64(matched_distinct) / rank_to_f64(query_tokens.len());
    Some(coverage.clamp(0.25, 1.0))
}

/// Combines vector, lexical `BM25`, and trigger rank maps via cosine- & coverage-aware weighted
/// `RRF` (`k = 60`), applies the noise/relevance threshold gate, and returns top-K sorted
/// [`MemoryRecallHit`]s.
#[allow(clippy::too_many_arguments)]
pub(crate) fn fuse_rrf_hits<'a, F>(
    lookup_memory: F,
    raw_query: &str,
    vec_ranks: &HashMap<String, (usize, f64)>,
    bm25_ranks: &HashMap<String, (usize, f64)>,
    trig_ranks: &HashMap<String, (usize, f64, String)>,
    query_tokens: &[String],
    used_vector: bool,
    min_similarity: f64,
    top_k: usize,
) -> Vec<MemoryRecallHit>
where
    F: Fn(&str) -> Option<&'a ProjectMemory>,
{
    let candidate_ids: BTreeSet<&str> = vec_ranks
        .keys()
        .chain(bm25_ranks.keys())
        .chain(trig_ranks.keys())
        .map(String::as_str)
        .collect();

    let (w_vec, w_bm25, w_trig) = if used_vector {
        (RRF_WEIGHT_VECTOR, RRF_WEIGHT_BM25, RRF_WEIGHT_TRIGGER)
    } else {
        let lex_total = RRF_WEIGHT_BM25 + RRF_WEIGHT_TRIGGER;
        (
            0.0,
            RRF_WEIGHT_BM25 / lex_total,
            RRF_WEIGHT_TRIGGER / lex_total,
        )
    };
    let rrf_scale = RRF_K + 1.0;
    let (compound_ids, compound_only) = extract_compound_identifiers(raw_query);

    let mut hits = Vec::new();
    for id in candidate_ids {
        let Some(memory) = lookup_memory(id) else {
            continue;
        };
        let vec_entry = vec_ranks.get(id).copied();
        let bm25_entry = bm25_ranks.get(id).copied();
        let trig_entry = trig_ranks.get(id);

        let cosine = vec_entry.map(|(_, c)| c);
        let bm25 = bm25_entry.map(|(_, b)| b);
        let vec_qualified = if used_vector {
            vec_entry.filter(|&(_, c)| c >= min_similarity)
        } else {
            None
        };
        let lex_quality = if bm25.is_some() {
            evaluate_lexical_match(memory, query_tokens, &compound_ids, compound_only)
        } else {
            None
        };

        let accepted = vec_qualified.is_some() || trig_entry.is_some() || lex_quality.is_some();
        if !accepted {
            continue;
        }

        let vec_part = vec_qualified.map_or(0.0, |(rank, cos)| {
            w_vec * cos * rrf_scale / (RRF_K + rank_to_f64(rank))
        });
        let bm25_part = match (bm25_entry, lex_quality) {
            (Some((rank, _)), Some(quality)) => {
                w_bm25 * quality * rrf_scale / (RRF_K + rank_to_f64(rank))
            }
            _ => 0.0,
        };
        let trig_part = trig_entry.map_or(0.0, |(rank, trig_score, _)| {
            let base = w_trig * rrf_scale / (RRF_K + rank_to_f64(*rank));
            if *trig_score >= 0.99 {
                base + DIRECT_PATH_TRIGGER_BONUS
            } else {
                base
            }
        });
        let score = vec_part
            + bm25_part
            + trig_part
            + f64::from(memory.priority) * PRIORITY_TIEBREAK_WEIGHT;

        let effective_bm25 = lex_quality.and(bm25);
        let reason = format_recall_reason(
            vec_qualified.map(|(_, c)| c).or(cosine),
            effective_bm25,
            trig_entry.map(|(_, _, l)| l.as_str()),
        );
        hits.push(MemoryRecallHit {
            memory: memory.clone(),
            score,
            vector_score: cosine,
            lexical_score: effective_bm25,
            trigger_boost: trig_part,
            reason,
        });
    }

    hits.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(Ordering::Equal)
            .then_with(|| b.memory.priority.cmp(&a.memory.priority))
            .then_with(|| b.memory.updated_at.cmp(&a.memory.updated_at))
            .then_with(|| a.memory.id.cmp(&b.memory.id))
    });
    hits.truncate(top_k);
    hits
}

fn format_recall_reason(cosine: Option<f64>, bm25: Option<f64>, trigger: Option<&str>) -> String {
    let mut parts = Vec::new();
    if let Some(c) = cosine {
        parts.push(format!("cosine={c:.2}"));
    }
    if let Some(b) = bm25 {
        parts.push(format!("bm25={b:.2}"));
    }
    if let Some(label) = trigger {
        parts.push(format!("trigger={label}"));
    }
    parts.join(", ")
}

fn normalize_path_for_glob(raw: &str) -> String {
    let replaced = raw.trim().replace('\\', "/");
    let stripped = replaced.trim_start_matches("./").trim_start_matches('/');
    stripped.to_ascii_lowercase()
}

/// Case-insensitive path glob matcher supporting `*`, `**`, and `?` without backtracking blowups.
#[must_use]
pub fn glob_matches(pattern: &str, candidate: &str) -> bool {
    let pat_trimmed = pattern
        .trim()
        .trim_start_matches("./")
        .trim_start_matches('/');
    let cand_trimmed = candidate
        .trim()
        .trim_start_matches("./")
        .trim_start_matches('/');
    if pat_trimmed.is_empty() || cand_trimmed.is_empty() {
        return false;
    }
    if !cand_trimmed.starts_with('\\')
        && !cand_trimmed.starts_with(".\\")
        && let Some((first_pat, _)) = pat_trimmed.split_once('/')
        && !first_pat.is_empty()
        && !first_pat.contains('*')
        && !first_pat.contains('?')
        && !first_pat.contains('\\')
    {
        let first_cand = cand_trimmed.split(['/', '\\']).next().unwrap_or("");
        if !first_cand.eq_ignore_ascii_case(first_pat) {
            return false;
        }
    }

    let pat_norm = normalize_path_for_glob(pattern);
    let cand_norm = normalize_path_for_glob(candidate);
    if pat_norm.is_empty() || cand_norm.is_empty() {
        return false;
    }
    let p_segs: Vec<&str> = pat_norm.split('/').filter(|s| !s.is_empty()).collect();
    let t_segs: Vec<&str> = cand_norm.split('/').filter(|s| !s.is_empty()).collect();
    if p_segs.is_empty() || t_segs.is_empty() {
        return false;
    }

    let mut dp = vec![vec![false; t_segs.len() + 1]; p_segs.len() + 1];
    dp[0][0] = true;
    for i in 1..=p_segs.len() {
        if p_segs[i - 1] == "**" {
            dp[i][0] = dp[i - 1][0];
            for j in 1..=t_segs.len() {
                dp[i][j] = dp[i - 1][j] || dp[i][j - 1];
            }
        } else {
            for j in 1..=t_segs.len() {
                if dp[i - 1][j - 1] && segment_glob_matches(p_segs[i - 1], t_segs[j - 1]) {
                    dp[i][j] = true;
                }
            }
        }
    }
    dp[p_segs.len()][t_segs.len()]
}

fn segment_glob_matches(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0_usize, 0_usize);
    let (mut star_idx, mut match_idx) = (None, 0_usize);

    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_idx = Some(pi);
            match_idx = ti;
            pi += 1;
        } else if let Some(star) = star_idx {
            pi = star + 1;
            match_idx += 1;
            ti = match_idx;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn contains_phrase_with_boundaries(haystack_lower: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return false;
    }
    let mut start = 0_usize;
    while let Some(rel) = haystack_lower[start..].find(needle_lower) {
        let abs = start + rel;
        let end = abs + needle_lower.len();
        let before_ok = haystack_lower[..abs]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        let after_ok = haystack_lower[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric());
        if before_ok && after_ok {
            return true;
        }
        start = abs + needle_lower.len().max(1);
        if start >= haystack_lower.len() {
            break;
        }
    }
    false
}

/// Pre-normalized query and path buffers reused across many memories during trigger scanning.
pub(crate) struct PreparedTriggerQuery {
    query_lower: String,
    query_words: Vec<String>,
    touched_paths_norm: Vec<String>,
}

impl PreparedTriggerQuery {
    pub(crate) fn new(query: &str, touched_paths: &[String]) -> Self {
        let query_lower = query.to_ascii_lowercase();
        let query_words = query
            .split_whitespace()
            .map(|w| {
                w.trim_matches(|c: char| matches!(c, '`' | '"' | '\'' | ',' | ';' | '(' | ')'))
                    .to_string()
            })
            .filter(|w| !w.is_empty())
            .collect();
        let touched_paths_norm = touched_paths
            .iter()
            .map(|p| normalize_path_for_glob(p))
            .filter(|p| !p.is_empty())
            .collect();
        Self {
            query_lower,
            query_words,
            touched_paths_norm,
        }
    }
}

/// Evaluates `memory.triggers` against a pre-normalized [`PreparedTriggerQuery`].
#[must_use]
pub(crate) fn score_memory_triggers_prepared(
    memory: &ProjectMemory,
    prepared: &PreparedTriggerQuery,
) -> Option<(f64, String)> {
    if memory.triggers.is_empty() {
        return None;
    }

    let mut best_score = 0.0_f64;
    let mut match_count = 0_usize;
    let mut best_label = String::new();

    for raw_trigger in &memory.triggers {
        let trigger = raw_trigger.trim();
        if trigger.is_empty() {
            continue;
        }
        let is_glob = trigger.contains('*') || trigger.contains('?') || trigger.contains('/');
        let mut trigger_hit_score = 0.0_f64;

        if is_glob {
            if prepared
                .touched_paths_norm
                .iter()
                .any(|p| glob_matches(trigger, p))
            {
                trigger_hit_score = 1.0;
            } else if prepared
                .query_words
                .iter()
                .any(|w| glob_matches(trigger, w))
            {
                trigger_hit_score = 0.85;
            }
        } else {
            let trig_lower = trigger.to_ascii_lowercase();
            let path_segment_hit = prepared
                .touched_paths_norm
                .iter()
                .any(|p| p.split('/').any(|seg| seg == trig_lower));
            if path_segment_hit {
                trigger_hit_score = 1.0;
            } else if contains_phrase_with_boundaries(&prepared.query_lower, &trig_lower) {
                trigger_hit_score = 0.8;
            }
        }

        if trigger_hit_score > 0.0 {
            match_count += 1;
            if trigger_hit_score > best_score {
                best_score = trigger_hit_score;
                best_label = trigger.to_string();
            }
        }
    }

    if match_count == 0 {
        return None;
    }
    let extra = u32::try_from(match_count.saturating_sub(1).min(2)).unwrap_or(2);
    let score = (best_score + 0.1 * f64::from(extra)).min(1.0);
    Some((score, best_label))
}

/// Evaluates `memory.triggers` against `query` and `touched_paths`.
///
/// Returns `Some((score, matched_label))` when at least one glob or keyword trigger matches.
#[must_use]
pub fn score_memory_triggers(
    memory: &ProjectMemory,
    query: &str,
    touched_paths: &[String],
) -> Option<(f64, String)> {
    if memory.triggers.is_empty() {
        return None;
    }
    let prepared = PreparedTriggerQuery::new(query, touched_paths);
    score_memory_triggers_prepared(memory, &prepared)
}

pub(crate) fn build_similarity_probe_text(title: &str, body: &str, concepts: &[String]) -> String {
    let mut out = String::new();
    out.push_str(title.trim());
    if !concepts.is_empty() {
        out.push_str("\nconcepts: ");
        out.push_str(&concepts.join(", "));
    }
    out.push_str("\n\n");
    out.push_str(body.trim());
    out
}

/// Fast indexed duplicate scorer using pre-computed normalized titles and inverted token counts,
/// producing mathematically identical Jaccard / cosine / exact-title scores without re-tokenizing
/// the entire project corpus on every write.
#[allow(clippy::too_many_arguments)]
pub(crate) fn score_similar_indexed(
    memories: &[ProjectMemory],
    by_id: &HashMap<String, usize>,
    norm_titles: &HashMap<String, Vec<usize>>,
    token_counts: &[usize],
    token_postings: &HashMap<String, Vec<usize>>,
    cosine_scores: &HashMap<String, f64>,
    title: &str,
    body: &str,
    concepts: &[String],
    exclude_id: Option<&str>,
    max_results: usize,
) -> Vec<MemoryRecallHit> {
    let probe_title_norm = normalize_title_for_match(title);
    let probe_tokens = tokenize_for_similarity(title, body, concepts);
    let probe_len = probe_tokens.len();

    let mut intersection_counts: HashMap<usize, usize> = HashMap::new();
    for tok in &probe_tokens {
        if let Some(postings) = token_postings.get(tok) {
            for &idx in postings {
                *intersection_counts.entry(idx).or_insert(0) += 1;
            }
        }
    }

    let mut candidate_indices: BTreeSet<usize> = BTreeSet::new();
    for (&idx, &inter) in &intersection_counts {
        if let Some(&cand_len) = token_counts.get(idx) {
            let union = probe_len + cand_len - inter;
            if union > 0
                && rank_to_f64(inter) / rank_to_f64(union) >= SIMILAR_LEXICAL_JACCARD_THRESHOLD
            {
                candidate_indices.insert(idx);
            }
        }
    }
    if !probe_title_norm.is_empty()
        && let Some(matches) = norm_titles.get(&probe_title_norm)
    {
        candidate_indices.extend(matches.iter().copied());
    }
    for (id, &cos) in cosine_scores {
        if cos >= SIMILAR_COSINE_THRESHOLD
            && let Some(&idx) = by_id.get(id)
        {
            candidate_indices.insert(idx);
        }
    }

    let mut hits = Vec::new();
    for idx in candidate_indices {
        let Some(memory) = memories.get(idx) else {
            continue;
        };
        if memory.recall == MemoryRecallMode::Hidden {
            continue;
        }
        if exclude_id.is_some_and(|ex| memory.id == ex) {
            continue;
        }
        let vec_score = cosine_scores.get(&memory.id).copied();
        let inter = intersection_counts.get(&idx).copied().unwrap_or(0);
        let cand_len = token_counts.get(idx).copied().unwrap_or(0);
        let union = probe_len + cand_len - inter;
        let jaccard = if union > 0 {
            rank_to_f64(inter) / rank_to_f64(union)
        } else {
            0.0
        };
        let exact_title = !probe_title_norm.is_empty()
            && probe_title_norm == normalize_title_for_match(&memory.title);

        let vec_match = vec_score.is_some_and(|c| c >= SIMILAR_COSINE_THRESHOLD);
        let lex_match = jaccard >= SIMILAR_LEXICAL_JACCARD_THRESHOLD || exact_title;
        if !vec_match && !lex_match {
            continue;
        }

        let lexical_score = if exact_title {
            jaccard.max(0.95)
        } else {
            jaccard
        };
        let combined_score = vec_score.map_or(lexical_score, |c| c.max(lexical_score));

        let mut reasons = Vec::new();
        if let Some(c) = vec_score
            && c >= SIMILAR_COSINE_THRESHOLD
        {
            reasons.push(format!("cosine={c:.2}"));
        }
        if exact_title {
            reasons.push("exact_title".to_string());
        } else if jaccard >= SIMILAR_LEXICAL_JACCARD_THRESHOLD {
            reasons.push(format!("jaccard={jaccard:.2}"));
        }

        hits.push(MemoryRecallHit {
            memory: memory.clone(),
            score: combined_score,
            vector_score: vec_score,
            lexical_score: Some(lexical_score),
            trigger_boost: 0.0,
            reason: reasons.join(", "),
        });
    }

    hits.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(Ordering::Equal)
            .then_with(|| b.memory.priority.cmp(&a.memory.priority))
            .then_with(|| a.memory.id.cmp(&b.memory.id))
    });
    hits.truncate(max_results);
    hits
}

pub(crate) fn normalize_title_for_match(title: &str) -> String {
    title
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn tokenize_for_similarity(
    title: &str,
    body: &str,
    concepts: &[String],
) -> BTreeSet<String> {
    let mut tokens = BTreeSet::new();
    for src in [title, body] {
        for tok in extract_substantive_tokens(src) {
            tokens.insert(tok);
        }
    }
    for concept in concepts {
        for tok in extract_substantive_tokens(concept) {
            tokens.insert(tok);
        }
    }
    tokens
}
