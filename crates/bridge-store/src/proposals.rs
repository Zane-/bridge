//! Tasks and bugs proposed in a call, which a person approves or denies.
//!
//! Every change names the version it was made against, so nobody decides or rewrites text they
//! haven't seen. Proposal text is masked, whoever wrote it.

use bridge_core::{
    BridgeError, BridgeResult, Call, CallProposal, CreateItem, ItemKind, ItemStatus,
    MAX_OPEN_PROPOSALS, MAX_PROPOSAL_DESCRIPTION_CHARS, MAX_PROPOSAL_FEEDBACK_CHARS,
    MAX_PROPOSAL_TITLE_CHARS, NewProposal, ParticipantKind, Priority, ProposalChange, ProposalKind,
    ProposalState, WorkItem, now_rfc3339, redact_secrets,
};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use uuid::Uuid;

use crate::call_wrapup::shared_screenshots;
use crate::calls::{require_active_call, require_call};
use crate::helpers::{map_sqlite_err, require_non_empty};
use crate::{floor, items, origin};

const PROPOSAL_COLUMNS: &str = "p.id, p.call_id, c.project_slug, p.kind, p.title, p.description, \
     p.proposed_by, p.proposed_by_kind, p.version, p.state, p.feedback, p.feedback_by, p.item_id, \
     p.decided_by, p.created_at, p.updated_at, p.screenshots_json";

/// What a change did.
pub(crate) struct Outcome {
    /// The proposal as it now stands.
    pub proposal: CallProposal,
    /// `false` when the decision had already been made.
    pub changed: bool,
    /// The work item an approval filed.
    pub filed: Option<WorkItem>,
    /// Whether the change called on the proposing agent.
    pub called: bool,
}

fn screenshots_from(stored: &str) -> Vec<String> {
    // Only this module writes the column, as a JSON list of IDs.
    serde_json::from_str(stored).unwrap_or_default()
}

fn screenshots_json(screenshots: &[String]) -> BridgeResult<String> {
    serde_json::to_string(screenshots)
        .map_err(|err| BridgeError::Storage(format!("encode screenshots: {err}")))
}

fn row_to_proposal(row: &Row<'_>) -> rusqlite::Result<CallProposal> {
    let kind: String = row.get(3)?;
    let proposed_by_kind: String = row.get(7)?;
    let state: String = row.get(9)?;
    Ok(CallProposal {
        id: row.get(0)?,
        call_id: row.get(1)?,
        project_slug: row.get(2)?,
        kind: if kind == ProposalKind::Bug.as_str() {
            ProposalKind::Bug
        } else {
            ProposalKind::Task
        },
        title: row.get(4)?,
        description: row.get(5)?,
        proposed_by: row.get(6)?,
        proposed_by_kind: if proposed_by_kind == ParticipantKind::Agent.as_str() {
            ParticipantKind::Agent
        } else {
            ParticipantKind::Human
        },
        version: row.get(8)?,
        state: [
            ProposalState::Proposed,
            ProposalState::Revising,
            ProposalState::Approved,
        ]
        .into_iter()
        .find(|known| known.as_str() == state)
        .unwrap_or(ProposalState::Denied),
        feedback: row.get(10)?,
        feedback_by: row.get(11)?,
        item_id: row.get(12)?,
        decided_by: row.get(13)?,
        created_at: row.get(14)?,
        updated_at: row.get(15)?,
        screenshots: screenshots_from(&row.get::<_, String>(16)?),
    })
}

fn require_proposal(conn: &Connection, call_id: &str, id: &str) -> BridgeResult<CallProposal> {
    conn.query_row(
        &format!(
            "SELECT {PROPOSAL_COLUMNS} FROM call_proposals p JOIN calls c ON c.id = p.call_id \
             WHERE p.call_id = ?1 AND p.id = ?2"
        ),
        params![call_id, id],
        row_to_proposal,
    )
    .optional()
    .map_err(|err| map_sqlite_err("read proposal", &err))?
    .ok_or_else(|| BridgeError::NotFound(format!("proposal '{id}'")))
}

