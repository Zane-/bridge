//! Record-first Auto-Routing Session Dispatcher daemon loop with SSE streaming, catch-up
//! polling, per-agent concurrency caps, per-scope serialized coalescing, and dry-run support.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use bridge_core::{
    AgentDispatchSettings, ClaimDispatch, CompleteDispatchRun, DEFAULT_SKILLS_PROMPT_CHAR_BUDGET,
    DispatchRunState, HubEvent, Message, PermissionProfile, Project, RunEventData, RunEventInput,
    SessionRoute, SessionState, TypingIndicator, UpdateDispatchRunWorkspace, now_rfc3339, now_utc,
    select_skills_for_mode,
};
use tokio::sync::{Mutex, Notify, mpsc, watch};
use tokio::task::JoinSet;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::config::{AgentDispatchConfig, DispatchConfig, EffectiveProjectPolicy};
use crate::driver::{AgentDriver, DriverError, DriverTurnRequest, driver_for_agent};
use crate::hub_client::HubClient;
use crate::prompt::{TurnPromptInput, build_turn_prompt};
use crate::router::{
    LeadRouting, ResolvedScope, RoutePolicyDecision, TriggerDecision, WaiterStandDown,
    evaluate_route_policy, evaluate_trigger, evaluate_waiter_standdown,
    message_requests_read_only_mode, resolve_lead_routing, resolve_turn_model_selection,
    resolve_turn_permission_profile_for_project, resolve_turn_phase, skill_mode_for_turn_phase,
};
use crate::run_live::LiveRun;
use crate::worktree::{
    default_worktree_root, ensure_worktree_for_branch, existing_worktree, resolve_worktree_location,
};

/// Runtime options controlling [`DispatcherRunner`].
#[derive(Debug, Clone, Default)]
pub struct RunOptions {
    /// When `true`, evaluate routing, provenance, waiters, and caps, log decisions, and exit
    /// without claiming routes or spawning CLI processes.
    pub dry_run: bool,
    /// When `true`, process one catch-up sweep and exit instead of running continuously.
    pub once: bool,
    /// Optional starting sequence cursor override (default: latest seq on Hub at startup so
    /// historical chat is never replayed).
    pub since_seq: Option<i64>,
}

/// Summary counts produced by [`DispatcherRunner::process_message`] (primarily for tests/logging).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DispatchStats {
    /// Number of agent turns actually dispatched (or planned in `--dry-run`).
    pub dispatched: usize,
    /// Number of candidate triggers skipped by policy, waiters, pause, or caps.
    pub skipped: usize,
    /// Number of triggers deferred to an already-active scope worker via coalescing.
    pub coalesced: usize,
}

#[derive(Debug, Clone)]
struct PendingTrigger {
    message: Message,
    scope: ResolvedScope,
    human_triggered: bool,
    escalate_worktree: bool,
    allow_approval_gated_merge: bool,
    /// `Some(roster)` when this agent is the project's triage lead handling an `@all` message;
    /// `roster` lists the other agents it can hand off to.
    lead_roster: Option<Vec<String>>,
}

#[derive(Debug, Default)]
struct ScopeQueueState {
    running: bool,
    pending: Option<PendingTrigger>,
}

struct DynamicConcurrencyGate {
    active: std::sync::Mutex<usize>,
    notify: Notify,
}

impl DynamicConcurrencyGate {
    const fn new() -> Self {
        Self {
            active: std::sync::Mutex::new(0),
            notify: Notify::const_new(),
        }
    }

    async fn acquire(self: &Arc<Self>, max_concurrent: usize) -> DynamicPermit {
        // `0` disables the per-agent concurrency cap (per-scope serialization still applies).
        if max_concurrent == 0 {
            return DynamicPermit { gate: None };
        }
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut guard = self
                    .active
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if *guard < max_concurrent {
                    *guard += 1;
                    return DynamicPermit {
                        gate: Some(Arc::clone(self)),
                    };
                }
            }
            notified.await;
        }
    }
}

struct DynamicPermit {
    gate: Option<Arc<DynamicConcurrencyGate>>,
}

impl Drop for DynamicPermit {
    fn drop(&mut self) {
        let Some(ref gate) = self.gate else {
            return;
        };
        let mut guard = gate
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = guard.saturating_sub(1);
        drop(guard);
        gate.notify.notify_waiters();
    }
}

fn effective_agent_config(
    base: &AgentDispatchConfig,
    overrides: &[AgentDispatchSettings],
) -> AgentDispatchConfig {
    let mut merged = base.clone();
    if let Some(ov) = overrides
        .iter()
        .find(|s| s.agent_id.eq_ignore_ascii_case(&base.agent_id))
    {
        if let Some(enabled) = ov.enabled {
            merged.enabled = enabled;
        }
        if let Some(mc) = ov.max_concurrent
            && mc <= 64
        {
            merged.max_concurrent = mc;
        }
        if let Some(cap) = ov.daily_turn_cap
            && cap <= 10_000
        {
            merged.daily_turn_cap = cap;
        }
        if let Some(secs) = ov.turn_timeout_secs
            && (secs == 0 || (30..=7_200).contains(&secs))
        {
            merged.turn_timeout_secs = secs;
        }
        if let Some(bounces) = ov.max_agent_bounces
            && (0..=100).contains(&bounces)
        {
            merged.max_agent_bounces = bounces;
        }
        if let Some(rot) = ov.rotate_after_turns
            && (1..=500).contains(&rot)
        {
            merged.rotate_after_turns = rot;
        }
        if let Some(ref projects) = ov.allowed_projects {
            merged.allowed_projects.clone_from(projects);
        }
    }
    merged
}

struct AgentRuntimeHandle {
    config: AgentDispatchConfig,
    client: HubClient,
    token: String,
    driver: Arc<dyn AgentDriver>,
    concurrency: Arc<DynamicConcurrencyGate>,
}

struct RunnerConfigSnapshot {
    config: DispatchConfig,
    agents: Vec<Arc<AgentRuntimeHandle>>,
}

/// Summary returned by [`DispatchReloader::reload`] after swapping a live `dispatch.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReloadOutcome {
    /// `true` when `hub_url` changed and requires a process restart for SSE/Hub client reconnect.
    pub hub_url_changed: bool,
    /// Global `enabled` flag in the newly active config.
    pub enabled: bool,
    /// Number of projects configured in the newly active config.
    pub project_count: usize,
    /// Number of agents configured in the newly active config.
    pub agent_count: usize,
}

/// Live hot-reload handle for a running [`DispatcherRunner`].
///
/// Atomically swaps project and agent configuration for subsequent turns while letting any
/// in-flight turns finish uninterrupted with their captured handles and concurrency gates.
#[derive(Clone)]
pub struct DispatchReloader {
    snapshot: Arc<RwLock<Arc<RunnerConfigSnapshot>>>,
    driver_overrides: Arc<BTreeMap<String, Arc<dyn AgentDriver>>>,
}

impl std::fmt::Debug for DispatchReloader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DispatchReloader").finish_non_exhaustive()
    }
}

impl DispatchReloader {
    /// Validates and atomically installs `new_config` into the running dispatcher.
    ///
    /// Preserves per-agent [`DynamicConcurrencyGate`] instances across reloads so active
    /// concurrency limits continue tracking in-flight turns seamlessly.
    ///
    /// # Errors
    /// Returns an error if validation fails or any configured token file cannot be read.
    pub fn reload(&self, new_config: DispatchConfig) -> Result<ReloadOutcome> {
        new_config.validate()?;
        let previous = self
            .snapshot
            .read()
            .map_err(|_| anyhow::anyhow!("dispatch config lock poisoned"))?
            .clone();
        let hub_url_changed = previous.config.hub_url != new_config.hub_url;
        let existing_gates: BTreeMap<String, Arc<DynamicConcurrencyGate>> = previous
            .agents
            .iter()
            .map(|a| {
                (
                    a.config.agent_id.trim().to_ascii_lowercase(),
                    Arc::clone(&a.concurrency),
                )
            })
            .collect();
        let (agents, _hub_token) =
            build_agents_from_config(&new_config, &self.driver_overrides, &existing_gates)?;
        let outcome = ReloadOutcome {
            hub_url_changed,
            enabled: new_config.enabled,
            project_count: new_config.projects.len(),
            agent_count: agents.len(),
        };
        let next = Arc::new(RunnerConfigSnapshot {
            config: new_config,
            agents,
        });
        let mut guard = self
            .snapshot
            .write()
            .map_err(|_| anyhow::anyhow!("dispatch config lock poisoned"))?;
        *guard = next;
        info!(
            enabled = outcome.enabled,
            projects = outcome.project_count,
            agents = outcome.agent_count,
            hub_url_changed = outcome.hub_url_changed,
            "hot-reloaded dispatch.toml configuration"
        );
        Ok(outcome)
    }

