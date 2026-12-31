//! Host memory-pressure admission control for the Bridge MCP server.
//!
//! Samples host RAM utilization and OS memory pressure using 100% safe Rust (`sysctl` + `vm_stat`
//! on macOS, `/proc/meminfo` on Linux) behind a short TTL cache, and rejects non-exempt MCP tool
//! calls with a structured retryable `throttled` payload carrying exponential-backoff guidance
//! when the host is overloaded.

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use bridge_core::MemoryThrottleConfig;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::protocol::ToolCallResult;

const BYTES_PER_MIB: u64 = 1024 * 1024;
const SUSTAINED_OVERLOAD_STEP_SECS: u64 = 15;
const CRITICAL_USED_PERCENT: u8 = 95;
const MAX_BACKOFF_SHIFT: u32 = 4;
type MemorySampler = Arc<dyn Fn() -> Option<HostMemoryMetrics> + Send + Sync>;
type ClockFn = Arc<dyn Fn() -> Instant + Send + Sync>;

/// Coarse OS memory-pressure classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryPressureLevel {
    /// Host memory pressure is normal.
    Normal,
    /// Host kernel reports elevated memory pressure (macOS level 2).
    Warn,
    /// Host kernel reports critical memory pressure (macOS level >= 4).
    Critical,
}

impl MemoryPressureLevel {
    /// Returns the canonical lowercase wire label for this pressure level.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Warn => "warn",
            Self::Critical => "critical",
        }
    }
}

/// Snapshot of host memory capacity, availability, and OS pressure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostMemoryMetrics {
    /// Total physical RAM in bytes.
    pub total_bytes: u64,
    /// Estimated available/reclaimable RAM in bytes.
    pub available_bytes: u64,
    /// Effective used RAM in bytes (`total_bytes.saturating_sub(available_bytes)`).
    pub used_bytes: u64,
    /// Integer percentage (`0..=100`) of host RAM currently used.
    pub used_percent: u8,
    /// Kernel memory-pressure level.
    pub pressure_level: MemoryPressureLevel,
}

impl HostMemoryMetrics {
    /// Builds a [`HostMemoryMetrics`] snapshot from raw byte counts (`None` if `total_bytes == 0`).
    #[must_use]
    pub fn from_bytes(
        total_bytes: u64,
        available_bytes: u64,
        pressure_level: MemoryPressureLevel,
    ) -> Option<Self> {
        if total_bytes == 0 {
            return None;
        }
        let clamped_available = available_bytes.min(total_bytes);
        let used_bytes = total_bytes.saturating_sub(clamped_available);
        let pct_u128 = (u128::from(used_bytes) * 100) / u128::from(total_bytes);
        let used_percent = u8::try_from(pct_u128.min(100)).unwrap_or(100);
        Some(Self {
            total_bytes,
            available_bytes: clamped_available,
            used_bytes,
            used_percent,
            pressure_level,
        })
    }

    /// Available host RAM expressed in whole MiB.
    #[must_use]
    pub const fn available_mib(self) -> u64 {
        self.available_bytes / BYTES_PER_MIB
    }

    /// Total host RAM expressed in whole MiB.
    #[must_use]
    pub const fn total_mib(self) -> u64 {
        self.total_bytes / BYTES_PER_MIB
    }
}

/// Structured rejection produced when an MCP tool call is throttled due to host memory overload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThrottleRejection {
    /// Tool name that was rejected.
    pub tool: String,
    /// Recommended minimum delay (in seconds) before retrying this call.
    pub retry_after_secs: u64,
    /// Host memory metrics observed when the rejection was issued.
    pub metrics: HostMemoryMetrics,
    /// Configured high-watermark utilization percentage.
    pub high_watermark_percent: u8,
    /// Configured minimum available memory floor in MiB.
    pub min_available_mib: u64,
}

