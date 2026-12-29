//! Reporting that a turn starts, and how it ended.

use std::time::Duration;

use bridge_core::{CompleteDispatchRun, DispatchRunState, RunEventInput};
use tracing::{info, warn};

use super::{CapHold, Stop};

use crate::hub_client::{HubClient, is_refusal};

/// The wait after the first failed report. It doubles from there.
const FIRST_DELAY: Duration = Duration::from_millis(500);
const LONGEST_DELAY: Duration = Duration::from_secs(30);
/// How long a dispatcher that is shutting down keeps trying. The hub it runs beside is usually
/// gone by then, and the next start frees the route.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(3);

/// How long a `--once` pass keeps trying, so that it ends even if the hub is gone.
const PASS_GRACE: Duration = Duration::from_secs(60);

/// Resolves once a dispatcher that is ending has given the hub long enough to answer.
async fn out_of_time(hold: &CapHold) {
    let mut draining = hold.draining.clone();
    if draining.wait_for(|draining| *draining).await.is_err() {
        std::future::pending::<()>().await;
    }
    let grace = if *hold.stopping.borrow() == Stop::No {
        PASS_GRACE
    } else {
        SHUTDOWN_GRACE
    };
    tokio::time::sleep(grace).await;
}

/// Whether an agent may start on its run.
pub(super) enum Start {
    Recorded,
    /// Something else ended the run or took it over.
    RunEnded,
    /// An operator cancelled the run.
    Cancelled,
    Refused(anyhow::Error),
    /// The dispatcher is ending and the hub has not answered.
    OutOfTime,
}

/// Tells the hub that a run is `running`, for as long as it takes the hub to answer.
pub(super) async fn record_start(
    hub: &HubClient,
    run_id: &str,
    worker_id: &str,
    running: &[RunEventInput],
    hold: &CapHold,
) -> Start {
    let keep_trying = async {
        let mut delay = FIRST_DELAY;
        loop {
            let err = match start(hub, run_id, worker_id, running).await {
                Ok(started) => return started,
                Err(err) if is_refusal(&err) => return Start::Refused(err),
                Err(err) => err,
            };
            warn!(run_id = %run_id, error = %err, "failed to mark run running; retrying");
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(LONGEST_DELAY);
        }
    };
    tokio::select! {
        started = keep_trying => started,
        () = out_of_time(hold) => Start::OutOfTime,
    }
}

async fn start(
    hub: &HubClient,
    run_id: &str,
    worker_id: &str,
    running: &[RunEventInput],
) -> anyhow::Result<Start> {
    let run = hub.get_run(run_id).await?;
    if run.state.is_terminal() || run.worker_id != worker_id {
        return Ok(Start::RunEnded);
    }
    if run.cancel_requested_at.is_some() {
        return Ok(Start::Cancelled);
    }
    let Err(err) = hub.append_run_events(run_id, worker_id, running).await else {
        return Ok(Start::Recorded);
    };
    // It may have ended or been taken over in between, which the hub answers with a refusal.
    if is_refusal(&err) {
        let run = hub.get_run(run_id).await?;
        if run.state.is_terminal() || run.worker_id != worker_id {
            return Ok(Start::RunEnded);
        }
    }
    Err(err)
}

/// Tells the hub how a turn ended, for as long as it takes the hub to answer. Until it does, the
/// route stays `working` and refuses every later message. Returns the state the hub recorded, or
/// `None` if it recorded nothing.
pub(super) async fn report_completion(
    hub: &HubClient,
    completion: &CompleteDispatchRun,
    worker_id: &str,
    hold: &CapHold,
) -> Option<DispatchRunState> {
    tokio::select! {
        recorded = keep_reporting(hub, completion, worker_id) => recorded,
        () = out_of_time(hold) => {
            warn!(run_id = %completion.run_id, "shutting down without reporting run completion");
            None
        }
    }
}

async fn keep_reporting(
    hub: &HubClient,
    completion: &CompleteDispatchRun,
    worker_id: &str,
) -> Option<DispatchRunState> {
    let run_id = &completion.run_id;
    let mut delay = FIRST_DELAY;
    let mut failed = false;
    loop {
        let err = match report(hub, completion, worker_id).await {
            Ok(state) => {
                if failed {
                    info!(run_id = %run_id, "reported run completion after retrying");
                }
                return Some(state);
            }
            Err(err) => err,
        };
        if is_refusal(&err) {
            warn!(run_id = %run_id, error = %err, "hub refused the run completion report");
            return None;
        }
        failed = true;
        warn!(run_id = %run_id, error = %err, "failed to report run completion; retrying");
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(LONGEST_DELAY);
    }
}

async fn report(
    hub: &HubClient,
    completion: &CompleteDispatchRun,
    worker_id: &str,
) -> anyhow::Result<DispatchRunState> {
    // Another dispatcher may have requeued the message, which reopens the same run.
    let run = hub.get_run(&completion.run_id).await?;
    if run.worker_id != worker_id {
        info!(run_id = %run.id, "another dispatcher took this run over; not reporting it");
        return Ok(run.state);
    }
    let (run, _) = hub.complete_dispatch_run(completion).await?;
    Ok(run.state)
}