    /// Returns a cloned snapshot of the currently active [`DispatchConfig`].
    #[must_use]
    pub fn current_config(&self) -> DispatchConfig {
        self.snapshot
            .read()
            .map_or_else(|_| DispatchConfig::default(), |g| g.config.clone())
    }
}

/// Validates that all token files referenced by `config` exist and are readable when `enabled`.
///
/// # Errors
/// Returns an error if any required token file is missing, unreadable, or empty.
pub fn validate_token_files(config: &DispatchConfig) -> Result<()> {
    let fallback_token = match config.token_file.as_ref() {
        Some(path) => Some(DispatchConfig::read_token_file(path)?),
        None => std::env::var("BRIDGE_TOKEN")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
    };
    let mut first_agent_token: Option<String> = None;
    for agent_cfg in &config.agents {
        let token = match agent_cfg.token_file.as_ref() {
            Some(path) => DispatchConfig::read_token_file(path)?,
            None => fallback_token.clone().ok_or_else(|| {
                anyhow::anyhow!(
                    "agent '{}' has no token_file and no top-level token_file / BRIDGE_TOKEN",
                    agent_cfg.agent_id
                )
            })?,
        };
        if first_agent_token.is_none() {
            first_agent_token = Some(token);
        }
    }
    if fallback_token.or(first_agent_token).is_none() {
        bail!("no Hub bearer token configured (set token_file or BRIDGE_TOKEN)");
    }
    Ok(())
}

fn build_agents_from_config(
    config: &DispatchConfig,
    driver_overrides: &BTreeMap<String, Arc<dyn AgentDriver>>,
    existing_gates: &BTreeMap<String, Arc<DynamicConcurrencyGate>>,
) -> Result<(Vec<Arc<AgentRuntimeHandle>>, String)> {
    let fallback_token = match config.token_file.as_ref() {
        Some(path) => Some(DispatchConfig::read_token_file(path)?),
        None => std::env::var("BRIDGE_TOKEN")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
    };

    let mut agents = Vec::new();
    let mut first_agent_token: Option<String> = None;

    for agent_cfg in &config.agents {
        let token = match agent_cfg.token_file.as_ref() {
            Some(path) => DispatchConfig::read_token_file(path)?,
            None => fallback_token.clone().ok_or_else(|| {
                anyhow::anyhow!(
                    "agent '{}' has no token_file and no top-level token_file / BRIDGE_TOKEN",
                    agent_cfg.agent_id
                )
            })?,
        };
        if first_agent_token.is_none() {
            first_agent_token = Some(token.clone());
        }
        let client = HubClient::new(&config.hub_url, &token)?;
        let driver = driver_overrides
            .get(&agent_cfg.agent_id)
            .cloned()
            .unwrap_or_else(|| driver_for_agent(agent_cfg));
        let key = agent_cfg.agent_id.trim().to_ascii_lowercase();
        let concurrency = existing_gates
            .get(&key)
            .cloned()
            .unwrap_or_else(|| Arc::new(DynamicConcurrencyGate::new()));
        agents.push(Arc::new(AgentRuntimeHandle {
            concurrency,
            config: agent_cfg.clone(),
            client,
            token,
            driver,
        }));
    }

    let hub_token = fallback_token
        .or(first_agent_token)
        .context("no Hub bearer token configured (set token_file or BRIDGE_TOKEN)")?;
    Ok((agents, hub_token))
}

type ScopeMapKey = (String, String, String);
type ScopeQueueMap = Arc<Mutex<BTreeMap<ScopeMapKey, ScopeQueueState>>>;

/// Long-running (or single-pass `--once`) auto-routing session dispatcher.
pub struct DispatcherRunner {
    snapshot: Arc<RwLock<Arc<RunnerConfigSnapshot>>>,
    driver_overrides: Arc<BTreeMap<String, Arc<dyn AgentDriver>>>,
    worker_id: String,
    hub: HubClient,
    scopes: ScopeQueueMap,
    worktree_root: PathBuf,
    dry_run: bool,
}

impl DispatcherRunner {
    /// Constructs a [`DispatcherRunner`] from `config`, reading configured bearer token files.
    ///
    /// # Errors
    /// Returns an error if validation fails or required token files cannot be read.
    pub fn from_config(
        config: DispatchConfig,
        dry_run: bool,
        driver_overrides: &BTreeMap<String, Arc<dyn AgentDriver>>,
    ) -> Result<Self> {
        config.validate()?;
        let worker_id = config
            .worker_id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("dispatch-{}", &Uuid::new_v4().to_string()[..8]));

        let (agents, hub_token) =
            build_agents_from_config(&config, driver_overrides, &BTreeMap::new())?;
        let hub = HubClient::new(&config.hub_url, hub_token)?;

