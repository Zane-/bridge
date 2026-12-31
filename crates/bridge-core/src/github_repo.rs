//! Validated input for creating a new GitHub repository from Bridge (Settings → Projects).
//!
//! Everything that reaches the `gh` argv is checked here against strict character rules or a
//! fixed allow-list, so no caller-supplied value can be parsed as a flag or shell syntax.

use serde::{Deserialize, Serialize};

use crate::error::{BridgeError, BridgeResult};

/// `.gitignore` templates offered by Bridge (exact `github/gitignore` template names).
pub const GITIGNORE_TEMPLATES: &[&str] = &[
    "Android",
    "C",
    "C++",
    "CMake",
    "CUDA",
    "Dart",
    "Elixir",
    "Go",
    "Gradle",
    "Haskell",
    "Java",
    "Kotlin",
    "Laravel",
    "Lua",
    "Maven",
    "Node",
    "Objective-C",
    "Python",
    "R",
    "Rails",
    "Ruby",
    "Rust",
    "Scala",
    "Swift",
    "Terraform",
    "Unity",
    "UnrealEngine",
    "VisualStudio",
    "Zig",
];

/// Licenses offered by Bridge as `(gh license key, display name)`.
pub const LICENSES: &[(&str, &str)] = &[
    ("mit", "MIT License"),
    ("apache-2.0", "Apache License 2.0"),
    ("gpl-3.0", "GNU General Public License v3.0"),
    ("agpl-3.0", "GNU Affero General Public License v3.0"),
    ("lgpl-3.0", "GNU Lesser General Public License v3.0"),
    ("mpl-2.0", "Mozilla Public License 2.0"),
    ("bsd-2-clause", "BSD 2-Clause \"Simplified\" License"),
    (
        "bsd-3-clause",
        "BSD 3-Clause \"New\" or \"Revised\" License",
    ),
    ("bsl-1.0", "Boost Software License 1.0"),
    ("epl-2.0", "Eclipse Public License 2.0"),
    ("unlicense", "The Unlicense"),
];

/// Maximum repository description length accepted by GitHub.
pub const MAX_REPO_DESCRIPTION_CHARS: usize = 350;

/// Repository visibility.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepoVisibility {
    /// Visible only to the owner and collaborators (safe default).
    #[default]
    Private,
    /// Publicly visible.
    Public,
}

impl RepoVisibility {
    /// `gh repo create` flag for this visibility.
    #[must_use]
    pub const fn gh_flag(self) -> &'static str {
        match self {
            Self::Private => "--private",
            Self::Public => "--public",
        }
    }

    /// Canonical lowercase identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Private => "private",
            Self::Public => "public",
        }
    }
}

/// A request to create a new GitHub repository.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateGitHubRepo {
    /// Owner (user or organization) login.
    pub owner: String,
    /// Repository name.
    pub name: String,
    /// Public or private.
    #[serde(default)]
    pub visibility: RepoVisibility,
    /// Optional one-line description.
    #[serde(default)]
    pub description: Option<String>,
    /// Initialize with a README.
    #[serde(default)]
    pub add_readme: bool,
    /// Optional `.gitignore` template (must be in [`GITIGNORE_TEMPLATES`]).
    #[serde(default)]
    pub gitignore: Option<String>,
    /// Optional license key (must be in [`LICENSES`]).
    #[serde(default)]
    pub license: Option<String>,
}

/// A repository that was just created.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubRepoInfo {
    /// `owner/name`.
    pub full_name: String,
    /// Browser URL.
    pub url: String,
    /// Visibility it was created with.
    pub visibility: RepoVisibility,
}

/// Returns `true` for a GitHub owner login: 1–39 of `[A-Za-z0-9-]`, not starting with `-`.
///
/// Trailing and doubled hyphens are accepted because legacy accounts have them (e.g. `legacy-user-`);
/// the leading-hyphen rule is what keeps an owner from being read as a CLI flag.
#[must_use]
pub fn is_valid_github_owner(owner: &str) -> bool {
    (1..=39).contains(&owner.len())
        && owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        && !owner.starts_with('-')
}

/// Returns `true` for a valid GitHub repository name (1–100 of `[A-Za-z0-9._-]`, not starting
/// with `-` or `.`, and not ending in `.git`).
#[must_use]
pub fn is_valid_github_repo_name(name: &str) -> bool {
    (1..=100).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        && !name.starts_with('-')
        && !name.starts_with('.')
        && !name.to_ascii_lowercase().ends_with(".git")
}

/// Returns `true` for a valid Bridge project slug (1–64 of `[a-z0-9-]`, starting with a letter
/// or digit). Also used as the local clone directory name.
#[must_use]
pub fn is_valid_project_slug(slug: &str) -> bool {
    (1..=64).contains(&slug.len())
        && slug
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !slug.starts_with('-')
}

/// Derives a project slug from a repository name (`My_Repo.rs` → `my-repo-rs`).
#[must_use]
pub fn slug_from_repo_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-').chars().take(64).collect()
}

