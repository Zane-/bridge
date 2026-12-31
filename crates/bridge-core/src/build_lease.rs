//! Hub resource & build-lease priority queue data model and pure scheduler.
//!
//! Coordinates concurrent heavy build/test commands across projects on a shared host:
//! - Assigns per-project [`BuildPriority`] (`high`, `normal`, `low`) with corresponding OS
//!   `nice` levels (`+4`, `+10`, `+15`) so the Hub itself at `nice 0` never starves.
//! - Runs a deterministic [`BuildLeaseScheduler`] state machine with priority ordering,
//!   anti-starvation aging, backfill protection for large high-priority builds, and
//!   host-load shedding when CPU load exceeds the high watermark.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

use crate::error::BridgeError;
use crate::time::format_timestamp;

/// Default build units requested when a caller omits `units`.
pub const DEFAULT_BUILD_LEASE_UNITS: usize = 4;

/// Default lease TTL in seconds before an un-heartbeated lease is reaped.
pub const DEFAULT_BUILD_LEASE_TTL_SECS: u64 = 90;

/// Maximum allowed lease TTL in seconds.
pub const MAX_BUILD_LEASE_TTL_SECS: u64 = 600;

/// Minimum allowed lease TTL in seconds.
pub const MIN_BUILD_LEASE_TTL_SECS: u64 = 15;

/// Seconds a queued waiter must wait before its effective priority bumps by one tier
/// (10 minutes, anti-starvation).
pub const BUILD_LEASE_AGING_BUMP_SECS: u64 = 600;

/// Grace window in seconds during which smaller lower-priority waiters may backfill
/// around a larger head-of-line waiter before the head is protected from starvation.
pub const BUILD_LEASE_BACKFILL_HEAD_GRACE_SECS: u64 = 60;

/// Seconds without a `/wait` poll before a non-in-process queued waiter is reaped as stale
/// (well above the 25-second long-poll interval).
pub const QUEUED_WAITER_STALE_SECS: i64 = 75;

/// Seconds an explicitly cancelled queued lease ID is remembered so `/wait` can return `410 Gone`.
const RECENTLY_CANCELLED_RETENTION_SECS: i64 = 300;

/// Maximum number of recently cancelled lease IDs retained in memory.
const MAX_RECENTLY_CANCELLED: usize = 512;

/// Default fallback high-watermark load average if an invalid non-positive value is supplied.
const FALLBACK_LOAD_HIGH_WATERMARK: f64 = 4.0;

/// Computes the default build pool capacity for a host with `cpu_count` logical CPUs.
///
/// Reserves roughly one-third of host cores as headroom for the Hub, OS, and UI
/// (e.g. `12` cores -> `8` units), with a minimum of `2` units.
#[must_use]
pub const fn default_pool_capacity(cpu_count: usize) -> usize {
    let target = cpu_count.saturating_mul(2) / 3;
    if target < 2 { 2 } else { target }
}

/// Computes the default 1-minute load average high watermark for load shedding.
///
/// Uses `1.25 * cpu_count` clamped to at least `4.0` (e.g. `12` cores -> `15.0`).
#[must_use]
pub fn default_load_high_watermark(cpu_count: usize) -> f64 {
    let cores = u32::try_from(cpu_count).map_or(f64::from(u32::MAX), f64::from);
    (cores * 1.25).max(FALLBACK_LOAD_HIGH_WATERMARK)
}

/// Per-project build queue priority and CPU niceness tier.
///
/// Variants are declared from lowest to highest priority so derived `PartialOrd`/`Ord`
/// agrees with [`Self::queue_rank`] (`Low < Normal < High`).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum BuildPriority {
    /// Background or lower-urgency project builds (`nice +15`).
    Low,
    /// Standard project build priority (`nice +10`).
    #[default]
    Normal,
    /// Primary or latency-sensitive project builds (`nice +4`).
    High,
}

impl BuildPriority {
    /// Canonical lowercase string identifier (`"high"`, `"normal"`, `"low"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Normal => "normal",
            Self::Low => "low",
        }
    }

    /// Parses a build priority case-insensitively, ignoring surrounding whitespace.
    #[must_use]
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "high" => Some(Self::High),
            "normal" => Some(Self::Normal),
            "low" => Some(Self::Low),
            _ => None,
        }
    }

    /// Numeric priority rank used for queue ordering (`High => 3`, `Normal => 2`, `Low => 1`).
    #[must_use]
    pub const fn queue_rank(self) -> u8 {
        match self {
            Self::High => 3,
            Self::Normal => 2,
            Self::Low => 1,
        }
    }

    /// Target POSIX `nice` increment (`>= 4` so the Hub at `nice 0` never starves).
    #[must_use]
    pub const fn nice_level(self) -> i32 {
        match self {
            Self::High => 4,
            Self::Normal => 10,
            Self::Low => 15,
        }
    }
}

impl fmt::Display for BuildPriority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for BuildPriority {
    type Err = BridgeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_str(s).ok_or_else(|| {
            BridgeError::InvalidInput(format!("unknown build priority: '{}'", s.trim()))
        })
    }
}

/// Reason a queued build-lease waiter has not yet been admitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildLeaseWaitReason {
    /// Available pool units are insufficient (or reserved for a waiting higher-priority head).
    PoolFull,
    /// Host 1-minute load average exceeds the configured high watermark.
    HostLoadHigh,
}

/// Outcome status returned when acquiring or polling a build lease.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildLeaseAcquireStatus {
    /// The lease is active and the caller may start running its build command.
    Granted,
    /// The lease is waiting in the priority queue.
    Queued,
}

/// Live host CPU load metrics evaluated by the scheduler.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct HostLoadMetrics {
    /// Number of logical CPU cores on the host.
    pub cpu_count: usize,
    /// 1-minute system load average.
    pub load_1m: f64,
    /// 5-minute system load average.
    pub load_5m: f64,
    /// 15-minute system load average.
    pub load_15m: f64,
    /// Configured 1-minute load threshold above which load shedding engages.
    pub load_high_watermark: f64,
    /// Whether load shedding is currently active (`load_1m > load_high_watermark`).
    pub load_shedding: bool,
}

/// An actively held build lease consuming pool units.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveBuildLease {
    /// Unique lease identifier.
    pub id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Holder identifier (e.g. agent or session handle).
    pub holder: String,
    /// Human-readable command or task label (e.g. `"cargo nextest"`).
    pub label: String,
    /// Pool units granted to this lease.
    pub units: usize,
    /// Configured build priority of the lease.
    pub priority: BuildPriority,
    /// POSIX `nice` increment applied to the build process.
    pub nice_level: i32,
    /// Optional OS process ID associated with the holder.
    #[serde(default)]
    pub pid: Option<u32>,
    /// RFC 3339 UTC timestamp when the lease was granted.
    pub acquired_at: String,
    /// RFC 3339 UTC timestamp of the latest heartbeat (or grant time).
    pub heartbeat_at: String,
    /// RFC 3339 UTC timestamp when the lease expires without another heartbeat.
    pub expires_at: String,
}

