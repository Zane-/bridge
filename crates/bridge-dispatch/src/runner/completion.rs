//! Reporting how a turn ended.

use std::time::Duration;

use bridge_core::CompleteDispatchRun;
use tokio::sync::watch;
use tokio::time::Instant;
use tracing::{info, warn};

use crate::hub_client::{HubClient, is_refusal};

/// The wait after the first failed report. It doubles from there.
const FIRST_DELAY: Duration = Duration::from_millis(500);
const LONGEST_DELAY: Duration = Duration::from_secs(30);
/// How long a dispatcher that is shutting down keeps trying. The hub it runs beside is usually
/// gone by then, and the next start frees the route.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// Tells the hub how a turn ended, for as long as it takes the hub to answer. Until it does, the
/// route stays `working` and refuses every later message.
pub(super) async fn report_completion(
    hub: &HubClient,
    completion: &CompleteDispatchRun,
    mut draining: watch::Receiver<bool>,
) {
    let run_id = &completion.run_id;
    let mut delay = FIRST_DELAY;
    let mut give_up_at: Option<Instant> = None;
    let mut failed = false;
    loop {
        let report = hub.complete_dispatch_run(completion);
        let reported = match give_up_at {
            // A hub that accepts the connection and then hangs must not hold up the shutdown.
            Some(at) => tokio::time::timeout_at(at, report)
                .await
                .unwrap_or_else(|late| Err(late.into())),
            None => report.await,
        };
        let Err(err) = reported else {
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
        if give_up_at.is_none() {
            tokio::select! {
                biased;
                _ = draining.wait_for(|draining| *draining) => {
                    give_up_at = Some(Instant::now() + SHUTDOWN_GRACE);
                    delay = FIRST_DELAY;
                }
                () = tokio::time::sleep(delay) => {}
            }
        } else {
            tokio::time::sleep(delay).await;
        }
        if give_up_at.is_some_and(|at| Instant::now() >= at) {
            warn!(run_id = %run_id, "shutting down without reporting run completion");
            return;
        }
        delay = (delay * 2).min(LONGEST_DELAY);
    }
}
