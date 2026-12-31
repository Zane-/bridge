//! What is working in running calls. It is kept in memory: after a restart the worker connects
//! and reports again.

use std::collections::BTreeMap;

use bridge_core::{
    Call, CallHealth, MAX_ROUTER_LABEL_CHARS, ServiceHealth, SpeechEngine, SpeechStatus,
    VendorStatus,
};

#[derive(Debug, Default)]
pub(crate) struct VoiceHealth {
    /// Open worker events streams.
    workers: usize,
    /// How many of them run stand-ins, and how many local models.
    stand_ins: usize,
    local: usize,
    /// The last report for each call whose vendors are not all working.
    vendors: BTreeMap<String, VendorStatus>,
    /// Vendor of the connected worker's router, if it has one.
    router: Option<String>,
}

impl VoiceHealth {
    /// Speech over all running calls, or `None` without a worker.
    pub(crate) fn speech_status(&self) -> Option<SpeechStatus> {
        if self.workers == 0 {
            return None;
        }
        // One stand-in among them is enough to say so: a call may be getting nothing real.
        let engine = if self.stand_ins > 0 {
            Some(SpeechEngine::StandIns)
        } else {
            (self.local == self.workers).then_some(SpeechEngine::Local)
        };
        let worst = |service: fn(&VendorStatus) -> ServiceHealth| {
            if self
                .vendors
                .values()
                .any(|v| service(v) == ServiceHealth::Down)
            {
                ServiceHealth::Down
            } else {
                ServiceHealth::Ok
            }
        };
        Some(SpeechStatus {
            engine,
            stt: worst(|v| v.stt),
            tts: worst(|v| v.tts),
        })
    }

    /// The count of open streams that said they run `engine`.
    fn running(&mut self, engine: Option<SpeechEngine>) -> Option<&mut usize> {
        match engine? {
            SpeechEngine::Local => Some(&mut self.local),
            SpeechEngine::StandIns => Some(&mut self.stand_ins),
        }
    }

    /// Counts an opened stream. Returns whether calls now show something else.
    pub(crate) fn worker_opened(&mut self, engine: Option<SpeechEngine>) -> bool {
        if let Some(count) = self.running(engine) {
            *count += 1;
        }
        self.workers += 1;
        self.workers == 1
    }

    /// Counts a closed stream. Returns whether calls now show something else.
    pub(crate) fn worker_closed(&mut self, engine: Option<SpeechEngine>) -> bool {
        if let Some(count) = self.running(engine) {
            *count = count.saturating_sub(1);
        }
        self.workers = self.workers.saturating_sub(1);
        if self.workers > 0 {
            return false;
        }
        // A worker reports again when it reconnects, so nothing it said before still holds.
        self.vendors.clear();
        self.router = None;
        true
    }

    pub(crate) fn router(&self) -> Option<&str> {
        self.router.as_deref()
    }

    /// Records the worker's router. Returns whether calls now show something else.
    pub(crate) fn set_router(&mut self, label: Option<String>) -> bool {
        let label = label
            .map(|l| {
                l.trim()
                    .chars()
                    .take(MAX_ROUTER_LABEL_CHARS)
                    .collect::<String>()
            })
            .filter(|l| !l.is_empty() && self.workers > 0);
        let changed = label != self.router;
        self.router = label;
        changed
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
            call.router = None;
            return;
        }
        call.router.clone_from(&self.router);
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
