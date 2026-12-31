//! Record-first Auto-Routing Session Dispatcher daemon loop with SSE streaming, catch-up
//! polling, per-agent concurrency caps, per-scope serialized coalescing, and dry-run support.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use bridge_core::{
    ActiveWaiter, AgentDispatchSettings, AgentRole, ApprovalKind, ApprovalOptionInput,
    BuildPriority, ClaimDispatch, CompleteDispatchRun, DEFAULT_SKILLS_PROMPT_CHAR_BUDGET,
    DispatchRunState, GOAL_BUDGET_CLAIM_REASON, HubEvent, MEMBER_LIMIT_CLAIM_REASON, Message,
    MessageSource, NotStartedReason, PermissionProfile, PostTurnContext, PreTurnContext, Project,
    RunEventData, RunEventInput, SENDTO_EXTERNAL_REF_PREFIX, SessionLifecycleEvent,
    SessionLifecycleKind, SessionRoute, SessionState, SubagentTask, SubagentWorktreeMode,
    TALK_ONLY_CLAIM_REASON, THREAD_OP_EXTERNAL_REF_PREFIX, TOOL_APPROVAL_ALLOW_ALWAYS_PREFIX,
    TOOL_APPROVAL_ALLOW_ONCE, TOOL_APPROVAL_DENY, TOOL_COMMAND_APPROVAL_ACTION_KIND,
    ThreadWakeMode, ToolCommandApprovalEffect, ToolchainPreset, TypingIndicator,
    UpdateDispatchRunWorkspace, WORK_BUSY_CLAIM_REASON, extract_approvable_command_scopes,
    now_rfc3339, now_utc, resolve_tool_command_approval_effect, select_skills_for_mode,
    subagent_id_from_channel,
};
use tokio::sync::{Mutex, Notify, OnceCell, mpsc, watch};
use tokio::task::JoinSet;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::config::{
    AgentDispatchConfig, DispatchConfig, EffectiveProjectPolicy, ProjectDispatchConfig,
    ProjectMergePolicy,
};
use crate::driver::{
    AgentDriver, DriverError, DriverTurnOutput, DriverTurnRequest, TurnHooks, driver_for_agent,
};
use crate::hub_client::{DispatchedHeaders, HubClient, is_refusal};
use crate::lease_shims::{
    TurnLeaseEnv, ensure_lease_shims, lease_shim_dir_for_worktree_root,
    lease_socket_path_for_worktree_root, resolve_bridge_binary,
};
use crate::prompt::{TurnPromptInput, build_turn_prompt, retry_prompt};
use crate::router::{
    LeadRouting, ResolvedScope, RoutePolicyDecision, SkipReason, TriggerDecision, WaiterStandDown,
    evaluate_route_policy, evaluate_trigger_with_wake_mode, evaluate_waiter_standdown,
    message_requests_read_only_mode, message_targets_agent, resolve_lead_routing,
    resolve_turn_model_selection, resolve_turn_permission_profile,
    resolve_turn_permission_profile_for_message, resolve_turn_phase, skill_mode_for_turn_phase,
};
use crate::run_live::{CancelCause, LiveRun};
use crate::worktree::{
    WorktreeLock, WorktreeLockHandle, default_worktree_root, ensure_worktree_cargo_target_dir,
    ensure_worktree_for_branch, existing_worktree, prune_merged_ephemeral_worktrees,
    read_worktree_lock_holder, resolve_worktree_location, try_acquire_worktree_lock,
    worktree_lock_path_for_scope,
};

mod call_deliver;
mod call_prompt;
mod calls;
mod completion;
mod memory;
mod notes;
mod retry;
mod shutdown;
mod usage_limit;

use completion::{Start, record_start, report_completion};
use memory::{
    HandoffSessionTransition, TurnStartSessionTransition, build_handoff_session_event,
    build_turn_start_session_event, collect_worktree_changed_paths, fetch_pre_turn_context,
    merge_touched_paths, non_empty_trimmed, notify_post_turn_context,
    notify_session_lifecycle_event, primary_workstream_key, spawn_session_lifecycle_event,
};
pub use memory::{
    MAX_MEMORY_RECALL_QUERY_CHARS, MAX_POST_TURN_SUMMARY_CHARS, MAX_RECENTLY_INJECTED_MEMORY_IDS,
    MEMORY_RECALL_HOOK_ID, MemoryInjectionMeta, SessionMemoryState, TurnContextOutcome,
    build_memory_recall_query, build_post_turn_trigger_summary, extract_memory_injection_meta,
    extract_touched_paths_from_turn, format_session_lifecycle_reason,
    legacy_recall_request_from_pre_turn, truncate_utf8_summary,
};
use notes::{note, note_dropped, note_trigger, note_trigger_until};
use retry::{DEFAULT_RETRY_DELAYS, RetryWait, is_retryable, session_missing, wait_to_retry};
use shutdown::{DEFAULT_DRAIN_GRACE, keep_asking, stop_signal};
pub(crate) use shutdown::{Stop, reached};
use usage_limit::UsageLimits;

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
#[allow(clippy::struct_excessive_bools)]
struct PendingTrigger {
    message: Message,
    scope: ResolvedScope,
    human_triggered: bool,
    /// `message` was typed in the web app by a member whose work this dispatcher may take: on a
    /// collaborator's machine that member or someone they gave a work grant, on the hub owner's a
    /// teammate.
    from_member: bool,
    escalate_worktree: bool,
    allow_approval_gated_merge: bool,
    /// `Some(roster)` when this agent is the project's triage lead handling an `@all` message;
    /// `roster` lists the other agents it can hand off to.
    lead_roster: Option<Vec<String>>,
    /// Earlier triggers folded into this one while the scope was busy.
    coalesced_seqs: Vec<i64>,
    /// The message predates this dispatcher run, so it is being caught up on.
    replayed: bool,
    /// This dispatcher runs on a member's machine, not beside the hub.
    collaborator: bool,
    /// This message's turn was cut off, so an acknowledgement may be that turn's own.
    interrupted: Option<CutOff>,
}

/// What cut a turn off before it finished. The hub lets its message run once more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CutOff {
    Restart,
    UsageLimit,
}

impl PendingTrigger {
    /// The oldest message this trigger stands for.
    fn first_seq(&self) -> i64 {
        self.coalesced_seqs
            .iter()
            .fold(self.message.seq, |first, &seq| first.min(seq))
    }

    /// Folds an earlier trigger into this one, keeping its human priority and escalation. The hub
    /// gives the turn the least access of everyone in the batch.
    fn absorb(&mut self, earlier: Self) {
        self.human_triggered |= earlier.human_triggered;
        self.escalate_worktree |= earlier.escalate_worktree;
        self.allow_approval_gated_merge |= earlier.allow_approval_gated_merge;
        // Keep triage duty if any coalesced trigger was an @all the lead must triage.
        if self.lead_roster.is_none() {
            self.lead_roster = earlier.lead_roster;
        }
        let mut seqs = earlier.coalesced_seqs;
        seqs.push(earlier.message.seq);
        seqs.append(&mut self.coalesced_seqs);
        self.coalesced_seqs = seqs;
    }
}

#[derive(Debug, Default)]
struct ScopeQueueState {
    running: bool,
    /// Oldest message the current turn still has to deliver.
    active_seq: Option<i64>,
    /// Every message in the current turn's batch.
    active_batch: Vec<i64>,
    pending: Option<PendingTrigger>,
}

impl ScopeQueueState {
    /// Makes `trigger` the current turn. Until the hub records its claim, a restart has to
    /// redeliver the whole batch.
    fn activate(&mut self, trigger: &PendingTrigger) {
        self.running = true;
        self.active_seq = Some(trigger.first_seq());
        self.active_batch.clone_from(&trigger.coalesced_seqs);
        self.active_batch.push(trigger.message.seq);
    }

    /// Whether the running or queued turn already carries `seq`, so it is being redelivered.
    fn carries(&self, seq: i64) -> bool {
        self.running
            && (self.active_batch.contains(&seq)
                || self
                    .pending
                    .as_ref()
                    .is_some_and(|p| p.message.seq == seq || p.coalesced_seqs.contains(&seq)))
    }

    /// The hub recorded the claim. It refuses only the triggering message a second time, so the
    /// rest of the batch must not be redelivered.
    fn claimed(&mut self, trigger: &PendingTrigger) {
        self.active_seq = Some(trigger.message.seq);
    }

    /// The oldest message a restart would have to redeliver.
    fn first_undelivered_seq(&self) -> Option<i64> {
        let pending = self.pending.as_ref().map(PendingTrigger::first_seq);
        self.active_seq.into_iter().chain(pending).min()
    }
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

