//! Canonical registry of supported dispatch CLI harnesses and their MCP transport contracts.
//!
//! Every live dispatch runtime supported by Bridge must be registered in
//! [`SUPPORTED_DISPATCH_HARNESSES`] with its exact [`HarnessMcpHeaderMode`]. Both `bridge-mcp`
//! (server-side dispatched-run validation) and the registry-enforced per-harness E2E test suite
//! consume this single source of truth so new harnesses cannot silently break under MCP
//! provenance guards.

use serde::{Deserialize, Serialize};

use crate::types::{
    DISPATCHED_PROFILE_HEADER, DISPATCHED_RUN_HEADER, DISPATCHED_SESSION_HEADER, PermissionProfile,
};

/// How a dispatched CLI harness attaches Bridge MCP session metadata on HTTP requests to `/mcp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessMcpHeaderMode {
    /// Driver writes an ephemeral per-turn MCP config carrying `X-Bridge-Dispatched`,
    /// `X-Bridge-Dispatched-Profile`, and `X-Bridge-Dispatched-Run` (e.g., `claude --mcp-config`).
    DynamicPerRunConfig,
    /// Driver points at a static pre-registered MCP server entry (`bridge-dispatched` /
    /// `bridge-dispatched-edit`) carrying `X-Bridge-Dispatched` and `X-Bridge-Dispatched-Profile`
    /// without a per-turn `X-Bridge-Dispatched-Run` header (e.g., `agy`).
    StaticProfileConfig,
}

/// Metadata describing one supported live dispatch CLI harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HarnessDescriptor {
    /// Stable lowercase runtime identifier persisted on `SessionRoute::runtime` and
    /// `DispatchRun::runtime` (e.g. `"claude"`, `"agy"`).
    pub runtime: &'static str,
    /// Human-readable harness name.
    pub display_name: &'static str,
    /// How this harness passes dispatched MCP headers to `/mcp`.
    pub mcp_header_mode: HarnessMcpHeaderMode,
}

impl HarnessDescriptor {
    /// Returns the exact `X-Bridge-Dispatched*` HTTP headers this harness sends to `/mcp` for a
    /// dispatched turn running under `profile` and `run_id`.
    #[must_use]
    pub fn dispatched_mcp_headers(
        &self,
        profile: PermissionProfile,
        run_id: &str,
    ) -> Vec<(&'static str, String)> {
        let mut headers = vec![
            (DISPATCHED_SESSION_HEADER, "1".to_string()),
            (DISPATCHED_PROFILE_HEADER, profile.as_str().to_string()),
        ];
        if self.mcp_header_mode == HarnessMcpHeaderMode::DynamicPerRunConfig {
            headers.push((DISPATCHED_RUN_HEADER, run_id.to_string()));
        }
        headers
    }

    /// Returns `true` when this harness uses a static MCP server config that omits
    /// `X-Bridge-Dispatched-Run`.
    #[must_use]
    pub const fn uses_static_mcp_config(&self) -> bool {
        matches!(
            self.mcp_header_mode,
            HarnessMcpHeaderMode::StaticProfileConfig
        )
    }
}

/// Canonical registry of every live CLI harness supported by Bridge dispatch.
///
/// Adding a new harness here automatically enforces coverage in the registry-based per-harness
/// E2E memory test suite (`harness_memory_e2e_tests`).
pub const SUPPORTED_DISPATCH_HARNESSES: &[HarnessDescriptor] = &[
    HarnessDescriptor {
        runtime: "claude",
        display_name: "Claude Code",
        mcp_header_mode: HarnessMcpHeaderMode::DynamicPerRunConfig,
    },
    HarnessDescriptor {
        runtime: "agy",
        display_name: "Antigravity CLI",
        mcp_header_mode: HarnessMcpHeaderMode::StaticProfileConfig,
    },
];

/// Looks up the [`HarnessDescriptor`] for a persisted runtime identifier (case-insensitive).
#[must_use]
pub fn harness_descriptor_for_runtime(runtime: &str) -> Option<&'static HarnessDescriptor> {
    let trimmed = runtime.trim();
    SUPPORTED_DISPATCH_HARNESSES
        .iter()
        .find(|desc| desc.runtime.eq_ignore_ascii_case(trimmed))
}

/// Returns `true` when `runtime` is a registered live harness whose dispatched MCP transport uses
/// a static profile config without per-turn `X-Bridge-Dispatched-Run` headers.
#[must_use]
pub fn runtime_uses_static_mcp_config(runtime: &str) -> bool {
    harness_descriptor_for_runtime(runtime).is_some_and(HarnessDescriptor::uses_static_mcp_config)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn supported_harnesses_have_unique_lowercase_runtime_ids() {
        let mut seen = BTreeSet::new();
        for harness in SUPPORTED_DISPATCH_HARNESSES {
            assert_ne!(harness.runtime, "");
            assert_eq!(harness.runtime, harness.runtime.to_ascii_lowercase());
            assert!(
                seen.insert(harness.runtime),
                "duplicate runtime '{}'",
                harness.runtime
            );
            assert_eq!(
                harness_descriptor_for_runtime(harness.runtime),
                Some(harness)
            );
        }
    }

    #[test]
    fn static_mcp_config_detection_matches_known_harnesses() {
        assert!(!runtime_uses_static_mcp_config("claude"));
        assert!(runtime_uses_static_mcp_config("agy"));
        assert!(runtime_uses_static_mcp_config(" AGY "));
        assert!(!runtime_uses_static_mcp_config("mock"));
        assert!(!runtime_uses_static_mcp_config("unknown"));
    }

    #[test]
    fn dispatched_headers_match_header_mode() {
        let claude = harness_descriptor_for_runtime("claude").expect("claude harness");
        let claude_hdrs = claude.dispatched_mcp_headers(PermissionProfile::WorktreeEdit, "drun-1");
        assert!(
            claude_hdrs
                .iter()
                .any(|(k, v)| *k == DISPATCHED_RUN_HEADER && v == "drun-1")
        );

        let agy = harness_descriptor_for_runtime("agy").expect("agy harness");
        let agy_hdrs = agy.dispatched_mcp_headers(PermissionProfile::WorktreeEdit, "drun-1");
        assert!(!agy_hdrs.iter().any(|(k, _)| *k == DISPATCHED_RUN_HEADER));
        assert!(
            agy_hdrs
                .iter()
                .any(|(k, v)| *k == DISPATCHED_PROFILE_HEADER && v == "worktree_edit")
        );
    }
}
