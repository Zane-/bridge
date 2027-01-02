//! In-house deterministic local contextual normalizer for live dictation transcripts.
//!
//! Runs with zero API keys and sub-millisecond latency:
//! - Resolves spoken `@agent` mentions against Hub and client agent hints.
//! - Normalizes multi-word engineering compounds (`re base` -> `rebase`, `work tree` -> `worktree`,
//!   `auto merge` -> `auto-merge`, `sequel lite` -> `SQLite`).
//! - Delegates contextual homophone disambiguation to [`super::dictation_homophones`].
//! - Restores canonical casing for known file paths and code symbols present in context.

use std::collections::{BTreeMap, BTreeSet};

use super::dictation::PolishAgentHint;
use super::dictation_context::PolishContext;
use super::dictation_homophones::{
    SEQUEL_MEDIA_GUARDS, SQL_CUES, draft_prefix_tail_has, normalize_contextual_homophones,
};

const MENTION_STOPWORDS: &str = "all and app bot dev for from here home mac main new now one ops \
    our out pro run test that the this web with work you";

/// Curated pure-alphabetic technical acronyms safe to restore from context without shout-casing
/// arbitrary uppercase prose words like `NOT`, `READY`, or `BLOCKED`.
const SAFE_TECH_ACRONYMS: &str = "api apns ast aws cdn cli cpu css csv dag dns dom eof fts gcp \
    gpu grpc html http https ide ios json jwt lan lfu llm lru mcp mlx npm oauth orm rbac rms rpc \
    sdk sha sql sse ssh ssl tcp tls ttl udp uri url utc uuid vpc wal wasm wsl xml yaml";

/// Byte-spanning whitespace-delimited token with stripped wrapper punctuation.
#[derive(Debug, Clone)]
pub(crate) struct TokenSpan<'a> {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) lead: &'a str,
    pub(crate) core: &'a str,
    pub(crate) trail: &'a str,
    pub(crate) lower: String,
    pub(crate) quoted_code: bool,
    pub(crate) sentence_start: bool,
    pub(crate) after_comma: bool,
}

#[must_use]
pub(crate) fn has_word(list: &str, word: &str) -> bool {
    list.split_ascii_whitespace().any(|w| w == word)
}

/// Applies deterministic, context-aware normalization to `raw_text` with zero network calls.
#[must_use]
pub(crate) fn polish_locally(raw_text: &str, ctx: &PolishContext) -> String {
    if raw_text.trim().is_empty() {
        return String::new();
    }
    let step1 = resolve_spoken_mentions(raw_text, &ctx.agents);
    let step2 = normalize_compounds(&step1, ctx);
    let step3 = normalize_contextual_homophones(&step2, ctx);
    restore_symbol_casing(&step3, ctx)
}

#[must_use]
pub(crate) fn tokenize(text: &str) -> Vec<TokenSpan<'_>> {
    let mut out = Vec::new();
    let mut idx = 0;
    let bytes = text.as_bytes();
    let mut prev_sentence_end = true;
    let mut prev_comma = false;
    while idx < bytes.len() {
        let ch = text[idx..].chars().next().unwrap_or(' ');
        if ch.is_whitespace() {
            if ch == '\n' {
                prev_sentence_end = true;
                prev_comma = false;
            }
            idx += ch.len_utf8();
            continue;
        }
        let start = idx;
        while idx < bytes.len() {
            let c = text[idx..].chars().next().unwrap_or(' ');
            if c.is_whitespace() {
                break;
            }
            idx += c.len_utf8();
        }
        let (lead, core, trail) = split_token_punct(&text[start..idx]);
        out.push(TokenSpan {
            start,
            end: idx,
            lead,
            core,
            trail,
            lower: core.to_ascii_lowercase(),
            quoted_code: lead.contains('`') || trail.contains('`'),
            sentence_start: prev_sentence_end,
            after_comma: prev_comma,
        });
        prev_sentence_end = trail.ends_with(['.', '!', '?']);
        prev_comma = trail.ends_with(',');
    }
    out
}