        Ok(Self {
            snapshot: Arc::new(RwLock::new(Arc::new(RunnerConfigSnapshot {
                config,
                agents,
            }))),
            driver_overrides: Arc::new(driver_overrides.clone()),
            worker_id,
            hub,
            scopes: Arc::new(Mutex::new(BTreeMap::new())),
            worktree_root: default_worktree_root(),
            dry_run,
        })
    }

    /// Returns a cloneable [`DispatchReloader`] handle for hot-reloading `dispatch.toml` live.
    #[must_use]
    pub fn reloader(&self) -> DispatchReloader {
        DispatchReloader {
            snapshot: Arc::clone(&self.snapshot),
            driver_overrides: Arc::clone(&self.driver_overrides),
        }
    }

    fn current_snapshot(&self) -> Arc<RunnerConfigSnapshot> {
        self.snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Overrides the managed git worktree root directory (primarily for hermetic tests).
    #[must_use]
    pub fn with_worktree_root(mut self, root: PathBuf) -> Self {
        self.worktree_root = root;
        self
    }

    /// Constructs a [`DispatcherRunner`] directly with in-memory tokens and custom drivers (for tests).
    ///
    /// # Errors
    /// Returns an error if validation or HTTP client initialization fails.
    pub fn with_tokens_and_drivers(
        config: DispatchConfig,
        hub_token: &str,
        agent_tokens: &BTreeMap<String, String>,
        driver_overrides: &BTreeMap<String, Arc<dyn AgentDriver>>,
        dry_run: bool,
    ) -> Result<Self> {
        config.validate()?;
        let worker_id = config
            .worker_id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("dispatch-{}", &Uuid::new_v4().to_string()[..8]));
        let hub = HubClient::new(&config.hub_url, hub_token)?;

        let mut agents = Vec::new();
        for agent_cfg in &config.agents {
            let token = agent_tokens
                .get(&agent_cfg.agent_id)
                .cloned()
                .unwrap_or_else(|| hub_token.to_string());
            let client = hub.with_token(&token);
            let driver = driver_overrides
                .get(&agent_cfg.agent_id)
                .cloned()
                .unwrap_or_else(|| driver_for_agent(agent_cfg));
            agents.push(Arc::new(AgentRuntimeHandle {
                concurrency: Arc::new(DynamicConcurrencyGate::new()),
                config: agent_cfg.clone(),
                client,
                token,
                driver,
            }));
        }

        Ok(Self {
            snapshot: Arc::new(RwLock::new(Arc::new(RunnerConfigSnapshot {
                config,
                agents,
            }))),
            driver_overrides: Arc::new(driver_overrides.clone()),
            worker_id,
            hub,
            scopes: Arc::new(Mutex::new(BTreeMap::new())),
            worktree_root: default_worktree_root(),
            dry_run,
        })
    }

    /// Runs the dispatcher daemon until `Ctrl-C` (or one pass when `opts.once` is set).
    ///
    /// # Errors
    /// Returns an error if startup recovery or Hub connectivity fails fatally.
    pub async fn run(&self, opts: RunOptions) -> Result<DispatchStats> {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let ctrl_c_task = if opts.once {
            None
        } else {
            Some(tokio::spawn(async move {
                let _ = tokio::signal::ctrl_c().await;
                let _ = shutdown_tx.send(true);
            }))
        };
        let result = self.run_until_shutdown(opts, shutdown_rx).await;
        if let Some(handle) = ctrl_c_task {
            handle.abort();
        }
        result
    }

    /// Runs the dispatcher daemon until `shutdown_rx` signals `true` (or one pass when `opts.once` is set).
    ///
    /// # Errors
    /// Returns an error if startup recovery or Hub connectivity fails fatally.
    pub async fn run_until_shutdown(
        &self,
        opts: RunOptions,
        mut shutdown_rx: watch::Receiver<bool>,
    ) -> Result<DispatchStats> {
        let initial = self.current_snapshot();
        if !initial.config.enabled && !opts.dry_run {
            bail!(
                "dispatcher is disabled (`enabled = false` in config); pass --dry-run to inspect routing or opt in explicitly"
            );
        }

        if !self.dry_run {
            let retired = self
                .hub
                .retire_stale_runs(Some(&self.worker_id), None)
                .await
                .unwrap_or_else(|err| {
                    warn!(error = %err, "retire_stale_runs failed at startup (continuing)");
                    0
                });
            if retired > 0 {
                info!(worker_id = %self.worker_id, retired, "retired stale in-flight dispatch runs");
            }
        }

        let mut poll_cursor = match opts.since_seq {
            Some(seq) => seq,
            None => self.fetch_latest_seq().await?,
        };
        let mut seen_sse_seqs: BTreeSet<i64> = BTreeSet::new();
        info!(
            worker_id = %self.worker_id,
            hub = %initial.config.hub_url,
            dry_run = self.dry_run,
            start_cursor = poll_cursor,
            agents = initial.agents.len(),
            "bridge dispatcher ready"
        );

        let mut tasks = JoinSet::new();
        if opts.once {
            let (stats, _) = self
                .poll_since(&mut poll_cursor, &mut seen_sse_seqs, &mut tasks)
                .await?;
            drain_tasks(&mut tasks).await;
            return Ok(stats);
        }

        let (tx, mut rx) = mpsc::channel::<SseSignal>(256);
        let sse_handle = spawn_sse_reconnect_loop(self.hub.clone(), tx);

        let mut current_poll_secs = initial.config.poll_interval_secs.max(3);
        let mut ticker = tokio::time::interval(Duration::from_secs(current_poll_secs));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        let mut totals = DispatchStats::default();
        loop {
            let desired_poll_secs = self.current_snapshot().config.poll_interval_secs.max(3);
            if desired_poll_secs != current_poll_secs {
                current_poll_secs = desired_poll_secs;
                ticker = tokio::time::interval(Duration::from_secs(current_poll_secs));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            }
            if *shutdown_rx.borrow() {
                info!(worker_id = %self.worker_id, "shutting down bridge dispatcher");
                break;
            }
            tokio::select! {
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        info!(worker_id = %self.worker_id, "shutting down bridge dispatcher");
                        break;
                    }
                }
                Some(signal) = rx.recv() => {
                    match signal {
                        SseSignal::Event(ev) => {
                            if let HubEvent::MessagePosted(msg) = *ev
                                && msg.seq > poll_cursor
                                && seen_sse_seqs.insert(msg.seq)
                            {
                                // Never advance `poll_cursor` from SSE: if messages were missed across
                                // a disconnect, the contiguous catch-up poll must still observe them,
                                // while `seen_sse_seqs` + Hub `already_claimed` prevent duplicates.
                                totals.accumulate(&self.handle_message(&msg, &mut tasks).await);
                            }
                        }
                        SseSignal::Reconnected => {
                            match self.poll_since(&mut poll_cursor, &mut seen_sse_seqs, &mut tasks).await {
                                Ok((stats, _)) => totals.accumulate(&stats),
                                Err(err) => warn!(error = %err, "post-reconnect catch-up poll failed"),
                            }
                        }
                    }
                }
                _ = ticker.tick() => {
                    match self.poll_since(&mut poll_cursor, &mut seen_sse_seqs, &mut tasks).await {
                        Ok((stats, _)) => totals.accumulate(&stats),
                        Err(err) => warn!(error = %err, "dispatcher catch-up poll failed"),
                    }
                }
                Some(res) = tasks.join_next(), if !tasks.is_empty() => {
                    if let Err(err) = res {
                        warn!(error = %err, "dispatch turn task failed");
                    }
                }
            }
        }

        sse_handle.abort();
        drain_tasks(&mut tasks).await;
        Ok(totals)
    }

    async fn fetch_latest_seq(&self) -> Result<i64> {
        let recent = self.hub.read_messages(None, None, None, 1).await?;
        Ok(recent.last().map_or(0, |m| m.seq))
    }

    async fn poll_since(
        &self,
        poll_cursor: &mut i64,
        seen_sse_seqs: &mut BTreeSet<i64>,
        tasks: &mut JoinSet<()>,
    ) -> Result<(DispatchStats, usize)> {
        let messages = self
            .hub
            .read_messages(None, None, Some(*poll_cursor), 100)
            .await?;
        let count = messages.len();
        let mut stats = DispatchStats::default();
        for msg in &messages {
            if msg.seq > *poll_cursor {
                *poll_cursor = msg.seq;
                if !seen_sse_seqs.remove(&msg.seq) {
                    let s = self.handle_message(msg, tasks).await;
                    stats.accumulate(&s);
                }
            }
        }
        seen_sse_seqs.retain(|&seq| seq > *poll_cursor);
        Ok((stats, count))
    }

    async fn handle_message(&self, msg: &Message, tasks: &mut JoinSet<()>) -> DispatchStats {
        let mut stats = DispatchStats::default();
        let snap = self.current_snapshot();
        if !snap.config.enabled && !self.dry_run {
            return stats;
        }
        let Some(proj_cfg) = snap.config.projects.get(&msg.project_slug) else {
            return stats;
        };
        if !proj_cfg.enabled && !self.dry_run {
            return stats;
        }
        let cwd = DispatchConfig::expand_tilde(&proj_cfg.cwd);

        let (live_overrides, project_overrides) =
            self.hub.get_dispatch_status(None).await.map_or_else(
                |_| (Vec::new(), Vec::new()),
                |s| (s.agent_settings, s.project_settings),
            );
        let policy =
            EffectiveProjectPolicy::resolve(proj_cfg, &msg.project_slug, &project_overrides);
        if !policy.enabled && !self.dry_run {
            debug!(project = %msg.project_slug, seq = msg.seq, "project paused by live settings");
            return stats;
        }

        let effective: Vec<_> = snap
            .agents
            .iter()
            .map(|agent| {
                (
                    agent,
                    effective_agent_config(&agent.config, &live_overrides),
                )
            })
            .filter(|(_, cfg)| cfg.enabled || self.dry_run)
            .filter(|(_, cfg)| policy.allows_agent(&cfg.agent_id))
            .collect();
        // Agents that could actually take a turn on this project.
        let roster: Vec<String> = effective
            .iter()
            .filter(|(_, cfg)| cfg.allows_project(&msg.project_slug))
            .map(|(_, cfg)| cfg.agent_id.trim().to_string())
            .collect();
        // The lead only applies when it is one of them; otherwise `@all` fans out as before.
        let lead = policy
            .lead_agent
            .as_deref()
            .filter(|lead| roster.iter().any(|a| a.eq_ignore_ascii_case(lead)));

        for (agent, effective_cfg) in &effective {
            match evaluate_trigger(msg, effective_cfg) {
                TriggerDecision::Skip(reason) => {
                    debug!(
                        agent = %agent.config.agent_id,
                        seq = msg.seq,
                        ?reason,
                        "skipping message"
                    );
                    stats.skipped += 1;
                }
                TriggerDecision::Dispatch {
                    scope,
                    human_triggered,
                } => {
                    let lead_roster = match resolve_lead_routing(msg, effective_cfg, lead) {
                        LeadRouting::DeferToLead => {
                            debug!(
                                agent = %agent.config.agent_id,
                                seq = msg.seq,
                                lead = ?lead,
                                "skipping @all message: project lead triages it"
                            );
                            stats.skipped += 1;
                            continue;
                        }
                        LeadRouting::LeadTriage => Some(
                            roster
                                .iter()
                                .filter(|a| !a.eq_ignore_ascii_case(&effective_cfg.agent_id))
                                .cloned()
                                .collect(),
                        ),
                        LeadRouting::NotApplicable => None,
                    };
                    self.dispatch_or_coalesce_agent(
                        agent,
                        msg,
                        scope,
                        human_triggered,
                        lead_roster,
                        &policy,
                        &cwd,
                        tasks,
                        &mut stats,
                    )
                    .await;
                }
            }
        }

        stats
    }

    #[allow(clippy::too_many_arguments)]
    async fn dispatch_or_coalesce_agent(
        &self,
        agent: &Arc<AgentRuntimeHandle>,
        msg: &Message,
        scope: ResolvedScope,
        human_triggered: bool,
        lead_roster: Option<Vec<String>>,
        policy: &EffectiveProjectPolicy,
        cwd: &Path,
        tasks: &mut JoinSet<()>,
        stats: &mut DispatchStats,
    ) {
        let caps = agent.driver.capabilities();
        let explicit_read_only =
            message_requests_read_only_mode(&msg.body) || policy.caps_to_read_only();
        let escalate_worktree = !explicit_read_only
            && resolve_turn_permission_profile_for_project(
                agent.config.permission_profile,
                caps.max_supported_profile,
                human_triggered,
                msg.source,
                msg.author_role,
                policy.allow_agent_worktree_edit,
            ) == PermissionProfile::WorktreeEdit;
        let allow_approval_gated_merge = escalate_worktree && policy.allow_approval_gated_merge;

        if self.dry_run {
            info!(
                agent = %agent.config.agent_id,
                runtime = %caps.runtime,
                project = %msg.project_slug,
                scope = %scope.scope_key,
                reply_channel = %scope.reply_channel,
                seq = msg.seq,
                human_triggered,
                escalate_worktree,
                allow_approval_gated_merge,
                lead_triage = lead_roster.is_some(),
                cwd = %cwd.display(),
                "[dry-run] would dispatch turn"
            );
            stats.dispatched += 1;
            return;
        }

        let key = (
            agent.config.agent_id.clone(),
            msg.project_slug.clone(),
            scope.scope_key.clone(),
        );
        let mut trigger = PendingTrigger {
            message: msg.clone(),
            scope,
            human_triggered,
            escalate_worktree,
            allow_approval_gated_merge,
            lead_roster,
        };

        let spawn_trigger = {
            let mut guard = self.scopes.lock().await;
            let entry = guard.entry(key.clone()).or_default();
            if entry.running {
                // Preserve verified human priority & escalation when coalescing behind an in-flight turn.
                let prev_human = entry.pending.as_ref().is_some_and(|p| p.human_triggered);
                let prev_escalate = entry.pending.as_ref().is_some_and(|p| p.escalate_worktree);
                let prev_merge = entry
                    .pending
                    .as_ref()
                    .is_some_and(|p| p.allow_approval_gated_merge);
                trigger.human_triggered |= prev_human;
                trigger.escalate_worktree |= prev_escalate;
                trigger.allow_approval_gated_merge |= prev_merge;
                // Keep triage duty if any coalesced trigger was an @all the lead must triage.
                if trigger.lead_roster.is_none() {
                    trigger.lead_roster =
                        entry.pending.as_ref().and_then(|p| p.lead_roster.clone());
                }
                entry.pending = Some(trigger);
                None
            } else {
                entry.running = true;
                Some(trigger)
            }
        };

        let Some(first_trigger) = spawn_trigger else {
            stats.coalesced += 1;
            return;
        };

        stats.dispatched += 1;
        let agent_clone = Arc::clone(agent);
        let scopes_clone = Arc::clone(&self.scopes);
        let worker_id = self.worker_id.clone();
        let cwd_clone = cwd.to_path_buf();
        let wt_root = self.worktree_root.clone();
        tasks.spawn(async move {
            run_scope_loop(
                agent_clone,
                scopes_clone,
                key,
                first_trigger,
                worker_id,
                cwd_clone,
                wt_root,
            )
            .await;
        });
    }
}

