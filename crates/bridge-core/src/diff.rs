//! Structured, bounded, secret-redacted PR diffs for `GET /api/items/{id}/diff`.
//!
//! [`parse_unified_diff`] turns `git diff` output into [`DiffFile`]s with numbered
//! [`DiffLine`]s so clients can anchor review findings (`path:line`) to exact lines. Output is
//! bounded by [`DiffLimits`] so lockfiles and generated code never overwhelm mobile or web
//! clients, and every line passes through [`crate::runs::redact_secrets`].

use serde::{Deserialize, Serialize};

use crate::runs::redact_secrets;

/// Default maximum number of files returned with hunks.
pub const DIFF_MAX_FILES: usize = 50;
/// Default maximum total bytes of line text returned across all files.
pub const DIFF_MAX_TOTAL_BYTES: usize = 256 * 1024;
/// Default maximum number of diff lines returned per file.
pub const DIFF_MAX_LINES_PER_FILE: usize = 2_000;
/// Default maximum characters kept per diff line (longer lines are clipped).
pub const DIFF_MAX_LINE_CHARS: usize = 1_000;

/// Where a diff was computed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffSource {
    /// Computed by the hub from its local git checkout.
    LocalGit,
    /// Fetched from the GitHub API.
    Github,
}

/// Change status of one file in a diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffFileStatus {
    /// New file.
    Added,
    /// Modified text file.
    Modified,
    /// Deleted file.
    Deleted,
    /// Renamed (possibly also modified) file.
    Renamed,
    /// Modified binary file (added/deleted/renamed binaries keep those statuses).
    Binary,
}

/// Kind of a single diff line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffLineKind {
    /// Unchanged context line.
    Context,
    /// Added line.
    Add,
    /// Deleted line.
    Del,
}

/// One numbered line of a hunk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLine {
    /// Line kind.
    pub kind: DiffLineKind,
    /// Line number in the old file (context and deleted lines).
    #[serde(default)]
    pub old_line: Option<u32>,
    /// Line number in the new file (context and added lines).
    #[serde(default)]
    pub new_line: Option<u32>,
    /// Redacted line text without the leading `+`/`-`/space marker.
    pub text: String,
}

/// One `@@ … @@` hunk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffHunk {
    /// Full hunk header line (`@@ -a,b +c,d @@ context`).
    pub header: String,
    /// First old-file line covered by the hunk.
    pub old_start: u32,
    /// Old-file line count.
    pub old_lines: u32,
    /// First new-file line covered by the hunk.
    pub new_start: u32,
    /// New-file line count.
    pub new_lines: u32,
    /// Hunk lines (possibly truncated; see [`DiffFile::truncated`]).
    pub lines: Vec<DiffLine>,
}

/// One changed file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffFile {
    /// Path in the new tree (old path for deletions).
    pub path: String,
    /// Previous path for renames.
    #[serde(default)]
    pub old_path: Option<String>,
    /// Change status.
    pub status: DiffFileStatus,
    /// `true` for binary files (no hunks).
    pub binary: bool,
    /// Added line count (always exact for parsed output, even when hunks are truncated).
    pub additions: u32,
    /// Deleted line count.
    pub deletions: u32,
    /// `true` when this file's hunks were clipped by a limit.
    pub truncated: bool,
    /// Hunks with numbered lines.
    pub hunks: Vec<DiffHunk>,
}

/// Response body for `GET /api/items/{id}/diff`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemDiffResponse {
    /// Work item ID.
    pub item_id: String,
    /// GitHub PR number, when known.
    #[serde(default)]
    pub pr_number: Option<u64>,
    /// Base branch name the diff is computed against.
    pub base_ref: String,
    /// Merge-base commit the diff starts from.
    #[serde(default)]
    pub base_sha: Option<String>,
    /// Exact head commit the diff ends at.
    pub head_sha: String,
    /// Where the diff came from.
    pub source: DiffSource,
    /// `true` when the item's head moved while the diff was computed.
    pub stale: bool,
    /// The item's head after computing, when it differs from `head_sha`.
    #[serde(default)]
    pub current_head_sha: Option<String>,
    /// `true` when any file list, file, or line was clipped.
    pub truncated: bool,
    /// Total changed files in the diff (including ones beyond the file limit).
    pub total_files: u32,
    /// Total added lines.
    pub total_additions: u32,
    /// Total deleted lines.
    pub total_deletions: u32,
    /// Changed files (at most [`DiffLimits::max_files`]).
    pub files: Vec<DiffFile>,
}

