//! Runtime build-lease scheduler service, safe host CPU load sampler, RAII guard,
//! background reaper, and ephemeral turn-scoped lease tokens (`blt_...`).

use std::collections::HashMap;
use std::fmt;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use bridge_core::{
    AcquireBuildLeaseRequest, AcquireBuildLeaseResponse, ActiveBuildLease, BridgeError,
    BridgeResult, BuildLeaseAcquireStatus, BuildLeaseScheduler, BuildLeaseSnapshot, BuildPriority,
    HostLoadMetrics, HubEvent, default_load_high_watermark, default_pool_capacity,
    format_timestamp, now_utc,
};
use jiff::{SignedDuration, Timestamp};
use sha2::{Digest, Sha256};
use tokio::sync::{Notify, broadcast, watch};
use tokio::time::MissedTickBehavior;
use tracing::debug;
use uuid::Uuid;

/// Prefix for ephemeral turn-scoped build-lease credentials (strictly limited to `/api/leases/*`).
pub const LEASE_TOKEN_PREFIX: &str = "blt_";

/// Default TTL in seconds when minting a turn-scoped build-lease token.
pub const DEFAULT_TURN_TOKEN_TTL_SECS: u64 = 1800;

const MIN_TURN_TOKEN_TTL_SECS: u64 = 60;
const MAX_TURN_TOKEN_TTL_SECS: u64 = 3600;
const LOAD_CACHE_TTL: Duration = Duration::from_secs(2);
const REAPER_INTERVAL: Duration = Duration::from_secs(10);
const GUARD_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(20);
const EVENT_CHANNEL_CAPACITY: usize = 256;
const FALLBACK_CPU_COUNT: usize = 4;

type LoadSampler = Arc<dyn Fn(usize, f64) -> HostLoadMetrics + Send + Sync>;
type LoadAvgTriple = (f64, f64, f64);
type CachedLoadAvg = Option<(Instant, LoadAvgTriple)>;

static HOST_LOAD_CACHE: Mutex<CachedLoadAvg> = Mutex::new(None);

/// Scoped ephemeral lease credential issued to a single dispatched agent turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnLeaseToken {
    /// Owning project slug.
    pub project_slug: String,
    /// Agent identifier the token was minted for.
    pub agent_id: String,
    /// Expiration timestamp in UTC.
    pub expires_at: Timestamp,
}

/// Outcome of polling/waiting for a build lease via [`BuildLeaseService::wait_for_lease`].
#[derive(Debug, Clone, PartialEq)]
pub enum WaitLeaseOutcome {
    /// The lease is active (`Granted`) or still waiting (`Queued`).
    State(AcquireBuildLeaseResponse),
    /// The lease was explicitly cancelled while queued (`410 Gone`).
    Cancelled,
    /// The lease ID does not exist or already completed (`404 Not Found`).
    NotFound,
}

/// Returns the number of logical CPUs available on this host, falling back to `4`.
#[must_use]
pub fn host_cpu_count() -> usize {
    std::thread::available_parallelism().map_or(FALLBACK_CPU_COUNT, NonZeroUsize::get)
}

/// Parses a Linux `/proc/loadavg` line (`"<1m> <5m> <15m> ..."`).
#[must_use]
pub fn parse_proc_loadavg(raw: &str) -> Option<(f64, f64, f64)> {
    let mut parts = raw.split_whitespace();
    let l1 = parse_non_negative_load(parts.next()?)?;
    let l5 = parse_non_negative_load(parts.next()?)?;
    let l15 = parse_non_negative_load(parts.next()?)?;
    Some((l1, l5, l15))
}

/// Parses macOS `sysctl -n vm.loadavg` output (`"{ 1.23 2.34 3.45 }"`).
#[must_use]
pub fn parse_sysctl_loadavg(raw: &str) -> Option<(f64, f64, f64)> {
    let trimmed = raw.trim().trim_matches(|c| c == '{' || c == '}').trim();
    parse_proc_loadavg(trimmed)
}

