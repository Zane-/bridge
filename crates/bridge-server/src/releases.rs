//! Structured "What's New" release manifest loader and integrity validation.
//!
//! # Authoring Rules (enforced by tests)
//! Every release note in `crates/bridge-server/releases.json` (and its app fallback
//! `app/src/data/releases.ts` + scene illustrations in `app/src/components/whats-new-scenes.tsx`)
//! must follow `CONTRIBUTING.md` -> **What's New Changelog Guidelines**:
//! 1. Generic, customer-facing copy — no personal names, private repo slugs, or local agent handles.
//! 2. Major user-facing features only — no visual polish, animation tweaks, or frame-rate claims.
//! 3. Clear product language — avoid low-level implementation internals.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use bridge_core::{BridgeError, BridgeResult};
use serde::{Deserialize, Serialize};

const EMBEDDED_RELEASES_JSON: &str = include_str!("../releases.json");

/// Valid animated scene identifiers supported by the Bridge Web & iOS slideshow.
pub const VALID_RELEASE_SCENES: &[&str] = &[
    "hero",
    "dispatcher",
    "approvals",
    "tasks",
    "mockups",
    "autonomy",
    "runs",
    "projects",
    "decisions",
    "diff",
    "verify",
    "autopilots",
    "tokens",
    "sessions",
    "composer",
    "files",
    "skills",
    "work",
    "goals",
    "goal-autonomy",
    "members",
    "daily-report",
    "work-queue",
    "health-watchdog",
    "guardrails",
    "task-sync",
    "not-started",
    "recovery",
    "readiness",
    "agent-costs",
    "review-findings",
    "post-safety",
    "update-notes",
    "voice-call",
    "hand-raise",
    "agent-voices",
    "transcript",
    "call-followup",
    "voice-setup",
    "generic",
];

/// Valid accent palette tokens supported by the Bridge slideshow UI.
pub const VALID_RELEASE_ACCENTS: &[&str] = &["accent", "success", "warning", "human"];

/// Valid in-app Expo Router paths that a release slide CTA may deep-link to.
pub const VALID_CTA_ROUTES: &[&str] = &[
    "/",
    "/chat",
    "/reviews",
    "/board",
    "/call",
    "/hub",
    "/new-thread",
];

/// One scannable highlight bullet inside a release slide.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseHighlight {
    /// Short bold lead-in label.
    pub label: String,
    /// Concise single-sentence explanation.
    pub detail: String,
}

/// One animated slide inside a major release presentation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseSlide {
    /// Stable slide identifier unique within the release.
    pub id: String,
    /// Short uppercase eyebrow label (e.g. `"01 · LIVE ORCHESTRATION"`).
    pub eyebrow: String,
    /// Slide headline.
    pub title: String,
    /// Short lead paragraph explaining what changed and why it matters.
    pub subtitle: String,
    /// Palette accent token (`"accent"`, `"success"`, `"warning"`, or `"human"`).
    pub accent: String,
    /// Animated visual scene key (`"hero"`, `"dispatcher"`, `"approvals"`, `"tasks"`, `"mockups"`, or `"generic"`).
    pub scene: String,
    /// Scannable feature highlights.
    #[serde(default)]
    pub highlights: Vec<ReleaseHighlight>,
    /// Optional CTA button label for deep-linking into the feature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cta_label: Option<String>,
    /// Optional validated in-app route for the CTA button.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cta_route: Option<String>,
}

/// A major Bridge release entry shown in the "What's New" slideshow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseNote {
    /// Semver release version (e.g. `"0.4.0"`).
    pub version: String,
    /// Short badge text (e.g. `"MAJOR UPDATE"`).
    pub badge: String,
    /// Human-readable release title.
    pub title: String,
    /// Release date (`YYYY-MM-DD`).
    pub released_at: String,
    /// Short release overview shown in the version switcher and changelog.
    pub summary: String,
    /// Ordered slides for this release.
    pub slides: Vec<ReleaseSlide>,
}

/// Complete manifest loaded from `crates/bridge-server/releases.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleasesManifest {
    /// Current latest release version that triggers auto-display for users who haven't seen it yet.
    pub latest_version: String,
    /// Ordered list of releases (newest first).
    pub releases: Vec<ReleaseNote>,
}

