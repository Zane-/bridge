//! Pull request numbers written in message text.

use std::collections::BTreeSet;

/// Extracts distinct positive GitHub PR numbers written as `#<digits>` in `body`.
///
/// Ignores tokens embedded inside words/URLs/hex colors (requires `#` to start at index 0 or
/// follow whitespace, `(`, `[`, `,`, `:`, `/`, `{`, `"`, `'`, `` ` ``, `*`, `_`, or `PR`/`pr`,
/// and requires all trailing characters until a non-alphanumeric delimiter to be ASCII digits,
/// 1..=7 digits, non-zero).
#[must_use]
pub fn extract_pr_numbers(body: &str) -> BTreeSet<u64> {
    let bytes = body.as_bytes();
    let mut found = BTreeSet::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'#' {
            let valid_prefix = i == 0 || {
                let prev = bytes[i - 1];
                prev.is_ascii_whitespace()
                    || matches!(
                        prev,
                        b'(' | b'[' | b',' | b':' | b'/' | b'{' | b'"' | b'\'' | b'`' | b'*' | b'_'
                    )
                    || (i >= 2
                        && bytes[i - 2].eq_ignore_ascii_case(&b'p')
                        && bytes[i - 1].eq_ignore_ascii_case(&b'r')
                        && (i == 2 || !bytes[i - 3].is_ascii_alphanumeric()))
            };
            if valid_prefix {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len() && bytes[end].is_ascii_digit() {
                    end += 1;
                }
                let digit_len = end - start;
                let valid_suffix = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
                if (1..=7).contains(&digit_len)
                    && valid_suffix
                    && let Ok(num) = body[start..end].parse::<u64>()
                    && num > 0
                {
                    found.insert(num);
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }
    found
}
