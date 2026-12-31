//! `POST /api/items/{id}/pr-actions`: close, ready, draft or merge an item's PR from the PR page.
//!
//! Only a person may use it: the hub owner, or a signed-in member who is Admin on the project and
//! on every project that shares its repository or checkout. Their click is the decision, so a merge
//! needs no approval card. Agents, their tokens and dispatched sessions are refused; they use
//! `bridge_pr_update` and `bridge_pr_merge`.

use axum::Router;
use axum::extract::{Extension, Json, Path, State};
use axum::routing::post;
use bridge_core::{BridgeError, MessageSource, PrMergeMethod, PrStateAction};
use bridge_mcp::{McpCaller, execute_person_merge, execute_pr_state_change};
use serde::Deserialize;
use serde_json::Value;

use super::extract_caller;
use crate::auth::ByPerson;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

pub(super) fn routes() -> Router<AppState> {
    Router::new().route("/api/items/{id}/pr-actions", post(act_on_pr))
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum PageAction {
    Close,
    Ready,
    Draft,
    Merge,
}

#[derive(Debug, Deserialize)]
struct PrActionBody {
    action: PageAction,
    /// Required to merge: the head the person was shown.
    #[serde(default)]
    head_sha: Option<String>,
    #[serde(default)]
    merge_method: PrMergeMethod,
}

async fn act_on_pr(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    by_person: Option<Extension<ByPerson>>,
    Path(id): Path<String>,
    Json(body): Json<PrActionBody>,
) -> ApiResult<Json<Value>> {
    let caller = extract_caller(caller_ext)?;
    // A member's role on the project is checked by the member gate before this runs.
    if by_person.is_none() {
        return Err(ApiError(BridgeError::Forbidden));
    }
    let item = state
        .store
        .get_item(id.trim())
        .await?
        .ok_or_else(|| ApiError::not_found(format!("work item '{id}'")))?;
    // The same reach as deciding an approval card: these actions change the repository itself.
    if let Some(member) = caller.member.as_deref()
        && !state
            .store
            .list_member_approval_projects(&member.member_id)
            .await?
            .contains(&item.project_slug)
    {
        return Err(ApiError(BridgeError::Conflict(format!(
            "you can't act on PRs in '{}': it takes the Admin role there and on every project that \
             shares its repository or checkout",
            item.project_slug
        ))));
    }
    let pr_number = item
        .pr_number
        .ok_or_else(|| ApiError::bad_request("this work item has no pull request"))?;
    let mcp = state.mcp_state();
    let project = item.project_slug.as_str();

    let change = match body.action {
        PageAction::Close => PrStateAction::Close,
        PageAction::Ready => PrStateAction::Ready,
        PageAction::Draft => PrStateAction::Draft,
        PageAction::Merge => {
            let head_sha = body
                .head_sha
                .as_deref()
                .ok_or_else(|| ApiError::bad_request("head_sha is required to merge"))?;
            let outcome = execute_person_merge(
                &mcp,
                &caller,
                project,
                pr_number,
                head_sha,
                body.merge_method,
                MessageSource::Web,
            )
            .await?;
            return Ok(Json(outcome));
        }
    };
    let channel = format!("item:{}", item.id);
    let outcome = execute_pr_state_change(
        &mcp,
        &caller,
        project,
        pr_number,
        change,
        &channel,
        MessageSource::Web,
    )
    .await?;
    Ok(Json(outcome))
}
