//! `bridge_pr_checks`: which GitHub checks failed on a PR, with the end of their logs.

use std::time::Duration;

use bridge_core::{BridgeError, BridgeResult, BridgeStore, ItemChecks};
use serde::Deserialize;
use serde_json::Value;

use crate::hooks::BridgeHooks;
use crate::state::McpState;
use crate::tools::{parse_args, require_non_empty};

/// Cap on the whole read, kept under the app's request timeout.
const CHECKS_TIMEOUT: Duration = Duration::from_secs(13);

/// Reads the failed checks of the PR that work item `item_id` carries.
///
/// # Errors
/// [`BridgeError::NotFound`] for an unknown item, [`BridgeError::InvalidInput`] for one without
/// a PR, and [`BridgeError::Connector`] when GitHub can't be read.
pub async fn read_item_checks(
    store: &dyn BridgeStore,
    hooks: &dyn BridgeHooks,
    item_id: &str,
) -> BridgeResult<ItemChecks> {
    let item = store
        .get_item(item_id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("work item '{item_id}'")))?;
    let pr_number = item.pr_number.ok_or_else(|| {
        BridgeError::InvalidInput(format!("work item '{item_id}' has no PR number"))
    })?;
    let checks = tokio::time::timeout(
        CHECKS_TIMEOUT,
        hooks.github_failed_checks(&item.project_slug, pr_number),
    )
    .await
    .map_err(|_| BridgeError::Connector("GitHub request timed out".to_string()))??;
    let stale = item
        .head_sha
        .as_deref()
        .is_some_and(|head| !head.trim().eq_ignore_ascii_case(&checks.head_sha));
    Ok(ItemChecks {
        item_id: item.id,
        pr_number,
        stale,
        head_sha: checks.head_sha,
        failed: checks.failed,
    })
}

#[derive(Debug, Deserialize)]
struct PrChecksArgs {
    item_id: String,
}

pub(crate) async fn handle_pr_checks(state: &McpState, raw: Value) -> BridgeResult<Value> {
    let args: PrChecksArgs = parse_args(raw)?;
    let item_id = require_non_empty("item_id", &args.item_id)?;
    let checks = read_item_checks(state.store.as_ref(), state.hooks.as_ref(), &item_id).await?;
    serde_json::to_value(checks).map_err(|err| BridgeError::Storage(err.to_string()))
}
