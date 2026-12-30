//! Credential masking: one step for text that is stored, broadcast or sent to GitHub.
//!
//! [`redact_secrets`] does the work. [`mask_agent_text`] applies it to a store input, field by
//! field, and leaves alone what a person typed. The hub can only vouch for a person inside
//! [`typed_by_person`], so anything written outside it is taken to be an agent's.
//!
//! Masking is best effort. It knows common token shapes, labelled values and random-looking
//! words; a short or ordinary-looking password without a label gets through.
//!
//! Masking text twice gives the same result as masking it once, because agent text can pass
//! through here again when it is edited, quoted or synced.

mod inputs;
#[cfg(test)]
mod tests;

pub use inputs::{
    MaskCredentials, is_typed_by_person, mask_agent_text, masked, request_by_person,
    typed_by_person,
};

const REDACTED: &str = "***";

/// Token prefixes that nothing else starts with.
const TOKEN_PREFIXES: &[&str] = &[
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "glpat-",
    "xoxb-",
    "xoxp-",
    "xoxa-",
    "xoxr-",
    "xoxs-",
    "xapp-",
    "brg_",
    "bcall_",
    "sk-ant-",
    "sk-proj-",
    "sk_live_",
    "rk_live_",
];

/// Token prefixes that ordinary names start with too (`sk-loading-spinner`, `npm_config_cache`),
/// so what follows has to look random.
const AMBIGUOUS_PREFIXES: &[&str] = &[
    "sk-", "sk_", "rk_", "gsk_", "hf_", "npm_", "pypi-", "dop_v1_", "shpat_", "whsec_", "lin_api_",
    "tskey-",
];

/// Endings of names whose value is a credential. Compared in lowercase with `-` read as `_`.
const SECRET_KEYS: &[&str] = &[
    "token",
    "secret",
    "password",
    "passwd",
    "passphrase",
    "api_key",
    "apikey",
    "access_key",
    "accesskey",
    "account_key",
    "accountkey",
    "private_key",
    "privatekey",
    "secret_key",
    "secretkey",
    "amz_signature",
    "authorization",
];

/// Values of a secret-named key that say nothing secret.
const PLAIN_VALUES: &[&str] = &["none", "null", "nil", "true", "false", "undefined"];

/// Algorithm names, which have the letters and digits of a password.
const ALGORITHMS: &[&str] = &[
    "argon2id",
    "base64url",
    "secp256k1",
    "chacha20",
    "blake2b512",
];

/// Hosts whose links carry long IDs that aren't credentials.
const LINK_HOSTS: &[&str] = &[
    "claude.ai",
    "docs.google.com",
    "drive.google.com",
    "figma.com",
    "www.figma.com",
    "github.com",
];

/// How far a private key may run on, and how much of a labelled value is looked at.
const MAX_KEY_BYTES: usize = 16 * 1024;
const MAX_VALUE_BYTES: usize = 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Rules {
    /// For prose, logs and diffs: every rule.
    All,
    /// For files, where a wrong guess would corrupt the content: only unmistakable credentials.
    KnownShapes,
}

/// Masks values that look like credentials: private keys, passwords in URLs, well-known token
/// prefixes (`ghp_`, `sk-`, `brg_`, …), JSON web tokens, webhook URLs, values whose name says they
/// are secret (`API_KEY=…`, `"password": "…"`), the word after `Bearer`, and long random-looking
/// words. Commit SHAs, UUIDs, checksums, paths and long identifiers are left alone.
#[must_use]
pub fn redact_secrets(input: &str) -> String {
    let text = mask_url_passwords(&mask_private_keys(input));
    mask_words(&mask_labelled_values(&text), Rules::All)
}

/// [`redact_secrets`] for the content of a file: masks only what can't be anything else, so code,
/// markup and embedded data stay intact.
#[must_use]
pub fn redact_known_credentials(input: &str) -> String {
    let text = mask_url_passwords(&mask_private_keys(input));
    mask_words(&text, Rules::KnownShapes)
}

