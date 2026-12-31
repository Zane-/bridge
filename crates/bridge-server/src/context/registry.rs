//! Generic [`ContextHookRegistry`] orchestrating pre-turn prompt assembly, bounded parallel
//! fail-open execution, per-project hook overrides, post-turn background dispatch, session
//! lifecycle fan-out, and per-run execution trace persistence.

use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use bridge_core::{
    BridgeError, BridgeResult, BridgeStore, Clock, ContextHook, ContextInjection,
    DEFAULT_HOOK_TIMEOUT_MS, DEFAULT_TOTAL_CONTEXT_CHAR_BUDGET, HookExecutionTrace, HookPhase,
    HookRunStatus, HookTraceItem, MAX_HOOK_CHAR_BUDGET, MAX_HOOK_TRACE_ITEMS,
    MAX_TOTAL_CONTEXT_CHAR_BUDGET, PostTurnContext, PostTurnHookResponse, PostTurnReport,
    PreTurnContext, PreTurnHookResponse, ProjectHookDescriptor, ProjectHookSetting,
    ProjectHooksSettingsResponse, RecordHookTrace, SessionLifecycleEvent, SessionLifecycleKind,
    UpdateProjectHookSetting, format_context_injections, format_timestamp, now_rfc3339,
    redact_secrets, validate_hook_id, validate_hook_setting_patch,
};
use futures_util::future::join_all;
use jiff::Timestamp;
use tracing::{debug, warn};
use uuid::Uuid;

const TIMEOUT_NOTE: &str = "hook timed out";
const TRUNCATION_MARKER: &str = "\n...[context truncated]";

/// Central registry coordinating pluggable [`ContextHook`] execution across all projects.
pub struct ContextHookRegistry {
    store: Arc<dyn BridgeStore>,
    clock: Arc<dyn Clock>,
    hooks: RwLock<Vec<Arc<dyn ContextHook>>>,
}

impl std::fmt::Debug for ContextHookRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContextHookRegistry")
            .field("hooks", &self.registered_ids())
            .finish_non_exhaustive()
    }
}

struct PreTurnHookOutcome {
    sort_priority: u16,
    hook_id: String,
    injection: Option<ContextInjection>,
    trace: RecordHookTrace,
}

struct PostTurnHookOutcome {
    sort_priority: u16,
    hook_id: String,
    report: Option<PostTurnReport>,
    trace: RecordHookTrace,
}

impl ContextHookRegistry {
    /// Creates an empty [`ContextHookRegistry`] backed by `store` and `clock`.
    #[must_use]
    pub fn new(store: Arc<dyn BridgeStore>, clock: Arc<dyn Clock>) -> Self {
        Self {
            store,
            clock,
            hooks: RwLock::new(Vec::new()),
        }
    }

    /// Registers `hook` in deterministic registration order.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] if `hook.id()` is invalid, or
    /// [`BridgeError::Conflict`] if a hook with the same normalized ID is already registered.
    pub fn register(&self, hook: Arc<dyn ContextHook>) -> BridgeResult<()> {
        let id = validate_hook_id(hook.id())?;
        let mut guard = self.hooks.write().unwrap_or_else(PoisonError::into_inner);
        if guard
            .iter()
            .any(|existing| existing.id().trim().eq_ignore_ascii_case(&id))
        {
            return Err(BridgeError::Conflict(format!(
                "context hook '{id}' is already registered"
            )));
        }
        guard.push(hook);
        Ok(())
    }

    /// Registers `hook`, replacing any existing registration that shares its normalized ID
    /// (preserving slot order), or appending it when absent.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] if `hook.id()` is invalid.
    pub fn register_or_replace(&self, hook: Arc<dyn ContextHook>) -> BridgeResult<()> {
        let id = validate_hook_id(hook.id())?;
        let mut guard = self.hooks.write().unwrap_or_else(PoisonError::into_inner);
        if let Some(slot) = guard
            .iter_mut()
            .find(|existing| existing.id().trim().eq_ignore_ascii_case(&id))
        {
            *slot = hook;
        } else {
            guard.push(hook);
        }
        Ok(())
    }

