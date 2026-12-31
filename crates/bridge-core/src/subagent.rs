//! Cross-model subagent orchestration types, constants, and channel helpers.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::BridgeError;
use crate::masking::MaskCredentials;

/// Channel prefix for dedicated subagent conversation and dispatch scopes (`"subagent:<id>"`).
pub const SUBAGENT_CHANNEL_PREFIX: &str = "subagent:";

/// External reference prefix for subagent wakeup messages requesting isolated worktree edits.
pub const SUBAGENT_WORK_EXTERNAL_REF_PREFIX: &str = "subagent-work:";

/// External reference prefix for subagent wakeup messages requesting read-only execution.
pub const SUBAGENT_READ_EXTERNAL_REF_PREFIX: &str = "subagent-read:";

/// External reference prefix for hub-authored orchestrator run-steer messages.
pub const ORCH_STEER_EXTERNAL_REF_PREFIX: &str = "orch-steer:";

/// Maximum allowed subagent nesting depth (`0` = root agent spawning depth `1` subagents).
pub const MAX_SUBAGENT_DEPTH: u32 = 1;

/// Maximum number of concurrent active (`queued` or `running`) subagents per parent.
pub const MAX_ACTIVE_SUBAGENTS_PER_PARENT: usize = 6;

/// Maximum allowed prompt length in Unicode scalar values for a spawned subagent.
pub const MAX_SUBAGENT_PROMPT_CHARS: usize = 16_000;

/// Maximum allowed role label length in Unicode scalar values.
pub const MAX_SUBAGENT_ROLE_CHARS: usize = 80;

/// Maximum stored length in Unicode scalar values for auto-captured result summaries.
pub const MAX_SUBAGENT_RESULT_SUMMARY_CHARS: usize = 4_000;

/// Default wait timeout in seconds when blocking on subagent completion.
pub const DEFAULT_SUBAGENT_WAIT_TIMEOUT_SECS: u64 = 120;

/// Upper bound on wait timeout in seconds when blocking on subagent completion.
pub const MAX_SUBAGENT_WAIT_TIMEOUT_SECS: u64 = 600;

/// Returns the canonical Bridge channel / dispatch scope key for a subagent (`"subagent:<id>"`).
#[must_use]
pub fn subagent_channel(subagent_id: &str) -> String {
    format!("{SUBAGENT_CHANNEL_PREFIX}{subagent_id}")
}

/// Extracts the subagent ID from a `"subagent:<id>"` channel or dispatch scope key.
#[must_use]
pub fn subagent_id_from_channel(channel: &str) -> Option<&str> {
    channel
        .strip_prefix(SUBAGENT_CHANNEL_PREFIX)
        .filter(|s| !s.trim().is_empty())
}

/// Returns the canonical idempotent `external_ref` for a subagent's wakeup trigger message.
#[must_use]
pub fn subagent_external_ref(subagent_id: &str, mode: SubagentWorktreeMode) -> String {
    let prefix = match mode {
        SubagentWorktreeMode::Isolated => SUBAGENT_WORK_EXTERNAL_REF_PREFIX,
        SubagentWorktreeMode::ReadOnly => SUBAGENT_READ_EXTERNAL_REF_PREFIX,
    };
    format!("{prefix}{subagent_id}")
}

/// Workspace execution mode requested for a spawned subagent.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum SubagentWorktreeMode {
    /// Subagent runs in an isolated git worktree branch with file edit permissions.
    #[default]
    Isolated,
    /// Subagent runs read-only without modifying repository files.
    ReadOnly,
}

impl SubagentWorktreeMode {
    /// Canonical lowercase storage and wire representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Isolated => "isolated",
            Self::ReadOnly => "read_only",
        }
    }
}

impl fmt::Display for SubagentWorktreeMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SubagentWorktreeMode {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "isolated" => Ok(Self::Isolated),
            "read_only" | "readonly" => Ok(Self::ReadOnly),
            other => Err(BridgeError::InvalidInput(format!(
                "unknown subagent worktree mode: '{other}' (expected 'isolated' or 'read_only')"
            ))),
        }
    }
}