/// The largest index up to `at` where `s` can be cut.
fn floor_boundary(s: &str, at: usize) -> usize {
    let mut at = at.min(s.len());
    while !s.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// Masks what follows each `-----BEGIN … PRIVATE KEY-----`, up to its end line. A key that was cut
/// off is masked as far as it still reads as key data.
fn mask_private_keys(input: &str) -> String {
    const BEGIN: &str = "-----BEGIN ";
    const DASHES: &str = "-----";
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(at) = rest.find(BEGIN) {
        let (before, tail) = rest.split_at(at + BEGIN.len());
        out.push_str(before);
        rest = tail;
        let label_window = &rest[..floor_boundary(rest, 64)];
        let Some(label_end) = label_window.find(DASHES) else {
            continue;
        };
        if !label_window[..label_end].contains("PRIVATE KEY") {
            continue;
        }
        let (label, tail) = rest.split_at(label_end + DASHES.len());
        out.push_str(label);
        rest = tail;
        let window = &rest[..floor_boundary(rest, MAX_KEY_BYTES)];
        let body_end = window
            .find("-----END ")
            .unwrap_or_else(|| key_data_end(window));
        let body = &rest[..body_end];
        let key = body.trim();
        if key.is_empty() {
            out.push_str(body);
        } else {
            // Keep the line breaks, so the end marker stays on its own line.
            let key_at = body.len() - body.trim_start().len();
            out.push_str(&body[..key_at]);
            out.push_str(REDACTED);
            out.push_str(&body[key_at + key.len()..]);
        }
        rest = &rest[body_end..];
    }
    out.push_str(rest);
    out
}

/// Where the base64 lines at the start of `text` stop. Lines may be split by a literal `\n`.
fn key_data_end(text: &str) -> usize {
    let mut end = 0;
    loop {
        let mut start = end;
        while let Some(gap) = ["\\n", "\\r", "\n", "\r", " ", "\t"]
            .iter()
            .find(|gap| text[start..].starts_with(**gap))
        {
            start += gap.len();
        }
        let run = text[start..]
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
            .count();
        if run < 16 {
            return end;
        }
        end = start + run;
    }
}

/// Masks `pass` in `scheme://user:pass@host`.
fn mask_url_passwords(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(at) = rest.find("://") {
        let (before, tail) = rest.split_at(at + 3);
        out.push_str(before);
        rest = tail;
        let authority = rest
            .find(|c: char| {
                c.is_whitespace()
                    || matches!(
                        c,
                        // No username has a comma, bar or semicolon; tables and lists do.
                        ',' | '|'
                            | ';'
                            | '/'
                            | '?'
                            | '#'
                            | '"'
                            | '\''
                            | '`'
                            | '<'
                            | '>'
                            | '('
                            | ')'
                            | '\\'
                    )
            })
            .map_or(rest, |end| &rest[..end]);
        let Some((user, password)) = authority
            .rfind('@')
            .and_then(|end| authority[..end].split_once(':'))
        else {
            continue;
        };
        out.push_str(user);
        out.push(':');
        // A variable stands for the password without giving it away.
        let shown = password.is_empty() || password.starts_with(['$', '{']);
        out.push_str(if shown { password } else { REDACTED });
        rest = &rest[user.len() + 1 + password.len()..];
    }
    out.push_str(rest);
    out
}

fn names_a_secret(key: &str) -> bool {
    let key = key.to_ascii_lowercase().replace('-', "_");
    SECRET_KEYS.iter().any(|known| key.ends_with(known))
}

fn is_key_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
}

