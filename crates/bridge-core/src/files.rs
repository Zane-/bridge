//! Files index: the attachments shared in a project, thread, item or channel.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Default page size for [`ProjectFilesQuery::limit`].
pub const DEFAULT_FILES_LIMIT: usize = 100;
/// Largest page the files index returns.
pub const MAX_FILES_LIMIT: usize = 500;
/// Most references listed per file (the earliest shares are kept).
pub const MAX_FILE_REFS: usize = 20;
/// Longest excerpt kept for a reference, before the ellipsis.
pub const MAX_FILE_SNIPPET_CHARS: usize = 140;

const ATTACHMENT_PATH: &str = "/api/attachments/";

/// Coarse grouping of a shared file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    /// Self-contained HTML UI mockup.
    Mockup,
    /// Screenshot or other raster image.
    Image,
    /// Plan, report or note (markdown, plain text, PDF).
    Document,
    /// Structured data (JSON, CSV).
    Data,
    /// Anything else.
    Other,
}

impl FileKind {
    /// Classifies a stored, normalized content type.
    #[must_use]
    pub fn from_content_type(content_type: &str) -> Self {
        match content_type {
            "text/html" => Self::Mockup,
            "text/markdown"
            | "text/plain"
            | "application/pdf"
            | "application/epub+zip"
            | "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
            | "application/x-mobipocket-ebook" => Self::Document,
            "application/json" | "text/csv" => Self::Data,
            other if other.starts_with("image/") => Self::Image,
            _ => Self::Other,
        }
    }
}

/// One place a file was shared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRef {
    /// Channel name, `thread:<id>` or `item:<id>`.
    pub channel: String,
    /// Message that linked the file; `None` for a thread opening post or item description.
    pub message_seq: Option<i64>,
    /// Who shared it there.
    pub author_id: String,
    /// When it was shared there.
    pub created_at: String,
    /// One-line excerpt of the text that linked the file.
    pub snippet: String,
}

/// Returns `text` as a one-line excerpt of at most [`MAX_FILE_SNIPPET_CHARS`] characters,
/// dropping image-only lines unless nothing else is left.
#[must_use]
pub fn file_snippet(text: &str) -> String {
    let lines = || text.lines().map(str::trim).filter(|line| !line.is_empty());
    let mut kept: Vec<&str> = lines().filter(|line| !line.starts_with("![")).collect();
    if kept.is_empty() {
        kept = lines().collect();
    }
    let joined = kept.join(" ");
    match joined.char_indices().nth(MAX_FILE_SNIPPET_CHARS) {
        Some((cut, _)) => format!("{}…", &joined[..cut]),
        None => joined,
    }
}

/// Metadata for one shared file (never its bytes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectFile {
    /// Attachment ID.
    pub id: String,
    /// Sanitized filename.
    pub filename: String,
    /// Normalized content type.
    pub content_type: String,
    /// Size in bytes.
    pub size_bytes: u64,
    /// Authenticated retrieval URL (`/api/attachments/<id>`).
    pub url: String,
    /// Grouping derived from the content type.
    pub kind: FileKind,
    /// Who uploaded it.
    pub uploader_id: String,
    /// When it was uploaded.
    pub created_at: String,
    /// When it was archived (`None` while active; recoverable while archived).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<String>,
    /// Where it was shared, earliest first.
    pub refs: Vec<FileRef>,
}

/// Filters for the files index.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectFilesQuery {
    /// Owning project.
    pub project_slug: String,
    /// Only files shared in this channel, thread or item.
    pub channel: Option<String>,
    /// Case-insensitive match on filename, uploader, or a reference's channel, author or excerpt.
    pub q: Option<String>,
    /// Only files of this kind.
    pub kind: Option<FileKind>,
    /// Page size (`None` = [`DEFAULT_FILES_LIMIT`]).
    pub limit: Option<usize>,
    /// Number of files to skip.
    pub offset: usize,
    /// Leave out files another project owns, even when a link to one was shared in this project.
    pub same_project_only: bool,
    /// When `true`, return only archived files (recoverable); when `false` (default), return only active files.
    pub archived: bool,
    /// When `true`, include attachments containing private daily report activity (agent runs or
    /// goal turns). Defaults to `false` (fail-closed) so Viewer callers never see them.
    pub include_private_activity: bool,
}

/// Hub-wide attachment storage usage and enforced limits.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentStorageUsage {
    /// Total bytes stored across all attachments on the Hub (active + archived).
    pub used_bytes: u64,
    /// Maximum total bytes allowed across all stored attachments on the Hub.
    pub limit_bytes: u64,
    /// Bytes stored by the queried project (active + archived).
    #[serde(default)]
    pub project_used_bytes: u64,
    /// Maximum size in bytes for any single attachment upload.
    pub max_file_bytes: u64,
}

/// One page of the files index, newest upload first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectFilesResponse {
    /// Files on this page.
    pub files: Vec<ProjectFile>,
    /// Files matching every filter, across all pages.
    pub total: usize,
    /// Matches per kind before the `kind` filter, for filter tabs.
    pub counts: BTreeMap<FileKind, usize>,
    /// Total archived files matching the active channel/search scope (for the Archive tab badge).
    #[serde(default)]
    pub archived_total: usize,
    /// Hub-wide attachment storage usage and quota limits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<AttachmentStorageUsage>,
}

/// Returns the attachment IDs linked anywhere in `text`, in order of appearance.
#[must_use]
pub fn extract_attachment_ids(text: &str) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for tail in text.split(ATTACHMENT_PATH).skip(1) {
        let id: String = tail
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
            .take(64)
            .collect();
        if !id.is_empty() && !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_unique_ids_from_markdown_and_absolute_links() {
        let text = "![a](/api/attachments/abc-1) see http://host/api/attachments/def2?x=1, \
                    again /api/attachments/abc-1 and a bare /api/attachments/ path";
        assert_eq!(extract_attachment_ids(text), ["abc-1", "def2"]);
        assert_eq!(extract_attachment_ids("no links"), Vec::<String>::new());
    }

    #[test]
    fn snippets_collapse_lines_and_clip_on_char_boundaries() {
        assert_eq!(file_snippet("Draft:\n\n![a](/x)\n  ready "), "Draft: ready");
        assert_eq!(file_snippet("![only](/x)"), "![only](/x)");
        let long = "é".repeat(MAX_FILE_SNIPPET_CHARS + 1);
        let clipped = file_snippet(&long);
        assert_eq!(clipped.chars().count(), MAX_FILE_SNIPPET_CHARS + 1);
        assert!(clipped.ends_with('…'));
    }

    #[test]
    fn classifies_content_types() {
        for (content_type, kind) in [
            ("text/html", FileKind::Mockup),
            ("image/heic", FileKind::Image),
            ("text/markdown", FileKind::Document),
            ("application/pdf", FileKind::Document),
            ("text/csv", FileKind::Data),
            ("application/octet-stream", FileKind::Other),
        ] {
            assert_eq!(FileKind::from_content_type(content_type), kind);
        }
    }
}
