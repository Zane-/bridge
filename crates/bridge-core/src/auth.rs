//! Bearer token generation, hashing, constant-time verification, and `@handle` mention parsing.

use std::collections::BTreeSet;

use rand::RngCore;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::error::{BridgeError, BridgeResult};
use crate::types::AgentPresence;

/// Prefix shared by all Bridge bearer tokens.
pub const TOKEN_PREFIX: &str = "brg_";

/// Prefix of project invite codes, distinct from bearer tokens so neither passes as the other.
pub const INVITE_PREFIX: &str = "bri_";

/// Number of random bytes used to mint a bearer token (192 bits -> 48 lowercase hex chars).
const TOKEN_RANDOM_BYTES: usize = 24;

/// Hex characters kept after the kind prefix for display/indexing.
const DISPLAY_HEX_CHARS: usize = 8;

/// Computes the lowercase 64-character SHA-256 hex digest of a plaintext token.
#[must_use]
pub fn hash_token(plaintext: &str) -> String {
    let digest = Sha256::digest(plaintext.as_bytes());
    hex::encode(digest)
}

/// Verifies `plaintext` against a stored lowercase 64-character SHA-256 hex digest
/// using constant-time byte comparison via [`subtle::ConstantTimeEq`].
#[must_use]
pub fn verify_token_hash(plaintext: &str, stored_hex: &str) -> bool {
    let computed = hash_token(plaintext);
    bool::from(computed.as_bytes().ct_eq(stored_hex.as_bytes()))
}

/// Generates a new cryptographically random bearer token.
///
/// Returns `(plaintext, prefix, sha256_hex)` where:
/// - `plaintext` has format `brg_<48-hex>` (52 chars, 192 bits of entropy),
/// - `prefix` has format `brg_<8-hex>` (12 chars, safe to store/display),
/// - `sha256_hex` is the lowercase 64-char SHA-256 hex hash of `plaintext`.
#[must_use]
pub fn generate_token() -> (String, String, String) {
    generate_secret(TOKEN_PREFIX)
}

/// Generates a project invite code, returning `(plaintext, prefix, sha256_hex)` in the same shape
/// as [`generate_token`] but starting with [`INVITE_PREFIX`].
#[must_use]
pub fn generate_invite_code() -> (String, String, String) {
    generate_secret(INVITE_PREFIX)
}

fn generate_secret(kind: &str) -> (String, String, String) {
    let mut raw = [0_u8; TOKEN_RANDOM_BYTES];
    rand::rng().fill_bytes(&mut raw);
    let random_hex = hex::encode(raw);
    let plaintext = format!("{kind}{random_hex}");
    let prefix = plaintext
        .get(..kind.len() + DISPLAY_HEX_CHARS)
        .unwrap_or(kind)
        .to_string();
    let sha256_hex = hash_token(&plaintext);
    (plaintext, prefix, sha256_hex)
}