/// Masks credential-like values after a name that says they are secret, in the forms the word
/// scan can't see because of the spaces or quotes: `password: x`, `"api_key": "x"`, `KEY = 'x'`,
/// `Authorization: Basic x` and `--token x`.
fn mask_labelled_values(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut copied = 0;
    let mut at = 0;
    while at < bytes.len() {
        if !is_key_byte(bytes[at]) {
            at += 1;
            continue;
        }
        let start = at;
        while at < bytes.len() && is_key_byte(bytes[at]) {
            at += 1;
        }
        // No name is this long, and lowercasing one that is would only cost time.
        if at - start > 128 {
            continue;
        }
        let key = &input[start..at];
        if !names_a_secret(key) {
            continue;
        }
        if let Some((from, to)) = labelled_value(input, key, at) {
            out.push_str(&input[copied..from]);
            out.push_str(REDACTED);
            copied = to;
            at = to;
        }
    }
    out.push_str(&input[copied..]);
    out
}

/// The byte range of the credential that the name ending at `at` labels.
fn labelled_value(input: &str, key: &str, at: usize) -> Option<(usize, usize)> {
    let bytes = input.as_bytes();
    let skip = |mut at: usize, set: &[u8]| {
        while bytes.get(at).is_some_and(|b| set.contains(b)) {
            at += 1;
        }
        at
    };
    let mut from = skip(at, b"\\\"'`*");
    from = skip(from, b" \t");
    match bytes.get(from)? {
        b':' | b'=' => {
            from += 1;
            // `:=` and `=>` assign too, but `==` compares.
            if bytes.get(from) == Some(&b'=') && bytes[from - 1] == b'=' {
                return None;
            }
            from = skip(from, b"=>*");
        }
        _ if key.starts_with("--") && from > at => {}
        _ => return None,
    }
    from = skip(from, b" \t");
    let quoted = skip(from, b"\\\"'`");
    let quote = (quoted > from).then(|| bytes[quoted - 1]);
    from = quoted;

    let ends_value = |c: char| match quote {
        Some(quote) => c == char::from(quote) || matches!(c, '\\' | '\n'),
        None => {
            c.is_whitespace()
                || matches!(
                    c,
                    ',' | ';' | ')' | '}' | ']' | '"' | '\'' | '`' | '<' | '>'
                )
        }
    };
    // Only the start of a long value is judged, but all of it is masked.
    let value_from = |from: usize| {
        let window = &input[from..floor_boundary(input, from + MAX_VALUE_BYTES)];
        let end = window.find(ends_value).unwrap_or(window.len());
        let value = window[..end].trim_end_matches('.');
        // In a query string the next parameter follows; elsewhere `&` belongs to the value.
        match value.split_once('&') {
            Some((first, next)) if quote.is_none() && next.contains('=') => first,
            _ => value,
        }
    };
    let range = |from: usize, value: &str| {
        let mut to = from + value.len();
        if value.len() + 4 > MAX_VALUE_BYTES {
            to = input[to..].find(ends_value).map_or(input.len(), |i| to + i);
        }
        (from, to)
    };

    let value = value_from(from);
    let normalized = key.to_ascii_lowercase();
    if normalized.ends_with("authorization") {
        let scheme = value.split(' ').next().unwrap_or_default();
        if ["basic", "bearer", "token", "digest"]
            .iter()
            .any(|known| scheme.eq_ignore_ascii_case(known))
        {
            from = skip(from + scheme.len(), b" \t");
            let value = value_from(from);
            return (value.len() >= 6 && is_random_or_padded(value)).then(|| range(from, value));
        }
    }
    let is_password = normalized.contains("passw") || normalized.contains("passphrase");
    let is_name = quote.is_none() && is_code_name(value, is_password);
    let is_plain_word =
        quote.is_some() && value.len() >= 16 && value.bytes().all(|b| b.is_ascii_alphanumeric());
    (!is_name && (is_plain_word || looks_like_secret_value(value, is_password)))
        .then(|| range(from, value))
}

