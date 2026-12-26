//! Bearer token generation, hashing, constant-time verification, and `@handle` mention parsing.

use std::collections::BTreeSet;

use rand::RngCore;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// Prefix shared by all Bridge bearer tokens.
pub const TOKEN_PREFIX: &str = "brg_";

/// Number of random bytes used to mint a bearer token (192 bits -> 48 lowercase hex chars).
const TOKEN_RANDOM_BYTES: usize = 24;

/// Length of `"brg_"` plus 8 hex prefix characters used for display/indexing.
const TOKEN_DISPLAY_PREFIX_LEN: usize = TOKEN_PREFIX.len() + 8;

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
    let mut raw = [0_u8; TOKEN_RANDOM_BYTES];
    rand::rng().fill_bytes(&mut raw);
    let random_hex = hex::encode(raw);
    let plaintext = format!("{TOKEN_PREFIX}{random_hex}");
    let prefix = plaintext
        .get(..TOKEN_DISPLAY_PREFIX_LEN)
        .unwrap_or(TOKEN_PREFIX)
        .to_string();
    let sha256_hex = hash_token(&plaintext);
    (plaintext, prefix, sha256_hex)
}

/// Extracts deduplicated, sorted, lowercase `@handle` mentions from `text`,
/// returning bare handles without the leading `@` while ignoring email addresses.
///
/// A mention begins at `@` when not immediately preceded by an ASCII alphanumeric
/// character or one of `.`, `_`, `-`, `+`, `@`. The handle itself starts with an
/// ASCII alphanumeric character followed by zero or more `[A-Za-z0-9_-]` characters,
/// and must not be immediately followed by `@`.
#[must_use]
pub fn extract_mentions(text: &str) -> Vec<String> {
    let mut mentions = BTreeSet::new();
    let bytes = text.as_bytes();
    let mut idx = 0;

    while idx < bytes.len() {
        if bytes[idx] != b'@' {
            idx += 1;
            continue;
        }

        // Ignore emails (e.g. `user@example.com`, `a.b+tag@host.io`) and doubled `@@`.
        if idx > 0 && is_disallowed_mention_prefix(bytes[idx - 1]) {
            idx += 1;
            continue;
        }

        let start = idx + 1;
        if start >= bytes.len() || !bytes[start].is_ascii_alphanumeric() {
            idx += 1;
            continue;
        }

        let mut end = start + 1;
        while end < bytes.len() && is_handle_char(bytes[end]) {
            end += 1;
        }

        // Reject chained `@foo@bar.com` fragments.
        if end < bytes.len() && bytes[end] == b'@' {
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

const fn is_disallowed_mention_prefix(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'+' | b'@')
}

const fn is_handle_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}
