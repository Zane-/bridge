//! Stopping: turns get a moment to finish, the rest are cut off and requeued on the next start.

use std::collections::BTreeMap;
use std::time::Duration;

use bridge_core::{DispatchRunState, UsageLimit};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tracing::{info, warn};

use super::{CursorState, CutOff, DispatcherRunner, drain_tasks};
use crate::hub_client::is_refusal;

/// How long turns get to finish by themselves. The whole shutdown has to fit in the 20 seconds
/// launchd allows before it kills the process.
pub(super) const DEFAULT_DRAIN_GRACE: Duration = Duration::from_secs(6);
/// How long cut-off turns get to stop their CLI and report.
const INTERRUPT_GRACE: Duration = Duration::from_secs(9);
/// How long the last cursor update may take.
const CURSOR_GRACE: Duration = Duration::from_secs(2);

/// How often a start asks the hub where the last dispatcher stopped and which turns it cut off.
/// Without the answers their messages would be taken for handled.
const STARTUP_TRIES: u32 = 3;
const STARTUP_DELAY: Duration = Duration::from_secs(1);

/// Asks the hub a few times before it goes on without an answer.
pub(super) async fn keep_asking<T, F: Future<Output = anyhow::Result<T>>>(
    what: &str,
    ask: impl Fn() -> F,
) -> Option<T> {
    for tries_left in (0..STARTUP_TRIES).rev() {
        match ask().await {
            Ok(answer) => return Some(answer),
            Err(err) => {
                warn!(tries_left, error = %err, "could not {what}");
                if tries_left == 0 || is_refusal(&err) {
                    break;
                }
            }
        }
        tokio::time::sleep(STARTUP_DELAY).await;
    }
    None
}

/// How far a shutdown has come.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Stop {
    No,
    /// Turns that are running may finish. No others start.
    NoNewTurns,
    /// Running turns are cut off.
    Now,
}

/// Resolves once the shutdown has come as far as `stage`.
pub(crate) async fn reached(stopping: &mut watch::Receiver<Stop>, stage: Stop) {
    if stopping.wait_for(|stop| *stop >= stage).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Resolves when the process is told to stop, by `Ctrl-C` or a service manager.
pub(super) async fn stop_signal() {
    #[cfg(unix)]
    if let Ok(mut terminate) =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = terminate.recv() => {}
        }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}

impl DispatcherRunner {
    /// Ends a `--once` pass: every turn it started runs to its end.
    pub(super) async fn finish_pass(
        &self,
        tasks: &mut JoinSet<()>,
        requeue_rx: &mut mpsc::UnboundedReceiver<i64>,
        cursor: &mut CursorState,
    ) {
        self.draining.send_replace(true);
        drain_tasks(tasks).await;
        self.settle_cursor(requeue_rx, cursor).await;
    }

    pub(super) async fn finish_shutdown(
        &self,
        tasks: &mut JoinSet<()>,
        requeue_rx: &mut mpsc::UnboundedReceiver<i64>,
        cursor: &mut CursorState,
    ) {
        self.stopping.send_replace(Stop::NoNewTurns);
        self.draining.send_replace(true);
        if tokio::time::timeout(self.drain_grace, drain_tasks(tasks))
            .await
            .is_err()
        {
            info!(
                turns = tasks.len(),
                "cutting off turns that are still running; the next start runs them again"
            );
            self.stopping.send_replace(Stop::Now);
            if tokio::time::timeout(INTERRUPT_GRACE, drain_tasks(tasks))
                .await
                .is_err()
            {
                warn!(
                    turns = tasks.len(),
                    "abandoning turns that did not stop in time"
                );
                // Dropping a turn kills its CLI.
                tasks.shutdown().await;
            }
        }
        if tokio::time::timeout(CURSOR_GRACE, self.settle_cursor(requeue_rx, cursor))
            .await
            .is_err()
        {
            warn!("shutting down without saving the dispatch cursor");
        }
    }

    async fn settle_cursor(
        &self,
        requeue_rx: &mut mpsc::UnboundedReceiver<i64>,
        cursor: &mut CursorState,
    ) {
        while let Ok(seq) = requeue_rx.try_recv() {
            self.rewind_cursor_for_seq(seq, cursor).await;
        }
        self.sync_persisted_cursor(cursor).await;
    }

    /// Ends the runs an earlier dispatcher left behind, and notes which messages were cut off so
    /// that they are not taken for handled when they are redelivered.
    pub(super) async fn recover_at_startup(&self) {
        self.scopes.lock().await.clear();
        if self.dry_run {
            return;
        }
        // Nothing of this dispatcher's is running yet, so a run under its own name is stale too.
        let mut retired = keep_asking("retire stale runs", || {
            self.hub.retire_stale_runs(None, None)
        })
        .await
        .unwrap_or_default();
        let mut interrupted = BTreeMap::new();
        // A member's token only retires its own agent's turns, so each agent asks for itself.
        for agent in &self.current_snapshot().agents {
            let agent_id = agent.config.agent_id.as_str();
            retired += keep_asking("retire stale runs", || {
                agent.client.retire_stale_runs(None, Some(agent_id))
            })
            .await
            .unwrap_or_default();
            let runs = keep_asking("look up turns a restart cut off", || {
                agent.client.list_runs(agent_id, DispatchRunState::Retired)
            })
            .await
            .unwrap_or_default();
            self.usage_limits.restore(&runs);
            interrupted.extend(runs.into_iter().map(|run| {
                let cut_off = match UsageLimit::of_run(&run) {
                    Some(_) => CutOff::UsageLimit,
                    None => CutOff::Restart,
                };
                (
                    (run.agent_id.to_ascii_lowercase(), run.trigger_seq),
                    cut_off,
                )
            }));
            // A turn that may not run again leaves the same limit behind.
            let failed = keep_asking("look up usage limits", || {
                agent.client.list_runs(agent_id, DispatchRunState::Failed)
            })
            .await
            .unwrap_or_default();
            self.usage_limits.restore(&failed);
        }
        *self.interrupted_turns() = interrupted;
        if retired > 0 {
            info!(
                worker_id = %self.worker_id,
                retired,
                "retired stale in-flight dispatch runs"
            );
        }
    }

    fn interrupted_turns(&self) -> std::sync::MutexGuard<'_, BTreeMap<(String, i64), CutOff>> {
        self.interrupted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// What cut off the turn `agent_id` was running for message `seq`, if anything did.
    pub(super) fn was_interrupted(&self, agent_id: &str, seq: i64) -> Option<CutOff> {
        self.interrupted_turns()
            .get(&(agent_id.to_ascii_lowercase(), seq))
            .copied()
    }
}