/// Code that fetches the value from elsewhere: `config.apiKeyV2`, `TokenType2::Bearer`,
/// `user1Token`.
fn is_code_name(value: &str, is_password: bool) -> bool {
    let parts: Vec<&str> = value.split("::").flat_map(|p| p.split('.')).collect();
    let is_name = |part: &&str| {
        part.len() < 24
            && part.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            && part.bytes().filter(u8::is_ascii_digit).count() <= 2
    };
    let says_secret = names_a_secret(value) || value.to_ascii_lowercase().contains("password");
    let is_path = parts.len() >= 2;
    // `Password12` may well be the password itself.
    parts.iter().all(is_name)
        && if is_password {
            is_path && says_secret
        } else {
            is_path || says_secret
        }
}

fn has_letter_and_digit(s: &str) -> bool {
    s.bytes().any(|b| b.is_ascii_digit()) && s.bytes().any(|b| b.is_ascii_alphabetic())
}

fn is_random_or_padded(value: &str) -> bool {
    !value.contains(REDACTED)
        && !value.starts_with(['$', '{'])
        && (has_letter_and_digit(value) || value.ends_with('=') || value.len() >= 20)
}

/// Whether a labelled value could be a credential, as opposed to a type, a variable, a path or a
/// word in a sentence.
fn looks_like_secret_value(value: &str, is_password: bool) -> bool {
    let shortest = if is_password { 6 } else { 8 };
    if value.len() < shortest
        || !has_letter_and_digit(value)
        || value.contains(char::is_whitespace)
        || value.contains(REDACTED)
        || value.contains("://")
        || value.contains(['(', '[', '{'])
        || value.starts_with(['$', '<', '%', '.', '/', '~', '@'])
        || ALGORITHMS.iter().any(|a| value.eq_ignore_ascii_case(a))
    {
        return false;
    }
    let is_date = value.len() >= 10
        && value.bytes().take(10).enumerate().all(|(i, b)| {
            if matches!(i, 4 | 7) {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        });
    !is_date && (is_password || !is_made_of_words(value))
}

/// Names such as `expires-in-30-days`, `v2.tokens` or `claude-opus-5`.
fn is_made_of_words(value: &str) -> bool {
    let parts: Vec<&str> = value.split(['-', '_', '.', '/']).collect();
    parts.len() >= 2
        && parts.iter().all(|part| {
            part.len() <= 3
                || part.bytes().all(|b| b.is_ascii_lowercase())
                || part.bytes().all(|b| b.is_ascii_uppercase())
                || part.bytes().all(|b| b.is_ascii_digit())
        })
}

const fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | '/' | '+' | '=' | '?' | '&')
}

fn mask_words(input: &str, rules: Rules) -> String {
    let mut out = String::with_capacity(input.len());
    let mut after_bearer = false;
    let mut word_start = None;
    let flush = |word: &str, out: &mut String, after_bearer: &mut bool| {
        // Prose says "bearer authentication", so the word has to look like a token.
        if rules == Rules::All
            && *after_bearer
            && word.len() >= 8
            && (word.bytes().any(|b| b.is_ascii_digit()) || word.len() >= 20)
        {
            out.push_str(REDACTED);
        } else {
            out.push_str(&redact_word(word, rules));
        }
        *after_bearer = word.eq_ignore_ascii_case("bearer");
    };
    for (at, c) in input.char_indices() {
        if is_word_char(c) {
            word_start.get_or_insert(at);
            continue;
        }
        if let Some(start) = word_start.take() {
            flush(&input[start..at], &mut out, &mut after_bearer);
        }
        if !c.is_whitespace() {
            after_bearer = false;
        }
        out.push(c);
    }
    if let Some(start) = word_start {
        flush(&input[start..], &mut out, &mut after_bearer);
    }
    out
}

