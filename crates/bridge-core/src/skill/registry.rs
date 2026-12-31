//! External pinned-git skill registry types, strict security validation, and trait boundary.
//!
//! External registries supply declarative `.md` + YAML (`bridge-skill/v1` / `bridge-skill/v2`)
//! skills only, pinned strictly to full 40-character commit SHAs so upstream branches/tags can
//! never silently mutate injected agent instructions.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use super::ProjectSkill;
use crate::error::{BridgeError, BridgeResult};
use crate::verify::is_full_commit_sha;

/// Maximum number of external skill registries per scope (per project or Hub-global).
pub const MAX_REGISTRIES_PER_SCOPE: usize = 16;
/// Maximum length of a registry display name (Unicode scalar values).
pub const MAX_REGISTRY_NAME_CHARS: usize = 80;
/// Maximum length of a registry repository URL (Unicode scalar values).
pub const MAX_REGISTRY_URL_CHARS: usize = 512;
/// Maximum length of an optional repository subdirectory path (Unicode scalar values).
pub const MAX_REGISTRY_SUBDIR_CHARS: usize = 200;
/// Maximum number of skills loaded from a single external registry.
pub const MAX_SKILLS_PER_REGISTRY: usize = 40;

const fn default_true() -> bool {
    true
}

#[allow(clippy::option_option)]
fn tri_state<'de, D, T>(de: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(de).map(Some)
}

/// Admin-configured external git repository pinned to a full commit SHA supplying `.md` skills.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalSkillRegistry {
    /// Unique registry identifier (UUID).
    pub id: String,
    /// Owning project slug (`None` for Hub-global registries, `Some(slug)` for project-scoped).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_slug: Option<String>,
    /// `true` when this registry is shared across every project on the Hub.
    #[serde(default)]
    pub is_global: bool,
    /// Human-readable registry name (unique case-insensitively per scope).
    pub name: String,
    /// Validated git repository URL (`https://`, `ssh://`, `git@`, or `file://`).
    pub repo_url: String,
    /// Pinned 40-character lowercase hexadecimal commit SHA (never a mutable branch or tag).
    pub pinned_commit_sha: String,
    /// Optional safe relative subdirectory inside the repository containing skill Markdown files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subdir: Option<String>,
    /// Whether skills from this registry are active.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// RFC 3339 UTC timestamp of the most recent sync attempt, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_synced_at: Option<String>,
    /// Redacted diagnostic from the most recent failed sync, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sync_error: Option<String>,
    /// Number of valid skills loaded on the most recent successful sync.
    #[serde(default)]
    pub cached_skill_count: usize,
    /// Admin actor who created this registry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
    /// RFC 3339 UTC last modification timestamp.
    pub updated_at: String,
}

/// Input payload for creating a new [`ExternalSkillRegistry`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateExternalSkillRegistry {
    /// Owning project slug (`None` creates a Hub-global registry; `Some(slug)` creates a
    /// project-scoped registry).
    #[serde(default)]
    pub project_slug: Option<String>,
    /// Human-readable registry name.
    pub name: String,
    /// Validated git repository URL.
    pub repo_url: String,
    /// Strict 40-character hex commit SHA.
    pub pinned_commit_sha: String,
    /// Optional relative subdirectory inside the repository.
    #[serde(default)]
    pub subdir: Option<String>,
    /// Whether the registry starts enabled (defaults to `true`).
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Admin actor creating the registry.
    #[serde(default)]
    pub created_by: Option<String>,
}

/// Partial update payload for an existing [`ExternalSkillRegistry`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::option_option)]
pub struct UpdateExternalSkillRegistry {
    /// Updated registry name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Updated git repository URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_url: Option<String>,
    /// Updated 40-character hex commit SHA.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_commit_sha: Option<String>,
    /// Updated subdirectory (`None` = unchanged, `Some(None)` = clear, `Some(Some(p))` = set).
    #[serde(
        default,
        deserialize_with = "tri_state",
        skip_serializing_if = "Option::is_none"
    )]
    pub subdir: Option<Option<String>>,
    /// Updated enabled flag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

/// Outcome returned after syncing or reloading an [`ExternalSkillRegistry`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillRegistrySyncOutcome {
    /// Synced registry identifier.
    pub registry_id: String,
    /// Pinned commit SHA that was read.
    pub pinned_commit_sha: String,
    /// Number of valid skills loaded from the registry.
    pub skill_count: usize,
    /// Non-fatal warnings for skipped, oversized, symlinked, or malformed files.
    #[serde(default)]
    pub warnings: Vec<String>,
    /// `true` when satisfied from cache without re-fetching from git.
    pub cache_hit: bool,
    /// RFC 3339 UTC timestamp of the sync.
    pub synced_at: String,
}