    /// Returns a cloned registry with `hook` replacing any existing registration that shares its
    /// normalized ID (preserving slot order), or appending it when absent.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] if `hook.id()` is invalid.
    pub(crate) fn clone_with_replaced(&self, hook: Arc<dyn ContextHook>) -> BridgeResult<Self> {
        let id = validate_hook_id(hook.id())?;
        let mut next = self.snapshot_hooks();
        if let Some(slot) = next
            .iter_mut()
            .find(|existing| existing.id().trim().eq_ignore_ascii_case(&id))
        {
            *slot = hook;
        } else {
            next.push(hook);
        }
        Ok(Self {
            store: Arc::clone(&self.store),
            clock: Arc::clone(&self.clock),
            hooks: RwLock::new(next),
        })
    }

    /// Returns normalized identifiers of all registered hooks in registration order.
    #[must_use]
    pub fn registered_ids(&self) -> Vec<String> {
        self.snapshot_hooks()
            .into_iter()
            .map(|h| h.id().trim().to_ascii_lowercase())
            .collect()
    }

    /// Returns the number of registered context hooks.
    #[must_use]
    pub fn len(&self) -> usize {
        self.hooks
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// Returns `true` when no hooks are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn snapshot_hooks(&self) -> Vec<Arc<dyn ContextHook>> {
        self.hooks
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn clock_rfc3339(&self) -> String {
        Timestamp::from_millisecond(self.clock.now_epoch_ms())
            .map_or_else(|_| now_rfc3339(), format_timestamp)
    }

    async fn load_settings_map(
        &self,
        project_slug: &str,
    ) -> BridgeResult<BTreeMap<String, ProjectHookSetting>> {
        let rows = self.store.list_project_hook_settings(project_slug).await?;
        Ok(rows
            .into_iter()
            .map(|row| (row.hook_id.trim().to_ascii_lowercase(), row))
            .collect())
    }

    /// Lists every registered hook merged with its active per-project [`ProjectHookSetting`]
    /// (defaulting missing settings to [`ProjectHookSetting::default_enabled`]).
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] if `project_slug` is blank or contains control
    /// characters, or any storage error.
    pub async fn list_project_hooks(
        &self,
        project_slug: &str,
    ) -> BridgeResult<ProjectHooksSettingsResponse> {
        let slug = normalize_project_slug(project_slug)?;
        let mut settings = self.load_settings_map(&slug).await?;
        let hooks = self
            .snapshot_hooks()
            .into_iter()
            .map(|hook| {
                let hook_id = hook.id().trim().to_ascii_lowercase();
                let setting = settings
                    .remove(&hook_id)
                    .unwrap_or_else(|| ProjectHookSetting::default_enabled(&slug, &hook_id));
                descriptor_for_hook(hook.as_ref(), &hook_id, setting)
            })
            .collect();
        Ok(ProjectHooksSettingsResponse {
            project_slug: slug,
            hooks,
        })
    }

    /// Validates and persists a partial setting update for a registered hook on `project_slug`.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] on invalid `project_slug`, `hook_id`, or out-of-range
    /// patch overrides, [`BridgeError::NotFound`] if `hook_id` is not registered, or storage errors.
    pub async fn update_project_hook_setting(
        &self,
        project_slug: &str,
        hook_id: &str,
        patch: UpdateProjectHookSetting,
    ) -> BridgeResult<ProjectHookDescriptor> {
        let slug = normalize_project_slug(project_slug)?;
        let clean_hook_id = validate_hook_id(hook_id)?;
        let hook = self
            .snapshot_hooks()
            .into_iter()
            .find(|h| h.id().trim().eq_ignore_ascii_case(&clean_hook_id))
            .ok_or_else(|| BridgeError::NotFound(format!("context hook '{clean_hook_id}'")))?;
        validate_hook_setting_patch(&patch)?;
        let setting = self
            .store
            .upsert_project_hook_setting(&slug, &clean_hook_id, patch)
            .await?;
        Ok(descriptor_for_hook(hook.as_ref(), &clean_hook_id, setting))
    }

