//! Agents in voice calls: one isolated read-only session per invited agent, fed the transcript
//! and open proposals.
//!
//! The hub owns the floor. A session takes a turn when the hub shows a hand of its agent's that
//! wants one: a draft to prepare, or an answer because a person addressed it, called on it or asked
//! for changes to a proposal. Spoken text (stripped of code blocks, markdown, links, raw SHAs, and
//! proposal tags) goes to the hub, which decides when it is heard. A turn whose request the hub
//! withdraws is interrupted. Structured `<bridge-proposal>` blocks are submitted to the hub's
//! proposal endpoints using the agent's own token. Call sessions don't take the agent's turn slots,
//! so a call never waits behind worktree runs, while dispatch pause, usage limits, daily turn caps,
//! and the per-stay reply budget all apply.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use anyhow::Result;
use bridge_core::{
    Call, CallAgentState, CallHand, CallProposal, DispatchControl, HandReason, HandState,
    MAX_CALL_AGENT_REPLIES, MAX_CALL_LINE_CHARS, ParticipantKind, ProposalState, now_utc,
};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};
use uuid::Uuid;

use super::call_prompt::{Ask, Heard, call_system_prompt};
use super::usage_limit::UsageLimits;
use super::{
    AgentRuntimeHandle, RunnerConfigSnapshot, effective_agent_config, utc_day_start_rfc3339,
};
use crate::call_output::{ProposalAction, extract_proposals, parse_draft, sanitize_for_speech};
use crate::call_session::{CallReply, CallSessionConfig, ClaudeCallSession};
use crate::call_session_agy::AgyCallSession;
use crate::config::{DispatchConfig, DriverRuntime, EffectiveProjectPolicy};
use crate::driver::DriverError;
use crate::hub_client::{HubClient, is_refusal};

/// How often the dispatcher looks for calls its agents are in.
const LOOK: Duration = Duration::from_secs(2);
/// How often it looks while the hub has voice calls turned off.
const VOICE_OFF: Duration = Duration::from_secs(30);
/// How often a session reads the floor and what has been said.
const LISTEN: Duration = Duration::from_millis(500);
/// How often a call session refreshes its pause/limit state even when nobody names it.
const HOLD_CHECK: Duration = Duration::from_secs(3);
/// Base backoff before retrying a turn that failed.
const RETRY_BACKOFF: Duration = Duration::from_secs(2);
/// Longest an answer is waited for. Someone is waiting to hear it.
const TURN_TIMEOUT: Duration = Duration::from_mins(2);
/// Most replies one agent gives in one stay in a call.
const MAX_REPLIES: u32 = MAX_CALL_AGENT_REPLIES;
/// Turns in a row that may fail before a resumable conversation is given up for a new one, and
/// before a request is passed on.
const MAX_FAILURES: u32 = 2;

/// Keeps a dispatcher's agents in the calls they are invited to.
pub(super) struct CallHost {
    pub(super) snapshot: Arc<RwLock<Arc<RunnerConfigSnapshot>>>,
    pub(super) hub: HubClient,
    pub(super) usage_limits: UsageLimits,
}

/// One agent's place in one call. Being taken out and invited again is a new place.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Place {
    call_id: String,
    agent_id: String,
    joined_at: String,
}

/// What an agent's session is started with.
struct Seat {
    place: Place,
    project_slug: String,
    agent: Arc<AgentRuntimeHandle>,
    runtime: DriverRuntime,
    /// What people call the agent beyond its handle.
    names: Vec<String>,
    model: Option<String>,
    cwd: PathBuf,
    /// Replies already counted for this stay on the hub (kept across dispatcher restarts).
    replies_used: u32,
    /// Reply budget for this stay in the call.
    reply_budget: u32,
    /// Last availability state already stored on the hub for this stay.
    initial_state: Option<(CallAgentState, Option<String>)>,
}

/// A live CLI call session for either Claude Code or Antigravity (`agy acp`).
enum CallSession {
    Claude(ClaudeCallSession),
    Agy(AgyCallSession),
}

impl CallSession {
    async fn ask(
        &mut self,
        prompt: &str,
        timeout: Duration,
        interrupt: Option<watch::Receiver<bool>>,
    ) -> Result<CallReply, DriverError> {
        match self {
            Self::Claude(session) => session.ask(prompt, timeout, interrupt).await,
            Self::Agy(session) => session.ask(prompt, timeout, interrupt).await,
        }
    }
}