fn parse_non_negative_load(token: &str) -> Option<f64> {
    let val = token.parse::<f64>().ok()?;
    (val.is_finite() && val >= 0.0).then_some(val)
}

#[cfg(target_os = "linux")]
fn read_os_loadavg() -> (f64, f64, f64) {
    std::fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|raw| parse_proc_loadavg(&raw))
        .unwrap_or((0.0, 0.0, 0.0))
}

#[cfg(target_os = "macos")]
fn read_os_loadavg() -> (f64, f64, f64) {
    std::process::Command::new("sysctl")
        .args(["-n", "vm.loadavg"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .and_then(|raw| parse_sysctl_loadavg(&raw))
        .unwrap_or((0.0, 0.0, 0.0))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn read_os_loadavg() -> (f64, f64, f64) {
    (0.0, 0.0, 0.0)
}

fn cached_os_loadavg() -> (f64, f64, f64) {
    let now = Instant::now();
    {
        let cache = HOST_LOAD_CACHE
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some((captured_at, loads)) = *cache
            && now.duration_since(captured_at) < LOAD_CACHE_TTL
        {
            return loads;
        }
    }
    let fresh = read_os_loadavg();
    let mut cache = HOST_LOAD_CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    *cache = Some((Instant::now(), fresh));
    fresh
}

/// Samples current host load averages (cached for 2 seconds) in 100% safe Rust.
#[must_use]
pub fn sample_host_load(cpu_count: usize, watermark: f64) -> HostLoadMetrics {
    let (one_min, five_min, fifteen_min) = cached_os_loadavg();
    HostLoadMetrics {
        cpu_count,
        load_1m: one_min,
        load_5m: five_min,
        load_15m: fifteen_min,
        load_high_watermark: watermark,
        load_shedding: one_min > watermark,
    }
}

fn digest_token(raw: &str) -> [u8; 32] {
    Sha256::digest(raw.as_bytes()).into()
}

/// Runtime Hub build-lease scheduler, waiter coordinator, live event bus, and turn-token store.
pub struct BuildLeaseService {
    cpu_count: usize,
    watermark: f64,
    scheduler: Mutex<BuildLeaseScheduler>,
    notify: Arc<Notify>,
    sampler: LoadSampler,
    turn_tokens: Mutex<HashMap<[u8; 32], TurnLeaseToken>>,
    events: broadcast::Sender<HubEvent>,
    last_load_shedding: AtomicBool,
}

impl fmt::Debug for BuildLeaseService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BuildLeaseService")
            .field("cpu_count", &self.cpu_count)
            .field("watermark", &self.watermark)
            .finish_non_exhaustive()
    }
}

impl Default for BuildLeaseService {
    fn default() -> Self {
        Self::new()
    }
}

impl BuildLeaseService {
    /// Creates a new [`BuildLeaseService`] sized to the host's logical CPU count.
    #[must_use]
    pub fn new() -> Self {
        let cpus = host_cpu_count();
        let capacity = default_pool_capacity(cpus);
        let watermark = default_load_high_watermark(cpus);
        Self::with_custom_sampler(capacity, watermark, cpus, sample_host_load)
    }

    /// Creates a [`BuildLeaseService`] with an injected host load sampler (for deterministic tests).
    #[must_use]
    pub fn with_custom_sampler(
        capacity: usize,
        watermark: f64,
        cpu_count: usize,
        sampler: impl Fn(usize, f64) -> HostLoadMetrics + Send + Sync + 'static,
    ) -> Self {
        let scheduler = BuildLeaseScheduler::new(capacity, watermark);
        let effective_watermark = scheduler.load_high_watermark();
        let (events, _rx) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        Self {
            cpu_count: cpu_count.max(1),
            watermark: effective_watermark,
            scheduler: Mutex::new(scheduler),
            notify: Arc::new(Notify::new()),
            sampler: Arc::new(sampler),
            turn_tokens: Mutex::new(HashMap::new()),
            events,
            last_load_shedding: AtomicBool::new(false),
        }
    }

    /// Creates a deterministic test [`BuildLeaseService`] pinned to a fixed load average.
    #[must_use]
    pub fn new_for_test(capacity: usize, watermark: f64, fixed_load: f64) -> Self {
        let cpus = capacity.max(1);
        Self::with_custom_sampler(capacity, watermark, cpus, move |cpu_count, wm| {
            HostLoadMetrics {
                cpu_count,
                load_1m: fixed_load,
                load_5m: fixed_load,
                load_15m: fixed_load,
                load_high_watermark: wm,
                load_shedding: fixed_load > wm,
            }
        })
    }

    fn lock_scheduler(&self) -> MutexGuard<'_, BuildLeaseScheduler> {
        self.scheduler
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn lock_tokens(&self) -> MutexGuard<'_, HashMap<[u8; 32], TurnLeaseToken>> {
        self.turn_tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn sample_load(&self) -> HostLoadMetrics {
        (self.sampler)(self.cpu_count, self.watermark)
    }

    fn emit_snapshot(&self, snapshot: BuildLeaseSnapshot) {
        let _ = self.events.send(HubEvent::BuildLeasesUpdated(snapshot));
    }

    /// Subscribes to live [`HubEvent::BuildLeasesUpdated`] broadcasts emitted on state changes.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<HubEvent> {
        self.events.subscribe()
    }

    /// Captures the current pool, active leases, priority queue, and host CPU load snapshot.
    #[must_use]
    pub fn snapshot(&self) -> BuildLeaseSnapshot {
        let host = self.sample_load();
        let now = now_utc();
        self.lock_scheduler().snapshot(now, host)
    }

    /// Submits an external build-lease request, immediately granting or queueing it, waking any
    /// earlier queued waiters promoted during scheduling, and broadcasting the update.
    #[must_use]
    pub fn request(&self, req: AcquireBuildLeaseRequest) -> AcquireBuildLeaseResponse {
        self.request_inner(req, false)
    }

    fn request_inner(
        &self,
        req: AcquireBuildLeaseRequest,
        in_process: bool,
    ) -> AcquireBuildLeaseResponse {
        let host = self.sample_load();
        let now = now_utc();
        let (resp, newly_granted) = self
            .lock_scheduler()
            .request_with_origin(req, now, host, in_process);
        self.last_load_shedding
            .store(resp.snapshot.host.load_shedding, Ordering::Relaxed);
        if newly_granted.iter().any(|id| id != &resp.lease_id) {
            self.notify.notify_waiters();
        }
        self.emit_snapshot(resp.snapshot.clone());
        resp
    }

    /// Returns `(project_slug, holder)` for any currently active or queued lease.
    #[must_use]
    pub fn lease_owner(&self, lease_id: &str) -> Option<(String, String)> {
        self.lock_scheduler().lease_owner(lease_id)
    }

    /// Returns `true` when `lease_id` is either not currently active/queued or belongs to `grant`.
    #[must_use]
    pub fn check_turn_token_lease_ownership(&self, grant: &TurnLeaseToken, lease_id: &str) -> bool {
        let Some((project_slug, holder)) = self.lease_owner(lease_id) else {
            return true;
        };
        project_slug.eq_ignore_ascii_case(&grant.project_slug)
            && holder.eq_ignore_ascii_case(&grant.agent_id)
    }

    /// Returns `true` when `lease_id` was explicitly cancelled while queued within the retention window.
    #[must_use]
    pub fn was_recently_cancelled(&self, lease_id: &str) -> bool {
        self.lock_scheduler()
            .was_recently_cancelled(lease_id, now_utc())
    }

    /// Looks up the current state of an active or queued lease without mutating scheduler state.
    #[must_use]
    pub fn lookup(&self, lease_id: &str) -> Option<AcquireBuildLeaseResponse> {
        let host = self.sample_load();
        let now = now_utc();
        self.lock_scheduler().lookup(lease_id, now, host)
    }

    fn poll_wait_state(&self, lease_id: &str) -> WaitLeaseOutcome {
        let host = self.sample_load();
        let now = now_utc();
        let mut sched = self.lock_scheduler();
        let _ = sched.touch_waiter(lease_id, now);
        if let Some(resp) = sched.lookup(lease_id, now, host) {
            WaitLeaseOutcome::State(resp)
        } else if sched.was_recently_cancelled(lease_id, now) {
            WaitLeaseOutcome::Cancelled
        } else {
            WaitLeaseOutcome::NotFound
        }
    }

    /// Waits up to `timeout` for `lease_id` to become `Granted`, touching its queued liveness
    /// timestamp on each poll and reporting explicit cancellations as [`WaitLeaseOutcome::Cancelled`].
    pub async fn wait_for_lease(&self, lease_id: &str, timeout: Duration) -> WaitLeaseOutcome {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            match self.poll_wait_state(lease_id) {
                WaitLeaseOutcome::State(resp)
                    if resp.status == BuildLeaseAcquireStatus::Granted =>
                {
                    return WaitLeaseOutcome::State(resp);
                }
                WaitLeaseOutcome::Cancelled => return WaitLeaseOutcome::Cancelled,
                WaitLeaseOutcome::NotFound => return WaitLeaseOutcome::NotFound,
                WaitLeaseOutcome::State(resp) => {
                    if tokio::time::Instant::now() >= deadline {
                        return WaitLeaseOutcome::State(resp);
                    }
                }
            }
            tokio::select! {
                () = &mut notified => {}
                () = tokio::time::sleep_until(deadline) => {
                    return self.poll_wait_state(lease_id);
                }
            }
        }
    }

    /// Extends an active lease's TTL and refreshes its `heartbeat_at` timestamp.
    #[must_use]
    pub fn heartbeat(&self, lease_id: &str, ttl_secs: Option<u64>) -> Option<ActiveBuildLease> {
        self.lock_scheduler()
            .heartbeat(lease_id, now_utc(), ttl_secs)
    }

    /// Releases an active lease or cancels a queued waiter, waking eligible waiters and broadcasting.
    #[must_use]
    pub fn release(&self, lease_id: &str) -> (bool, BuildLeaseSnapshot) {
        let host = self.sample_load();
        let now = now_utc();
        let (released, snapshot) = {
            let mut sched = self.lock_scheduler();
            let (released, _newly_granted) = sched.release(lease_id, now, host);
            let snapshot = sched.snapshot(now, host);
            (released, snapshot)
        };
        if released {
            self.last_load_shedding
                .store(snapshot.host.load_shedding, Ordering::Relaxed);
            self.notify.notify_waiters();
            self.emit_snapshot(snapshot.clone());
        }
        (released, snapshot)
    }

    /// Reaps expired leases, re-evaluates queued waiters against fresh host load, and prunes
    /// expired turn lease tokens.
    pub fn reap_and_tick(&self) -> (Vec<String>, Vec<String>) {
        let host = self.sample_load();
        let now = now_utc();
        let (expired, granted, snapshot) = {
            let mut sched = self.lock_scheduler();
            let (expired, mut granted) = sched.reap_expired(now, host);
            let extra = sched.tick_schedule(now, host);
            granted.extend(extra);
            let snapshot = sched.snapshot(now, host);
            (expired, granted, snapshot)
        };
        let prev_shedding = self
            .last_load_shedding
            .swap(snapshot.host.load_shedding, Ordering::Relaxed);
        let changed = !expired.is_empty()
            || !granted.is_empty()
            || prev_shedding != snapshot.host.load_shedding;
        if !granted.is_empty() {
            self.notify.notify_waiters();
        }
        if changed {
            self.emit_snapshot(snapshot);
        }
        let pruned = self.prune_expired_turn_tokens();
        if !expired.is_empty() || !granted.is_empty() || pruned > 0 {
            debug!(
                expired = expired.len(),
                granted = granted.len(),
                pruned_tokens = pruned,
                "build lease reaper tick completed"
            );
        }
        (expired, granted)
    }

    /// Spawns the periodic 10-second background reaper and load-shed wake-up loop.
    #[must_use]
    pub fn spawn_reaper(
        self: &Arc<Self>,
        mut shutdown_rx: watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        let service = Arc::clone(self);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(REAPER_INTERVAL);
            ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
            ticker.tick().await; // skip immediate tick at startup
            loop {
                tokio::select! {
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    _ = ticker.tick() => {
                        if *shutdown_rx.borrow() {
                            break;
                        }
                        let _ = service.reap_and_tick();
                    }
                }
            }
        })
    }

    /// Acquires a build lease for an in-process caller, waiting until granted, and returns an
    /// RAII [`BuildLeaseGuard`] that heartbeats automatically and releases on drop.
    ///
    /// # Errors
    /// Returns [`BridgeError::Conflict`] if the pending lease is cancelled externally before grant.
    pub async fn acquire_blocking(
        self: &Arc<Self>,
        req: AcquireBuildLeaseRequest,
    ) -> BridgeResult<BuildLeaseGuard> {
        let initial = self.request_inner(req, true);
        let lease_id = initial.lease_id.clone();
        let mut pending = PendingLeaseDrop {
            service: Arc::clone(self),
            lease_id: Some(lease_id.clone()),
        };

        let granted = if initial.status == BuildLeaseAcquireStatus::Granted {
            initial
        } else {
            loop {
                let notified = self.notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();

                let Some(resp) = self.lookup(&lease_id) else {
                    pending.lease_id = None;
                    return Err(BridgeError::Conflict(format!(
                        "build lease '{lease_id}' was cancelled while waiting"
                    )));
                };
                if resp.status == BuildLeaseAcquireStatus::Granted {
                    break resp;
                }
                let _ = tokio::time::timeout(REAPER_INTERVAL, &mut notified).await;
            }
        };

        // Disarm pending cancellation bomb and hand ownership to the active RAII guard.
        pending.lease_id = None;
        let hb_service = Arc::clone(self);
        let hb_lease_id = granted.lease_id.clone();
        let heartbeat_task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(GUARD_HEARTBEAT_INTERVAL);
            ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
            ticker.tick().await;
            loop {
                ticker.tick().await;
                if hb_service.heartbeat(&hb_lease_id, None).is_none() {
                    break;
                }
            }
        });

        Ok(BuildLeaseGuard {
            service: Arc::clone(self),
            lease_id: granted.lease_id,
            granted_units: granted.granted_units,
            nice_level: granted.nice_level,
            priority: granted.priority,
            heartbeat_task,
        })
    }

    /// Mints an ephemeral `blt_...` token scoped strictly to `/api/leases/*` for one agent turn.
    ///
    /// TTL is clamped to `60..=3600` seconds. Returns `(plaintext_token, expires_at_rfc3339)`.
    #[must_use]
    pub fn issue_turn_token(
        &self,
        project_slug: impl Into<String>,
        agent_id: impl Into<String>,
        ttl_secs: u64,
    ) -> (String, String) {
        let clamped_secs = ttl_secs.clamp(MIN_TURN_TOKEN_TTL_SECS, MAX_TURN_TOKEN_TTL_SECS);
        let now = now_utc();
        let expires_at = i64::try_from(clamped_secs)
            .ok()
            .and_then(|s| now.checked_add(SignedDuration::from_secs(s)).ok())
            .unwrap_or(Timestamp::MAX);
        let token = format!(
            "{LEASE_TOKEN_PREFIX}{}{}",
            Uuid::new_v4().simple(),
            Uuid::new_v4().simple()
        );
        let entry = TurnLeaseToken {
            project_slug: project_slug.into().trim().to_ascii_lowercase(),
            agent_id: agent_id.into().trim().to_string(),
            expires_at,
        };
        let mut tokens = self.lock_tokens();
        if tokens.len() >= 64 {
            tokens.retain(|_, v| v.expires_at > now);
        }
        tokens.insert(digest_token(&token), entry);
        (token, format_timestamp(expires_at))
    }

    /// Validates a `blt_...` turn token and returns its metadata if live and unexpired.
    #[must_use]
    pub fn verify_turn_token(&self, raw: &str) -> Option<TurnLeaseToken> {
        if !raw.starts_with(LEASE_TOKEN_PREFIX) {
            return None;
        }
        let key = digest_token(raw);
        let now = now_utc();
        let mut tokens = self.lock_tokens();
        let entry = tokens.get(&key)?;
        if entry.expires_at <= now {
            tokens.remove(&key);
            return None;
        }
        Some(entry.clone())
    }

    /// Removes all expired turn lease tokens from memory and returns how many were pruned.
    pub fn prune_expired_turn_tokens(&self) -> usize {
        let now = now_utc();
        let mut tokens = self.lock_tokens();
        let before = tokens.len();
        tokens.retain(|_, entry| entry.expires_at > now);
        before.saturating_sub(tokens.len())
    }
}