    /// Executes all `PreTurn` hooks for `ctx.project_slug` in parallel (bounded by per-hook
    /// timeouts, failing open on timeout or error), deterministically merges injections under the
    /// total character cap, and persists traces when `ctx.record_telemetry` and `ctx.run_id` are set.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] if `ctx.project_slug` is blank/invalid, or storage
    /// errors while reading per-project hook settings. Individual hook errors, timeouts, and trace
    /// persistence errors fail open and never fail a turn.
    pub async fn run_pre_turn(&self, ctx: &PreTurnContext) -> BridgeResult<PreTurnHookResponse> {
        let slug = normalize_project_slug(&ctx.project_slug)?;
        let run_id = clean_opt(ctx.run_id.as_deref());
        let mut effective_ctx = ctx.clone();
        effective_ctx.project_slug.clone_from(&slug);
        effective_ctx.run_id.clone_from(&run_id);

        let settings = self.load_settings_map(&slug).await?;
        let pre_turn_hooks: Vec<Arc<dyn ContextHook>> = self
            .snapshot_hooks()
            .into_iter()
            .filter(|h| h.phases().contains(&HookPhase::PreTurn))
            .collect();

        let trace_run_id = run_id.as_deref().unwrap_or("");
        let futs = pre_turn_hooks.into_iter().map(|hook| {
            let hook_id = hook.id().trim().to_ascii_lowercase();
            let setting = settings
                .get(&hook_id)
                .cloned()
                .unwrap_or_else(|| ProjectHookSetting::default_enabled(&slug, &hook_id));
            execute_pre_turn_hook(hook, hook_id, setting, &effective_ctx, &slug, trace_run_id)
        });
        let mut outcomes = join_all(futs).await;
        outcomes.sort_by(|a, b| {
            a.sort_priority
                .cmp(&b.sort_priority)
                .then_with(|| a.hook_id.cmp(&b.hook_id))
        });

        let mut injections: Vec<ContextInjection> = outcomes
            .iter_mut()
            .filter_map(|outcome| outcome.injection.take())
            .collect();
        injections.sort_by(|a, b| {
            a.priority
                .cmp(&b.priority)
                .then_with(|| a.hook_id.cmp(&b.hook_id))
        });

        let total_budget = ctx
            .total_char_budget
            .unwrap_or(DEFAULT_TOTAL_CONTEXT_CHAR_BUDGET)
            .min(MAX_TOTAL_CONTEXT_CHAR_BUDGET);
        let (prompt_section, total_chars, truncated) =
            format_context_injections(&injections, total_budget);
        let contributed = contributed_chars_by_hook(&injections, total_budget);

        let mut record_traces: Vec<RecordHookTrace> = Vec::with_capacity(outcomes.len());
        for mut outcome in outcomes {
            if outcome.trace.status == HookRunStatus::Ok {
                outcome.trace.chars_injected =
                    contributed.get(&outcome.hook_id).copied().unwrap_or(0);
            }
            record_traces.push(outcome.trace);
        }

        let traces = self
            .finalize_traces(
                &slug,
                run_id.as_deref(),
                ctx.record_telemetry,
                record_traces,
            )
            .await;

        Ok(PreTurnHookResponse {
            project_slug: slug,
            prompt_section,
            total_chars,
            total_char_budget: total_budget,
            truncated,
            injections,
            traces,
        })
    }

    /// Executes all `PostTurn` hooks for `ctx.project_slug` in parallel (bounded by per-hook
    /// timeouts, failing open on timeout or error) and persists traces when `ctx.run_id` is set.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] if `ctx.project_slug` is blank/invalid, or storage
    /// errors while reading per-project hook settings.
    pub async fn run_post_turn(&self, ctx: &PostTurnContext) -> BridgeResult<PostTurnHookResponse> {
        let slug = normalize_project_slug(&ctx.project_slug)?;
        let run_id = clean_opt(ctx.run_id.as_deref());
        let mut effective_ctx = ctx.clone();
        effective_ctx.project_slug.clone_from(&slug);
        effective_ctx.run_id.clone_from(&run_id);

        let settings = self.load_settings_map(&slug).await?;
        let post_turn_hooks: Vec<Arc<dyn ContextHook>> = self
            .snapshot_hooks()
            .into_iter()
            .filter(|h| h.phases().contains(&HookPhase::PostTurn))
            .collect();

        let trace_run_id = run_id.as_deref().unwrap_or("");
        let futs = post_turn_hooks.into_iter().map(|hook| {
            let hook_id = hook.id().trim().to_ascii_lowercase();
            let setting = settings
                .get(&hook_id)
                .cloned()
                .unwrap_or_else(|| ProjectHookSetting::default_enabled(&slug, &hook_id));
            execute_post_turn_hook(hook, hook_id, setting, &effective_ctx, &slug, trace_run_id)
        });
        let mut outcomes = join_all(futs).await;
        outcomes.sort_by(|a, b| {
            a.sort_priority
                .cmp(&b.sort_priority)
                .then_with(|| a.hook_id.cmp(&b.hook_id))
        });

        let mut reports = Vec::new();
        let mut record_traces = Vec::with_capacity(outcomes.len());
        for outcome in outcomes {
            if let Some(report) = outcome.report {
                reports.push(report);
            }
            record_traces.push(outcome.trace);
        }

        let persist = run_id.is_some();
        let traces = self
            .finalize_traces(&slug, run_id.as_deref(), persist, record_traces)
            .await;

        Ok(PostTurnHookResponse {
            project_slug: slug,
            accepted: true,
            reports,
            traces,
        })
    }

