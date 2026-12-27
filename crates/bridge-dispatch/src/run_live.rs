//! Live plumbing for one in-flight run: forwards parsed stdout events to the hub in small
//! batches, and watches the hub for an operator cancel request.

use std::path::PathBuf;
use std::time::Duration;

use bridge_core::{RunEventData, RunEventInput};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tracing::debug;

use crate::driver::TurnHooks;
use crate::hub_client::HubClient;
use crate::run_stream::claude_stream_events;

/// How often buffered events are flushed to the hub.
const FLUSH_EVERY: Duration = Duration::from_millis(250);
/// Flush early once this many events are buffered.
const FLUSH_AT: usize = 50;
/// How often the hub is polled for a cancel request.
const CANCEL_POLL: Duration = Duration::from_secs(2);
/// Upper bound on waiting for the forwarder to drain after the turn ends.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

/// Background tasks attached to one run.
pub(crate) struct LiveRun {
    cancel_task: Option<JoinHandle<()>>,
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
    ) -> (Self, TurnHooks) {
        let mut hooks = TurnHooks::default();

        let cancel_task = supports_cancel.then(|| {
            let (tx, rx) = watch::channel(false);
            hooks.cancel = Some(rx);
            let client = client.clone();
            let run_id = run_id.to_string();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(CANCEL_POLL).await;
                    match client.get_run(&run_id).await {
                        Ok(run) if run.cancel_requested_at.is_some() => {
                            let _ = tx.send(true);
                            return;
                        }
                        Ok(run) if run.state.is_terminal() => return,
                        Ok(_) => {}
                        Err(err) => debug!(run_id = %run_id, error = %err, "cancel poll failed"),
                    }
                    if tx.is_closed() {
                        return;
                    }
                }
            })
        });

        let (forward_task, forward_done) = if streams_events {
            let (line_tx, line_rx) = mpsc::unbounded_channel();
            let (ev_tx, ev_rx) = mpsc::unbounded_channel();
            let (done_tx, done_rx) = oneshot::channel();
            hooks.stdout_lines = Some(line_tx);
            hooks.run_events = Some(ev_tx);
            let client = client.clone();
            let run_id = run_id.to_string();
            let task = tokio::spawn(forward_events(client, run_id, cwd, line_rx, ev_rx, done_rx));
            (Some(task), Some(done_tx))
        } else {
            (None, None)
        };

        (
            Self {
                cancel_task,
                forward_task,
                forward_done,
            },
            hooks,
        )
    }

    /// Stops the cancel watcher and waits (bounded) for buffered events to reach the hub.
    /// Returns how many stdout lines were seen (0 when not streaming).
    pub(crate) async fn finish(self) -> usize {
        if let Some(task) = self.cancel_task {
            task.abort();
        }
        if let Some(done) = self.forward_done {
            let _ = done.send(());
        }
        match self.forward_task {
            Some(task) => tokio::time::timeout(DRAIN_TIMEOUT, task)
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or(0),
            None => 0,
        }
    }
}

async fn flush(client: &HubClient, run_id: &str, buf: &mut Vec<RunEventInput>) {
    if buf.is_empty() {
        return;
    }
    let batch = std::mem::take(buf);
    if let Err(err) = client.append_run_events(run_id, &batch).await {
        debug!(run_id = %run_id, error = %err, "failed to forward run events");
    }
}

async fn forward_events(
    client: HubClient,
    run_id: String,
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
                            flush(&client, &run_id, &mut buf).await;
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
                            flush(&client, &run_id, &mut buf).await;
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
            _ = tick.tick() => flush(&client, &run_id, &mut buf).await,
        }
    }
    for chunk in buf.chunks(FLUSH_AT) {
        let mut batch = chunk.to_vec();
        flush(&client, &run_id, &mut batch).await;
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