fn split_token_punct(raw: &str) -> (&str, &str, &str) {
    let lead_end = raw
        .char_indices()
        .find(|&(_, c)| !matches!(c, '(' | '[' | '{' | '"' | '\'' | '`' | '<'))
        .map_or(raw.len(), |(i, _)| i);
    let rest = &raw[lead_end..];
    let mut trail_start = rest.len();
    for (i, c) in rest.char_indices().rev() {
        if matches!(
            c,
            ',' | '.' | ';' | ':' | '!' | '?' | ')' | ']' | '}' | '"' | '\'' | '`' | '>'
        ) {
            trail_start = i;
        } else {
            break;
        }
    }
    (&raw[..lead_end], &rest[..trail_start], &rest[trail_start..])
}

#[must_use]
pub(crate) fn apply_replacements(text: &str, spans: &[(usize, usize, String)]) -> String {
    if spans.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    for (start, end, replacement) in spans {
        if *start < cursor || *end > text.len() {
            continue;
        }
        out.push_str(&text[cursor..*start]);
        out.push_str(replacement);
        cursor = *end;
    }
    out.push_str(&text[cursor..]);
    out
}

#[must_use]
pub(crate) fn match_case(original: &str, replacement: &str, sentence_start: bool) -> String {
    if sentence_start && original.chars().next().is_some_and(char::is_uppercase) {
        let mut chars = replacement.chars();
        if let Some(first) = chars.next() {
            return format!("{}{}", first.to_uppercase(), chars.as_str());
        }
    }
    replacement.to_string()
}

fn split_alias_words(input: &str) -> Vec<String> {
    input
        .split(|c: char| c.is_whitespace() || matches!(c, '-' | '_' | '/' | '.'))
        .map(|w| {
            w.trim_matches(|c: char| !c.is_ascii_alphanumeric())
                .to_ascii_lowercase()
        })
        .filter(|w| !w.is_empty())
        .collect()
}

fn build_agent_aliases(agents: &[PolishAgentHint]) -> Vec<(Vec<String>, String)> {
    let mut aliases: Vec<(Vec<String>, String)> = Vec::new();
    let mut single_word_owners: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for agent in agents {
        let canon = agent.agent_id.trim().to_ascii_lowercase();
        if canon.is_empty() {
            continue;
        }
        aliases.push((vec![canon.clone()], canon.clone()));
        let id_words = split_alias_words(&canon);
        if id_words.len() >= 2 {
            aliases.push((id_words, canon.clone()));
        }
        if let Some(display) = agent
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let disp_words = split_alias_words(display);
            if disp_words.len() >= 2 {
                aliases.push((disp_words.clone(), canon.clone()));
            }
            if let Some(first) = disp_words.first()
                && first.len() >= 3
                && !has_word(MENTION_STOPWORDS, first)
            {
                single_word_owners
                    .entry(first.clone())
                    .or_default()
                    .insert(canon.clone());
            }
        }
    }

    for (word, owners) in single_word_owners {
        if owners.len() == 1
            && let Some(canon) = owners.into_iter().next()
        {
            aliases.push((vec![word], canon));
        }
    }
    aliases.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
    aliases.dedup();
    aliases
}

fn resolve_spoken_mentions(text: &str, agents: &[PolishAgentHint]) -> String {
    let aliases = build_agent_aliases(agents);
    if aliases.is_empty() {
        return text.to_string();
    }
    let tokens = tokenize(text);
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut i = 0;

    while i < tokens.len() {
        let tok = &tokens[i];
        if tok.quoted_code || tok.core.contains("://") {
            i += 1;
            continue;
        }
        if (tok.lower == "at" || tok.core == "@")
            && tok.trail.is_empty()
            && i + 1 < tokens.len()
            && let Some((consumed, canon)) = match_alias_at(&tokens, i + 1, &aliases)
        {
            let last = &tokens[i + consumed];
            edits.push((
                tok.start,
                last.end,
                format!("{}@{canon}{}", tok.lead, last.trail),
            ));
            i += 1 + consumed;
            continue;
        }
        if let Some(after_at) = tok.lower.strip_prefix('@')
            && !after_at.is_empty()
            && let Some((consumed, canon)) = match_prefixed_at_alias(&tokens, i, after_at, &aliases)
        {
            let last = &tokens[i + consumed - 1];
            let replacement = format!("{}@{canon}{}", tok.lead, last.trail);
            if text[tok.start..last.end] != replacement {
                edits.push((tok.start, last.end, replacement));
            }
            i += consumed;
            continue;
        }
        i += 1;
    }
    apply_replacements(text, &edits)
}