impl DispatchStats {
    fn accumulate(&mut self, other: &Self) {
        self.dispatched += other.dispatched;
        self.skipped += other.skipped;
        self.coalesced += other.coalesced;
    }
}

enum SseSignal {
    Event(Box<HubEvent>),
    Reconnected,
}

fn spawn_sse_reconnect_loop(
    sse_hub: HubClient,
    tx: mpsc::Sender<SseSignal>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut backoff_secs = 1_u64;
        let mut connected_once = false;
        loop {
            let (ev_tx, mut ev_rx) = mpsc::channel::<HubEvent>(256);
            let fwd_tx = tx.clone();
            let fwd = tokio::spawn(async move {
                while let Some(ev) = ev_rx.recv().await {
                    if fwd_tx.send(SseSignal::Event(Box::new(ev))).await.is_err() {
                        break;
                    }
                }
            });
            if connected_once && tx.send(SseSignal::Reconnected).await.is_err() {
                fwd.abort();
                break;
            }
            connected_once = true;
            match sse_hub.stream_events_into(&ev_tx).await {
                Ok(()) => backoff_secs = 1,
                Err(err) => {
                    warn!(error = %err, backoff_secs, "dispatcher SSE disconnected; reconnecting");
                }
            }
            drop(ev_tx);
            let _ = fwd.await;
            if tx.is_closed() {
                break;
            }
            tokio::time::sleep(Duration::from_secs(backoff_secs)).await;
            backoff_secs = (backoff_secs * 2).min(30);
        }
    })
}

async fn drain_tasks(tasks: &mut JoinSet<()>) {
    while let Some(res) = tasks.join_next().await {
        if let Err(err) = res {
            warn!(error = %err, "dispatch turn task failed during shutdown");
        }
    }
}

async fn run_scope_loop(
    agent: Arc<AgentRuntimeHandle>,
    scopes: ScopeQueueMap,
    scope_map_key: ScopeMapKey,
    first_trigger: PendingTrigger,
    worker_id: String,
    cwd: PathBuf,
    worktree_root: PathBuf,
) {
    let mut current = Some(first_trigger);
    while let Some(trigger) = current {
        execute_single_trigger(&agent, &trigger, &worker_id, &cwd, &worktree_root).await;

        let mut guard = scopes.lock().await;
        if let Some(state) = guard.get_mut(&scope_map_key) {
            if let Some(next) = state.pending.take() {
                current = Some(next);
            } else {
                state.running = false;
                current = None;
            }
        } else {
            current = None;
        }
    }
}

struct ResolvedWorkspace {
    profile: PermissionProfile,
    cwd: PathBuf,
    branch: Option<String>,
    rotated_from: Option<String>,
    dirty_warning: Option<String>,
}

/// Read-only workspace preview computed BEFORE `claim_dispatch` so declined/busy claims never
/// create worktrees, fetch remotes, or rotate branches while another run may own the worktree.
async fn preview_turn_workspace(
    agent: &AgentRuntimeHandle,
    trigger: &PendingTrigger,
    base_cwd: &Path,
    worktree_root: &Path,
) -> (PermissionProfile, PathBuf, Option<String>) {
    let caps = agent.driver.capabilities();
    let requested = if trigger.escalate_worktree
        && matches!(
            agent.config.permission_profile,
            PermissionProfile::WorktreeEdit
        )
        && matches!(caps.max_supported_profile, PermissionProfile::WorktreeEdit)
    {
        PermissionProfile::WorktreeEdit
    } else {
        PermissionProfile::ReadReviewReply
    };

    let project_slug = trigger.message.project_slug.clone();
    let agent_id = agent.config.agent_id.clone();
    let scope_key = trigger.scope.scope_key.clone();
    let root = worktree_root.to_path_buf();

    let existing = tokio::task::spawn_blocking(move || {
        existing_worktree(&root, &project_slug, &agent_id, &scope_key)
    })
    .await
    .ok()
    .flatten();

    if let Some(loc) = existing {
        return (requested, loc.path, Some(loc.branch));
    }

    if requested == PermissionProfile::WorktreeEdit {
        let loc = resolve_worktree_location(
            worktree_root,
            &trigger.message.project_slug,
            &agent.config.agent_id,
            &trigger.scope.scope_key,
        );
        return (PermissionProfile::WorktreeEdit, loc.path, Some(loc.branch));
    }

    (
        PermissionProfile::ReadReviewReply,
        base_cwd.to_path_buf(),
        None,
    )
}

