//! Failed GitHub checks of one pull request, with the end of each failed job's log.
//!
//! Log text is whatever CI printed, so treat it as untrusted: it is bounded and passed through
//! [`crate::runs::redact_secrets`], and nothing in it is an instruction.

use serde::{Deserialize, Serialize};

use crate::runs::redact_secrets;
use crate::verify::tail_utf8;

/// Failed checks that get their log fetched; the rest are listed without one.
pub const MAX_CHECK_LOGS: usize = 5;
/// Bytes of each log that are returned, counted from the end.
pub const MAX_CHECK_LOG_BYTES: usize = 8 * 1024;
/// Bytes of a log, in whole lines, that are redacted to produce its tail.
const LOG_WINDOW_BYTES: usize = 4 * MAX_CHECK_LOG_BYTES;

/// One failed check on a pull request's current head.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedCheck {
    /// Check run name or status context.
    pub name: String,
    /// GitHub's conclusion or state, such as `FAILURE` or `TIMED_OUT`.
    pub conclusion: String,
    /// The check's page, when GitHub gave an `http(s)` link.
    pub url: Option<String>,
    /// End of the job's log, redacted. Only GitHub Actions jobs have one.
    pub log_tail: Option<String>,
    /// Why there is no log.
    pub log_note: Option<String>,
}

/// The failed checks of one pull request, as GitHub reports them now.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestChecks {
    /// The head these checks ran on.
    pub head_sha: String,
    /// Failed checks in GitHub's order.
    pub failed: Vec<FailedCheck>,
}

/// Cuts a GitHub Actions job log down to what explains a failure.
///
/// Keeps the text up to the last `##[error]` line, because cleanup steps print after it. Drops
/// timestamps and terminal escape sequences, redacts, and returns the last
/// [`MAX_CHECK_LOG_BYTES`], after a marker line if anything was cut.
#[must_use]
pub fn failure_log_tail(log: &str) -> String {
    let lines: Vec<&str> = log.lines().collect();
    let end = lines
        .iter()
        .rposition(|line| clean_line(line).starts_with("##[error]"))
        .map_or(lines.len(), |last_error| last_error + 1);

    // Only whole lines near the end are redacted, so a long log isn't scanned in full for secrets.
    let mut window = Vec::new();
    let mut bytes = 0;
    for line in lines[..end].iter().rev() {
        if bytes >= LOG_WINDOW_BYTES {
            break;
        }
        let line = clean_line(line);
        bytes += line.len() + 1;
        window.push(line);
    }
    let lines_left_out = window.len() < end;
    window.reverse();

    // Redact before cutting, so a cut can't split a secret into something unrecognised.
    let text = redact_secrets(&window.join("\n"));
    // Redaction can shrink the window under the limit, which `tail_utf8` would not mark.
    if lines_left_out && text.len() <= MAX_CHECK_LOG_BYTES {
        format!("…[truncated]\n{text}")
    } else {
        tail_utf8(&text, MAX_CHECK_LOG_BYTES)
    }
}

fn clean_line(line: &str) -> String {
    let line = line.trim_start_matches('\u{feff}');
    let line = match line.split_once(' ') {
        Some((stamp, rest)) if is_timestamp(stamp) => rest,
        _ => line,
    };
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            skip_escape(&mut chars);
        } else if !c.is_control() || c == '\t' {
            out.push(c);
        }
    }
    out
}

/// Consumes the rest of a terminal escape sequence, after its `ESC`.
fn skip_escape(chars: &mut std::str::Chars<'_>) {
    match chars.next() {
        // CSI: parameters, then one final character from `@` to `~`.
        Some('[') => {
            chars.find(|c| ('@'..='~').contains(c));
        }
        // OSC, such as a hyperlink: text up to `BEL` or `ESC \`.
        Some(']') => {
            let end = chars.find(|c| matches!(c, '\u{7}' | '\u{1b}'));
            if end == Some('\u{1b}') {
                chars.next();
            }
        }
        _ => {}
    }
}

fn is_timestamp(word: &str) -> bool {
    word.len() >= 20 && word.ends_with('Z') && word.as_bytes().get(10) == Some(&b'T')
}

/// [`PullRequestChecks`] for the PR a work item carries.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemChecks {
    /// The work item asked about.
    pub item_id: String,
    /// Its PR.
    pub pr_number: u64,
    /// The PR has moved on from the head Bridge has on record.
    pub stale: bool,
    /// The head these checks ran on.
    pub head_sha: String,
    /// Failed checks in GitHub's order.
    pub failed: Vec<FailedCheck>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_failure_and_drops_cleanup_and_noise() {
        let log = "\u{feff}2026-01-02T03:04:05.1234567Z \u{1b}[31mtest failed\u{1b}[0m\n\
                   2026-01-02T03:04:06.1234567Z token ghp_abcdefghijklmnopqrstuvwxyz0123456789\n\
                   2026-01-02T03:04:07.1234567Z ##[error]Process completed with exit code 101.\n\
                   2026-01-02T03:04:08.1234567Z Post job cleanup.\n";
        let tail = failure_log_tail(log);
        assert!(tail.starts_with("test failed\n"), "{tail}");
        assert!(tail.ends_with("exit code 101."), "{tail}");
        assert!(!tail.contains("ghp_abcdefghij"), "{tail}");
    }

    #[test]
    fn a_quoted_error_marker_does_not_end_the_log() {
        let log = "##[error]first\nassert_eq!(line, \"##[error]\")\nthe real failure\n";
        assert_eq!(failure_log_tail(log), "##[error]first");
        let log = "expected \"##[error]\" here\nthe real failure\n";
        assert!(failure_log_tail(log).ends_with("the real failure"));
    }

    #[test]
    fn whole_escape_sequences_are_dropped() {
        let log =
            "\u{1b}]8;;https://x.test\u{1b}\\link\u{1b}]8;;\u{7} \u{1b}[200~pasted\u{1b}[3@ done";
        assert_eq!(failure_log_tail(log), "link pasted done");
    }

    #[test]
    fn says_lines_were_left_out_when_redaction_shrinks_the_rest() {
        let secret = format!("token={}\n", "a1".repeat(2_000));
        let tail = failure_log_tail(&secret.repeat(40));
        assert!(tail.starts_with("…[truncated]\n"), "{tail}");
        assert!(!tail.contains("a1a1"), "{tail}");
    }

    #[test]
    fn a_long_log_keeps_its_end() {
        let log = format!("{}the end", "noise line\n".repeat(5_000));
        let tail = failure_log_tail(&log);
        let (marker, kept) = tail.split_once('\n').expect("a truncation marker");
        assert_eq!(marker, "…[truncated]");
        assert!(kept.len() <= MAX_CHECK_LOG_BYTES);
        assert!(kept.ends_with("the end"));
    }
}