    /// Whether a turn would have to wait for another to end.
    fn is_full(&self, max_concurrent: usize) -> bool {
        max_concurrent > 0
            && *self
                .active
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                >= max_concurrent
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

/// An agent's `dispatch.toml` entry with the live settings saved in the hub applied over it.
#[must_use]
pub fn effective_agent_config(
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
type SessionMemoryMap = Arc<Mutex<BTreeMap<ScopeMapKey, SessionMemoryState>>>;

/// Long-running (or single-pass `--once`) auto-routing session dispatcher.
pub struct DispatcherRunner {
    snapshot: Arc<RwLock<Arc<RunnerConfigSnapshot>>>,
    driver_overrides: Arc<BTreeMap<String, Arc<dyn AgentDriver>>>,
    worker_id: String,
    hub: HubClient,
    scopes: ScopeQueueMap,
    session_memories: SessionMemoryMap,
    worktree_root: PathBuf,
    dry_run: bool,
    /// `true` once shutdown begins, so turns held on the daily cap stop waiting and requeue.
    draining: watch::Sender<bool>,
    /// How far a shutdown has come. A `--once` pass drains without stopping.
    stopping: watch::Sender<Stop>,
    /// How long a shutdown lets running turns finish before it cuts them off.
    drain_grace: Duration,
    /// Agent and message of the turns that were cut off under an earlier dispatcher.
    interrupted: std::sync::Mutex<BTreeMap<(String, i64), CutOff>>,
    /// The usage limits that agents are waiting out.
    usage_limits: UsageLimits,
    capped_retry: Duration,
    /// The wait before each further attempt at a failed or timed-out turn.
    retry_delays: Arc<[Duration]>,
    /// The newest message that already existed when this run started.
    replay_through: AtomicI64,
    /// The handles of the member this dispatcher signs in as (`None` for the hub owner), fetched
    /// once.
    member_handles: OnceCell<Option<BTreeSet<String>>>,
}

/// Interval between background sweeps that prune clean, idle, merged ephemeral
/// (`pr-*`/`item-*`/`sub-*`) worktrees so temporary checkouts do not accumulate on disk.
const WORKTREE_PRUNE_INTERVAL: Duration = Duration::from_hours(6);

/// Initial delay after daemon startup before the first background worktree prune sweep.
const WORKTREE_PRUNE_INITIAL_DELAY: Duration = Duration::from_secs(60);

/// Minimum idle age an ephemeral worktree must have before automatic pruning removes it.
const WORKTREE_PRUNE_MIN_IDLE_AGE: Duration = Duration::from_hours(6);

/// The error on a run that a stopping dispatcher cut off.
const CUT_OFF: &str = "cut off by a dispatcher restart";

/// Refusal reason returned by `claim_dispatch` when a subagent was cancelled atomically before claim.
const SUBAGENT_CANCELLED_CLAIM_REASON: &str = "subagent_cancelled";

/// How often a turn held on the daily cap checks whether it may run.
const DEFAULT_CAPPED_RETRY: Duration = Duration::from_secs(30);

/// How often a turn waits before re-trying an OS-locked worktree (kept short so restart
/// takeovers proceed promptly once the previous turn finishes terminating its process group).
const WORKTREE_LOCK_RETRY: Duration = Duration::from_secs(1);

/// What a scope task needs to hold a capped turn without blocking shutdown.
struct CapHold {
    retry: Duration,
    /// The wait before each further attempt at a turn that failed.
    retry_delays: Arc<[Duration]>,
    draining: watch::Receiver<bool>,
    stopping: watch::Receiver<Stop>,
    live: Arc<RwLock<Arc<RunnerConfigSnapshot>>>,
    hub: HubClient,
    usage_limits: UsageLimits,
    session_memories: SessionMemoryMap,
    /// Set once the task holds a turn. From then on it retries in place and follows
    /// `dispatch.toml` reloads: requeueing would rewind the shared cursor across the whole hold.
    held: bool,
}

impl CapHold {
    fn stopping(&self) -> bool {
        *self.stopping.borrow() != Stop::No
    }

    /// Waits for the next check. `false` means the dispatcher is shutting down.
    async fn wait(&mut self) -> bool {
        self.wait_for(self.retry).await
    }

    /// Waits up to `duration` for the next check. `false` means the dispatcher is shutting down.
    async fn wait_for(&mut self, duration: Duration) -> bool {
        tokio::select! {
            biased;
            _ = self.draining.wait_for(|draining| *draining) => false,
            () = tokio::time::sleep(duration) => true,
        }
    }

    /// The agent and project as `dispatch.toml` currently has them, or which of them is gone.
    fn configured(
        &self,
        agent_id: &str,
        project_slug: &str,
    ) -> std::result::Result<(Arc<AgentRuntimeHandle>, ProjectDispatchConfig), NotStartedReason>
    {
        let live = self
            .live
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let agent = live
            .agents
            .iter()
            .find(|a| a.config.agent_id.eq_ignore_ascii_case(agent_id))
            .ok_or(NotStartedReason::AgentOff)?;
        let project = live
            .config
            .projects
            .iter()
            .find(|(slug, _)| slug.eq_ignore_ascii_case(project_slug))
            .map(|(_, p)| p)
            .filter(|p| live.config.enabled && p.enabled)
            .ok_or(NotStartedReason::ProjectOff)?;
        Ok((Arc::clone(agent), project.clone()))
    }
}

struct CursorState {
    poll: i64,
    persisted: i64,
    seen_sse: BTreeSet<i64>,
}

impl CursorState {
    const fn new(start: i64) -> Self {
        Self {
            poll: start,
            persisted: start,
            seen_sse: BTreeSet::new(),
        }
    }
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
            .as_deref()
            // As the hub stores it, so that the runner knows its own runs.
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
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
            session_memories: Arc::new(Mutex::new(BTreeMap::new())),
            worktree_root: default_worktree_root(),
            dry_run,
            draining: watch::Sender::new(false),
            stopping: watch::Sender::new(Stop::No),
            drain_grace: DEFAULT_DRAIN_GRACE,
            interrupted: std::sync::Mutex::new(BTreeMap::new()),
            usage_limits: UsageLimits::default(),
            capped_retry: DEFAULT_CAPPED_RETRY,
            retry_delays: Arc::new(DEFAULT_RETRY_DELAYS),
            replay_through: AtomicI64::new(0),
            member_handles: OnceCell::new(),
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

    /// Overrides how often a turn held on the daily cap is re-checked (primarily for tests).
    #[must_use]
    pub const fn with_capped_retry(mut self, retry: Duration) -> Self {
        self.capped_retry = retry;
        self
    }

    /// Overrides the wait before each further attempt at a failed or timed-out turn, and with it
    /// how many there are (primarily for tests).
    #[must_use]
    pub fn with_retry_delays(mut self, delays: &[Duration]) -> Self {
        self.retry_delays = delays.into();
        self
    }

    /// Overrides how long a shutdown lets running turns finish before it cuts them off (primarily
    /// for tests).
    #[must_use]
    pub const fn with_drain_grace(mut self, grace: Duration) -> Self {
        self.drain_grace = grace;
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
            .as_deref()
            // As the hub stores it, so that the runner knows its own runs.
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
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
            session_memories: Arc::new(Mutex::new(BTreeMap::new())),
            worktree_root: default_worktree_root(),
            dry_run,
            draining: watch::Sender::new(false),
            stopping: watch::Sender::new(Stop::No),
            drain_grace: DEFAULT_DRAIN_GRACE,
            interrupted: std::sync::Mutex::new(BTreeMap::new()),
            usage_limits: UsageLimits::default(),
            capped_retry: DEFAULT_CAPPED_RETRY,
            retry_delays: Arc::new(DEFAULT_RETRY_DELAYS),
            replay_through: AtomicI64::new(0),
            member_handles: OnceCell::new(),
        })
    }

    /// Runs the dispatcher daemon until `Ctrl-C` or `SIGTERM` (or one pass when `opts.once` is set).
    ///
    /// # Errors
    /// Returns an error if startup recovery or Hub connectivity fails fatally.
    pub async fn run(&self, opts: RunOptions) -> Result<DispatchStats> {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let ctrl_c_task = if opts.once {
            None
        } else {
            Some(tokio::spawn(async move {
                stop_signal().await;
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

        self.draining.send_replace(false);
        self.stopping.send_replace(Stop::No);

        // Read before turns are ended: a dispatcher still running them holds the cursor behind
        // their messages only until it notices.
        let mut cursor = CursorState::new(self.resolve_start_cursor(opts.since_seq).await?);
        self.recover_at_startup().await;
        self.replay_through
            .store(self.fetch_latest_seq().await?, Ordering::Relaxed);
        let (requeue_tx, mut requeue_rx) = mpsc::unbounded_channel::<i64>();
        info!(
            worker_id = %self.worker_id,
            hub = %initial.config.hub_url,
            dry_run = self.dry_run,
            start_cursor = cursor.poll,
            agents = initial.agents.len(),
            "bridge dispatcher ready"
        );

        let mut tasks = JoinSet::new();
        if opts.once {
            let (stats, _) = self
                .poll_since(&mut cursor, &mut tasks, &requeue_tx)
                .await?;
            self.finish_pass(&mut tasks, &mut requeue_rx, &mut cursor)
                .await;
            return Ok(stats);
        }

        let (tx, mut rx) = mpsc::channel::<SseSignal>(256);
        let sse_handle = spawn_sse_reconnect_loop(self.hub.clone(), tx);
        let (end_calls, calls_ended) = watch::channel(false);
        let calls = (!self.dry_run).then(|| tokio::spawn(self.call_host().run(calls_ended)));

        // Immediately catch up any messages posted while paused or across a Hub restart.
        let mut totals = DispatchStats::default();
        self.poll_and_accumulate(
            "startup catch-up",
            &mut cursor,
            &mut tasks,
            &requeue_tx,
            &mut totals,
        )
        .await;

        let mut current_poll_secs = initial.config.poll_interval_secs.max(3);
        let mut ticker = make_poll_ticker(current_poll_secs);
        let mut prune_ticker = tokio::time::interval_at(
            tokio::time::Instant::now() + WORKTREE_PRUNE_INITIAL_DELAY,
            WORKTREE_PRUNE_INTERVAL,
        );
        prune_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            let desired_poll_secs = self.current_snapshot().config.poll_interval_secs.max(3);
            if desired_poll_secs != current_poll_secs {
                current_poll_secs = desired_poll_secs;
                ticker = make_poll_ticker(current_poll_secs);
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
                Some(seq) = requeue_rx.recv() => {
                    self.rewind_cursor_for_seq(seq, &mut cursor).await;
                }
                Some(signal) = rx.recv() => {
                    self.handle_sse_signal(signal, &mut cursor, &mut tasks, &requeue_tx, &mut totals).await;
                }
                _ = ticker.tick() => {
                    self.poll_and_accumulate("dispatcher catch-up", &mut cursor, &mut tasks, &requeue_tx, &mut totals).await;
                }
                _ = prune_ticker.tick() => {
                    self.sweep_merged_worktrees().await;
                }
                Some(res) = tasks.join_next(), if !tasks.is_empty() => {
                    if let Err(err) = res {
                        warn!(error = %err, "dispatch turn task failed");
                    }
                    self.sync_persisted_cursor(&mut cursor).await;
                }
            }
        }

        sse_handle.abort();
        let _ = end_calls.send(true);
        if let Some(calls) = calls
            && let Err(err) = calls.await
        {
            warn!(error = %err, "voice call sessions did not end cleanly");
        }
        self.finish_shutdown(&mut tasks, &mut requeue_rx, &mut cursor)
            .await;
        Ok(totals)
    }

    /// What keeps this dispatcher's agents in the voice calls they are invited to.
    fn call_host(&self) -> calls::CallHost {
        calls::CallHost {
            snapshot: Arc::clone(&self.snapshot),
            hub: self.hub.clone(),
            usage_limits: self.usage_limits.clone(),
        }
    }

    async fn sweep_merged_worktrees(&self) {
        if self.dry_run {
            return;
        }
        let snap = self.current_snapshot();
        let active_paths: BTreeSet<PathBuf> = {
            let guard = self.scopes.lock().await;
            guard
                .iter()
                .filter(|(_, state)| state.running || state.pending.is_some())
                .map(|((agent_id, project_slug, scope_key), _)| {
                    resolve_worktree_location(
                        &self.worktree_root,
                        project_slug,
                        agent_id,
                        scope_key,
                    )
                    .path
                })
                .collect()
        };
        let hub_projects = self.hub.list_projects().await.unwrap_or_default();
        let projects: Vec<(String, PathBuf, String)> = snap
            .config
            .projects
            .iter()
            .filter(|(_, cfg)| cfg.enabled)
            .map(|(slug, cfg)| {
                let default_branch = hub_projects
                    .iter()
                    .find(|p| p.slug == *slug)
                    .map(|p| p.default_branch.trim())
                    .filter(|b| !b.is_empty())
                    .unwrap_or("main")
                    .to_string();
                (slug.clone(), cfg.cwd.clone(), default_branch)
            })
            .collect();
        if projects.is_empty() {
            return;
        }
        let root = self.worktree_root.clone();
        let results = tokio::task::spawn_blocking(move || {
            let mut summary = Vec::new();
            for (slug, cwd, default_branch) in projects {
                let report = prune_merged_ephemeral_worktrees(
                    &root,
                    &cwd,
                    &slug,
                    &default_branch,
                    &active_paths,
                    WORKTREE_PRUNE_MIN_IDLE_AGE,
                );
                if report.pruned > 0 || report.pruned_target_dirs > 0 {
                    summary.push((slug, report));
                }
            }
            summary
        })
        .await;
        if let Ok(pruned_projects) = results {
            for (slug, report) in pruned_projects {
                info!(
                    project = %slug,
                    pruned = report.pruned,
                    pruned_target_dirs = report.pruned_target_dirs,
                    kept_dirty = report.kept_dirty,
                    kept_unmerged = report.kept_unmerged,
                    kept_active = report.kept_active,
                    kept_recent = report.kept_recent,
                    "pruned clean merged ephemeral worktrees and idle cargo target dirs"
                );
            }
        }
    }

    async fn poll_and_accumulate(
        &self,
        label: &str,
        cursor: &mut CursorState,
        tasks: &mut JoinSet<()>,
        requeue_tx: &mpsc::UnboundedSender<i64>,
        totals: &mut DispatchStats,
    ) {
        match self.poll_since(cursor, tasks, requeue_tx).await {
            Ok((stats, _)) => totals.accumulate(&stats),
            Err(err) => warn!(error = %err, "{label} poll failed"),
        }
    }

    async fn resolve_start_cursor(&self, explicit_since: Option<i64>) -> Result<i64> {
        if let Some(seq) = explicit_since {
            return Ok(seq);
        }
        // Without an answer there may be one, and starting from the head would skip messages.
        let hub_snap = keep_asking("read the dispatch cursor", || {
            self.hub.get_dispatch_status(None)
        })
        .await
        .context("the hub did not say where to start")?;
        if let Some(saved) = hub_snap.control.cursor_seq {
            return Ok(saved);
        }
        // First-ever run on a DB with no saved cursor: start from current head so historical chat
        // is never replayed, and persist the baseline cursor so subsequent restarts catch up.
        let latest = self.fetch_latest_seq().await?;
        if !self.dry_run
            && let Err(err) = self.hub.set_dispatch_cursor(latest).await
        {
            warn!(error = %err, cursor = latest, "failed to persist initial dispatch cursor");
        }
        Ok(latest)
    }

    async fn safe_persisted_cursor(&self, poll_cursor: i64) -> i64 {
        let guard = self.scopes.lock().await;
        let min_inflight = guard
            .values()
            .filter_map(ScopeQueueState::first_undelivered_seq)
            .min();
        match min_inflight {
            Some(seq) => poll_cursor.min(seq.saturating_sub(1)),
            None => poll_cursor,
        }
    }

    async fn sync_persisted_cursor(&self, cursor: &mut CursorState) {
        if self.dry_run {
            return;
        }
        let safe = self.safe_persisted_cursor(cursor.poll).await;
        if safe == cursor.persisted {
            return;
        }
        match self.hub.set_dispatch_cursor(safe).await {
            Ok(_) => cursor.persisted = safe,
            Err(err) => warn!(error = %err, cursor = safe, "failed to persist dispatch cursor"),
        }
    }

    async fn rewind_cursor_for_seq(&self, seq: i64, cursor: &mut CursorState) {
        for state in self.scopes.lock().await.values_mut() {
            if !state.running && state.active_seq == Some(seq) {
                state.active_seq = None;
            }
        }
        let target = seq.saturating_sub(1);
        cursor.seen_sse.retain(|&s| s < seq);
        if target < cursor.poll {
            cursor.poll = target;
        }
        if target < cursor.persisted && !self.dry_run {
            match self.hub.set_dispatch_cursor(target).await {
                Ok(_) => cursor.persisted = target,
                Err(err) => {
                    warn!(error = %err, cursor = target, "failed to persist rewound dispatch cursor");
                }
            }
        }
    }

    async fn handle_sse_signal(
        &self,
        signal: SseSignal,
        cursor: &mut CursorState,
        tasks: &mut JoinSet<()>,
        requeue_tx: &mpsc::UnboundedSender<i64>,
        totals: &mut DispatchStats,
    ) {
        match signal {
            SseSignal::Event(ev) => match *ev {
                HubEvent::MessagePosted(msg) => {
                    if msg.seq > cursor.poll && !cursor.seen_sse.contains(&msg.seq) {
                        // Never advance `cursor.poll` from SSE, and only record `seen_sse`
                        // when not deferred (paused / transient status error) so catch-up polling
                        // guarantees delivery once unpaused or reconnected.
                        let outcome = self.handle_message(&msg, tasks, requeue_tx).await;
                        totals.accumulate(&outcome.stats);
                        if !outcome.deferred {
                            cursor.seen_sse.insert(msg.seq);
                        }
                    }
                }
                HubEvent::DispatchControlUpdated(ctrl) if !ctrl.paused => {
                    self.poll_and_accumulate(
                        "post-unpause catch-up",
                        cursor,
                        tasks,
                        requeue_tx,
                        totals,
                    )
                    .await;
                }
                _ => {}
            },
            SseSignal::Reconnected => {
                self.poll_and_accumulate(
                    "post-reconnect catch-up",
                    cursor,
                    tasks,
                    requeue_tx,
                    totals,
                )
                .await;
            }
        }
    }

    async fn fetch_latest_seq(&self) -> Result<i64> {
        let recent = self.hub.read_messages(None, None, None, 1).await?;
        Ok(recent.last().map_or(0, |m| m.seq))
    }

    async fn poll_since(
        &self,
        cursor: &mut CursorState,
        tasks: &mut JoinSet<()>,
        requeue_tx: &mpsc::UnboundedSender<i64>,
    ) -> Result<(DispatchStats, usize)> {
        let hub_snap = self.hub.get_dispatch_status(None).await?;
        if hub_snap.control.paused && !self.dry_run {
            // Freeze cursor while globally paused so every message sent during pause is delivered
            // automatically once resumed (even across a Hub restart).
            return Ok((DispatchStats::default(), 0));
        }

        let mut total_count = 0;
        let mut stats = DispatchStats::default();
        for _ in 0..10 {
            let messages = self
                .hub
                .read_messages(None, None, Some(cursor.poll), 100)
                .await?;
            let batch_len = messages.len();
            total_count += batch_len;
            let mut deferred = false;
            for msg in &messages {
                if msg.seq > cursor.poll {
                    if cursor.seen_sse.remove(&msg.seq) {
                        cursor.poll = msg.seq;
                    } else {
                        let outcome = self
                            .handle_message_with_status(msg, &hub_snap, tasks, requeue_tx)
                            .await;
                        stats.accumulate(&outcome.stats);
                        if outcome.deferred {
                            deferred = true;
                            break;
                        }
                        cursor.poll = msg.seq;
                    }
                }
            }
            if deferred || batch_len < 100 {
                break;
            }
        }
        cursor.seen_sse.retain(|&seq| seq > cursor.poll);
        self.sync_persisted_cursor(cursor).await;
        Ok((stats, total_count))
    }

    async fn handle_message(
        &self,
        msg: &Message,
        tasks: &mut JoinSet<()>,
        requeue_tx: &mpsc::UnboundedSender<i64>,
    ) -> HandleMessageOutcome {
        let hub_snap = match self.hub.get_dispatch_status(None).await {
            Ok(s) => s,
            Err(err) => {
                warn!(error = %err, seq = msg.seq, "deferring message: failed to query dispatch status");
                return HandleMessageOutcome::deferred();
            }
        };
        if hub_snap.control.paused && !self.dry_run {
            info!(
                seq = msg.seq,
                "dispatcher paused globally; deferring message until resumed"
            );
            // Nothing starts while it is paused. This says which agents the message waits for.
            self.handle_message_with_status(msg, &hub_snap, tasks, requeue_tx)
                .await;
            return HandleMessageOutcome::deferred();
        }
        self.handle_message_with_status(msg, &hub_snap, tasks, requeue_tx)
            .await
    }

    #[allow(clippy::too_many_lines)]
    async fn handle_message_with_status(
        &self,
        msg: &Message,
        hub_snap: &crate::hub_client::DispatchSnapshot,
        tasks: &mut JoinSet<()>,
        requeue_tx: &mpsc::UnboundedSender<i64>,
    ) -> HandleMessageOutcome {
        let mut stats = DispatchStats::default();
        let snap = self.current_snapshot();
        let proj_cfg = snap.config.projects.get(&msg.project_slug);
        let Some(proj_cfg) =
            proj_cfg.filter(|project| self.dry_run || (snap.config.enabled && project.enabled))
        else {
            self.note_project_off(&snap, msg).await;
            return HandleMessageOutcome::processed(stats);
        };
        let cwd = DispatchConfig::expand_tilde(&proj_cfg.cwd);

        let policy = EffectiveProjectPolicy::resolve(
            proj_cfg,
            &msg.project_slug,
            &hub_snap.project_settings,
        );
        if !policy.enabled && !self.dry_run {
            debug!(project = %msg.project_slug, seq = msg.seq, "project paused by live settings");
            self.note_project_off(&snap, msg).await;
            return HandleMessageOutcome::processed(stats);
        }

        let member_handles = match self
            .member_handles
            .get_or_try_init(|| self.hub.member_handles())
            .await
        {
            Ok(handles) => handles.as_ref(),
            Err(err) => {
                warn!(error = %err, seq = msg.seq, "deferring message: failed to query who this dispatcher is");
                return HandleMessageOutcome::deferred();
            }
        };
        // Members' own messages carry the `agent` role. One typed in the web app is a person's:
        // under a teammate's sign-in handle the hub lists for this dispatcher, or on a
        // collaborator's machine under a handle of theirs that isn't an agent here.
        let author = msg.author_id.to_ascii_lowercase();
        let own_handle = member_handles.as_ref().is_some_and(|handles| {
            handles.contains(&author)
                && !snap
                    .agents
                    .iter()
                    .any(|a| a.config.agent_id.eq_ignore_ascii_case(&author))
        });
        let from_member = msg.source == MessageSource::Web
            && (own_handle || hub_snap.teammates.contains(&author));
        let collaborator = member_handles.is_some();

        let mut effective = Vec::new();
        for agent in &snap.agents {
            let cfg = effective_agent_config(&agent.config, &hub_snap.agent_settings);
            if !cfg.enabled && !self.dry_run {
                note_dropped(agent, msg, NotStartedReason::AgentOff).await;
            } else if !policy.allows_agent(&cfg.agent_id) {
                if !self.dry_run {
                    note_dropped(agent, msg, NotStartedReason::NotAllowed).await;
                }
            } else {
                effective.push((agent, cfg));
            }
        }
        let roster: Vec<String> = effective
            .iter()
            .filter(|(_, cfg)| cfg.allows_project(&msg.project_slug))
            .map(|(_, cfg)| cfg.agent_id.trim().to_string())
            .collect();
        let lead = policy
            .lead_agent
            .as_deref()
            .filter(|lead| roster.iter().any(|a| a.eq_ignore_ascii_case(lead)));

        let thread_wake_mode = if let Some(tid) = msg.channel.strip_prefix("thread:")
            && !tid.trim().is_empty()
            && !msg.quiet
            && msg.source != MessageSource::System
            && !msg
                .external_ref
                .as_deref()
                .is_some_and(|r| r.starts_with(SENDTO_EXTERNAL_REF_PREFIX))
            && effective
                .iter()
                .any(|(_, cfg)| !message_targets_agent(msg, cfg))
        {
            match self.hub.get_thread(tid.trim()).await {
                Ok(thread) => thread.wake_mode,
                Err(err) => {
                    debug!(
                        thread_id = %tid,
                        error = %err,
                        "could not load thread wake_mode; defaulting to direct_mentions"
                    );
                    ThreadWakeMode::DirectMentions
                }
            }
        } else {
            ThreadWakeMode::DirectMentions
        };

        for (agent, effective_cfg) in &effective {
            match evaluate_trigger_with_wake_mode(msg, effective_cfg, thread_wake_mode) {
                TriggerDecision::Skip(reason) => {
                    debug!(
                        agent = %agent.config.agent_id,
                        seq = msg.seq,
                        ?reason,
                        "skipping message"
                    );
                    stats.skipped += 1;
                    let why = match reason {
                        SkipReason::UntrustedSource => NotStartedReason::UntrustedSource,
                        SkipReason::UntrustedAuthorRole => NotStartedReason::UntrustedAuthor,
                        SkipReason::ProjectNotAllowed => NotStartedReason::NotAllowed,
                        SkipReason::SelfAuthored | SkipReason::NotAddressed => continue,
                    };
                    if !self.dry_run {
                        note_dropped(agent, msg, why).await;
                    }
                }
                TriggerDecision::Dispatch {
                    scope,
                    human_triggered,
                } => {
                    // Redelivered after a restart: an acknowledged message was already seen, and
                    // must not lend its priority to newer messages queued with it.
                    if msg.seq <= self.replay_through.load(Ordering::Relaxed)
                        && self
                            .was_interrupted(&effective_cfg.agent_id, msg.seq)
                            .is_none()
                        && acked_by(msg, &effective_cfg.agent_id)
                    {
                        stats.skipped += 1;
                        continue;
                    }
                    let lead_roster = match resolve_lead_routing(msg, effective_cfg, lead) {
                        LeadRouting::DeferToLead => {
                            debug!(
                                agent = %agent.config.agent_id,
                                seq = msg.seq,
                                lead = ?lead,
                                "skipping @all message: project lead triages it"
                            );
                            stats.skipped += 1;
                            // It may have been waiting since before there was a lead.
                            if !self.dry_run {
                                note(agent, &msg.project_slug, &[msg.seq], None, None).await;
                            }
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
                    if hub_snap.control.paused && !self.dry_run {
                        let seqs = [msg.seq];
                        let paused = Some(NotStartedReason::Paused);
                        note(agent, &msg.project_slug, &seqs, paused, None).await;
                        continue;
                    }
                    self.dispatch_or_coalesce_agent(
                        agent,
                        msg,
                        scope,
                        human_triggered || from_member,
                        from_member,
                        collaborator,
                        lead_roster,
                        &policy,
                        &cwd,
                        tasks,
                        requeue_tx,
                        &mut stats,
                    )
                    .await;
                }
            }
        }

        HandleMessageOutcome::processed(stats)
    }

    /// Auto-routing is off for the project, which explains only agents that were named: nobody
    /// expects `@all` to start one there.
    async fn note_project_off(&self, snap: &RunnerConfigSnapshot, msg: &Message) {
        if !self.dry_run {
            for agent in &snap.agents {
                note_dropped(agent, msg, NotStartedReason::ProjectOff).await;
            }
        }
    }

    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    async fn dispatch_or_coalesce_agent(
        &self,
        agent: &Arc<AgentRuntimeHandle>,
        msg: &Message,
        scope: ResolvedScope,
        human_triggered: bool,
        from_member: bool,
        collaborator: bool,
        lead_roster: Option<Vec<String>>,
        policy: &EffectiveProjectPolicy,
        cwd: &Path,
        tasks: &mut JoinSet<()>,
        requeue_tx: &mpsc::UnboundedSender<i64>,
        stats: &mut DispatchStats,
    ) {
        let caps = agent.driver.capabilities();
        let escalate_worktree = turn_may_edit(
            &self.hub,
            agent,
            msg,
            &scope.scope_key,
            human_triggered,
            from_member,
            policy,
        )
        .await;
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
            from_member,
            escalate_worktree,
            allow_approval_gated_merge,
            lead_roster,
            coalesced_seqs: Vec::new(),
            replayed: msg.seq <= self.replay_through.load(Ordering::Relaxed),
            collaborator,
            interrupted: self.was_interrupted(&agent.config.agent_id, msg.seq),
        };

        // Said before the message is queued, so that whatever happens to it next has the last word.
        let busy = self
            .scopes
            .lock()
            .await
            .get(&key)
            .is_some_and(|scope| scope.running && !scope.carries(msg.seq));
        if busy {
            note_trigger(agent, &trigger, Some(NotStartedReason::ScopeBusy)).await;
        }

        let spawn_trigger = {
            let mut guard = self.scopes.lock().await;
            let entry = guard.entry(key.clone()).or_default();
            if entry.carries(msg.seq) {
                stats.skipped += 1;
                return;
            }
            if entry.running {
                if let Some(prev) = entry.pending.take() {
                    trigger.absorb(prev);
                }
                entry.pending = Some(trigger);
                None
            } else {
                entry.activate(&trigger);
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
        let requeue_clone = requeue_tx.clone();
        let hold = CapHold {
            retry: self.capped_retry,
            retry_delays: Arc::clone(&self.retry_delays),
            draining: self.draining.subscribe(),
            stopping: self.stopping.subscribe(),
            live: Arc::clone(&self.snapshot),
            hub: self.hub.clone(),
            usage_limits: self.usage_limits.clone(),
            session_memories: Arc::clone(&self.session_memories),
            held: false,
        };
        tasks.spawn(async move {
            run_scope_loop(
                agent_clone,
                scopes_clone,
                key,
                first_trigger,
                worker_id,
                cwd_clone,
                wt_root,
                requeue_clone,
                hold,
            )
            .await;
        });
    }
}

/// Whether the turn `msg` triggers gets a `worktree_edit` session.
#[allow(clippy::too_many_arguments)]
async fn turn_may_edit(
    hub: &HubClient,
    agent: &AgentRuntimeHandle,
    msg: &Message,
    scope_key: &str,
    human_triggered: bool,
    from_member: bool,
    policy: &EffectiveProjectPolicy,
) -> bool {
    if message_requests_read_only_mode(&msg.body) || policy.caps_to_read_only() {
        return false;
    }
    let configured = agent.config.permission_profile;
    let driver_max = agent.driver.capabilities().max_supported_profile;
    let profile = if from_member {
        // A member typing has the say an admin has: over their own dispatcher, or as a teammate
        // over someone else's. The hub still decides whether their work may edit.
        resolve_turn_permission_profile(
            configured,
            driver_max,
            true,
            msg.source,
            Some(AgentRole::Admin),
        )
    } else {
        resolve_turn_permission_profile_for_message(
            configured,
            driver_max,
            human_triggered,
            msg,
            policy.allow_agent_worktree_edit,
        )
    };
    if profile != PermissionProfile::WorktreeEdit {
        return false;
    }
    if human_triggered {
        return true;
    }
    // A goal can hold its work to read-only turns unless a human asked. If the hub cannot
    // say, the turn does not edit.
    hub.goal_allows_agent_edits(&msg.project_slug, scope_key)
        .await
        .unwrap_or_else(|err| {
            warn!(scope = %scope_key, "goal autonomy check failed: {err:#}");
            false
        })
}

struct HandleMessageOutcome {
    stats: DispatchStats,
    deferred: bool,
}

impl HandleMessageOutcome {
    const fn processed(stats: DispatchStats) -> Self {
        Self {
            stats,
            deferred: false,
        }
    }

    fn deferred() -> Self {
        Self {
            stats: DispatchStats::default(),
            deferred: true,
        }
    }
}

fn make_poll_ticker(poll_secs: u64) -> tokio::time::Interval {
    let mut ticker = tokio::time::interval(Duration::from_secs(poll_secs));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    ticker
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TriggerOutcome {
    Done,
    Requeue,
    /// The hub refused an edit session: the people behind this turn may only talk to the agent.
    TalkOnly,
    /// The hub won't start the turn yet: a goal is out of turns, or another turn is editing the
    /// same PR or item. It is retried in place.
    Held,
    /// Another live OS process holds the advisory lock on this scope's isolated worktree.
    /// Retried quickly in place without burning a claim or touching the worktree.
    WorktreeBusy,
    /// The dispatcher is stopping and cut the turn off. The next start may run it again.
    Interrupted,
    /// A usage limit refused the turn. It may run again once the limit resets.
    Limited,
}

enum PermitWaitResult {
    Ready(crate::hub_client::DispatchSnapshot, DynamicPermit),
    /// The turn is dropped, for this reason unless the agent has the message already.
    Skip(Option<NotStartedReason>),
    Requeue,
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

#[allow(clippy::too_many_arguments)]
async fn run_scope_loop(
    agent: Arc<AgentRuntimeHandle>,
    scopes: ScopeQueueMap,
    scope_map_key: ScopeMapKey,
    first_trigger: PendingTrigger,
    worker_id: String,
    cwd: PathBuf,
    worktree_root: PathBuf,
    requeue_tx: mpsc::UnboundedSender<i64>,
    mut hold: CapHold,
) {
    let mut current = Some(first_trigger);
    while let Some(mut trigger) = current {
        let outcome = loop {
            let mut outcome = execute_single_trigger(
                &agent,
                &trigger,
                &worker_id,
                &cwd,
                &worktree_root,
                &scopes,
                &scope_map_key,
                &mut hold,
            )
            .await;
            if outcome == TriggerOutcome::TalkOnly {
                trigger.escalate_worktree = false;
                trigger.allow_approval_gated_merge = false;
                outcome = execute_single_trigger(
                    &agent,
                    &trigger,
                    &worker_id,
                    &cwd,
                    &worktree_root,
                    &scopes,
                    &scope_map_key,
                    &mut hold,
                )
                .await;
            }
            if outcome == TriggerOutcome::Limited {
                trigger.interrupted = Some(CutOff::UsageLimit);
                hold.held = true;
            }
            if matches!(
                outcome,
                TriggerOutcome::Held | TriggerOutcome::Limited | TriggerOutcome::WorktreeBusy
            ) {
                let waited = if outcome == TriggerOutcome::WorktreeBusy {
                    hold.wait_for(WORKTREE_LOCK_RETRY).await
                } else {
                    hold.wait().await
                };
                if !waited {
                    break TriggerOutcome::Requeue;
                }
                // Newer messages join the held turn, so one the owner sent isn't stuck behind it.
                if let Some(state) = scopes.lock().await.get_mut(&scope_map_key)
                    && let Some(mut newer) = state.pending.take()
                {
                    newer.absorb(trigger.clone());
                    state.activate(&newer);
                    trigger = newer;
                }
                continue;
            }
            if outcome == TriggerOutcome::Requeue && hold.held && hold.wait().await {
                continue;
            }
            break outcome;
        };

        let mut guard = scopes.lock().await;
        if matches!(
            outcome,
            TriggerOutcome::Requeue | TriggerOutcome::Interrupted
        ) {
            // Redeliver the whole batch, so no message drops out of a later claim. The run of a
            // turn that was cut off already holds its batch.
            let mut min_seq = if outcome == TriggerOutcome::Interrupted
                || trigger.interrupted == Some(CutOff::UsageLimit)
            {
                trigger.message.seq
            } else {
                trigger.first_seq()
            };
            if let Some(state) = guard.get_mut(&scope_map_key) {
                if let Some(pending) = state.pending.take() {
                    min_seq = min_seq.min(pending.first_seq());
                }
                // Keep the cursor behind the batch until the main loop has rewound to it.
                state.running = false;
                state.active_seq = Some(min_seq);
            }
            drop(guard);
            let _ = requeue_tx.send(min_seq);
            return;
        }
        if let Some(state) = guard.get_mut(&scope_map_key) {
            if let Some(next) = state.pending.take() {
                state.activate(&next);
                current = Some(next);
            } else {
                state.running = false;
                state.active_seq = None;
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
    cargo_target_dir: Option<PathBuf>,
    late_lock: Option<WorktreeLock>,
}

impl ResolvedWorkspace {
    fn read_only(cwd: PathBuf, branch: Option<String>) -> Self {
        Self {
            profile: PermissionProfile::ReadReviewReply,
            cwd,
            branch,
            rotated_from: None,
            dirty_warning: None,
            cargo_target_dir: None,
            late_lock: None,
        }
    }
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
    has_worktree_lock: bool,
    worktree_lock_failed: bool,
) -> ResolvedWorkspace {
    let caps = agent.driver.capabilities();
    let requested = if !worktree_lock_failed
        && trigger.escalate_worktree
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

    if worktree_lock_failed {
        return ResolvedWorkspace::read_only(base_cwd.to_path_buf(), None);
    }

    let project_slug = trigger.message.project_slug.clone();
    let agent_id = agent.config.agent_id.clone();
    let scope_key = trigger.scope.scope_key.clone();
    let root = worktree_root.to_path_buf();
    let repo = base_cwd.to_path_buf();
    let default_br = default_branch.to_string();

    if requested == PermissionProfile::WorktreeEdit {
        match tokio::task::spawn_blocking(move || {
            let info = ensure_worktree_for_branch(
                &root,
                &repo,
                &project_slug,
                &agent_id,
                &scope_key,
                &default_br,
            )?;
            let cargo_target_dir = ensure_worktree_cargo_target_dir(&root, &repo, &info.path);
            Ok::<_, crate::worktree::WorktreeError>((info, cargo_target_dir))
        })
        .await
        {
            Ok(Ok((info, cargo_target_dir))) => {
                info!(
                    agent = %agent.config.agent_id,
                    scope = %trigger.scope.scope_key,
                    branch = %info.branch,
                    rotated_from = ?info.rotated_from,
                    dirty_warning = ?info.dirty_warning,
                    worktree = %info.path.display(),
                    cargo_target_dir = ?cargo_target_dir,
                    created = info.created,
                    "resolved isolated git worktree for worktree_edit turn"
                );
                return ResolvedWorkspace {
                    profile: PermissionProfile::WorktreeEdit,
                    cwd: info.path,
                    branch: Some(info.branch),
                    rotated_from: info.rotated_from,
                    dirty_warning: info.dirty_warning,
                    cargo_target_dir,
                    late_lock: None,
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
        return ResolvedWorkspace::read_only(base_cwd.to_path_buf(), None);
    }

    // Read-only turns reuse an existing isolated worktree (if already created for this scope)
    // in strict read_review_reply mode so replies see the branch state and keep CLI resume cwd stable.
    if let Ok(Some((loc, late_lock))) = tokio::task::spawn_blocking(move || {
        let loc = existing_worktree(&root, &project_slug, &agent_id, &scope_key)?;
        if has_worktree_lock {
            return Some((loc, None));
        }
        // If a worktree appeared after pre-claim preview, only reuse it when a shared lock can be
        // acquired so we never inspect files while another turn mutates the checkout.
        match try_acquire_worktree_lock(&root, &project_slug, &agent_id, &scope_key, false, None) {
            Ok(Some(lock)) => Some((loc, Some(lock))),
            Ok(None) | Err(_) => None,
        }
    })
    .await
    {
        let mut ws = ResolvedWorkspace::read_only(loc.path, Some(loc.branch));
        ws.late_lock = late_lock;
        return ws;
    }

    ResolvedWorkspace::read_only(base_cwd.to_path_buf(), None)
}

/// A turn cleared to claim, with the agent, batch and directory it should run with.
struct Admitted {
    agent: Arc<AgentRuntimeHandle>,
    trigger: PendingTrigger,
    cwd: PathBuf,
    snapshot: crate::hub_client::DispatchSnapshot,
    permit: DynamicPermit,
    effective: AgentDispatchConfig,
    toolchains: Vec<ToolchainPreset>,
    allowed_commands: Vec<String>,
    merge_policy: ProjectMergePolicy,
    build_priority: BuildPriority,
}

/// Waits until `trigger` may be claimed.
///
/// A turn over the daily cap (UTC day boundary; `0` = unlimited) is held rather than dropped: it
/// runs once the day rolls over or the cap is raised. Its scope stays busy meanwhile, so later
/// messages coalesce behind it and the persisted cursor stays before it for a restart to replay.
#[allow(clippy::too_many_lines)]
async fn admit_turn(
    agent: &Arc<AgentRuntimeHandle>,
    trigger: &PendingTrigger,
    cwd: &Path,
    hold: &mut CapHold,
) -> std::result::Result<Admitted, TriggerOutcome> {
    let agent_id = &agent.config.agent_id;
    let project_slug = &trigger.message.project_slug;
    let mut warned = false;
    // How long the reason that this put on the message stands.
    let mut explained_until = None;
    loop {
        // A held turn may have outlived the config its task started with; non-held turns still
        // read the live project block so EffectiveProjectPolicy always resolves toolchains,
        // extra allowed commands, and auto-merge settings.
        let (agent, cwd, project) = if hold.held {
            let (agent, project) = match hold.configured(agent_id, project_slug) {
                Ok(found) => found,
                Err(gone) => {
                    info!(agent = %agent_id, project = %project_slug, "no longer configured; dropping held turn");
                    note_trigger(agent, trigger, Some(gone)).await;
                    return Err(TriggerOutcome::Done);
                }
            };
            let cwd = DispatchConfig::expand_tilde(&project.cwd);
            (agent, cwd, Some(project))
        } else {
            let project = hold
                .configured(agent_id, project_slug)
                .ok()
                .map(|(_, project)| project);
            (Arc::clone(agent), cwd.to_path_buf(), project)
        };
        let late = hold.held || trigger.replayed;
        match acquire_permit_after_waiters(&agent, trigger, late, explained_until).await {
            PermitWaitResult::Ready(snapshot, permit) => {
                let effective = effective_agent_config(&agent.config, &snapshot.agent_settings);
                if !effective.enabled || !effective.allows_project(project_slug) {
                    info!(
                        agent = %agent_id,
                        project = %project_slug,
                        "agent disabled or project removed in live dispatch settings; skipping"
                    );
                    let why = if effective.enabled {
                        NotStartedReason::NotAllowed
                    } else {
                        NotStartedReason::AgentOff
                    };
                    note_trigger(&agent, trigger, Some(why)).await;
                    return Err(TriggerOutcome::Done);
                }
                let limit = hold.usage_limits.holding(
                    agent_id,
                    project_slug,
                    &trigger.scope.scope_key,
                    &snapshot.control,
                );
                let mut over_cap = None;
                if effective.daily_turn_cap > 0 {
                    let day_start = utc_day_start_rfc3339();
                    match agent.client.count_daily_runs(agent_id, &day_start).await {
                        Ok(used) if used < effective.daily_turn_cap => {}
                        Ok(used) => over_cap = Some(used),
                        Err(err) => {
                            warn!(agent = %agent_id, error = %err, "daily turn count check failed; requeuing dispatch");
                            return Err(TriggerOutcome::Requeue);
                        }
                    }
                }
                if let Some(limit) = limit {
                    if !warned {
                        warn!(
                            agent = %agent_id,
                            seq = trigger.message.seq,
                            %limit,
                            "holding dispatch until the usage limit resets"
                        );
                        warned = true;
                    }
                    let why = Some(NotStartedReason::UsageLimit);
                    explained_until = Some(limit.resets_at);
                    note_trigger_until(&agent, trigger, why, explained_until).await;
                    hold.held = true;
                } else if let Some(used) = over_cap {
                    if !warned {
                        warn!(
                            agent = %agent_id,
                            seq = trigger.message.seq,
                            used,
                            cap = effective.daily_turn_cap,
                            "daily turn cap reached; holding dispatch"
                        );
                        warned = true;
                    }
                    note_trigger(&agent, trigger, Some(NotStartedReason::DailyCap)).await;
                    explained_until = Some(jiff::Timestamp::MAX);
                    hold.held = true;
                } else {
                    let mut trigger = trigger.clone();
                    let (toolchains, allowed_commands, merge_policy, build_priority) = if let Some(
                        project,
                    ) =
                        project
                    {
                        let policy = EffectiveProjectPolicy::resolve(
                            &project,
                            project_slug,
                            &snapshot.project_settings,
                        );
                        if !policy.enabled || !policy.allows_agent(agent_id) {
                            info!(agent = %agent_id, project = %project_slug, "project settings no longer allow this held turn; dropping it");
                            let why = if policy.enabled {
                                NotStartedReason::NotAllowed
                            } else {
                                NotStartedReason::ProjectOff
                            };
                            note_trigger(&agent, &trigger, Some(why)).await;
                            return Err(TriggerOutcome::Done);
                        }
                        narrow_permissions(&hold.hub, &agent, &mut trigger, &policy).await;
                        (
                            policy.toolchains,
                            policy.allowed_commands,
                            policy.merge_policy,
                            policy.build_priority,
                        )
                    } else {
                        let fallback = ProjectDispatchConfig {
                            enabled: true,
                            cwd: cwd.clone(),
                            ..ProjectDispatchConfig::default()
                        };
                        let policy = EffectiveProjectPolicy::resolve(
                            &fallback,
                            project_slug,
                            &snapshot.project_settings,
                        );
                        (
                            policy.toolchains,
                            policy.allowed_commands,
                            policy.merge_policy,
                            policy.build_priority,
                        )
                    };
                    return Ok(Admitted {
                        agent,
                        trigger,
                        cwd,
                        snapshot,
                        permit,
                        effective,
                        toolchains,
                        allowed_commands,
                        merge_policy,
                        build_priority,
                    });
                }
            }
            PermitWaitResult::Skip(why) => {
                note_trigger(&agent, trigger, why).await;
                return Err(TriggerOutcome::Done);
            }
            PermitWaitResult::Requeue => return Err(TriggerOutcome::Requeue),
        }
        // The permit is released by here, so a held turn never blocks other scopes.
        if !hold.wait().await {
            return Err(TriggerOutcome::Requeue);
        }
    }
}

/// Permissions may have been tightened while a turn was held. This never widens them.
async fn narrow_permissions(
    hub: &HubClient,
    agent: &AgentRuntimeHandle,
    trigger: &mut PendingTrigger,
    policy: &EffectiveProjectPolicy,
) {
    trigger.escalate_worktree = trigger.escalate_worktree
        && turn_may_edit(
            hub,
            agent,
            &trigger.message,
            &trigger.scope.scope_key,
            trigger.human_triggered,
            trigger.from_member,
            policy,
        )
        .await;
    trigger.allow_approval_gated_merge &=
        trigger.escalate_worktree && policy.allow_approval_gated_merge;
}

/// Applies non-empty `model_override` and `effort` from a [`SubagentTask`] over the baseline
/// `(model, effort)` selection resolved for a turn.
#[must_use]
pub fn apply_subagent_model_overrides(
    base_model: Option<String>,
    base_effort: Option<String>,
    subagent: Option<&SubagentTask>,
) -> (Option<String>, Option<String>) {
    let Some(sub) = subagent else {
        return (base_model, base_effort);
    };
    let model = sub
        .model_override
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(ToString::to_string)
        .or(base_model);
    let effort = sub
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .map(ToString::to_string)
        .or(base_effort);
    (model, effort)
}

async fn fetch_subagent_context(client: &HubClient, scope_key: &str) -> Option<SubagentTask> {
    let sub_id = subagent_id_from_channel(scope_key)?;
    client.get_subagent(sub_id).await.ok().flatten()
}

async fn ack_trigger_messages(agent: &AgentRuntimeHandle, trigger: &PendingTrigger) {
    let mut seqs = trigger.coalesced_seqs.clone();
    seqs.push(trigger.message.seq);
    if let Err(err) = agent
        .client
        .ack_messages(&agent.config.agent_id, &seqs)
        .await
    {
        debug!(
            agent = %agent.config.agent_id,
            ?seqs,
            error = %err,
            "failed to ack cancelled subagent trigger message(s)"
        );
    }
}

#[allow(clippy::too_many_arguments)]
async fn cancel_terminal_subagent_run(
    agent: &AgentRuntimeHandle,
    trigger: &PendingTrigger,
    run_id: String,
    needs_fresh_session: bool,
    worker_id: &str,
    worktree_branch: Option<String>,
    sub: &SubagentTask,
    hold: &mut CapHold,
) {
    info!(
        agent = %agent.config.agent_id,
        scope = %trigger.scope.scope_key,
        run_id = %run_id,
        subagent_id = %sub.id,
        status = %sub.status,
        "subagent reached terminal state before start; cancelling claimed run"
    );
    ack_trigger_messages(agent, trigger).await;
    let cancelled = CompleteDispatchRun {
        run_id,
        run_state: DispatchRunState::Cancelled,
        session_state: SessionState::Idle,
        session_id: None,
        clear_session_id: needs_fresh_session,
        last_dispatched_seq: Some(trigger.message.seq),
        human_triggered: trigger.human_triggered,
        summary: None,
        error: Some(format!("subagent {} before start", sub.status)),
        expected_agent_id: None,
        expected_worker_id: Some(worker_id.to_string()),
        worktree_branch,
        usage: None,
    };
    report_completion(&agent.client, &cancelled, worker_id, hold).await;
}

#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
async fn execute_single_trigger(
    agent: &Arc<AgentRuntimeHandle>,
    trigger: &PendingTrigger,
    worker_id: &str,
    cwd: &Path,
    worktree_root: &Path,
    scopes: &ScopeQueueMap,
    scope_map_key: &ScopeMapKey,
    hold: &mut CapHold,
) -> TriggerOutcome {
    // 1-2. Pause switch, concurrency permit and daily turn cap.
    let Admitted {
        agent,
        mut trigger,
        cwd,
        snapshot,
        mut permit,
        effective,
        toolchains,
        allowed_commands,
        merge_policy,
        build_priority,
    } = {
        let mut stopping = hold.stopping.clone();
        let admitted = tokio::select! {
            biased;
            () = reached(&mut stopping, Stop::NoNewTurns) => Err(TriggerOutcome::Requeue),
            admitted = admit_turn(agent, trigger, cwd, hold) => admitted,
        };
        match admitted {
            Ok(admitted) => admitted,
            Err(outcome) => return outcome,
        }
    };
    let mut subagent_context =
        fetch_subagent_context(&agent.client, &trigger.scope.scope_key).await;
    if subagent_context
        .as_ref()
        .is_some_and(|sub| sub.worktree_mode == SubagentWorktreeMode::ReadOnly)
    {
        // Keep read-only subagents strictly read-only even on follow-up `orch-steer:` turns.
        trigger.escalate_worktree = false;
        trigger.allow_approval_gated_merge = false;
    }
    let (agent, trigger, cwd) = (&agent, &trigger, cwd.as_path());
    let agent_id = &agent.config.agent_id;
    let project_slug = &trigger.message.project_slug;
    let scope = &trigger.scope;
    let now = now_utc();

    // 2b. For `subagent:<id>` scopes, skip cleanly if the subagent already reached a terminal
    //     state (e.g. cancelled while queued) before claiming a run.
    if let Some(ref sub) = subagent_context
        && sub.status.is_terminal()
    {
        info!(
            agent = %agent_id,
            scope = %scope.scope_key,
            subagent_id = %sub.id,
            status = %sub.status,
            "subagent already terminal before pickup; acking trigger and skipping turn"
        );
        ack_trigger_messages(agent, trigger).await;
        note_trigger(agent, trigger, None).await;
        return TriggerOutcome::Done;
    }

    // 3. Evaluate bounce cap & rotation policy against existing route.
    let existing_route: Option<&SessionRoute> = snapshot.routes.iter().find(|r| {
        r.agent_id.eq_ignore_ascii_case(agent_id)
            && r.project_slug == *project_slug
            && r.scope_key == scope.scope_key
    });
    let prior_session_id = existing_route.and_then(|r| non_empty_trimmed(&r.session_id));
    let policy_force_rotate = match evaluate_route_policy(
        existing_route,
        trigger.human_triggered,
        &effective,
        now,
    ) {
        RoutePolicyDecision::BounceCapReached => {
            warn!(
                agent = %agent_id,
                scope = %scope.scope_key,
                cap = effective.max_agent_bounces,
                "agent-to-agent bounce cap reached; pausing route in needs_input"
            );
            if let Some(route) = existing_route {
                if let Err(err) = note_bounce_cap(agent, trigger, route).await {
                    warn!(agent = %agent_id, scope = %scope.scope_key, error = %err, "failed to post the bounce cap note");
                    if !is_refusal(&err) {
                        return TriggerOutcome::Requeue;
                    }
                }
                let _ = agent
                    .client
                    .set_route_state(
                        &route.id,
                        SessionState::NeedsInput,
                        Some("Agent-to-agent bounce cap reached; waiting for human input"),
                    )
                    .await;
            }
            note_trigger(agent, trigger, Some(NotStartedReason::BounceCap)).await;
            return TriggerOutcome::Done;
        }
        RoutePolicyDecision::Proceed { force_rotate } => force_rotate,
    };

    // 4. Preview workspace strictly read-only (no git mutations before claim_dispatch).
    let (mut preview_profile, mut preview_cwd, mut preview_branch) =
        preview_turn_workspace(agent, trigger, cwd, worktree_root).await;

    // 4b. Acquire an OS advisory lock for the isolated worktree BEFORE claiming the route so a
    //     restarted or concurrent dispatcher never rotates, edits, or spawns a second CLI inside
    //     a worktree whose previous process group is still alive.
    let need_worktree_lock = if preview_profile == PermissionProfile::WorktreeEdit {
        Some(true)
    } else if preview_cwd != cwd {
        Some(false)
    } else {
        None
    };
    let mut worktree_lock_failed = false;
    let mut worktree_lock: Option<WorktreeLock> = if let Some(exclusive) = need_worktree_lock {
        let root_owned = worktree_root.to_path_buf();
        let proj_owned = project_slug.clone();
        let agent_owned = agent_id.clone();
        let scope_owned = scope.scope_key.clone();
        let owner_note = exclusive.then(|| {
            format!(
                "pid={} worker={} agent={} scope={}\n",
                std::process::id(),
                worker_id,
                agent_id,
                scope.scope_key
            )
        });
        match tokio::task::spawn_blocking(move || {
            match try_acquire_worktree_lock(
                &root_owned,
                &proj_owned,
                &agent_owned,
                &scope_owned,
                exclusive,
                owner_note.as_deref(),
            ) {
                Ok(Some(lock)) => Ok(Ok(lock)),
                Ok(None) => {
                    let lock_path = worktree_lock_path_for_scope(
                        &root_owned,
                        &proj_owned,
                        &agent_owned,
                        &scope_owned,
                    );
                    Ok(Err(read_worktree_lock_holder(&lock_path)))
                }
                Err(err) => Err(err),
            }
        })
        .await
        {
            Ok(Ok(Ok(lock))) => Some(lock),
            Ok(Ok(Err(holder))) => {
                if !hold.held {
                    info!(
                        agent = %agent_id,
                        scope = %scope.scope_key,
                        worktree = %preview_cwd.display(),
                        holder = ?holder,
                        exclusive,
                        "isolated worktree is locked by another live turn; waiting before claiming"
                    );
                    note_trigger(agent, trigger, Some(NotStartedReason::ScopeBusy)).await;
                }
                hold.held = true;
                return TriggerOutcome::WorktreeBusy;
            }
            Ok(Err(err)) => {
                warn!(
                    agent = %agent_id,
                    scope = %scope.scope_key,
                    error = %err,
                    "failed to acquire worktree advisory lock; failing closed to read_review_reply"
                );
                worktree_lock_failed = true;
                preview_profile = PermissionProfile::ReadReviewReply;
                preview_cwd = cwd.to_path_buf();
                preview_branch = None;
                None
            }
            Err(err) => {
                warn!(
                    agent = %agent_id,
                    scope = %scope.scope_key,
                    error = %err,
                    "worktree lock task panicked; failing closed to read_review_reply"
                );
                worktree_lock_failed = true;
                preview_profile = PermissionProfile::ReadReviewReply;
                preview_cwd = cwd.to_path_buf();
                preview_branch = None;
                None
            }
        }
    } else {
        None
    };

    let cwd_changed = existing_route
        .is_some_and(|r| !r.cwd.trim().is_empty() && Path::new(&r.cwd) != preview_cwd.as_path());
    let force_rotate = policy_force_rotate || cwd_changed;

    // 5. Record-first atomic dispatch claim ("record first, act second").
    let caps = agent.driver.capabilities();
    let mut needs_fresh_session =
        force_rotate || existing_route.is_none_or(|r| r.session_id.trim().is_empty());
    // Offered even when resuming: the hub starts a new session if the turn's people differ.
    let preassigned_session_id = caps
        .supports_preassigned_session_id
        .then(|| Uuid::new_v4().to_string());

    let claim = ClaimDispatch {
        agent_id: agent_id.clone(),
        project_slug: project_slug.clone(),
        scope_key: scope.scope_key.clone(),
        reply_channel: scope.reply_channel.clone(),
        runtime: caps.runtime.clone(),
        cwd: preview_cwd.to_string_lossy().to_string(),
        worktree_branch: preview_branch.clone(),
        permission_profile: preview_profile,
        preassigned_session_id: preassigned_session_id.clone(),
        trigger_seq: trigger.message.seq,
        trigger_source: trigger.message.source,
        trigger_author_id: trigger.message.author_id.clone(),
        trigger_author_role: trigger.message.author_role,
        coalesced_seqs: trigger.coalesced_seqs.clone(),
        worker_id: worker_id.to_string(),
        force_rotate,
        streams_events: caps.streams_events,
    };

    let outcome = match agent.client.claim_dispatch(&claim).await {
        Ok(o) => o,
        Err(err) => {
            warn!(agent = %agent_id, error = %err, "claim_dispatch HTTP call failed; requeuing");
            return TriggerOutcome::Requeue;
        }
    };
    if !outcome.claimed {
        if outcome.reason.as_deref() == Some(SUBAGENT_CANCELLED_CLAIM_REASON) {
            info!(
                agent = %agent_id,
                scope = %scope.scope_key,
                seq = trigger.message.seq,
                "subagent cancelled before claim; acking trigger and skipping turn"
            );
            ack_trigger_messages(agent, trigger).await;
            note_trigger(agent, trigger, None).await;
            return TriggerOutcome::Done;
        }
        if outcome.reason.as_deref() == Some(TALK_ONLY_CLAIM_REASON) {
            info!(
                agent = %agent_id,
                seq = trigger.message.seq,
                "no work permission for this turn; running it read-only"
            );
            return TriggerOutcome::TalkOnly;
        }
        if let Some(
            reason
            @ (GOAL_BUDGET_CLAIM_REASON | MEMBER_LIMIT_CLAIM_REASON | WORK_BUSY_CLAIM_REASON),
        ) = outcome.reason.as_deref()
        {
            if !hold.held {
                info!(
                    agent = %agent_id,
                    scope = %scope.scope_key,
                    seq = trigger.message.seq,
                    reason,
                    "holding dispatch until the hub allows it"
                );
            }
            note_trigger(agent, trigger, reason.parse().ok()).await;
            hold.held = true;
            return TriggerOutcome::Held;
        }
        let should_requeue = matches!(outcome.reason.as_deref(), Some("paused" | "route_working"));
        debug!(
            agent = %agent_id,
            seq = trigger.message.seq,
            reason = ?outcome.reason,
            requeue = should_requeue,
            "dispatch claim declined by Hub"
        );
        return if should_requeue {
            let why = if outcome.reason.as_deref() == Some("paused") {
                NotStartedReason::Paused
            } else {
                NotStartedReason::ScopeBusy
            };
            note_trigger(agent, trigger, Some(why)).await;
            TriggerOutcome::Requeue
        } else {
            TriggerOutcome::Done
        };
    }
    if let Some(state) = scopes.lock().await.get_mut(scope_map_key) {
        state.claimed(trigger);
    }
    let (Some(mut route), Some(run)) = (outcome.route, outcome.run) else {
        return TriggerOutcome::Done;
    };
    needs_fresh_session |= preassigned_session_id.as_deref() == Some(route.session_id.as_str());

    if subagent_id_from_channel(&scope.scope_key).is_some() {
        if let Some(fresh_sub) = fetch_subagent_context(&agent.client, &scope.scope_key).await {
            subagent_context = Some(fresh_sub);
        }
        if let Some(ref sub) = subagent_context
            && sub.status.is_terminal()
        {
            cancel_terminal_subagent_run(
                agent,
                trigger,
                run.id,
                needs_fresh_session,
                worker_id,
                preview_branch,
                sub,
                hold,
            )
            .await;
            return TriggerOutcome::Done;
        }
    }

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
    let workspace = resolve_turn_workspace(
        agent,
        trigger,
        cwd,
        worktree_root,
        default_branch,
        worktree_lock.is_some(),
        worktree_lock_failed,
    )
    .await;
    let turn_profile = workspace.profile;
    let effective_cwd = workspace.cwd;
    let worktree_branch = workspace.branch;
    let worktree_rotated_from = workspace.rotated_from;
    let worktree_dirty_warning = workspace.dirty_warning;
    if worktree_lock.is_none() {
        worktree_lock = workspace.late_lock;
    }
    let cargo_target_dir = toolchains
        .contains(&ToolchainPreset::Rust)
        .then_some(workspace.cargo_target_dir)
        .flatten();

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
            expected_worker_id: Some(worker_id.to_string()),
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
    let (base_model, base_effort) = resolve_turn_model_selection(
        agent_id,
        turn_phase,
        project_live_settings,
        effective.model.as_deref(),
    );
    let (turn_model, turn_effort) =
        apply_subagent_model_overrides(base_model, base_effort, subagent_context.as_ref());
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
    // The agent starts only once the hub knows that it is running.
    let not_started = |run_state, session_state, error: String| CompleteDispatchRun {
        run_id: run.id.clone(),
        run_state,
        session_state,
        session_id: None,
        // A session that was only assigned has nothing to resume.
        clear_session_id: needs_fresh_session,
        last_dispatched_seq: None,
        human_triggered: trigger.human_triggered,
        summary: None,
        error: Some(error),
        expected_agent_id: None,
        expected_worker_id: Some(worker_id.to_string()),
        worktree_branch: worktree_branch.clone(),
        usage: None,
    };
    match record_start(&agent.client, &run.id, worker_id, &running, hold).await {
        Start::Recorded => {}
        Start::RunEnded => {
            info!(run_id = %run.id, "run was ended before its agent started; not starting it");
            return TriggerOutcome::Done;
        }
        Start::Cancelled => {
            info!(run_id = %run.id, "run was cancelled before its agent started; not starting it");
            let cancelled = not_started(
                DispatchRunState::Cancelled,
                SessionState::Idle,
                "cancelled by operator".to_string(),
            );
            report_completion(&agent.client, &cancelled, worker_id, hold).await;
            return TriggerOutcome::Done;
        }
        Start::Refused(err) => {
            warn!(run_id = %run.id, error = %err, "hub refused to mark run running; not starting its agent");
            let failed = not_started(
                DispatchRunState::Failed,
                SessionState::Failed,
                format!("the hub did not let the run start: {err}"),
            );
            report_completion(&agent.client, &failed, worker_id, hold).await;
            return TriggerOutcome::Done;
        }
        Start::OutOfTime => {
            let cut_off = not_started(
                DispatchRunState::Retired,
                SessionState::Idle,
                CUT_OFF.to_string(),
            );
            report_completion(&agent.client, &cut_off, worker_id, hold).await;
            return TriggerOutcome::Interrupted;
        }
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
            if let Err(post_err) = agent
                .client
                .append_run_events(&run.id, worker_id, &err_event)
                .await
            {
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
        if let Err(err) = agent
            .client
            .append_run_events(&run.id, worker_id, &skill_event)
            .await
        {
            debug!(run_id = %run.id, error = %err, "failed to record active skills event");
        }
    }
    let read = || {
        agent
            .client
            .read_messages(Some(project_slug), Some(&scope.reply_channel), None, 40)
    };
    let mut channel_msgs = read().await;
    if channel_msgs.is_err() {
        tokio::time::sleep(Duration::from_secs(1)).await;
        channel_msgs = read().await;
    }
    // Set when the agent is only shown its trigger. Its session must not be resumed then, or the
    // next turn would take the messages missing from this one for seen.
    let context_missing = channel_msgs.is_err();
    let channel_msgs = channel_msgs.unwrap_or_else(|err| {
        warn!(
            agent = %agent_id,
            run_id = %run.id,
            error = %err,
            "failed to read the conversation; running the turn on its trigger alone"
        );
        vec![trigger.message.clone()]
    });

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

    let workstream_key = primary_workstream_key(
        thread_meta.as_ref(),
        &scope.scope_key,
        subagent_context.as_ref(),
        &new_messages,
    );

    // Emit best-effort session lifecycle transition (Started / Resumed / Rotated).
    spawn_session_lifecycle_event(
        agent.client.clone(),
        project_slug.clone(),
        build_turn_start_session_event(&TurnStartSessionTransition {
            project_slug,
            agent_id,
            run_id: &run.id,
            scope_key: &scope.scope_key,
            workstream: workstream_key.as_deref(),
            resume_existing,
            current_session_id: &route.session_id,
            prior_session_id: prior_session_id.as_deref(),
            policy_force_rotate,
            workspace_changed: cwd_changed || cwd_diverged,
        }),
        Some((turn_profile, run.id.clone())),
    );

    // Run M2 pre-turn context hooks (`POST /api/projects/{slug}/context/pre-turn`) with
    // transparent 404 fallback to legacy `/memories/recall`. Always fails open on transient errors
    // or timeouts so turns never stall or fail.
    let recall_query = build_memory_recall_query(
        thread_meta.as_ref(),
        &scope.scope_key,
        subagent_context.as_ref(),
        &new_messages,
        &prior_context,
    );
    let mut touched_paths =
        extract_touched_paths_from_turn(thread_meta.as_ref(), &new_messages, &prior_context);
    if worktree_branch.is_some() {
        let wt_cwd = effective_cwd.clone();
        let wt_default_branch = default_branch.to_string();
        if let Ok(wt_paths) = tokio::task::spawn_blocking(move || {
            collect_worktree_changed_paths(&wt_cwd, &wt_default_branch)
        })
        .await
        {
            touched_paths = merge_touched_paths(touched_paths, wt_paths);
        }
    }
    let (known_pinned_revision, recently_injected_ids) = if resume_existing {
        hold.session_memories
            .lock()
            .await
            .get(scope_map_key)
            .map_or((None, Vec::new()), |state| {
                state.dedup_inputs(true, &route.session_id)
            })
    } else {
        (None, Vec::new())
    };
    let mut pre_turn_req = PreTurnContext {
        project_slug: project_slug.clone(),
        run_id: Some(run.id.clone()),
        session_id: non_empty_trimmed(&route.session_id),
        agent_id: Some(agent_id.clone()),
        mode: Some(skill_mode),
        query: recall_query,
        touched_paths,
        known_pinned_revision,
        recently_injected_ids,
        record_telemetry: true,
        total_char_budget: None,
    };
    let mut used_resume_memory_dedup = pre_turn_req.known_pinned_revision.is_some()
        || !pre_turn_req.recently_injected_ids.is_empty();
    let mut turn_context = fetch_pre_turn_context(&agent.client, project_slug, &pre_turn_req).await;

    // The session already has the earlier messages, unless its last turn ended before it had read
    // them all.
    let already_seen = resume_existing
        && caps.resume_needs_session
        && existing_route
            .is_some_and(|r| r.session_id == route.session_id && r.last_error.is_none());
    let prompt_with = |resumed: bool, prior_context: &[Message], memory_section: Option<&str>| {
        build_turn_prompt(&TurnPromptInput {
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
            merge_policy,
            resumed,
            prior_context,
            new_messages: &new_messages,
            lead_roster: trigger.lead_roster.as_deref(),
            skills_section,
            project_memory_section: memory_section.map(ToString::to_string),
            collaborator: trigger.collaborator,
            subagent: subagent_context.clone(),
        })
    };
    let mut first_prompt = if already_seen {
        prompt_with(true, &[], turn_context.prompt_section.as_deref())
    } else {
        prompt_with(
            resume_existing,
            &prior_context,
            turn_context.prompt_section.as_deref(),
        )
    };

    // 6b. Collect any unconsumed one-time tool-command approvals for this scope and consume them
    //     immediately so each "Allow once" grant applies to strictly one turn.
    let mut effective_extra_commands = allowed_commands;
    if turn_profile == PermissionProfile::WorktreeEdit
        && let Ok(approved_cards) = agent
            .client
            .list_approvals(project_slug, Some(&scope.reply_channel), Some("approved"))
            .await
    {
        for card in approved_cards {
            if card.action_kind != TOOL_COMMAND_APPROVAL_ACTION_KIND
                || card.used_at.is_some()
                || !card.requester_id.eq_ignore_ascii_case(agent_id)
            {
                continue;
            }
            let Some(decision) = card.decision.as_deref() else {
                continue;
            };
            let Ok(Some(ToolCommandApprovalEffect::AllowCommandOnce(valid))) =
                resolve_tool_command_approval_effect(&card.target, decision)
            else {
                continue;
            };
            if agent.client.consume_approval(&card.id).await.is_ok()
                && !effective_extra_commands.contains(&valid)
            {
                info!(
                    agent = %agent_id,
                    project = %project_slug,
                    command = %valid,
                    approval_id = %card.id,
                    "applied one-time tool command approval for this turn"
                );
                effective_extra_commands.push(valid);
            }
        }
    }

    // 7-8. Run the turn, again if it fails in a way that may pass.
    let lease_env = if turn_profile == PermissionProfile::WorktreeEdit {
        prepare_turn_lease_env(
            agent,
            project_slug,
            worktree_root,
            effective.turn_timeout_secs,
        )
        .await
    } else {
        None
    };
    let mut turn_req = DriverTurnRequest {
        agent_id: agent_id.clone(),
        run_id: run.id.clone(),
        project_slug: project_slug.clone(),
        scope_key: scope.scope_key.clone(),
        reply_channel: scope.reply_channel.clone(),
        cwd: effective_cwd.clone(),
        permission_profile: turn_profile,
        allow_approval_gated_merge,
        hub_url: agent.client.base_url().to_string(),
        bridge_token: agent.token.clone(),
        session_id: route.session_id.clone(),
        resume_existing,
        prompt: first_prompt.clone(),
        timeout_secs: effective.turn_timeout_secs,
        model: turn_model,
        effort: turn_effort,
        allowed_tools: effective.effective_allowed_tools_for_project(
            turn_profile,
            &toolchains,
            &effective_extra_commands,
        ),
        toolchains: toolchains.clone(),
        extra_allowed_commands: effective_extra_commands,
        extra_args: effective.extra_args.clone(),
        cargo_target_dir,
        nice_level: Some(build_priority.nice_level()),
        lease_env,
        hooks: TurnHooks::default(),
    };
    // The hub claims a message a second time only if its turn was cut off.
    match trigger.interrupted {
        Some(CutOff::Restart) => {
            turn_req.prompt = retry_prompt(&first_prompt, "was cut off by a restart");
        }
        Some(CutOff::UsageLimit) => {
            turn_req.prompt = retry_prompt(&first_prompt, "was stopped by a usage limit");
        }
        None => {}
    }
    let mut delays = hold.retry_delays.iter();
    let attempts = hold.retry_delays.len() + 1;
    let mut attempt = 1;
    let mut changed_session = false;
    let mut emitted_retry_rotation = false;
    let mut interrupted = false;
    let mut lost_session = false;
    let (driver_res, streamed_lines) = loop {
        // A stop may have begun since the turn was admitted.
        if hold.stopping() {
            interrupted = true;
            break (Err(DriverError::Cancelled), 0);
        }
        let Attempt {
            result,
            streamed_lines,
            cancelled_by,
        } = run_attempt(
            agent,
            trigger,
            turn_req.clone(),
            permit,
            worker_id,
            &hold.stopping,
            worktree_lock.as_ref().map(WorktreeLock::handle),
        )
        .await;
        let err = match (result, cancelled_by) {
            // Whoever took the run over owns its record and the route now.
            (Err(_), Some(CancelCause::TakenOver)) => return TriggerOutcome::Done,
            (Err(DriverError::Cancelled), Some(CancelCause::Shutdown)) => {
                interrupted = true;
                break (Err(DriverError::Cancelled), streamed_lines);
            }
            (Err(err), _) if is_retryable(&err) => err,
            (result, _) => break (result, streamed_lines),
        };
        lost_session = session_missing(&err);
        if hold.stopping() {
            interrupted = true;
            break (Err(err), streamed_lines);
        }
        let Some(&delay) = delays.next() else {
            break (Err(err), streamed_lines);
        };
        attempt += 1;
        warn!(
            agent = %agent_id,
            scope = %scope.scope_key,
            run_id = %run.id,
            error = %err,
            attempt,
            delay_secs = delay.as_secs(),
            "routed turn failed; retrying"
        );
        let note = [RunEventInput {
            ts: None,
            data: RunEventData::Error {
                // Only the first line of an error is kept.
                message: format!(
                    "Attempt {} of {attempts} failed, trying again in {}s: {err}",
                    attempt - 1,
                    delay.as_secs()
                ),
            },
        }];
        if let Err(err) = agent
            .client
            .append_run_events(&run.id, worker_id, &note)
            .await
        {
            debug!(run_id = %run.id, error = %err, "failed to record retry event");
        }
        let timed_out = matches!(err, DriverError::TimedOut { .. });
        match wait_to_retry(agent, trigger, &run, worker_id, delay, hold).await {
            RetryWait::Go(slot) => permit = slot,
            // Whoever ended the run owns its record and the route now.
            RetryWait::RunEnded => return TriggerOutcome::Done,
            RetryWait::GiveUp => break (Err(err), streamed_lines),
            RetryWait::Draining => {
                interrupted = hold.stopping();
                break (Err(err), streamed_lines);
            }
            // Only a session the clock cut off is known to be usable.
            RetryWait::Cancelled => {
                let kept = if timed_out { streamed_lines } else { 0 };
                break (Err(DriverError::Cancelled), kept);
            }
        }
        // A turn cut off by the clock carries on in the session it started. After any other
        // failure that session may not exist, so a cold start is made cold again.
        let was_resuming = turn_req.resume_existing;
        let had_lost_session = lost_session;
        let prev_attempt_sid = non_empty_trimmed(&turn_req.session_id);
        turn_req.resume_existing = !lost_session
            && (turn_req.resume_existing
                || (timed_out && streamed_lines > 0 && !turn_req.session_id.trim().is_empty()));
        if !turn_req.resume_existing {
            changed_session = true;
            lost_session = false;
            if caps.supports_preassigned_session_id {
                turn_req.session_id = Uuid::new_v4().to_string();
                pre_turn_req.session_id = Some(turn_req.session_id.clone());
            } else {
                pre_turn_req.session_id = None;
            }
            if was_resuming || had_lost_session {
                emitted_retry_rotation = true;
                let rotated_sid =
                    non_empty_trimmed(&turn_req.session_id).or_else(|| prev_attempt_sid.clone());
                let cause = if had_lost_session {
                    "lost_session"
                } else {
                    "retry_cold_session"
                };
                spawn_session_lifecycle_event(
                    agent.client.clone(),
                    project_slug.clone(),
                    SessionLifecycleEvent {
                        kind: SessionLifecycleKind::Rotated,
                        project_slug: project_slug.clone(),
                        session_id: rotated_sid,
                        agent_id: Some(agent_id.clone()),
                        run_id: Some(run.id.clone()),
                        reason: Some(format_session_lifecycle_reason(
                            cause,
                            &scope.scope_key,
                            workstream_key.as_deref(),
                            prev_attempt_sid.as_deref(),
                            None,
                        )),
                        trusted_origin: false,
                    },
                    Some((turn_profile, run.id.clone())),
                );
            }
            if used_resume_memory_dedup {
                // Attempt 1 skipped pinned/recent memories assuming an existing CLI session;
                // re-run pre-turn hooks for the new cold session and keep telemetry enabled (the
                // store deduplicates `(run_id, memory_id)` and `(project_slug, run_id, hook_id,
                // phase)` in place without double-counting).
                used_resume_memory_dedup = false;
                pre_turn_req.known_pinned_revision = None;
                pre_turn_req.recently_injected_ids.clear();
                pre_turn_req.record_telemetry = true;
                turn_context =
                    fetch_pre_turn_context(&agent.client, project_slug, &pre_turn_req).await;
            }
            // A new session has none of the earlier messages.
            first_prompt = prompt_with(
                false,
                &prior_context,
                turn_context.prompt_section.as_deref(),
            );
        }
        let ended = if timed_out { "timed out" } else { "failed" };
        turn_req.prompt = retry_prompt(&first_prompt, ended);
        if turn_profile == PermissionProfile::WorktreeEdit {
            turn_req.lease_env = prepare_turn_lease_env(
                agent,
                project_slug,
                worktree_root,
                effective.turn_timeout_secs,
            )
            .await;
        }
        // Also tells whoever watches for overdue turns that this one has a fresh time limit.
        let again = [RunEventInput {
            ts: None,
            data: RunEventData::Text {
                text: format!("Starting attempt {attempt} of {attempts}."),
            },
        }];
        if let Err(err) = agent
            .client
            .append_run_events(&run.id, worker_id, &again)
            .await
        {
            debug!(run_id = %run.id, error = %err, "failed to record attempt event");
        }
    };

    if let Err(DriverError::UsageLimited(limit)) = &driver_res {
        hold.usage_limits.refused(
            agent_id,
            project_slug,
            &scope.scope_key,
            limit.clone(),
            now_utc(),
        );
    }
    let limited = matches!(driver_res, Err(DriverError::UsageLimited(_)));

    let attempted_session_id = turn_req.session_id.clone();

    // 9. Complete the dispatch run and update server-owned session state atomically.
    let completion = match driver_res {
        // The hub makes this a failure if the message may not run again.
        Err(DriverError::UsageLimited(limit)) => {
            info!(agent = %agent_id, scope = %scope.scope_key, run_id = %run.id, %limit, "routed turn stopped by a usage limit");
            let session_started = !lost_session && (turn_req.resume_existing || streamed_lines > 0);
            CompleteDispatchRun {
                run_id: run.id,
                run_state: DispatchRunState::Retired,
                session_state: SessionState::Idle,
                session_id: session_started.then_some(turn_req.session_id),
                clear_session_id: !session_started,
                last_dispatched_seq: None,
                human_triggered: trigger.human_triggered,
                summary: None,
                error: Some(limit.to_string()),
                expected_agent_id: None,
                expected_worker_id: Some(worker_id.to_string()),
                worktree_branch: worktree_branch.clone(),
                usage: None,
            }
        }
        Err(err) if interrupted => {
            info!(agent = %agent_id, scope = %scope.scope_key, run_id = %run.id, error = %err, "routed turn cut off by shutdown");
            let session_started = !lost_session && (turn_req.resume_existing || streamed_lines > 0);
            CompleteDispatchRun {
                run_id: run.id,
                run_state: DispatchRunState::Retired,
                session_state: SessionState::Idle,
                session_id: session_started.then_some(turn_req.session_id),
                clear_session_id: !session_started,
                last_dispatched_seq: None,
                human_triggered: trigger.human_triggered,
                summary: None,
                error: Some(CUT_OFF.to_string()),
                expected_agent_id: None,
                expected_worker_id: Some(worker_id.to_string()),
                worktree_branch: worktree_branch.clone(),
                usage: None,
            }
        }
        Ok(mut output) => {
            if turn_profile == PermissionProfile::WorktreeEdit && !output.denied_commands.is_empty()
            {
                maybe_request_tool_command_approvals(
                    &agent.client,
                    project_slug,
                    project_meta
                        .as_ref()
                        .map_or(project_slug.as_str(), |p| p.name.as_str()),
                    &scope.reply_channel,
                    agent_id,
                    &output.denied_commands,
                    &turn_req.allowed_tools,
                )
                .await;
            }
            // The last attempt's own figures leave out the earlier ones, unless it reports the
            // total of a session they all shared. No cost is better than one that is too low.
            if attempt > 1
                && let Some(usage) = output.usage.as_mut()
                && (changed_session || usage.session_cost.is_none())
            {
                usage.cost_usd = None;
                usage.session_cost = None;
            }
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
                clear_session_id: context_missing,
                last_dispatched_seq: Some(highest_seq),
                human_triggered: trigger.human_triggered,
                summary: output.summary,
                error: None,
                expected_agent_id: None,
                expected_worker_id: Some(worker_id.to_string()),
                worktree_branch: worktree_branch.clone(),
                usage: output.usage,
            }
        }
        Err(DriverError::Cancelled) => {
            info!(agent = %agent_id, scope = %scope.scope_key, run_id = %run.id, "routed turn cancelled");
            // Keep the session so a queued steer can resume it, unless a cold start was stopped
            // before the CLI produced any output (the session may never have been created).
            let session_started = turn_req.resume_existing || streamed_lines > 0;
            CompleteDispatchRun {
                run_id: run.id,
                run_state: DispatchRunState::Cancelled,
                session_state: SessionState::Idle,
                session_id: session_started.then_some(turn_req.session_id),
                clear_session_id: !session_started,
                last_dispatched_seq: Some(highest_seq),
                human_triggered: trigger.human_triggered,
                summary: None,
                error: Some("cancelled by operator".to_string()),
                expected_agent_id: None,
                expected_worker_id: Some(worker_id.to_string()),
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
                clear_session_id: !resume_existing || changed_session || lost_session,
                last_dispatched_seq: None,
                human_triggered: trigger.human_triggered,
                summary: None,
                error: Some(format!("turn timed out after {timeout_secs}s")),
                expected_agent_id: None,
                expected_worker_id: Some(worker_id.to_string()),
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
                clear_session_id: !resume_existing || changed_session || lost_session,
                last_dispatched_seq: None,
                human_triggered: trigger.human_triggered,
                summary: None,
                error: Some(err.to_string()),
                expected_agent_id: None,
                expected_worker_id: Some(worker_id.to_string()),
                worktree_branch,
                usage: None,
            }
        }
    };

    let confirmed_sid = completion
        .session_id
        .as_deref()
        .and_then(non_empty_trimmed)
        .or_else(|| non_empty_trimmed(&attempted_session_id));

    {
        let mut guard = hold.session_memories.lock().await;
        if completion.run_state == DispatchRunState::Succeeded && !completion.clear_session_id {
            let entry = guard.entry(scope_map_key.clone()).or_default();
            if let Some(ref meta) = turn_context.memory_meta {
                entry.record_injection(
                    confirmed_sid.as_deref().unwrap_or_default(),
                    turn_req.resume_existing,
                    &meta.pinned_revision,
                    &meta.injected_memory_ids,
                );
            } else if !turn_req.resume_existing {
                entry.reset();
            }
        } else if (completion.clear_session_id || lost_session)
            && let Some(entry) = guard.get_mut(scope_map_key)
        {
            entry.reset();
        }
    }

    let completion_rotated_event = if (completion.clear_session_id || lost_session)
        && !emitted_retry_rotation
        && (lost_session
            || context_missing
            || prior_session_id.is_some()
            || confirmed_sid.is_some())
    {
        let cause = if lost_session {
            "lost_session"
        } else {
            "session_cleared"
        };
        let prev_sid = prior_session_id.as_deref().or(confirmed_sid.as_deref());
        Some(SessionLifecycleEvent {
            kind: SessionLifecycleKind::Rotated,
            project_slug: project_slug.clone(),
            session_id: confirmed_sid.clone().or_else(|| prior_session_id.clone()),
            agent_id: Some(agent_id.clone()),
            run_id: Some(completion.run_id.clone()),
            reason: Some(format_session_lifecycle_reason(
                cause,
                &scope.scope_key,
                workstream_key.as_deref(),
                prev_sid,
                None,
            )),
            trusted_origin: false,
        })
    } else {
        None
    };

    let completion_handoff_event = if completion.run_state == DispatchRunState::Succeeded
        && let Some(ref sub) = subagent_context
    {
        Some(build_handoff_session_event(&HandoffSessionTransition {
            project_slug,
            agent_id,
            run_id: &completion.run_id,
            session_id: confirmed_sid.clone(),
            cause: "subagent_handoff",
            scope_key: &scope.scope_key,
            workstream: workstream_key.as_deref(),
            target_agent: Some(&sub.parent_agent_id),
        }))
    } else {
        None
    };

    let mut post_turn_paths = pre_turn_req.touched_paths.clone();
    if completion.worktree_branch.is_some() && completion.run_state == DispatchRunState::Succeeded {
        let wt_cwd = effective_cwd.clone();
        let wt_default_branch = default_branch.to_string();
        if let Ok(wt_paths) = tokio::task::spawn_blocking(move || {
            collect_worktree_changed_paths(&wt_cwd, &wt_default_branch)
        })
        .await
        {
            post_turn_paths = merge_touched_paths(post_turn_paths, wt_paths);
        }
    }
    let trigger_summary = build_post_turn_trigger_summary(
        thread_meta.as_ref(),
        &scope.scope_key,
        subagent_context.as_ref(),
        &new_messages,
    );
    let raw_response_summary = if completion.run_state == DispatchRunState::Succeeded {
        completion.summary.as_deref().unwrap_or_default()
    } else {
        completion
            .error
            .as_deref()
            .or(completion.summary.as_deref())
            .unwrap_or_default()
    };
    let response_summary = truncate_utf8_summary(raw_response_summary, MAX_POST_TURN_SUMMARY_CHARS);
    let completion_dispatched = Some(DispatchedHeaders {
        profile: turn_profile,
        run_id: &completion.run_id,
    });
    // Await the fast fail-open async-accept POST /context/post-turn and any completion-time
    // POST /context/session-event calls (`Rotated` / `Handoff`) concurrently BEFORE
    // `report_completion` so the Hub validates `trusted_origin` while `run.state` is still
    // `Claimed | Running`.
    let post_turn_fut = notify_post_turn_context(
        &agent.client,
        project_slug,
        PostTurnContext {
            project_slug: project_slug.clone(),
            run_id: Some(completion.run_id.clone()),
            session_id: confirmed_sid,
            agent_id: Some(agent_id.clone()),
            mode: Some(skill_mode),
            trigger_summary,
            response_summary,
            touched_paths: post_turn_paths,
            success: completion.run_state == DispatchRunState::Succeeded,
            trusted_origin: false,
        },
        completion_dispatched,
    );
    let rotated_fut = async {
        if let Some(event) = completion_rotated_event {
            notify_session_lifecycle_event(
                &agent.client,
                project_slug,
                event,
                completion_dispatched,
            )
            .await;
        }
    };
    let handoff_fut = async {
        if let Some(event) = completion_handoff_event {
            notify_session_lifecycle_event(
                &agent.client,
                project_slug,
                event,
                completion_dispatched,
            )
            .await;
        }
    };
    tokio::join!(post_turn_fut, rotated_fut, handoff_fut);

    let recorded = report_completion(&agent.client, &completion, worker_id, hold).await;
    // Release the OS worktree lock only after the CLI process group has exited and completion has
    // transitioned the Hub route back out of `working`.
    drop(worktree_lock);
    if limited && recorded.is_none_or(|state| state == DispatchRunState::Retired) {
        TriggerOutcome::Limited
    } else if interrupted {
        TriggerOutcome::Interrupted
    } else {
        TriggerOutcome::Done
    }
}

/// Starts the `external_ref` of the note below.
const BOUNCE_CAP_REF: &str = "bounce-cap:";

/// Builds the structured choice list for a Needs You `tool_command` approval card.
///
/// Every option includes a non-empty description (required by Bridge's approval validator whenever
/// `recommended` is `true`). When the command belongs to a built-in toolchain preset, both the
/// granular command-only option (recommended, least privilege) and the broader toolchain option are
/// offered.
#[must_use]
pub fn build_tool_command_approval_options(
    prefix: &str,
    project_name: &str,
    preset: Option<ToolchainPreset>,
) -> Vec<ApprovalOptionInput> {
    let mut options = Vec::with_capacity(4);
    match preset {
        Some(tc) => {
            let candidate_label = format!("{TOOL_APPROVAL_ALLOW_ALWAYS_PREFIX}: {prefix}");
            let granular_label = if candidate_label.chars().count() <= 80 {
                candidate_label
            } else {
                TOOL_APPROVAL_ALLOW_ALWAYS_PREFIX.to_string()
            };
            options.push(ApprovalOptionInput::Structured(
                bridge_core::ApprovalOptionSpec {
                    label: granular_label,
                    approves: Some(true),
                    description: Some(format!(
                        "Adds `{prefix}` to {project_name}'s allowed commands and resumes this session"
                    )),
                    recommended: true,
                },
            ));
            options.push(ApprovalOptionInput::Structured(
                bridge_core::ApprovalOptionSpec {
                    label: format!("{TOOL_APPROVAL_ALLOW_ALWAYS_PREFIX} ({})", tc.label()),
                    approves: Some(true),
                    description: Some(format!(
                        "Enables the {} toolchain for {project_name} and resumes this session",
                        tc.label()
                    )),
                    recommended: false,
                },
            ));
        }
        None => {
            options.push(ApprovalOptionInput::Structured(
                bridge_core::ApprovalOptionSpec {
                    label: TOOL_APPROVAL_ALLOW_ALWAYS_PREFIX.to_string(),
                    approves: Some(true),
                    description: Some(format!(
                        "Adds `{prefix}` to {project_name}'s allowed commands and resumes this session"
                    )),
                    recommended: true,
                },
            ));
        }
    }
    options.push(ApprovalOptionInput::Structured(
        bridge_core::ApprovalOptionSpec {
            label: TOOL_APPROVAL_ALLOW_ONCE.to_string(),
            approves: Some(true),
            description: Some(format!("Permits `{prefix}` for the next resumed turn only")),
            recommended: false,
        },
    ));
    options.push(ApprovalOptionInput::Structured(
        bridge_core::ApprovalOptionSpec {
            label: TOOL_APPROVAL_DENY.to_string(),
            approves: Some(false),
            description: Some(format!("Keeps `{prefix}` blocked and notifies the agent")),
            recommended: false,
        },
    ));
    options
}

fn command_covered_by_prefix(command: &str, allowed_prefix: &str) -> bool {
    if command.eq_ignore_ascii_case(allowed_prefix) {
        return true;
    }
    command.len() > allowed_prefix.len()
        && command.is_char_boundary(allowed_prefix.len())
        && command[..allowed_prefix.len()].eq_ignore_ascii_case(allowed_prefix)
        && command[allowed_prefix.len()..].starts_with(char::is_whitespace)
}

/// Returns `true` when `command_prefix` is already permitted by core read-only commands or by the
/// current turn's `allowed_tools` list.
///
/// When an already-allowed command (such as `ls` or `rg`, or a script under an already-enabled
/// binary like `python3`) is denied by the CLI sandbox, the block came from a path/sandbox guard
/// (for example reading `~/.claude/` outside the worktree) rather than a missing command allow-list
/// entry — so prompting the user to allow it would be misleading and cannot unblock that call.
pub(crate) fn is_command_already_allowed(command_prefix: &str, allowed_tools: &[String]) -> bool {
    let trimmed = command_prefix.trim();
    if trimmed.is_empty() {
        return false;
    }
    if let Some(first_tok) = trimmed.split_whitespace().next()
        && bridge_core::is_core_read_only_command(first_tok)
    {
        return true;
    }
    allowed_tools.iter().any(|rule| {
        let r = rule.trim();
        let Some(inner) = r.strip_prefix("Bash(").and_then(|s| s.strip_suffix(')')) else {
            return false;
        };
        let inner = inner.trim();
        let inner = if inner.len() >= 4
            && inner.is_char_boundary(4)
            && inner[..4].eq_ignore_ascii_case("rtk ")
        {
            inner[4..].trim()
        } else {
            inner
        };
        if let Some(prefix) = inner.strip_suffix(":*") {
            command_covered_by_prefix(trimmed, prefix.trim())
        } else {
            trimmed.eq_ignore_ascii_case(inner)
        }
    })
}

/// Surfaces one-tap granular "Allow always" / "Allow once" / "Deny" approval cards in Needs You
/// for any safe, approvable commands blocked by the CLI sandbox during a `WorktreeEdit` turn.
async fn maybe_request_tool_command_approvals(
    client: &HubClient,
    project_slug: &str,
    project_name: &str,
    channel: &str,
    agent_id: &str,
    raw_denied_commands: &[String],
    allowed_tools: &[String],
) {
    let mut candidates: BTreeMap<String, (Option<ToolchainPreset>, String)> = BTreeMap::new();
    for raw in raw_denied_commands {
        if let Some(scopes) = extract_approvable_command_scopes(raw) {
            if is_command_already_allowed(&scopes.granular, allowed_tools) {
                info!(
                    agent = %agent_id,
                    project = %project_slug,
                    command = %scopes.granular,
                    "skipping tool-command approval card for already-allowed command (blocked by path/sandbox policy)"
                );
                continue;
            }
            candidates
                .entry(scopes.granular)
                .or_insert_with(|| (scopes.preset, raw.trim().chars().take(180).collect()));
        }
    }
    if candidates.is_empty() {
        return;
    }

    let existing_pending: BTreeSet<String> = client
        .list_approvals(project_slug, Some(channel), Some("pending"))
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|a| a.action_kind == TOOL_COMMAND_APPROVAL_ACTION_KIND)
        .map(|a| a.target.trim().to_ascii_lowercase())
        .collect();

    for (prefix, (preset, raw_sample)) in candidates {
        if existing_pending.contains(&prefix.to_ascii_lowercase()) {
            continue;
        }
        let title = match preset {
            Some(tc) if !prefix.contains(' ') => {
                format!("Allow `{prefix}` ({}) in {project_name}?", tc.label())
            }
            _ => format!("Allow `{prefix}` in {project_name}?"),
        };
        let details = match preset {
            Some(tc) => format!(
                "@{agent_id} tried to run:\n`{raw_sample}`\n\n\
                 • **{TOOL_APPROVAL_ALLOW_ALWAYS_PREFIX}: `{prefix}`** — adds `{prefix}` to {project_name}'s allowed commands and resumes this session.\n\
                 • **{TOOL_APPROVAL_ALLOW_ALWAYS_PREFIX} ({})** — enables the **{}** toolchain for {project_name} and resumes this session.\n\
                 • **{TOOL_APPROVAL_ALLOW_ONCE}** — permits `{prefix}` for the next resumed turn only.\n\
                 • **{TOOL_APPROVAL_DENY}** — keeps it blocked and notifies @{agent_id}.",
                tc.label(),
                tc.label()
            ),
            None => format!(
                "@{agent_id} tried to run:\n`{raw_sample}`\n\n\
                 • **{TOOL_APPROVAL_ALLOW_ALWAYS_PREFIX}** — adds `{prefix}` to {project_name}'s allowed commands and resumes this session.\n\
                 • **{TOOL_APPROVAL_ALLOW_ONCE}** — permits `{prefix}` for the next resumed turn only.\n\
                 • **{TOOL_APPROVAL_DENY}** — keeps it blocked and notifies @{agent_id}."
            ),
        };
        let options = build_tool_command_approval_options(&prefix, project_name, preset);
        match client
            .create_approval(
                project_slug,
                channel,
                ApprovalKind::Approval,
                TOOL_COMMAND_APPROVAL_ACTION_KIND,
                &title,
                &prefix,
                &details,
                &options,
            )
            .await
        {
            Ok(card) => {
                info!(
                    agent = %agent_id,
                    project = %project_slug,
                    command = %prefix,
                    approval_id = %card.id,
                    "created tool-command approval card in Needs You"
                );
            }
            Err(err) => {
                warn!(
                    agent = %agent_id,
                    project = %project_slug,
                    command = %prefix,
                    error = %err,
                    "failed to create tool-command approval card"
                );
            }
        }
    }
}

/// Says in the conversation that the agent has stopped answering other agents there. It mentions
/// nobody, so it starts no turn.
async fn note_bounce_cap(
    agent: &AgentRuntimeHandle,
    trigger: &PendingTrigger,
    route: &SessionRoute,
) -> Result<()> {
    // Neither number moves until another turn ends here, so the hub keeps one note for each stop
    // however many messages arrive meanwhile.
    let external_ref = format!(
        "{BOUNCE_CAP_REF}{}:{}:{}",
        route.id, route.last_dispatched_seq, route.turn_count
    );
    let (place, about) = match trigger.scope.scope_key.strip_prefix("pr:") {
        Some(number) => (format!("on PR #{number}"), format!(" about PR #{number}")),
        None => ("here".to_string(), String::new()),
    };
    let turns = match route.consecutive_agent_turns {
        1 => "1 turn".to_string(),
        n => format!("{n} turns in a row"),
    };
    let body = format!(
        "Paused after {turns} {place} without a person involved. I won't answer other agents \
         {place} until a person mentions me{about}."
    );
    agent
        .client
        .post_note(
            &trigger.message.project_slug,
            &trigger.scope.reply_channel,
            &body,
            &external_ref,
        )
        .await?;
    Ok(())
}

/// Best-effort preparation of transparent build-lease shims and an ephemeral `/api/leases/*`
/// turn token for `WorktreeEdit` turns. Any failure logs at debug level and returns `None` so
/// turns never block on lease setup or older Hubs.
async fn prepare_turn_lease_env(
    agent: &AgentRuntimeHandle,
    project_slug: &str,
    worktree_root: &Path,
    turn_timeout_secs: u64,
) -> Option<TurnLeaseEnv> {
    let Some(bridge_bin) = resolve_bridge_binary() else {
        debug!(
            agent = %agent.config.agent_id,
            project = %project_slug,
            "bridge binary not found on PATH; skipping build-lease shims for turn"
        );
        return None;
    };
    let shim_dir_target = lease_shim_dir_for_worktree_root(worktree_root);
    let shim_dir = match ensure_lease_shims(&shim_dir_target) {
        Ok(dir) => dir,
        Err(err) => {
            debug!(
                agent = %agent.config.agent_id,
                project = %project_slug,
                path = %shim_dir_target.display(),
                error = %err,
                "failed to materialize build-lease shims; continuing without shims"
            );
            return None;
        }
    };
    let ttl_secs = if turn_timeout_secs == 0 {
        3_600
    } else {
        turn_timeout_secs.saturating_add(120)
    };
    let lease_token = match agent
        .client
        .issue_turn_lease_token(project_slug, &agent.config.agent_id, ttl_secs)
        .await
    {
        Ok(token) => token,
        Err(err) => {
            debug!(
                agent = %agent.config.agent_id,
                project = %project_slug,
                error = %err,
                "hub did not issue turn build-lease token; continuing without shims"
            );
            return None;
        }
    };
    Some(TurnLeaseEnv {
        shim_dir,
        hub_url: agent.client.base_url().to_string(),
        lease_token,
        project_slug: project_slug.to_string(),
        agent_id: agent.config.agent_id.clone(),
        bridge_bin,
        lease_sock: Some(lease_socket_path_for_worktree_root(worktree_root)),
    })
}

/// How one run of the driver went.
struct Attempt {
    result: std::result::Result<DriverTurnOutput, DriverError>,
    /// How many lines it printed.
    streamed_lines: usize,
    /// Why it was told to stop, if it was.
    cancelled_by: Option<CancelCause>,
}

/// Runs the driver once, streaming its events and honoring cancels. `permit` is given back when
/// the attempt ends, so a turn waiting to be retried keeps its scope but not a slot other scopes
/// could use.
async fn run_attempt(
    agent: &Arc<AgentRuntimeHandle>,
    trigger: &PendingTrigger,
    mut request: DriverTurnRequest,
    _permit: DynamicPermit,
    worker_id: &str,
    stopping: &watch::Receiver<Stop>,
    worktree_lock_handle: Option<WorktreeLockHandle>,
) -> Attempt {
    let typing_task = tokio::spawn(keep_typing(
        Arc::clone(agent),
        trigger.clone(),
        request.permission_profile,
    ));
    let caps = agent.driver.capabilities();
    let (live, mut hooks) = LiveRun::start(
        &agent.client,
        &request.run_id,
        request.cwd.clone(),
        caps.streams_events,
        caps.supports_cancel,
        worker_id,
        stopping.clone(),
    );
    hooks.worktree_lock = worktree_lock_handle;
    request.hooks = hooks;
    let result = agent.driver.run_turn(request).await;
    let (streamed_lines, cancelled_by) = live.finish().await;

    typing_task.abort();
    agent
        .client
        .set_typing(
            &trigger.message.project_slug,
            &trigger.scope.reply_channel,
            false,
            None,
        )
        .await;
    Attempt {
        result,
        streamed_lines,
        cancelled_by,
    }
}

/// Keeps an honest typing heartbeat running for the entire attempt:
/// - Before the agent calls `bridge_ack`: `"starting session"`.
/// - After `bridge_ack` (until the agent posts a reply or the attempt ends):
///   `"working in worktree"` / `"working"`, preserving any fresh custom status the agent itself
///   set via `bridge_typing`.
async fn keep_typing(
    agent: Arc<AgentRuntimeHandle>,
    trigger: PendingTrigger,
    profile: PermissionProfile,
) {
    let project = &trigger.message.project_slug;
    let channel = &trigger.scope.reply_channel;
    let mut acked = false;
    loop {
        if acked {
            let preserve_custom =
                agent
                    .client
                    .list_typing(project, channel)
                    .await
                    .is_ok_and(|list| {
                        has_fresh_custom_typing(&list, &agent.config.agent_id, now_utc())
                    });
            if !preserve_custom {
                agent
                    .client
                    .set_typing(
                        project,
                        channel,
                        true,
                        Some(post_ack_typing_status(profile)),
                    )
                    .await;
            }
        } else {
            agent
                .client
                .set_typing(project, channel, true, Some("starting session"))
                .await;
        }
        tokio::time::sleep(Duration::from_secs(15)).await;
        match check_agent_message_progress(&agent, &trigger, false).await {
            AgentMessageProgress::Replied => break,
            AgentMessageProgress::Acked => acked = true,
            AgentMessageProgress::Unhandled => {}
        }
    }
}

const MAX_GRACE_WINDOW_RETRIES: usize = 6;

/// Loops across interactive waiter grace windows (releasing any concurrency permit before
/// sleeping), standing down ONLY when a live `Active` waiter is connected or the agent has
/// already acknowledged/replied to the triggering message. Returns `Requeue` when globally paused
/// or on transient HTTP failures so the triggering message is never dropped.
///
/// A held turn keeps the reason it is held for while that stands, `explained_until`: neither a
/// resume nor a free slot starts it.
async fn acquire_permit_after_waiters(
    agent: &Arc<AgentRuntimeHandle>,
    trigger: &PendingTrigger,
    late: bool,
    explained_until: Option<jiff::Timestamp>,
) -> PermitWaitResult {
    let explained = || explained_until.is_some_and(|until| now_utc() < until);
    let agent_id = &agent.config.agent_id;
    let project_slug = &trigger.message.project_slug;
    let channel = &trigger.message.channel;

    for attempt in 0..=MAX_GRACE_WINDOW_RETRIES {
        let mut snapshot = match agent.client.get_dispatch_status(Some(agent_id)).await {
            Ok(s) => s,
            Err(err) => {
                warn!(agent = %agent_id, error = %err, "failed to query dispatch status; requeuing");
                return PermitWaitResult::Requeue;
            }
        };
        if snapshot.control.paused {
            info!(agent = %agent_id, seq = trigger.message.seq, "dispatcher paused globally; deferring for replay");
            if !explained() {
                note_trigger(agent, trigger, Some(NotStartedReason::Paused)).await;
            }
            return PermitWaitResult::Requeue;
        }

        if late {
            drop_listeners_that_missed(agent, trigger, &mut snapshot.waiters).await;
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
                return PermitWaitResult::Skip(Some(NotStartedReason::Listening));
            }
            WaiterStandDown::GraceWindow { until } => {
                if attempt == MAX_GRACE_WINDOW_RETRIES {
                    warn!(agent = %agent_id, seq = trigger.message.seq, "waiter grace retry cap reached; standing down");
                    return PermitWaitResult::Skip(Some(NotStartedReason::Listening));
                }
                sleep_through_grace(agent_id, trigger.message.seq, now, until).await;
                if message_already_handled_by_agent(agent, trigger, late).await {
                    return PermitWaitResult::Skip(None);
                }
                continue;
            }
            WaiterStandDown::None => {}
        }

        let live_cfg = effective_agent_config(&agent.config, &snapshot.agent_settings);
        let max = live_cfg.max_concurrent;
        let permit = acquire_slot(agent, trigger, max, explained_until).await;

        // Re-check waiters & pause right after acquiring the concurrency permit.
        let mut fresh = match agent.client.get_dispatch_status(Some(agent_id)).await {
            Ok(s) => s,
            Err(err) => {
                warn!(agent = %agent_id, error = %err, "post-permit dispatch status check failed; requeuing");
                return PermitWaitResult::Requeue;
            }
        };
        if fresh.control.paused {
            info!(agent = %agent_id, seq = trigger.message.seq, "dispatcher paused while queued; deferring for replay");
            if !explained() {
                note_trigger(agent, trigger, Some(NotStartedReason::Paused)).await;
            }
            return PermitWaitResult::Requeue;
        }

        if late {
            drop_listeners_that_missed(agent, trigger, &mut fresh.waiters).await;
        }
        let post_now = now_utc();
        match evaluate_waiter_standdown(&fresh.waiters, agent_id, project_slug, channel, post_now) {
            WaiterStandDown::None => {
                if attempt > 0 && message_already_handled_by_agent(agent, trigger, late).await {
                    return PermitWaitResult::Skip(None);
                }
                return PermitWaitResult::Ready(fresh, permit);
            }
            WaiterStandDown::Active => {
                info!(agent = %agent_id, seq = trigger.message.seq, "active interactive waiter appeared while queued; standing down");
                return PermitWaitResult::Skip(Some(NotStartedReason::Listening));
            }
            WaiterStandDown::GraceWindow { until } => {
                // Release the concurrency permit BEFORE sleeping so other scopes are never blocked.
                drop(permit);
                if attempt == MAX_GRACE_WINDOW_RETRIES {
                    warn!(agent = %agent_id, seq = trigger.message.seq, "post-permit waiter grace retry cap reached; standing down");
                    return PermitWaitResult::Skip(Some(NotStartedReason::Listening));
                }
                sleep_through_grace(agent_id, trigger.message.seq, post_now, until).await;
                if message_already_handled_by_agent(agent, trigger, late).await {
                    return PermitWaitResult::Skip(None);
                }
            }
        }
    }
    PermitWaitResult::Skip(Some(NotStartedReason::Listening))
}

/// Waits for one of the agent's `max` slots, and says so on the message once the reason it already
/// shows no longer stands.
async fn acquire_slot(
    agent: &Arc<AgentRuntimeHandle>,
    trigger: &PendingTrigger,
    max: usize,
    explained_until: Option<jiff::Timestamp>,
) -> DynamicPermit {
    let slot = agent.concurrency.acquire(max);
    if !agent.concurrency.is_full(max) {
        return slot.await;
    }
    tokio::pin!(slot);
    if let Some(until) = explained_until {
        let left = Duration::try_from(until.duration_since(now_utc())).unwrap_or_default();
        tokio::select! {
            biased;
            permit = &mut slot => return permit,
            () = tokio::time::sleep(left) => {}
        }
    }
    note_trigger(agent, trigger, Some(NotStartedReason::AtCapacity)).await;
    slot.await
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

/// Whether a message under an agent's name was not written by it: the hub adds a thread's opening
/// post for its author when somebody sends the thread to an agent, and the dispatcher posts the
/// bounce cap note.
fn is_automatic(message: &Message) -> bool {
    message.external_ref.as_deref().is_some_and(|r| {
        r.starts_with(THREAD_OP_EXTERNAL_REF_PREFIX) || r.starts_with(BOUNCE_CAP_REF)
    })
}

/// Classifies whether `agent_id` has acknowledged or replied to `trigger_seq` in `msgs`.
#[must_use]
pub fn classify_agent_message_progress(
    msgs: &[Message],
    trigger_seq: i64,
    agent_id: &str,
) -> AgentMessageProgress {
    if msgs.iter().any(|m| {
        m.seq > trigger_seq && m.author_id.eq_ignore_ascii_case(agent_id) && !is_automatic(m)
    }) {
        return AgentMessageProgress::Replied;
    }
    if msgs
        .iter()
        .any(|m| m.seq == trigger_seq && acked_by(m, agent_id))
    {
        return AgentMessageProgress::Acked;
    }
    AgentMessageProgress::Unhandled
}

fn acked_by(message: &Message, agent_id: &str) -> bool {
    message
        .reads
        .iter()
        .any(|r| r.reader_id.eq_ignore_ascii_case(agent_id))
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

/// With `ack_only`, a later post does not count: in a shared channel such as `#reviews` it may
/// well be about something else.
async fn check_agent_message_progress(
    agent: &Arc<AgentRuntimeHandle>,
    trigger: &PendingTrigger,
    ack_only: bool,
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
        Ok(msgs) if ack_only => {
            if msgs
                .iter()
                .any(|m| m.seq == trigger.message.seq && acked_by(m, agent_id))
            {
                AgentMessageProgress::Acked
            } else {
                AgentMessageProgress::Unhandled
            }
        }
        Ok(msgs) => classify_agent_message_progress(&msgs, trigger.message.seq, agent_id),
        Err(_) => AgentMessageProgress::Unhandled,
    }
}

/// A listener that connected after a message was posted is not sent it, so it takes a held or
/// replayed message only by acknowledging it.
async fn drop_listeners_that_missed(
    agent: &Arc<AgentRuntimeHandle>,
    trigger: &PendingTrigger,
    waiters: &mut Vec<ActiveWaiter>,
) {
    let posted = trigger.message.created_at.parse::<jiff::Timestamp>().ok();
    let saw_it_posted = |w: &ActiveWaiter| {
        posted.is_none_or(|posted| {
            w.started_at
                .parse::<jiff::Timestamp>()
                .is_ok_and(|started| started <= posted)
        })
    };
    if waiters.iter().all(saw_it_posted)
        || (trigger.interrupted.is_none()
            && check_agent_message_progress(agent, trigger, true).await
                == AgentMessageProgress::Acked)
    {
        return;
    }
    waiters.retain(saw_it_posted);
}

async fn message_already_handled_by_agent(
    agent: &Arc<AgentRuntimeHandle>,
    trigger: &PendingTrigger,
    ack_only: bool,
) -> bool {
    // The turn that was cut off may have done both itself. The hub decides if it can run again.
    if trigger.interrupted.is_some() {
        return false;
    }
    let progress = check_agent_message_progress(agent, trigger, ack_only).await;
    if progress != AgentMessageProgress::Unhandled {
        info!(
            agent = %agent.config.agent_id,
            seq = trigger.message.seq,
            ?progress,
            "interactive session already acked/replied; standing down"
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
mod scope_queue_tests {
    use bridge_core::{AgentRole, MessageSource};

    use super::*;

    fn trigger(seq: i64, coalesced_seqs: Vec<i64>) -> PendingTrigger {
        PendingTrigger {
            message: Message {
                seq,
                project_slug: "penny".to_string(),
                channel: "general".to_string(),
                author_id: "zane".to_string(),
                author_display: None,
                author_role: Some(AgentRole::Admin),
                body: "@opus-mac go".to_string(),
                mentions: vec!["opus-mac".to_string()],
                source: MessageSource::Web,
                external_ref: None,
                pinned: false,
                quiet: false,
                reads: Vec::new(),
                not_started: Vec::new(),
                created_at: now_utc().to_string(),
            },
            scope: ResolvedScope {
                scope_key: "channel:general".to_string(),
                reply_channel: "general".to_string(),
            },
            human_triggered: true,
            from_member: false,
            collaborator: false,
            interrupted: None,
            escalate_worktree: false,
            allow_approval_gated_merge: false,
            lead_roster: None,
            coalesced_seqs,
            replayed: false,
        }
    }

    #[test]
    fn a_batch_is_redelivered_from_its_oldest_message_until_it_is_claimed() {
        let mut state = ScopeQueueState::default();
        assert_eq!(state.first_undelivered_seq(), None);

        let batch = trigger(12, vec![11]);
        state.pending = Some(batch.clone());
        assert_eq!(state.first_undelivered_seq(), Some(11));

        state.pending = None;
        state.activate(&batch);
        assert_eq!(state.first_undelivered_seq(), Some(11));

        state.claimed(&batch);
        assert_eq!(state.first_undelivered_seq(), Some(12));

        state.pending = Some(trigger(14, vec![13]));
        assert_eq!(state.first_undelivered_seq(), Some(12));
    }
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
                    ..ProjectDispatchConfig::default()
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

    #[test]
    fn is_command_already_allowed_skips_core_readonly_and_turn_allowed_commands() {
        let turn_tools = vec![
            "Read".to_string(),
            "Bash(xcodebuild:*)".to_string(),
            "Bash(rtk swift:*)".to_string(),
            "Bash(python3 scripts/check-filenames.py:*)".to_string(),
        ];
        assert!(is_command_already_allowed("ls", &turn_tools));
        assert!(is_command_already_allowed("ls src", &turn_tools));
        assert!(is_command_already_allowed("jq", &turn_tools));
        assert!(is_command_already_allowed("xcodebuild", &turn_tools));
        assert!(is_command_already_allowed("swift", &turn_tools));
        assert!(is_command_already_allowed("swift test", &turn_tools));
        assert!(is_command_already_allowed(
            "python3 scripts/check-filenames.py",
            &turn_tools
        ));
        assert!(!is_command_already_allowed(
            "python3 scripts/other.py",
            &turn_tools
        ));
        assert!(!is_command_already_allowed("python3", &turn_tools));
        assert!(!is_command_already_allowed("lilypond", &turn_tools));
        assert!(!is_command_already_allowed("just", &turn_tools));
        assert!(!is_command_already_allowed("", &turn_tools));
    }
}