/// Validates and normalizes an external skill registry name.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if the name is empty, contains control characters, or
/// exceeds [`MAX_REGISTRY_NAME_CHARS`].
pub fn validate_registry_name(raw: &str) -> BridgeResult<String> {
    if raw.chars().any(char::is_control) {
        return Err(BridgeError::InvalidInput(
            "registry name must not contain control characters".to_string(),
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BridgeError::InvalidInput(
            "registry name must not be empty".to_string(),
        ));
    }
    if trimmed.chars().count() > MAX_REGISTRY_NAME_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "registry name must be at most {MAX_REGISTRY_NAME_CHARS} characters"
        )));
    }
    Ok(trimmed.to_string())
}

/// Returns `true` when `raw` points to a local filesystem repository (`file://` or absolute path).
///
/// Production routes can inspect this helper to enforce policy on local `file://` registries while
/// hermetic tests can use bare local `file://` repositories cleanly.
#[must_use]
pub fn is_local_file_repo_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed.starts_with('/')
        || trimmed
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file://"))
}

/// Validates a git repository URL for an external skill registry.
///
/// Permits strictly `https://`, `ssh://`, `git@<host>:<path>`, and `file://<abs-path>` URLs,
/// blocking git option injection (`-...`), whitespace, control characters, `ext::`, and
/// unsupported schemes.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if the URL is empty, oversized, or fails any safety check.
pub fn validate_registry_repo_url(raw: &str) -> BridgeResult<String> {
    if raw.chars().any(char::is_control) {
        return Err(BridgeError::InvalidInput(
            "registry repo_url must not contain control characters".to_string(),
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(BridgeError::InvalidInput(
            "registry repo_url must not be empty".to_string(),
        ));
    }
    if trimmed.chars().count() > MAX_REGISTRY_URL_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "registry repo_url must be at most {MAX_REGISTRY_URL_CHARS} characters"
        )));
    }
    if trimmed.starts_with('-') {
        return Err(BridgeError::InvalidInput(
            "registry repo_url must not start with '-'".to_string(),
        ));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(BridgeError::InvalidInput(
            "registry repo_url must not contain whitespace or control characters".to_string(),
        ));
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("ext::") || lower.contains("ext::") || lower.starts_with("javascript:") {
        return Err(BridgeError::InvalidInput(
            "registry repo_url uses a disallowed scheme".to_string(),
        ));
    }

    if let Some(rest) = strip_ascii_prefix_ignore_case(trimmed, "https://")
        .or_else(|| strip_ascii_prefix_ignore_case(trimmed, "ssh://"))
    {
        if rest.is_empty() || rest.starts_with('/') || rest.starts_with('-') {
            return Err(BridgeError::InvalidInput(
                "registry repo_url must include a valid host and repository path".to_string(),
            ));
        }
        return Ok(trimmed.to_string());
    }

    if let Some(rest) = trimmed.strip_prefix("git@") {
        let Some((host, path)) = rest.split_once(':') else {
            return Err(BridgeError::InvalidInput(
                "git@ registry repo_url must be in 'git@<host>:<path>' form".to_string(),
            ));
        };
        if host.is_empty() || host.starts_with('-') || host.contains('/') || path.is_empty() {
            return Err(BridgeError::InvalidInput(
                "git@ registry repo_url must include a valid host and path".to_string(),
            ));
        }
        return Ok(trimmed.to_string());
    }

    if let Some(rest) = strip_ascii_prefix_ignore_case(trimmed, "file://") {
        if !rest.starts_with('/') || rest.len() < 2 || rest.contains('\\') {
            return Err(BridgeError::InvalidInput(
                "file:// registry repo_url must reference an absolute local path".to_string(),
            ));
        }
        if rest.split('/').any(|seg| seg == "..") {
            return Err(BridgeError::InvalidInput(
                "file:// registry repo_url must not contain '..' traversal segments".to_string(),
            ));
        }
        return Ok(trimmed.to_string());
    }

    Err(BridgeError::InvalidInput(
        "registry repo_url must use https://, ssh://, git@, or file://".to_string(),
    ))
}

fn strip_ascii_prefix_ignore_case<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    let head = value.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &value[prefix.len()..])
}