/// Lifecycle state of a spawned [`SubagentTask`].
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum SubagentStatus {
    /// Recorded in the store and waiting for a dispatcher worker to claim the child run.
    #[default]
    Queued,
    /// Claimed and actively executing in a child dispatch run.
    Running,
    /// Child run completed successfully.
    Completed,
    /// Child run failed, timed out, or retired without completing.
    Failed,
    /// Cancelled by the parent orchestrator or an operator.
    Cancelled,
}

impl SubagentStatus {
    /// Canonical lowercase storage and wire representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Returns `true` once this subagent has reached a final state (`completed`, `failed`, or
    /// `cancelled`).
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

impl fmt::Display for SubagentStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SubagentStatus {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "queued" => Ok(Self::Queued),
            "running" => Ok(Self::Running),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "cancelled" | "canceled" => Ok(Self::Cancelled),
            other => Err(BridgeError::InvalidInput(format!(
                "unknown subagent status: '{other}'"
            ))),
        }
    }
}

/// Persisted record of one cross-model subagent task spawned under an orchestrating agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentTask {
    /// Unique subagent identifier (e.g. `"sub-a1b2c3d4"`).
    pub id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Parent [`crate::DispatchRun`] ID when spawned from a dispatched turn.
    #[serde(default)]
    pub parent_run_id: Option<String>,
    /// Handle of the parent orchestrator agent that spawned this subagent.
    pub parent_agent_id: String,
    /// Optional parent [`crate::WorkItem`] ID associated with this delegated slice.
    #[serde(default)]
    pub parent_item_id: Option<String>,
    /// Target agent handle executing the child run.
    pub target_agent_id: String,
    /// Optional short role label (e.g. `"verifier"`, `"reviewer"`, `"builder"`).
    #[serde(default)]
    pub role: Option<String>,
    /// Delegated task prompt passed to the target agent.
    pub prompt: String,
    /// Requested workspace isolation mode.
    pub worktree_mode: SubagentWorktreeMode,
    /// Optional model identifier override requested for the child turn.
    #[serde(default)]
    pub model_override: Option<String>,
    /// Optional reasoning effort override requested for the child turn.
    #[serde(default)]
    pub effort: Option<String>,
    /// Nesting depth (`1` for direct subagents of a top-level session).
    pub depth: u32,
    /// Dedicated Bridge channel and dispatch scope key (`"subagent:<id>"`).
    pub channel: String,
    /// Active or final isolated git worktree branch, when applicable.
    #[serde(default)]
    pub branch: Option<String>,
    /// Linked child [`crate::DispatchRun`] ID once claimed by a dispatcher.
    #[serde(default)]
    pub child_run_id: Option<String>,
    /// Current subagent lifecycle state.
    pub status: SubagentStatus,
    /// Captured final completion summary or latest child reply excerpt.
    #[serde(default)]
    pub result_summary: Option<String>,
    /// Failure, timeout, or cancellation error detail, if any.
    #[serde(default)]
    pub error: Option<String>,
    /// RFC 3339 UTC creation timestamp.
    pub created_at: String,
    /// RFC 3339 UTC last-modified timestamp.
    pub updated_at: String,
    /// RFC 3339 UTC completion/cancellation timestamp once terminal.
    #[serde(default)]
    pub finished_at: Option<String>,
}

/// Input payload for [`crate::BridgeStore::create_subagent`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateSubagentTask {
    /// Optional explicit subagent ID; auto-generated as `"sub-<8 hex chars>"` when `None`.
    #[serde(default)]
    pub id: Option<String>,
    /// Owning project slug.
    pub project_slug: String,
    /// Parent [`crate::DispatchRun`] ID when spawned from a dispatched turn.
    #[serde(default)]
    pub parent_run_id: Option<String>,
    /// Handle of the spawning parent agent.
    pub parent_agent_id: String,
    /// Optional parent [`crate::WorkItem`] ID.
    #[serde(default)]
    pub parent_item_id: Option<String>,
    /// Target agent handle to execute the subagent task.
    pub target_agent_id: String,
    /// Optional concise role label (at most [`MAX_SUBAGENT_ROLE_CHARS`] chars).
    #[serde(default)]
    pub role: Option<String>,
    /// Delegated task prompt (at most [`MAX_SUBAGENT_PROMPT_CHARS`] chars).
    pub prompt: String,
    /// Requested workspace isolation mode.
    #[serde(default)]
    pub worktree_mode: SubagentWorktreeMode,
    /// Optional model identifier override.
    #[serde(default)]
    pub model_override: Option<String>,
    /// Optional reasoning effort override.
    #[serde(default)]
    pub effort: Option<String>,
    /// Nesting depth (must be `<= MAX_SUBAGENT_DEPTH`).
    #[serde(default)]
    pub depth: u32,
}