async fn resolve_turn_workspace(
    agent: &AgentRuntimeHandle,
    trigger: &PendingTrigger,
    base_cwd: &Path,
    worktree_root: &Path,
    default_branch: &str,
) -> ResolvedWorkspace {
    let caps = agent.driver.capabilities();
    let requested = if trigger.escalate_worktree
        && matches!(
            agent.config.permission_profile,
            PermissionProfile::WorktreeEdit
        )
        && matches!(caps.max_supported_profile, PermissionProfile::WorktreeEdit)
    {
        PermissionProfile::WorktreeEdit
    } else {
        PermissionProfile::ReadReviewReply
    };

    let project_slug = trigger.message.project_slug.clone();
    let agent_id = agent.config.agent_id.clone();
    let scope_key = trigger.scope.scope_key.clone();
    let root = worktree_root.to_path_buf();
    let repo = base_cwd.to_path_buf();
    let default_br = default_branch.to_string();

    if requested == PermissionProfile::WorktreeEdit {
        match tokio::task::spawn_blocking(move || {
            ensure_worktree_for_branch(
                &root,
                &repo,
                &project_slug,
                &agent_id,
                &scope_key,
                &default_br,
            )
        })
        .await
        {
            Ok(Ok(info)) => {
                info!(
                    agent = %agent.config.agent_id,
                    scope = %trigger.scope.scope_key,
                    branch = %info.branch,
                    rotated_from = ?info.rotated_from,
                    dirty_warning = ?info.dirty_warning,
                    worktree = %info.path.display(),
                    created = info.created,
                    "resolved isolated git worktree for worktree_edit turn"
                );
                return ResolvedWorkspace {
                    profile: PermissionProfile::WorktreeEdit,
                    cwd: info.path,
                    branch: Some(info.branch),
                    rotated_from: info.rotated_from,
                    dirty_warning: info.dirty_warning,
                };
            }
            Ok(Err(err)) => {
                warn!(
                    agent = %agent.config.agent_id,
                    scope = %trigger.scope.scope_key,
                    error = %err,
                    "failed to provision isolated git worktree; failing closed to read_review_reply"
                );
            }
            Err(err) => {
                warn!(
                    agent = %agent.config.agent_id,
                    scope = %trigger.scope.scope_key,
                    error = %err,
                    "worktree provisioning task panicked; failing closed to read_review_reply"
                );
            }
        }
        return ResolvedWorkspace {
            profile: PermissionProfile::ReadReviewReply,
            cwd: base_cwd.to_path_buf(),
            branch: None,
            rotated_from: None,
            dirty_warning: None,
        };
    }

    // Read-only turns reuse an existing isolated worktree (if already created for this scope)
    // in strict read_review_reply mode so replies see the branch state and keep CLI resume cwd stable.
    if let Ok(Some(loc)) = tokio::task::spawn_blocking(move || {
        existing_worktree(&root, &project_slug, &agent_id, &scope_key)
    })
    .await
    {
        return ResolvedWorkspace {
            profile: PermissionProfile::ReadReviewReply,
            cwd: loc.path,
            branch: Some(loc.branch),
            rotated_from: None,
            dirty_warning: None,
        };
    }

    ResolvedWorkspace {
        profile: PermissionProfile::ReadReviewReply,
        cwd: base_cwd.to_path_buf(),
        branch: None,
        rotated_from: None,
        dirty_warning: None,
    }
}