/// Validates and normalizes a pinned git commit SHA (strictly 40 ASCII hex characters).
///
/// Mutable branch names, tags, and abbreviated SHAs are rejected.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] if `raw` is not a full 40-character hexadecimal SHA.
pub fn validate_registry_commit_sha(raw: &str) -> BridgeResult<String> {
    let trimmed = raw.trim();
    if !is_full_commit_sha(trimmed) {
        return Err(BridgeError::InvalidInput(
            "registry pinned_commit_sha must be a full 40-character hexadecimal commit SHA"
                .to_string(),
        ));
    }
    Ok(trimmed.to_ascii_lowercase())
}

/// Validates and normalizes an optional relative repository subdirectory path.
///
/// Rejects leading `/`, `..`, `.`, empty segments, backslashes (`\`), NUL bytes, control
/// characters, and paths exceeding [`MAX_REGISTRY_SUBDIR_CHARS`]. Blank input normalizes to `None`.
///
/// # Errors
/// Returns [`BridgeError::InvalidInput`] when the subdirectory fails any safety or length check.
pub fn validate_registry_subdir(raw: Option<&str>) -> BridgeResult<Option<String>> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    if raw.contains('\0') || raw.chars().any(char::is_control) {
        return Err(BridgeError::InvalidInput(
            "registry subdir must not contain control characters or NUL bytes".to_string(),
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.starts_with('/') {
        return Err(BridgeError::InvalidInput(
            "registry subdir must be a relative path (no leading '/')".to_string(),
        ));
    }
    if trimmed.contains('\\') {
        return Err(BridgeError::InvalidInput(
            "registry subdir must use '/' path separators (no '\\')".to_string(),
        ));
    }
    let normalized = trimmed.trim_end_matches('/');
    if normalized.is_empty() {
        return Ok(None);
    }
    if normalized.chars().count() > MAX_REGISTRY_SUBDIR_CHARS {
        return Err(BridgeError::InvalidInput(format!(
            "registry subdir must be at most {MAX_REGISTRY_SUBDIR_CHARS} characters"
        )));
    }
    for segment in normalized.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(BridgeError::InvalidInput(
                "registry subdir must not contain empty, '.', or '..' path segments".to_string(),
            ));
        }
    }
    Ok(Some(normalized.to_string()))
}

/// Interface-first loader boundary for reading skills from a pinned [`ExternalSkillRegistry`].
///
/// Implementations supply skills strictly from the registry's pinned commit SHA without executing
/// code or dereferencing symlinks. Keeping this behind a trait lets the skill engine and eval
/// runner be tested deterministically with an in-memory fake loader.
#[async_trait]
pub trait SkillRegistrySource: Send + Sync {
    /// Loads skills from `registry` scoped to `target_project_slug`.
    ///
    /// Returns `(skills, warnings, cache_hit)`.
    async fn load_registry_skills(
        &self,
        registry: &ExternalSkillRegistry,
        target_project_slug: &str,
        force_refresh: bool,
    ) -> BridgeResult<(Vec<ProjectSkill>, Vec<String>, bool)>;
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID_SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn validates_registry_name_bounds_and_control_chars() {
        assert_eq!(
            validate_registry_name("  Team Playbooks  ").expect("valid"),
            "Team Playbooks"
        );
        assert!(validate_registry_name("   ").is_err());
        assert!(validate_registry_name("bad\nname").is_err());
        assert!(validate_registry_name("bad\0name").is_err());
        let exact = "a".repeat(MAX_REGISTRY_NAME_CHARS);
        assert!(validate_registry_name(&exact).is_ok());
        let too_long = "a".repeat(MAX_REGISTRY_NAME_CHARS + 1);
        assert!(validate_registry_name(&too_long).is_err());
    }

    #[test]
    fn validates_registry_repo_url_and_blocks_injection() {
        assert_eq!(
            validate_registry_repo_url("https://github.com/org/skills.git").expect("https"),
            "https://github.com/org/skills.git"
        );
        assert_eq!(
            validate_registry_repo_url("ssh://git@github.com/org/skills.git").expect("ssh"),
            "ssh://git@github.com/org/skills.git"
        );
        assert_eq!(
            validate_registry_repo_url("git@github.com:org/skills.git").expect("git@"),
            "git@github.com:org/skills.git"
        );
        assert_eq!(
            validate_registry_repo_url("file:///tmp/bare-skills.git").expect("file"),
            "file:///tmp/bare-skills.git"
        );
        assert!(is_local_file_repo_url("file:///tmp/bare-skills.git"));
        assert!(is_local_file_repo_url("FILE:///tmp/bare-skills.git"));
        assert!(!is_local_file_repo_url("https://github.com/org/skills.git"));

        // Reject git flag injection, whitespace, control chars, disallowed schemes, traversal.
        for bad in [
            "",
            "--upload-pack=evil",
            "-oProxyCommand=evil",
            "https://github.com/org/skills.git --flag",
            "https://github.com/org/skills.git\n",
            "http://github.com/org/skills.git",
            "ext::sh -c evil",
            "javascript:alert(1)",
            "git@github.com",
            "git@-bad:org/repo.git",
            "file://relative/path",
            "file:///tmp/../etc/passwd",
            "/tmp/local/bare.git",
        ] {
            assert!(
                validate_registry_repo_url(bad).is_err(),
                "expected url '{bad}' to be rejected"
            );
        }

        let too_long = format!("https://example.com/{}", "a".repeat(MAX_REGISTRY_URL_CHARS));
        assert!(validate_registry_repo_url(&too_long).is_err());
    }

