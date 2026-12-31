//! Keeps running calls' floors moving: drafts age and the router is asked at pauses, neither of
//! which any request would bring about.

use std::sync::Arc;
use std::time::Duration;

use bridge_core::BridgeStore;
use tokio::sync::watch;
use tokio::time::MissedTickBehavior;
use tracing::warn;

const TICK: Duration = Duration::from_secs(1);

/// Ticks every running call's floor about once a second until the hub shuts down.
pub async fn run(store: Arc<dyn BridgeStore>, mut shutdown: watch::Receiver<bool>) {
    let mut ticks = tokio::time::interval(TICK);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = shutdown.wait_for(|stop| *stop) => return,
            _ = ticks.tick() => {}
        }
        if let Err(err) = store.tick_voice_floors().await {
            warn!(error = %err, "could not move call floors on");
        }
    }
}