impl MaskCredentials for CreateSubagentTask {
    fn mask_credentials(&mut self) {
        self.prompt.mask_credentials();
        self.role.mask_credentials();
    }

    fn recorded_under(&self) -> Option<&str> {
        Some(&self.parent_agent_id)
    }
}

/// Query filter for [`crate::BridgeStore::list_subagents`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentFilter {
    /// Restrict to a specific project slug.
    #[serde(default)]
    pub project_slug: Option<String>,
    /// Restrict to subagents spawned by a specific parent dispatch run ID.
    #[serde(default)]
    pub parent_run_id: Option<String>,
    /// Restrict to subagents spawned by a specific parent agent handle (case-insensitive).
    #[serde(default)]
    pub parent_agent_id: Option<String>,
    /// Restrict to subagents assigned to a specific target agent handle (case-insensitive).
    #[serde(default)]
    pub target_agent_id: Option<String>,
    /// When `true`, return only non-terminal subagents (`queued` or `running`).
    #[serde(default)]
    pub active_only: bool,
    /// Maximum number of rows to return.
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Partial update patch for [`crate::BridgeStore::update_subagent`].
///
/// Outer `None` leaves a field unchanged; `Some(None)` clears an optional field to `None`;
/// `Some(Some(value))` updates it to `value`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateSubagentTask {
    /// Updated lifecycle status.
    #[serde(default)]
    pub status: Option<SubagentStatus>,
    /// Updated child dispatch run ID (`Some(None)` clears it).
    #[serde(default)]
    pub child_run_id: Option<Option<String>>,
    /// Updated worktree branch name (`Some(None)` clears it).
    #[serde(default)]
    pub branch: Option<Option<String>>,
    /// Updated completion summary (`Some(None)` clears it).
    #[serde(default)]
    pub result_summary: Option<Option<String>>,
    /// Updated error detail (`Some(None)` clears it).
    #[serde(default)]
    pub error: Option<Option<String>>,
}