fn match_alias_at(
    tokens: &[TokenSpan<'_>],
    start_idx: usize,
    aliases: &[(Vec<String>, String)],
) -> Option<(usize, String)> {
    for (words, canon) in aliases {
        let n = words.len();
        if start_idx + n > tokens.len() {
            continue;
        }
        let all_match = words.iter().enumerate().all(|(offset, expected)| {
            let t = &tokens[start_idx + offset];
            !t.quoted_code && (offset + 1 == n || t.trail.is_empty()) && t.lower == *expected
        });
        if all_match {
            return Some((n, canon.clone()));
        }
    }
    None
}

fn match_prefixed_at_alias(
    tokens: &[TokenSpan<'_>],
    idx: usize,
    first_word: &str,
    aliases: &[(Vec<String>, String)],
) -> Option<(usize, String)> {
    for (words, canon) in aliases {
        let n = words.len();
        if idx + n > tokens.len() || words.first().map(String::as_str) != Some(first_word) {
            continue;
        }
        let rest_match = words.iter().enumerate().skip(1).all(|(offset, expected)| {
            let t = &tokens[idx + offset];
            tokens[idx + offset - 1].trail.is_empty()
                && !t.quoted_code
                && (offset + 1 == n || t.trail.is_empty())
                && t.lower == *expected
        });
        if rest_match {
            return Some((n, canon.clone()));
        }
    }
    None
}

fn normalize_compounds(text: &str, ctx: &PolishContext) -> String {
    let tokens = tokenize(text);
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let has_sql_context = !tokens
        .iter()
        .any(|t| has_word(SEQUEL_MEDIA_GUARDS, &t.lower))
        && (tokens.iter().any(|t| has_word(SQL_CUES, &t.lower))
            || draft_prefix_tail_has(ctx, SQL_CUES));
    let mut i = 0;

    while i + 1 < tokens.len() {
        let (a, b) = (&tokens[i], &tokens[i + 1]);
        if a.quoted_code || b.quoted_code || !a.trail.is_empty() || !b.lead.is_empty() {
            i += 1;
            continue;
        }
        let rep = match (a.lower.as_str(), b.lower.as_str()) {
            ("re", "base") => Some(match_case(a.core, "rebase", a.sentence_start)),
            ("re", "based") => Some(match_case(a.core, "rebased", a.sentence_start)),
            ("re", "basing") => Some(match_case(a.core, "rebasing", a.sentence_start)),
            ("work", "tree") => Some(match_case(a.core, "worktree", a.sentence_start)),
            ("work", "trees") => Some(match_case(a.core, "worktrees", a.sentence_start)),
            ("auto", "merge") => Some(match_case(a.core, "auto-merge", a.sentence_start)),
            ("auto", "merged") => Some(match_case(a.core, "auto-merged", a.sentence_start)),
            ("auto", "merging") => Some(match_case(a.core, "auto-merging", a.sentence_start)),
            ("sequel", "lite" | "light") => Some("SQLite".to_string()),
            ("my", "sequel") if has_sql_context => Some("MySQL".to_string()),
            ("no", "sequel") if has_sql_context => Some("NoSQL".to_string()),
            _ => None,
        };
        if let Some(rep) = rep {
            edits.push((a.start, b.end, format!("{}{rep}{}", a.lead, b.trail)));
            i += 2;
        } else {
            i += 1;
        }
    }

    let step = apply_replacements(text, &edits);
    let tokens2 = tokenize(&step);
    let single_edits: Vec<_> = tokens2
        .iter()
        .filter(|tok| !tok.quoted_code)
        .filter_map(|tok| {
            let target = match tok.lower.as_str() {
                "re-base" => "rebase",
                "re-based" => "rebased",
                "re-basing" => "rebasing",
                "work-tree" => "worktree",
                "work-trees" => "worktrees",
                _ => return None,
            };
            let rep = match_case(tok.core, target, tok.sentence_start);
            Some((
                tok.start,
                tok.end,
                format!("{}{rep}{}", tok.lead, tok.trail),
            ))
        })
        .collect();
    apply_replacements(&step, &single_edits)
}

fn collect_canonical_symbols(ctx: &PolishContext) -> BTreeMap<String, String> {
    let mut table: BTreeMap<String, String> = BTreeMap::new();
    let mut insert = |raw: &str| {
        let (_, core, _) = split_token_punct(raw.trim());
        if is_restorable_symbol(core) {
            table
                .entry(core.to_ascii_lowercase())
                .or_insert_with(|| core.to_string());
        }
    };
    for candidate in &ctx.candidates {
        insert(candidate);
        if let Some((_, base)) = candidate.rsplit_once('/') {
            insert(base);
        }
    }
    for msg in &ctx.recent_messages {
        extract_code_tokens(&msg.body, &mut insert);
    }
    if let Some(prefix) = &ctx.draft_prefix {
        extract_code_tokens(prefix, &mut insert);
    }
    for item in &ctx.open_items {
        extract_code_tokens(item, &mut insert);
    }
    table
}

fn extract_code_tokens(text: &str, mut record: impl FnMut(&str)) {
    for raw in text.split_whitespace() {
        let (_, core, _) = split_token_punct(raw);
        if is_restorable_symbol(core) {
            record(core);
            if let Some((_, base)) = core.rsplit_once('/') {
                record(base);
            }
        }
    }
}

/// Returns `true` for tokens with distinctive symbol or file-path shape (never plain `TitleCase` words).
fn is_restorable_symbol(token: &str) -> bool {
    if token.len() < 3 || token.starts_with('@') || token.contains("://") {
        return false;
    }
    let has_upper = token.chars().any(char::is_uppercase);
    let has_lower = token.chars().any(char::is_lowercase);
    let has_slash_or_dot =
        (token.contains('/') || token.contains('.')) && token.chars().any(char::is_alphabetic);
    if has_slash_or_dot && !token.ends_with('.') && !token.starts_with('.') {
        return has_upper || token.contains('/') || has_known_file_extension(token);
    }
    if (token.chars().skip(1).any(char::is_uppercase) && has_lower)
        || (token.contains('_') && token.len() >= 4)
    {
        return true;
    }
    if has_upper
        && !has_lower
        && token
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        && token.bytes().any(|b| b.is_ascii_uppercase())
    {
        return token.contains('_')
            || (token.len() <= 8 && token.bytes().any(|b| b.is_ascii_digit()))
            || has_word(SAFE_TECH_ACRONYMS, &token.to_ascii_lowercase());
    }
    false
}

fn has_known_file_extension(token: &str) -> bool {
    let Some((_, ext)) = token.rsplit_once('.') else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "rs" | "ts"
            | "tsx"
            | "js"
            | "jsx"
            | "mjs"
            | "swift"
            | "py"
            | "go"
            | "toml"
            | "json"
            | "yaml"
            | "yml"
            | "md"
            | "sql"
            | "sh"
            | "css"
            | "html"
    )
}

fn restore_symbol_casing(text: &str, ctx: &PolishContext) -> String {
    let symbols = collect_canonical_symbols(ctx);
    if symbols.is_empty() {
        return text.to_string();
    }
    let tokens = tokenize(text);
    let edits: Vec<_> = tokens
        .iter()
        .filter(|tok| {
            !tok.core.is_empty() && !tok.core.starts_with('@') && !tok.core.contains("://")
        })
        .filter_map(|tok| {
            let canonical = symbols.get(&tok.lower)?;
            (tok.core != canonical.as_str()).then(|| {
                (
                    tok.start,
                    tok.end,
                    format!("{}{canonical}{}", tok.lead, tok.trail),
                )
            })
        })
        .collect();
    apply_replacements(text, &edits)
}