static MANIFEST: LazyLock<Result<ReleasesManifest, String>> =
    LazyLock::new(|| parse_and_validate_manifest(EMBEDDED_RELEASES_JSON));

/// Returns the validated embedded release manifest.
///
/// # Errors
/// Returns [`BridgeError::Storage`] if the embedded manifest fails validation.
pub fn release_manifest() -> BridgeResult<&'static ReleasesManifest> {
    MANIFEST
        .as_ref()
        .map_err(|err| BridgeError::Storage(format!("invalid embedded releases manifest: {err}")))
}

/// Returns `true` if `version` matches a known release in the embedded manifest.
///
/// # Errors
/// Returns [`BridgeError::Storage`] if the embedded manifest fails validation.
pub fn is_known_release_version(version: &str) -> BridgeResult<bool> {
    Ok(release_manifest()?
        .releases
        .iter()
        .any(|release| release.version == version))
}

/// Parses and validates a `releases.json` payload, rejecting broken scenes, unknown routes,
/// duplicate versions, or missing `latest_version`.
///
/// # Errors
/// Returns a descriptive validation error string if any invariant is violated.
pub fn parse_and_validate_manifest(raw: &str) -> Result<ReleasesManifest, String> {
    let manifest: ReleasesManifest =
        serde_json::from_str(raw).map_err(|err| format!("json parse error: {err}"))?;
    validate_manifest(&manifest)?;
    Ok(manifest)
}