/// A call's proposals in the order they were made.
pub(crate) fn list_proposals(conn: &Connection, call_id: &str) -> BridgeResult<Vec<CallProposal>> {
    let call = require_call(conn, call_id)?;
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {PROPOSAL_COLUMNS} FROM call_proposals p JOIN calls c ON c.id = p.call_id \
             WHERE p.call_id = ?1 ORDER BY p.seq"
        ))
        .map_err(|err| map_sqlite_err("prepare proposals", &err))?;
    stmt.query_map(params![call.id], row_to_proposal)
        .and_then(Iterator::collect)
        .map_err(|err| map_sqlite_err("list proposals", &err))
}

/// `value` trimmed, within `most` characters and masked.
pub(crate) fn text(field: &str, value: &str, most: usize) -> BridgeResult<String> {
    let value = value.trim();
    if value.chars().count() > most {
        return Err(BridgeError::InvalidInput(format!(
            "{field} exceeds {most} characters"
        )));
    }
    Ok(redact_secrets(value))
}

pub(crate) fn title_text(value: &str) -> BridgeResult<String> {
    text(
        "title",
        require_non_empty("title", value)?,
        MAX_PROPOSAL_TITLE_CHARS,
    )
}

/// The handle as the call records it, for someone in it now as `kind`.
fn present<'a>(call: &'a Call, handle: &str, kind: ParticipantKind) -> Option<&'a str> {
    call.participants
        .iter()
        .find(|p| p.kind == kind && p.left_at.is_none() && p.handle.eq_ignore_ascii_case(handle))
        .map(|p| p.handle.as_str())
}

/// Refuses `agent` a title that is already open. It is told to revise only a proposal of its own,
/// since nobody else may.
fn refuse_repeat(open: &[CallProposal], title: &str, agent: &str) -> BridgeResult<()> {
    let title = title.to_lowercase();
    let mut same = open
        .iter()
        .filter(|proposal| proposal.title.to_lowercase() == title);
    let own = |proposal: &&CallProposal| {
        proposal.proposed_by_kind == ParticipantKind::Agent
            && proposal.proposed_by.eq_ignore_ascii_case(agent)
    };
    if let Some(mine) = same.clone().find(own) {
        return Err(BridgeError::Conflict(format!(
            "proposal '{}' (version {}) already has this title: revise it instead",
            mine.id, mine.version
        )));
    }
    match same.next() {
        Some(theirs) => Err(BridgeError::Conflict(format!(
            "this title is already proposed, as proposal '{}'",
            theirs.id
        ))),
        None => Ok(()),
    }
}

/// Saves a proposal whose text and screenshots have been checked.
pub(crate) fn insert_proposal(
    conn: &Connection,
    call_id: &str,
    new: &NewProposal,
) -> BridgeResult<CallProposal> {
    let id = Uuid::new_v4().to_string();
    let now = now_rfc3339();
    conn.execute(
        "INSERT INTO call_proposals \
         (id, call_id, kind, title, description, proposed_by, proposed_by_kind, state, \
          created_at, updated_at, screenshots_json) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, ?10)",
        params![
            id,
            call_id,
            new.kind.as_str(),
            new.title,
            new.description,
            new.proposed_by,
            new.proposed_by_kind.as_str(),
            ProposalState::Proposed.as_str(),
            now,
            screenshots_json(&new.screenshots)?,
        ],
    )
    .map_err(|err| map_sqlite_err("insert proposal", &err))?;
    require_proposal(conn, call_id, &id)
}

/// Adds a proposal from someone in a running call.
pub(crate) fn add_proposal(
    conn: &mut Connection,
    call_id: &str,
    new: &NewProposal,
) -> BridgeResult<CallProposal> {
    let title = title_text(&new.title)?;
    let description = text(
        "description",
        &new.description,
        MAX_PROPOSAL_DESCRIPTION_CHARS,
    )?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin proposal", &err))?;
    let call = require_active_call(&tx, call_id)?;
    let screenshots = shared_screenshots(&tx, &call.id, &new.screenshots)?;
    let proposer = present(&call, &new.proposed_by, new.proposed_by_kind)
        .ok_or_else(|| BridgeError::Conflict("join the call before proposing in it".to_string()))?;
    let open: Vec<CallProposal> = list_proposals(&tx, &call.id)?
        .into_iter()
        .filter(|proposal| proposal.state.is_open())
        .collect();
    // An agent that says the same thing twice, or retries a post, is refused.
    if new.proposed_by_kind == ParticipantKind::Agent {
        refuse_repeat(&open, &title, proposer)?;
    }
    if open.len() >= MAX_OPEN_PROPOSALS {
        return Err(BridgeError::Conflict(format!(
            "this call already has {MAX_OPEN_PROPOSALS} undecided proposals"
        )));
    }
    let proposal = insert_proposal(
        &tx,
        &call.id,
        &NewProposal {
            kind: new.kind,
            title,
            description,
            screenshots,
            proposed_by: proposer.to_string(),
            proposed_by_kind: new.proposed_by_kind,
        },
    )?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit proposal", &err))?;
    Ok(proposal)
}