/// A waiting build lease request currently in the priority queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedBuildLease {
    /// Unique lease identifier.
    pub id: String,
    /// Owning project slug.
    pub project_slug: String,
    /// Holder identifier.
    pub holder: String,
    /// Human-readable command or task label.
    pub label: String,
    /// Clamped pool units requested by this waiter.
    pub units: usize,
    /// Configured priority when enqueued.
    pub priority: BuildPriority,
    /// Effective priority after anti-starvation aging at snapshot time.
    pub effective_priority: BuildPriority,
    /// 1-based queue position (`1` is next in line).
    pub position: usize,
    /// RFC 3339 UTC timestamp when the request entered the queue.
    pub enqueued_at: String,
    /// Reason this waiter is currently held.
    pub wait_reason: BuildLeaseWaitReason,
}

/// Point-in-time snapshot of the Hub build-lease pool, queue, and host load.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BuildLeaseSnapshot {
    /// Total build units in the pool.
    pub pool_capacity: usize,
    /// Units currently held by active leases.
    pub used_units: usize,
    /// Free units currently available (`pool_capacity - used_units`).
    pub available_units: usize,
    /// Host CPU load metrics evaluated for this snapshot.
    pub host: HostLoadMetrics,
    /// Currently active build leases.
    pub active: Vec<ActiveBuildLease>,
    /// Queued waiters in scheduling order.
    pub queued: Vec<QueuedBuildLease>,
    /// RFC 3339 UTC timestamp when this snapshot was produced.
    pub updated_at: String,
}

/// Request payload to acquire a build lease.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcquireBuildLeaseRequest {
    /// Owning project slug.
    pub project_slug: String,
    /// Holder identifier (e.g. agent handle or runner ID).
    pub holder: String,
    /// Short command or build label.
    pub label: String,
    /// Desired build units (defaults to [`DEFAULT_BUILD_LEASE_UNITS`], clamped to `1..=pool_capacity`).
    #[serde(default)]
    pub units: Option<usize>,
    /// Requested priority (defaults to [`BuildPriority::Normal`]).
    #[serde(default)]
    pub priority: Option<BuildPriority>,
    /// Optional OS process ID of the caller.
    #[serde(default)]
    pub pid: Option<u32>,
    /// Desired lease TTL in seconds (clamped to `MIN_BUILD_LEASE_TTL_SECS..=MAX_BUILD_LEASE_TTL_SECS`).
    #[serde(default)]
    pub ttl_secs: Option<u64>,
}

/// Response returned when acquiring or looking up a build lease.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AcquireBuildLeaseResponse {
    /// Whether the lease is granted or queued.
    pub status: BuildLeaseAcquireStatus,
    /// Unique lease identifier.
    pub lease_id: String,
    /// Granted pool units (`0` while queued).
    pub granted_units: usize,
    /// Target POSIX `nice` increment for the build process.
    pub nice_level: i32,
    /// Configured priority of the lease.
    pub priority: BuildPriority,
    /// 1-based queue position when `status == Queued`, else `None`.
    #[serde(default)]
    pub position: Option<usize>,
    /// Wait reason when `status == Queued`, else `None`.
    #[serde(default)]
    pub wait_reason: Option<BuildLeaseWaitReason>,
    /// Current pool snapshot after applying the request or lookup.
    pub snapshot: BuildLeaseSnapshot,
}

#[derive(Debug, Clone)]
struct ActiveEntry {
    id: String,
    project_slug: String,
    holder: String,
    label: String,
    units: usize,
    priority: BuildPriority,
    nice_level: i32,
    pid: Option<u32>,
    ttl_secs: u64,
    acquired_at: Timestamp,
    heartbeat_at: Timestamp,
    expires_at: Timestamp,
}

impl ActiveEntry {
    fn to_dto(&self) -> ActiveBuildLease {
        ActiveBuildLease {
            id: self.id.clone(),
            project_slug: self.project_slug.clone(),
            holder: self.holder.clone(),
            label: self.label.clone(),
            units: self.units,
            priority: self.priority,
            nice_level: self.nice_level,
            pid: self.pid,
            acquired_at: format_timestamp(self.acquired_at),
            heartbeat_at: format_timestamp(self.heartbeat_at),
            expires_at: format_timestamp(self.expires_at),
        }
    }
}

#[derive(Debug, Clone)]
struct QueuedEntry {
    id: String,
    seq: u64,
    project_slug: String,
    holder: String,
    label: String,
    requested_units: usize,
    priority: BuildPriority,
    pid: Option<u32>,
    ttl_secs: u64,
    enqueued_at: Timestamp,
    last_seen_at: Timestamp,
    in_process: bool,
}

impl QueuedEntry {
    fn effective_priority(&self, now: Timestamp) -> BuildPriority {
        let waited = waited_secs(self.enqueued_at, now);
        let bumps = waited / BUILD_LEASE_AGING_BUMP_SECS;
        match (self.priority, bumps) {
            (BuildPriority::Low, 0) => BuildPriority::Low,
            (BuildPriority::Low, 1) | (BuildPriority::Normal, 0) => BuildPriority::Normal,
            (BuildPriority::Low | BuildPriority::Normal | BuildPriority::High, _) => {
                BuildPriority::High
            }
        }
    }

    fn activate(self, units: usize, now: Timestamp) -> ActiveEntry {
        let expires_at = add_secs_saturating(now, self.ttl_secs);
        ActiveEntry {
            id: self.id,
            project_slug: self.project_slug,
            holder: self.holder,
            label: self.label,
            units,
            priority: self.priority,
            nice_level: self.priority.nice_level(),
            pid: self.pid,
            ttl_secs: self.ttl_secs,
            acquired_at: now,
            heartbeat_at: now,
            expires_at,
        }
    }
}

/// Pure, deterministic priority scheduler for Hub build leases.
///
/// Every time- or host-dependent method accepts explicit `now: jiff::Timestamp` and
/// [`HostLoadMetrics`] values so the scheduler performs no I/O and can be exhaustively
/// unit-tested without sleeps.
#[derive(Debug, Clone)]
pub struct BuildLeaseScheduler {
    pool_capacity: usize,
    load_high_watermark: f64,
    next_seq: u64,
    active: Vec<ActiveEntry>,
    queued: Vec<QueuedEntry>,
    recently_cancelled: BTreeMap<String, Timestamp>,
}

