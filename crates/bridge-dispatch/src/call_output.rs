//! Cleans agent call replies before speech and pulls out structured proposal directives.

use bridge_core::{MAX_CALL_LINE_CHARS, ProposalKind};
use serde::Deserialize;
use tracing::warn;

const PROPOSAL_OPEN_TAG: &str = "<bridge-proposal>";
const PROPOSAL_CLOSE_TAG: &str = "</bridge-proposal>";
const MAX_PROPOSALS_PER_REPLY: usize = 5;
const MAX_SPOKEN_SENTENCES: usize = 4;
const CODE_BLOCK_FALLBACK: &str = "I skipped a code block; ask me if you want a task proposed.";

/// A proposal directive parsed from an agent's call reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProposalAction {
    /// Submit a new task or bug proposal for a person to approve.
    Propose {
        kind: ProposalKind,
        title: String,
        description: String,
        /// Screenshots from the call, by attachment ID.
        screenshots: Vec<String>,
    },
    /// Revise an existing proposal that the agent previously submitted.
    Revise {
        proposal_id: String,
        version: i64,
        kind: Option<ProposalKind>,
        title: Option<String>,
        description: Option<String>,
    },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum RawProposalDirective {
    Propose {
        kind: ProposalKind,
        title: String,
        #[serde(default)]
        description: String,
        #[serde(default)]
        screenshots: Vec<String>,
    },
    Revise {
        proposal_id: String,
        version: i64,
        #[serde(default)]
        kind: Option<ProposalKind>,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        description: Option<String>,
    },
}

/// Removes `<bridge-proposal>...</bridge-proposal>` blocks from `raw` and parses valid actions.
///
/// Unclosed trailing `<bridge-proposal>` tags are also stripped so raw JSON is never read aloud.
#[must_use]
pub fn extract_proposals(raw: &str) -> (String, Vec<ProposalAction>) {
    let mut spoken = String::with_capacity(raw.len());
    let mut actions = Vec::new();
    let mut rest = raw;
    while let Some(open) = rest.find(PROPOSAL_OPEN_TAG) {
        spoken.push_str(&rest[..open]);
        spoken.push(' ');
        let after_open = &rest[open + PROPOSAL_OPEN_TAG.len()..];
        let Some(close) = after_open.find(PROPOSAL_CLOSE_TAG) else {
            warn!("dropping unclosed <bridge-proposal> block from call reply");
            rest = "";
            break;
        };
        let payload = after_open[..close].trim();
        rest = &after_open[close + PROPOSAL_CLOSE_TAG.len()..];
        if actions.len() >= MAX_PROPOSALS_PER_REPLY {
            warn!("ignoring extra <bridge-proposal> block past per-reply cap");
            continue;
        }
        if let Some(action) = parse_directive(payload) {
            actions.push(action);
        } else {
            warn!("ignoring invalid <bridge-proposal> payload in call reply");
        }
    }
    spoken.push_str(rest);
    (spoken.trim().to_string(), actions)
}

fn parse_directive(payload: &str) -> Option<ProposalAction> {
    let parsed: RawProposalDirective = serde_json::from_str(payload).ok()?;
    match parsed {
        RawProposalDirective::Propose {
            kind,
            title,
            description,
            screenshots,
        } => {
            let title = title.trim().to_string();
            if title.is_empty() {
                return None;
            }
            Some(ProposalAction::Propose {
                kind,
                title,
                description: description.trim().to_string(),
                screenshots,
            })
        }
        RawProposalDirective::Revise {
            proposal_id,
            version,
            kind,
            title,
            description,
        } => {
            let proposal_id = proposal_id.trim().to_string();
            let title = title
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty());
            let description = description.map(|d| d.trim().to_string());
            if proposal_id.is_empty()
                || version < 1
                || (kind.is_none() && title.is_none() && description.is_none())
            {
                return None;
            }
            Some(ProposalAction::Revise {
                proposal_id,
                version,
                kind,
                title,
                description,
            })
        }
    }
}

/// Most words a preview made up from the draft itself holds.
const PREVIEW_WORDS: usize = 10;