struct PendingLeaseDrop {
    service: Arc<BuildLeaseService>,
    lease_id: Option<String>,
}

impl Drop for PendingLeaseDrop {
    fn drop(&mut self) {
        if let Some(id) = self.lease_id.take() {
            let _ = self.service.release(&id);
        }
    }
}

/// RAII handle holding an active in-process build lease.
///
/// Refreshes its heartbeat automatically while held and releases the lease (waking queued
/// waiters and emitting [`HubEvent::BuildLeasesUpdated`]) when dropped.
pub struct BuildLeaseGuard {
    service: Arc<BuildLeaseService>,
    lease_id: String,
    granted_units: usize,
    nice_level: i32,
    priority: BuildPriority,
    heartbeat_task: tokio::task::JoinHandle<()>,
}

impl fmt::Debug for BuildLeaseGuard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BuildLeaseGuard")
            .field("lease_id", &self.lease_id)
            .field("granted_units", &self.granted_units)
            .field("nice_level", &self.nice_level)
            .field("priority", &self.priority)
            .finish_non_exhaustive()
    }
}

impl BuildLeaseGuard {
    /// Returns the active lease identifier.
    #[must_use]
    pub fn lease_id(&self) -> &str {
        &self.lease_id
    }

    /// Returns the number of build units granted to this lease.
    #[must_use]
    pub const fn granted_units(&self) -> usize {
        self.granted_units
    }

