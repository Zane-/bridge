//! Running a failed turn again: which failures are worth it, and when it is safe.

use std::io::ErrorKind;
use std::time::Duration;

use anyhow::Result;
use bridge_core::{DispatchRun, Message, RunEventData, RunEventInput, SENDTO_EXTERNAL_REF_PREFIX};
use tracing::{info, warn};

use super::{
    AgentRuntimeHandle, BOUNCE_CAP_REF, CapHold, DynamicPermit, PendingTrigger,
    effective_agent_config,
};
use crate::driver::DriverError;
use crate::hub_client::{HubClient, is_refusal};

/// How long to wait before each further attempt at a failed or timed-out turn. Its length is the
/// cap on retries.
pub(super) const DEFAULT_RETRY_DELAYS: [Duration; 2] =
    [Duration::from_secs(30), Duration::from_secs(120)];

/// Text a CLI prints when its credentials are missing, expired or refused, with `_` and `-` as
/// spaces. Keep in step with `SIGN_IN_MARKERS` in `bridge-server`'s health watchdog, which
/// alerts on the failures this leaves alone.
const SIGN_IN_MARKERS: &[&str] = &[
    "please run /login",
    "not logged in",
    "not signed in",
    "please sign in",
    "sign in required",
    "login required",
    "authentication error",
    "authentication failed",
    "authentication required",
    "unauthenticated",
    "not authenticated",
    "reauthenticate",
    "re authenticate",
    "api error: 401",
    "401 unauthorized",
    "http 401",
    "status 401",
    "invalid api key",
    "invalid x api key",
    "invalid grant",
    "token expired",
    "token has expired",
    "token revoked",
    "token has been revoked",
    "session expired",
    "session has expired",
    "credentials expired",
    "credentials have expired",
];

/// Whether running the turn again could go better. A refused sign-in, a missing CLI or a turn the
/// configuration rules out fails the same way until somebody fixes it.
pub(super) fn is_retryable(err: &DriverError) -> bool {
    match err {
        DriverError::TimedOut { .. } => true,
        DriverError::Precondition(_) | DriverError::Cancelled | DriverError::UsageLimited(_) => {
            false
        }
        DriverError::Io { source, .. } => !matches!(
            source.kind(),
            ErrorKind::NotFound | ErrorKind::PermissionDenied
        ),
        DriverError::NonZeroExit { stderr, .. } => {
            let text = stderr.to_ascii_lowercase().replace(['_', '-'], " ");
            // The sandbox refuses the same command every time.
            !text.contains("denied actions") && !SIGN_IN_MARKERS.iter().any(|m| text.contains(m))
        }
    }
}

/// Whether the CLI had no session to resume. A turn cut off as it started leaves the route with one
/// that was never created.
pub(super) fn session_missing(err: &DriverError) -> bool {
    matches!(err, DriverError::NonZeroExit { stderr, .. }
        if stderr.to_ascii_lowercase().contains("no conversation found"))
}

pub(super) enum RetryWait {
    /// Run the turn again, in this concurrency slot.
    Go(DynamicPermit),
    GiveUp,
    /// The dispatcher is shutting down.
    Draining,
    Cancelled,
    /// Something else ended the run, such as another dispatcher starting up.
    RunEnded,
}

/// How often a turn waiting to be retried looks at the hub again.
const RETRY_POLL: Duration = Duration::from_secs(5);
/// How often a turn that is due but still held says so on its run, so that it doesn't look stuck.
const STILL_WAITING_EVERY: Duration = Duration::from_secs(300);

/// Waits out `delay` and then for a concurrency slot, and decides whether the failed turn may run
/// again. It may not once the agent has posted, or the retry could post the same thing twice.
///
/// While the hub is down the turn keeps waiting: it could neither run nor be reported.
pub(super) async fn wait_to_retry(
    agent: &AgentRuntimeHandle,
    trigger: &PendingTrigger,
    run: &DispatchRun,
    worker_id: &str,
    delay: Duration,
    hold: &CapHold,
) -> RetryWait {
    let mut draining = hold.draining.clone();
    let due = tokio::time::Instant::now() + delay;
    let mut slot: Option<DynamicPermit> = None;
    let mut said_waiting = due;
    loop {
        if said_waiting.elapsed() >= STILL_WAITING_EVERY {
            let note = [RunEventInput {
                ts: None,
                data: RunEventData::Text {
                    text: "Still waiting to try again.".to_string(),
                },
            }];
            if agent.client.append_run_events(&run.id, &note).await.is_ok() {
                said_waiting = tokio::time::Instant::now();
            }
        }
        let left = due.saturating_duration_since(tokio::time::Instant::now());
        let mut pause = left.min(RETRY_POLL);
        let checked = tokio::select! {
            biased;
            _ = draining.wait_for(|draining| *draining) => return RetryWait::Draining,
            checked = check(agent, trigger, run, worker_id, left.is_zero()) => checked,
        };
        match checked {
            Ok(Check::Wait) => {}
            Ok(Check::Hold) => {
                slot = None;
                pause = RETRY_POLL;
            }
            Ok(Check::Ready(max_concurrent)) => {
                if let Some(slot) = slot.take() {
                    return RetryWait::Go(slot);
                }
                tokio::select! {
                    biased;
                    _ = draining.wait_for(|draining| *draining) => return RetryWait::Draining,
                    // Much may have changed by the time a slot is free, so look again.
                    permit = agent.concurrency.acquire(max_concurrent) => slot = Some(permit),
                    () = tokio::time::sleep(RETRY_POLL) => {}
                }
                continue;
            }
            Ok(Check::Stop(outcome)) => return outcome,
            Err(err) => {
                warn!(run_id = %run.id, error = %err, "could not check a failed turn before retrying it");
                if is_refusal(&err) {
                    return RetryWait::GiveUp;
                }
                slot = None;
                pause = RETRY_POLL;
            }
        }
        tokio::select! {
            biased;
            _ = draining.wait_for(|draining| *draining) => return RetryWait::Draining,
            () = tokio::time::sleep(pause) => {}
        }
    }
}