/// Puts new content on a proposal, which is then waiting for a decision again.
fn rewrite(
    proposal: &mut CallProposal,
    kind: Option<ProposalKind>,
    title: Option<&str>,
    description: Option<&str>,
) -> BridgeResult<()> {
    if kind.is_none() && title.is_none() && description.is_none() {
        return Err(BridgeError::InvalidInput(
            "give a kind, title or description to change".to_string(),
        ));
    }
    if let Some(kind) = kind {
        proposal.kind = kind;
    }
    if let Some(title) = title {
        proposal.title = title_text(title)?;
    }
    if let Some(description) = description {
        proposal.description = text("description", description, MAX_PROPOSAL_DESCRIPTION_CHARS)?;
    }
    proposal.state = ProposalState::Proposed;
    proposal.feedback = None;
    proposal.feedback_by = None;
    Ok(())
}

/// Asks the agent that proposed it, which has to be in the call, for changes.
fn ask(proposal: &mut CallProposal, call: &Call, feedback: &str, actor: &str) -> BridgeResult<()> {
    if proposal.proposed_by_kind != ParticipantKind::Agent
        || !call.has_present(&proposal.proposed_by, ParticipantKind::Agent)
    {
        return Err(BridgeError::Conflict(
            "no agent in the call can revise this proposal: edit it instead".to_string(),
        ));
    }
    proposal.feedback = Some(text(
        "feedback",
        require_non_empty("feedback", feedback)?,
        MAX_PROPOSAL_FEEDBACK_CHARS,
    )?);
    proposal.feedback_by = Some(actor.to_string());
    proposal.state = ProposalState::Revising;
    Ok(())
}

fn save(conn: &Connection, proposal: &CallProposal) -> BridgeResult<()> {
    conn.execute(
        "UPDATE call_proposals SET kind = ?2, title = ?3, description = ?4, version = ?5, \
         state = ?6, feedback = ?7, feedback_by = ?8, item_id = ?9, decided_by = ?10, \
         updated_at = ?11, screenshots_json = ?12 WHERE id = ?1",
        params![
            proposal.id,
            proposal.kind.as_str(),
            proposal.title,
            proposal.description,
            proposal.version,
            proposal.state.as_str(),
            proposal.feedback,
            proposal.feedback_by,
            proposal.item_id,
            proposal.decided_by,
            proposal.updated_at,
            screenshots_json(&proposal.screenshots)?,
        ],
    )
    .map_err(|err| map_sqlite_err("update proposal", &err))?;
    Ok(())
}

/// Files the work item of an approved proposal. It is backlog, so it starts no agent.
fn file_item(
    conn: &Connection,
    proposal: &CallProposal,
    approved_by: &str,
) -> BridgeResult<WorkItem> {
    let provenance = format!(
        "Proposed by {} in voice call {}, approved by {approved_by}.",
        proposal.proposed_by, proposal.call_id
    );
    let mut description = if proposal.description.is_empty() {
        provenance
    } else {
        format!("{}\n\n{provenance}", proposal.description)
    };
    for id in &proposal.screenshots {
        description.push_str("\n\n![screenshot](/api/attachments/");
        description.push_str(id);
        description.push(')');
    }
    items::insert_item(
        conn,
        CreateItem {
            project_slug: proposal.project_slug.clone(),
            external_id: None,
            title: proposal.title.clone(),
            kind: match proposal.kind {
                ProposalKind::Task => ItemKind::Task,
                ProposalKind::Bug => ItemKind::Bug,
            },
            status: Some(ItemStatus::Backlog),
            priority: Priority::default(),
            description,
            author_id: approved_by.to_string(),
            author_model: None,
            pr_number: None,
            pr_url: None,
            branch: None,
            head_sha: None,
            checks_status: None,
            is_draft: false,
            is_fork: false,
            parent_id: None,
            blocked_by: Vec::new(),
            acceptance_criteria: Vec::new(),
            external_readonly: false,
            needs_human: false,
            milestone_id: None,
            from_github_sync: false,
            allow_checks_event: false,
        },
    )
}