/// Splits an agent's answer to a request for a draft into the one-line preview and what it would
/// say. `None` when it passed or wrote nothing to say.
#[must_use]
pub fn parse_draft(raw: &str) -> Option<(String, String)> {
    let raw = raw.trim();
    let (first, rest) = raw.split_once('\n').unwrap_or((raw, ""));
    let first = first.trim().trim_matches(['*', '`', '"']).trim();
    if first.trim_end_matches('.').eq_ignore_ascii_case("pass") {
        return None;
    }
    let preview = first
        .split_once(':')
        .filter(|(label, _)| label.trim().eq_ignore_ascii_case("preview"))
        .map(|(_, preview)| preview.trim_matches(['*', ' ']).to_string());
    let (preview, text) = match preview {
        Some(preview) => (preview, rest.trim()),
        None => (String::new(), raw),
    };
    if text.is_empty() {
        return None;
    }
    let preview = if preview.is_empty() {
        text.split_whitespace()
            .take(PREVIEW_WORDS)
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        preview
    };
    Some((preview, text.to_string()))
}

/// Converts an agent reply into plain spoken sentences with no code blocks, markdown syntax,
/// bare links, or raw commit SHAs.
#[must_use]
pub fn sanitize_for_speech(text: &str) -> String {
    let (without_fences, had_code_block) = strip_fenced_code_blocks(text);
    let mut lines = Vec::new();
    for line in without_fences.lines() {
        let stripped = strip_line_markdown(line);
        if !stripped.is_empty() {
            lines.push(stripped);
        }
    }
    let joined = lines.join(" ");
    let without_links = strip_markdown_links_and_urls(&joined);
    let without_backticks = without_links.replace('`', "");
    let without_emphasis = strip_bold_markers(&without_backticks);
    let without_shas = strip_raw_shas(&without_emphasis);
    let cleaned = tidy_punctuation_and_spaces(&without_shas);
    if cleaned.is_empty() {
        return if had_code_block {
            CODE_BLOCK_FALLBACK.to_string()
        } else {
            String::new()
        };
    }
    cap_sentences(&cleaned, MAX_SPOKEN_SENTENCES)
        .chars()
        .take(MAX_CALL_LINE_CHARS)
        .collect()
}

fn strip_fenced_code_blocks(text: &str) -> (String, bool) {
    let mut out = String::with_capacity(text.len());
    let mut fence: Option<(char, usize)> = None;
    let mut had_block = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if let Some((ch, min_len)) = fence {
            let count = trimmed.chars().take_while(|c| *c == ch).count();
            if count >= min_len && trimmed[count * ch.len_utf8()..].trim().is_empty() {
                fence = None;
            }
            continue;
        }
        let marker = trimmed.chars().next();
        if let Some(ch @ ('`' | '~')) = marker {
            let count = trimmed.chars().take_while(|c| *c == ch).count();
            if count >= 3 {
                let info = &trimmed[count * ch.len_utf8()..];
                // Per CommonMark, a backtick fence's info string cannot contain backticks;
                // otherwise it is an inline code span like ```cargo test```.
                if ch == '`' && info.contains('`') {
                    out.push_str(line);
                    out.push('\n');
                    continue;
                }
                fence = Some((ch, count));
                had_block = true;
                out.push('\n');
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    (out, had_block)
}

fn strip_line_markdown(line: &str) -> String {
    let mut s = line.trim();
    if s.is_empty() {
        return String::new();
    }
    // Horizontal rule.
    if s.len() >= 3 && s.chars().all(|c| matches!(c, '-' | '*' | '_' | ' ')) {
        return String::new();
    }
    // Blockquote prefix(es).
    while let Some(rest) = s.strip_prefix('>') {
        s = rest.trim_start();
    }
    // Heading prefix.
    let hashes = s.bytes().take_while(|b| *b == b'#').count();
    if (1..=6).contains(&hashes) && s.as_bytes().get(hashes) == Some(&b' ') {
        s = s[hashes + 1..].trim_start();
    }
    // Unordered list bullet.
    for prefix in ["- ", "* ", "+ "] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.trim_start();
            break;
        }
    }
    // Ordered list marker (`1. ` or `1) `).
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0
        && let Some(sep @ (b'.' | b')')) = s.as_bytes().get(digits)
        && s.as_bytes().get(digits + 1) == Some(&b' ')
    {
        let _ = sep;
        s = s[digits + 2..].trim_start();
    }
    s.trim().to_string()
}

fn strip_markdown_links_and_urls(text: &str) -> String {
    // Convert `[label](url)` -> `label`.
    let mut stage = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('[') {
        stage.push_str(&rest[..start]);
        let after_start = &rest[start + 1..];
        if let Some(mid) = after_start.find("](") {
            let label = &after_start[..mid];
            let after_mid = &after_start[mid + 2..];
            if let Some(end) = after_mid.find(')') {
                let target = after_mid[..end].trim();
                if target.starts_with("http://")
                    || target.starts_with("https://")
                    || target.starts_with("file://")
                {
                    stage.push_str(label.trim());
                    rest = &after_mid[end + 1..];
                    continue;
                }
            }
        }
        stage.push('[');
        rest = after_start;
    }
    stage.push_str(rest);

    // Drop bare URLs while preserving trailing sentence punctuation.
    let mut out = Vec::new();
    for token in stage.split_whitespace() {
        let lower = token.to_ascii_lowercase();
        if lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("www.")
        {
            let trailing: String = token
                .chars()
                .rev()
                .take_while(|c| matches!(c, '.' | ',' | ';' | ':' | '!' | '?'))
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            if !trailing.is_empty() {
                out.push(trailing);
            }
            continue;
        }
        out.push(token.to_string());
    }
    out.join(" ")
}