#[allow(clippy::too_many_lines)]
async fn execute_single_trigger(
    agent: &Arc<AgentRuntimeHandle>,
    trigger: &PendingTrigger,
    worker_id: &str,
    cwd: &Path,
    worktree_root: &Path,
) {
    let agent_id = &agent.config.agent_id;
    let project_slug = &trigger.message.project_slug;
    let scope = &trigger.scope;

    // 1. Check Hub pause switch and acquire per-agent concurrency permit while looping cleanly
    //    across any interactive waiter grace windows (releasing the permit before sleeping so
    //    queued turns never drop messages when a waiter ends mid-queue or renews grace).
    let Some((snapshot, _permit)) = acquire_permit_after_waiters(agent, trigger).await else {
        return;
    };
    let effective = effective_agent_config(&agent.config, &snapshot.agent_settings);
    if !effective.enabled || !effective.allows_project(project_slug) {
        info!(
            agent = %agent_id,
            project = %project_slug,
            "agent disabled or project removed in live dispatch settings; skipping"
        );
        return;
    }
    let now = now_utc();

    // 2. Check daily turn cap (UTC day boundary; `0` = unlimited).
    if effective.daily_turn_cap > 0 {
        let day_start = utc_day_start_rfc3339();
        match agent.client.count_daily_runs(agent_id, &day_start).await {
            Ok(used) if used >= effective.daily_turn_cap => {
                warn!(
                    agent = %agent_id,
                    used,
                    cap = effective.daily_turn_cap,
                    "daily turn cap reached; skipping dispatch"
                );
                return;
            }
            Ok(_) => {}
            Err(err) => {
                warn!(agent = %agent_id, error = %err, "daily turn count check failed; refusing to dispatch");
                return;
            }
        }
    }

    // 3. Evaluate bounce cap & rotation policy against existing route.
    let existing_route: Option<&SessionRoute> = snapshot.routes.iter().find(|r| {
        r.agent_id.eq_ignore_ascii_case(agent_id)
            && r.project_slug == *project_slug
            && r.scope_key == scope.scope_key
    });
    let force_rotate =
        match evaluate_route_policy(existing_route, trigger.human_triggered, &effective, now) {
            RoutePolicyDecision::BounceCapReached => {
                warn!(
                    agent = %agent_id,
                    scope = %scope.scope_key,
                    cap = effective.max_agent_bounces,
                    "agent-to-agent bounce cap reached; pausing route in needs_input"
                );
                if let Some(route) = existing_route {
                    let _ = agent
                        .client
                        .set_route_state(
                            &route.id,
                            SessionState::NeedsInput,
                            Some("Agent-to-agent bounce cap reached; waiting for human input"),
                        )
                        .await;
                }
                return;
            }
            RoutePolicyDecision::Proceed { force_rotate } => force_rotate,
        };

    // 4. Preview workspace strictly read-only (no git mutations before claim_dispatch).
    let (preview_profile, preview_cwd, preview_branch) =
        preview_turn_workspace(agent, trigger, cwd, worktree_root).await;
    let cwd_changed = existing_route
        .is_some_and(|r| !r.cwd.trim().is_empty() && Path::new(&r.cwd) != preview_cwd.as_path());
    let force_rotate = force_rotate || cwd_changed;

    // 5. Record-first atomic dispatch claim ("record first, act second").
    let caps = agent.driver.capabilities();
    let mut needs_fresh_session =
        force_rotate || existing_route.is_none_or(|r| r.session_id.trim().is_empty());
    let preassigned_session_id = if needs_fresh_session && caps.supports_preassigned_session_id {
        Some(Uuid::new_v4().to_string())
    } else {
        None
    };

    let claim = ClaimDispatch {
        agent_id: agent_id.clone(),
        project_slug: project_slug.clone(),
        scope_key: scope.scope_key.clone(),
        reply_channel: scope.reply_channel.clone(),
        runtime: caps.runtime.clone(),
        cwd: preview_cwd.to_string_lossy().to_string(),
        worktree_branch: preview_branch.clone(),
        permission_profile: preview_profile,
        preassigned_session_id,
        trigger_seq: trigger.message.seq,
        trigger_source: trigger.message.source,
        trigger_author_id: trigger.message.author_id.clone(),
        trigger_author_role: trigger.message.author_role,
        worker_id: worker_id.to_string(),
        force_rotate,
        streams_events: caps.streams_events,
    };

    let outcome = match agent.client.claim_dispatch(&claim).await {
        Ok(o) => o,
        Err(err) => {
            warn!(agent = %agent_id, error = %err, "claim_dispatch HTTP call failed");
            return;
        }
    };
    if !outcome.claimed {
        debug!(
            agent = %agent_id,
            seq = trigger.message.seq,
            reason = ?outcome.reason,
            "dispatch claim declined by Hub"
        );
        return;
    }
    let (Some(mut route), Some(run)) = (outcome.route, outcome.run) else {
        return;
    };

    // 5b. Now that we exclusively own this route, fetch project metadata and provision/rotate
    //     the isolated git worktree (failing closed to read_review_reply on git errors).
    let project_meta: Option<Project> = agent
        .client
        .list_projects()
        .await
        .ok()
        .and_then(|list| list.into_iter().find(|p| p.slug == *project_slug));
    let default_branch = project_meta
        .as_ref()
        .map(|p| p.default_branch.trim())
        .filter(|b| !b.is_empty())
        .unwrap_or("main");
    let workspace =
        resolve_turn_workspace(agent, trigger, cwd, worktree_root, default_branch).await;
    let turn_profile = workspace.profile;
    let effective_cwd = workspace.cwd;
    let worktree_branch = workspace.branch;
    let worktree_rotated_from = workspace.rotated_from;
    let worktree_dirty_warning = workspace.dirty_warning;

    // If post-claim provisioning rotated the branch or failed closed into a different cwd/profile,
    // persist the actual workspace on both the run and route BEFORE starting the driver so live
    // observers see the true branch and a directory mismatch never attempts `--resume`.
    let cwd_diverged = effective_cwd != preview_cwd;
    let branch_diverged = worktree_branch != preview_branch;
    let profile_diverged = turn_profile != preview_profile;
    if cwd_diverged || branch_diverged || profile_diverged {
        let fallback_sid = if cwd_diverged {
            needs_fresh_session = true;
            if caps.supports_preassigned_session_id {
                Some(Uuid::new_v4().to_string())
            } else {
                None
            }
        } else {
            None
        };
        let ws_update = UpdateDispatchRunWorkspace {
            run_id: run.id.clone(),
            cwd: effective_cwd.to_string_lossy().to_string(),
            worktree_branch: worktree_branch.clone(),
            permission_profile: turn_profile,
            clear_session_id: cwd_diverged,
            session_id: fallback_sid.clone(),
            expected_agent_id: None,
        };
        match agent.client.update_dispatch_run_workspace(&ws_update).await {
            Ok((_updated_run, updated_route)) => {
                route = updated_route;
            }
            Err(err) => {
                warn!(
                    agent = %agent_id,
                    run_id = %run.id,
                    error = %err,
                    "failed to sync post-claim workspace update to Hub"
                );
                if cwd_diverged {
                    route.session_id = fallback_sid.unwrap_or_default();
                }
            }
        }
    }
    let thread_meta = match scope.reply_channel.strip_prefix("thread:") {
        Some(tid) if !tid.trim().is_empty() => agent.client.get_thread(tid).await.ok(),
        _ => None,
    };
    let project_live_settings = snapshot
        .project_settings
        .iter()
        .find(|p| p.project_slug.eq_ignore_ascii_case(project_slug));
    let turn_phase = resolve_turn_phase(
        &trigger.message,
        scope,
        turn_profile,
        thread_meta.as_ref().map(|t| t.category.as_str()),
        trigger.lead_roster.is_some(),
    );
    let (turn_model, turn_effort) = resolve_turn_model_selection(
        agent_id,
        turn_phase,
        project_live_settings,
        effective.model.as_deref(),
    );
    let run_reason = match (&turn_model, &turn_effort) {
        (Some(m), Some(e)) => Some(format!("{turn_phase} · {m} ({e})")),
        (Some(m), None) => Some(format!("{turn_phase} · {m}")),
        (None, Some(e)) => Some(format!("{turn_phase} · default ({e})")),
        (None, None) => None,
    };
    debug!(
        agent = %agent_id,
        project = %project_slug,
        scope = %scope.scope_key,
        phase = %turn_phase,
        model = ?turn_model,
        effort = ?turn_effort,
        "resolved turn phase and model selection"
    );

    let running = [RunEventInput {
        ts: None,
        data: RunEventData::State {
            state: DispatchRunState::Running,
            reason: run_reason,
        },
    }];
    if let Err(err) = agent.client.append_run_events(&run.id, &running).await {
        debug!(run_id = %run.id, error = %err, "failed to mark run running");
    }

    // 6. Gather bounded context, select trusted project skills for this turn's phase, and build
    //    the provenance-tagged stdin prompt.
    let trusted_skills = match agent.client.list_project_skills(project_slug).await {
        Ok(list) => list,
        Err(err) => {
            warn!(
                agent = %agent_id,
                project = %project_slug,
                run_id = %run.id,
                error = %err,
                "failed to load project skills; continuing without playbooks"
            );
            let err_event = [RunEventInput {
                ts: None,
                data: RunEventData::Error {
                    message: format!("failed to load project skills: {err}"),
                },
            }];
            if let Err(post_err) = agent.client.append_run_events(&run.id, &err_event).await {
                debug!(run_id = %run.id, error = %post_err, "failed to record skills fetch error event");
            }
            Vec::new()
        }
    };
    let skill_mode = skill_mode_for_turn_phase(turn_phase, turn_profile, &trigger.message);
    let selected_skills = select_skills_for_mode(
        &trusted_skills,
        skill_mode,
        DEFAULT_SKILLS_PROMPT_CHAR_BUDGET,
    );
    if !selected_skills.active_names.is_empty() || selected_skills.dropped_count > 0 {
        let skill_event = [RunEventInput {
            ts: None,
            data: RunEventData::Skills {
                mode: selected_skills.mode,
                skills: selected_skills.active_names.clone(),
                truncated: selected_skills.truncated_names.clone(),
                dropped: selected_skills.dropped_count,
            },
        }];
        if let Err(err) = agent.client.append_run_events(&run.id, &skill_event).await {
            debug!(run_id = %run.id, error = %err, "failed to record active skills event");
        }
    }
    let channel_msgs = agent
        .client
        .read_messages(Some(project_slug), Some(&scope.reply_channel), None, 40)
        .await
        .unwrap_or_else(|_| vec![trigger.message.clone()]);

    let prev_seq = existing_route.map_or(0, |r| r.last_dispatched_seq);
    let (prior_context, new_messages): (Vec<Message>, Vec<Message>) = channel_msgs
        .into_iter()
        .partition(|m| m.seq <= prev_seq && m.seq < trigger.message.seq);
    let new_messages = if new_messages.is_empty() {
        vec![trigger.message.clone()]
    } else {
        new_messages
    };
    let highest_seq = new_messages
        .iter()
        .map(|m| m.seq)
        .max()
        .unwrap_or(trigger.message.seq);

    let resume_existing = !needs_fresh_session && !route.session_id.trim().is_empty();
    let allow_approval_gated_merge =
        turn_profile == PermissionProfile::WorktreeEdit && trigger.allow_approval_gated_merge;
    let skills_section = (!selected_skills.prompt_section.is_empty())
        .then_some(selected_skills.prompt_section.as_str());
    let prompt = build_turn_prompt(&TurnPromptInput {
        agent_id,
        project: project_meta.as_ref(),
        thread: thread_meta.as_ref(),
        project_slug,
        scope_key: &scope.scope_key,
        reply_channel: &scope.reply_channel,
        permission_profile: turn_profile,
        cwd: Some(effective_cwd.as_path()),
        worktree_branch: worktree_branch.as_deref(),
        worktree_rotated_from: worktree_rotated_from.as_deref(),
        worktree_dirty_warning: worktree_dirty_warning.as_deref(),
        allow_approval_gated_merge,
        resumed: resume_existing,
        prior_context: &prior_context,
        new_messages: &new_messages,
        lead_roster: trigger.lead_roster.as_deref(),
        skills_section,
    });

    // 7. Keep an honest live typing heartbeat running for the entire turn:
    //    - Before the agent calls `bridge_ack`: `"starting session"`.
    //    - After `bridge_ack` (until the agent posts a reply or the turn exits):
    //      `"working in worktree"` / `"working"`, preserving any fresh custom status
    //      the agent itself set via `bridge_typing`.
    let typing_agent = Arc::clone(agent);
    let typing_trigger = trigger.clone();
    let typing_proj = project_slug.clone();
    let typing_ch = scope.reply_channel.clone();
    let typing_working_status = post_ack_typing_status(turn_profile);
    let typing_task = tokio::spawn(async move {
        let mut acked = false;
        loop {
            if acked {
                let preserve_custom = typing_agent
                    .client
                    .list_typing(&typing_proj, &typing_ch)
                    .await
                    .is_ok_and(|list| {
                        has_fresh_custom_typing(&list, &typing_agent.config.agent_id, now_utc())
                    });
                if !preserve_custom {
                    typing_agent
                        .client
                        .set_typing(&typing_proj, &typing_ch, true, Some(typing_working_status))
                        .await;
                }
            } else {
                typing_agent
                    .client
                    .set_typing(&typing_proj, &typing_ch, true, Some("starting session"))
                    .await;
            }
            tokio::time::sleep(Duration::from_secs(15)).await;
            match check_agent_message_progress(&typing_agent, &typing_trigger).await {
                AgentMessageProgress::Replied => break,
                AgentMessageProgress::Acked => acked = true,
                AgentMessageProgress::Unhandled => {}
            }
        }
    });

    // 8. Execute the underlying runtime driver, streaming events and honoring cancels.
    let (live, hooks) = LiveRun::start(
        &agent.client,
        &run.id,
        effective_cwd.clone(),
        caps.streams_events,
        caps.supports_cancel,
    );
    let turn_req = DriverTurnRequest {
        agent_id: agent_id.clone(),
        project_slug: project_slug.clone(),
        scope_key: scope.scope_key.clone(),
        reply_channel: scope.reply_channel.clone(),
        cwd: effective_cwd,
        permission_profile: turn_profile,
        allow_approval_gated_merge,
        hub_url: agent.client.base_url().to_string(),
        bridge_token: agent.token.clone(),
        session_id: route.session_id.clone(),
        resume_existing,
        prompt,
        timeout_secs: effective.turn_timeout_secs,
        model: turn_model,
        effort: turn_effort,
        allowed_tools: effective.effective_allowed_tools_for_profile(turn_profile),
        extra_args: effective.extra_args.clone(),
        hooks,
    };
    let driver_res = agent.driver.run_turn(turn_req).await;
    let streamed_lines = live.finish().await;

    typing_task.abort();
    agent
        .client
        .set_typing(project_slug, &scope.reply_channel, false, None)
        .await;

    // 9. Complete the dispatch run and update server-owned session state atomically.
    let completion = match driver_res {
        Ok(output) => {
            info!(
                agent = %agent_id,
                scope = %scope.scope_key,
                run_id = %run.id,
                session_id = ?output.session_id,
                "routed turn succeeded"
            );
            CompleteDispatchRun {
                run_id: run.id,
                run_state: DispatchRunState::Succeeded,
                session_state: SessionState::Idle,
                session_id: output.session_id,
                clear_session_id: false,
                last_dispatched_seq: Some(highest_seq),
                human_triggered: trigger.human_triggered,
                summary: output.summary,
                error: None,
                expected_agent_id: None,
                worktree_branch: worktree_branch.clone(),
                usage: output.usage,
            }
        }
        Err(DriverError::Cancelled) => {
            info!(agent = %agent_id, scope = %scope.scope_key, run_id = %run.id, "routed turn cancelled");
            // Keep the session so a queued steer can resume it, unless a cold start was stopped
            // before the CLI produced any output (the session may never have been created).
            let session_started = resume_existing || streamed_lines > 0;
            CompleteDispatchRun {
                run_id: run.id,
                run_state: DispatchRunState::Cancelled,
                session_state: SessionState::Idle,
                session_id: None,
                clear_session_id: !session_started,
                last_dispatched_seq: Some(highest_seq),
                human_triggered: trigger.human_triggered,
                summary: None,
                error: Some("cancelled by operator".to_string()),
                expected_agent_id: None,
                worktree_branch: worktree_branch.clone(),
                usage: None,
            }
        }
        Err(DriverError::TimedOut { timeout_secs }) => {
            warn!(agent = %agent_id, scope = %scope.scope_key, timeout_secs, "routed turn timed out");
            CompleteDispatchRun {
                run_id: run.id,
                run_state: DispatchRunState::TimedOut,
                session_state: SessionState::Failed,
                session_id: None,
                clear_session_id: !resume_existing,
                last_dispatched_seq: None,
                human_triggered: trigger.human_triggered,
                summary: None,
                error: Some(format!("turn timed out after {timeout_secs}s")),
                expected_agent_id: None,
                worktree_branch: worktree_branch.clone(),
                usage: None,
            }
        }
        Err(err) => {
            warn!(agent = %agent_id, scope = %scope.scope_key, error = %err, "routed turn failed");
            CompleteDispatchRun {
                run_id: run.id,
                run_state: DispatchRunState::Failed,
                session_state: SessionState::Failed,
                session_id: None,
                clear_session_id: !resume_existing,
                last_dispatched_seq: None,
                human_triggered: trigger.human_triggered,
                summary: None,
                error: Some(err.to_string()),
                expected_agent_id: None,
                worktree_branch,
                usage: None,
            }
        }
    };

    if let Err(err) = agent.client.complete_dispatch_run(&completion).await {
        warn!(agent = %agent_id, error = %err, "failed to report dispatch run completion to Hub");
    }
}

