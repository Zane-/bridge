//! Reporting how a turn ended.

use std::time::Duration;

use bridge_core::CompleteDispatchRun;
use tokio::sync::watch;
use tracing::{info, warn};

use crate::hub_client::{HubClient, is_refusal};

/// The wait after the first failed report. It doubles from there.
const FIRST_DELAY: Duration = Duration::from_millis(500);
const LONGEST_DELAY: Duration = Duration::from_secs(30);
/// How long a dispatcher that is shutting down keeps trying. The hub it runs beside is usually
/// gone by then, and the next start frees the route.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(3);

/// Tells the hub how a turn ended, for as long as it takes the hub to answer. Until it does, the
/// route stays `working` and refuses every later message.
pub(super) async fn report_completion(
    hub: &HubClient,
    completion: &CompleteDispatchRun,
    worker_id: &str,
    mut draining: watch::Receiver<bool>,
) {
    let run_id = &completion.run_id;
    // A hub that accepts the connection and then hangs must not hold up a shutdown either.
    let out_of_time = async {
        if draining.wait_for(|draining| *draining).await.is_err() {
            std::future::pending::<()>().await;
        }
        tokio::time::sleep(SHUTDOWN_GRACE).await;
    };
    tokio::select! {
        () = keep_reporting(hub, completion, worker_id) => {}
        () = out_of_time => {
            warn!(run_id = %run_id, "shutting down without reporting run completion");
        }
    }
}

async fn keep_reporting(hub: &HubClient, completion: &CompleteDispatchRun, worker_id: &str) {
    let run_id = &completion.run_id;
    let mut delay = FIRST_DELAY;
    let mut failed = false;
    loop {
        let Err(err) = report(hub, completion, worker_id).await else {
            if failed {
                info!(run_id = %run_id, "reported run completion after retrying");
            }
            return;
        };
        if is_refusal(&err) {
            warn!(run_id = %run_id, error = %err, "hub refused the run completion report");
            return;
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
) -> anyhow::Result<()> {
    // Another dispatcher may have requeued the message, which reopens the same run.
    let run = hub.get_run(&completion.run_id).await?;
    if run.worker_id != worker_id {
        info!(run_id = %run.id, "another dispatcher took this run over; not reporting it");
        return Ok(());
    }
    hub.complete_dispatch_run(completion).await?;
    Ok(())
}