/// A session being run.
struct Attending {
    /// Dropping it ends the session.
    leave: watch::Sender<()>,
    task: JoinHandle<()>,
}

/// Ends sessions, and returns once their processes have been killed.
async fn end(sessions: BTreeMap<Place, Attending>) {
    // All are told to leave before any is waited for.
    let tasks: Vec<JoinHandle<()>> = sessions
        .into_values()
        .map(|Attending { leave, task }| {
            drop(leave);
            task
        })
        .collect();
    for task in tasks {
        if let Err(err) = task.await {
            warn!(error = %err, "voice call session ended badly");
        }
    }
}

impl CallHost {
    fn current(&self) -> Arc<RunnerConfigSnapshot> {
        self.snapshot
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Starts and ends sessions as agents join and leave calls, until `stop` says to.
    pub(super) async fn run(self, mut stop: watch::Receiver<bool>) {
        let host = Arc::new(self);
        let mut sessions: BTreeMap<Place, Attending> = BTreeMap::new();
        loop {
            // A hub that doesn't answer must not hold up a shutdown.
            let looked = tokio::select! {
                _ = stop.wait_for(|stop| *stop) => break,
                looked = host.seats() => looked,
            };
            let wait = match looked {
                Ok(Some(seats)) => {
                    let (kept, over): (BTreeMap<_, _>, BTreeMap<_, _>) =
                        std::mem::take(&mut sessions)
                            .into_iter()
                            .partition(|(place, _)| seats.iter().any(|seat| seat.place == *place));
                    sessions = kept;
                    // Before any new session, so an agent invited again never has two.
                    end(over).await;
                    for seat in seats {
                        // A session that gave up stays here, so it is not started over and over.
                        sessions
                            .entry(seat.place.clone())
                            .or_insert_with(|| Self::attend(&host, seat));
                    }
                    LOOK
                }
                Ok(None) => {
                    end(std::mem::take(&mut sessions)).await;
                    VOICE_OFF
                }
                Err(err) => {
                    debug!(error = %err, "could not look for voice calls");
                    LOOK
                }
            };
            tokio::select! {
                _ = stop.wait_for(|stop| *stop) => break,
                () = tokio::time::sleep(wait) => {}
            }
        }
        end(sessions).await;
    }

    fn attend(host: &Arc<Self>, seat: Seat) -> Attending {
        let (leave, mut left) = watch::channel(());
        let host = Arc::clone(host);
        let task = tokio::spawn(async move {
            info!(
                agent = %seat.place.agent_id,
                call = %seat.place.call_id,
                runtime = %seat.runtime,
                "joining voice call"
            );
            tokio::select! {
                // Only errs, once the sender is dropped.
                _ = left.changed() => {}
                () = host.converse(&seat) => {}
            }
            info!(agent = %seat.place.agent_id, call = %seat.place.call_id, "left voice call");
        });
        Attending { leave, task }
    }

    /// The places this dispatcher's agents hold in running calls, or `None` with voice turned off.
    async fn seats(&self) -> Result<Option<Vec<Seat>>> {
        if !self.hub.voice_enabled().await? {
            return Ok(None);
        }
        let snap = self.current();
        let mut calls: Vec<Call> = Vec::new();
        for (slug, project) in &snap.config.projects {
            if snap.config.enabled
                && project.enabled
                && let Some(call) = self.hub.active_call(slug).await?
            {
                calls.push(call);
            }
        }
        if calls.is_empty() {
            return Ok(Some(Vec::new()));
        }
        let settings = self.hub.get_dispatch_status(None).await?;
        let mut seats = Vec::new();
        for call in calls {
            let Some(project) = snap.config.projects.get(&call.project_slug) else {
                continue;
            };
            let policy = EffectiveProjectPolicy::resolve(
                project,
                &call.project_slug,
                &settings.project_settings,
            );
            let present = call
                .participants
                .iter()
                .filter(|p| p.kind == ParticipantKind::Agent && p.left_at.is_none());
            for participant in present {
                let Some(agent) = snap
                    .agents
                    .iter()
                    .find(|a| a.config.agent_id.eq_ignore_ascii_case(&participant.handle))
                else {
                    continue;
                };
                let config = effective_agent_config(&agent.config, &settings.agent_settings);
                if !matches!(config.runtime, DriverRuntime::Claude | DriverRuntime::Agy)
                    || !config.enabled
                    || !policy.enabled
                    || !policy.allows_agent(&config.agent_id)
                    || !config.allows_project(&call.project_slug)
                {
                    continue;
                }
                let reply_budget = participant
                    .reply_budget
                    .filter(|&b| b > 0)
                    .map_or(MAX_REPLIES, |b| b.min(MAX_REPLIES));
                let replies_used = participant.replies_used.unwrap_or(0);
                let initial_state = participant
                    .state
                    .map(|state| (state, participant.state_detail.clone()));
                seats.push(Seat {
                    place: Place {
                        call_id: call.id.clone(),
                        agent_id: participant.handle.clone(),
                        joined_at: participant.joined_at.clone(),
                    },
                    project_slug: call.project_slug.clone(),
                    agent: Arc::clone(agent),
                    runtime: config.runtime,
                    names: config.display_name.clone().into_iter().collect(),
                    model: config.model.clone(),
                    cwd: DispatchConfig::expand_tilde(&project.cwd),
                    replies_used,
                    reply_budget,
                    initial_state,
                });
            }
        }
        Ok(Some(seats))
    }

    async fn start_session(
        &self,
        seat: &Seat,
        session_id: &str,
        resume: bool,
    ) -> Result<CallSession> {
        let call_token = seat
            .agent
            .client
            .call_credential(&seat.place.call_id, &seat.names)
            .await?;
        let default_bin = match seat.runtime {
            DriverRuntime::Agy => "agy",
            _ => "claude",
        };
        let binary = seat
            .agent
            .config
            .binary
            .clone()
            .unwrap_or_else(|| PathBuf::from(default_bin));
        let cfg = CallSessionConfig {
            binary,
            cwd: seat.cwd.clone(),
            hub_url: self.hub.base_url().to_string(),
            call_token,
            session_id: session_id.to_string(),
            resume,
            model: seat.model.clone(),
        };
        Ok(match seat.runtime {
            DriverRuntime::Agy => CallSession::Agy(AgyCallSession::start(&cfg).await?),
            _ => CallSession::Claude(ClaudeCallSession::start(&cfg)?),
        })
    }

    /// Why the agent may not take a turn now, if it may not.
    async fn held(&self, seat: &Seat) -> Result<Option<(CallAgentState, &'static str)>> {
        let status = self.hub.get_dispatch_status(None).await?;
        let control: DispatchControl = status.control;
        if control.paused {
            return Ok(Some((CallAgentState::Paused, "dispatching is paused")));
        }
        let agent_id = &seat.agent.config.agent_id;
        let scope = format!("call:{}", seat.place.call_id);
        if self
            .usage_limits
            .holding(agent_id, &seat.project_slug, &scope, &control)
            .is_some()
        {
            return Ok(Some((
                CallAgentState::UsageLimit,
                "its usage limit is reached",
            )));
        }
        // Read each time, since the cap can be changed in the hub during a call.
        let cap = effective_agent_config(&seat.agent.config, &status.agent_settings).daily_turn_cap;
        if cap > 0 {
            let used = seat
                .agent
                .client
                .count_daily_runs(agent_id, &utc_day_start_rfc3339())
                .await?;
            if used >= cap {
                return Ok(Some((
                    CallAgentState::DailyCap,
                    "its daily turn cap is reached",
                )));
            }
        }
        Ok(None)
    }

    async fn report_state(
        &self,
        seat: &Seat,
        conversation: &mut Conversation,
        state: CallAgentState,
        detail: Option<&str>,
    ) {
        let detail_owned = detail.map(ToString::to_string);
        if conversation.reported_state == Some((state, detail_owned.clone())) {
            return;
        }
        if let Err(err) = seat
            .agent
            .client
            .set_call_agent_state(&seat.place.call_id, state, detail)
            .await
        {
            warn!(
                agent = %seat.place.agent_id,
                call = %seat.place.call_id,
                error = %err,
                "could not update call agent state"
            );
            return;
        }
        conversation.reported_state = Some((state, detail_owned));
    }

    async fn report_turn_budget(&self, seat: &Seat, conversation: &mut Conversation) {
        let detail = format!(
            "reply budget reached ({}/{})",
            conversation.replies, seat.reply_budget
        );
        self.report_state(
            seat,
            conversation,
            CallAgentState::TurnBudget,
            Some(&detail),
        )
        .await;
        info!(
            agent = %seat.place.agent_id,
            call = %seat.place.call_id,
            replies = conversation.replies,
            budget = seat.reply_budget,
            "the call's turn budget is spent"
        );
    }

    async fn refresh_hold_state(
        &self,
        seat: &Seat,
        conversation: &mut Conversation,
        held_now: &mut bool,
    ) {
        match self.held(seat).await {
            Ok(None) => {
                *held_now = false;
                self.report_state(seat, conversation, CallAgentState::Active, None)
                    .await;
            }
            Ok(Some((state, why))) => {
                *held_now = true;
                self.report_state(seat, conversation, state, Some(why))
                    .await;
            }
            Err(err) => {
                debug!(
                    agent = %seat.place.agent_id,
                    call = %seat.place.call_id,
                    error = %err,
                    "could not check call hold state"
                );
            }
        }
    }

    /// Follows the floor, the transcript and open proposals, taking a turn whenever the agent's
    /// hand wants one. Returns only to give up, or once the agent has spent its reply budget for
    /// this stay.
    async fn converse(&self, seat: &Seat) {
        let (call_id, agent_id) = (&seat.place.call_id, &seat.place.agent_id);
        let mut conversation = Conversation::new(seat.replies_used, seat.initial_state.clone());
        if conversation.replies >= seat.reply_budget {
            self.report_turn_budget(seat, &mut conversation).await;
            return;
        }
        // Started now, so that the first answer does not wait for it.
        match self.start_session(seat, &conversation.id, false).await {
            Ok(session) => conversation.session = Some(session),
            Err(err) if is_refusal(&err) => {
                warn!(agent = %agent_id, call = %call_id, error = %err, "the hub refused a call session");
                return;
            }
            Err(err) => {
                warn!(agent = %agent_id, call = %call_id, error = %err, "could not start a call session yet");
            }
        }
        let mut heard = Heard::default();
        let mut proposals: Vec<CallProposal> = Vec::new();
        let mut retry: Option<Retry> = None;
        let mut held_now = false;
        let mut next_hold_check = Instant::now();
        loop {
            let now = Instant::now();
            if now >= next_hold_check {
                next_hold_check = now + HOLD_CHECK;
                self.refresh_hold_state(seat, &mut conversation, &mut held_now)
                    .await;
            }
            // The hand is read first: the line that raised it and the feedback behind it are then
            // in what is read after it.
            let hand = self.hand(seat).await;
            match self.hub.call_transcript(call_id, heard.after).await {
                // The transcript comes in pages. Nothing is answered before the last of them, so
                // that the answer has heard all of it.
                Ok(lines) => {
                    if heard.take(lines) {
                        continue;
                    }
                }
                Err(err) => {
                    debug!(call = %call_id, error = %err, "could not read the call transcript");
                }
            }
            match self.hub.call_proposals(call_id).await {
                Ok(fetched) => proposals = fetched,
                Err(err) => {
                    debug!(call = %call_id, error = %err, "could not read call proposals");
                }
            }
            let wanted = hand.filter(|hand| {
                heard.caught_up
                    && wants_turn(hand)
                    // Feedback waits for as long as its agent is held.
                    && !(held_now && hand.reason == HandReason::Feedback)
                    && retry.as_ref().is_none_or(|r| r.ready(&hand.request_id, Instant::now()))
            });
            if let Some(hand) = wanted {
                // Feedback already dealt with, or on a proposal since decided, needs no turn.
                if hand.reason == HandReason::Feedback && !owes_revision(&proposals, agent_id) {
                    self.pass(seat, &hand.request_id).await;
                } else {
                    let open: Vec<&CallProposal> =
                        proposals.iter().filter(|p| p.state.is_open()).collect();
                    let outcome = self
                        .take_turn(seat, &mut conversation, &mut heard, &open, &hand)
                        .await;
                    held_now = outcome == TurnOutcome::Held;
                    next_hold_check = Instant::now() + HOLD_CHECK;
                    match outcome {
                        TurnOutcome::Delivered => retry = None,
                        // A person sees why on the agent, so its hand does not stay up.
                        TurnOutcome::Held if hand.reason != HandReason::Feedback => {
                            self.pass(seat, &hand.request_id).await;
                        }
                        TurnOutcome::Held => {}
                        TurnOutcome::Failed => {
                            if Retry::record(&mut retry, &hand.request_id, Instant::now()) {
                                warn!(
                                    agent = %agent_id,
                                    call = %call_id,
                                    "giving up on a call turn after repeated failures"
                                );
                                self.pass(seat, &hand.request_id).await;
                            }
                        }
                    }
                }
                if conversation.replies >= seat.reply_budget {
                    self.report_turn_budget(seat, &mut conversation).await;
                    return;
                }
            }
            tokio::time::sleep(LISTEN).await;
        }
    }

    /// The agent's hand in the call, as the hub has it now.
    async fn hand(&self, seat: &Seat) -> Option<CallHand> {
        match self.hub.get_call(&seat.place.call_id).await {
            Ok(call) => call
                .hands
                .into_iter()
                .find(|h| h.agent_id.eq_ignore_ascii_case(&seat.place.agent_id)),
            Err(err) => {
                debug!(call = %seat.place.call_id, error = %err, "could not read the call's floor");
                None
            }
        }
    }

    /// Interrupts a turn once the hub no longer asks for it: its hand was dismissed, or the agent
    /// was asked something newer. Never returns.
    async fn watch_request(
        &self,
        seat: &Seat,
        request_id: &str,
        stop: watch::Sender<bool>,
    ) -> Infallible {
        loop {
            tokio::time::sleep(LISTEN).await;
            // A hub that can't be read says nothing about the request.
            let Ok(call) = self.hub.get_call(&seat.place.call_id).await else {
                continue;
            };
            if !call.hands.iter().any(|h| h.request_id == request_id) {
                break;
            }
        }
        stop.send_replace(true);
        std::future::pending().await
    }

    /// Takes the agent's hand down without saying anything.
    async fn pass(&self, seat: &Seat, request_id: &str) {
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

    /// Takes one turn for a hand, submits any proposals/revisions, hands the cleaned reply to the
    /// hub, and then records usage so the final reply in the budget is accepted before the hub
    /// marks it spent.
    async fn take_turn(
        &self,
        seat: &Seat,
        conversation: &mut Conversation,
        heard: &mut Heard,
        open_proposals: &[&CallProposal],
        hand: &CallHand,
    ) -> TurnOutcome {
        let (call_id, agent_id) = (&seat.place.call_id, &seat.place.agent_id);
        match self.held(seat).await {
            Ok(None) => {}
            Ok(Some((state, why))) => {
                info!(agent = %agent_id, call = %call_id, why, "not answering");
                self.report_state(seat, conversation, state, Some(why))
                    .await;
                return TurnOutcome::Held;
            }
            Err(err) => {
                warn!(agent = %agent_id, error = %err, "not answering: could not check the limits");
                return TurnOutcome::Held;
            }
        }
        let resume = conversation.has_history && seat.runtime == DriverRuntime::Claude;
        let mut live = match conversation.session.take() {
            Some(live) => live,
            None => match self.start_session(seat, &conversation.id, resume).await {
                Ok(live) => live,
                Err(err) => {
                    warn!(agent = %agent_id, call = %call_id, error = %err, "could not start a call session");
                    return TurnOutcome::Failed;
                }
            },
        };
        let ask = Ask::of(hand);
        let mut prompt = if conversation.has_history {
            String::new()
        } else {
            call_system_prompt(&seat.place.agent_id, &seat.project_slug, seat.runtime)
        };
        prompt.push_str(&heard.prompt(agent_id, conversation.has_history, open_proposals, ask));
        let (stop, stopped) = watch::channel(false);
        let answered = tokio::select! {
            answered = live.ask(&prompt, TURN_TIMEOUT, Some(stopped)) => answered,
            never = self.watch_request(seat, &hand.request_id, stop) => match never {},
        };
        match answered {
            Ok(reply) => {
                let session_id = conversation.id.clone();
                conversation.answered(live);
                heard.lines.clear();
                if conversation.replies < seat.reply_budget {
                    self.report_state(seat, conversation, CallAgentState::Active, None)
                        .await;
                }
                // What it had written when it was stopped is not said or filed.
                if !reply.interrupted {
                    self.deliver(seat, hand, &reply.text).await;
                }
                info!(
                    agent = %agent_id,
                    call = %call_id,
                    session_cost_usd = reply.session_cost_usd,
                    replies = conversation.replies,
                    interrupted = reply.interrupted,
                    "took a turn in voice call"
                );
                // After delivering, so the Nth reply isn't rejected by `used >= budget`.
                if let Err(err) = seat
                    .agent
                    .client
                    .record_call_agent_usage(
                        call_id,
                        &session_id,
                        reply.session_cost_usd,
                        conversation.replies,
                        seat.reply_budget,
                    )
                    .await
                {
                    warn!(agent = %agent_id, call = %call_id, error = %err, "could not record call usage");
                }
                TurnOutcome::Delivered
            }
            Err(DriverError::UsageLimited(limit)) => {
                warn!(agent = %agent_id, call = %call_id, %limit, "call turn refused over a usage limit");
                self.usage_limits.refused(
                    &seat.agent.config.agent_id,
                    &seat.project_slug,
                    &format!("call:{call_id}"),
                    limit,
                    now_utc(),
                );
                self.report_state(
                    seat,
                    conversation,
                    CallAgentState::UsageLimit,
                    Some("its usage limit is reached"),
                )
                .await;
                TurnOutcome::Held
            }
            Err(err) => {
                warn!(agent = %agent_id, call = %call_id, error = %err, "call turn failed");
                conversation.failed(seat.runtime);
                TurnOutcome::Failed
            }
        }
    }

    /// Gives the hub what an agent wrote: a draft to hold, or a reply it was called on for.
    async fn deliver(&self, seat: &Seat, hand: &CallHand, reply: &str) {
        let (call_id, agent_id) = (&seat.place.call_id, &seat.place.agent_id);
        let (raw_spoken, actions) = extract_proposals(reply);
        let drafting = hand.state == HandState::Drafting;
        let (preview, raw_spoken) = if drafting {
            parse_draft(&raw_spoken).unwrap_or_default()
        } else {
            (String::new(), raw_spoken)
        };
        let spoken: String = sanitize_for_speech(&raw_spoken)
            .chars()
            .take(MAX_CALL_LINE_CHARS)
            .collect();
        // A draft that was passed on files nothing.
        if !(drafting && spoken.is_empty()) {
            self.submit_proposals(seat, actions).await;
        }
        let client = &seat.agent.client;
        let delivered = if spoken.is_empty() {
            client
                .submit_call_hand(call_id, &hand.request_id, "", None)
                .await
        } else if drafting {
            let preview = sanitize_for_speech(&preview);
            client
                .submit_call_hand(call_id, &hand.request_id, &preview, Some(&spoken))
                .await
        } else {
            client
                .say_in_call(call_id, &hand.request_id, &spoken)
                .await
        };
        if let Err(err) = delivered {
            // Also how it ends when the hand is dismissed just as the reply is ready.
            warn!(agent = %agent_id, call = %call_id, error = %err, "the hub did not take a reply");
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
                } => {
                    if let Err(err) = seat
                        .agent
                        .client
                        .propose_in_call(call_id, kind, &title, &description)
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

/// Whether the hub is waiting on the agent's runner for this hand.
fn wants_turn(hand: &CallHand) -> bool {
    matches!(hand.state, HandState::Drafting | HandState::Called) && !hand.ready
}

/// Whether a person is waiting for changes to one of the agent's proposals.
fn owes_revision(proposals: &[CallProposal], agent_id: &str) -> bool {
    proposals.iter().any(|p| {
        p.state == ProposalState::Revising
            && p.proposed_by_kind == ParticipantKind::Agent
            && p.proposed_by.eq_ignore_ascii_case(agent_id)
    })
}

/// Outcome of one attempted call turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TurnOutcome {
    /// Completed and handled spoken text and proposals.
    Delivered,
    /// Temporarily held by pause, usage limit, daily cap, or a failed limit check.
    Held,
    /// Failed to start or complete the turn.
    Failed,
}

/// The failures of the turn for one request.
#[derive(Debug)]
struct Retry {
    request_id: String,
    failures: u32,
    next_try: Instant,
}

impl Retry {
    fn ready(&self, request_id: &str, now: Instant) -> bool {
        self.request_id != request_id || now >= self.next_try
    }

    /// Notes a failed turn. Returns whether to give the request up.
    fn record(retry: &mut Option<Self>, request_id: &str, now: Instant) -> bool {
        let failures = retry
            .as_ref()
            .filter(|r| r.request_id == request_id)
            .map_or(1, |r| r.failures + 1);
        *retry = Some(Self {
            request_id: request_id.to_string(),
            failures,
            next_try: now + RETRY_BACKOFF.saturating_mul(failures),
        });
        failures >= MAX_FAILURES
    }
}

/// An agent's CLI conversation over one stay in a call.
struct Conversation {
    id: String,
    /// The process, unless it has yet to start or a turn ended it.
    session: Option<CallSession>,
    /// Whether the live conversation already holds prior turns.
    has_history: bool,
    replies: u32,
    /// Turns that failed since the last answer.
    failures: u32,
    /// Last availability state pushed to the hub, to avoid redundant writes.
    reported_state: Option<(CallAgentState, Option<String>)>,
}

impl Conversation {
    fn new(replies: u32, reported_state: Option<(CallAgentState, Option<String>)>) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            session: None,
            has_history: false,
            replies,
            failures: 0,
            reported_state,
        }
    }

    fn answered(&mut self, session: CallSession) {
        self.session = Some(session);
        self.has_history = true;
        self.replies += 1;
        self.failures = 0;
    }

    /// Resumes a failed Claude conversation once, or starts fresh on repeated failures (and always
    /// starts fresh for ACP sessions that have no `--resume` flag).
    fn failed(&mut self, runtime: DriverRuntime) {
        self.failures += 1;
        if runtime != DriverRuntime::Claude || self.failures >= MAX_FAILURES {
            self.id = Uuid::new_v4().to_string();
            self.has_history = false;
            self.failures = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_agents_own_proposals_under_revision_owe_one() {
        let sample = |id: &str, by: &str, state: ProposalState, version: i64| CallProposal {
            id: id.to_string(),
            call_id: "c1".to_string(),
            project_slug: "alpha".to_string(),
            kind: bridge_core::ProposalKind::Task,
            title: "T".to_string(),
            description: String::new(),
            proposed_by: by.to_string(),
            proposed_by_kind: ParticipantKind::Agent,
            version,
            state,
            feedback: Some("tighten scope".to_string()),
            feedback_by: Some("owner".to_string()),
            item_id: None,
            decided_by: None,
            created_at: String::new(),
            updated_at: String::new(),
        };
        let mine = sample("p1", "builder-mac", ProposalState::Revising, 2);
        let others = [
            sample("p2", "other-agent", ProposalState::Revising, 2),
            sample("p3", "builder-mac", ProposalState::Proposed, 1),
        ];
        assert!(!owes_revision(&others, "builder-mac"));
        assert!(owes_revision(&[mine], "Builder-Mac"));
    }

    #[test]
    fn a_failed_turn_backs_off_and_is_given_up_unless_a_newer_request_comes() {
        let mut retry = None;
        let start = Instant::now();
        assert!(!Retry::record(&mut retry, "r1", start));
        let ready = |retry: &Option<Retry>, id: &str, at: Instant| {
            retry.as_ref().is_none_or(|r| r.ready(id, at))
        };
        assert!(!ready(&retry, "r1", start + Duration::from_millis(500)));
        assert!(ready(&retry, "r1", start + RETRY_BACKOFF));
        assert!(ready(&retry, "r2", start));
        assert!(Retry::record(&mut retry, "r1", start + RETRY_BACKOFF));
        assert!(!Retry::record(&mut retry, "r2", start));
    }

    #[tokio::test]
    async fn ending_sessions_waits_for_them_to_finish() {
        let (leave, mut left) = watch::channel(());
        let (finished, is_finished) = watch::channel(false);
        let task = tokio::spawn(async move {
            let _ = left.changed().await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            let _ = finished.send(true);
        });
        let place = Place {
            call_id: "c".to_string(),
            agent_id: "opus-mac".to_string(),
            joined_at: String::new(),
        };
        end(BTreeMap::from([(place, Attending { leave, task })])).await;
        assert!(*is_finished.borrow());
    }

    #[tokio::test]
    async fn a_hub_that_does_not_answer_does_not_hold_up_a_shutdown() -> Result<()> {
        // Takes a connection and never says anything on it.
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let host = CallHost {
            snapshot: Arc::new(RwLock::new(Arc::new(RunnerConfigSnapshot {
                config: DispatchConfig::default(),
                agents: Vec::new(),
            }))),
            hub: HubClient::new(format!("http://{}", silent.local_addr()?), "token")?,
            usage_limits: UsageLimits::default(),
        };
        let (stop, stopped) = watch::channel(false);
        let running = tokio::spawn(host.run(stopped));
        // Once connected, it is waiting for an answer.
        let _asked = silent.accept().await?;
        stop.send(true)?;
        tokio::time::timeout(Duration::from_secs(5), running).await??;
        Ok(())
    }
}