    /// Returns the POSIX `nice` increment assigned to this lease.
    #[must_use]
    pub const fn nice_level(&self) -> i32 {
        self.nice_level
    }

    /// Returns the configured [`BuildPriority`] of this lease.
    #[must_use]
    pub const fn priority(&self) -> BuildPriority {
        self.priority
    }
}

impl Drop for BuildLeaseGuard {
    fn drop(&mut self) {
        self.heartbeat_task.abort();
        let _ = self.service.release(&self.lease_id);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    #[test]
    fn parses_proc_and_sysctl_loadavg_safely() {
        assert_eq!(
            parse_proc_loadavg("1.42 2.10 3.05 2/482 19234\n"),
            Some((1.42, 2.10, 3.05))
        );
        assert_eq!(
            parse_sysctl_loadavg("{ 4.50 3.25 2.00 }\n"),
            Some((4.50, 3.25, 2.00))
        );
        assert_eq!(parse_proc_loadavg("not a number"), None);
        assert_eq!(parse_sysctl_loadavg("{ -1.0 2.0 3.0 }"), None);
        assert_eq!(parse_sysctl_loadavg("{ NaN 1.0 1.0 }"), None);
    }

    #[test]
    fn turn_token_mint_verify_and_ttl_clamping() {
        let svc = BuildLeaseService::new_for_test(4, 10.0, 0.5);
        let (tok, expires_at) = svc.issue_turn_token("Alpha", "builder-1", 10);
        assert!(tok.starts_with(LEASE_TOKEN_PREFIX));
        assert!(tok.len() >= LEASE_TOKEN_PREFIX.len() + 32);
        assert_ne!(expires_at, "");

        let verified = svc.verify_turn_token(&tok).expect("valid token");
        assert_eq!(verified.project_slug, "alpha");
        assert_eq!(verified.agent_id, "builder-1");
        let delta = verified.expires_at.duration_since(now_utc()).as_secs();
        assert!(
            (55..=65).contains(&delta),
            "TTL below minimum should clamp to 60s, got {delta}s"
        );

        assert!(svc.verify_turn_token("brg_not_a_lease_token").is_none());
        assert!(svc.verify_turn_token("blt_unknown").is_none());
    }

    #[tokio::test]
    async fn blocking_guard_queues_wakes_on_drop_and_broadcasts_events() {
        let svc = Arc::new(BuildLeaseService::new_for_test(4, 10.0, 1.0));
        let mut rx = svc.subscribe();

        let guard1 = svc
            .acquire_blocking(AcquireBuildLeaseRequest {
                project_slug: "alpha".into(),
                holder: "hub-verify".into(),
                label: "verify: unit".into(),
                units: Some(4),
                priority: Some(BuildPriority::High),
                pid: None,
                ttl_secs: None,
            })
            .await
            .expect("first guard");
        assert_eq!(guard1.granted_units(), 4);
        assert_eq!(guard1.nice_level(), 4);

        let ev = rx.try_recv().expect("acquire broadcast");
        assert!(matches!(ev, HubEvent::BuildLeasesUpdated(s) if s.used_units == 4));

        let svc_wait = Arc::clone(&svc);
        let waiter = tokio::spawn(async move {
            svc_wait
                .acquire_blocking(AcquireBuildLeaseRequest {
                    project_slug: "beta".into(),
                    holder: "hub-verify".into(),
                    label: "verify: lint".into(),
                    units: Some(4),
                    priority: Some(BuildPriority::Normal),
                    pid: None,
                    ttl_secs: None,
                })
                .await
        });

        // Give waiter a moment to enqueue.
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(svc.snapshot().queued.len(), 1);

        drop(guard1);
        let guard2 = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("waiter should wake immediately on drop")
            .expect("task ok")
            .expect("second guard");
        assert_eq!(guard2.granted_units(), 4);
        assert_eq!(guard2.nice_level(), 10);
        drop(guard2);
        assert_eq!(svc.snapshot().used_units, 0);
    }

    #[tokio::test]
    async fn reap_and_tick_wakes_waiters_when_host_load_drops() {
        let load = Arc::new(Mutex::new(20.0_f64));
        let load_ref = Arc::clone(&load);
        let svc = Arc::new(BuildLeaseService::with_custom_sampler(
            4,
            10.0,
            8,
            move |cpus, wm| {
                let current = *load_ref.lock().unwrap();
                HostLoadMetrics {
                    cpu_count: cpus,
                    load_1m: current,
                    load_5m: current,
                    load_15m: current,
                    load_high_watermark: wm,
                    load_shedding: current > wm,
                }
            },
        ));

        // First lease runs under load-shedding cap (max 2 units); second queues due to host load.
        let r1 = svc.request(AcquireBuildLeaseRequest {
            project_slug: "alpha".into(),
            holder: "cli".into(),
            label: "build 1".into(),
            units: Some(4),
            priority: Some(BuildPriority::Normal),
            pid: None,
            ttl_secs: None,
        });
        assert_eq!(r1.status, BuildLeaseAcquireStatus::Granted);
        assert_eq!(r1.granted_units, 2);

        let r2 = svc.request(AcquireBuildLeaseRequest {
            project_slug: "beta".into(),
            holder: "cli".into(),
            label: "build 2".into(),
            units: Some(2),
            priority: Some(BuildPriority::Normal),
            pid: None,
            ttl_secs: None,
        });
        assert_eq!(r2.status, BuildLeaseAcquireStatus::Queued);

        // Drop host load below watermark and run reaper tick -> second waiter should wake immediately!
        *load.lock().unwrap() = 2.0;
        let (_expired, granted) = svc.reap_and_tick();
        assert_eq!(granted, vec![r2.lease_id.clone()]);
        let after = svc.lookup(&r2.lease_id).expect("r2 active");
        assert_eq!(after.status, BuildLeaseAcquireStatus::Granted);
    }
}
