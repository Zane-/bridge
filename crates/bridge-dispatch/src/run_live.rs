//! Live plumbing for one in-flight run: forwards parsed stdout events to the hub in small
//! batches, and watches the hub for an operator cancel request.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use bridge_core::{DispatchRunState, RunEventData, RunEventInput};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tracing::debug;

use crate::driver::TurnHooks;
use crate::hub_client::HubClient;
use crate::run_stream::claude_stream_events;
use crate::runner::{Stop, reached};

/// How often buffered events are flushed to the hub.
const FLUSH_EVERY: Duration = Duration::from_millis(250);
/// Flush early once this many events are buffered.
const FLUSH_AT: usize = 50;
/// How often the hub is polled for a cancel request.
const CANCEL_POLL: Duration = Duration::from_secs(2);
/// Upper bound on waiting for the forwarder to drain after the turn ends.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

/// Why a turn was told to stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CancelCause {
    Operator,
    /// The dispatcher is shutting down.
    Shutdown,
    /// Another dispatcher ended the run or claimed it again.
    TakenOver,
}

/// Background tasks attached to one run.
pub(crate) struct LiveRun {
    cancel_task: Option<JoinHandle<()>>,
    cancelled_by: Arc<OnceLock<CancelCause>>,
    forward_task: Option<JoinHandle<usize>>,
    /// Tells the forwarder the turn is over: drain what is queued, flush, and exit. Needed
    /// because clones of the line sender (e.g. a recorded request) may outlive the turn.
    forward_done: Option<oneshot::Sender<()>>,
}

impl LiveRun {
    /// Starts the watcher/forwarder and returns the hooks to hand to the driver.
    pub(crate) fn start(
        client: &HubClient,
        run_id: &str,
        cwd: PathBuf,
        streams_events: bool,
        supports_cancel: bool,
        worker_id: &str,
        mut stopping: watch::Receiver<Stop>,
    ) -> (Self, TurnHooks) {
        let mut hooks = TurnHooks::default();
        let cancelled_by = Arc::new(OnceLock::new());

        let cancel_task = supports_cancel.then(|| {
            let (tx, rx) = watch::channel(false);
            hooks.cancel = Some(rx);
            let client = client.clone();
            let run_id = run_id.to_string();
            let worker_id = worker_id.to_string();
            let cancelled_by = Arc::clone(&cancelled_by);
            tokio::spawn(async move {
                let cause = tokio::select! {
                    biased;
                    () = reached(&mut stopping, Stop::Now) => CancelCause::Shutdown,
                    cause = watch_run(&client, &run_id, &worker_id) => cause,
                    () = tx.closed() => return,
                };
                let _ = cancelled_by.set(cause);
                let _ = tx.send(true);
            })
        });

        let (forward_task, forward_done) = if streams_events {
            let (line_tx, line_rx) = mpsc::unbounded_channel();
            let (ev_tx, ev_rx) = mpsc::unbounded_channel();
            let (done_tx, done_rx) = oneshot::channel();
            hooks.stdout_lines = Some(line_tx);
            hooks.run_events = Some(ev_tx);
            let client = client.clone();
            let worker_id = worker_id.to_string();
            let run_id = run_id.to_string();
            let task = tokio::spawn(forward_events(
                client, run_id, worker_id, cwd, line_rx, ev_rx, done_rx,
            ));
            (Some(task), Some(done_tx))
        } else {
            (None, None)
        };

        (
            Self {
                cancel_task,
                cancelled_by,
                forward_task,
                forward_done,
            },
            hooks,
        )
    }

    /// Stops the cancel watcher and waits (bounded) for buffered events to reach the hub.
    /// Returns how many stdout lines were seen (0 when not streaming), and why the turn was told
    /// to stop, if it was.
    pub(crate) async fn finish(self) -> (usize, Option<CancelCause>) {
        if let Some(task) = self.cancel_task {
            task.abort();
        }
        if let Some(done) = self.forward_done {
            let _ = done.send(());
        }
        let lines = match self.forward_task {
            Some(task) => tokio::time::timeout(DRAIN_TIMEOUT, task)
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or(0),
            None => 0,
        };
        (lines, self.cancelled_by.get().copied())
    }
}