/// Extracts deduplicated, sorted, lowercase `@handle` mentions from `text`,
/// returning bare handles without the leading `@` while ignoring email addresses,
/// markdown inline code spans (`` `...` ``), and fenced code blocks (```` ``` ```` / `~~~`).
///
/// A mention begins at `@` when not immediately preceded by an ASCII alphanumeric
/// character or one of `.`, `_`, `-`, `+`, `@`. The handle itself starts with an
/// ASCII alphanumeric character followed by zero or more `[A-Za-z0-9_-]` characters,
/// and must not be immediately followed by `@`.
#[must_use]
pub fn extract_mentions(text: &str) -> Vec<String> {
    let mut mentions = BTreeSet::new();
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut idx = 0;
    let mut at_line_start = true;
    let mut active_fence: Option<(u8, usize)> = None;

    while idx < len {
        if let Some((fence_ch, fence_len)) = active_fence {
            if at_line_start
                && let Some(next_idx) = match_fence_close(bytes, idx, fence_ch, fence_len)
            {
                active_fence = None;
                idx = next_idx;
                at_line_start = true;
                continue;
            }
            if bytes[idx] == b'\n' {
                at_line_start = true;
            } else if !matches!(bytes[idx], b' ' | b'\t' | b'\r') {
                at_line_start = false;
            }
            idx += 1;
            continue;
        }

        if at_line_start && let Some((fence, next_idx)) = match_fence_open(bytes, idx) {
            active_fence = Some(fence);
            idx = next_idx;
            at_line_start = true;
            continue;
        }

        // Skip matched inline code spans (1+ backticks closed by an exact matching run).
        if bytes[idx] == b'`' {
            let mut tick_end = idx;
            while tick_end < len && bytes[tick_end] == b'`' {
                tick_end += 1;
            }
            if let Some(close_end) = find_closing_backticks(bytes, tick_end, tick_end - idx) {
                at_line_start = bytes[close_end - 1] == b'\n';
                idx = close_end;
                continue;
            }
            at_line_start = false;
            idx = tick_end;
            continue;
        }

        if bytes[idx] == b'\n' {
            at_line_start = true;
            idx += 1;
            continue;
        }

        if bytes[idx] != b'@' {
            if !matches!(bytes[idx], b' ' | b'\t' | b'\r') {
                at_line_start = false;
            }
            idx += 1;
            continue;
        }
        at_line_start = false;

        // Ignore emails (e.g. `user@example.com`, `a.b+tag@host.io`) and doubled `@@`.
        if idx > 0 && is_disallowed_mention_prefix(bytes[idx - 1]) {
            idx += 1;
            continue;
        }

        let start = idx + 1;
        if start >= len || !bytes[start].is_ascii_alphanumeric() {
            idx += 1;
            continue;
        }

        let mut end = start + 1;
        while end < len && is_handle_char(bytes[end]) {
            end += 1;
        }

        // Reject chained `@foo@bar.com` fragments.
        if end < len && bytes[end] == b'@' {
            idx = end + 1;
            continue;
        }

        if let Some(handle) = text.get(start..end) {
            mentions.insert(handle.to_ascii_lowercase());
        }
        idx = end;
    }

    mentions.into_iter().collect()
}

fn match_fence_open(bytes: &[u8], idx: usize) -> Option<((u8, usize), usize)> {
    let len = bytes.len();
    let mut pos = idx;
    while pos < len && matches!(bytes[pos], b' ' | b'\t') {
        pos += 1;
    }
    if pos >= len || !matches!(bytes[pos], b'`' | b'~') {
        return None;
    }
    let fence_ch = bytes[pos];
    let run_start = pos;
    while pos < len && bytes[pos] == fence_ch {
        pos += 1;
    }
    let run_len = pos - run_start;
    if run_len < 3 {
        return None;
    }
    let mut eol = pos;
    while eol < len && bytes[eol] != b'\n' {
        if fence_ch == b'`' && bytes[eol] == b'`' {
            return None;
        }
        eol += 1;
    }
    let next_idx = if eol < len { eol + 1 } else { eol };
    Some(((fence_ch, run_len), next_idx))
}

fn match_fence_close(bytes: &[u8], idx: usize, fence_ch: u8, fence_len: usize) -> Option<usize> {
    let len = bytes.len();
    let mut pos = idx;
    while pos < len && matches!(bytes[pos], b' ' | b'\t') {
        pos += 1;
    }
    let run_start = pos;
    while pos < len && bytes[pos] == fence_ch {
        pos += 1;
    }
    if pos - run_start < fence_len {
        return None;
    }
    while pos < len && matches!(bytes[pos], b' ' | b'\t' | b'\r') {
        pos += 1;
    }
    if pos == len || bytes[pos] == b'\n' {
        Some(if pos < len { pos + 1 } else { pos })
    } else {
        None
    }
}

fn find_closing_backticks(bytes: &[u8], mut pos: usize, target_count: usize) -> Option<usize> {
    let len = bytes.len();
    while pos < len {
        if bytes[pos] == b'`' {
            let run_start = pos;
            while pos < len && bytes[pos] == b'`' {
                pos += 1;
            }
            if pos - run_start == target_count {
                return Some(pos);
            }
        } else {
            pos += 1;
        }
    }
    None
}

const fn is_disallowed_mention_prefix(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'+' | b'@')
}