impl ThrottleRejection {
    /// Converts this rejection into a structured retryable MCP [`ToolCallResult`] (`isError: true`).
    #[must_use]
    pub fn to_tool_call_result(&self) -> ToolCallResult {
        let retry_after_ms = self.retry_after_secs.saturating_mul(1_000);
        let message = format!(
            "Bridge host is currently memory-overloaded ({}% used, {} MiB available / {} MiB \
             total, pressure: {}). Wait at least {}s and retry '{}' with exponential backoff.",
            self.metrics.used_percent,
            self.metrics.available_mib(),
            self.metrics.total_mib(),
            self.metrics.pressure_level.as_str(),
            self.retry_after_secs,
            self.tool,
        );
        ToolCallResult::error_json(
            "throttled",
            message,
            Some(json!({
                "retryable": true,
                "reason": "memory_overloaded",
                "tool": self.tool,
                "retry_after_secs": self.retry_after_secs,
                "retry_after_ms": retry_after_ms,
                "backoff_strategy": "exponential",
                "memory_used_percent": self.metrics.used_percent,
                "memory_available_mib": self.metrics.available_mib(),
                "memory_total_mib": self.metrics.total_mib(),
                "pressure_level": self.metrics.pressure_level.as_str(),
                "high_watermark_percent": self.high_watermark_percent,
                "min_available_mib": self.min_available_mib,
            })),
        )
    }
}

/// Returns `true` for cleanup, lock-release, cancellation, and lightweight observability tools
/// that stay open even under host memory overload so agents can release resources and relieve load.
#[must_use]
pub fn is_throttle_exempt_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "bridge_release"
            | "bridge_lock_release"
            | "bridge_ack"
            | "bridge_run_cancel"
            | "bridge_lease_cancel"
            | "bridge_dispatch_pause"
            | "bridge_subagent_cancel"
            | "bridge_approval_cancel"
            | "bridge_runs_list"
            | "bridge_leases_status"
            | "bridge_subagent_status"
            | "bridge_who"
    )
}

/// Returns `true` for high-resource tools that should back off harder under memory overload.
#[must_use]
pub fn is_heavy_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "bridge_verify"
            | "bridge_subagent_spawn"
            | "bridge_attachment_upload"
            | "bridge_github_sync"
    )
}

#[derive(Debug, Default)]
struct ThrottlerCache {
    cached: Option<(Instant, Option<HostMemoryMetrics>)>,
    overloaded_since: Option<Instant>,
}

/// Thread-safe, cache-backed host memory admission controller for MCP tool calls.
pub struct MemoryThrottler {
    config: MemoryThrottleConfig,
    sampler: MemorySampler,
    clock: ClockFn,
    state: Mutex<ThrottlerCache>,
}

