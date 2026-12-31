//! What is working in running calls. It is kept in memory: after a restart the worker connects
//! and reports again.

use std::collections::BTreeMap;

use bridge_core::{Call, CallHealth, ServiceHealth, VendorStatus};

#[derive(Debug, Default)]
pub(crate) struct VoiceHealth {
    /// Open worker events streams.
    workers: usize,
    /// The last report for each call whose vendors are not all working.
    vendors: BTreeMap<String, VendorStatus>,
}

impl VoiceHealth {
    pub(crate) fn worker_connected(&self) -> bool {
        self.workers > 0
    }

    /// Counts an opened stream. Returns whether calls now show something else.
    pub(crate) fn worker_opened(&mut self) -> bool {
        self.workers += 1;
        self.workers == 1
    }

    /// Counts a closed stream. Returns whether calls now show something else.
    pub(crate) fn worker_closed(&mut self) -> bool {
        self.workers = self.workers.saturating_sub(1);
        if self.workers > 0 {
            return false;
        }
        // A worker reports again when it reconnects, so nothing it said before still holds.
        self.vendors.clear();
        true
    }

    /// Takes a report on a call's vendors. Returns whether it differs from the last one.
    pub(crate) fn report(&mut self, call_id: &str, status: VendorStatus) -> bool {
        // A report that arrives after the last stream closed is from before the worker went.
        // Kept, it would show as an outage of the next one.
        if self.workers == 0 {
            return false;
        }
        let before = if status == VendorStatus::default() {
            self.vendors.remove(call_id)
        } else {
            self.vendors.insert(call_id.to_string(), status)
        };
        before.unwrap_or_default() != status
    }

    /// Fills in what a running call shows, and forgets an ended one.
    pub(crate) fn annotate(&mut self, call: &mut Call) {
        if !call.is_active() {
            self.vendors.remove(&call.id);
            call.health = None;
            return;
        }
        call.health = Some(if self.workers == 0 {
            CallHealth {
                worker: ServiceHealth::Down,
                stt: ServiceHealth::Down,
                tts: ServiceHealth::Down,
            }
        } else {
            let vendors = self.vendors.get(&call.id).copied().unwrap_or_default();
            CallHealth {
                worker: ServiceHealth::Ok,
                stt: vendors.stt,
                tts: vendors.tts,
            }
        });
    }
}