/// Bounds applied by [`parse_unified_diff`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiffLimits {
    /// Maximum files returned.
    pub max_files: usize,
    /// Maximum total line-text bytes returned.
    pub max_total_bytes: usize,
    /// Maximum lines returned per file.
    pub max_lines_per_file: usize,
    /// Maximum characters per line.
    pub max_line_chars: usize,
}

impl Default for DiffLimits {
    fn default() -> Self {
        Self {
            max_files: DIFF_MAX_FILES,
            max_total_bytes: DIFF_MAX_TOTAL_BYTES,
            max_lines_per_file: DIFF_MAX_LINES_PER_FILE,
            max_line_chars: DIFF_MAX_LINE_CHARS,
        }
    }
}

/// Parsed diff plus aggregate counts.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedDiff {
    /// Returned files (bounded).
    pub files: Vec<DiffFile>,
    /// Whether anything was clipped.
    pub truncated: bool,
    /// Total changed files seen.
    pub total_files: u32,
    /// Total added lines seen.
    pub total_additions: u32,
    /// Total deleted lines seen.
    pub total_deletions: u32,
}

struct Parser {
    limits: DiffLimits,
    out: ParsedDiff,
    bytes_used: usize,
    current: Option<DiffFile>,
    lines_in_file: usize,
    /// Stop storing hunks/lines for the current file (line/byte budget hit).
    /// Distinct from `DiffFile::truncated`, which also flags clipped long lines.
    file_stopped: bool,
    old_no: u32,
    new_no: u32,
}

impl Parser {
    fn finish_file(&mut self) {
        if let Some(file) = self.current.take() {
            self.out.total_files = self.out.total_files.saturating_add(1);
            self.out.total_additions = self.out.total_additions.saturating_add(file.additions);
            self.out.total_deletions = self.out.total_deletions.saturating_add(file.deletions);
            if file.truncated {
                self.out.truncated = true;
            }
            if self.out.files.len() < self.limits.max_files {
                self.out.files.push(file);
            } else {
                self.out.truncated = true;
            }
        }
    }

    fn start_file(&mut self, header: &str) {
        self.finish_file();
        let (old, new) = parse_git_header_paths(header);
        self.current = Some(DiffFile {
            path: new.clone().or_else(|| old.clone()).unwrap_or_default(),
            old_path: None,
            status: DiffFileStatus::Modified,
            binary: false,
            additions: 0,
            deletions: 0,
            truncated: false,
            hunks: Vec::new(),
        });
        // Remember the header's old path in `old_path` until we know whether it's a rename.
        if let Some(file) = self.current.as_mut() {
            file.old_path = old;
        }
        self.lines_in_file = 0;
        self.file_stopped = false;
    }

    /// Whether hunk lines for the current file may still be stored.
    fn can_store_lines(&self) -> bool {
        self.out.files.len() < self.limits.max_files
            && self.bytes_used < self.limits.max_total_bytes
    }

    fn push_line(&mut self, kind: DiffLineKind, raw: &str) {
        let (old_line, new_line) = match kind {
            DiffLineKind::Context => {
                let pair = (Some(self.old_no), Some(self.new_no));
                self.old_no = self.old_no.saturating_add(1);
                self.new_no = self.new_no.saturating_add(1);
                pair
            }
            DiffLineKind::Add => {
                let pair = (None, Some(self.new_no));
                self.new_no = self.new_no.saturating_add(1);
                pair
            }
            DiffLineKind::Del => {
                let pair = (Some(self.old_no), None);
                self.old_no = self.old_no.saturating_add(1);
                pair
            }
        };
        let can_store = self.can_store_lines();
        let Some(file) = self.current.as_mut() else {
            return;
        };
        match kind {
            DiffLineKind::Add => file.additions = file.additions.saturating_add(1),
            DiffLineKind::Del => file.deletions = file.deletions.saturating_add(1),
            DiffLineKind::Context => {}
        }
        if self.file_stopped {
            return;
        }
        if !can_store || self.lines_in_file >= self.limits.max_lines_per_file {
            file.truncated = true;
            self.file_stopped = true;
            return;
        }
        let Some(hunk) = file.hunks.last_mut() else {
            return;
        };
        let mut text = redact_secrets(raw);
        if text.chars().count() > self.limits.max_line_chars {
            text = text.chars().take(self.limits.max_line_chars).collect();
            text.push('…');
            file.truncated = true;
        }
        self.bytes_used = self.bytes_used.saturating_add(text.len());
        self.lines_in_file += 1;
        hunk.lines.push(DiffLine {
            kind,
            old_line,
            new_line,
            text,
        });
    }