impl BuildLeaseScheduler {
    /// Creates a new scheduler with the given unit capacity and 1-minute load high watermark.
    ///
    /// `pool_capacity` is clamped to at least `1`; non-finite or non-positive watermarks fall
    /// back to `4.0`.
    #[must_use]
    pub fn new(pool_capacity: usize, load_high_watermark: f64) -> Self {
        let watermark = if load_high_watermark.is_finite() && load_high_watermark > 0.0 {
            load_high_watermark
        } else {
            FALLBACK_LOAD_HIGH_WATERMARK
        };
        Self {
            pool_capacity: pool_capacity.max(1),
            load_high_watermark: watermark,
            next_seq: 0,
            active: Vec::new(),
            queued: Vec::new(),
            recently_cancelled: BTreeMap::new(),
        }
    }

    /// Returns the configured pool unit capacity.
    #[must_use]
    pub const fn pool_capacity(&self) -> usize {
        self.pool_capacity
    }

    /// Returns the configured 1-minute load high watermark.
    #[must_use]
    pub const fn load_high_watermark(&self) -> f64 {
        self.load_high_watermark
    }

    /// Returns total units currently consumed by active leases.
    #[must_use]
    pub fn used_units(&self) -> usize {
        self.active.iter().map(|entry| entry.units).sum()
    }

    /// Returns free units currently available in the pool.
    #[must_use]
    pub fn available_units(&self) -> usize {
        self.pool_capacity.saturating_sub(self.used_units())
    }

    /// Returns `true` when `host.load_1m` exceeds the scheduler's high watermark.
    #[must_use]
    pub fn is_load_shedding(&self, host: HostLoadMetrics) -> bool {
        host.load_1m > self.load_high_watermark
    }

    /// Submits a new external build lease request, immediately granting it if admission rules
    /// allow or placing it in the priority queue.
    ///
    /// Returns `(response, newly_granted_ids)`, where `newly_granted_ids` lists every lease
    /// promoted to active during this call (including `response.lease_id` if granted now, plus
    /// any previously queued waiters promoted due to recovered host load or priority aging).
    pub fn request(
        &mut self,
        req: AcquireBuildLeaseRequest,
        now: Timestamp,
        host: HostLoadMetrics,
    ) -> (AcquireBuildLeaseResponse, Vec<String>) {
        self.request_with_origin(req, now, host, false)
    }

    /// Submits a new build lease request tagged with whether the waiter lives in-process.
    ///
    /// In-process waiters (`in_process = true`) have RAII drop guards and are exempt from
    /// [`QUEUED_WAITER_STALE_SECS`] poll-timeout reaping.
    ///
    /// Returns `(response, newly_granted_ids)`.
    pub fn request_with_origin(
        &mut self,
        req: AcquireBuildLeaseRequest,
        now: Timestamp,
        host: HostLoadMetrics,
        in_process: bool,
    ) -> (AcquireBuildLeaseResponse, Vec<String>) {
        let priority = req.priority.unwrap_or_default();
        let requested_units = req
            .units
            .unwrap_or(DEFAULT_BUILD_LEASE_UNITS)
            .clamp(1, self.pool_capacity);
        let ttl_secs = clamp_ttl(req.ttl_secs.unwrap_or(DEFAULT_BUILD_LEASE_TTL_SECS));

        self.next_seq = self.next_seq.saturating_add(1);
        let seq = self.next_seq;
        let id = format!("bl-{seq}");

        self.queued.push(QueuedEntry {
            id: id.clone(),
            seq,
            project_slug: trim_owned(req.project_slug),
            holder: trim_owned(req.holder),
            label: trim_owned(req.label),
            requested_units,
            priority,
            pid: req.pid,
            ttl_secs,
            enqueued_at: now,
            last_seen_at: now,
            in_process,
        });

        let newly_granted = self.schedule(now, host);
        let snapshot = self.snapshot(now, host);
        let response = response_from_snapshot(&id, priority, snapshot);
        (response, newly_granted)
    }

    /// Marks an existing queued waiter as owned by an in-process guard so it is exempt from
    /// stale poll reaping. Returns `true` if `lease_id` is currently queued.
    pub fn mark_in_process(&mut self, lease_id: &str) -> bool {
        let Some(entry) = self.queued.iter_mut().find(|e| e.id == lease_id) else {
            return false;
        };
        entry.in_process = true;
        true
    }

    /// Refreshes `last_seen_at` for a queued waiter (called on each `/wait` poll).
    ///
    /// Returns `true` if `lease_id` is currently queued.
    pub fn touch_waiter(&mut self, lease_id: &str, now: Timestamp) -> bool {
        let Some(entry) = self.queued.iter_mut().find(|e| e.id == lease_id) else {
            return false;
        };
        if now > entry.last_seen_at {
            entry.last_seen_at = now;
        }
        true
    }

    /// Returns `(project_slug, holder)` for any active or queued lease, or `None` if unknown.
    #[must_use]
    pub fn lease_owner(&self, lease_id: &str) -> Option<(String, String)> {
        if let Some(entry) = self.active.iter().find(|e| e.id == lease_id) {
            return Some((entry.project_slug.clone(), entry.holder.clone()));
        }
        self.queued
            .iter()
            .find(|e| e.id == lease_id)
            .map(|entry| (entry.project_slug.clone(), entry.holder.clone()))
    }

    /// Returns `true` if `lease_id` was explicitly cancelled while queued within the retention window.
    #[must_use]
    pub fn was_recently_cancelled(&self, lease_id: &str, now: Timestamp) -> bool {
        self.recently_cancelled
            .get(lease_id)
            .is_some_and(|&cancelled_at| {
                now.duration_since(cancelled_at).as_secs() <= RECENTLY_CANCELLED_RETENTION_SECS
            })
    }

    /// Extends the expiry of an active lease and refreshes its `heartbeat_at` timestamp.
    ///
    /// Returns `None` if `lease_id` is unknown or not currently active.
    pub fn heartbeat(
        &mut self,
        lease_id: &str,
        now: Timestamp,
        ttl_secs: Option<u64>,
    ) -> Option<ActiveBuildLease> {
        let entry = self.active.iter_mut().find(|e| e.id == lease_id)?;
        let effective_ttl = ttl_secs.map_or(entry.ttl_secs, clamp_ttl);
        entry.ttl_secs = effective_ttl;
        entry.heartbeat_at = now;
        entry.expires_at = add_secs_saturating(now, effective_ttl);
        Some(entry.to_dto())
    }

    /// Releases an active lease or cancels a queued waiter, then schedules eligible waiters.
    ///
    /// Removing a queued waiter records its ID in the bounded recently-cancelled table so
    /// `/wait` callers can distinguish an explicit cancel from an unknown ID.
    ///
    /// Returns `(released, newly_granted_ids)`.
    pub fn release(
        &mut self,
        lease_id: &str,
        now: Timestamp,
        host: HostLoadMetrics,
    ) -> (bool, Vec<String>) {
        if let Some(idx) = self.active.iter().position(|e| e.id == lease_id) {
            self.active.remove(idx);
            let newly_granted = self.schedule(now, host);
            return (true, newly_granted);
        }
        if let Some(idx) = self.queued.iter().position(|e| e.id == lease_id) {
            let removed = self.queued.remove(idx);
            self.record_cancelled(removed.id, now);
            let newly_granted = self.schedule(now, host);
            return (true, newly_granted);
        }
        (false, Vec::new())
    }