const fn is_handle_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

const ALLOWED_DISCORD_WEBHOOK_HOSTS: [&str; 4] = [
    "discord.com",
    "ptb.discord.com",
    "canary.discord.com",
    "discordapp.com",
];

fn has_unsafe_url_chars(s: &str) -> bool {
    s.bytes().any(|b| {
        b.is_ascii_whitespace()
            || b.is_ascii_control()
            || matches!(b, b'"' | b'\'' | b'<' | b'>' | b'`' | b'\\')
    })
}

fn is_valid_authority(authority: &str) -> bool {
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    if let Some(rest) = authority.strip_prefix('[') {
        let Some((ipv6, tail)) = rest.split_once(']') else {
            return false;
        };
        if ipv6.is_empty()
            || !ipv6
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || matches!(b, b':' | b'.'))
        {
            return false;
        }
        return tail.is_empty()
            || tail
                .strip_prefix(':')
                .is_some_and(|p| !p.is_empty() && p.parse::<u16>().is_ok());
    }

    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    if host.is_empty()
        || host.starts_with('.')
        || host.ends_with('.')
        || host.starts_with('-')
        || host.ends_with('-')
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
    {
        return false;
    }
    port.is_none_or(|p| {
        !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok()
    })
}

/// Validates that `raw` is a syntactically safe `http://` or `https://` URL with a valid host
/// and no embedded credentials, whitespace, control chars, or HTML/quote delimiters.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `raw` is malformed or uses a disallowed scheme.
pub fn validate_http_url(field: &str, raw: &str) -> BridgeResult<String> {
    let trimmed = raw.trim();
    let rest = if let Some(after) = trimmed
        .get(..8)
        .filter(|s| s.eq_ignore_ascii_case("https://"))
    {
        &trimmed[after.len()..]
    } else if let Some(after) = trimmed
        .get(..7)
        .filter(|s| s.eq_ignore_ascii_case("http://"))
    {
        &trimmed[after.len()..]
    } else {
        return Err(BridgeError::InvalidInput(format!(
            "'{field}' must be an http:// or https:// URL"
        )));
    };

    if has_unsafe_url_chars(trimmed) {
        return Err(BridgeError::InvalidInput(format!(
            "'{field}' contains disallowed whitespace, control, or quote characters"
        )));
    }

    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if !is_valid_authority(authority) {
        return Err(BridgeError::InvalidInput(format!(
            "'{field}' must have a valid host without embedded credentials"
        )));
    }

    Ok(trimmed.to_string())
}

/// Strictly validates a Discord webhook URL (`https://<official-discord-host>/api/[vN/]webhooks/<digits>/<token>`).
///
/// Prevents SSRF against loopback/private/arbitrary hosts and rejects userinfo, query strings,
/// and fragments.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `raw` is not an official HTTPS Discord webhook URL.
pub fn validate_discord_webhook_url(field: &str, raw: &str) -> BridgeResult<String> {
    let trimmed = raw.trim();
    let Some(rest) = trimmed
        .get(..8)
        .filter(|s| s.eq_ignore_ascii_case("https://"))
        .map(|s| &trimmed[s.len()..])
    else {
        return Err(BridgeError::InvalidInput(format!(
            "'{field}' must be an https:// Discord webhook URL"
        )));
    };

    if has_unsafe_url_chars(trimmed)
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains('@')
    {
        return Err(BridgeError::InvalidInput(format!(
            "'{field}' must not contain credentials, query strings, fragments, or unsafe characters"
        )));
    }

    let Some((host, path)) = rest.split_once('/') else {
        return Err(BridgeError::InvalidInput(format!(
            "'{field}' must include a Discord webhook path (/api/webhooks/<id>/<token>)"
        )));
    };

    let host_lower = host.to_ascii_lowercase();
    if !ALLOWED_DISCORD_WEBHOOK_HOSTS.contains(&host_lower.as_str()) {
        return Err(BridgeError::InvalidInput(format!(
            "'{field}' host must be one of discord.com, ptb.discord.com, canary.discord.com, or discordapp.com"
        )));
    }

    let segments: Vec<&str> = path.split('/').collect();
    let (webhook_id, webhook_token) = match segments.as_slice() {
        ["api", "webhooks", id, token] => (*id, *token),
        ["api", ver, "webhooks", id, token]
            if ver.starts_with('v')
                && ver.len() > 1
                && ver[1..].bytes().all(|b| b.is_ascii_digit()) =>
        {
            (*id, *token)
        }
        _ => {
            return Err(BridgeError::InvalidInput(format!(
                "'{field}' path must match /api/[vN/]webhooks/<digits>/<token>"
            )));
        }
    };

    if webhook_id.is_empty() || !webhook_id.bytes().all(|b| b.is_ascii_digit()) {
        return Err(BridgeError::InvalidInput(format!(
            "'{field}' webhook ID must be numeric"
        )));
    }
    if webhook_token.is_empty()
        || !webhook_token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(BridgeError::InvalidInput(format!(
            "'{field}' webhook token must be non-empty alphanumeric/'-'/'_'"
        )));
    }

    Ok(trimmed.to_string())
}