    fn start_hunk(&mut self, line: &str) {
        let Some((old_start, old_lines, new_start, new_lines)) = parse_hunk_header(line) else {
            return;
        };
        self.old_no = old_start;
        self.new_no = new_start;
        let can_store = self.can_store_lines();
        let Some(file) = self.current.as_mut() else {
            return;
        };
        if self.file_stopped || !can_store {
            file.truncated = true;
            self.file_stopped = true;
            return;
        }
        let header = redact_secrets(line);
        self.bytes_used = self.bytes_used.saturating_add(header.len());
        file.hunks.push(DiffHunk {
            header,
            old_start,
            old_lines,
            new_start,
            new_lines,
            lines: Vec::new(),
        });
    }

    fn header_line(&mut self, line: &str) {
        let Some(file) = self.current.as_mut() else {
            return;
        };
        if line.starts_with("new file mode") {
            file.status = DiffFileStatus::Added;
        } else if line.starts_with("deleted file mode") {
            file.status = DiffFileStatus::Deleted;
        } else if let Some(rest) = line.strip_prefix("rename from ") {
            file.status = DiffFileStatus::Renamed;
            file.old_path = Some(unquote_path(rest));
        } else if let Some(rest) = line.strip_prefix("rename to ") {
            file.status = DiffFileStatus::Renamed;
            file.path = unquote_path(rest);
        } else if line.starts_with("Binary files ") || line.starts_with("GIT binary patch") {
            file.binary = true;
            if file.status == DiffFileStatus::Modified {
                file.status = DiffFileStatus::Binary;
            }
        } else if let Some(rest) = line.strip_prefix("--- ") {
            if rest != "/dev/null" {
                let path = strip_prefix_dir(&unquote_path(rest), "a/");
                if file.status != DiffFileStatus::Renamed {
                    file.old_path = Some(path);
                }
            }
        } else if let Some(rest) = line.strip_prefix("+++ ")
            && rest != "/dev/null"
        {
            file.path = strip_prefix_dir(&unquote_path(rest), "b/");
        }
    }
}

/// Parses `git diff` output (with `a/`/`b/` prefixes) into bounded, redacted [`DiffFile`]s.
///
/// Additions/deletions and totals are always counted over the whole input, even when hunks
/// are clipped by `limits`.
#[must_use]
pub fn parse_unified_diff(input: &str, limits: DiffLimits) -> ParsedDiff {
    let mut p = Parser {
        limits,
        out: ParsedDiff::default(),
        bytes_used: 0,
        current: None,
        lines_in_file: 0,
        file_stopped: false,
        old_no: 0,
        new_no: 0,
    };
    let mut in_hunk = false;
    for line in input.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            p.start_file(rest);
            in_hunk = false;
        } else if line.starts_with("@@ ") {
            p.start_hunk(line);
            in_hunk = true;
        } else if in_hunk {
            match line.as_bytes().first() {
                Some(b'+') => p.push_line(DiffLineKind::Add, &line[1..]),
                Some(b'-') => p.push_line(DiffLineKind::Del, &line[1..]),
                Some(b' ') => p.push_line(DiffLineKind::Context, &line[1..]),
                // Blank context line (some tools strip the leading space).
                None => p.push_line(DiffLineKind::Context, ""),
                // `\ No newline at end of file` and anything unexpected.
                _ => {}
            }
        } else {
            p.header_line(line);
        }
    }
    p.finish_file();
    // Files whose status stayed Modified only keep `old_path` for renames.
    for file in &mut p.out.files {
        if file.status != DiffFileStatus::Renamed {
            file.old_path = None;
        }
    }
    p.out
}

fn parse_hunk_header(line: &str) -> Option<(u32, u32, u32, u32)> {
    let body = line.strip_prefix("@@ ")?;
    let end = body.find(" @@")?;
    let mut parts = body[..end].split_whitespace();
    let old = parts.next()?.strip_prefix('-')?;
    let new = parts.next()?.strip_prefix('+')?;
    let range = |spec: &str| -> Option<(u32, u32)> {
        match spec.split_once(',') {
            Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
            None => Some((spec.parse().ok()?, 1)),
        }
    };
    let (old_start, old_lines) = range(old)?;
    let (new_start, new_lines) = range(new)?;
    Some((old_start, old_lines, new_start, new_lines))
}

fn strip_prefix_dir(path: &str, prefix: &str) -> String {
    path.strip_prefix(prefix).unwrap_or(path).to_string()
}