impl fmt::Debug for MemoryThrottler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemoryThrottler")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl MemoryThrottler {
    /// Creates a disabled no-op throttler (never samples host memory or rejects requests).
    #[must_use]
    pub fn disabled() -> Self {
        Self::with_sampler(
            MemoryThrottleConfig {
                enabled: false,
                ..MemoryThrottleConfig::default()
            },
            || None,
        )
    }

    /// Creates a live [`MemoryThrottler`] using the platform's safe OS memory sampler.
    #[must_use]
    pub fn new(config: MemoryThrottleConfig) -> Self {
        Self::with_sampler(config, sample_host_memory)
    }

    /// Creates a [`MemoryThrottler`] with a custom memory sampler (for deterministic tests).
    #[must_use]
    pub fn with_sampler(
        config: MemoryThrottleConfig,
        sampler: impl Fn() -> Option<HostMemoryMetrics> + Send + Sync + 'static,
    ) -> Self {
        Self::with_sampler_and_clock(config, sampler, Instant::now)
    }

    /// Creates a [`MemoryThrottler`] with both a custom memory sampler and monotonic clock.
    #[must_use]
    pub fn with_sampler_and_clock(
        config: MemoryThrottleConfig,
        sampler: impl Fn() -> Option<HostMemoryMetrics> + Send + Sync + 'static,
        clock: impl Fn() -> Instant + Send + Sync + 'static,
    ) -> Self {
        Self {
            config,
            sampler: Arc::new(sampler),
            clock: Arc::new(clock),
            state: Mutex::new(ThrottlerCache::default()),
        }
    }

    /// Returns the active [`MemoryThrottleConfig`].
    #[must_use]
    pub const fn config(&self) -> &MemoryThrottleConfig {
        &self.config
    }

    /// Evaluates whether `tool_name` should be admitted or rejected under current host memory load.
    #[must_use]
    pub fn check(&self, tool_name: &str) -> Option<ThrottleRejection> {
        if !self.config.enabled || is_throttle_exempt_tool(tool_name) {
            return None;
        }
        let now = (self.clock)();
        let (metrics, overloaded_for) = self.sample_and_track(now)?;
        let elapsed = overloaded_for?;
        let retry_after_secs = self.compute_retry_after_secs(tool_name, metrics, elapsed);
        Some(ThrottleRejection {
            tool: tool_name.to_string(),
            retry_after_secs,
            metrics,
            high_watermark_percent: self.config.high_watermark_percent,
            min_available_mib: self.config.min_available_mib,
        })
    }

    /// Returns the latest cached or freshly sampled [`HostMemoryMetrics`], if enabled and available.
    #[must_use]
    pub fn current_metrics(&self) -> Option<HostMemoryMetrics> {
        if !self.config.enabled {
            return None;
        }
        let now = (self.clock)();
        self.sample_and_track(now).map(|(metrics, _)| metrics)
    }

    fn is_overloaded(&self, metrics: HostMemoryMetrics) -> bool {
        if metrics.used_percent >= self.config.high_watermark_percent {
            return true;
        }
        if self.config.min_available_mib > 0
            && metrics.available_mib() < self.config.min_available_mib
        {
            return true;
        }
        self.config.respect_os_pressure && metrics.pressure_level != MemoryPressureLevel::Normal
    }

    fn compute_retry_after_secs(
        &self,
        tool_name: &str,
        metrics: HostMemoryMetrics,
        overloaded_for: Duration,
    ) -> u64 {
        let base = self.config.base_retry_after_secs.max(1);
        let max_secs = self.config.max_retry_after_secs.max(base);
        let steps = u32::try_from(overloaded_for.as_secs() / SUSTAINED_OVERLOAD_STEP_SECS)
            .unwrap_or(MAX_BACKOFF_SHIFT)
            .min(MAX_BACKOFF_SHIFT);
        let mut secs = base.saturating_mul(1_u64 << steps);
        if metrics.pressure_level == MemoryPressureLevel::Critical
            || metrics.used_percent >= CRITICAL_USED_PERCENT
        {
            secs = secs.saturating_mul(2);
        }
        if is_heavy_tool(tool_name) {
            secs = secs.saturating_mul(2);
        }
        secs.clamp(base, max_secs)
    }

    fn sample_and_track(&self, now: Instant) -> Option<(HostMemoryMetrics, Option<Duration>)> {
        let cache_ttl = Duration::from_millis(self.config.sample_cache_ms);
        {
            let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((captured_at, cached)) = guard.cached
                && cache_ttl > Duration::ZERO
                && now.saturating_duration_since(captured_at) < cache_ttl
            {
                let metrics = cached?;
                let elapsed = guard
                    .overloaded_since
                    .map(|since| now.saturating_duration_since(since));
                return Some((metrics, elapsed));
            }
        }

        let fresh = (self.sampler)();
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.cached = Some((now, fresh));
        let Some(metrics) = fresh else {
            guard.overloaded_since = None;
            return None;
        };
        if self.is_overloaded(metrics) {
            let since = *guard.overloaded_since.get_or_insert(now);
            Some((metrics, Some(now.saturating_duration_since(since))))
        } else {
            guard.overloaded_since = None;
            Some((metrics, None))
        }
    }
}

/// Parses Linux `/proc/meminfo` (`MemAvailable`, falling back to `MemFree + Buffers + Cached`).
#[must_use]
pub fn parse_proc_meminfo(raw: &str) -> Option<HostMemoryMetrics> {
    let mut total_kib: Option<u64> = None;
    let mut avail_kib: Option<u64> = None;
    let mut free_kib: u64 = 0;
    let mut buffers_kib: u64 = 0;
    let mut cached_kib: u64 = 0;

    for line in raw.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let Some(val) = rest
            .split_whitespace()
            .next()
            .and_then(|tok| tok.parse::<u64>().ok())
        else {
            continue;
        };
        match key.trim() {
            "MemTotal" => total_kib = Some(val),
            "MemAvailable" => avail_kib = Some(val),
            "MemFree" => free_kib = val,
            "Buffers" => buffers_kib = val,
            "Cached" => cached_kib = val,
            _ => {}
        }
    }

    let total = total_kib?.saturating_mul(1024);
    let avail = avail_kib
        .unwrap_or_else(|| {
            free_kib
                .saturating_add(buffers_kib)
                .saturating_add(cached_kib)
        })
        .saturating_mul(1024);
    HostMemoryMetrics::from_bytes(total, avail, MemoryPressureLevel::Normal)
}