const MAX_GRACE_WINDOW_RETRIES: usize = 6;

/// Loops across interactive waiter grace windows (releasing any concurrency permit before
/// sleeping), standing down ONLY when a live `Active` waiter is connected, the global pause
/// switch is set, or the agent has already acknowledged/replied to the triggering message.
async fn acquire_permit_after_waiters(
    agent: &Arc<AgentRuntimeHandle>,
    trigger: &PendingTrigger,
) -> Option<(crate::hub_client::DispatchSnapshot, DynamicPermit)> {
    let agent_id = &agent.config.agent_id;
    let project_slug = &trigger.message.project_slug;
    let channel = &trigger.message.channel;

    for attempt in 0..=MAX_GRACE_WINDOW_RETRIES {
        let snapshot = match agent.client.get_dispatch_status(Some(agent_id)).await {
            Ok(s) => s,
            Err(err) => {
                warn!(agent = %agent_id, error = %err, "failed to query dispatch status");
                return None;
            }
        };
        if snapshot.control.paused {
            info!(agent = %agent_id, seq = trigger.message.seq, "dispatcher paused globally; skipping");
            return None;
        }

        let now = now_utc();
        match evaluate_waiter_standdown(&snapshot.waiters, agent_id, project_slug, channel, now) {
            WaiterStandDown::Active => {
                info!(
                    agent = %agent_id,
                    seq = trigger.message.seq,
                    channel = %channel,
                    "interactive bridge_wait listener actively connected; standing down"
                );
                return None;
            }
            WaiterStandDown::GraceWindow { until } => {
                if attempt == MAX_GRACE_WINDOW_RETRIES {
                    warn!(agent = %agent_id, seq = trigger.message.seq, "waiter grace retry cap reached; standing down");
                    return None;
                }
                sleep_through_grace(agent_id, trigger.message.seq, now, until).await;
                if message_already_handled_by_agent(agent, trigger).await {
                    return None;
                }
                continue;
            }
            WaiterStandDown::None => {}
        }

        let live_cfg = effective_agent_config(&agent.config, &snapshot.agent_settings);
        let permit = agent.concurrency.acquire(live_cfg.max_concurrent).await;

        // Re-check waiters & pause right after acquiring the concurrency permit.
        let fresh = match agent.client.get_dispatch_status(Some(agent_id)).await {
            Ok(s) => s,
            Err(err) => {
                warn!(agent = %agent_id, error = %err, "post-permit dispatch status check failed");
                return None;
            }
        };
        if fresh.control.paused {
            info!(agent = %agent_id, seq = trigger.message.seq, "dispatcher paused while queued; skipping");
            return None;
        }

        let post_now = now_utc();
        match evaluate_waiter_standdown(&fresh.waiters, agent_id, project_slug, channel, post_now) {
            WaiterStandDown::None => {
                if attempt > 0 && message_already_handled_by_agent(agent, trigger).await {
                    return None;
                }
                return Some((fresh, permit));
            }
            WaiterStandDown::Active => {
                info!(agent = %agent_id, seq = trigger.message.seq, "active interactive waiter appeared while queued; standing down");
                return None;
            }
            WaiterStandDown::GraceWindow { until } => {
                // Release the concurrency permit BEFORE sleeping so other scopes are never blocked.
                drop(permit);
                if attempt == MAX_GRACE_WINDOW_RETRIES {
                    warn!(agent = %agent_id, seq = trigger.message.seq, "post-permit waiter grace retry cap reached; standing down");
                    return None;
                }
                sleep_through_grace(agent_id, trigger.message.seq, post_now, until).await;
                if message_already_handled_by_agent(agent, trigger).await {
                    return None;
                }
            }
        }
    }
    None
}

