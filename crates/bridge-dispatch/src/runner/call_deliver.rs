//! Gives the hub what an agent wrote in a call: a draft to hold, or a reply it was called on for,
//! and then whatever proposals came with a reply the hub took.
//!
//! The turn is already paid for, so a hub that fails to take the reply is sent the same one again,
//! and never asked to have it written a second time.

use std::time::Duration;

use anyhow::Result;
use bridge_core::{CallHand, HandState, MAX_CALL_LINE_CHARS};
use tracing::{debug, warn};

use super::calls::{CallHost, Seat};
use crate::call_output::{ProposalAction, extract_proposals, parse_draft, sanitize_for_speech};
use crate::hub_client::is_refusal;

/// Times a reply is sent before it is given up.
const SEND_ATTEMPTS: u32 = 3;
/// Wait before sending again, multiplied by the attempts so far.
const SEND_RETRY: Duration = Duration::from_secs(1);

/// What one turn wrote, as it goes to the hub.
#[derive(Debug)]
struct Reply {
    /// The one-line preview of a draft. `None` for a reply that was asked for.
    preview: Option<String>,
    /// Empty when the agent passed.
    spoken: String,
    /// Proposals to file once the hub has the reply.
    actions: Vec<ProposalAction>,
}

impl Reply {
    /// Reads what the agent wrote for this hand. A draft files nothing: nobody has called on the
    /// agent yet, and the hand may be dismissed or go stale without a word of it being heard.
    fn read(hand: &CallHand, written: &str) -> Self {
        let (words, actions) = extract_proposals(written);
        let drafting = hand.state == HandState::Drafting;
        let (preview, words) = if drafting {
            let (preview, words) = parse_draft(&words).unwrap_or_default();
            (Some(sanitize_for_speech(&preview)), words)
        } else {
            (None, words)
        };
        Self {
            preview,
            spoken: sanitize_for_speech(&words)
                .chars()
                .take(MAX_CALL_LINE_CHARS)
                .collect(),
            actions: if drafting { Vec::new() } else { actions },
        }
    }
}

impl CallHost {
    /// Sends a turn's reply to the hub, then files its proposals. A reply the hub does not take is
    /// given up: the hand is taken down, and its proposals are not filed.
    pub(super) async fn deliver(&self, seat: &Seat, hand: &CallHand, written: &str) {
        let (call_id, agent_id) = (&seat.place.call_id, &seat.place.agent_id);
        let reply = Reply::read(hand, written);
        for attempt in 1..=SEND_ATTEMPTS {
            match self.send(seat, &hand.request_id, &reply).await {
                Ok(()) => {
                    self.submit_proposals(seat, reply.actions).await;
                    return;
                }
                Err(err) => {
                    // Also how it ends when the hand is dismissed just as the reply is ready.
                    warn!(agent = %agent_id, call = %call_id, attempt, error = %err, "the hub did not take a reply");
                    if is_refusal(&err) || attempt == SEND_ATTEMPTS {
                        break;
                    }
                    tokio::time::sleep(SEND_RETRY.saturating_mul(attempt)).await;
                }
            }
        }
        self.pass(seat, &hand.request_id).await;
    }

    async fn send(&self, seat: &Seat, request_id: &str, reply: &Reply) -> Result<()> {
        let (call_id, client) = (&seat.place.call_id, &seat.agent.client);
        if reply.spoken.is_empty() {
            client.submit_call_hand(call_id, request_id, "", None).await
        } else if let Some(preview) = &reply.preview {
            client
                .submit_call_hand(call_id, request_id, preview, Some(&reply.spoken))
                .await
        } else {
            client.say_in_call(call_id, request_id, &reply.spoken).await
        }
    }

    /// Takes the agent's hand down without saying anything.
    pub(super) async fn pass(&self, seat: &Seat, request_id: &str) {
        if let Err(err) = seat
            .agent
            .client
            .submit_call_hand(&seat.place.call_id, request_id, "", None)
            .await
        {
            debug!(
                agent = %seat.place.agent_id,
                call = %seat.place.call_id,
                error = %err,
                "could not pass on a request"
            );
        }
    }

    async fn submit_proposals(&self, seat: &Seat, actions: Vec<ProposalAction>) {
        let (call_id, agent_id) = (&seat.place.call_id, &seat.place.agent_id);
        for action in actions {
            match action {
                ProposalAction::Propose {
                    kind,
                    title,
                    description,
                    screenshots,
                } => {
                    if let Err(err) = seat
                        .agent
                        .client
                        .propose_in_call(call_id, kind, &title, &description, &screenshots)
                        .await
                    {
                        warn!(agent = %agent_id, call = %call_id, error = %err, "could not submit call proposal");
                    }
                }
                ProposalAction::Revise {
                    proposal_id,
                    version,
                    kind,
                    title,
                    description,
                } => {
                    if let Err(err) = seat
                        .agent
                        .client
                        .revise_call_proposal(
                            call_id,
                            &proposal_id,
                            version,
                            kind,
                            title.as_deref(),
                            description.as_deref(),
                        )
                        .await
                    {
                        warn!(
                            agent = %agent_id,
                            call = %call_id,
                            proposal = %proposal_id,
                            version,
                            error = %err,
                            "could not revise call proposal"
                        );
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bridge_core::HandReason;

    #[test]
    fn a_draft_files_nothing_and_an_asked_for_reply_keeps_its_proposals() {
        let hand = |state| CallHand {
            agent_id: "builder".to_string(),
            state,
            reason: HandReason::Router,
            request_id: "r".to_string(),
            preview: None,
            ready: false,
            stale: false,
            requested_at: String::new(),
            raised_at: None,
            called_at: None,
        };
        let block = "<bridge-proposal>{\"action\":\"propose\",\"kind\":\"task\",\"title\":\"T\",\
                     \"description\":\"D\"}</bridge-proposal>";

        let draft = format!("PREVIEW: The disk\nThe runner is full.{block}");
        let draft = Reply::read(&hand(HandState::Drafting), &draft);
        assert_eq!(draft.preview.as_deref(), Some("The disk"));
        assert_eq!(draft.spoken, "The runner is full.");
        assert!(draft.actions.is_empty(), "{draft:?}");

        let answer = Reply::read(&hand(HandState::Called), &format!("Filed it.{block}"));
        assert_eq!(answer.preview, None);
        assert_eq!(answer.spoken, "Filed it.");
        assert_eq!(answer.actions.len(), 1);

        // A revision with nothing to say is still filed once the hub takes the pass.
        let silent = Reply::read(&hand(HandState::Called), block);
        assert_eq!(silent.spoken, "");
        assert_eq!(silent.actions.len(), 1);
    }
}
