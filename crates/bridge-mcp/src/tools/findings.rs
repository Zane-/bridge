//! Tool handler that marks review findings open, fixed or dismissed.

use bridge_core::{BridgeResult, FindingState, UpdateFinding};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::state::{McpCaller, McpState};
use crate::tools::{parse_args, require_non_empty, resolve_self_actor};

#[derive(Debug, Deserialize)]
struct FindingUpdateArgs {
    item_id: String,
    review_id: String,
    finding_index: usize,
    state: FindingState,
    #[serde(default)]
    note: Option<String>,
}

pub(crate) async fn handle_finding_update(
    state: &McpState,
    caller: &McpCaller,
    raw: Value,
) -> BridgeResult<Value> {
    let args: FindingUpdateArgs = parse_args(raw)?;
    let item_id = require_non_empty("item_id", &args.item_id)?;
    let review_id = require_non_empty("review_id", &args.review_id)?;
    let updated_by = resolve_self_actor(None, caller, "updated_by")?;

    let review = state
        .store
        .update_finding(UpdateFinding {
            item_id: item_id.clone(),
            review_id,
            index: args.finding_index,
            state: args.state,
            note: args.note,
            updated_by,
        })
        .await?;
    let open_findings: usize = state
        .store
        .list_reviews(&item_id)
        .await?
        .iter()
        .map(bridge_core::ReviewRecord::open_findings)
        .sum();

    Ok(json!({
        "review": review,
        "open_findings": open_findings,
    }))
}