impl MaskCredentials for UpdateSubagentTask {
    fn mask_credentials(&mut self) {
        self.result_summary.mask_credentials();
        self.error.mask_credentials();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HubEvent;

    #[test]
    fn channel_and_external_ref_helpers_round_trip() {
        assert_eq!(subagent_channel("sub-1a2b3c4d"), "subagent:sub-1a2b3c4d");
        assert_eq!(
            subagent_id_from_channel("subagent:sub-1a2b3c4d"),
            Some("sub-1a2b3c4d")
        );
        assert_eq!(subagent_id_from_channel("subagent:"), None);
        assert_eq!(subagent_id_from_channel("subagent:   "), None);
        assert_eq!(subagent_id_from_channel("general"), None);
        assert_eq!(subagent_id_from_channel("thread:abc"), None);

        assert_eq!(
            subagent_external_ref("sub-1a2b3c4d", SubagentWorktreeMode::Isolated),
            "subagent-work:sub-1a2b3c4d"
        );
        assert_eq!(
            subagent_external_ref("sub-1a2b3c4d", SubagentWorktreeMode::ReadOnly),
            "subagent-read:sub-1a2b3c4d"
        );
    }

    #[test]
    fn enums_display_parse_and_serde_round_trip() {
        assert_eq!(
            SubagentWorktreeMode::default(),
            SubagentWorktreeMode::Isolated
        );
        for (mode, wire) in [
            (SubagentWorktreeMode::Isolated, "isolated"),
            (SubagentWorktreeMode::ReadOnly, "read_only"),
        ] {
            assert_eq!(mode.as_str(), wire);
            assert_eq!(mode.to_string(), wire);
            assert_eq!(SubagentWorktreeMode::from_str(wire).unwrap(), mode);
            let json = serde_json::to_string(&mode).unwrap();
            assert_eq!(json, format!("\"{wire}\""));
            assert_eq!(
                serde_json::from_str::<SubagentWorktreeMode>(&json).unwrap(),
                mode
            );
        }
        assert_eq!(
            SubagentWorktreeMode::from_str("readonly").unwrap(),
            SubagentWorktreeMode::ReadOnly
        );
        assert!(SubagentWorktreeMode::from_str("bogus").is_err());

        assert_eq!(SubagentStatus::default(), SubagentStatus::Queued);
        for (status, wire, terminal) in [
            (SubagentStatus::Queued, "queued", false),
            (SubagentStatus::Running, "running", false),
            (SubagentStatus::Completed, "completed", true),
            (SubagentStatus::Failed, "failed", true),
            (SubagentStatus::Cancelled, "cancelled", true),
        ] {
            assert_eq!(status.as_str(), wire);
            assert_eq!(status.to_string(), wire);
            assert_eq!(status.is_terminal(), terminal);
            assert_eq!(SubagentStatus::from_str(wire).unwrap(), status);
            let json = serde_json::to_string(&status).unwrap();
            assert_eq!(json, format!("\"{wire}\""));
            assert_eq!(
                serde_json::from_str::<SubagentStatus>(&json).unwrap(),
                status
            );
        }
        assert_eq!(
            SubagentStatus::from_str("canceled").unwrap(),
            SubagentStatus::Cancelled
        );
        assert!(SubagentStatus::from_str("unknown").is_err());
    }

    #[test]
    fn subagent_task_and_hub_event_serde_match_wire_contract() {
        let task = SubagentTask {
            id: "sub-0123abcd".to_string(),
            project_slug: "alpha".to_string(),
            parent_run_id: Some("drun-parent".to_string()),
            parent_agent_id: "lead-agent".to_string(),
            parent_item_id: Some("item-1".to_string()),
            target_agent_id: "worker-agent".to_string(),
            role: Some("verifier".to_string()),
            prompt: "Run unit tests and report findings".to_string(),
            worktree_mode: SubagentWorktreeMode::ReadOnly,
            model_override: Some("model-v2".to_string()),
            effort: Some("high".to_string()),
            depth: 1,
            channel: subagent_channel("sub-0123abcd"),
            branch: None,
            child_run_id: Some("drun-child".to_string()),
            status: SubagentStatus::Running,
            result_summary: None,
            error: None,
            created_at: "2026-12-30T12:00:00Z".to_string(),
            updated_at: "2026-12-30T12:00:05Z".to_string(),
            finished_at: None,
        };

        let event = HubEvent::SubagentUpdated(task.clone());
        assert_eq!(event.event_name(), "subagent_updated");
        assert_eq!(event.project_slug(), Some("alpha"));

        let value = serde_json::to_value(&event).unwrap();
        assert_eq!(value["type"], "subagent_updated");
        assert_eq!(value["data"]["id"], "sub-0123abcd");
        assert_eq!(value["data"]["worktree_mode"], "read_only");
        assert_eq!(value["data"]["status"], "running");

        let round_tripped: HubEvent = serde_json::from_value(value).unwrap();
        assert_eq!(round_tripped, event);
    }

    #[test]
    fn mask_credentials_redacts_secrets_in_create_and_update() {
        let mut create = CreateSubagentTask {
            id: None,
            project_slug: "alpha".to_string(),
            parent_run_id: None,
            parent_agent_id: "lead-agent".to_string(),
            parent_item_id: None,
            target_agent_id: "worker-agent".to_string(),
            role: Some("token=ghp_1234567890abcdef123456".to_string()),
            prompt: "Use ghp_1234567890abcdef123456 to check".to_string(),
            worktree_mode: SubagentWorktreeMode::Isolated,
            model_override: None,
            effort: None,
            depth: 1,
        };
        create.mask_credentials();
        assert!(!create.prompt.contains("1234567890abcdef"));
        assert!(
            !create
                .role
                .as_deref()
                .unwrap_or("")
                .contains("1234567890abcdef")
        );

        let mut update = UpdateSubagentTask {
            result_summary: Some(Some("done with ghp_1234567890abcdef123456".to_string())),
            error: Some(Some("failed on ghp_1234567890abcdef123456".to_string())),
            ..UpdateSubagentTask::default()
        };
        update.mask_credentials();
        assert!(
            !update
                .result_summary
                .flatten()
                .unwrap_or_default()
                .contains("1234567890abcdef")
        );
        assert!(
            !update
                .error
                .flatten()
                .unwrap_or_default()
                .contains("1234567890abcdef")
        );
    }
}