    /// Evicts active leases whose `expires_at <= now` and non-in-process queued waiters whose
    /// `now - last_seen_at > QUEUED_WAITER_STALE_SECS`, prunes expired cancellation records,
    /// and then schedules eligible waiters.
    ///
    /// Returns `(expired_ids, newly_granted_ids)`.
    pub fn reap_expired(
        &mut self,
        now: Timestamp,
        host: HostLoadMetrics,
    ) -> (Vec<String>, Vec<String>) {
        let mut expired_ids = Vec::new();
        self.active.retain(|entry| {
            if entry.expires_at <= now {
                expired_ids.push(entry.id.clone());
                false
            } else {
                true
            }
        });
        self.queued.retain(|entry| {
            let stale = !entry.in_process
                && now.duration_since(entry.last_seen_at).as_secs() > QUEUED_WAITER_STALE_SECS;
            if stale {
                expired_ids.push(entry.id.clone());
                false
            } else {
                true
            }
        });
        self.prune_recently_cancelled(now);
        let newly_granted = self.schedule(now, host);
        (expired_ids, newly_granted)
    }

    /// Re-evaluates the queue against current time and host load, returning newly granted IDs.
    pub fn tick_schedule(&mut self, now: Timestamp, host: HostLoadMetrics) -> Vec<String> {
        self.schedule(now, host)
    }

    /// Looks up the current status of an active or queued lease without mutating scheduler state.
    #[must_use]
    pub fn lookup(
        &self,
        lease_id: &str,
        now: Timestamp,
        host: HostLoadMetrics,
    ) -> Option<AcquireBuildLeaseResponse> {
        let known = self.active.iter().any(|e| e.id == lease_id)
            || self.queued.iter().any(|e| e.id == lease_id);
        if !known {
            return None;
        }
        let snapshot = self.snapshot(now, host);
        Some(response_from_snapshot(
            lease_id,
            BuildPriority::Normal,
            snapshot,
        ))
    }

    /// Captures a deterministic snapshot of the pool, active leases, and sorted queue.
    #[must_use]
    pub fn snapshot(&self, now: Timestamp, host: HostLoadMetrics) -> BuildLeaseSnapshot {
        let used_units = self.used_units();
        let available_units = self.pool_capacity.saturating_sub(used_units);
        let load_shedding = self.is_load_shedding(host);
        let wait_reason = if load_shedding {
            BuildLeaseWaitReason::HostLoadHigh
        } else {
            BuildLeaseWaitReason::PoolFull
        };

        let mut ordered: Vec<&QueuedEntry> = self.queued.iter().collect();
        ordered.sort_by(|a, b| compare_queued(a, b, now));

        let queued = ordered
            .into_iter()
            .enumerate()
            .map(|(idx, entry)| QueuedBuildLease {
                id: entry.id.clone(),
                project_slug: entry.project_slug.clone(),
                holder: entry.holder.clone(),
                label: entry.label.clone(),
                units: entry.requested_units,
                priority: entry.priority,
                effective_priority: entry.effective_priority(now),
                position: idx + 1,
                enqueued_at: format_timestamp(entry.enqueued_at),
                wait_reason,
            })
            .collect();

        BuildLeaseSnapshot {
            pool_capacity: self.pool_capacity,
            used_units,
            available_units,
            host: HostLoadMetrics {
                load_high_watermark: self.load_high_watermark,
                load_shedding,
                ..host
            },
            active: self.active.iter().map(ActiveEntry::to_dto).collect(),
            queued,
            updated_at: format_timestamp(now),
        }
    }

    fn schedule(&mut self, now: Timestamp, host: HostLoadMetrics) -> Vec<String> {
        if self.queued.is_empty() {
            return Vec::new();
        }
        self.queued.sort_by(|a, b| compare_queued(a, b, now));

        if self.is_load_shedding(host) {
            return self.schedule_under_load_shedding(now, host);
        }
        self.schedule_normal(now)
    }

    fn schedule_under_load_shedding(
        &mut self,
        now: Timestamp,
        host: HostLoadMetrics,
    ) -> Vec<String> {
        if !self.active.is_empty() {
            return Vec::new();
        }
        let Some(top) = self.queued.first() else {
            return Vec::new();
        };
        let extreme_load = host.load_1m > self.load_high_watermark * 2.0;
        if extreme_load && top.effective_priority(now) != BuildPriority::High {
            return Vec::new();
        }

        let entry = self.queued.remove(0);
        let cap = (self.pool_capacity / 2).max(1);
        let granted_units = entry.requested_units.min(cap);
        let id = entry.id.clone();
        self.active.push(entry.activate(granted_units, now));
        vec![id]
    }

    fn schedule_normal(&mut self, now: Timestamp) -> Vec<String> {
        let mut granted = Vec::new();

        // Phase 1: admit from the head of the priority queue while the head fits.
        while let Some(head) = self.queued.first() {
            if head.requested_units > self.available_units() {
                break;
            }
            let entry = self.queued.remove(0);
            let units = entry.requested_units;
            let id = entry.id.clone();
            self.active.push(entry.activate(units, now));
            granted.push(id);
        }

        // Phase 2: controlled backfill when the blocking head does not fit.
        if self.queued.len() <= 1 || self.available_units() == 0 {
            return granted;
        }
        let head_priority = self.queued[0].effective_priority(now);
        let head_in_grace =
            waited_secs(self.queued[0].enqueued_at, now) < BUILD_LEASE_BACKFILL_HEAD_GRACE_SECS;

        let mut idx = 1;
        while idx < self.queued.len() && self.available_units() > 0 {
            let fits = self.queued[idx].requested_units <= self.available_units();
            let priority_ok =
                self.queued[idx].effective_priority(now) >= head_priority || head_in_grace;
            if fits && priority_ok {
                let entry = self.queued.remove(idx);
                let units = entry.requested_units;
                let id = entry.id.clone();
                self.active.push(entry.activate(units, now));
                granted.push(id);
            } else {
                idx += 1;
            }
        }

        granted
    }

    fn record_cancelled(&mut self, lease_id: String, now: Timestamp) {
        self.prune_recently_cancelled(now);
        self.recently_cancelled.insert(lease_id, now);
        while self.recently_cancelled.len() > MAX_RECENTLY_CANCELLED {
            let oldest_id = self
                .recently_cancelled
                .iter()
                .min_by_key(|(id, ts)| (**ts, (*id).as_str()))
                .map(|(id, _)| id.clone());
            let Some(evict) = oldest_id else {
                break;
            };
            self.recently_cancelled.remove(&evict);
        }
    }