/// Agents are told what a proposal and its feedback say, so a member has to be in a running call
/// to write either. Being in it returns its agents to reading.
fn require_member_present(
    conn: &Connection,
    call: &Call,
    actor: &str,
    change: &ProposalChange,
) -> BridgeResult<()> {
    let writes = matches!(
        change,
        ProposalChange::Edit { .. } | ProposalChange::Feedback { .. }
    );
    if writes
        && call.is_active()
        && present(call, actor, ParticipantKind::Human).is_none()
        && origin::member_of(conn, actor)?.is_some()
    {
        return Err(BridgeError::Conflict(
            "join the call before changing a proposal in it".to_string(),
        ));
    }
    Ok(())
}

/// Changes or decides a proposal as of `version`, the one the caller saw.
pub(crate) fn change_proposal(
    conn: &mut Connection,
    call_id: &str,
    proposal_id: &str,
    version: i64,
    actor: &str,
    change: ProposalChange,
) -> BridgeResult<Outcome> {
    let actor = require_non_empty("actor", actor)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_err("begin proposal change", &err))?;
    let call = require_call(&tx, call_id)?;
    let mut proposal = require_proposal(&tx, &call.id, proposal_id)?;
    // Only the agent that proposed it, while it is in the call, posts a new version.
    if let ProposalChange::Revise { agent_id, .. } = &change
        && (proposal.proposed_by_kind != ParticipantKind::Agent
            || !proposal.proposed_by.eq_ignore_ascii_case(agent_id)
            || !call.has_present(agent_id, ParticipantKind::Agent))
    {
        return Err(BridgeError::Forbidden);
    }
    require_member_present(&tx, &call, actor, &change)?;
    // Deciding the same way again, such as a second tap, changes nothing.
    if matches!(
        (&change, proposal.state),
        (ProposalChange::Approve, ProposalState::Approved)
            | (ProposalChange::Deny, ProposalState::Denied)
    ) {
        return Ok(Outcome {
            proposal,
            changed: false,
            filed: None,
            called: false,
        });
    }
    if !proposal.state.is_open() {
        return Err(BridgeError::Conflict(format!(
            "this proposal was already {}",
            proposal.state.as_str()
        )));
    }
    if version != proposal.version {
        return Err(BridgeError::Conflict(format!(
            "this proposal has changed: it is now version {}",
            proposal.version
        )));
    }
    let mut filed = None;
    let mut called = false;
    match change {
        ProposalChange::Edit {
            kind,
            title,
            description,
            screenshots,
        } => {
            let content = kind.is_some() || title.is_some() || description.is_some();
            if let Some(wanted) = &screenshots {
                proposal.screenshots = shared_screenshots(&tx, &call.id, wanted)?;
            }
            // Attaching a screenshot alone leaves a request to the agent standing.
            if content || screenshots.is_none() {
                rewrite(
                    &mut proposal,
                    kind,
                    title.as_deref(),
                    description.as_deref(),
                )?;
            }
        }
        ProposalChange::Revise {
            kind,
            title,
            description,
            ..
        } => rewrite(
            &mut proposal,
            kind,
            title.as_deref(),
            description.as_deref(),
        )?,
        ProposalChange::Feedback { feedback } => {
            ask(&mut proposal, &call, &feedback, actor)?;
            floor::feedback_asked(&tx, &call, &proposal.proposed_by)?;
            called = true;
        }
        ProposalChange::Approve => {
            let item = file_item(&tx, &proposal, actor)?;
            proposal.item_id = Some(item.id.clone());
            proposal.state = ProposalState::Approved;
            proposal.decided_by = Some(actor.to_string());
            filed = Some(item);
        }
        ProposalChange::Deny => {
            proposal.state = ProposalState::Denied;
            proposal.decided_by = Some(actor.to_string());
        }
    }
    proposal.version += 1;
    proposal.updated_at = now_rfc3339();
    save(&tx, &proposal)?;
    tx.commit()
        .map_err(|err| map_sqlite_err("commit proposal change", &err))?;
    Ok(Outcome {
        proposal,
        changed: true,
        filed,
        called,
    })
}