/// Parses macOS `sysctl -n hw.memsize vm.pagesize kern.memorystatus_vm_pressure_level` output.
#[must_use]
pub fn parse_macos_sysctl_memory(raw: &str) -> Option<(u64, u64, MemoryPressureLevel)> {
    let mut lines = raw.lines().map(str::trim).filter(|l| !l.is_empty());
    let total_bytes = lines.next()?.parse::<u64>().ok()?;
    let page_size = lines.next()?.parse::<u64>().ok()?;
    if total_bytes == 0 || page_size == 0 {
        return None;
    }
    let pressure = match lines
        .next()
        .and_then(|l| l.parse::<u32>().ok())
        .unwrap_or(1)
    {
        0 | 1 => MemoryPressureLevel::Normal,
        2 => MemoryPressureLevel::Warn,
        _ => MemoryPressureLevel::Critical,
    };
    Some((total_bytes, page_size, pressure))
}

/// Parses macOS `vm_stat` output (`free + inactive + speculative + purgeable` pages).
#[must_use]
pub fn parse_macos_vm_stat(
    raw: &str,
    total_bytes: u64,
    page_size: u64,
    pressure: MemoryPressureLevel,
) -> Option<HostMemoryMetrics> {
    if total_bytes == 0 || page_size == 0 {
        return None;
    }
    let mut saw_any = false;
    let mut reclaimable_pages: u64 = 0;

    for line in raw.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        if !matches!(
            key,
            "Pages free" | "Pages inactive" | "Pages speculative" | "Pages purgeable"
        ) {
            continue;
        }
        if let Ok(pages) = rest.trim().trim_end_matches('.').parse::<u64>() {
            reclaimable_pages = reclaimable_pages.saturating_add(pages);
            saw_any = true;
        }
    }
    saw_any
        .then(|| {
            HostMemoryMetrics::from_bytes(
                total_bytes,
                reclaimable_pages.saturating_mul(page_size),
                pressure,
            )
        })
        .flatten()
}

/// Samples current host memory metrics using safe OS interfaces (fails open to `None` on error).
#[cfg(target_os = "macos")]
#[must_use]
pub fn sample_host_memory() -> Option<HostMemoryMetrics> {
    let sysctl_out = std::process::Command::new("sysctl")
        .args([
            "-n",
            "hw.memsize",
            "vm.pagesize",
            "kern.memorystatus_vm_pressure_level",
        ])
        .output()
        .ok()
        .filter(|out| out.status.success())?;
    let sysctl_raw = String::from_utf8(sysctl_out.stdout).ok()?;
    let (total_bytes, page_size, pressure) = parse_macos_sysctl_memory(&sysctl_raw)?;
    let vm_out = std::process::Command::new("vm_stat")
        .output()
        .ok()
        .filter(|out| out.status.success())?;
    let vm_raw = String::from_utf8(vm_out.stdout).ok()?;
    parse_macos_vm_stat(&vm_raw, total_bytes, page_size, pressure)
}

/// Samples current host memory metrics using `/proc/meminfo` (fails open to `None` on error).
#[cfg(target_os = "linux")]
#[must_use]
pub fn sample_host_memory() -> Option<HostMemoryMetrics> {
    let raw = std::fs::read_to_string("/proc/meminfo").ok()?;
    parse_proc_meminfo(&raw)
}

/// Fallback host memory sampler for unsupported operating systems (fails open to `None`).
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
#[must_use]
pub fn sample_host_memory() -> Option<HostMemoryMetrics> {
    None
}