enum Check {
    /// The delay has not passed yet.
    Wait,
    /// The dispatcher is paused.
    Hold,
    /// It may run, under this concurrency cap.
    Ready(usize),
    Stop(RetryWait),
}

async fn check(
    agent: &AgentRuntimeHandle,
    trigger: &PendingTrigger,
    run: &DispatchRun,
    worker_id: &str,
    due: bool,
) -> Result<Check> {
    let current = agent.client.get_run(&run.id).await?;
    if current.state.is_terminal() || current.worker_id != worker_id {
        info!(run_id = %run.id, state = %current.state, "failed turn's run was ended elsewhere; not retrying it");
        return Ok(Check::Stop(RetryWait::RunEnded));
    }
    if current.cancel_requested_at.is_some() {
        return Ok(Check::Stop(RetryWait::Cancelled));
    }
    if !due {
        return Ok(Check::Wait);
    }
    let agent_id = &agent.config.agent_id;
    let status = agent.client.get_dispatch_status(Some(agent_id)).await?;
    if status.control.paused {
        return Ok(Check::Hold);
    }
    let live = effective_agent_config(&agent.config, &status.agent_settings);
    if !live.enabled || !live.allows_project(&trigger.message.project_slug) {
        info!(agent = %agent_id, run_id = %run.id, "agent may no longer run here; not retrying its failed turn");
        return Ok(Check::Stop(RetryWait::GiveUp));
    }
    if posted_since(&agent.client, agent_id, run).await? {
        info!(agent = %agent_id, run_id = %run.id, "failed turn had already posted; not retrying it");
        return Ok(Check::Stop(RetryWait::GiveUp));
    }
    Ok(Check::Ready(live.max_concurrent))
}

/// Whether the agent has posted a message or opened a thread since `run` was claimed, in any
/// project. Neither names its run, so one from another of the agent's turns counts too.
pub(super) async fn posted_since(
    hub: &HubClient,
    agent_id: &str,
    run: &DispatchRun,
) -> Result<bool> {
    const PAGE: usize = 100;
    // The hub writes a send-to's opening post under the thread author's name, and the dispatcher
    // its own notes under the agent's.
    let from_agent = |m: &Message| {
        !m.external_ref.as_deref().is_some_and(|r| {
            r.starts_with(SENDTO_EXTERNAL_REF_PREFIX) || r.starts_with(BOUNCE_CAP_REF)
        })
    };
    let ours = |author: &str, at: &str| {
        author.eq_ignore_ascii_case(agent_id) && at >= run.started_at.as_str()
    };
    let mut since = run.trigger_seq;
    loop {
        let page = hub.read_messages(None, None, Some(since), PAGE).await?;
        if page
            .iter()
            .any(|m| ours(&m.author_id, &m.created_at) && from_agent(m))
        {
            return Ok(true);
        }
        match page.last() {
            Some(last) if page.len() == PAGE => since = last.seq,
            _ => break,
        }
    }
    // A thread's opening post is not a message.
    let threads = hub.list_threads().await?;
    Ok(threads.iter().any(|t| ours(&t.author_id, &t.created_at)))
}

#[cfg(test)]
mod tests {
    use bridge_core::UsageLimit;

    use super::*;

    fn exit(stderr: &str) -> DriverError {
        DriverError::NonZeroExit {
            code: Some(1),
            stderr: stderr.to_string(),
        }
    }

    fn io(kind: ErrorKind) -> DriverError {
        DriverError::Io {
            context: "spawn".to_string(),
            source: kind.into(),
        }
    }

    #[test]
    fn only_failures_that_may_pass_are_retried() {
        for err in [
            DriverError::TimedOut { timeout_secs: 60 },
            exit("API Error: 529 overloaded"),
            exit(""),
            io(ErrorKind::WouldBlock),
        ] {
            assert!(is_retryable(&err), "{err}");
        }
        for err in [
            exit("Not logged in · Please run /login"),
            exit("API Error: 401 authentication_error"),
            exit("agy turn aborted on denied_actions: rm"),
            io(ErrorKind::NotFound),
            DriverError::Precondition("no session".to_string()),
            DriverError::Cancelled,
            DriverError::UsageLimited(UsageLimit {
                name: "five_hour".to_string(),
                resets_at: jiff::Timestamp::UNIX_EPOCH,
            }),
        ] {
            assert!(!is_retryable(&err), "{err}");
        }
    }
}