/// Parses the `a/<old> b/<new>` part of a `diff --git` header (quoted or unquoted).
fn parse_git_header_paths(header: &str) -> (Option<String>, Option<String>) {
    let header = header.trim_end();
    if header.starts_with('"') {
        let (first, rest) = take_quoted(header);
        let rest = rest.trim_start();
        let second = if rest.starts_with('"') {
            take_quoted(rest).0
        } else {
            rest.to_string()
        };
        return (
            Some(strip_prefix_dir(&first, "a/")),
            Some(strip_prefix_dir(&second, "b/")),
        );
    }
    if let Some(stripped) = header.strip_prefix("a/") {
        // Unquoted: same path on both sides is the common case (`a/P b/P`).
        let len = stripped.len();
        if len > 3 && (len - 3) % 2 == 0 {
            let half = (len - 3) / 2;
            if stripped.get(half..half + 3) == Some(" b/")
                && stripped.get(..half) == stripped.get(half + 3..)
            {
                let p = stripped[..half].to_string();
                return (Some(p.clone()), Some(p));
            }
        }
        if let Some(idx) = stripped.rfind(" b/") {
            return (
                Some(stripped[..idx].to_string()),
                Some(stripped[idx + 3..].to_string()),
            );
        }
    }
    if header.ends_with('"')
        && let Some(idx) = header.find(" \"")
    {
        let first = header[..idx].to_string();
        let second = take_quoted(&header[idx + 1..]).0;
        return (
            Some(strip_prefix_dir(&first, "a/")),
            Some(strip_prefix_dir(&second, "b/")),
        );
    }
    (None, None)
}

fn unquote_path(raw: &str) -> String {
    let raw = raw.trim_end();
    if raw.starts_with('"') {
        take_quoted(raw).0
    } else {
        raw.to_string()
    }
}