/// Validates structural and routing integrity of a [`ReleasesManifest`].
///
/// # Errors
/// Returns an error if any version, slide, scene, accent, or CTA route is invalid.
pub fn validate_manifest(manifest: &ReleasesManifest) -> Result<(), String> {
    if manifest.latest_version.trim().is_empty() {
        return Err("latest_version must not be empty".to_string());
    }
    if manifest.releases.is_empty() {
        return Err("releases must contain at least one entry".to_string());
    }

    let mut seen_versions = BTreeSet::new();
    for release in &manifest.releases {
        let ver = release.version.trim();
        if ver.is_empty() || ver != release.version {
            return Err(format!("invalid release version {:?}", release.version));
        }
        if !seen_versions.insert(ver.to_string()) {
            return Err(format!("duplicate release version '{ver}'"));
        }
        if release.title.trim().is_empty() || release.summary.trim().is_empty() {
            return Err(format!(
                "release '{ver}' must have non-empty title and summary"
            ));
        }
        if release.slides.is_empty() {
            return Err(format!("release '{ver}' must have at least one slide"));
        }
        let mut seen_slide_ids = BTreeSet::new();
        for slide in &release.slides {
            if slide.id.trim().is_empty() || !seen_slide_ids.insert(slide.id.as_str()) {
                return Err(format!(
                    "release '{ver}' has invalid or duplicate slide id {:?}",
                    slide.id
                ));
            }
            if slide.title.trim().is_empty() || slide.subtitle.trim().is_empty() {
                return Err(format!(
                    "slide '{}' must have non-empty title and subtitle",
                    slide.id
                ));
            }
            if !VALID_RELEASE_SCENES.contains(&slide.scene.as_str()) {
                return Err(format!(
                    "slide '{}' references unknown scene '{}'",
                    slide.id, slide.scene
                ));
            }
            if !VALID_RELEASE_ACCENTS.contains(&slide.accent.as_str()) {
                return Err(format!(
                    "slide '{}' references unknown accent '{}'",
                    slide.id, slide.accent
                ));
            }
            match (&slide.cta_label, &slide.cta_route) {
                (Some(label), Some(route)) => {
                    if label.trim().is_empty() {
                        return Err(format!("slide '{}' has empty cta_label", slide.id));
                    }
                    if !VALID_CTA_ROUTES.contains(&route.as_str()) {
                        return Err(format!(
                            "slide '{}' references unknown cta_route '{}'",
                            slide.id, route
                        ));
                    }
                }
                (None, None) => {}
                _ => {
                    return Err(format!(
                        "slide '{}' must set both cta_label and cta_route together",
                        slide.id
                    ));
                }
            }
        }
    }

    if !seen_versions.contains(&manifest.latest_version) {
        return Err(format!(
            "latest_version '{}' does not match any release in manifest",
            manifest.latest_version
        ));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    #[test]
    fn embedded_releases_manifest_is_valid_and_all_links_resolve() {
        let manifest = release_manifest().expect("embedded releases.json must be valid");
        validate_manifest(manifest).expect("embedded releases.json must pass validation");
        assert!(is_known_release_version(&manifest.latest_version).unwrap());
        assert!(
            manifest
                .releases
                .iter()
                .any(|r| r.version == "0.11.0" && r.slides.len() >= 6)
        );
        assert!(
            manifest
                .releases
                .iter()
                .any(|r| r.version == "0.10.0" && r.slides.len() >= 6)
        );
        assert!(
            manifest
                .releases
                .iter()
                .any(|r| r.version == "0.9.0" && r.slides.len() >= 6)
        );
        assert!(
            manifest
                .releases
                .iter()
                .any(|r| r.version == "0.8.0" && r.slides.len() >= 6)
        );
        assert!(
            manifest
                .releases
                .iter()
                .any(|r| r.version == "0.7.0" && r.slides.len() >= 6)
        );
        assert!(
            manifest
                .releases
                .iter()
                .any(|r| r.version == "0.6.0" && r.slides.len() >= 5)
        );
        assert!(
            manifest
                .releases
                .iter()
                .any(|r| r.version == "0.5.0" && r.slides.len() >= 6)
        );
        assert!(
            manifest
                .releases
                .iter()
                .any(|r| r.version == "0.4.0" && r.slides.len() >= 4)
        );

        // Verify every CTA route actually maps to a real Expo Router screen in app/src/app/.
        let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join("app/src/app");
        for release in &manifest.releases {
            for slide in &release.slides {
                if let Some(route) = &slide.cta_route {
                    let route_file = match route.as_str() {
                        "/" => Some(repo_root.join("(tabs)/index.tsx")),
                        "/chat" => Some(repo_root.join("(tabs)/chat.tsx")),
                        "/reviews" => Some(repo_root.join("(tabs)/reviews.tsx")),
                        "/board" => Some(repo_root.join("(tabs)/board.tsx")),
                        "/call" => Some(repo_root.join("call/index.tsx")),
                        "/hub" => Some(repo_root.join("hub.tsx")),
                        "/new-thread" => Some(repo_root.join("new-thread.tsx")),
                        _ => None,
                    };
                    let path = route_file.expect("every cta_route must map to a route file");
                    assert!(
                        path.is_file(),
                        "release slide '{}' points to missing route file {}",
                        slide.id,
                        path.display()
                    );
                }
            }
        }
    }

    #[test]
    fn manifest_validation_rejects_unknown_route_or_scene() {
        let mut bad_route = release_manifest().unwrap().clone();
        bad_route.releases[0].slides[0].cta_label = Some("Broken".to_string());
        bad_route.releases[0].slides[0].cta_route = Some("/does-not-exist".to_string());
        assert!(validate_manifest(&bad_route).is_err());

        let mut bad_scene = release_manifest().unwrap().clone();
        bad_scene.releases[0].slides[0].scene = "nonexistent-scene".to_string();
        assert!(validate_manifest(&bad_scene).is_err());
    }

    fn contains_forbidden_word(haystack: &str, word: &str) -> bool {
        let lower = haystack.to_ascii_lowercase();
        let bytes = lower.as_bytes();
        let wlen = word.len();
        lower.match_indices(word).any(|(start, _)| {
            let before_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
            let end = start + wlen;
            let after_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
            before_ok && after_ok
        })
    }

    fn check_customer_facing_copy(source_name: &str, text: &str) -> Result<(), String> {
        const FORBIDDEN_PERSONAL_WORDS: &[&str] = &[
            "zane", "neon", "tuppence", "teppence", "opus-mac", "neon-mac", "penny",
        ];
        const FORBIDDEN_POLISH_PHRASES: &[&str] = &[
            "120fps",
            "120 fps",
            "60fps",
            "60 fps",
            "keyboard tracking",
            "keyboard dismissal",
            "silky",
            "visual polish",
            "ios polish",
            "native polish",
        ];

        for word in FORBIDDEN_PERSONAL_WORDS {
            if contains_forbidden_word(text, word) {
                return Err(format!(
                    "{source_name} must stay generic & customer-facing (found personal/instance term '{word}')"
                ));
            }
        }
        let lower = text.to_ascii_lowercase();
        for phrase in FORBIDDEN_POLISH_PHRASES {
            if lower.contains(phrase) {
                return Err(format!(
                    "{source_name} must list user-facing features only, not visual polish (found '{phrase}')"
                ));
            }
        }
        Ok(())
    }

    #[test]
    fn changelog_linter_rejects_personal_handles_and_visual_polish() {
        assert!(check_customer_facing_copy("test", "Built by Neon and Tuppence for Zane").is_err());
        assert!(check_customer_facing_copy("test", "Silky 120 FPS keyboard tracking").is_err());
        assert!(check_customer_facing_copy("test", "Native iOS polish and animations").is_err());
        assert!(
            check_customer_facing_copy("test", "Global search across channels and threads").is_ok()
        );
    }

    #[test]
    fn embedded_releases_follow_customer_facing_changelog_rules() {
        // 1. Embedded server manifest (crates/bridge-server/releases.json)
        check_customer_facing_copy("crates/bridge-server/releases.json", EMBEDDED_RELEASES_JSON)
            .expect("releases.json must pass customer-facing changelog rules");

        // 2. Bundled Expo app fallback & animated scenes stay generic and synced
        let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let app_releases_path = repo_root.join("app/src/data/releases.ts");
        let app_releases = std::fs::read_to_string(&app_releases_path)
            .expect("app/src/data/releases.ts must exist");
        // Strip leading doc-comment so the rule summary examples don't trip the content check.
        let app_releases_code = app_releases
            .split_once("export const BUNDLED_RELEASES")
            .map_or(app_releases.as_str(), |(_, body)| body);
        check_customer_facing_copy("app/src/data/releases.ts", app_releases_code)
            .expect("app/src/data/releases.ts must pass customer-facing changelog rules");

        let latest = &release_manifest().unwrap().latest_version;
        assert!(
            app_releases.contains(&format!("BUNDLED_LATEST_VERSION = '{latest}'")),
            "app/src/data/releases.ts BUNDLED_LATEST_VERSION must match releases.json latest_version '{latest}'"
        );

        for rel in [
            "app/src/components/whats-new-scenes.tsx",
            "app/src/components/whats-new/scene-primitives.tsx",
            "app/src/components/whats-new/voice-scenes.tsx",
        ] {
            let scenes =
                std::fs::read_to_string(repo_root.join(rel)).expect("scene file must exist");
            check_customer_facing_copy(rel, &scenes)
                .expect("release scenes must pass customer-facing rules");
        }
    }

    #[test]
    fn shipped_assets_and_clean_install_configs_are_generic() {
        let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");

        // Only Bridge's own brand icon belongs in shipped asset folders.
        for dir in ["assets/avatars", "app/assets/images"] {
            let entries: Vec<String> = std::fs::read_dir(repo_root.join(dir))
                .expect("asset directory must exist")
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().to_ascii_lowercase())
                .collect();
            for forbidden in ["neon.png", "tuppence.png", "penny.png"] {
                assert!(
                    !entries.iter().any(|name| name == forbidden),
                    "{dir} must not ship personal asset '{forbidden}'"
                );
            }
        }

        // Clean-install app config and defaults must not embed personal bundle IDs or handles.
        for rel in [
            "app/app.json",
            "app/src/components/avatar.tsx",
            "app/src/components/project-icon.tsx",
            "app/src/state/bridge-store.tsx",
            "voice-worker/bridge_voice_worker/local_vendors.py",
        ] {
            let content = std::fs::read_to_string(repo_root.join(rel))
                .expect("config file must exist")
                .to_ascii_lowercase();
            for forbidden in [
                "com.zgb.bridge",
                "tuppence",
                "opus-mac",
                "neon-mac",
                "'penny'",
            ] {
                assert!(
                    !content.contains(forbidden),
                    "{rel} must stay generic for clean installs (found '{forbidden}')"
                );
            }
        }
    }
}
