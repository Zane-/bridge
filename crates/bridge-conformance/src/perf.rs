//! Generated workloads: every implementation gets the same requests, must give
//! the same answers, and is timed.

use std::{
    fmt::Write,
    time::{Duration, Instant},
};

use crate::{
    contract::pb::{self, perf_profile::Workload, request::Op},
    registry::{Registry, Subject},
    runner::check,
};

/// Timings for one implementation on one profile.
#[derive(Debug, Clone)]
pub struct PerfRow {
    pub profile: String,
    pub implementation: String,
    pub operations: usize,
    pub p50: Duration,
    pub p95: Duration,
    pub p99: Duration,
}

/// A small seeded generator, so a profile means the same requests every run.
struct SplitMix(u64);

impl SplitMix {
    fn below(&mut self, bound: u32) -> u32 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        u32::try_from((z ^ (z >> 31)) % u64::from(bound.max(1))).unwrap_or(0)
    }
}

fn requests(profile: &pb::PerfProfile) -> Result<(pb::Interface, Vec<pb::Request>), String> {
    let mut random = SplitMix(profile.seed);
    let count = profile.operations;
    if count == 0 {
        return Err(format!("profile '{}' runs no operations", profile.name));
    }
    match &profile.workload {
        Some(Workload::Cache(load)) => {
            let value = "x".repeat(load.value_bytes as usize);
            let requests = (0..count)
                .map(|tick| {
                    let key = format!("key-{}", random.below(load.keys));
                    let op = if random.below(100) < load.read_percent {
                        Op::CacheGet(pb::CacheGet { key })
                    } else {
                        Op::CachePut(pb::CachePut {
                            key,
                            value: value.clone(),
                            ttl_ms: load.ttl_ms,
                        })
                    };
                    pb::Request {
                        // One millisecond per request, so entries expire mid-run.
                        now_ms: u64::from(tick),
                        op: Some(op),
                    }
                })
                .collect();
            Ok((pb::Interface::Cache, requests))
        }
        Some(Workload::Skills(load)) => {
            let body = "x".repeat(load.body_bytes as usize);
            let skills: Vec<pb::Skill> = (0..load.skills)
                .map(|n| pb::Skill {
                    name: format!("skill-{n:03}"),
                    modes: vec![(1 + random.below(4)).try_into().unwrap_or(1)],
                    body: body.clone(),
                    ..pb::Skill::default()
                })
                .collect();
            let requests = (0..count)
                .map(|_| pb::Request {
                    now_ms: 0,
                    op: Some(Op::SelectSkills(pb::SelectSkills {
                        mode: (1 + random.below(4)).try_into().unwrap_or(1),
                        char_budget: load.char_budget,
                        skills: skills.clone(),
                    })),
                })
                .collect();
            Ok((pb::Interface::SkillSelector, requests))
        }
        None => Err(format!("profile '{}' has no workload", profile.name)),
    }
}

fn percentile(sorted: &[Duration], percent: usize) -> Duration {
    let rank = (sorted.len() * percent).div_ceil(100);
    sorted
        .get(rank.saturating_sub(1))
        .copied()
        .unwrap_or_default()
}

fn drive(
    subject: &mut dyn Subject,
    requests: &[pb::Request],
) -> Result<(Vec<pb::Response>, Vec<Duration>), String> {
    let mut responses = Vec::with_capacity(requests.len());
    let mut timings = Vec::with_capacity(requests.len());
    for (index, request) in requests.iter().enumerate() {
        let started = Instant::now();
        let response = subject.call(request)?;
        timings.push(started.elapsed());
        // Outside the timing: the same rules as a case step with no expectation.
        check(request, None, response.clone()).map_err(|e| format!("request {index}: {e}"))?;
        responses.push(response);
    }
    timings.sort_unstable();
    Ok((responses, timings))
}

/// Runs one profile against every implementation of its interface.
///
/// # Errors
/// When the profile runs nothing, a subject breaks or fails a request, or two
/// implementations answer a request differently.
pub fn run_profile(profile: &pb::PerfProfile, registry: &Registry) -> Result<Vec<PerfRow>, String> {
    let (interface, requests) = requests(profile)?;
    let mut first: Option<(String, Vec<pb::Response>)> = None;
    let mut rows = Vec::new();
    for implementation in registry.of(interface) {
        let name = format!("{} on {}", profile.name, implementation.id);
        let mut subject = (implementation.factory)(&[]).map_err(|e| format!("{name}: {e}"))?;
        let (responses, timings) =
            drive(&mut *subject, &requests).map_err(|e| format!("{name}: {e}"))?;
        match &first {
            None => first = Some((implementation.id.clone(), responses)),
            Some((other, expected)) => {
                if let Some(at) = expected.iter().zip(&responses).position(|(a, b)| a != b) {
                    return Err(format!("{name}: request {at} differs from {other}"));
                }
            }
        }
        rows.push(PerfRow {
            profile: profile.name.clone(),
            implementation: implementation.id.clone(),
            operations: requests.len(),
            p50: percentile(&timings, 50),
            p95: percentile(&timings, 95),
            p99: percentile(&timings, 99),
        });
    }
    if rows.is_empty() {
        return Err(format!("nothing implements profile '{}'", profile.name));
    }
    Ok(rows)
}

/// A Markdown table of the timings.
#[must_use]
pub fn render_perf(rows: &[PerfRow]) -> String {
    let mut out = String::from(
        "| Profile | Implementation | Ops | p50 | p95 | p99 |\n|---|---|---|---|---|---|\n",
    );
    for row in rows {
        // Writing to a String cannot fail.
        let _ = writeln!(
            out,
            "| {} | {} | {} | {:?} | {:?} | {:?} |",
            row.profile, row.implementation, row.operations, row.p50, row.p95, row.p99
        );
    }
    out
}
