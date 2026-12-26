//! Optional external bridge hooks injected into [`crate::McpState`] by the server binary.
//!
//! Keeping this hook trait in `bridge-mcp` decouples the MCP layer from `bridge-connectors`.

use async_trait::async_trait;
use bridge_core::{BridgeResult, ReviewRecord, WorkItem};
use serde_json::{Value, json};

/// Optional external integration hooks (e.g. GitHub PR sync and review mirroring).
#[async_trait]
pub trait BridgeHooks: Send + Sync {
    /// Synchronizes pull requests for `project`, optionally restricted to `pr_numbers`.
    async fn sync_github(&self, project: &str, pr_numbers: Option<Vec<u64>>)
    -> BridgeResult<Value>;

    /// Mirrors a Bridge [`ReviewRecord`] to GitHub for `item`, returning the comment URL if posted.
    async fn post_github_review(
        &self,
        item: &WorkItem,
        review: &ReviewRecord,
    ) -> BridgeResult<Option<String>>;
}

/// Default [`BridgeHooks`] implementation used when external bridges are disabled.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopBridgeHooks;

#[async_trait]
impl BridgeHooks for NoopBridgeHooks {
    async fn sync_github(
        &self,
        project: &str,
        _pr_numbers: Option<Vec<u64>>,
    ) -> BridgeResult<Value> {
        Ok(json!({
            "synced": false,
            "project": project,
            "message": "GitHub bridge is not configured on this server",
        }))
    }

    async fn post_github_review(
        &self,
        _item: &WorkItem,
        _review: &ReviewRecord,
    ) -> BridgeResult<Option<String>> {
        Ok(None)
    }
}