fn strip_bold_markers(text: &str) -> String {
    let text = text.replace("**", "").replace("__", "");
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '*' {
            // Drop emphasis asterisks that hug a word boundary (keep `2 * 3`).
            let prev_space = i == 0 || chars[i - 1].is_whitespace() || chars[i - 1] == '(';
            let next_space =
                i + 1 >= chars.len() || chars[i + 1].is_whitespace() || chars[i + 1] == ')';
            if prev_space != next_space {
                i += 1;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn is_raw_commit_sha(core: &str) -> bool {
    let len = core.len();
    if !(7..=40).contains(&len) || !core.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    if len == 40 {
        return true;
    }
    let has_digit = core.bytes().any(|b| b.is_ascii_digit());
    let has_hex_letter = core
        .bytes()
        .any(|b| matches!(b.to_ascii_lowercase(), b'a'..=b'f'));
    has_digit && has_hex_letter
}

fn split_token_affixes(token: &str) -> (&str, &str, &str) {
    let start = token
        .find(|c: char| c.is_ascii_alphanumeric())
        .unwrap_or(token.len());
    let end = token
        .rfind(|c: char| c.is_ascii_alphanumeric())
        .map_or(start, |idx| {
            idx + token[idx..].chars().next().map_or(0, char::len_utf8)
        });
    (&token[..start], &token[start..end], &token[end..])
}

fn strip_raw_shas(text: &str) -> String {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let mut out: Vec<String> = Vec::with_capacity(tokens.len());
    let mut i = 0;
    while i < tokens.len() {
        let (prefix, core, suffix) = split_token_affixes(tokens[i]);
        if is_raw_commit_sha(core) {
            if let Some(prev) = out.last_mut() {
                let prev_lower = prev.to_ascii_lowercase();
                if prev_lower == "commit" && prefix.is_empty() {
                    *prev = "that commit".to_string();
                    if !suffix.is_empty() && !matches!(suffix, ")" | "]") {
                        out.push(suffix.to_string());
                    }
                    i += 1;
                    continue;
                }
                if matches!(prev_lower.as_str(), "at" | "@") && prefix.is_empty() {
                    out.pop();
                    if !suffix.is_empty() && !matches!(suffix, ")" | "]") {
                        out.push(suffix.to_string());
                    }
                    i += 1;
                    continue;
                }
            }
            // Keep sentence-ending punctuation if the SHA was at the end of a sentence.
            let stripped_suffix: String = suffix
                .chars()
                .filter(|c| matches!(c, '.' | '!' | '?' | ',' | ';' | ':'))
                .collect();
            if prefix == "(" && suffix.starts_with(')') {
                let after: String = suffix[1..]
                    .chars()
                    .filter(|c| matches!(c, '.' | '!' | '?' | ',' | ';' | ':'))
                    .collect();
                if !after.is_empty() {
                    out.push(after);
                }
            } else if !stripped_suffix.is_empty() {
                out.push(stripped_suffix);
            }
            i += 1;
            continue;
        }
        out.push(tokens[i].to_string());
        i += 1;
    }
    out.join(" ")
}

fn tidy_punctuation_and_spaces(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_space = true;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
            continue;
        }
        if matches!(ch, '.' | ',' | '!' | '?' | ';' | ':') && out.ends_with(' ') {
            out.pop();
        }
        out.push(ch);
        prev_space = false;
    }
    out.replace("()", "")
        .replace("[]", "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn cap_sentences(text: &str, max_sentences: usize) -> String {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut count = 0;
    for idx in 0..chars.len() {
        let (byte_pos, ch) = chars[idx];
        if !matches!(ch, '.' | '!' | '?') {
            continue;
        }
        let next = chars.get(idx + 1).map(|(_, c)| *c);
        let at_end = next.is_none();
        let followed_by_space = next.is_some_and(char::is_whitespace);
        if !at_end && !followed_by_space {
            continue;
        }
        let word_before = text[..byte_pos]
            .split_whitespace()
            .last()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if ch == '.'
            && matches!(
                word_before.as_str(),
                "e.g" | "i.e" | "vs" | "dr" | "mr" | "ms"
            )
        {
            continue;
        }
        count += 1;
        if count >= max_sentences {
            return text[..byte_pos + ch.len_utf8()].trim().to_string();
        }
    }
    text.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_valid_proposals_and_strips_all_tags() {
        let raw = "Sure, I will file that.\n\
<bridge-proposal>{\"action\":\"propose\",\"kind\":\"bug\",\"title\":\"Fix timeout\",\"description\":\"Retries stop early\"}</bridge-proposal>\n\
<bridge-proposal>{\"action\":\"revise\",\"proposal_id\":\"p1\",\"version\":2,\"title\":\"Fix idle timeout\"}</bridge-proposal>\n\
<bridge-proposal>{not json}</bridge-proposal>\n\
<bridge-proposal>{\"action\":\"propose\",\"kind\":\"task\",\"title\":\"unclosed";
        let (spoken, actions) = extract_proposals(raw);
        assert_eq!(spoken, "Sure, I will file that.");
        assert_eq!(actions.len(), 2);
        assert_eq!(
            actions[0],
            ProposalAction::Propose {
                kind: ProposalKind::Bug,
                title: "Fix timeout".to_string(),
                description: "Retries stop early".to_string(),
                screenshots: Vec::new(),
            }
        );
        assert_eq!(
            actions[1],
            ProposalAction::Revise {
                proposal_id: "p1".to_string(),
                version: 2,
                kind: None,
                title: Some("Fix idle timeout".to_string()),
                description: None,
            }
        );
    }

    #[test]
    fn sanitizes_code_blocks_links_markdown_and_shas() {
        let raw = "## Status\n\
- **PR #263** (2286038d) merged at commit 3517a00.\n\
- See [the doc](https://github.com/Zane-/bridge) and `calls.rs`.\n\
```rust\nfn secret() { println!(\"no\"); }\n```\n\
Full hash 08c0727eabca1a94b4a46ef7114e6b51a43c3c12 is live.\n\
Check https://example.com/logs for details.";
        let spoken = sanitize_for_speech(raw);
        assert!(!spoken.contains("```"), "{spoken}");
        assert!(!spoken.contains("println"), "{spoken}");
        assert!(!spoken.contains("2286038d"), "{spoken}");
        assert!(!spoken.contains("3517a00"), "{spoken}");
        assert!(!spoken.contains("08c0727e"), "{spoken}");
        assert!(!spoken.contains("https://"), "{spoken}");
        assert!(!spoken.contains("**"), "{spoken}");
        assert!(!spoken.contains('`'), "{spoken}");
        assert!(
            spoken.contains("PR #263 merged at that commit."),
            "{spoken}"
        );
        assert!(spoken.contains("See the doc and calls.rs."), "{spoken}");
    }

    #[test]
    fn code_only_reply_uses_spoken_fallback_and_keeps_normal_words() {
        assert_eq!(
            sanitize_for_speech("```sh\ncargo test\n```"),
            CODE_BLOCK_FALLBACK
        );
        let text = "The build is green for snake_case and effaced v0.11.0.";
        assert_eq!(sanitize_for_speech(text), text);
        let many = "One. Two. Three. Four. Five. Six.";
        assert_eq!(sanitize_for_speech(many), "One. Two. Three. Four.");
    }

    #[test]
    fn a_draft_is_split_into_its_preview_and_words_and_a_pass_is_not_one() {
        let split = |raw: &str| parse_draft(raw);
        let pair = |preview: &str, text: &str| Some((preview.to_string(), text.to_string()));
        assert_eq!(
            split("**PREVIEW:** The build is red\nIt has failed twice."),
            pair("The build is red", "It has failed twice.")
        );
        assert_eq!(
            split("The release is blocked on one review."),
            pair(
                "The release is blocked on one review.",
                "The release is blocked on one review."
            )
        );
        for nothing in ["PASS", "pass.", " PASS\nNothing to add.", "", "PREVIEW: Hm"] {
            assert_eq!(split(nothing), None, "{nothing:?}");
        }
    }

    #[test]
    fn inline_triple_backtick_span_does_not_swallow_following_text() {
        let raw = "Run ```cargo test``` to verify. Everything after it stays.";
        assert_eq!(
            sanitize_for_speech(raw),
            "Run cargo test to verify. Everything after it stays."
        );
        let starts_line = "```cargo test```\nSecond sentence survives.";
        assert_eq!(
            sanitize_for_speech(starts_line),
            "cargo test Second sentence survives."
        );
    }
}