    fn prune_recently_cancelled(&mut self, now: Timestamp) {
        self.recently_cancelled.retain(|_, &mut cancelled_at| {
            now.duration_since(cancelled_at).as_secs() <= RECENTLY_CANCELLED_RETENTION_SECS
        });
    }
}

fn compare_queued(a: &QueuedEntry, b: &QueuedEntry, now: Timestamp) -> std::cmp::Ordering {
    b.effective_priority(now)
        .queue_rank()
        .cmp(&a.effective_priority(now).queue_rank())
        .then_with(|| a.enqueued_at.cmp(&b.enqueued_at))
        .then_with(|| a.seq.cmp(&b.seq))
}

fn clamp_ttl(ttl_secs: u64) -> u64 {
    ttl_secs.clamp(MIN_BUILD_LEASE_TTL_SECS, MAX_BUILD_LEASE_TTL_SECS)
}

fn trim_owned(value: String) -> String {
    let trimmed = value.trim();
    if trimmed.len() == value.len() {
        value
    } else {
        trimmed.to_string()
    }
}

fn waited_secs(enqueued_at: Timestamp, now: Timestamp) -> u64 {
    let secs = now.duration_since(enqueued_at).as_secs();
    u64::try_from(secs).unwrap_or(0)
}

fn add_secs_saturating(base: Timestamp, secs: u64) -> Timestamp {
    let Ok(secs_i64) = i64::try_from(secs) else {
        return Timestamp::MAX;
    };
    base.checked_add(SignedDuration::from_secs(secs_i64))
        .unwrap_or(Timestamp::MAX)
}

