//! `POST /api/items/{id}/assign` — admin "Assign & Run": hand a work item to an agent and
//! optionally kick off a dispatched run scoped to `item:<id>`.
//!
//! The run reuses the normal dispatch pipeline rather than adding a new path: the hub claims the
//! item on the agent's behalf and posts an admin-authored `@agent [assign] …` brief into the
//! item channel. The dispatcher sees a human-triggered mention there and starts (or resumes) the
//! `item:<id>` session exactly as if the admin had typed it.

use axum::Json;
use axum::extract::{Extension, Path, State};
use bridge_core::{
    BridgeError, ClaimItem, ItemStatus, Message, MessageSource, PostMessage, ReleaseItem, WorkItem,
};
use bridge_mcp::McpCaller;
use serde::{Deserialize, Serialize};

use crate::auth::require_admin;
use crate::error::{ApiError, ApiResult};
use crate::routes::{clean_opt, extract_caller};
use crate::state::AppState;

/// Lease granted to the assignee (2 hours); agents renew with `bridge_claim` as usual.
pub const ASSIGN_LEASE_SECS: u64 = 2 * 60 * 60;
/// Maximum accepted length of the optional admin note.
pub const MAX_ASSIGN_NOTE_CHARS: usize = 2_000;
/// Item descriptions longer than this are truncated in the brief (the agent can fetch the rest).
pub const MAX_BRIEF_DESCRIPTION_CHARS: usize = 6_000;

#[derive(Debug, Default, Deserialize)]
pub struct AssignItemRequest {
    /// Agent to assign. `null`, missing, or blank unassigns the item.
    #[serde(default)]
    pub agent_id: Option<String>,
    /// When `true`, also post the `@agent [assign]` brief that wakes the agent's dispatcher.
    #[serde(default)]
    pub run: bool,
    /// Optional free-text note appended to the lease note and the brief.
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct AssignItemResponse {
    pub item: WorkItem,
    /// The posted brief when `run` was requested; `null` otherwise.
    pub message: Option<Message>,
}

/// `POST /api/items/{id}/assign`
pub async fn assign_item(
    State(state): State<AppState>,
    caller_ext: Option<Extension<McpCaller>>,
    Path(id): Path<String>,
    Json(body): Json<AssignItemRequest>,
) -> ApiResult<Json<AssignItemResponse>> {
    let caller = extract_caller(caller_ext)?;
    require_admin(&caller)?;

    let item_id = id.trim().to_string();
    let item = state
        .store
        .get_item(&item_id)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("work item '{item_id}'")))?;

    let note = clean_opt(body.note);
    if note
        .as_ref()
        .is_some_and(|n| n.chars().count() > MAX_ASSIGN_NOTE_CHARS)
    {
        return Err(ApiError::bad_request(format!(
            "note must be at most {MAX_ASSIGN_NOTE_CHARS} characters"
        )));
    }

    let Some(requested_agent) = clean_opt(body.agent_id) else {
        if body.run {
            return Err(ApiError::bad_request("run requires an agent_id"));
        }
        // Unassign. Any active run is left alone (use Cancel for that).
        let released = state
            .store
            .release_item(ReleaseItem {
                item_id: item.id.clone(),
                agent_id: item
                    .assignee_id
                    .clone()
                    .unwrap_or_else(|| caller.agent_id.clone()),
                next_status: None,
                force: true,
                actor: None,
                claim_session: None,
                stale_claim_session: None,
            })
            .await?;
        return Ok(Json(AssignItemResponse {
            item: released,
            message: None,
        }));
    };

    let agent = state
        .store
        .get_agent(&requested_agent)
        .await?
        .ok_or_else(|| ApiError::not_found(format!("agent '{requested_agent}'")))?;

    if body.run && matches!(item.status, ItemStatus::Merged | ItemStatus::Closed) {
        return Err(ApiError(BridgeError::Conflict(format!(
            "work item '{}' is {}; reopen it before starting a run",
            item.id,
            item.status.as_str()
        ))));
    }

    let lease_note = match &note {
        Some(n) => format!("assigned by {}: {n}", caller.agent_id),
        None => format!("assigned by {}", caller.agent_id),
    };
    let claimed = state
        .store
        .claim_item(ClaimItem {
            item_id: item.id.clone(),
            agent_id: agent.agent_id.clone(),
            lease_secs: Some(ASSIGN_LEASE_SECS),
            note: Some(lease_note),
            force: true,
            claim_scope: body.run.then(|| format!("item:{}", item.id)),
            claim_session: None,
            actor: None,
            stale_claim_session: None,
        })
        .await?;

    let message = if body.run {
        let brief =
            build_assign_brief(&claimed, &agent.agent_id, &caller.agent_id, note.as_deref());
        let msg = state
            .store
            .post_message(PostMessage {
                project_slug: claimed.project_slug.clone(),
                channel: format!("item:{}", claimed.id),
                author_id: caller.agent_id.clone(),
                author_display: None,
                author_role: Some(caller.role),
                body: brief,
                mentions: vec![agent.agent_id.clone()],
                source: MessageSource::Web,
                external_ref: None,
            })
            .await?;
        Some(msg)
    } else {
        None
    };

    Ok(Json(AssignItemResponse {
        item: claimed,
        message,
    }))
}