impl CreateGitHubRepo {
    /// Trims, canonicalizes allow-listed values, and validates every field.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] naming the first invalid field.
    pub fn normalized(mut self) -> BridgeResult<Self> {
        self.owner = self.owner.trim().to_string();
        self.name = self.name.trim().to_string();
        if !is_valid_github_owner(&self.owner) {
            return Err(BridgeError::InvalidInput(
                "owner must be a GitHub login (letters, digits, single hyphens; max 39)"
                    .to_string(),
            ));
        }
        if !is_valid_github_repo_name(&self.name) {
            return Err(BridgeError::InvalidInput(
                "name must be 1-100 of letters, digits, '.', '_' or '-' (not starting with '-' or '.')"
                    .to_string(),
            ));
        }
        self.description = self
            .description
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty());
        if let Some(d) = self.description.as_deref() {
            if d.chars().count() > MAX_REPO_DESCRIPTION_CHARS {
                return Err(BridgeError::InvalidInput(format!(
                    "description must be at most {MAX_REPO_DESCRIPTION_CHARS} characters"
                )));
            }
            if d.chars().any(char::is_control) {
                return Err(BridgeError::InvalidInput(
                    "description must be a single line without control characters".to_string(),
                ));
            }
        }
        self.gitignore = match self
            .gitignore
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            None => None,
            Some(raw) => Some(
                GITIGNORE_TEMPLATES
                    .iter()
                    .find(|t| t.eq_ignore_ascii_case(raw))
                    .map(|t| (*t).to_string())
                    .ok_or_else(|| {
                        BridgeError::InvalidInput(format!(
                            "gitignore must be one of the offered templates (got {raw:?})"
                        ))
                    })?,
            ),
        };
        self.license = match self
            .license
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            None => None,
            Some(raw) => Some(
                LICENSES
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case(raw))
                    .map(|(key, _)| (*key).to_string())
                    .ok_or_else(|| {
                        BridgeError::InvalidInput(format!(
                            "license must be one of the offered licenses (got {raw:?})"
                        ))
                    })?,
            ),
        };
        Ok(self)
    }

    /// `owner/name`.
    #[must_use]
    pub fn full_name(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }

    /// The exact `gh` argv (without the leading `gh`) for creating this repository. Values are
    /// attached with `=` so none can ever be parsed as a separate flag.
    #[must_use]
    pub fn gh_create_args(&self) -> Vec<String> {
        let mut args = vec![
            "repo".to_string(),
            "create".to_string(),
            self.full_name(),
            self.visibility.gh_flag().to_string(),
        ];
        if let Some(d) = &self.description {
            args.push(format!("--description={d}"));
        }
        if self.add_readme {
            args.push("--add-readme".to_string());
        }
        if let Some(t) = &self.gitignore {
            args.push(format!("--gitignore={t}"));
        }
        if let Some(l) = &self.license {
            args.push(format!("--license={l}"));
        }
        args
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation_rejects_flag_like_and_unknown_values() {
        // Legacy logins with trailing/doubled hyphens are real accounts (e.g. `legacy-user-`).
        let legacy = CreateGitHubRepo {
            owner: " legacy-user- ".to_string(),
            name: "orbit".to_string(),
            ..Default::default()
        }
        .normalized()
        .expect("legacy trailing-hyphen owner is valid");
        assert_eq!(legacy.full_name(), "legacy-user-/orbit");
        for bad_owner in ["-acme", "", "a b", "acme/x", &"a".repeat(40)] {
            let spec = CreateGitHubRepo {
                owner: bad_owner.to_string(),
                name: "widget".to_string(),
                ..Default::default()
            };
            assert!(spec.normalized().is_err(), "{bad_owner:?}");
        }

        for bad_name in ["-rf", ".hidden", "a b", "x.git", "a/b", ""] {
            let spec = CreateGitHubRepo {
                owner: "acme".to_string(),
                name: bad_name.to_string(),
                ..Default::default()
            };
            assert!(spec.normalized().is_err(), "{bad_name:?}");
        }

        let spec = CreateGitHubRepo {
            owner: "acme".to_string(),
            name: "widget".to_string(),
            gitignore: Some("--evil".to_string()),
            ..Default::default()
        };
        assert!(spec.normalized().is_err());
        let spec = CreateGitHubRepo {
            owner: "acme".to_string(),
            name: "widget".to_string(),
            license: Some("wtfpl".to_string()),
            ..Default::default()
        };
        assert!(spec.normalized().is_err());
        let spec = CreateGitHubRepo {
            owner: "acme".to_string(),
            name: "widget".to_string(),
            description: Some("line\nbreak".to_string()),
            ..Default::default()
        };
        assert!(spec.normalized().is_err());
    }

    #[test]
    fn normalized_spec_builds_exact_argv() {
        let spec = CreateGitHubRepo {
            owner: "acme".to_string(),
            name: "My_Widget.rs".to_string(),
            visibility: RepoVisibility::Public,
            description: Some("  --not-a-flag ".to_string()),
            add_readme: true,
            gitignore: Some("rust".to_string()),
            license: Some("MIT".to_string()),
        }
        .normalized()
        .unwrap();
        assert_eq!(
            spec.gh_create_args(),
            vec![
                "repo",
                "create",
                "acme/My_Widget.rs",
                "--public",
                "--description=--not-a-flag",
                "--add-readme",
                "--gitignore=Rust",
                "--license=mit",
            ]
        );
        assert_eq!(slug_from_repo_name(&spec.name), "my-widget-rs");
        assert!(is_valid_project_slug("my-widget-rs"));
        assert!(!is_valid_project_slug("../etc"));
    }
}