/// Reads a git C-style quoted string starting at `s[0] == '"'`, returning the unescaped value
/// and the remainder after the closing quote.
fn take_quoted(s: &str) -> (String, &str) {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::new();
    let mut i = 1;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => return (String::from_utf8_lossy(&out).into_owned(), &s[i + 1..]),
            b'\\' if i + 1 < bytes.len() => {
                let next = bytes[i + 1];
                let is_octal = |b: u8| (b'0'..=b'7').contains(&b);
                if is_octal(next)
                    && i + 3 < bytes.len()
                    && is_octal(bytes[i + 2])
                    && is_octal(bytes[i + 3])
                {
                    let value = u32::from(next - b'0') * 64
                        + u32::from(bytes[i + 2] - b'0') * 8
                        + u32::from(bytes[i + 3] - b'0');
                    out.push(u8::try_from(value).unwrap_or(b'?'));
                    i += 4;
                    continue;
                }
                out.push(match next {
                    b'n' => b'\n',
                    b't' => b'\t',
                    b'r' => b'\r',
                    other => other,
                });
                i += 2;
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    (String::from_utf8_lossy(&out).into_owned(), "")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    const SAMPLE: &str = "\
diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,4 +1,5 @@ fn main() {
 use std::io;
-let a = 1;
+let a = 2;
+let token = \"ghp_abcdefghijklmnopqrstuvwxyz0123456789\";

 fn x() {}
\\ No newline at end of file
diff --git a/old name.txt b/new name.txt
similarity index 90%
rename from old name.txt
rename to new name.txt
index 3333333..4444444 100644
--- a/old name.txt
+++ b/new name.txt
@@ -10,2 +10,2 @@
-old
+new
 same
diff --git a/img.png b/img.png
index 5555555..6666666 100644
Binary files a/img.png and b/img.png differ
diff --git a/added.md b/added.md
new file mode 100644
index 0000000..7777777
--- /dev/null
+++ b/added.md
@@ -0,0 +1 @@
+hello
diff --git a/gone.md b/gone.md
deleted file mode 100644
index 8888888..0000000
--- a/gone.md
+++ /dev/null
@@ -1 +0,0 @@
-bye
diff --git \"a/caf\\303\\251.txt\" \"b/caf\\303\\251.txt\"
index 9999999..aaaaaaa 100644
--- \"a/caf\\303\\251.txt\"
+++ \"b/caf\\303\\251.txt\"
@@ -1 +1 @@
-x
+y
";

    #[test]
    fn parses_statuses_paths_line_numbers_and_redacts() {
        let parsed = parse_unified_diff(SAMPLE, DiffLimits::default());
        assert!(!parsed.truncated);
        assert_eq!(parsed.total_files, 6);
        assert_eq!(parsed.total_additions, 5);
        assert_eq!(parsed.total_deletions, 4);

        let lib = &parsed.files[0];
        assert_eq!(lib.path, "src/lib.rs");
        assert_eq!(lib.status, DiffFileStatus::Modified);
        assert_eq!(lib.old_path, None);
        assert_eq!((lib.additions, lib.deletions), (2, 1));
        let hunk = &lib.hunks[0];
        assert_eq!(
            (
                hunk.old_start,
                hunk.old_lines,
                hunk.new_start,
                hunk.new_lines
            ),
            (1, 4, 1, 5)
        );
        let kinds: Vec<_> = hunk
            .lines
            .iter()
            .map(|l| (l.kind, l.old_line, l.new_line))
            .collect();
        assert_eq!(
            kinds,
            vec![
                (DiffLineKind::Context, Some(1), Some(1)),
                (DiffLineKind::Del, Some(2), None),
                (DiffLineKind::Add, None, Some(2)),
                (DiffLineKind::Add, None, Some(3)),
                (DiffLineKind::Context, Some(3), Some(4)),
                (DiffLineKind::Context, Some(4), Some(5)),
            ]
        );
        assert!(!hunk.lines[3].text.contains("ghp_abcdefghij"));

        let renamed = &parsed.files[1];
        assert_eq!(renamed.status, DiffFileStatus::Renamed);
        assert_eq!(renamed.path, "new name.txt");
        assert_eq!(renamed.old_path.as_deref(), Some("old name.txt"));
        assert_eq!(renamed.hunks[0].lines[0].old_line, Some(10));

        let bin = &parsed.files[2];
        assert_eq!(bin.path, "img.png");
        assert!(bin.binary);
        assert_eq!(bin.status, DiffFileStatus::Binary);
        assert_eq!(bin.hunks.len(), 0);

        assert_eq!(parsed.files[3].status, DiffFileStatus::Added);
        assert_eq!(parsed.files[3].path, "added.md");
        assert_eq!(parsed.files[4].status, DiffFileStatus::Deleted);
        assert_eq!(parsed.files[4].path, "gone.md");
        assert_eq!(parsed.files[5].path, "café.txt");
    }

    #[test]
    fn limits_clip_files_lines_and_bytes_but_keep_exact_counts() {
        let mut big = String::from(
            "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -0,0 +1,10 @@\n",
        );
        let added: Vec<String> = (0..10).map(|i| format!("+line {i}\n")).collect();
        big.push_str(&added.concat());
        big.push_str("diff --git a/b.txt b/b.txt\n--- a/b.txt\n+++ b/b.txt\n@@ -1 +1 @@\n-x\n+y\n");
        let limits = DiffLimits {
            max_files: 1,
            max_lines_per_file: 3,
            ..DiffLimits::default()
        };
        let parsed = parse_unified_diff(&big, limits);
        assert!(parsed.truncated);
        assert_eq!(parsed.total_files, 2);
        assert_eq!(parsed.total_additions, 11);
        assert_eq!(parsed.total_deletions, 1);
        assert_eq!(parsed.files.len(), 1);
        assert!(parsed.files[0].truncated);
        assert_eq!(parsed.files[0].additions, 10);
        assert_eq!(parsed.files[0].hunks[0].lines.len(), 3);

        let tiny = DiffLimits {
            max_total_bytes: 8,
            ..DiffLimits::default()
        };
        let clipped = parse_unified_diff(&big, tiny);
        assert!(clipped.truncated);
        assert!(clipped.files.iter().all(|f| f.truncated));

        let long_line = format!(
            "diff --git a/l b/l\n--- a/l\n+++ b/l\n@@ -0,0 +1,2 @@\n+{}\n+after\n@@ -10 +11 @@\n-old\n+new\n",
            "z".repeat(50)
        );
        let short = DiffLimits {
            max_line_chars: 10,
            ..DiffLimits::default()
        };
        let parsed = parse_unified_diff(&long_line, short);
        let file = &parsed.files[0];
        assert_eq!(file.hunks[0].lines[0].text.chars().count(), 11);
        assert!(file.truncated);
        // A clipped long line must not drop the rest of the file (review deedf422).
        assert_eq!(file.hunks.len(), 2);
        assert_eq!(file.hunks[0].lines[1].text, "after");
        assert_eq!(file.hunks[1].lines.len(), 2);
        assert_eq!(file.hunks[1].lines[1].new_line, Some(11));
    }

    #[test]
    fn serializes_to_the_agreed_wire_shape() {
        let parsed = parse_unified_diff(SAMPLE, DiffLimits::default());
        let value = serde_json::to_value(&parsed.files[1]).unwrap();
        assert_eq!(value["status"], "renamed");
        assert_eq!(value["binary"], false);
        assert_eq!(value["hunks"][0]["lines"][0]["kind"], "del");
        assert_eq!(
            serde_json::to_value(DiffSource::LocalGit).unwrap(),
            "local_git"
        );
    }
}