fn redact_word(word: &str, rules: Rules) -> String {
    let is_checksum = ["sha1-", "sha256-", "sha384-", "sha512-", "sha256:"]
        .iter()
        .any(|algorithm| {
            word.get(..algorithm.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(algorithm))
        });
    if is_checksum {
        return word.to_string();
    }
    let word = mask_webhook(word);
    let word = mask_web_token(&word);
    let mut random_is_secret = rules == Rules::All && !is_link_with_ids(&word);

    // key=value pairs, also inside query strings.
    let mut out = String::with_capacity(word.len());
    let mut rest = word.as_str();
    while !rest.is_empty() {
        let cut = rest.find(['&', '?']).map_or(rest.len(), |i| i + 1);
        let (part, tail) = rest.split_at(cut);
        out.push_str(&redact_pair(part, rules, random_is_secret));
        // Only a link's path is known to hold IDs.
        random_is_secret = rules == Rules::All;
        rest = tail;
    }
    out
}

fn is_link_with_ids(word: &str) -> bool {
    word.split_once("://").is_some_and(|(_, rest)| {
        let host = rest.split(['/', '?']).next().unwrap_or_default();
        LINK_HOSTS.contains(&host)
    })
}

/// Masks the part of a Slack or Discord webhook URL that lets anyone post with it.
fn mask_webhook(word: &str) -> String {
    let secret_at = if let Some(at) = word.find("hooks.slack.com/services/") {
        at + "hooks.slack.com/services/".len()
    } else if let Some(at) = word.find("/api/webhooks/") {
        let id_at = at + "/api/webhooks/".len();
        let Some(slash) = word[id_at..].find('/') else {
            return word.to_string();
        };
        id_at + slash + 1
    } else {
        return word.to_string();
    };
    let secret_len = word[secret_at..]
        .find('?')
        .unwrap_or(word.len() - secret_at);
    if secret_len < 16 {
        return word.to_string();
    }
    format!(
        "{}{REDACTED}{}",
        &word[..secret_at],
        &word[secret_at + secret_len..]
    )
}

/// Masks JSON web tokens: `eyJ…` header, `eyJ…` claims, signature.
fn mask_web_token(word: &str) -> String {
    let starts_part = |part: &str| part.starts_with("eyJ") && part.len() >= 10;
    let parts: Vec<&str> = word.split('.').collect();
    let mut out: Vec<String> = Vec::with_capacity(parts.len());
    let mut at = 0;
    while at < parts.len() {
        let header_at = parts[at]
            .find("eyJ")
            .filter(|&i| i == 0 || !parts[at].as_bytes()[i - 1].is_ascii_alphanumeric());
        if let Some(header_at) = header_at
            && starts_part(&parts[at][header_at..])
            && parts.get(at + 1).is_some_and(|claims| starts_part(claims))
        {
            out.push(format!("{}{REDACTED}", &parts[at][..header_at]));
            at += 3;
        } else {
            out.push(parts[at].to_string());
            at += 1;
        }
    }
    out.join(".")
}

fn redact_pair(part: &str, rules: Rules, random_is_secret: bool) -> String {
    let segments = |s: &str| redact_segments(s, rules, random_is_secret);
    let Some((key, value)) = part.split_once('=') else {
        return segments(part);
    };
    // `token==x` compares; there is nothing to hide in the operator.
    if value.starts_with('=') {
        return segments(part);
    }
    let core = value.trim_end_matches(['&', '?']);
    let is_plain = PLAIN_VALUES.iter().any(|v| core.eq_ignore_ascii_case(v))
        // Code passes `token=token` along.
        || (!core.is_empty() && key.ends_with(core));
    if rules == Rules::All && !core.is_empty() && !is_plain && names_a_secret(key) {
        return format!("{key}={REDACTED}{}", &value[core.len()..]);
    }
    format!("{}={}", segments(key), segments(value))
}

fn redact_segments(s: &str, rules: Rules, random_is_secret: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for piece in s.split_inclusive(['/', ':', '.', '&', '?', '=']) {
        let seg = piece.trim_end_matches(['/', ':', '.', '&', '?', '=']);
        out.push_str(&redact_segment(seg, rules, random_is_secret));
        out.push_str(&piece[seg.len()..]);
    }
    out
}