/// Polls the hub until the run is cancelled or no longer this dispatcher's.
async fn watch_run(client: &HubClient, run_id: &str, worker_id: &str) -> CancelCause {
    loop {
        tokio::time::sleep(CANCEL_POLL).await;
        match client.get_run(run_id).await {
            Ok(run) if run.worker_id != worker_id => return CancelCause::TakenOver,
            Ok(run) if run.state == DispatchRunState::Cancelled => return CancelCause::Operator,
            Ok(run) if run.state.is_terminal() => return CancelCause::TakenOver,
            Ok(run) if run.cancel_requested_at.is_some() => return CancelCause::Operator,
            Ok(_) => {}
            Err(err) => debug!(run_id = %run_id, error = %err, "cancel poll failed"),
        }
    }
}

async fn flush(client: &HubClient, run_id: &str, worker_id: &str, buf: &mut Vec<RunEventInput>) {
    if buf.is_empty() {
        return;
    }
    let batch = std::mem::take(buf);
    if let Err(err) = client.append_run_events(run_id, worker_id, &batch).await {
        debug!(run_id = %run_id, error = %err, "failed to forward run events");
    }
}

async fn forward_events(
    client: HubClient,
    run_id: String,
    worker_id: String,
    cwd: PathBuf,
    mut line_rx: mpsc::UnboundedReceiver<String>,
    mut ev_rx: mpsc::UnboundedReceiver<RunEventData>,
    mut done: oneshot::Receiver<()>,
) -> usize {
    let mut buf: Vec<RunEventInput> = Vec::new();
    let mut seen = 0_usize;
    let mut lines_open = true;
    let mut events_open = true;
    let mut tick = tokio::time::interval(FLUSH_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        if !lines_open && !events_open {
            break;
        }
        tokio::select! {
            line = line_rx.recv(), if lines_open => {
                match line {
                    Some(line) => {
                        seen += 1;
                        buffer_line(&line, &cwd, &mut buf);
                        if buf.len() >= FLUSH_AT {
                            flush(&client, &run_id, &worker_id, &mut buf).await;
                        }
                    }
                    None => lines_open = false,
                }
            }
            ev = ev_rx.recv(), if events_open => {
                match ev {
                    Some(data) => {
                        seen += 1;
                        buffer_event(data, &mut buf);
                        if buf.len() >= FLUSH_AT {
                            flush(&client, &run_id, &worker_id, &mut buf).await;
                        }
                    }
                    None => events_open = false,
                }
            }
            _ = &mut done => {
                while let Ok(line) = line_rx.try_recv() {
                    seen += 1;
                    buffer_line(&line, &cwd, &mut buf);
                }
                while let Ok(data) = ev_rx.try_recv() {
                    seen += 1;
                    buffer_event(data, &mut buf);
                }
                break;
            }
            _ = tick.tick() => flush(&client, &run_id, &worker_id, &mut buf).await,
        }
    }
    for chunk in buf.chunks(FLUSH_AT) {
        let mut batch = chunk.to_vec();
        flush(&client, &run_id, &worker_id, &mut batch).await;
    }
    seen
}

fn buffer_event(data: RunEventData, buf: &mut Vec<RunEventInput>) {
    // Final usage is reported once with completion; skip it here to avoid doubles.
    if !matches!(data, RunEventData::Usage(_)) {
        buf.push(RunEventInput { ts: None, data });
    }
}

fn buffer_line(line: &str, cwd: &std::path::Path, buf: &mut Vec<RunEventInput>) {
    for data in claude_stream_events(line, Some(cwd)) {
        buffer_event(data, buf);
    }
}