    /// Spawns asynchronous, non-blocking execution of `PostTurn` hooks on the Tokio runtime so
    /// post-turn hooks never add latency to user-visible replies.
    pub fn spawn_post_turn(self: Arc<Self>, ctx: PostTurnContext) {
        tokio::spawn(async move {
            if let Err(err) = self.run_post_turn(&ctx).await {
                warn!(
                    project = %ctx.project_slug,
                    run_id = ?ctx.run_id,
                    error = %err,
                    "background post_turn context hook execution failed"
                );
            }
        });
    }

    /// Fans out `event` in parallel to all enabled registered hooks subscribing to
    /// [`HookPhase::SessionEvent`], bounded by each hook's effective timeout and failing open on
    /// error or timeout. Returns the number of hooks invoked.
    ///
    /// Hub-wide [`SessionLifecycleKind::Shutdown`] events (empty `event.project_slug`) notify all
    /// `SessionEvent` hooks regardless of per-project settings; project-scoped events (including
    /// project-scoped `Shutdown`) honor per-project `enabled` flags.
    ///
    /// # Errors
    /// Returns [`BridgeError::InvalidInput`] if `event.project_slug` is blank for a non-`Shutdown`
    /// event or contains control characters, or storage errors while reading per-project settings.
    pub async fn dispatch_session_event(
        &self,
        event: &SessionLifecycleEvent,
    ) -> BridgeResult<usize> {
        let trimmed_slug = event.project_slug.trim();
        let (effective_slug, settings) =
            if trimmed_slug.is_empty() && event.kind == SessionLifecycleKind::Shutdown {
                (String::new(), BTreeMap::new())
            } else {
                let slug = normalize_project_slug(&event.project_slug)?;
                let map = self.load_settings_map(&slug).await?;
                (slug, map)
            };

        let mut effective_event = event.clone();
        effective_event.project_slug.clone_from(&effective_slug);

        let subscribed: Vec<(Arc<dyn ContextHook>, String, Duration)> = self
            .snapshot_hooks()
            .into_iter()
            .filter(|h| h.phases().contains(&HookPhase::SessionEvent))
            .filter_map(|hook| {
                let hook_id = hook.id().trim().to_ascii_lowercase();
                let setting = settings.get(&hook_id).cloned().unwrap_or_else(|| {
                    ProjectHookSetting::default_enabled(&effective_slug, &hook_id)
                });
                let hub_wide_shutdown =
                    effective_slug.is_empty() && event.kind == SessionLifecycleKind::Shutdown;
                if !setting.enabled && !hub_wide_shutdown {
                    return None;
                }
                let timeout = effective_timeout(hook.as_ref(), &setting);
                Some((hook, hook_id, timeout))
            })
            .collect();

        let invoked = subscribed.len();
        if invoked == 0 {
            return Ok(0);
        }

        let futs = subscribed.into_iter().map(|(hook, hook_id, timeout)| {
            let ev = &effective_event;
            async move {
                match tokio::time::timeout(timeout, hook.on_session_event(ev)).await {
                    Ok(Ok(())) => {
                        debug!(
                            hook_id = %hook_id,
                            kind = %ev.kind,
                            project = %ev.project_slug,
                            "dispatched session lifecycle event to context hook"
                        );
                    }
                    Ok(Err(err)) => {
                        let safe_err = redact_secrets(&err.to_string());
                        warn!(
                            hook_id = %hook_id,
                            kind = %ev.kind,
                            project = %ev.project_slug,
                            error = %safe_err,
                            "context hook session_event handler failed; failing open"
                        );
                    }
                    Err(_) => {
                        warn!(
                            hook_id = %hook_id,
                            kind = %ev.kind,
                            project = %ev.project_slug,
                            timeout_ms = timeout.as_millis(),
                            "context hook session_event handler timed out; failing open"
                        );
                    }
                }
            }
        });
        let _ = join_all(futs).await;
        Ok(invoked)
    }