fn redact_segment(seg: &str, rules: Rules, random_is_secret: bool) -> String {
    // A diff line's `+` or a flag's `-` can stand right before a token.
    let body = seg.trim_start_matches(['+', '-', '_']);
    if let Some(kept) = token_prefix_len(body, rules) {
        return format!(
            "{}{}{REDACTED}",
            &seg[..seg.len() - body.len()],
            &body[..kept]
        );
    }
    if random_is_secret && is_random(seg) {
        return REDACTED.to_string();
    }
    seg.to_string()
}

/// The length of the token prefix to keep when `seg` is a token of a known kind.
fn token_prefix_len(seg: &str, rules: Rules) -> Option<usize> {
    let starts_with = |prefix: &&&str| {
        seg.get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
    };
    let shortest = if rules == Rules::All { 8 } else { 16 };
    if let Some(prefix) = TOKEN_PREFIXES.iter().find(starts_with) {
        return (seg.len() >= prefix.len() + shortest).then_some(prefix.len());
    }
    if let Some(prefix) = AMBIGUOUS_PREFIXES.iter().find(starts_with) {
        let tail = &seg[prefix.len()..];
        let random = tail.len() >= 16
            && tail
                .split(['-', '_'])
                .any(|run| run.len() >= 12 && has_letter_and_digit(run));
        return random.then_some(prefix.len());
    }
    let is_aws = (seg.starts_with("AKIA") || seg.starts_with("ASIA"))
        && seg.len() >= 16
        && seg
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        && seg.bytes().any(|b| b.is_ascii_digit());
    let is_google = seg.starts_with("AIza") && seg.len() >= 24;
    (is_aws || is_google).then_some(4)
}

/// Whether `seg` reads as a long random string and not as a hash, an ID or a name.
fn is_random(seg: &str) -> bool {
    if seg.len() < 32 || !has_letter_and_digit(seg) {
        return false;
    }
    let token_chars = seg
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+'));
    // Long identifiers made of words (snake/kebab case) are not secrets, and UUIDs have four.
    let separators = seg.bytes().filter(|b| matches!(b, b'_' | b'-')).count();
    let is_hex = |alphabet: std::ops::RangeInclusive<u8>| {
        seg.bytes()
            .all(|b| b.is_ascii_digit() || alphabet.contains(&b))
    };
    // Uppercase hex is a hash at a hash's length, and may be a key at any other.
    let is_hash = is_hex(b'a'..=b'f') || (is_hex(b'A'..=b'F') && matches!(seg.len(), 40 | 64));
    token_chars && separators <= 2 && !is_hash && !is_prefixed_id(seg) && !is_camel_case_name(seg)
}

/// IDs such as `session_01…` and `msg_01…`, which name a thing and open nothing.
fn is_prefixed_id(seg: &str) -> bool {
    seg.split_once('_').is_some_and(|(kind, id)| {
        matches!(
            kind,
            "session" | "cmsg" | "cse" | "chan" | "msg" | "req" | "toolu" | "user" | "org" | "file"
        ) && id.starts_with("01")
            && id.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

/// Names such as `parsesSha256ChecksumsFromLockfiles`: few digits, and letters that change case
/// about once a word. Random text changes between cases and digits far more often.
fn is_camel_case_name(seg: &str) -> bool {
    let class = |b: u8| (b.is_ascii_uppercase(), b.is_ascii_digit());
    let digits = seg.bytes().filter(u8::is_ascii_digit).count();
    let changes = seg
        .as_bytes()
        .windows(2)
        .filter(|pair| class(pair[0]) != class(pair[1]))
        .count();
    let mixed_case =
        seg.bytes().any(|b| b.is_ascii_uppercase()) && seg.bytes().any(|b| b.is_ascii_lowercase());
    mixed_case && digits <= 4 && changes * 5 <= seg.len() * 2
}