fn response_from_snapshot(
    lease_id: &str,
    fallback_priority: BuildPriority,
    snapshot: BuildLeaseSnapshot,
) -> AcquireBuildLeaseResponse {
    if let Some(active) = snapshot.active.iter().find(|entry| entry.id == lease_id) {
        return AcquireBuildLeaseResponse {
            status: BuildLeaseAcquireStatus::Granted,
            lease_id: active.id.clone(),
            granted_units: active.units,
            nice_level: active.nice_level,
            priority: active.priority,
            position: None,
            wait_reason: None,
            snapshot,
        };
    }
    if let Some(queued) = snapshot.queued.iter().find(|entry| entry.id == lease_id) {
        return AcquireBuildLeaseResponse {
            status: BuildLeaseAcquireStatus::Queued,
            lease_id: queued.id.clone(),
            granted_units: 0,
            nice_level: queued.priority.nice_level(),
            priority: queued.priority,
            position: Some(queued.position),
            wait_reason: Some(queued.wait_reason),
            snapshot,
        };
    }
    AcquireBuildLeaseResponse {
        status: BuildLeaseAcquireStatus::Queued,
        lease_id: lease_id.to_string(),
        granted_units: 0,
        nice_level: fallback_priority.nice_level(),
        priority: fallback_priority,
        position: None,
        wait_reason: None,
        snapshot,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    fn ts(secs: i64) -> Timestamp {
        Timestamp::from_second(1_760_000_000 + secs).unwrap()
    }

    fn host_with_load(load_1m: f64) -> HostLoadMetrics {
        HostLoadMetrics {
            cpu_count: 12,
            load_1m,
            load_5m: load_1m,
            load_15m: load_1m,
            load_high_watermark: 15.0,
            load_shedding: load_1m > 15.0,
        }
    }

    fn make_req(
        project: &str,
        label: &str,
        units: Option<usize>,
        priority: Option<BuildPriority>,
    ) -> AcquireBuildLeaseRequest {
        AcquireBuildLeaseRequest {
            project_slug: project.to_string(),
            holder: format!("worker-{project}"),
            label: label.to_string(),
            units,
            priority,
            pid: Some(4242),
            ttl_secs: Some(90),
        }
    }

    #[test]
    fn build_priority_ordering_ranks_nice_and_parsing() {
        assert_eq!(BuildPriority::default(), BuildPriority::Normal);
        assert!(BuildPriority::Low < BuildPriority::Normal);
        assert!(BuildPriority::Normal < BuildPriority::High);

        assert_eq!(BuildPriority::High.as_str(), "high");
        assert_eq!(BuildPriority::Normal.as_str(), "normal");
        assert_eq!(BuildPriority::Low.as_str(), "low");

        assert_eq!(BuildPriority::parse_str("HIGH"), Some(BuildPriority::High));
        assert_eq!(
            BuildPriority::parse_str("  Normal "),
            Some(BuildPriority::Normal)
        );
        assert_eq!(BuildPriority::parse_str("low"), Some(BuildPriority::Low));
        assert_eq!(BuildPriority::parse_str("urgent"), None);

        assert_eq!(BuildPriority::High.queue_rank(), 3);
        assert_eq!(BuildPriority::Normal.queue_rank(), 2);
        assert_eq!(BuildPriority::Low.queue_rank(), 1);

        assert_eq!(BuildPriority::High.nice_level(), 4);
        assert_eq!(BuildPriority::Normal.nice_level(), 10);
        assert_eq!(BuildPriority::Low.nice_level(), 15);
        assert!(BuildPriority::High.nice_level() >= 4);

        assert_eq!(default_pool_capacity(12), 8);
        assert_eq!(default_pool_capacity(1), 2);
        assert!((default_load_high_watermark(12) - 15.0).abs() < f64::EPSILON);
        assert!((default_load_high_watermark(2) - 4.0).abs() < f64::EPSILON);
    }

    #[test]
    fn priority_ordering_grants_high_before_normal_before_low() {
        let mut sched = BuildLeaseScheduler::new(8, 15.0);
        let host = host_with_load(2.0);

        let (hold, granted) = sched.request(
            make_req("alpha", "full-build", Some(8), Some(BuildPriority::Normal)),
            ts(0),
            host,
        );
        assert_eq!(granted, vec![hold.lease_id.clone()]);
        assert_eq!(hold.granted_units, 8);

        let (low, g_low) = sched.request(
            make_req("low-proj", "low-build", Some(4), Some(BuildPriority::Low)),
            ts(1),
            host,
        );
        let (norm, g_norm) = sched.request(
            make_req(
                "norm-proj",
                "norm-build",
                Some(4),
                Some(BuildPriority::Normal),
            ),
            ts(2),
            host,
        );
        let (high, g_high) = sched.request(
            make_req(
                "high-proj",
                "high-build",
                Some(4),
                Some(BuildPriority::High),
            ),
            ts(3),
            host,
        );
        assert_eq!(g_low, Vec::<String>::new());
        assert_eq!(g_norm, Vec::<String>::new());
        assert_eq!(g_high, Vec::<String>::new());
        assert_eq!(high.position, Some(1));
        assert_eq!(high.wait_reason, Some(BuildLeaseWaitReason::PoolFull));

        let snap = sched.snapshot(ts(4), host);
        let ids: Vec<&str> = snap.queued.iter().map(|q| q.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                high.lease_id.as_str(),
                norm.lease_id.as_str(),
                low.lease_id.as_str()
            ]
        );

        let (released, woke) = sched.release(&hold.lease_id, ts(5), host);
        assert!(released);
        assert_eq!(woke, vec![high.lease_id.clone(), norm.lease_id.clone()]);
        assert_eq!(sched.used_units(), 8);

        let low_lookup = sched.lookup(&low.lease_id, ts(5), host).unwrap();
        assert_eq!(low_lookup.status, BuildLeaseAcquireStatus::Queued);
        assert_eq!(low_lookup.position, Some(1));
    }

    #[test]
    fn anti_starvation_aging_bumps_low_and_normal_waiters() {
        let mut sched = BuildLeaseScheduler::new(8, 15.0);
        let host = host_with_load(2.0);

        let (hold, _) = sched.request(
            make_req("alpha", "hold", Some(8), Some(BuildPriority::High)),
            ts(0),
            host,
        );
        let (old_low, _) = sched.request(
            make_req("gamma", "old-low", Some(8), Some(BuildPriority::Low)),
            ts(10),
            host,
        );
        let (old_normal, _) = sched.request(
            make_req("beta", "old-normal", Some(8), Some(BuildPriority::Normal)),
            ts(20),
            host,
        );
        let (fresh_high, _) = sched.request(
            make_req("alpha", "fresh-high", Some(8), Some(BuildPriority::High)),
            ts(615),
            host,
        );
        let (fresh_normal, _) = sched.request(
            make_req("beta", "fresh-normal", Some(8), Some(BuildPriority::Normal)),
            ts(616),
            host,
        );

        // At t=620: old_normal has waited 600s -> effective High (enqueued at t=20 < t=615 so ahead
        // of fresh_high!). old_low has waited 610s -> effective Normal (enqueued at t=10 < t=616 so
        // ahead of fresh_normal!).
        let snap = sched.snapshot(ts(620), host);
        let order: Vec<(&str, BuildPriority)> = snap
            .queued
            .iter()
            .map(|q| (q.id.as_str(), q.effective_priority))
            .collect();
        assert_eq!(
            order,
            vec![
                (old_normal.lease_id.as_str(), BuildPriority::High),
                (fresh_high.lease_id.as_str(), BuildPriority::High),
                (old_low.lease_id.as_str(), BuildPriority::Normal),
                (fresh_normal.lease_id.as_str(), BuildPriority::Normal),
            ]
        );

        let (_, woke) = sched.release(&hold.lease_id, ts(620), host);
        assert_eq!(woke, vec![old_normal.lease_id]);
    }

    #[test]
    fn load_shedding_holds_when_active_and_caps_single_lease_when_idle() {
        let mut sched = BuildLeaseScheduler::new(8, 15.0);
        let high_load = host_with_load(18.0); // > 15.0, <= 30.0

        // Idle pool under moderate high load: allows at most ONE lease capped to pool_capacity / 2.
        let (first, granted_first) = sched.request(
            make_req("alpha", "compile", Some(8), Some(BuildPriority::Normal)),
            ts(0),
            high_load,
        );
        assert_eq!(granted_first, vec![first.lease_id.clone()]);
        assert_eq!(first.status, BuildLeaseAcquireStatus::Granted);
        assert_eq!(first.granted_units, 4);
        assert!(first.snapshot.host.load_shedding);

        // Second request must be held as HostLoadHigh even though 4 units remain unused.
        let (second, granted_second) = sched.request(
            make_req("beta", "test", Some(2), Some(BuildPriority::High)),
            ts(5),
            high_load,
        );
        assert_eq!(granted_second, Vec::<String>::new());
        assert_eq!(second.status, BuildLeaseAcquireStatus::Queued);
        assert_eq!(second.wait_reason, Some(BuildLeaseWaitReason::HostLoadHigh));

        // Once host load recovers below watermark, tick_schedule wakes the waiter.
        let woke = sched.tick_schedule(ts(10), host_with_load(6.0));
        assert_eq!(woke, vec![second.lease_id]);
    }

    #[test]
    fn extreme_external_load_blocks_normal_but_allows_one_capped_high_lease() {
        let mut sched = BuildLeaseScheduler::new(8, 15.0);
        let extreme = host_with_load(32.0); // > 2 * 15.0

        let (normal, granted_normal) = sched.request(
            make_req("beta", "bg-test", Some(4), Some(BuildPriority::Normal)),
            ts(0),
            extreme,
        );
        assert_eq!(granted_normal, Vec::<String>::new());
        assert_eq!(normal.status, BuildLeaseAcquireStatus::Queued);
        assert_eq!(normal.wait_reason, Some(BuildLeaseWaitReason::HostLoadHigh));
        assert_eq!(sched.used_units(), 0);

        // A High-priority build can still make single-lease capped forward progress.
        let (high, granted_high) = sched.request(
            make_req("alpha", "urgent", Some(8), Some(BuildPriority::High)),
            ts(5),
            extreme,
        );
        assert_eq!(granted_high, vec![high.lease_id.clone()]);
        assert_eq!(high.granted_units, 4);
        assert_eq!(high.nice_level, 4);

        // A second High build is still held while the first is active under load shedding.
        let (high2, granted_high2) = sched.request(
            make_req("alpha", "urgent-2", Some(2), Some(BuildPriority::High)),
            ts(6),
            extreme,
        );
        assert_eq!(granted_high2, Vec::<String>::new());
        assert_eq!(high2.wait_reason, Some(BuildLeaseWaitReason::HostLoadHigh));
    }

    #[test]
    fn backfill_respects_head_grace_and_prevents_high_priority_starvation() {
        let mut sched = BuildLeaseScheduler::new(8, 15.0);
        let host = host_with_load(2.0);

        // Hold 4 of 8 units -> 4 units available.
        let (active, _) = sched.request(
            make_req("alpha", "holder", Some(4), Some(BuildPriority::Normal)),
            ts(0),
            host,
        );
        // Large High build (6u) blocks at the head of the queue at t=10.
        let (big_high, g_big) = sched.request(
            make_req("alpha", "big-high", Some(6), Some(BuildPriority::High)),
            ts(10),
            host,
        );
        assert_eq!(g_big, Vec::<String>::new());

        // At t=30 (head waited 20s < 60s): small Normal job (2u) may backfill into spare 4u.
        let (small_early, g_early) = sched.request(
            make_req("beta", "lint", Some(2), Some(BuildPriority::Normal)),
            ts(30),
            host,
        );
        assert_eq!(g_early, vec![small_early.lease_id.clone()]);
        assert_eq!(sched.available_units(), 2);

        // At t=75 (head waited 65s >= 60s): small Normal job (2u) must NOT backfill ahead of big_high!
        let (small_late, g_late) = sched.request(
            make_req("beta", "lint-2", Some(2), Some(BuildPriority::Normal)),
            ts(75),
            host,
        );
        assert_eq!(g_late, Vec::<String>::new());
        assert_eq!(small_late.status, BuildLeaseAcquireStatus::Queued);

        // Another High job (2u) has effective_priority >= head -> still allowed to backfill!
        let (small_high, g_small_high) = sched.request(
            make_req("alpha", "quick-high", Some(2), Some(BuildPriority::High)),
            ts(76),
            host,
        );
        assert_eq!(g_small_high, vec![small_high.lease_id.clone()]);
        assert_eq!(sched.available_units(), 0);

        // Releasing active + small_early + small_high frees 8u -> big_high wakes before small_late.
        let _ = sched.release(&active.lease_id, ts(80), host);
        let (_, woke_after_early) = sched.release(&small_early.lease_id, ts(81), host);
        assert_eq!(woke_after_early, vec![big_high.lease_id]);
        let (_, woke_after_small_high) = sched.release(&small_high.lease_id, ts(82), host);
        assert_eq!(woke_after_small_high, vec![small_late.lease_id]);
    }

    #[test]
    fn unit_clamping_heartbeat_extension_and_ttl_reap_wake_waiter() {
        let mut sched = BuildLeaseScheduler::new(8, 15.0);
        let host = host_with_load(1.0);

        // Oversized request (12u) is clamped to pool_capacity (8u) and never deadlocks.
        let (first, granted) = sched.request(
            AcquireBuildLeaseRequest {
                project_slug: "alpha".to_string(),
                holder: "worker-1".to_string(),
                label: "workspace-test".to_string(),
                units: Some(12),
                priority: Some(BuildPriority::Normal),
                pid: Some(100),
                ttl_secs: Some(30),
            },
            ts(0),
            host,
        );
        assert_eq!(granted, vec![first.lease_id.clone()]);
        assert_eq!(first.granted_units, 8);

        // Zero-unit request clamps to 1u and queues behind full pool.
        let (waiter, g_waiter) = sched.request(
            make_req("beta", "tiny", Some(0), Some(BuildPriority::Normal)),
            ts(5),
            host,
        );
        assert_eq!(g_waiter, Vec::<String>::new());
        assert_eq!(waiter.snapshot.queued[0].units, 1);

        // Heartbeat at t=25 extends expiry to t=85 (ttl=60).
        let renewed = sched.heartbeat(&first.lease_id, ts(25), Some(60)).unwrap();
        assert_eq!(renewed.expires_at, format_timestamp(ts(85)));

        // Reaping at t=50 (past original t=30, before extended t=85) keeps lease alive; waiter polls.
        assert!(sched.touch_waiter(&waiter.lease_id, ts(50)));
        let (expired_early, woke_early) = sched.reap_expired(ts(50), host);
        assert_eq!(expired_early, Vec::<String>::new());
        assert_eq!(woke_early, Vec::<String>::new());

        // Reaping at t=85 expires first lease and automatically grants the queued waiter.
        let (expired, woke) = sched.reap_expired(ts(85), host);
        assert_eq!(expired, vec![first.lease_id.clone()]);
        assert_eq!(woke, vec![waiter.lease_id.clone()]);
        assert!(sched.heartbeat(&first.lease_id, ts(86), None).is_none());

        let active_waiter = sched.lookup(&waiter.lease_id, ts(86), host).unwrap();
        assert_eq!(active_waiter.status, BuildLeaseAcquireStatus::Granted);
        assert_eq!(active_waiter.granted_units, 1);
    }

    #[test]
    fn cancelling_queued_waiter_via_release_unblocks_smaller_follower() {
        let mut sched = BuildLeaseScheduler::new(8, 15.0);
        let host = host_with_load(1.0);

        let _ = sched.request(
            make_req("alpha", "active-4u", Some(4), Some(BuildPriority::Normal)),
            ts(0),
            host,
        );
        let (big_head, _) = sched.request(
            make_req("alpha", "big-6u", Some(6), Some(BuildPriority::High)),
            ts(0),
            host,
        );
        let (small_tail, g_tail) = sched.request(
            make_req("beta", "small-4u", Some(4), Some(BuildPriority::Low)),
            ts(70),
            host,
        );
        assert_eq!(g_tail, Vec::<String>::new());

        // Cancelling the blocking head lets small_tail immediately start.
        let (released, woke) = sched.release(&big_head.lease_id, ts(71), host);
        assert!(released);
        assert_eq!(woke, vec![small_tail.lease_id]);
    }

    #[test]
    fn request_returns_other_promoted_waiters_when_load_recovers() {
        let mut sched = BuildLeaseScheduler::new(8, 15.0);
        let high_load = host_with_load(18.0);
        let normal_load = host_with_load(3.0);

        let (first, g1) = sched.request(
            make_req("alpha", "active-4u", Some(4), Some(BuildPriority::Normal)),
            ts(0),
            high_load,
        );
        assert_eq!(g1, vec![first.lease_id.clone()]);

        // Waiter queued because host load is high even though 4u are free.
        let (queued, g2) = sched.request(
            make_req("beta", "waiting-2u", Some(2), Some(BuildPriority::Normal)),
            ts(2),
            high_load,
        );
        assert_eq!(g2, Vec::<String>::new());
        assert_eq!(queued.status, BuildLeaseAcquireStatus::Queued);

        // Load drops before reaper tick; a third request promotes both the earlier waiter and itself.
        let (third, newly_granted) = sched.request(
            make_req("gamma", "arriving-2u", Some(2), Some(BuildPriority::Normal)),
            ts(5),
            normal_load,
        );
        assert_eq!(third.status, BuildLeaseAcquireStatus::Granted);
        assert_eq!(
            newly_granted,
            vec![queued.lease_id.clone(), third.lease_id.clone()]
        );
    }

    #[test]
    fn stale_queued_waiters_reap_while_touched_and_in_process_waiters_survive() {
        let mut sched = BuildLeaseScheduler::new(8, 15.0);
        let host = host_with_load(1.0);

        // Hold 4u with a long TTL so active lease does not expire during this test.
        let (active, _) = sched.request(
            AcquireBuildLeaseRequest {
                project_slug: "alpha".to_string(),
                holder: "worker-alpha".to_string(),
                label: "hold-4u".to_string(),
                units: Some(4),
                priority: Some(BuildPriority::Normal),
                pid: Some(10),
                ttl_secs: Some(600),
            },
            ts(0),
            host,
        );

        // External waiter that stops polling (simulates SIGKILLed CLI).
        let (stale_head, _) = sched.request(
            make_req("alpha", "dead-6u", Some(6), Some(BuildPriority::High)),
            ts(0),
            host,
        );
        // External waiter that keeps polling via touch_waiter.
        let (fresh_ext, _) = sched.request(
            make_req("beta", "polled-6u", Some(6), Some(BuildPriority::Normal)),
            ts(0),
            host,
        );
        // In-process waiter (RAII guard) is exempt from stale poll reaping.
        let (in_proc, _) = sched.request_with_origin(
            make_req("gamma", "verify-6u", Some(6), Some(BuildPriority::Low)),
            ts(0),
            host,
            true,
        );
        // Another external waiter marked in-process post-hoc, plus a 4u follower blocked behind head.
        let (marked, _) = sched.request(
            make_req("delta", "marked-6u", Some(6), Some(BuildPriority::Low)),
            ts(0),
            host,
        );
        assert!(sched.mark_in_process(&marked.lease_id));
        let (follower, _) = sched.request(
            make_req("beta", "small-4u", Some(4), Some(BuildPriority::Low)),
            ts(65),
            host,
        );
        assert_eq!(follower.status, BuildLeaseAcquireStatus::Queued);

        // Poll fresh_ext and follower at t=65 so they stay fresh at t=76.
        assert!(sched.touch_waiter(&fresh_ext.lease_id, ts(65)));
        assert!(sched.touch_waiter(&follower.lease_id, ts(65)));
        assert!(!sched.touch_waiter(&active.lease_id, ts(65)));

        // At exact boundary t=75 (75 <= 75), stale_head is still retained.
        let (exp_at_75, _) = sched.reap_expired(ts(75), host);
        assert_eq!(exp_at_75, Vec::<String>::new());

        // At t=76 (> 75s without poll), only stale_head is reaped; fresh_ext, in_proc, marked stay.
        let (expired, woke) = sched.reap_expired(ts(76), host);
        assert_eq!(expired, vec![stale_head.lease_id.clone()]);
        assert_eq!(woke, Vec::<String>::new()); // fresh_ext (6u, waited 76s) now blocks low follower
        assert!(sched.lookup(&stale_head.lease_id, ts(76), host).is_none());
        assert!(!sched.was_recently_cancelled(&stale_head.lease_id, ts(76)));
        assert!(sched.lookup(&fresh_ext.lease_id, ts(76), host).is_some());
        assert!(sched.lookup(&in_proc.lease_id, ts(76), host).is_some());
        assert!(sched.lookup(&marked.lease_id, ts(76), host).is_some());

        // Advance well past 75s again: fresh_ext goes stale too, while in_proc & marked survive.
        let (expired2, _) = sched.reap_expired(ts(200), host);
        assert!(expired2.contains(&fresh_ext.lease_id));
        assert!(expired2.contains(&follower.lease_id));
        assert!(sched.lookup(&in_proc.lease_id, ts(200), host).is_some());
        assert!(sched.lookup(&marked.lease_id, ts(200), host).is_some());
    }

    #[test]
    fn lease_owner_and_was_recently_cancelled_track_lifecycle() {
        let mut sched = BuildLeaseScheduler::new(8, 15.0);
        let host = host_with_load(1.0);

        let (active, _) = sched.request(
            make_req("alpha", "active-8u", Some(8), Some(BuildPriority::Normal)),
            ts(0),
            host,
        );
        let (queued, _) = sched.request(
            make_req("beta", "queued-4u", Some(4), Some(BuildPriority::Normal)),
            ts(1),
            host,
        );

        assert_eq!(
            sched.lease_owner(&active.lease_id),
            Some(("alpha".to_string(), "worker-alpha".to_string()))
        );
        assert_eq!(
            sched.lease_owner(&queued.lease_id),
            Some(("beta".to_string(), "worker-beta".to_string()))
        );
        assert_eq!(sched.lease_owner("bl-unknown"), None);

        // Explicitly cancelling a queued waiter records it in recently_cancelled for 300s.
        let (cancelled, _) = sched.release(&queued.lease_id, ts(10), host);
        assert!(cancelled);
        assert_eq!(sched.lease_owner(&queued.lease_id), None);
        assert!(sched.was_recently_cancelled(&queued.lease_id, ts(10)));
        assert!(sched.was_recently_cancelled(&queued.lease_id, ts(310)));
        assert!(!sched.was_recently_cancelled(&queued.lease_id, ts(311)));

        // Reaping past 300s prunes the cancellation entry cleanly.
        let _ = sched.reap_expired(ts(311), host);
        assert!(!sched.was_recently_cancelled(&queued.lease_id, ts(10)));

        // Releasing an active lease normally does NOT mark it as a cancelled waiter.
        let (active2, _) = sched.request(
            make_req("alpha", "active-2", Some(4), Some(BuildPriority::Normal)),
            ts(320),
            host,
        );
        let (released, _) = sched.release(&active2.lease_id, ts(325), host);
        assert!(released);
        assert!(!sched.was_recently_cancelled(&active2.lease_id, ts(325)));
    }

    #[test]
    fn wire_dtos_and_hub_event_serde_round_trip() {
        let mut sched = BuildLeaseScheduler::new(8, 15.0);
        let host = host_with_load(3.5);

        let minimal_req: AcquireBuildLeaseRequest = serde_json::from_str(
            r#"{"project_slug":"alpha","holder":"agent-1","label":"cargo test"}"#,
        )
        .unwrap();
        assert_eq!(minimal_req.units, None);
        assert_eq!(minimal_req.priority, None);
        assert_eq!(minimal_req.pid, None);
        assert_eq!(minimal_req.ttl_secs, None);

        let (resp, granted) = sched.request(minimal_req, ts(0), host);
        assert_eq!(granted, vec![resp.lease_id.clone()]);
        assert_eq!(resp.granted_units, DEFAULT_BUILD_LEASE_UNITS);
        assert_eq!(resp.priority, BuildPriority::Normal);
        assert_eq!(resp.nice_level, 10);

        let encoded_resp = serde_json::to_string(&resp).unwrap();
        let decoded_resp: AcquireBuildLeaseResponse = serde_json::from_str(&encoded_resp).unwrap();
        assert_eq!(decoded_resp, resp);

        let event = crate::HubEvent::BuildLeasesUpdated(resp.snapshot);
        assert_eq!(event.event_name(), "build_leases_updated");
        assert_eq!(event.project_slug(), None);

        let event_json = serde_json::to_value(&event).unwrap();
        assert_eq!(event_json["type"], "build_leases_updated");
        assert!(event_json.get("data").is_some());
        let decoded_event: crate::HubEvent = serde_json::from_value(event_json).unwrap();
        assert_eq!(decoded_event, event);

        assert_eq!(
            "high".parse::<BuildPriority>().unwrap(),
            BuildPriority::High
        );
        assert_eq!(BuildPriority::Low.to_string(), "low");
        assert!("bogus".parse::<BuildPriority>().is_err());
    }
}