    async fn finalize_traces(
        &self,
        project_slug: &str,
        run_id: Option<&str>,
        persist: bool,
        records: Vec<RecordHookTrace>,
    ) -> Vec<HookExecutionTrace> {
        if records.is_empty() {
            return Vec::new();
        }
        if persist && let Some(rid) = run_id {
            match self.store.record_hook_traces(&records).await {
                Ok(persisted) => return persisted,
                Err(err) => {
                    warn!(
                        project = %project_slug,
                        run_id = %rid,
                        error = %err,
                        "failed to persist context hook traces; failing open with ephemeral traces"
                    );
                }
            }
        }
        let created_at = self.clock_rfc3339();
        records
            .into_iter()
            .map(|rec| materialize_ephemeral_trace(rec, &created_at))
            .collect()
    }
}

struct TraceScope<'a> {
    project_slug: &'a str,
    run_id: &'a str,
    hook_id: String,
    phase: HookPhase,
}

impl TraceScope<'_> {
    fn into_record(
        self,
        status: HookRunStatus,
        duration_ms: u64,
        cache_hit: bool,
        items: Vec<HookTraceItem>,
        note: Option<String>,
    ) -> RecordHookTrace {
        RecordHookTrace {
            project_slug: self.project_slug.to_string(),
            run_id: self.run_id.to_string(),
            hook_id: self.hook_id,
            phase: self.phase,
            status,
            duration_ms,
            cache_hit,
            chars_injected: 0,
            items,
            note,
        }
    }
}

async fn execute_pre_turn_hook(
    hook: Arc<dyn ContextHook>,
    hook_id: String,
    setting: ProjectHookSetting,
    ctx: &PreTurnContext,
    project_slug: &str,
    trace_run_id: &str,
) -> PreTurnHookOutcome {
    let sort_priority = setting
        .priority_override
        .unwrap_or_else(|| hook.default_priority());
    let scope = TraceScope {
        project_slug,
        run_id: trace_run_id,
        hook_id: hook_id.clone(),
        phase: HookPhase::PreTurn,
    };

    if !setting.enabled {
        return PreTurnHookOutcome {
            sort_priority,
            hook_id,
            injection: None,
            trace: scope.into_record(HookRunStatus::Disabled, 0, false, Vec::new(), None),
        };
    }

    let timeout = effective_timeout(hook.as_ref(), &setting);
    let started = Instant::now();
    let outcome = tokio::time::timeout(timeout, hook.pre_turn(ctx)).await;
    let duration_ms = elapsed_millis(&started);

    match outcome {
        Err(_) => {
            warn!(
                project = %project_slug,
                hook_id = %hook_id,
                timeout_ms = timeout.as_millis(),
                "pre_turn context hook timed out; failing open"
            );
            PreTurnHookOutcome {
                sort_priority,
                hook_id,
                injection: None,
                trace: scope.into_record(
                    HookRunStatus::TimedOut,
                    duration_ms,
                    false,
                    Vec::new(),
                    Some(TIMEOUT_NOTE.to_string()),
                ),
            }
        }
        Ok(Err(err)) => {
            let safe_err = redact_secrets(&err.to_string());
            warn!(
                project = %project_slug,
                hook_id = %hook_id,
                error = %safe_err,
                "pre_turn context hook failed; failing open"
            );
            PreTurnHookOutcome {
                sort_priority,
                hook_id,
                injection: None,
                trace: scope.into_record(
                    HookRunStatus::Error,
                    duration_ms,
                    false,
                    Vec::new(),
                    Some(safe_err),
                ),
            }
        }
        Ok(Ok(None)) => PreTurnHookOutcome {
            sort_priority,
            hook_id,
            injection: None,
            trace: scope.into_record(HookRunStatus::Skipped, duration_ms, false, Vec::new(), None),
        },
        Ok(Ok(Some(mut inj))) => {
            inj.hook_id.clone_from(&hook_id);
            if let Some(priority_override) = setting.priority_override {
                inj.priority = priority_override;
            }
            if let Some(budget_override) = setting.char_budget_override {
                inj.char_budget = budget_override;
            }
            inj.char_budget = inj.char_budget.min(MAX_HOOK_CHAR_BUDGET);

            let effective_priority = inj.priority;
            let cache_hit = inj.cache_hit;
            let items = sanitize_items(&inj.trace_items);
            PreTurnHookOutcome {
                sort_priority: effective_priority,
                hook_id,
                injection: Some(inj),
                trace: scope.into_record(HookRunStatus::Ok, duration_ms, cache_hit, items, None),
            }
        }
    }
}