    #[test]
    fn validates_strict_40_char_hex_commit_sha() {
        let upper = "0123456789ABCDEF0123456789ABCDEF01234567";
        assert_eq!(
            validate_registry_commit_sha(upper).expect("valid sha"),
            VALID_SHA
        );
        for bad in [
            "",
            "main",
            "HEAD",
            "v1.0.0",
            "0123456",
            "0123456789abcdef0123456789abcdef0123456g",
            "0123456789abcdef0123456789abcdef012345678",
        ] {
            assert!(
                validate_registry_commit_sha(bad).is_err(),
                "expected sha '{bad}' to be rejected"
            );
        }
    }

    #[test]
    fn validates_registry_subdir_and_blocks_traversal() {
        assert_eq!(validate_registry_subdir(None).expect("none"), None);
        assert_eq!(validate_registry_subdir(Some("   ")).expect("blank"), None);
        assert_eq!(
            validate_registry_subdir(Some("skills/rust/")).expect("normalized"),
            Some("skills/rust".to_string())
        );

        for bad in [
            "/etc/skills",
            "../escape",
            "skills/../escape",
            "./skills",
            "skills//nested",
            "skills\\windows",
            "skills\0null",
            "skills\nline",
        ] {
            assert!(
                validate_registry_subdir(Some(bad)).is_err(),
                "expected subdir '{bad}' to be rejected"
            );
        }

        let too_long = "a".repeat(MAX_REGISTRY_SUBDIR_CHARS + 1);
        assert!(validate_registry_subdir(Some(&too_long)).is_err());
    }

    #[test]
    fn update_registry_tri_state_subdir_serde() {
        let unchanged: UpdateExternalSkillRegistry =
            serde_json::from_str(r#"{"enabled":false}"#).expect("unchanged");
        assert_eq!(unchanged.subdir, None);
        assert_eq!(unchanged.enabled, Some(false));

        let clear: UpdateExternalSkillRegistry =
            serde_json::from_str(r#"{"subdir":null}"#).expect("clear");
        assert_eq!(clear.subdir, Some(None));

        let set: UpdateExternalSkillRegistry =
            serde_json::from_str(r#"{"subdir":"packs/rust"}"#).expect("set");
        assert_eq!(set.subdir, Some(Some("packs/rust".to_string())));
    }

    #[test]
    fn skill_source_external_registry_precedence_and_serde() {
        use crate::skill::SkillSource;

        assert_eq!(SkillSource::ExternalRegistry.as_str(), "external_registry");
        assert_eq!(
            serde_json::to_string(&SkillSource::ExternalRegistry).expect("serialize"),
            "\"external_registry\""
        );
        assert_eq!(
            serde_json::from_str::<SkillSource>("\"external_registry\"").expect("deserialize"),
            SkillSource::ExternalRegistry
        );
        assert!(SkillSource::Admin.precedence() < SkillSource::Repo.precedence());
        assert!(SkillSource::Repo.precedence() < SkillSource::HubGlobal.precedence());
        assert!(SkillSource::HubGlobal.precedence() < SkillSource::ExternalRegistry.precedence());
    }

    #[test]
    fn sync_outcome_always_serializes_warnings_array() {
        let outcome = SkillRegistrySyncOutcome {
            registry_id: "reg-1".to_string(),
            pinned_commit_sha: "a".repeat(40),
            skill_count: 2,
            warnings: Vec::new(),
            cache_hit: false,
            synced_at: "2026-12-31T12:00:00Z".to_string(),
        };
        let encoded = serde_json::to_value(&outcome).expect("serialize");
        assert_eq!(encoded.get("warnings"), Some(&serde_json::json!([])));
    }
}