/// Masks secret token segments of a webhook URL so it is never logged or echoed in plaintext.
#[must_use]
pub fn redact_webhook_url(url: &str) -> String {
    let trimmed = url.trim();
    if let Some((_, after_scheme)) = trimmed.split_once("://") {
        let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
        if authority.contains('@') {
            return "[REDACTED]".to_string();
        }
    }
    if let Some(pos) = trimmed.find("/webhooks/") {
        let prefix_end = pos + "/webhooks/".len();
        let after = &trimmed[prefix_end..];
        if let Some(slash) = after.find('/') {
            let id_part = &after[..slash];
            if !id_part.is_empty() {
                return format!("{}{id_part}/[REDACTED]", &trimmed[..prefix_end]);
            }
        }
    }
    "[REDACTED]".to_string()
}

/// Resolves `@handle` mentions against registered agents' `agent_id`, full `display_name`,
/// and first whitespace-delimited handle of `display_name`, replacing matches with the
/// canonical lowercase `agent_id` while preserving unmatched handles (e.g. `"zane"`, `"all"`).
#[must_use]
pub fn resolve_mentions_against_agents(
    raw_mentions: &[String],
    agents: &[AgentPresence],
) -> Vec<String> {
    let mut resolved = BTreeSet::new();

    for raw in raw_mentions {
        let handle = raw.trim().trim_start_matches('@').to_ascii_lowercase();
        if handle.is_empty() {
            continue;
        }
        if handle == "all" {
            resolved.insert(handle);
            continue;
        }

        // 1. Exact agent_id match (case-insensitive).
        if let Some(agent) = agents
            .iter()
            .find(|a| a.agent_id.trim().eq_ignore_ascii_case(&handle))
        {
            resolved.insert(agent.agent_id.trim().to_ascii_lowercase());
            continue;
        }

        // 2. Full display_name match (case-insensitive).
        let full_matches: Vec<String> = agents
            .iter()
            .filter(|a| a.display_name.trim().eq_ignore_ascii_case(&handle))
            .map(|a| a.agent_id.trim().to_ascii_lowercase())
            .collect();
        if !full_matches.is_empty() {
            resolved.extend(full_matches);
            continue;
        }

        // 3. First whitespace-delimited handle of display_name (case-insensitive).
        let first_word_matches: Vec<String> = agents
            .iter()
            .filter(|a| {
                a.display_name
                    .split_whitespace()
                    .next()
                    .map(|tok| {
                        tok.trim_matches(|c: char| {
                            !c.is_ascii_alphanumeric() && c != '_' && c != '-'
                        })
                    })
                    .is_some_and(|first| !first.is_empty() && first.eq_ignore_ascii_case(&handle))
            })
            .map(|a| a.agent_id.trim().to_ascii_lowercase())
            .collect();
        if !first_word_matches.is_empty() {
            resolved.extend(first_word_matches);
            continue;
        }

        // 4. Preserve unmatched handles intact (e.g. operator handles like "zane").
        resolved.insert(handle);
    }

    resolved.into_iter().collect()
}