async fn execute_post_turn_hook(
    hook: Arc<dyn ContextHook>,
    hook_id: String,
    setting: ProjectHookSetting,
    ctx: &PostTurnContext,
    project_slug: &str,
    trace_run_id: &str,
) -> PostTurnHookOutcome {
    let sort_priority = setting
        .priority_override
        .unwrap_or_else(|| hook.default_priority());
    let scope = TraceScope {
        project_slug,
        run_id: trace_run_id,
        hook_id: hook_id.clone(),
        phase: HookPhase::PostTurn,
    };

    if !setting.enabled {
        return PostTurnHookOutcome {
            sort_priority,
            hook_id,
            report: None,
            trace: scope.into_record(HookRunStatus::Disabled, 0, false, Vec::new(), None),
        };
    }

    let timeout = effective_timeout(hook.as_ref(), &setting);
    let started = Instant::now();
    let outcome = tokio::time::timeout(timeout, hook.post_turn(ctx)).await;
    let duration_ms = elapsed_millis(&started);

    match outcome {
        Err(_) => {
            warn!(
                project = %project_slug,
                hook_id = %hook_id,
                timeout_ms = timeout.as_millis(),
                "post_turn context hook timed out; failing open"
            );
            PostTurnHookOutcome {
                sort_priority,
                hook_id,
                report: None,
                trace: scope.into_record(
                    HookRunStatus::TimedOut,
                    duration_ms,
                    false,
                    Vec::new(),
                    Some(TIMEOUT_NOTE.to_string()),
                ),
            }
        }
        Ok(Err(err)) => {
            let safe_err = redact_secrets(&err.to_string());
            warn!(
                project = %project_slug,
                hook_id = %hook_id,
                error = %safe_err,
                "post_turn context hook failed; failing open"
            );
            PostTurnHookOutcome {
                sort_priority,
                hook_id,
                report: None,
                trace: scope.into_record(
                    HookRunStatus::Error,
                    duration_ms,
                    false,
                    Vec::new(),
                    Some(safe_err),
                ),
            }
        }
        Ok(Ok(mut report)) => {
            report.hook_id.clone_from(&hook_id);
            let joined_notes: Vec<String> = report
                .notes
                .iter()
                .map(|n| redact_secrets(n.trim()))
                .filter(|n| !n.is_empty())
                .collect();
            let note = (!joined_notes.is_empty()).then(|| joined_notes.join("; "));
            PostTurnHookOutcome {
                sort_priority,
                hook_id,
                report: Some(report),
                trace: scope.into_record(HookRunStatus::Ok, duration_ms, false, Vec::new(), note),
            }
        }
    }
}

fn descriptor_for_hook(
    hook: &dyn ContextHook,
    hook_id: &str,
    setting: ProjectHookSetting,
) -> ProjectHookDescriptor {
    ProjectHookDescriptor {
        hook_id: hook_id.to_string(),
        display_name: hook.display_name().to_string(),
        description: hook.description().to_string(),
        phases: hook.phases().to_vec(),
        default_priority: hook.default_priority(),
        default_timeout_ms: u64::try_from(hook.default_timeout().as_millis()).unwrap_or(u64::MAX),
        default_char_budget: hook.default_char_budget(),
        setting,
    }
}