/// Builds the markdown brief that wakes the assignee. Only the leading `@agent` is a live
/// mention: any `@handle` inside user-authored content (title, description, criteria, note) is
/// defused so assigning one agent never fans out to others.
#[must_use]
pub fn build_assign_brief(
    item: &WorkItem,
    agent_id: &str,
    admin_id: &str,
    note: Option<&str>,
) -> String {
    let mut out = format!(
        "@{agent_id} [assign] {}\n\n{} assigned you work item `{}` (status `{}`, lease 2h; renew with `bridge_claim`). \
Work in your worktree, open a PR, set the item's `branch`/`pr_number`, and post progress here.",
        defuse_mentions(item.title.trim()),
        defuse_mentions(admin_id),
        item.id,
        item.status.as_str(),
    );

    let description = item.description.trim();
    if !description.is_empty() {
        out.push_str("\n\n**Description**\n");
        let truncated: String = description
            .chars()
            .take(MAX_BRIEF_DESCRIPTION_CHARS)
            .collect();
        out.push_str(&defuse_mentions(&truncated));
        if description.chars().count() > MAX_BRIEF_DESCRIPTION_CHARS {
            out.push_str(
                "\n\n_(description truncated — fetch the full item with `bridge_item_get`)_",
            );
        }
    }

    let open: Vec<_> = item
        .acceptance_criteria
        .iter()
        .filter(|ac| !ac.done)
        .collect();
    if !open.is_empty() {
        out.push_str("\n\n**Open acceptance criteria**");
        for ac in open {
            out.push_str("\n- [ ] ");
            out.push_str(&defuse_mentions(ac.text.trim()));
        }
    }

    if let Some(note) = note {
        out.push_str("\n\n**Note**\n");
        out.push_str(&defuse_mentions(note));
    }
    out
}

/// Inserts a zero-width space after every `@` that would otherwise start a mention, so the text
/// renders identically but `extract_mentions` ignores it.
#[must_use]
pub fn defuse_mentions(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        out.push(c);
        if c == '@' && chars.peek().is_some_and(char::is_ascii_alphanumeric) {
            out.push('\u{200B}');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use bridge_core::extract_mentions;

    #[test]
    fn defused_text_yields_no_mentions() {
        let text = "ping @neon-mac and @all, mail a@b.com";
        let defused = defuse_mentions(text);
        assert_eq!(extract_mentions(&defused), Vec::<String>::new());
        assert_eq!(extract_mentions(text), vec!["all", "neon-mac"]);
        assert_eq!(defused.replace('\u{200B}', ""), text);
    }
}
