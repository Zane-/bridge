//! Screenshots shared in a call, and the summary an agent writes once it ends.

use serde::{Deserialize, Serialize};

use crate::runs::UsdCost;
use crate::voice::ProposalKind;

/// Most screenshots shared in one call.
pub const MAX_CALL_SCREENSHOTS: usize = 30;

/// Most screenshots attached to one proposal.
pub const MAX_PROPOSAL_SCREENSHOTS: usize = 8;

/// What a screenshot's transcript line says when it is shared without a caption.
pub const SCREENSHOT_LINE: &str = "Shared a screenshot";

/// Longest after-call summary, in characters.
pub const MAX_CALL_SUMMARY_CHARS: usize = 8_000;

/// Most missed tasks a summary proposes.
pub const MAX_SUMMARY_PROPOSALS: usize = 10;

/// How long after a call ends an agent may start writing its summary.
pub const SUMMARY_WINDOW_SECS: i64 = 900;

/// How long one agent holds the job of writing a summary before another may take it.
pub const SUMMARY_CLAIM_SECS: i64 = 300;

/// What was discussed and decided in a call, written by an agent that was in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallSummary {
    /// The summary, with credentials masked.
    pub text: String,
    /// Agent that wrote it.
    pub author: String,
    /// RFC 3339 time it was written.
    pub created_at: String,
}

/// A task or bug nobody proposed during the call, put forward with its summary.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SummaryProposal {
    /// Task or bug.
    pub kind: ProposalKind,
    /// Title.
    pub title: String,
    /// Description.
    #[serde(default)]
    pub description: String,
    /// Screenshots shared in the call that belong to it, by attachment ID.
    #[serde(default)]
    pub screenshots: Vec<String>,
}

/// A summary handed in by the agent that claimed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCallSummary {
    /// The summary.
    pub text: String,
    /// What was missed during the call. A title already proposed in it is left out.
    pub proposals: Vec<SummaryProposal>,
    /// CLI session that wrote it.
    pub session_id: String,
    /// What that session cost, when the CLI reports it.
    pub session_cost_usd: Option<UsdCost>,
}