fn effective_timeout(hook: &dyn ContextHook, setting: &ProjectHookSetting) -> Duration {
    let ms = setting.timeout_ms_override.unwrap_or_else(|| {
        u64::try_from(hook.default_timeout().as_millis()).unwrap_or(DEFAULT_HOOK_TIMEOUT_MS)
    });
    Duration::from_millis(ms.max(1))
}

fn elapsed_millis(started: &Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn normalize_project_slug(raw: &str) -> BridgeResult<String> {
    if raw.chars().any(char::is_control) {
        return Err(BridgeError::InvalidInput(
            "project_slug must not contain control characters".to_string(),
        ));
    }
    let clean = raw.trim().to_ascii_lowercase();
    if clean.is_empty() {
        return Err(BridgeError::InvalidInput(
            "project_slug must not be empty".to_string(),
        ));
    }
    Ok(clean)
}

fn clean_opt(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn sanitize_items(items: &[HookTraceItem]) -> Vec<HookTraceItem> {
    items
        .iter()
        .take(MAX_HOOK_TRACE_ITEMS)
        .map(|item| HookTraceItem {
            item_id: redact_secrets(item.item_id.trim()),
            title: redact_secrets(item.title.trim()),
            kind: redact_secrets(item.kind.trim()),
            score: item.score.filter(|s| s.is_finite()),
            reason: redact_secrets(item.reason.trim()),
        })
        .collect()
}

fn materialize_ephemeral_trace(rec: RecordHookTrace, created_at: &str) -> HookExecutionTrace {
    HookExecutionTrace {
        id: Uuid::new_v4().to_string(),
        project_slug: rec.project_slug,
        run_id: rec.run_id,
        hook_id: rec.hook_id,
        phase: rec.phase,
        status: rec.status,
        duration_ms: rec.duration_ms,
        cache_hit: rec.cache_hit,
        chars_injected: rec.chars_injected,
        items: sanitize_items(&rec.items),
        note: rec
            .note
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(redact_secrets),
        created_at: created_at.to_string(),
    }
}

fn render_block(injection: &ContextInjection) -> String {
    let body = injection.content.trim();
    if body.is_empty() {
        return String::new();
    }
    let tag = injection.section_tag.trim();
    if tag.is_empty() {
        return body.to_string();
    }
    let header = format!("[{tag}]");
    if body.starts_with(&header) {
        body.to_string()
    } else {
        format!("{header}\n{body}")
    }
}

fn truncate_len_utf8(text: &str, max_chars: usize) -> usize {
    let len = text.chars().count();
    if len <= max_chars {
        return len;
    }
    if max_chars == 0 {
        return 0;
    }
    let marker_chars = TRUNCATION_MARKER.chars().count();
    if max_chars > marker_chars + 16 {
        let keep = max_chars - marker_chars;
        let mut prefix: String = text.chars().take(keep).collect();
        while prefix.ends_with('\n') && prefix.len() > 1 {
            prefix.pop();
        }
        return prefix.chars().count() + marker_chars;
    }
    max_chars
}

/// Computes each ordered injection's exact Unicode character contribution after applying both its
/// per-hook `char_budget` and the shared `total_budget`, mirroring `format_context_injections`.
fn contributed_chars_by_hook(
    ordered: &[ContextInjection],
    total_budget: usize,
) -> BTreeMap<String, usize> {
    let cap = total_budget.min(MAX_TOTAL_CONTEXT_CHAR_BUDGET);
    let mut used = 0_usize;
    let mut any_emitted = false;
    let mut out = BTreeMap::new();

    for injection in ordered {
        let raw = render_block(injection);
        if raw.is_empty() {
            continue;
        }
        let hook_budget = injection.char_budget.min(MAX_HOOK_CHAR_BUDGET);
        let block_chars = truncate_len_utf8(&raw, hook_budget);
        if block_chars == 0 {
            continue;
        }
        let sep_chars = if any_emitted { 2 } else { 0 };
        let remaining = cap.saturating_sub(used);
        if remaining <= sep_chars {
            break;
        }
        let avail = remaining - sep_chars;
        let contributed = if block_chars <= avail {
            block_chars
        } else {
            truncate_len_utf8(&raw, avail)
        };
        if contributed > 0 {
            used += sep_chars + contributed;
            any_emitted = true;
            *out.entry(injection.hook_id.clone()).or_insert(0) += contributed;
        }
        if block_chars > avail {
            break;
        }
    }
    out
}