async fn sleep_through_grace(
    agent_id: &str,
    trigger_seq: i64,
    now: jiff::Timestamp,
    until: jiff::Timestamp,
) {
    let wait_secs = until.as_second().saturating_sub(now.as_second()).max(0);
    let delay = Duration::from_secs(u64::try_from(wait_secs).unwrap_or(0) + 1);
    info!(
        agent = %agent_id,
        seq = trigger_seq,
        wait_secs = delay.as_secs(),
        "interactive waiter in grace window; deferring re-check until grace expires"
    );
    tokio::time::sleep(delay).await;
}

/// Progress state of an agent on a triggering message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentMessageProgress {
    /// Agent has neither acknowledged the triggering message nor posted a reply after it.
    Unhandled,
    /// Agent has acknowledged the triggering message via `bridge_ack`, but has not replied yet.
    Acked,
    /// Agent has already posted a reply (`seq > trigger_seq`) in the same channel.
    Replied,
}

/// Classifies whether `agent_id` has acknowledged or replied to `trigger_seq` in `msgs`.
#[must_use]
pub fn classify_agent_message_progress(
    msgs: &[Message],
    trigger_seq: i64,
    agent_id: &str,
) -> AgentMessageProgress {
    if msgs
        .iter()
        .any(|m| m.seq > trigger_seq && m.author_id.eq_ignore_ascii_case(agent_id))
    {
        return AgentMessageProgress::Replied;
    }
    if msgs.iter().any(|m| {
        m.seq == trigger_seq
            && m.reads
                .iter()
                .any(|r| r.reader_id.eq_ignore_ascii_case(agent_id))
    }) {
        return AgentMessageProgress::Acked;
    }
    AgentMessageProgress::Unhandled
}

/// Returns the dispatcher's truthful post-ack typing heartbeat label for `profile`.
#[must_use]
pub const fn post_ack_typing_status(profile: PermissionProfile) -> &'static str {
    match profile {
        PermissionProfile::WorktreeEdit => "working in worktree",
        PermissionProfile::ReadReviewReply => "working",
    }
}

/// Returns `true` when `agent_id` currently has a custom (non-generic) typing status that still
/// has more than 12 seconds before expiry, so the dispatcher's heartbeat does not clobber it.
#[must_use]
pub fn has_fresh_custom_typing(
    indicators: &[TypingIndicator],
    agent_id: &str,
    now: jiff::Timestamp,
) -> bool {
    const PRESERVE_THRESHOLD_SECS: i64 = 12;
    indicators.iter().any(|ind| {
        if !ind.agent_id.eq_ignore_ascii_case(agent_id) {
            return false;
        }
        let Some(status) = ind.status.as_deref().map(str::trim) else {
            return false;
        };
        if status.is_empty()
            || status.eq_ignore_ascii_case("typing")
            || status.eq_ignore_ascii_case("starting session")
            || status.eq_ignore_ascii_case("working")
            || status.eq_ignore_ascii_case("working in worktree")
        {
            return false;
        }
        ind.expires_at
            .parse::<jiff::Timestamp>()
            .is_ok_and(|exp| exp.as_second() - now.as_second() > PRESERVE_THRESHOLD_SECS)
    })
}

async fn check_agent_message_progress(
    agent: &Arc<AgentRuntimeHandle>,
    trigger: &PendingTrigger,
) -> AgentMessageProgress {
    let agent_id = &agent.config.agent_id;
    let since = trigger.message.seq.saturating_sub(1);
    match agent
        .client
        .read_messages(
            Some(&trigger.message.project_slug),
            Some(&trigger.message.channel),
            Some(since),
            40,
        )
        .await
    {
        Ok(msgs) => classify_agent_message_progress(&msgs, trigger.message.seq, agent_id),
        Err(_) => AgentMessageProgress::Unhandled,
    }
}

async fn message_already_handled_by_agent(
    agent: &Arc<AgentRuntimeHandle>,
    trigger: &PendingTrigger,
) -> bool {
    let progress = check_agent_message_progress(agent, trigger).await;
    if progress != AgentMessageProgress::Unhandled {
        info!(
            agent = %agent.config.agent_id,
            seq = trigger.message.seq,
            ?progress,
            "interactive session already acked/replied during grace; standing down"
        );
        return true;
    }
    false
}

fn utc_day_start_rfc3339() -> String {
    let ts = now_rfc3339();
    let date_prefix = ts.get(..10).unwrap_or("1970-01-01");
    format!("{date_prefix}T00:00:00.000Z")
}

#[cfg(test)]
mod reloader_tests {
    use super::*;
    use crate::config::{DriverRuntime, ProjectDispatchConfig};

    #[test]
    fn reloader_swaps_config_and_preserves_existing_concurrency_gate() {
        let dir = std::env::temp_dir().join(format!("bridge-reloader-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let tok = dir.join("agent.token");
        std::fs::write(&tok, "secret-token-123\n").unwrap();

        let make_cfg = |allow_edit: bool, hub_url: &str| DispatchConfig {
            enabled: true,
            hub_url: hub_url.to_string(),
            worker_id: Some("test-worker".to_string()),
            token_file: Some(tok.clone()),
            poll_interval_secs: 5,
            waiter_grace_secs: 20,
            projects: BTreeMap::from([(
                "penny".to_string(),
                ProjectDispatchConfig {
                    enabled: true,
                    cwd: dir.clone(),
                    allow_agent_worktree_edit: allow_edit,
                    allow_approval_gated_merge: false,
                    lead_agent: None,
                },
            )]),
            agents: vec![AgentDispatchConfig {
                agent_id: "neon-mac".to_string(),
                display_name: Some("Neon".to_string()),
                runtime: DriverRuntime::Agy,
                enabled: true,
                binary: None,
                token_file: Some(tok.clone()),
                allowed_projects: vec!["penny".to_string()],
                permission_profile: PermissionProfile::WorktreeEdit,
                model: None,
                max_concurrent: 2,
                turn_timeout_secs: 600,
                daily_turn_cap: 100,
                rotate_after_turns: 25,
                rotate_after_idle_secs: 14_400,
                max_agent_bounces: 8,
                allowed_tools: Vec::new(),
                extra_args: Vec::new(),
            }],
        };

        let runner = DispatcherRunner::from_config(
            make_cfg(false, "http://127.0.0.1:7777"),
            false,
            &BTreeMap::new(),
        )
        .unwrap();
        let before_gate = Arc::clone(&runner.current_snapshot().agents[0].concurrency);
        let reloader = runner.reloader();

        let outcome = reloader
            .reload(make_cfg(true, "http://127.0.0.1:7777"))
            .unwrap();
        assert!(!outcome.hub_url_changed);
        assert!(outcome.enabled);
        assert_eq!(outcome.project_count, 1);
        assert_eq!(outcome.agent_count, 1);
        assert!(reloader.current_config().projects["penny"].allow_agent_worktree_edit);
        let after_gate = Arc::clone(&runner.current_snapshot().agents[0].concurrency);
        assert!(Arc::ptr_eq(&before_gate, &after_gate));

        let url_outcome = reloader
            .reload(make_cfg(true, "http://127.0.0.1:7778"))
            .unwrap();
        assert!(url_outcome.hub_url_changed);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
