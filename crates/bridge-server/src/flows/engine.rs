//! Modular Flow State-Machine Engine, [`DryRunInterceptor`], Approval Gate pause/resume,
//! and [`ReplayEngine`] ("Replay from Step N" / "Fork with Edited Input").

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use bridge_core::{
    AgentRole, AppendFlowStepEventInput, ApprovalKind, ApprovalOptionInput, ApprovalOptionSpec,
    ApprovalState, BlockLayer, BlockRuntime, BridgeError, BridgeResult, BudgetExceededAction,
    CreateApproval, CreateFlowRunInput, CrystallizeResult, CrystallizeVerifyCase, DecideApproval,
    DraftBlockEntry, DryRunMode, FlowBlockDefinition, FlowErrorInfo, FlowEvalEnv,
    FlowFixtureCaseResult, FlowFixtureSuiteResult, FlowLastTriggerEvent, FlowRegistry,
    FlowRunState, FlowRunWithEvents, FlowSpec, FlowStepEvent, FlowStepNode, FlowTriggerState,
    MAX_STEPS_EXECUTED_LIMIT, MessageSource, MutationPlanItem, SYSTEM_AUTHOR_ID, SideEffects,
    StepState, UpdateFlowRunInput, UpsertFlowBlockInput, compare_sample_output,
    compute_crystallize_match_rate, eval_condition, eval_expression,
    extract_crystallized_previous_markdown, find_step, fixture_outcome_matches, now_rfc3339,
    parse_block_markdown, redact_json_value, redact_secrets, resolve_template_string,
    resolve_template_value, synthesize_crystallized_block_markdown_with_runs,
};
use futures_util::future::join_all;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::flows::executor::{
    ActionContext, ActionExecutorRegistry, ActionOutcome, StepTraceEntry, synthesize_typed_output,
};
use crate::state::AppState;

/// Options controlling one Flow execution invocation.
#[derive(Debug, Clone, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct RunOptions {
    /// Initiating user/agent/system handle.
    pub actor_id: String,
    /// When `true`, intercepts all writes via the Dry-Run interceptor and records a Mutation Plan.
    pub dry_run: bool,
    /// Typed trigger payload exposed at `{{trigger.*}}`.
    pub inputs: Value,
    /// When `true`, resolves and replays the most recent real historical trigger event for this Flow.
    pub use_last_real_event: bool,
    /// Optional explicit historical `FlowRun` ID whose trigger payload should be replayed.
    pub replay_trigger_from_run_id: Option<String>,
    /// When `true` on a manual live run, bypasses daily run/cost budget limits.
    pub override_budget: bool,
    /// `true` when initiated by an automated trigger (event, cron, or webhook) where cooldowns apply.
    pub automated: bool,
    /// Optional explicit trigger deduplication key.
    pub trigger_event_id: Option<String>,
    /// Optional per-step mock outputs used during Dry Run.
    pub mock_overrides: BTreeMap<String, Value>,
    /// Whether `agentic`/`hybrid` read-only blocks execute or return `mock_output` in Dry Run.
    pub run_agentic_in_dry_run: bool,
    /// Optional parent run ID (for replays or subflows).
    pub parent_run_id: Option<String>,
    /// Optional step ID where this run was forked from.
    pub forked_from_step_id: Option<String>,
    /// Current nested `logic.call_flow` recursion depth (`0` for root runs).
    pub subflow_depth: u32,
}

/// Options controlling one Flow Draft Dry-Run invocation.
#[derive(Debug, Clone, Default)]
pub struct DryRunDraftOptions {
    /// Trigger inputs exposed at `{{trigger.*}}`.
    pub inputs: Value,
    /// Whether `agentic`/`hybrid` read-only blocks execute or return `mock_output` in Dry Run.
    pub run_agentic_in_dry_run: bool,
    /// When `true`, replays the most recent real historical trigger event matching the draft.
    pub use_last_real_event: bool,
    /// Optional explicit historical `FlowRun` ID whose trigger payload should be replayed.
    pub replay_trigger_from_run_id: Option<String>,
}

/// Options controlling one-tap block Crystallization.
#[derive(Debug, Clone, Default)]
pub struct CrystallizeBlockOptions {
    /// Optional deterministic handler URI (defaults to `builtin://flows/crystallized/template`).
    pub handler: Option<String>,
    /// Optional explicit deterministic YAML+Markdown definition override.
    pub markdown: Option<String>,
    /// When `true`, verifies samples without persisting the promoted deterministic block.
    pub dry_run_only: bool,
    /// When `true`, promotes even when `match_rate < 1.0` or zero historical samples exist.
    pub force: bool,
}

/// Outcome of an automated trigger fire after daily budget and cooldown evaluation.
#[derive(Debug)]
pub enum AutomatedRunOutcome {
    /// Executed (or recorded a budget-exceeded `Pause`/`Fail` run).
    Executed(Box<FlowRunWithEvents>),
    /// Cleanly skipped because a cooldown window or `on_budget_exceeded: skip` limit was active.
    Skipped(String),
}

/// Core Flow execution, Dry Run interception, Approval Gate, and Replay engine.
#[derive(Debug, Clone, Default)]
pub struct FlowEngine {
    executors: ActionExecutorRegistry,
}

impl FlowEngine {
    /// Creates a new [`FlowEngine`] with all built-in [`crate::flows::ActionExecutor`]s.
    #[must_use]
    pub fn new() -> Self {
        Self {
            executors: ActionExecutorRegistry::with_builtins(),
        }
    }

    /// Returns a mutable handle to the [`ActionExecutorRegistry`] for registering custom adapters.
    pub fn executors_mut(&mut self) -> &mut ActionExecutorRegistry {
        &mut self.executors
    }

    /// Loads the merged layered [`FlowRegistry`] for `(project_slug, draft_blocks)`:
    /// `Builtin < User (~/.bridge/flows) < Workspace (.bridge/flows) < ProjectDb < Draft`.
    ///
    /// # Errors
    /// Returns [`BridgeError`] if embedded built-ins or DB blocks fail to load.
    pub async fn load_registry(
        &self,
        state: &AppState,
        project_slug: &str,
        draft_blocks: &[DraftBlockEntry],
    ) -> BridgeResult<FlowRegistry> {
        let mut reg = FlowRegistry::load_embedded()?;
        if let Ok(home) = std::env::var("HOME") {
            let user_dir = std::path::PathBuf::from(home).join(".bridge").join("flows");
            if user_dir.is_dir() {
                reg.overlay_dir(&user_dir, BlockLayer::User);
            }
        }
        if let Some(repo_root) = state.dispatch_baseline.repo_path_for(project_slug) {
            let ws_dir = repo_root.join(".bridge").join("flows");
            if ws_dir.is_dir() {
                reg.overlay_dir(&ws_dir, BlockLayer::Workspace);
            }
        }
        let stored = state.store.list_flow_blocks(project_slug, None).await?;
        reg.overlay_stored_blocks(&stored);
        if !draft_blocks.is_empty() {
            reg.overlay_draft_blocks(draft_blocks);
        }
        Ok(reg)
    }

    /// Executes a published, built-in, or legacy-projected Flow by ID.
    ///
    /// # Errors
    /// Returns [`BridgeError::NotFound`] if the Flow does not exist, or execution/store errors.
    pub async fn run_flow(
        &self,
        state: &AppState,
        project_slug: &str,
        flow_id: &str,
        opts: RunOptions,
    ) -> BridgeResult<FlowRunWithEvents> {
        let record = state
            .store
            .get_flow(project_slug, flow_id)
            .await?
            .ok_or_else(|| {
                BridgeError::NotFound(format!("flow '{flow_id}' in project '{project_slug}'"))
            })?;
        self.run_spec(state, project_slug, &record.spec, &[], opts)
            .await
    }

    /// Executes a [`bridge_core::FlowDraft`] in Dry Run mode including its `draft://` custom blocks.
    ///
    /// # Errors
    /// Returns [`BridgeError::NotFound`] if `draft_id` does not exist, or [`BridgeError::InvalidInput`]
    /// if `use_last_real_event` is requested when no historical real event exists yet.
    pub async fn dry_run_draft(
        &self,
        state: &AppState,
        draft_id: &str,
        actor_id: &str,
        opts: DryRunDraftOptions,
    ) -> BridgeResult<FlowRunWithEvents> {
        let draft = state
            .store
            .get_flow_draft(draft_id)
            .await?
            .ok_or_else(|| BridgeError::NotFound(format!("flow draft '{draft_id}'")))?;
        let mut spec = draft.spec.clone();
        if spec.id.trim().is_empty() {
            spec.id.clone_from(&draft.id);
        }
        let lookup_flow_id = draft.flow_id.as_deref().unwrap_or(&spec.id);
        let (resolved_inputs, replayed_from_id) = resolve_replayed_trigger_payload(
            state,
            &draft.project_slug,
            lookup_flow_id,
            &spec.trigger.use_block,
            opts.inputs,
            opts.use_last_real_event,
            opts.replay_trigger_from_run_id.as_deref(),
        )
        .await?;
        let trigger_event_id = replayed_from_id.map_or_else(
            || Some(format!("draft-dry-run:{}:r{}", draft.id, draft.revision)),
            |rid| Some(format!("draft-last-event:{}:{rid}", draft.id)),
        );
        self.run_spec(
            state,
            &draft.project_slug,
            &spec,
            &draft.draft_blocks,
            RunOptions {
                actor_id: actor_id.to_string(),
                dry_run: true,
                inputs: resolved_inputs,
                trigger_event_id,
                run_agentic_in_dry_run: opts.run_agentic_in_dry_run,
                ..RunOptions::default()
            },
        )
        .await
    }

    /// Evaluates daily budget & cooldown guards for an automated trigger (event, cron, or webhook)
    /// and executes the Flow if permitted.
    ///
    /// # Errors
    /// Returns [`BridgeError`] only on store/execution persistence errors; `Skip` and cooldown
    /// rejections return [`AutomatedRunOutcome::Skipped`].
    pub async fn try_run_automated(
        &self,
        state: &AppState,
        project_slug: &str,
        spec: &FlowSpec,
        mut opts: RunOptions,
    ) -> BridgeResult<AutomatedRunOutcome> {
        opts.automated = true;
        opts.override_budget = false;
        opts.dry_run = false;
        if let Some(guard_outcome) =
            enforce_budget_and_cooldown(state, project_slug, spec, &opts).await?
        {
            return Ok(guard_outcome);
        }
        let detail = self
            .run_spec_unchecked(state, project_slug, spec, &[], opts)
            .await?;
        Ok(AutomatedRunOutcome::Executed(Box::new(detail)))
    }

    /// Executes an arbitrary [`FlowSpec`] with optional draft-scoped blocks. Enforces daily
    /// budgets on live runs (unless `override_budget` or `dry_run` is set) and resolves
    /// `use_last_real_event` / `replay_trigger_from_run_id` trigger payloads when requested.
    ///
    /// # Errors
    /// Returns [`BridgeError::Conflict`] when a live manual run exceeds its `skip` daily budget
    /// without `override_budget: true`, [`BridgeError::InvalidInput`] when last-event replay finds
    /// no historical real event, or store errors.
    pub async fn run_spec(
        &self,
        state: &AppState,
        project_slug: &str,
        spec: &FlowSpec,
        draft_blocks: &[DraftBlockEntry],
        mut opts: RunOptions,
    ) -> BridgeResult<FlowRunWithEvents> {
        if opts.use_last_real_event
            || opts
                .replay_trigger_from_run_id
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
        {
            let (resolved_inputs, replayed_from_id) = resolve_replayed_trigger_payload(
                state,
                project_slug,
                &spec.id,
                &spec.trigger.use_block,
                opts.inputs,
                opts.use_last_real_event,
                opts.replay_trigger_from_run_id.as_deref(),
            )
            .await?;
            opts.inputs = resolved_inputs;
            opts.use_last_real_event = false;
            opts.replay_trigger_from_run_id = None;
            if opts.trigger_event_id.is_none()
                && let Some(rid) = replayed_from_id
            {
                opts.trigger_event_id = Some(format!("last-event-replay:{rid}"));
            }
        }

        if let Some(guard_outcome) =
            enforce_budget_and_cooldown(state, project_slug, spec, &opts).await?
        {
            return match guard_outcome {
                AutomatedRunOutcome::Executed(detail) => Ok(*detail),
                AutomatedRunOutcome::Skipped(reason) => Err(BridgeError::Conflict(format!(
                    "{reason} (pass override_budget: true to run anyway)"
                ))),
            };
        }

        self.run_spec_unchecked(state, project_slug, spec, draft_blocks, opts)
            .await
    }

    async fn run_spec_unchecked(
        &self,
        state: &AppState,
        project_slug: &str,
        spec: &FlowSpec,
        draft_blocks: &[DraftBlockEntry],
        opts: RunOptions,
    ) -> BridgeResult<FlowRunWithEvents> {
        let registry = self
            .load_registry(state, project_slug, draft_blocks)
            .await?;
        let mut redacted_secret_keys = Vec::new();
        let trusted_meta = opts.inputs.get("_meta").cloned();
        let mut redacted_trigger = redact_json_value(&opts.inputs, &mut redacted_secret_keys);
        if let (Some(meta), Value::Object(map)) = (trusted_meta, &mut redacted_trigger) {
            map.insert("_meta".to_string(), meta);
        }

        let run = state
            .store
            .create_flow_run(CreateFlowRunInput {
                id: Some(format!("frun-{}", Uuid::new_v4())),
                flow_id: spec.id.clone(),
                project_slug: project_slug.to_string(),
                status: FlowRunState::Running,
                is_dry_run: opts.dry_run,
                trigger_event_id: opts.trigger_event_id.clone(),
                trigger_payload: redacted_trigger,
                parent_run_id: opts.parent_run_id.clone(),
                forked_from_step_id: opts.forked_from_step_id.clone(),
                started_by: opts.actor_id.clone(),
            })
            .await?;

        let mut env = build_initial_env(project_slug, spec, &run.id, opts.dry_run, &opts.inputs);
        let mut runner = RunContext {
            engine: self,
            state,
            registry: &registry,
            project_slug: project_slug.to_string(),
            spec,
            run_id: run.id.clone(),
            actor_id: opts.actor_id.clone(),
            is_dry_run: opts.dry_run,
            run_agentic_in_dry_run: opts.run_agentic_in_dry_run,
            mock_overrides: opts.mock_overrides,
            step_input_overrides: BTreeMap::new(),
            subflow_depth: opts.subflow_depth,
            max_steps: spec
                .limits
                .max_steps_executed
                .clamp(1, MAX_STEPS_EXECUTED_LIMIT),
            steps_executed: 0,
            total_tokens: 0,
            cost_usd: 0.0,
            mutation_plan: Vec::new(),
            started: Instant::now(),
            cursor: CursorMode::Normal,
            completed_steps: BTreeSet::new(),
        };

        let signal = runner.execute_lane(&spec.steps, &mut env).await?;
        runner.finalize_run(signal).await
    }

    /// Resolves a paused `waiting_approval` Flow run (also deciding its linked Bridge approval
    /// card if still pending) and resumes downstream execution to completion.
    ///
    /// # Errors
    /// Returns [`BridgeError::NotFound`] or [`BridgeError::Conflict`] if the run is not waiting
    /// for approval.
    #[allow(clippy::too_many_lines)]
    pub async fn resume_approved_run(
        &self,
        state: &AppState,
        run_id: &str,
        approved: bool,
        decision: Option<&str>,
        note: Option<&str>,
        actor_id: &str,
    ) -> BridgeResult<FlowRunWithEvents> {
        let detail = state
            .store
            .get_flow_run_with_events(run_id)
            .await?
            .ok_or_else(|| BridgeError::NotFound(format!("flow run '{run_id}'")))?;
        if detail.run.status != FlowRunState::WaitingApproval {
            return Err(BridgeError::Conflict(format!(
                "flow run '{run_id}' is in status '{}', not 'waiting_approval'",
                detail.run.status
            )));
        }

        let record = state
            .store
            .get_flow(&detail.run.project_slug, &detail.run.flow_id)
            .await?
            .ok_or_else(|| {
                BridgeError::NotFound(format!(
                    "flow '{}' in project '{}'",
                    detail.run.flow_id, detail.run.project_slug
                ))
            })?;

        let trigger_state = state
            .store
            .get_flow_trigger_state(&detail.run.flow_id, &format!("approval:{run_id}"))
            .await?;
        let gate_step_id = trigger_state
            .as_ref()
            .and_then(|ts| ts.cursor.get("step_id").and_then(Value::as_str))
            .map(ToString::to_string)
            .or_else(|| {
                detail
                    .events
                    .iter()
                    .rev()
                    .find(|e| e.state == StepState::WaitingApproval)
                    .map(|e| e.step_id.clone())
            })
            .ok_or_else(|| {
                BridgeError::Conflict(format!(
                    "flow run '{run_id}' has no recorded waiting_approval step"
                ))
            })?;
        let on_reject = trigger_state
            .as_ref()
            .and_then(|ts| ts.cursor.get("on_reject").and_then(Value::as_str))
            .unwrap_or("fail")
            .to_string();

        // Decide the underlying Bridge ApprovalRequest if it is still pending.
        let mut decided_label = decision
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let approval_id = detail.run.approval_id.clone().or_else(|| {
            trigger_state
                .as_ref()
                .and_then(|ts| ts.cursor.get("approval_id").and_then(Value::as_str))
                .map(ToString::to_string)
        });

        if let Some(ref aid) = approval_id
            && let Ok(Some(card)) = state.store.get_approval(aid).await
            && card.state == ApprovalState::Pending
        {
            let chosen = decided_label.clone().unwrap_or_else(|| {
                card.option_specs
                    .iter()
                    .find(|o| o.approves == approved)
                    .map_or_else(
                        || {
                            if approved {
                                "Approve".to_string()
                            } else {
                                "Reject".to_string()
                            }
                        },
                        |o| o.label.clone(),
                    )
            });
            decided_label = Some(chosen.clone());
            let _ = state
                .store
                .decide_approval(DecideApproval {
                    approval_id: aid.clone(),
                    decision: chosen,
                    selected_options: Vec::new(),
                    other_text: None,
                    allowed_command: None,
                    note: note.map(ToString::to_string),
                    decided_by: actor_id.to_string(),
                    decided_by_role: Some(AgentRole::Admin),
                    source: MessageSource::Web,
                })
                .await;
        }

        let decision_str = decided_label.unwrap_or_else(|| {
            if approved {
                "Approve".to_string()
            } else {
                "Reject".to_string()
            }
        });
        let approval_result = json!({
            "approval_id": approval_id,
            "kind": "approval",
            "state": if approved { "approved" } else { "rejected" },
            "approved": approved,
            "decision": decision_str,
            "decision_note": note,
            "decided_by": actor_id,
            "decided_at": now_rfc3339(),
        });

        let should_continue = approved || on_reject.eq_ignore_ascii_case("continue");
        if !should_continue {
            let err_info = FlowErrorInfo {
                code: "approval_rejected".to_string(),
                message: format!(
                    "Approval gate '{}' rejected by {} ({})",
                    gate_step_id,
                    actor_id,
                    note.unwrap_or(&decision_str)
                ),
                step_id: Some(gate_step_id.clone()),
                retryable: false,
                details: Some(approval_result.clone()),
            };
            state
                .store
                .append_flow_step_event(AppendFlowStepEventInput {
                    run_id: run_id.to_string(),
                    seq: None,
                    step_id: gate_step_id.clone(),
                    block_id: "logic.approval_gate".to_string(),
                    state: StepState::Failed,
                    attempt: 1,
                    raw_inputs: Some(json!({})),
                    resolved_inputs: Some(json!({})),
                    output: Some(approval_result),
                    trace: Some(json!([StepTraceEntry::error(
                        "logic",
                        format!("Approval gate rejected by @{actor_id}"),
                        note.map(ToString::to_string),
                    )])),
                    error: Some(err_info.clone()),
                    redacted_secrets: Vec::new(),
                    duration_ms: Some(0),
                    tokens_used: 0,
                    cost_usd: 0.0,
                    child_run_id: None,
                })
                .await?;
            state
                .store
                .update_flow_run(
                    run_id,
                    UpdateFlowRunInput {
                        status: Some(FlowRunState::Failed),
                        finished_at: Some(now_rfc3339()),
                        failed_step_id: Some(Some(gate_step_id)),
                        error: Some(Some(err_info)),
                        ..UpdateFlowRunInput::default()
                    },
                )
                .await?;
            return state
                .store
                .get_flow_run_with_events(run_id)
                .await?
                .ok_or_else(|| BridgeError::NotFound(format!("flow run '{run_id}'")));
        }

        // Record step resumed / succeeded and rehydrate upstream environment.
        state
            .store
            .append_flow_step_event(AppendFlowStepEventInput {
                run_id: run_id.to_string(),
                seq: None,
                step_id: gate_step_id.clone(),
                block_id: "logic.approval_gate".to_string(),
                state: StepState::Succeeded,
                attempt: 1,
                raw_inputs: Some(json!({})),
                resolved_inputs: Some(json!({})),
                output: Some(approval_result.clone()),
                trace: Some(json!([StepTraceEntry::info(
                    "logic",
                    format!("Approval gate resolved ({decision_str}) by @{actor_id}; resuming run"),
                    note.map(ToString::to_string),
                )])),
                error: None,
                redacted_secrets: Vec::new(),
                duration_ms: Some(0),
                tokens_used: 0,
                cost_usd: 0.0,
                child_run_id: None,
            })
            .await?;

        state
            .store
            .update_flow_run(
                run_id,
                UpdateFlowRunInput {
                    status: Some(FlowRunState::Running),
                    ..UpdateFlowRunInput::default()
                },
            )
            .await?;

        let registry = self
            .load_registry(state, &detail.run.project_slug, &[])
            .await?;
        let mut env = build_initial_env(
            &detail.run.project_slug,
            &record.spec,
            run_id,
            detail.run.is_dry_run,
            &detail.run.trigger_payload,
        );
        let mut completed_steps = BTreeSet::new();
        rehydrate_env_from_events(&detail.events, None, &mut env, &mut completed_steps);
        env.step_outputs
            .insert(gate_step_id.clone(), approval_result);
        completed_steps.insert(gate_step_id.clone());

        let mut runner = RunContext {
            engine: self,
            state,
            registry: &registry,
            project_slug: detail.run.project_slug.clone(),
            spec: &record.spec,
            run_id: run_id.to_string(),
            actor_id: actor_id.to_string(),
            is_dry_run: detail.run.is_dry_run,
            run_agentic_in_dry_run: false,
            mock_overrides: BTreeMap::new(),
            step_input_overrides: BTreeMap::new(),
            subflow_depth: 0,
            max_steps: record
                .spec
                .limits
                .max_steps_executed
                .clamp(1, MAX_STEPS_EXECUTED_LIMIT),
            steps_executed: detail.events.len(),
            total_tokens: detail.run.total_tokens,
            cost_usd: detail.run.cost_usd,
            mutation_plan: detail.run.mutation_plan.clone(),
            started: Instant::now(),
            cursor: CursorMode::ResumeAfter(gate_step_id),
            completed_steps,
        };

        let signal = runner.execute_lane(&record.spec.steps, &mut env).await?;
        runner.finalize_run(signal).await
    }

    /// Creates a new child [`FlowRun`] copying completed upstream step outputs from `run_id`,
    /// applying optional `input_overrides` to `from_step_id`, and re-executing from `from_step_id`
    /// forward!
    ///
    /// # Errors
    /// Returns [`BridgeError::NotFound`] if `run_id`, its Flow, or `from_step_id` does not exist.
    #[allow(clippy::too_many_lines)]
    pub async fn replay_from_step(
        &self,
        state: &AppState,
        run_id: &str,
        from_step_id: &str,
        input_overrides: Option<Value>,
        dry_run: bool,
        actor_id: &str,
    ) -> BridgeResult<FlowRunWithEvents> {
        let original = state
            .store
            .get_flow_run_with_events(run_id)
            .await?
            .ok_or_else(|| BridgeError::NotFound(format!("flow run '{run_id}'")))?;
        let record = state
            .store
            .get_flow(&original.run.project_slug, &original.run.flow_id)
            .await?
            .ok_or_else(|| {
                BridgeError::NotFound(format!(
                    "flow '{}' in project '{}'",
                    original.run.flow_id, original.run.project_slug
                ))
            })?;

        let target_step = from_step_id.trim();
        if find_step(&record.spec.steps, target_step).is_none() {
            return Err(BridgeError::NotFound(format!(
                "step '{target_step}' not found in flow '{}'",
                record.spec.id
            )));
        }

        // Refuse live replays that would hydrate simulated/dry-run upstream step outputs
        // (bypassing live executors such as AgentPromptExecutor).
        let mut upstream_events = original
            .events
            .iter()
            .take_while(|ev| ev.step_id != target_step);
        let has_upstream_to_copy = upstream_events
            .clone()
            .any(|ev| matches!(ev.state, StepState::Succeeded | StepState::Simulated));
        let has_simulated_upstream = upstream_events.any(|ev| ev.state == StepState::Simulated);
        if !dry_run && ((original.run.is_dry_run && has_upstream_to_copy) || has_simulated_upstream)
        {
            return Err(BridgeError::InvalidInput(format!(
                "cannot replay dry run '{}' live from step '{target_step}' because upstream steps were simulated; run the flow live from the beginning or replay with dry_run: true",
                original.run.id
            )));
        }

        let registry = self
            .load_registry(state, &original.run.project_slug, &[])
            .await?;

        let child_run = state
            .store
            .create_flow_run(CreateFlowRunInput {
                id: Some(format!("frun-{}", Uuid::new_v4())),
                flow_id: record.spec.id.clone(),
                project_slug: original.run.project_slug.clone(),
                status: FlowRunState::Running,
                is_dry_run: dry_run,
                trigger_event_id: Some(format!("replay:{}:{target_step}", original.run.id)),
                trigger_payload: original.run.trigger_payload.clone(),
                parent_run_id: Some(original.run.id.clone()),
                forked_from_step_id: Some(target_step.to_string()),
                started_by: actor_id.to_string(),
            })
            .await?;

        let mut env = build_initial_env(
            &original.run.project_slug,
            &record.spec,
            &child_run.id,
            dry_run,
            &original.run.trigger_payload,
        );
        let mut completed_steps = BTreeSet::new();

        // Copy upstream completed step events before `target_step` onto the child run so
        // downstream Magic Variables and Replay Stepper time-travel have full upstream state.
        for ev in &original.events {
            if ev.step_id == target_step {
                break;
            }
            if matches!(ev.state, StepState::Succeeded | StepState::Simulated) {
                if let Some(ref out) = ev.output {
                    env.step_outputs.insert(ev.step_id.clone(), out.clone());
                    if ev.block_id == "logic.set_var"
                        && let Some(name) = out.get("name").and_then(Value::as_str)
                        && let Some(val) = out.get("value")
                    {
                        env.vars.insert(name.to_string(), val.clone());
                    }
                }
                completed_steps.insert(ev.step_id.clone());
                state
                    .store
                    .append_flow_step_event(AppendFlowStepEventInput {
                        run_id: child_run.id.clone(),
                        seq: None,
                        step_id: ev.step_id.clone(),
                        block_id: ev.block_id.clone(),
                        state: ev.state,
                        attempt: ev.attempt,
                        raw_inputs: ev.raw_inputs.clone().or_else(|| Some(json!({}))),
                        resolved_inputs: ev.resolved_inputs.clone().or_else(|| Some(json!({}))),
                        output: ev.output.clone(),
                        trace: Some(json!([StepTraceEntry::info(
                            "replay",
                            format!(
                                "Hydrated upstream output from parent run '{}'",
                                original.run.id
                            ),
                            None,
                        )])),
                        error: None,
                        redacted_secrets: ev.redacted_secrets.clone(),
                        duration_ms: Some(0),
                        tokens_used: 0,
                        cost_usd: 0.0,
                        child_run_id: ev.child_run_id.clone(),
                    })
                    .await?;
            }
        }

        let mut step_input_overrides = BTreeMap::new();
        if let Some(Value::Object(map)) = input_overrides {
            let overrides: BTreeMap<String, Value> = map.into_iter().collect();
            step_input_overrides.insert(target_step.to_string(), overrides);
        }

        let mut runner = RunContext {
            engine: self,
            state,
            registry: &registry,
            project_slug: original.run.project_slug.clone(),
            spec: &record.spec,
            run_id: child_run.id.clone(),
            actor_id: actor_id.to_string(),
            is_dry_run: dry_run,
            run_agentic_in_dry_run: false,
            mock_overrides: BTreeMap::new(),
            step_input_overrides,
            subflow_depth: 0,
            max_steps: record
                .spec
                .limits
                .max_steps_executed
                .clamp(1, MAX_STEPS_EXECUTED_LIMIT),
            steps_executed: 0,
            total_tokens: 0,
            cost_usd: 0.0,
            mutation_plan: Vec::new(),
            started: Instant::now(),
            cursor: CursorMode::StartAt(target_step.to_string()),
            completed_steps,
        };

        let signal = runner.execute_lane(&record.spec.steps, &mut env).await?;
        runner.finalize_run(signal).await
    }

    /// Validates and dry-run tests a single Trigger or Action block (from `block_id` or inline
    /// YAML+Markdown `markdown`) against sample inputs.
    ///
    /// # Errors
    /// Returns [`BridgeError`] only for internal failures; parse/validation issues return
    /// `{ valid: false, diagnostics, errors }` cleanly for interactive UI feedback.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub async fn test_block(
        &self,
        state: &AppState,
        project_slug: &str,
        block_id: Option<&str>,
        markdown: Option<&str>,
        inputs: Value,
        dry_run: bool,
        actor_id: &str,
    ) -> BridgeResult<Value> {
        let block = if let Some(md) = markdown.map(str::trim).filter(|s| !s.is_empty()) {
            match parse_block_markdown(md) {
                Ok(def) => def,
                Err(err) => {
                    let msg = err.to_string();
                    return Ok(json!({
                        "valid": false,
                        "block": null,
                        "errors": [msg],
                        "diagnostics": [{ "severity": "error", "message": msg }],
                        "warnings": [],
                        "error": msg,
                    }));
                }
            }
        } else if let Some(bid) = block_id.map(str::trim).filter(|s| !s.is_empty()) {
            let reg = self.load_registry(state, project_slug, &[]).await?;
            if let Some(def) = reg.get_block(bid).cloned() {
                def
            } else {
                let msg = format!("unknown flow block '{bid}'");
                return Ok(json!({
                    "valid": false,
                    "block": null,
                    "errors": [msg],
                    "diagnostics": [{ "severity": "error", "message": msg }],
                    "warnings": [],
                    "error": msg,
                }));
            }
        } else {
            return Err(BridgeError::InvalidInput(
                "either 'block_id' or 'markdown' is required".to_string(),
            ));
        };

        let mut diagnostics = Vec::new();
        let mut warnings = Vec::new();
        if block.runtime == BlockRuntime::Agentic
            && block.sections.execution_prompt.trim().is_empty()
        {
            warnings.push(
                "Agentic block has no '## Execution Prompt' section; using description."
                    .to_string(),
            );
        }
        if block.runtime == BlockRuntime::Deterministic && block.handler.is_none() {
            diagnostics.push(json!({
                "severity": "error",
                "message": "Deterministic block must declare a non-null 'handler' URI."
            }));
        }

        let mut resolved_inputs: BTreeMap<String, Value> = BTreeMap::new();
        for (port_key, port_spec) in &block.inputs {
            if let Some(val) = inputs.get(port_key) {
                resolved_inputs.insert(port_key.clone(), val.clone());
            } else if let Some(ref def_val) = port_spec.default {
                resolved_inputs.insert(port_key.clone(), def_val.clone());
            }
        }
        if let Some(obj) = inputs.as_object() {
            for (k, v) in obj {
                resolved_inputs
                    .entry(k.clone())
                    .or_insert_with(|| v.clone());
            }
        }

        let mut env = FlowEvalEnv::default();
        env.inputs.clone_from(&resolved_inputs);
        env.flow.insert(
            "project_slug".to_string(),
            Value::String(project_slug.to_string()),
        );
        env.flow.insert("dry_run".to_string(), Value::Bool(dry_run));

        let mut mutation_plan = Vec::new();
        let (output, trace, exec_error) = if dry_run
            && (!block.side_effects.is_readonly_safe()
                || matches!(
                    block.dry_run.mode,
                    DryRunMode::Simulate | DryRunMode::MockOutput | DryRunMode::PlanOnly
                )) {
            let (out, plan_item, summary) =
                intercept_dry_run_step("block_test", &block, &resolved_inputs, &env, None);
            if let Some(item) = plan_item {
                mutation_plan.push(item);
            }
            (
                Some(out),
                vec![StepTraceEntry::info(
                    "dry_run",
                    format!("Simulated '{}' ({})", block.id, block.dry_run.mode),
                    Some(summary),
                )],
                None,
            )
        } else {
            let ctx = ActionContext {
                state,
                project_slug,
                flow_id: "block-test",
                run_id: "frun-block-test",
                step_id: "block_test",
                actor_id,
                block: &block,
                resolved_inputs: &resolved_inputs,
                raw_inputs: &resolved_inputs,
                env: &env,
                is_dry_run: dry_run,
            };
            match self.executors.execute(&ctx).await {
                Ok(outcome) => (Some(outcome.output), outcome.trace, None),
                Err(err) => (
                    None,
                    vec![StepTraceEntry::error("error", err.message.clone(), None)],
                    Some(err.message),
                ),
            }
        };

        let errors: Vec<String> = diagnostics
            .iter()
            .filter_map(|d| {
                d.get("message")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
            })
            .chain(exec_error.clone())
            .collect();
        let valid = errors.is_empty();
        let dry_run_preview = render_dry_run_summary(&block, &env);

        Ok(json!({
            "valid": valid,
            "block": block,
            "errors": errors,
            "diagnostics": diagnostics,
            "warnings": warnings,
            "output": output,
            "dry_run_preview": dry_run_preview,
            "mutation_plan": mutation_plan,
            "trace": trace,
            "error": exec_error,
        }))
    }

    /// Verifies and optionally promotes a deterministic crystallized version of `block_id` against
    /// its recent historical [`bridge_core::BlockExecutionSample`] executions.
    ///
    /// # Errors
    /// Returns [`BridgeError::NotFound`] if `block_id` does not exist, [`BridgeError::Forbidden`]
    /// if the block is sealed, or validation/store errors.
    #[allow(clippy::too_many_lines)]
    pub async fn crystallize_block(
        &self,
        state: &AppState,
        project_slug: &str,
        block_id: &str,
        actor_id: &str,
        opts: CrystallizeBlockOptions,
    ) -> BridgeResult<CrystallizeResult> {
        let clean_id = block_id.trim();
        let reg = self.load_registry(state, project_slug, &[]).await?;
        let original = reg
            .get_block(clean_id)
            .cloned()
            .ok_or_else(|| BridgeError::NotFound(format!("flow block '{clean_id}'")))?;
        if original.sealed {
            return Err(BridgeError::Forbidden);
        }

        let samples = state
            .store
            .list_block_execution_samples(project_slug, clean_id, 20)
            .await?;
        let golden_run_ids: Vec<String> = samples.iter().map(|s| s.run_id.clone()).collect();
        let previous_markdown = if original.markdown.trim().is_empty() {
            bridge_core::render_block_markdown(&original)?
        } else {
            original.markdown.clone()
        };

        let candidate_markdown = if let Some(md) = opts
            .markdown
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let mut parsed = parse_block_markdown(md)?;
            if parsed.id != clean_id {
                return Err(BridgeError::InvalidInput(format!(
                    "crystallize markdown id '{}' does not match target block '{clean_id}'",
                    parsed.id
                )));
            }
            if parsed.crystallized_from.is_none() {
                parsed.crystallized_from = Some(bridge_core::CrystallizedProvenance {
                    id: original.id.clone(),
                    version: original.version.clone(),
                    promoted_at: now_rfc3339(),
                    golden_run_ids: golden_run_ids.clone(),
                });
            }
            if extract_crystallized_previous_markdown(md).is_none() {
                let backup_json = serde_json::to_string(&json!({ "markdown": previous_markdown }))
                    .map_err(|e| BridgeError::InvalidInput(format!("encode backup: {e}")))?;
                let safe_backup = backup_json.replace("-->", r"--\u003e");
                format!(
                    "{md}\n\n{}{safe_backup}{}\n",
                    bridge_core::CRYSTALLIZED_BACKUP_MARKER_PREFIX,
                    bridge_core::CRYSTALLIZED_BACKUP_MARKER_SUFFIX
                )
            } else {
                md.to_string()
            }
        } else {
            let handler = opts
                .handler
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("builtin://flows/crystallized/template");
            let mut template_base = original.clone();
            template_base.markdown.clone_from(&previous_markdown);
            if handler.starts_with("builtin://flows/crystallized/")
                && template_base.dry_run.mock_output.is_none()
                && let Some(first_sample) = samples.first()
            {
                template_base.dry_run.mock_output = Some(first_sample.output.clone());
            }
            synthesize_crystallized_block_markdown_with_runs(
                &template_base,
                handler,
                samples.len(),
                &golden_run_ids,
            )?
        };

        let mut candidate_block = parse_block_markdown(&candidate_markdown)?;
        candidate_block.source = BlockLayer::ProjectDb;

        // Replay candidate deterministic handler against every historical golden sample safely.
        let mut verified_cases = Vec::with_capacity(samples.len());
        for sample in &samples {
            let resolved_inputs: BTreeMap<String, Value> = sample
                .resolved_inputs
                .as_object()
                .map_or_default(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect());
            let mut env = FlowEvalEnv::default();
            env.inputs.clone_from(&resolved_inputs);
            env.flow.insert(
                "project_slug".to_string(),
                Value::String(project_slug.to_string()),
            );
            env.flow.insert("dry_run".to_string(), Value::Bool(true));

            let actual_output = if candidate_block.side_effects.is_readonly_safe() {
                let ctx = ActionContext {
                    state,
                    project_slug,
                    flow_id: "crystallize-verify",
                    run_id: "frun-block-test-crystallize",
                    step_id: &sample.step_id,
                    actor_id,
                    block: &candidate_block,
                    resolved_inputs: &resolved_inputs,
                    raw_inputs: &resolved_inputs,
                    env: &env,
                    is_dry_run: true,
                };
                match self.executors.execute(&ctx).await {
                    Ok(outcome) => outcome.output,
                    Err(err) => json!({ "_error": err.code, "message": err.message }),
                }
            } else {
                let (sim_out, _, _) = intercept_dry_run_step(
                    &sample.step_id,
                    &candidate_block,
                    &resolved_inputs,
                    &env,
                    None,
                );
                sim_out
            };

            let (matched, diff_summary) = compare_sample_output(&sample.output, &actual_output);
            verified_cases.push(CrystallizeVerifyCase {
                run_id: sample.run_id.clone(),
                matched,
                expected_output: sample.output.clone(),
                actual_output,
                diff_summary,
            });
        }

        let match_rate = compute_crystallize_match_rate(&verified_cases);
        let all_matched = !verified_cases.is_empty() && verified_cases.iter().all(|c| c.matched);
        let should_promote = !opts.dry_run_only && (all_matched || opts.force);

        let final_block = if should_promote {
            let stored = state
                .store
                .upsert_flow_block(UpsertFlowBlockInput {
                    project_slug: project_slug.to_string(),
                    markdown: candidate_markdown,
                    definition: candidate_block,
                    source: Some(BlockLayer::ProjectDb),
                })
                .await?;
            stored.definition
        } else {
            candidate_block
        };

        Ok(CrystallizeResult {
            block: final_block,
            verified_cases,
            match_rate,
            promoted: should_promote,
            previous_markdown: Some(previous_markdown),
        })
    }

    /// Rolls back a crystallized deterministic block in `project_slug` to its prior agentic/hybrid
    /// YAML+Markdown definition cleanly.
    ///
    /// # Errors
    /// Returns [`BridgeError::NotFound`] if the block is missing, or [`BridgeError::InvalidInput`]
    /// if the block has no pre-crystallization backup.
    pub async fn uncrystallize_block(
        &self,
        state: &AppState,
        project_slug: &str,
        block_id: &str,
    ) -> BridgeResult<FlowBlockDefinition> {
        let clean_id = block_id.trim();
        let stored = state
            .store
            .get_flow_block(project_slug, clean_id)
            .await?
            .ok_or_else(|| {
                BridgeError::NotFound(format!(
                    "crystallized flow block '{clean_id}' in project '{project_slug}'"
                ))
            })?;

        let prev_md =
            extract_crystallized_previous_markdown(&stored.markdown).ok_or_else(|| {
                BridgeError::InvalidInput(format!(
                    "block '{clean_id}' does not contain a pre-crystallization rollback backup"
                ))
            })?;

        let embedded = FlowRegistry::load_embedded()?;
        if let Some(builtin_def) = embedded.get_block(clean_id).cloned() {
            let _ = state
                .store
                .delete_flow_block(project_slug, clean_id)
                .await?;
            return Ok(builtin_def);
        }

        let mut restored_def = parse_block_markdown(&prev_md)?;
        restored_def.source = BlockLayer::ProjectDb;
        let saved = state
            .store
            .upsert_flow_block(UpsertFlowBlockInput {
                project_slug: project_slug.to_string(),
                markdown: prev_md,
                definition: restored_def,
                source: Some(BlockLayer::ProjectDb),
            })
            .await?;
        Ok(saved.definition)
    }

    /// Batch dry-runs every pinned [`bridge_core::FlowTestFixture`] for `(project_slug, flow_id)`
    /// against either the published Flow or an active `FlowDraft`.
    ///
    /// # Errors
    /// Returns [`BridgeError`] if the Flow/Draft does not exist or execution fails.
    pub async fn run_fixtures_suite(
        &self,
        state: &AppState,
        project_slug: &str,
        flow_id: &str,
        draft_id: Option<&str>,
        actor_id: &str,
    ) -> BridgeResult<FlowFixtureSuiteResult> {
        let fixtures = state
            .store
            .list_flow_fixtures(project_slug, flow_id)
            .await?;
        let mut cases = Vec::with_capacity(fixtures.len());
        let mut passed_count = 0usize;
        let mut failed_count = 0usize;
        let mut total_duration_ms = 0u64;

        for fixture in fixtures {
            let detail = if let Some(did) = draft_id {
                self.dry_run_draft(
                    state,
                    did,
                    actor_id,
                    DryRunDraftOptions {
                        inputs: fixture.trigger_payload.clone(),
                        ..DryRunDraftOptions::default()
                    },
                )
                .await?
            } else {
                self.run_flow(
                    state,
                    project_slug,
                    flow_id,
                    RunOptions {
                        actor_id: actor_id.to_string(),
                        dry_run: true,
                        inputs: fixture.trigger_payload.clone(),
                        trigger_event_id: Some(format!("fixture:{}", fixture.id)),
                        ..RunOptions::default()
                    },
                )
                .await?
            };

            let passed = fixture_outcome_matches(fixture.expected_status, detail.run.status, true);
            if passed {
                passed_count += 1;
            } else {
                failed_count += 1;
            }
            let dur = detail.run.duration_ms.unwrap_or(0);
            total_duration_ms = total_duration_ms.saturating_add(dur);
            let error_message = detail.run.error.as_ref().map(|e| e.message.clone());

            cases.push(FlowFixtureCaseResult {
                fixture_id: fixture.id,
                fixture_name: fixture.name,
                run_id: detail.run.id,
                passed,
                expected_status: fixture.expected_status,
                actual_status: detail.run.status,
                duration_ms: detail.run.duration_ms,
                failed_step_id: detail.run.failed_step_id,
                error_message,
            });
        }

        Ok(FlowFixtureSuiteResult {
            flow_id: flow_id.to_string(),
            draft_id: draft_id.map(ToString::to_string),
            total: cases.len(),
            passed: passed_count,
            failed: failed_count,
            all_passed: failed_count == 0,
            total_duration_ms,
            cases,
        })
    }
}

// ---------------------------------------------------------------------------
// Internal Execution Walker
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum CursorMode {
    Normal,
    StartAt(String),
    ResumeAfter(String),
}

enum ExecSignal {
    Continue,
    Stop(FlowRunState, Option<String>, Option<String>),
    Pause(FlowRunState),
    Failed(FlowErrorInfo),
}

struct RunContext<'a> {
    engine: &'a FlowEngine,
    state: &'a AppState,
    registry: &'a FlowRegistry,
    project_slug: String,
    spec: &'a FlowSpec,
    run_id: String,
    actor_id: String,
    is_dry_run: bool,
    run_agentic_in_dry_run: bool,
    mock_overrides: BTreeMap<String, Value>,
    step_input_overrides: BTreeMap<String, BTreeMap<String, Value>>,
    subflow_depth: u32,
    max_steps: usize,
    steps_executed: usize,
    total_tokens: u64,
    cost_usd: f64,
    mutation_plan: Vec<MutationPlanItem>,
    started: Instant,
    cursor: CursorMode,
    completed_steps: BTreeSet<String>,
}

impl RunContext<'_> {
    #[allow(clippy::too_many_lines)]
    async fn finalize_run(self, signal: ExecSignal) -> BridgeResult<FlowRunWithEvents> {
        let duration_ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        match signal {
            ExecSignal::Pause(paused_state) => {
                self.state
                    .store
                    .update_flow_run(
                        &self.run_id,
                        UpdateFlowRunInput {
                            status: Some(paused_state),
                            mutation_plan: Some(self.mutation_plan),
                            duration_ms: Some(duration_ms),
                            total_tokens: Some(self.total_tokens),
                            cost_usd: Some(self.cost_usd),
                            ..UpdateFlowRunInput::default()
                        },
                    )
                    .await?;
            }
            ExecSignal::Failed(err_info) => {
                let failed_step = err_info.step_id.clone();
                self.state
                    .store
                    .update_flow_run(
                        &self.run_id,
                        UpdateFlowRunInput {
                            status: Some(FlowRunState::Failed),
                            mutation_plan: Some(self.mutation_plan),
                            finished_at: Some(now_rfc3339()),
                            duration_ms: Some(duration_ms),
                            total_tokens: Some(self.total_tokens),
                            cost_usd: Some(self.cost_usd),
                            failed_step_id: Some(failed_step),
                            error: Some(Some(err_info)),
                            ..UpdateFlowRunInput::default()
                        },
                    )
                    .await?;
            }
            ExecSignal::Stop(outcome, reason, stop_step_id) => {
                let final_status = if self.is_dry_run && outcome == FlowRunState::Succeeded {
                    FlowRunState::Simulated
                } else {
                    outcome
                };
                let (failed_step_id, err) = if final_status == FlowRunState::Failed {
                    (
                        Some(stop_step_id.clone()),
                        Some(Some(FlowErrorInfo {
                            code: "flow_stopped_failed".to_string(),
                            message: reason
                                .unwrap_or_else(|| "Flow terminated by logic.stop".to_string()),
                            step_id: stop_step_id,
                            retryable: false,
                            details: None,
                        })),
                    )
                } else {
                    (None, None)
                };
                self.state
                    .store
                    .update_flow_run(
                        &self.run_id,
                        UpdateFlowRunInput {
                            status: Some(final_status),
                            mutation_plan: Some(self.mutation_plan),
                            finished_at: Some(now_rfc3339()),
                            duration_ms: Some(duration_ms),
                            total_tokens: Some(self.total_tokens),
                            cost_usd: Some(self.cost_usd),
                            failed_step_id,
                            error: err,
                            ..UpdateFlowRunInput::default()
                        },
                    )
                    .await?;
            }
            ExecSignal::Continue => {
                let final_status = if self.is_dry_run {
                    FlowRunState::Simulated
                } else {
                    FlowRunState::Succeeded
                };
                self.state
                    .store
                    .update_flow_run(
                        &self.run_id,
                        UpdateFlowRunInput {
                            status: Some(final_status),
                            mutation_plan: Some(self.mutation_plan),
                            finished_at: Some(now_rfc3339()),
                            duration_ms: Some(duration_ms),
                            total_tokens: Some(self.total_tokens),
                            cost_usd: Some(self.cost_usd),
                            ..UpdateFlowRunInput::default()
                        },
                    )
                    .await?;
            }
        }

        self.state
            .store
            .get_flow_run_with_events(&self.run_id)
            .await?
            .ok_or_else(|| BridgeError::NotFound(format!("flow run '{}'", self.run_id)))
    }

    fn execute_lane<'b>(
        &'b mut self,
        steps: &'b [FlowStepNode],
        env: &'b mut FlowEvalEnv,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = BridgeResult<ExecSignal>> + Send + 'b>>
    {
        Box::pin(async move {
            for (idx, step) in steps.iter().enumerate() {
                match self.cursor.clone() {
                    CursorMode::StartAt(target) => {
                        if step.id == target {
                            self.cursor = CursorMode::Normal;
                        } else if let Some(lane) = find_containing_child_lane(step, &target) {
                            let sig = self.execute_lane(lane, env).await?;
                            if !matches!(sig, ExecSignal::Continue) {
                                return Ok(sig);
                            }
                            continue;
                        } else {
                            continue;
                        }
                    }
                    CursorMode::ResumeAfter(target) => {
                        if step.id == target {
                            self.cursor = CursorMode::Normal;
                            continue;
                        }
                        if let Some(lane) = find_containing_child_lane(step, &target) {
                            let sig = self.execute_lane(lane, env).await?;
                            if !matches!(sig, ExecSignal::Continue) {
                                return Ok(sig);
                            }
                            continue;
                        }
                        continue;
                    }
                    CursorMode::Normal => {}
                }

                self.steps_executed += 1;
                if self.steps_executed > self.max_steps {
                    return Ok(ExecSignal::Failed(FlowErrorInfo {
                        code: "step_limit_exceeded".to_string(),
                        message: format!(
                            "flow exceeded max_steps_executed limit ({})",
                            self.max_steps
                        ),
                        step_id: Some(step.id.clone()),
                        retryable: false,
                        details: None,
                    }));
                }

                let sig = self.execute_step(step, env).await?;
                match sig {
                    ExecSignal::Continue => {}
                    ExecSignal::Stop(outcome, reason, stop_step_id) => {
                        for remaining in &steps[idx + 1..] {
                            self.mark_step_skipped(remaining, "Flow stopped early")
                                .await?;
                        }
                        return Ok(ExecSignal::Stop(outcome, reason, stop_step_id));
                    }
                    other => return Ok(other),
                }
            }
            Ok(ExecSignal::Continue)
        })
    }

    #[allow(clippy::too_many_lines)]
    async fn execute_step(
        &mut self,
        step: &FlowStepNode,
        env: &mut FlowEvalEnv,
    ) -> BridgeResult<ExecSignal> {
        let step_started = Instant::now();

        // Optional inline `when:` guard.
        if let Some(ref guard_expr) = step.when
            && !guard_expr.trim().is_empty()
        {
            match eval_condition(guard_expr, env) {
                Ok(true) => {}
                Ok(false) => {
                    self.mark_step_skipped(step, &format!("Guard `{guard_expr}` evaluated false"))
                        .await?;
                    return Ok(ExecSignal::Continue);
                }
                Err(err) => {
                    let info = FlowErrorInfo {
                        code: "invalid_expression".to_string(),
                        message: err.to_string(),
                        step_id: Some(step.id.clone()),
                        retryable: false,
                        details: None,
                    };
                    self.record_step_failure(step, &BTreeMap::new(), &BTreeMap::new(), &info, 1, 0)
                        .await?;
                    return Ok(ExecSignal::Failed(info));
                }
            }
        }

        // Control-flow primitives (`logic.*`)
        match step.use_block.as_str() {
            "logic.if_else" => return self.exec_if_else(step, env).await,
            "logic.switch" => return self.exec_switch(step, env).await,
            "logic.for_each" => return self.exec_for_each(step, env).await,
            "logic.parallel" => return self.exec_parallel(step, env).await,
            "logic.try_catch" => return self.exec_try_catch(step, env).await,
            "logic.set_var" => return self.exec_set_var(step, env).await,
            "logic.transform" => return self.exec_transform(step, env).await,
            "logic.stop" => return self.exec_stop(step, env).await,
            "logic.wait_event" => return self.exec_wait_event(step, env).await,
            "logic.approval_gate" => return self.exec_approval_gate(step, env).await,
            "logic.call_flow" => return self.exec_call_flow(step, env).await,
            _ => {}
        }

        // Look up block definition from merged layered registry.
        let Some(block) = self.registry.get_block(&step.use_block).cloned() else {
            let info = FlowErrorInfo {
                code: "unknown_block".to_string(),
                message: format!("unknown action block '{}'", step.use_block),
                step_id: Some(step.id.clone()),
                retryable: false,
                details: None,
            };
            self.record_step_failure(step, &step.with, &BTreeMap::new(), &info, 1, 0)
                .await?;
            return Ok(ExecSignal::Failed(info));
        };

        // Resolve Magic Variable templates + apply block defaults & replay input overrides.
        let (raw_inputs, resolved_inputs) = match self.resolve_step_inputs(step, Some(&block), env)
        {
            Ok(pair) => pair,
            Err(info) => {
                self.record_step_failure(step, &step.with, &BTreeMap::new(), &info, 1, 0)
                    .await?;
                return Ok(ExecSignal::Failed(info));
            }
        };

        // First-class Dry-Run Interceptor (fail-closed on non-readonly side effects!).
        if self.is_dry_run {
            let effective_mode = step.dry_run_override.unwrap_or(block.dry_run.mode);
            let must_intercept = !block.side_effects.is_readonly_safe()
                || matches!(
                    effective_mode,
                    DryRunMode::Simulate | DryRunMode::MockOutput | DryRunMode::PlanOnly
                )
                || (matches!(block.runtime, BlockRuntime::Agentic | BlockRuntime::Hybrid)
                    && !self.run_agentic_in_dry_run
                    && block.dry_run.mock_output.is_some());

            if must_intercept {
                let mut dry_env = env.clone();
                dry_env.inputs.clone_from(&resolved_inputs);
                let override_mock = self.mock_overrides.get(&step.id);
                let (output, plan_item, summary) = intercept_dry_run_step(
                    &step.id,
                    &block,
                    &resolved_inputs,
                    &dry_env,
                    override_mock,
                );
                if let Some(item) = plan_item {
                    self.mutation_plan.push(item);
                }
                let duration_ms = u64::try_from(step_started.elapsed().as_millis()).unwrap_or(0);
                self.record_step_event(
                    step,
                    Some(&block),
                    StepState::Simulated,
                    1,
                    &raw_inputs,
                    &resolved_inputs,
                    Some(&output),
                    vec![StepTraceEntry::info(
                        "dry_run",
                        format!("Dry-run intercepted ({effective_mode})"),
                        Some(summary),
                    )],
                    None,
                    duration_ms,
                    0,
                    0.0,
                )
                .await?;
                env.step_outputs.insert(step.id.clone(), output);
                env.step_meta.insert(
                    step.id.clone(),
                    json!({ "state": "simulated", "duration_ms": duration_ms, "attempt": 1, "cost_usd": 0.0 }),
                );
                self.completed_steps.insert(step.id.clone());
                return Ok(ExecSignal::Continue);
            }
        }

        // Execute live (or safe `execute_readonly` in dry run) with retry policy.
        let retry_policy = step.retry_policy.as_ref().or(block.retry_policy.as_ref());
        let max_attempts = retry_policy.map_or(1, |rp| rp.max_attempts.clamp(1, 5));
        let backoff_secs = retry_policy.map_or(0, |rp| rp.backoff_secs.min(10));

        let mut last_err: Option<FlowErrorInfo> = None;
        for attempt in 1..=max_attempts {
            let ctx = ActionContext {
                state: self.state,
                project_slug: &self.project_slug,
                flow_id: &self.spec.id,
                run_id: &self.run_id,
                step_id: &step.id,
                actor_id: &self.actor_id,
                block: &block,
                resolved_inputs: &resolved_inputs,
                raw_inputs: &raw_inputs,
                env,
                is_dry_run: self.is_dry_run,
            };
            match self.engine.executors.execute(&ctx).await {
                Ok(outcome) => {
                    let duration_ms =
                        u64::try_from(step_started.elapsed().as_millis()).unwrap_or(0);
                    let recorded_attempt = outcome.effective_attempt().max(attempt);
                    self.total_tokens = self.total_tokens.saturating_add(outcome.tokens_used);
                    self.cost_usd += outcome.cost_usd;
                    self.record_step_event(
                        step,
                        Some(&block),
                        StepState::Succeeded,
                        recorded_attempt,
                        &raw_inputs,
                        &resolved_inputs,
                        Some(&outcome.output),
                        outcome.trace,
                        None,
                        duration_ms,
                        outcome.tokens_used,
                        outcome.cost_usd,
                    )
                    .await?;
                    env.step_outputs.insert(step.id.clone(), outcome.output);
                    env.step_meta.insert(
                        step.id.clone(),
                        json!({
                            "state": "succeeded",
                            "duration_ms": duration_ms,
                            "attempt": recorded_attempt,
                            "cost_usd": outcome.cost_usd,
                        }),
                    );
                    self.completed_steps.insert(step.id.clone());
                    return Ok(ExecSignal::Continue);
                }
                Err(err) => {
                    let retryable = err.retryable
                        || retry_policy.is_some_and(|rp| {
                            rp.retry_on
                                .iter()
                                .any(|code| code.eq_ignore_ascii_case(&err.code))
                        });
                    last_err = Some(err);
                    if attempt < max_attempts && retryable {
                        if backoff_secs > 0 {
                            tokio::time::sleep(std::time::Duration::from_secs(backoff_secs)).await;
                        }
                        continue;
                    }
                    break;
                }
            }
        }

        let err_info = last_err.unwrap_or_else(|| FlowErrorInfo {
            code: "execution_failed".to_string(),
            message: format!("step '{}' failed", step.id),
            step_id: Some(step.id.clone()),
            retryable: false,
            details: None,
        });
        let duration_ms = u64::try_from(step_started.elapsed().as_millis()).unwrap_or(0);
        self.record_step_failure(
            step,
            &raw_inputs,
            &resolved_inputs,
            &err_info,
            max_attempts,
            duration_ms,
        )
        .await?;
        Ok(ExecSignal::Failed(err_info))
    }

    // --- Control-Flow Primitives ---

    async fn exec_if_else(
        &mut self,
        step: &FlowStepNode,
        env: &mut FlowEvalEnv,
    ) -> BridgeResult<ExecSignal> {
        let cond_raw = step
            .with
            .get("condition")
            .and_then(Value::as_str)
            .unwrap_or("false");
        let matched = match eval_condition(cond_raw, env) {
            Ok(b) => b,
            Err(err) => {
                let info = FlowErrorInfo {
                    code: "invalid_expression".to_string(),
                    message: err.to_string(),
                    step_id: Some(step.id.clone()),
                    retryable: false,
                    details: None,
                };
                self.record_step_failure(step, &step.with, &step.with, &info, 1, 0)
                    .await?;
                return Ok(ExecSignal::Failed(info));
            }
        };
        let chosen = if matched { "then" } else { "else" };
        let untaken = if matched { "else" } else { "then" };
        let output = json!({ "condition": matched, "branch": chosen });
        self.record_step_event(
            step,
            None,
            StepState::Succeeded,
            1,
            &step.with,
            &BTreeMap::from([("condition".to_string(), Value::Bool(matched))]),
            Some(&output),
            vec![StepTraceEntry::info(
                "logic",
                format!("Condition `{cond_raw}` -> {matched} (branch: {chosen})"),
                None,
            )],
            None,
            0,
            0,
            0.0,
        )
        .await?;
        env.step_outputs.insert(step.id.clone(), output);

        if let Some(skipped_lane) = step.branches.get(untaken) {
            for s in skipped_lane {
                self.mark_step_skipped(s, &format!("Untaken '{untaken}' branch of '{}'", step.id))
                    .await?;
            }
        }
        if let Some(taken_lane) = step.branches.get(chosen) {
            return self.execute_lane(taken_lane, env).await;
        }
        Ok(ExecSignal::Continue)
    }

    async fn exec_switch(
        &mut self,
        step: &FlowStepNode,
        env: &mut FlowEvalEnv,
    ) -> BridgeResult<ExecSignal> {
        let expr_raw = step
            .with
            .get("expression")
            .and_then(Value::as_str)
            .unwrap_or("");
        let clean_expr = expr_raw
            .trim()
            .strip_prefix("{{")
            .and_then(|s| s.strip_suffix("}}"))
            .map_or(expr_raw.trim(), str::trim);
        let evaluated = match eval_expression(clean_expr, env) {
            Ok(v) => v,
            Err(err) => {
                let info = FlowErrorInfo {
                    code: "invalid_expression".to_string(),
                    message: err.to_string(),
                    step_id: Some(step.id.clone()),
                    retryable: false,
                    details: None,
                };
                self.record_step_failure(step, &step.with, &step.with, &info, 1, 0)
                    .await?;
                return Ok(ExecSignal::Failed(info));
            }
        };
        let key = match &evaluated {
            Value::String(s) => s.clone(),
            Value::Null => "null".to_string(),
            other => other.to_string(),
        };
        let matched_case = step.cases.contains_key(&key);
        let chosen_label = if matched_case {
            key.clone()
        } else {
            "default".to_string()
        };
        let output = json!({ "value": evaluated, "matched_case": chosen_label });
        self.record_step_event(
            step,
            None,
            StepState::Succeeded,
            1,
            &step.with,
            &BTreeMap::from([("value".to_string(), output["value"].clone())]),
            Some(&output),
            vec![StepTraceEntry::info(
                "logic",
                format!("Switch matched case '{chosen_label}'"),
                None,
            )],
            None,
            0,
            0,
            0.0,
        )
        .await?;
        env.step_outputs.insert(step.id.clone(), output);

        for (case_k, lane) in &step.cases {
            if !matched_case || case_k != &key {
                for s in lane {
                    self.mark_step_skipped(s, &format!("Untaken switch case '{case_k}'"))
                        .await?;
                }
            }
        }
        if matched_case {
            for s in &step.default_branch {
                self.mark_step_skipped(s, "Untaken switch default branch")
                    .await?;
            }
            if let Some(lane) = step.cases.get(&key) {
                return self.execute_lane(lane, env).await;
            }
        } else if !step.default_branch.is_empty() {
            return self.execute_lane(&step.default_branch, env).await;
        }
        Ok(ExecSignal::Continue)
    }

    async fn exec_for_each(
        &mut self,
        step: &FlowStepNode,
        env: &mut FlowEvalEnv,
    ) -> BridgeResult<ExecSignal> {
        let (raw_inputs, resolved) = match self.resolve_step_inputs(step, None, env) {
            Ok(p) => p,
            Err(info) => {
                self.record_step_failure(step, &step.with, &BTreeMap::new(), &info, 1, 0)
                    .await?;
                return Ok(ExecSignal::Failed(info));
            }
        };
        let items = resolved
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let max_iterations = resolved
            .get("max_iterations")
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(50)
            .clamp(1, 200);
        let on_item_error = resolved
            .get("on_item_error")
            .and_then(Value::as_str)
            .unwrap_or("fail_fast")
            .to_string();

        let prev_item = env.item.clone();
        let prev_index = env.index;
        let mut results = Vec::new();
        let mut errors = Vec::new();

        for (idx, item) in items.iter().take(max_iterations).enumerate() {
            env.item = Some(item.clone());
            env.index = Some(idx);
            let sig = self.execute_lane(&step.body, env).await?;
            match sig {
                ExecSignal::Continue => {
                    let last_out = step
                        .body
                        .last()
                        .and_then(|s| env.step_outputs.get(&s.id))
                        .cloned()
                        .unwrap_or(Value::Null);
                    results.push(last_out);
                }
                ExecSignal::Failed(err) if on_item_error.eq_ignore_ascii_case("continue") => {
                    errors.push(serde_json::to_value(&err).unwrap_or(Value::Null));
                }
                other => {
                    env.item = prev_item;
                    env.index = prev_index;
                    return Ok(other);
                }
            }
        }
        env.item = prev_item;
        env.index = prev_index;

        let output = json!({
            "count": results.len(),
            "results": results,
            "errors": errors,
        });
        self.record_step_event(
            step,
            None,
            StepState::Succeeded,
            1,
            &raw_inputs,
            &resolved,
            Some(&output),
            vec![StepTraceEntry::info(
                "logic",
                format!(
                    "Iterated over {} item(s) (errors={})",
                    results.len(),
                    errors.len()
                ),
                None,
            )],
            None,
            0,
            0,
            0.0,
        )
        .await?;
        env.step_outputs.insert(step.id.clone(), output);
        Ok(ExecSignal::Continue)
    }

    #[allow(clippy::too_many_lines)]
    async fn exec_parallel(
        &mut self,
        step: &FlowStepNode,
        env: &mut FlowEvalEnv,
    ) -> BridgeResult<ExecSignal> {
        let join_mode = step
            .with
            .get("join")
            .and_then(Value::as_str)
            .unwrap_or("all");

        // Evaluate read-only branches concurrently when single-step or sequentially per branch
        // with deterministic output collection per branch name.
        let mut branch_outputs = Map::new();
        let mut failed_err: Option<FlowErrorInfo> = None;

        // Run leaf single-step branches concurrently via `join_all` when possible; otherwise run
        // each branch sequentially so nested state transitions remain ordered and deterministic.
        let all_single_leaf = step.branches.values().all(|lane| {
            lane.len() == 1
                && lane
                    .first()
                    .is_some_and(|s| !s.use_block.starts_with("logic."))
        });

        if all_single_leaf && !step.branches.is_empty() && !self.is_dry_run {
            let engine_ref = self.engine;
            let state_ref = self.state;
            let project_slug_ref = self.project_slug.as_str();
            let flow_id_ref = self.spec.id.as_str();
            let run_id_ref = self.run_id.as_str();
            let actor_id_ref = self.actor_id.as_str();
            let env_snapshot: &FlowEvalEnv = env;
            let prepared: Vec<_> = step
                .branches
                .iter()
                .map(|(branch_name, lane)| {
                    let child = &lane[0];
                    let block = self.registry.get_block(&child.use_block).cloned();
                    let resolved = self.resolve_step_inputs(child, block.as_ref(), env_snapshot);
                    (branch_name.clone(), child.clone(), block, resolved)
                })
                .collect();

            let futs =
                prepared
                    .into_iter()
                    .map(|(branch_name, child, block, resolved)| async move {
                        let Some(block) = block else {
                            return (
                                branch_name,
                                child.clone(),
                                BTreeMap::new(),
                                BTreeMap::new(),
                                Err(FlowErrorInfo {
                                    code: "unknown_block".to_string(),
                                    message: format!("unknown block '{}'", child.use_block),
                                    step_id: Some(child.id.clone()),
                                    retryable: false,
                                    details: None,
                                }),
                            );
                        };
                        let (raw, res) = match resolved {
                            Ok(p) => p,
                            Err(e) => {
                                return (
                                    branch_name,
                                    child.clone(),
                                    child.with.clone(),
                                    BTreeMap::new(),
                                    Err(e),
                                );
                            }
                        };
                        let ctx = ActionContext {
                            state: state_ref,
                            project_slug: project_slug_ref,
                            flow_id: flow_id_ref,
                            run_id: run_id_ref,
                            step_id: &child.id,
                            actor_id: actor_id_ref,
                            block: &block,
                            resolved_inputs: &res,
                            raw_inputs: &raw,
                            env: env_snapshot,
                            is_dry_run: false,
                        };
                        let outcome = engine_ref.executors.execute(&ctx).await;
                        (branch_name, child, raw, res, outcome)
                    });

            let outcomes = join_all(futs).await;
            for (branch_name, child, raw, res, outcome) in outcomes {
                match outcome {
                    Ok(ActionOutcome {
                        output,
                        trace,
                        tokens_used,
                        cost_usd,
                    }) => {
                        self.total_tokens = self.total_tokens.saturating_add(tokens_used);
                        self.cost_usd += cost_usd;
                        self.record_step_event(
                            &child,
                            None,
                            StepState::Succeeded,
                            1,
                            &raw,
                            &res,
                            Some(&output),
                            trace,
                            None,
                            0,
                            tokens_used,
                            cost_usd,
                        )
                        .await?;
                        env.step_outputs.insert(child.id.clone(), output.clone());
                        branch_outputs.insert(branch_name, output);
                    }
                    Err(err) => {
                        self.record_step_failure(&child, &raw, &res, &err, 1, 0)
                            .await?;
                        if failed_err.is_none() {
                            failed_err = Some(err);
                        }
                    }
                }
            }
        } else {
            for (branch_name, lane) in &step.branches {
                let sig = self.execute_lane(lane, env).await?;
                match sig {
                    ExecSignal::Continue => {
                        let out = lane
                            .last()
                            .and_then(|s| env.step_outputs.get(&s.id))
                            .cloned()
                            .unwrap_or(Value::Null);
                        branch_outputs.insert(branch_name.clone(), out);
                    }
                    ExecSignal::Failed(err) if join_mode.eq_ignore_ascii_case("settled") => {
                        branch_outputs.insert(
                            branch_name.clone(),
                            serde_json::to_value(&err).unwrap_or(Value::Null),
                        );
                    }
                    ExecSignal::Failed(err) => {
                        if failed_err.is_none() {
                            failed_err = Some(err);
                        }
                    }
                    other => return Ok(other),
                }
            }
        }

        if let Some(err) = failed_err
            && !join_mode.eq_ignore_ascii_case("settled")
        {
            return Ok(ExecSignal::Failed(err));
        }

        let output = Value::Object(branch_outputs);
        self.record_step_event(
            step,
            None,
            StepState::Succeeded,
            1,
            &step.with,
            &BTreeMap::from([("join".to_string(), Value::String(join_mode.to_string()))]),
            Some(&output),
            vec![StepTraceEntry::info(
                "logic",
                format!(
                    "Completed {} parallel branch(es) (join={join_mode})",
                    step.branches.len()
                ),
                None,
            )],
            None,
            0,
            0,
            0.0,
        )
        .await?;
        env.step_outputs.insert(step.id.clone(), output);
        Ok(ExecSignal::Continue)
    }

    async fn exec_try_catch(
        &mut self,
        step: &FlowStepNode,
        env: &mut FlowEvalEnv,
    ) -> BridgeResult<ExecSignal> {
        let try_sig = self.execute_lane(&step.try_steps, env).await?;
        let mut final_sig = ExecSignal::Continue;
        let mut caught_error = None;

        match try_sig {
            ExecSignal::Continue => {
                for s in &step.catch_steps {
                    self.mark_step_skipped(s, "Try block succeeded").await?;
                }
            }
            ExecSignal::Failed(err) => {
                caught_error = Some(err.clone());
                let prev_err = env.error.clone();
                env.error = Some(serde_json::to_value(&err).unwrap_or_else(
                    |_| json!({ "code": err.code, "message": err.message, "step_id": err.step_id }),
                ));
                let catch_sig = self.execute_lane(&step.catch_steps, env).await?;
                env.error = prev_err;
                final_sig = catch_sig;
            }
            other => final_sig = other,
        }

        if !step.finally_steps.is_empty() {
            let fin_sig = self.execute_lane(&step.finally_steps, env).await?;
            if matches!(final_sig, ExecSignal::Continue) {
                final_sig = fin_sig;
            }
        }

        let output = json!({
            "caught": caught_error.is_some(),
            "error": caught_error,
        });
        self.record_step_event(
            step,
            None,
            StepState::Succeeded,
            1,
            &step.with,
            &BTreeMap::new(),
            Some(&output),
            vec![StepTraceEntry::info(
                "logic",
                if caught_error.is_some() {
                    "Caught error and executed catch lane"
                } else {
                    "Try lane succeeded cleanly"
                },
                None,
            )],
            None,
            0,
            0,
            0.0,
        )
        .await?;
        env.step_outputs.insert(step.id.clone(), output);
        Ok(final_sig)
    }

    async fn exec_set_var(
        &mut self,
        step: &FlowStepNode,
        env: &mut FlowEvalEnv,
    ) -> BridgeResult<ExecSignal> {
        let (raw, resolved) = match self.resolve_step_inputs(step, None, env) {
            Ok(p) => p,
            Err(info) => {
                self.record_step_failure(step, &step.with, &BTreeMap::new(), &info, 1, 0)
                    .await?;
                return Ok(ExecSignal::Failed(info));
            }
        };
        let name = resolved
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&step.id)
            .to_string();
        let value = resolved.get("value").cloned().unwrap_or(Value::Null);
        env.vars.insert(name.clone(), value.clone());
        let output = json!({ "name": name, "value": value });
        self.record_step_event(
            step,
            None,
            StepState::Succeeded,
            1,
            &raw,
            &resolved,
            Some(&output),
            vec![StepTraceEntry::info(
                "logic",
                format!("Set vars.{name}"),
                None,
            )],
            None,
            0,
            0,
            0.0,
        )
        .await?;
        env.step_outputs.insert(step.id.clone(), output);
        Ok(ExecSignal::Continue)
    }

    async fn exec_transform(
        &mut self,
        step: &FlowStepNode,
        env: &mut FlowEvalEnv,
    ) -> BridgeResult<ExecSignal> {
        let (raw, resolved) = match self.resolve_step_inputs(step, None, env) {
            Ok(p) => p,
            Err(info) => {
                self.record_step_failure(step, &step.with, &BTreeMap::new(), &info, 1, 0)
                    .await?;
                return Ok(ExecSignal::Failed(info));
            }
        };
        let result = if let Some(expr) = resolved.get("expression").and_then(Value::as_str) {
            eval_expression(expr, env).unwrap_or_else(|_| Value::Object(Map::new()))
        } else if let Some(mapping) = resolved.get("mapping") {
            mapping.clone()
        } else {
            Value::Object(
                resolved
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            )
        };
        let output = json!({ "result": result });
        self.record_step_event(
            step,
            None,
            StepState::Succeeded,
            1,
            &raw,
            &resolved,
            Some(&output),
            vec![StepTraceEntry::info(
                "logic",
                "Transformed data payload",
                None,
            )],
            None,
            0,
            0,
            0.0,
        )
        .await?;
        env.step_outputs.insert(step.id.clone(), output);
        Ok(ExecSignal::Continue)
    }

    async fn exec_stop(
        &mut self,
        step: &FlowStepNode,
        env: &mut FlowEvalEnv,
    ) -> BridgeResult<ExecSignal> {
        let (raw, resolved) = match self.resolve_step_inputs(step, None, env) {
            Ok(p) => p,
            Err(info) => {
                self.record_step_failure(step, &step.with, &BTreeMap::new(), &info, 1, 0)
                    .await?;
                return Ok(ExecSignal::Failed(info));
            }
        };
        let outcome = resolved
            .get("outcome")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<FlowRunState>().ok())
            .filter(|s| {
                matches!(
                    s,
                    FlowRunState::Succeeded | FlowRunState::Cancelled | FlowRunState::Failed
                )
            })
            .unwrap_or(FlowRunState::Succeeded);
        let reason = resolved
            .get("reason")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let output = json!({ "outcome": outcome.as_str(), "reason": reason });
        let (step_state, step_err) = if outcome == FlowRunState::Failed {
            (
                StepState::Failed,
                Some(FlowErrorInfo {
                    code: "flow_stopped_failed".to_string(),
                    message: reason
                        .clone()
                        .unwrap_or_else(|| "Flow terminated by logic.stop".to_string()),
                    step_id: Some(step.id.clone()),
                    retryable: false,
                    details: None,
                }),
            )
        } else {
            (StepState::Succeeded, None)
        };
        self.record_step_event(
            step,
            None,
            step_state,
            1,
            &raw,
            &resolved,
            Some(&output),
            vec![StepTraceEntry::info(
                "logic",
                format!("Stopped flow with outcome '{outcome}'"),
                reason.clone(),
            )],
            step_err,
            0,
            0,
            0.0,
        )
        .await?;
        env.step_outputs.insert(step.id.clone(), output);
        Ok(ExecSignal::Stop(outcome, reason, Some(step.id.clone())))
    }

    async fn exec_wait_event(
        &mut self,
        step: &FlowStepNode,
        env: &mut FlowEvalEnv,
    ) -> BridgeResult<ExecSignal> {
        let (raw, resolved) = match self.resolve_step_inputs(step, None, env) {
            Ok(p) => p,
            Err(info) => {
                self.record_step_failure(step, &step.with, &BTreeMap::new(), &info, 1, 0)
                    .await?;
                return Ok(ExecSignal::Failed(info));
            }
        };
        let event_type = resolved
            .get("event_type")
            .and_then(Value::as_str)
            .unwrap_or("event")
            .to_string();
        if self.is_dry_run {
            let output = json!({ "matched": true, "event_type": event_type, "simulated": true });
            self.mutation_plan.push(MutationPlanItem {
                step_id: step.id.clone(),
                action_id: "logic.wait_event".to_string(),
                side_effects: SideEffects::None,
                dry_run_mode: DryRunMode::Simulate,
                target: format!("event:{event_type}"),
                summary: format!("Would wait for correlated event '{event_type}'"),
                payload_preview: Some(output.clone()),
            });
            self.record_step_event(
                step,
                None,
                StepState::Simulated,
                1,
                &raw,
                &resolved,
                Some(&output),
                vec![StepTraceEntry::info(
                    "dry_run",
                    format!("Simulated wait for event '{event_type}'"),
                    None,
                )],
                None,
                0,
                0,
                0.0,
            )
            .await?;
            env.step_outputs.insert(step.id.clone(), output);
            return Ok(ExecSignal::Continue);
        }

        let _ = self
            .state
            .store
            .upsert_flow_trigger_state(FlowTriggerState {
                flow_id: self.spec.id.clone(),
                trigger_key: format!("wait:{}:{}", self.run_id, step.id),
                cursor: json!({
                    "run_id": self.run_id,
                    "step_id": step.id,
                    "event_type": event_type,
                }),
                last_fired_at: None,
                next_fire_at: None,
                dedupe_key: None,
            })
            .await;

        self.record_step_event(
            step,
            None,
            StepState::WaitingEvent,
            1,
            &raw,
            &resolved,
            Some(&json!({ "waiting_for": event_type })),
            vec![StepTraceEntry::info(
                "logic",
                format!("Paused waiting for event '{event_type}'"),
                None,
            )],
            None,
            0,
            0,
            0.0,
        )
        .await?;
        Ok(ExecSignal::Pause(FlowRunState::WaitingEvent))
    }

    #[allow(clippy::too_many_lines)]
    async fn exec_approval_gate(
        &mut self,
        step: &FlowStepNode,
        env: &mut FlowEvalEnv,
    ) -> BridgeResult<ExecSignal> {
        let block = self.registry.get_block("logic.approval_gate").cloned();
        let (raw, resolved) = match self.resolve_step_inputs(step, block.as_ref(), env) {
            Ok(p) => p,
            Err(info) => {
                self.record_step_failure(step, &step.with, &BTreeMap::new(), &info, 1, 0)
                    .await?;
                return Ok(ExecSignal::Failed(info));
            }
        };

        let title = resolved
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(
                || format!("Flow Approval: {} ({})", self.spec.name, step.id),
                ToString::to_string,
            );
        let channel = resolved
            .get("channel")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("general")
            .to_string();
        let details = resolved
            .get("details")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let on_reject = resolved
            .get("on_reject")
            .and_then(Value::as_str)
            .unwrap_or("fail")
            .to_string();

        if self.is_dry_run {
            let simulated_out = json!({
                "approval_id": "apr-dryrun-simulated",
                "kind": "approval",
                "state": "approved",
                "approved": true,
                "decision": "Approve (Simulated)",
                "simulated": true,
            });
            let summary = format!("Would pause for human approval card '{title}' in #{channel}");
            self.mutation_plan.push(MutationPlanItem {
                step_id: step.id.clone(),
                action_id: "logic.approval_gate".to_string(),
                side_effects: SideEffects::HumanGate,
                dry_run_mode: DryRunMode::Simulate,
                target: format!("bridge:channel:{channel}"),
                summary: summary.clone(),
                payload_preview: Some(json!({ "title": title, "simulated_state": "approved" })),
            });
            self.record_step_event(
                step,
                block.as_ref(),
                StepState::Simulated,
                1,
                &raw,
                &resolved,
                Some(&simulated_out),
                vec![StepTraceEntry::info("dry_run", summary, None)],
                None,
                0,
                0,
                0.0,
            )
            .await?;
            env.step_outputs.insert(step.id.clone(), simulated_out);
            return Ok(ExecSignal::Continue);
        }

        let options: Vec<ApprovalOptionInput> = resolved
            .get("options")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        serde_json::from_value::<ApprovalOptionInput>(item.clone()).ok()
                    })
                    .collect()
            })
            .filter(|opts: &Vec<ApprovalOptionInput>| !opts.is_empty())
            .unwrap_or_else(|| {
                vec![
                    ApprovalOptionInput::Structured(ApprovalOptionSpec {
                        label: "Approve".to_string(),
                        description: Some("Approve and resume this Flow run".to_string()),
                        approves: Some(true),
                        recommended: true,
                    }),
                    ApprovalOptionInput::Structured(ApprovalOptionSpec {
                        label: "Reject".to_string(),
                        description: Some("Reject this Flow approval gate".to_string()),
                        approves: Some(false),
                        recommended: false,
                    }),
                ]
            });

        let ttl_secs = resolved
            .get("ttl_secs")
            .and_then(Value::as_u64)
            .unwrap_or(86_400);

        let card = self
            .state
            .store
            .create_approval(CreateApproval {
                project_slug: self.project_slug.clone(),
                channel: channel.clone(),
                requester_id: SYSTEM_AUTHOR_ID.to_string(),
                requester_role: Some(AgentRole::Agent),
                kind: ApprovalKind::Approval,
                action_kind: "flow_approval_gate".to_string(),
                title: redact_secrets(&title),
                target: format!("flow:{}:run:{}:step:{}", self.spec.id, self.run_id, step.id),
                multi_select: false,
                min_selections: None,
                max_selections: None,
                allow_other: false,
                details: redact_secrets(&details),
                options,
                ttl_secs: Some(ttl_secs),
                post_message: true,
                source: MessageSource::System,
                session_run_id: None,
            })
            .await?;

        self.state
            .store
            .upsert_flow_trigger_state(FlowTriggerState {
                flow_id: self.spec.id.clone(),
                trigger_key: format!("approval:{}", self.run_id),
                cursor: json!({
                    "run_id": self.run_id,
                    "step_id": step.id,
                    "approval_id": card.id,
                    "on_reject": on_reject,
                }),
                last_fired_at: None,
                next_fire_at: None,
                dedupe_key: None,
            })
            .await?;

        self.state
            .store
            .update_flow_run(
                &self.run_id,
                UpdateFlowRunInput {
                    status: Some(FlowRunState::WaitingApproval),
                    approval_id: Some(Some(card.id.clone())),
                    ..UpdateFlowRunInput::default()
                },
            )
            .await?;

        self.record_step_event(
            step,
            block.as_ref(),
            StepState::WaitingApproval,
            1,
            &raw,
            &resolved,
            Some(&json!({
                "approval_id": card.id,
                "state": "pending",
                "channel": channel,
            })),
            vec![StepTraceEntry::info(
                "logic",
                format!(
                    "Created Bridge approval card '{}' in #{channel}; paused run",
                    card.id
                ),
                Some(title),
            )],
            None,
            0,
            0,
            0.0,
        )
        .await?;

        Ok(ExecSignal::Pause(FlowRunState::WaitingApproval))
    }

    #[allow(clippy::too_many_lines)]
    async fn exec_call_flow(
        &mut self,
        step: &FlowStepNode,
        env: &mut FlowEvalEnv,
    ) -> BridgeResult<ExecSignal> {
        let max_depth = self.spec.limits.max_subflow_depth.clamp(1, 5);
        if self.subflow_depth >= max_depth {
            let info = FlowErrorInfo {
                code: "max_subflow_depth".to_string(),
                message: format!("exceeded max_subflow_depth ({max_depth})"),
                step_id: Some(step.id.clone()),
                retryable: false,
                details: None,
            };
            self.record_step_failure(step, &step.with, &BTreeMap::new(), &info, 1, 0)
                .await?;
            return Ok(ExecSignal::Failed(info));
        }

        let (raw, resolved) = match self.resolve_step_inputs(step, None, env) {
            Ok(p) => p,
            Err(info) => {
                self.record_step_failure(step, &step.with, &BTreeMap::new(), &info, 1, 0)
                    .await?;
                return Ok(ExecSignal::Failed(info));
            }
        };
        let target_flow_id = resolved
            .get("flow_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| BridgeError::InvalidInput("logic.call_flow requires 'flow_id'".into()))?
            .to_string();
        let args = resolved.get("args").cloned().unwrap_or_else(|| json!({}));

        let child = self
            .engine
            .run_flow(
                self.state,
                &self.project_slug,
                &target_flow_id,
                RunOptions {
                    actor_id: self.actor_id.clone(),
                    dry_run: self.is_dry_run,
                    inputs: json!({
                        "parent_run_id": self.run_id,
                        "parent_flow_id": self.spec.id,
                        "call_depth": self.subflow_depth + 1,
                        "args": args,
                    }),
                    parent_run_id: Some(self.run_id.clone()),
                    subflow_depth: self.subflow_depth + 1,
                    ..RunOptions::default()
                },
            )
            .await?;

        let last_output = child
            .events
            .last()
            .and_then(|e| e.output.clone())
            .unwrap_or(Value::Null);
        let output = json!({
            "child_run_id": child.run.id,
            "status": child.run.status.as_str(),
            "output": last_output,
        });
        if child.run.status == FlowRunState::Failed {
            let info = child.run.error.unwrap_or_else(|| FlowErrorInfo {
                code: "subflow_failed".to_string(),
                message: format!("subflow '{target_flow_id}' failed"),
                step_id: Some(step.id.clone()),
                retryable: false,
                details: None,
            });
            self.record_step_event_with_child(
                step,
                None,
                StepState::Failed,
                1,
                &raw,
                &resolved,
                Some(&output),
                vec![StepTraceEntry::error(
                    "logic",
                    format!("Subflow '{target_flow_id}' failed (run '{}')", child.run.id),
                    Some(info.message.clone()),
                )],
                Some(info.clone()),
                child.run.duration_ms.unwrap_or(0),
                child.run.total_tokens,
                child.run.cost_usd,
                Some(child.run.id.clone()),
            )
            .await?;
            return Ok(ExecSignal::Failed(info));
        }
        self.record_step_event_with_child(
            step,
            None,
            if self.is_dry_run {
                StepState::Simulated
            } else {
                StepState::Succeeded
            },
            1,
            &raw,
            &resolved,
            Some(&output),
            vec![StepTraceEntry::info(
                "logic",
                format!("Called subflow '{target_flow_id}' (run '{}')", child.run.id),
                None,
            )],
            None,
            child.run.duration_ms.unwrap_or(0),
            child.run.total_tokens,
            child.run.cost_usd,
            Some(child.run.id.clone()),
        )
        .await?;
        env.step_outputs.insert(step.id.clone(), output);
        Ok(ExecSignal::Continue)
    }

    // --- Input resolution, Event recording & Secret Redaction ---

    fn resolve_step_inputs(
        &self,
        step: &FlowStepNode,
        block: Option<&FlowBlockDefinition>,
        env: &FlowEvalEnv,
    ) -> Result<ResolvedStepInputs, FlowErrorInfo> {
        let mut raw = step.with.clone();
        if let Some(overrides) = self.step_input_overrides.get(&step.id) {
            for (k, v) in overrides {
                raw.insert(k.clone(), v.clone());
            }
        }
        let mut resolved = BTreeMap::new();
        if let Some(def) = block {
            for (port_key, port_spec) in &def.inputs {
                if !raw.contains_key(port_key)
                    && let Some(ref def_val) = port_spec.default
                {
                    let val =
                        resolve_template_value(def_val, env).unwrap_or_else(|_| def_val.clone());
                    resolved.insert(port_key.clone(), val);
                }
            }
        }
        for (k, v) in &raw {
            let val = resolve_template_value(v, env).map_err(|err| FlowErrorInfo {
                code: "expression_error".to_string(),
                message: format!("failed to resolve input '{k}': {err}"),
                step_id: Some(step.id.clone()),
                retryable: false,
                details: None,
            })?;
            resolved.insert(k.clone(), val);
        }
        Ok((raw, resolved))
    }

    async fn mark_step_skipped(&mut self, step: &FlowStepNode, reason: &str) -> BridgeResult<()> {
        self.record_step_event(
            step,
            None,
            StepState::Skipped,
            1,
            &step.with,
            &BTreeMap::new(),
            None,
            vec![StepTraceEntry::info("logic", reason, None)],
            None,
            0,
            0,
            0.0,
        )
        .await
    }

    async fn record_step_failure(
        &mut self,
        step: &FlowStepNode,
        raw_inputs: &BTreeMap<String, Value>,
        resolved_inputs: &BTreeMap<String, Value>,
        error: &FlowErrorInfo,
        attempt: u32,
        duration_ms: u64,
    ) -> BridgeResult<()> {
        self.record_step_event(
            step,
            self.registry.get_block(&step.use_block),
            StepState::Failed,
            attempt,
            raw_inputs,
            resolved_inputs,
            None,
            vec![StepTraceEntry::error(
                "error",
                format!("[{}] {}", error.code, error.message),
                error
                    .details
                    .as_ref()
                    .map(|d| redact_secrets(&d.to_string())),
            )],
            Some(error.clone()),
            duration_ms,
            0,
            0.0,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn record_step_event(
        &mut self,
        step: &FlowStepNode,
        block: Option<&FlowBlockDefinition>,
        state: StepState,
        attempt: u32,
        raw_inputs: &BTreeMap<String, Value>,
        resolved_inputs: &BTreeMap<String, Value>,
        output: Option<&Value>,
        trace: Vec<StepTraceEntry>,
        error: Option<FlowErrorInfo>,
        duration_ms: u64,
        tokens_used: u64,
        cost_usd: f64,
    ) -> BridgeResult<()> {
        self.record_step_event_with_child(
            step,
            block,
            state,
            attempt,
            raw_inputs,
            resolved_inputs,
            output,
            trace,
            error,
            duration_ms,
            tokens_used,
            cost_usd,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn record_step_event_with_child(
        &mut self,
        step: &FlowStepNode,
        block: Option<&FlowBlockDefinition>,
        state: StepState,
        attempt: u32,
        raw_inputs: &BTreeMap<String, Value>,
        resolved_inputs: &BTreeMap<String, Value>,
        output: Option<&Value>,
        trace: Vec<StepTraceEntry>,
        error: Option<FlowErrorInfo>,
        duration_ms: u64,
        tokens_used: u64,
        cost_usd: f64,
        child_run_id: Option<String>,
    ) -> BridgeResult<()> {
        let mut redacted_secrets = Vec::new();

        // Scrub typed secret ports explicitly before generic pattern masking.
        let mut sanitized_resolved = Map::with_capacity(resolved_inputs.len());
        for (k, v) in resolved_inputs {
            let is_secret_port = block
                .and_then(|b| b.inputs.get(k))
                .is_some_and(bridge_core::FlowPortSpec::is_secret);
            if is_secret_port && !v.is_null() {
                redacted_secrets.push(k.clone());
                sanitized_resolved.insert(k.clone(), Value::String("***".to_string()));
            } else {
                sanitized_resolved.insert(k.clone(), v.clone());
            }
        }
        let redacted_resolved =
            redact_json_value(&Value::Object(sanitized_resolved), &mut redacted_secrets);
        let raw_val = Value::Object(
            raw_inputs
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        );
        let redacted_output = output.map(|v| redact_json_value(v, &mut redacted_secrets));
        let trace_val = serde_json::to_value(&trace).unwrap_or_else(|_| json!([]));
        let redacted_trace = redact_json_value(&trace_val, &mut redacted_secrets);

        let redacted_error = error.map(|mut e| {
            e.message = redact_secrets(&e.message);
            e.details = e
                .details
                .map(|d| redact_json_value(&d, &mut redacted_secrets));
            e
        });

        self.state
            .store
            .append_flow_step_event(AppendFlowStepEventInput {
                run_id: self.run_id.clone(),
                seq: None,
                step_id: step.id.clone(),
                block_id: step.use_block.clone(),
                state,
                attempt,
                raw_inputs: Some(raw_val),
                resolved_inputs: Some(redacted_resolved),
                output: redacted_output,
                trace: Some(redacted_trace),
                error: redacted_error,
                redacted_secrets,
                duration_ms: Some(duration_ms),
                tokens_used,
                cost_usd,
                child_run_id,
            })
            .await?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Dry-Run Interception & Helpers
// ---------------------------------------------------------------------------

fn render_dry_run_summary(block: &FlowBlockDefinition, env: &FlowEvalEnv) -> String {
    if block.dry_run.summary_template.trim().is_empty() {
        return format!("Would execute '{}' ({})", block.name, block.id);
    }
    let rendered = resolve_template_string(&block.dry_run.summary_template, env)
        .ok()
        .and_then(|v| v.as_str().map(ToString::to_string))
        .unwrap_or_else(|| block.dry_run.summary_template.clone());
    redact_secrets(&rendered)
}

fn intercept_dry_run_step(
    step_id: &str,
    block: &FlowBlockDefinition,
    resolved_inputs: &BTreeMap<String, Value>,
    env: &FlowEvalEnv,
    mock_override: Option<&Value>,
) -> (Value, Option<MutationPlanItem>, String) {
    let summary = render_dry_run_summary(block, env);
    let output = mock_override
        .cloned()
        .unwrap_or_else(|| synthesize_typed_output(block, env, &summary));

    let effective_mode = if !block.side_effects.is_readonly_safe()
        && block.dry_run.mode == DryRunMode::ExecuteReadonly
    {
        DryRunMode::Simulate
    } else {
        block.dry_run.mode
    };

    let mut preview_secrets = Vec::new();
    let preview = redact_json_value(
        &Value::Object(
            resolved_inputs
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        ),
        &mut preview_secrets,
    );

    let plan_item = if !block.side_effects.is_readonly_safe()
        || matches!(effective_mode, DryRunMode::Simulate | DryRunMode::PlanOnly)
    {
        let target = resolved_inputs
            .get("channel")
            .or_else(|| resolved_inputs.get("item_id"))
            .or_else(|| resolved_inputs.get("url"))
            .or_else(|| resolved_inputs.get("branch"))
            .or_else(|| resolved_inputs.get("project_slug"))
            .and_then(Value::as_str)
            .map_or_else(|| block.id.clone(), |s| format!("{}:{s}", block.category));
        Some(MutationPlanItem {
            step_id: step_id.to_string(),
            action_id: block.id.clone(),
            side_effects: block.side_effects,
            dry_run_mode: effective_mode,
            target: redact_secrets(&target),
            summary: summary.clone(),
            payload_preview: Some(preview),
        })
    } else {
        None
    };

    (output, plan_item, summary)
}

fn build_initial_env(
    project_slug: &str,
    spec: &FlowSpec,
    run_id: &str,
    dry_run: bool,
    trigger_inputs: &Value,
) -> FlowEvalEnv {
    let mut env = FlowEvalEnv {
        trigger: trigger_inputs.clone(),
        ..FlowEvalEnv::default()
    };
    env.flow
        .insert("id".to_string(), Value::String(spec.id.clone()));
    env.flow
        .insert("version".to_string(), Value::String(spec.version.clone()));
    env.flow
        .insert("run_id".to_string(), Value::String(run_id.to_string()));
    env.flow.insert(
        "project_slug".to_string(),
        Value::String(project_slug.to_string()),
    );
    env.flow.insert("dry_run".to_string(), Value::Bool(dry_run));
    env
}

fn rehydrate_env_from_events(
    events: &[FlowStepEvent],
    stop_before_step_id: Option<&str>,
    env: &mut FlowEvalEnv,
    completed: &mut BTreeSet<String>,
) {
    for ev in events {
        if stop_before_step_id.is_some_and(|stop| ev.step_id == stop) {
            break;
        }
        if matches!(ev.state, StepState::Succeeded | StepState::Simulated) {
            if let Some(ref out) = ev.output {
                env.step_outputs.insert(ev.step_id.clone(), out.clone());
                if ev.block_id == "logic.set_var"
                    && let Some(name) = out.get("name").and_then(Value::as_str)
                    && let Some(val) = out.get("value")
                {
                    env.vars.insert(name.to_string(), val.clone());
                }
            }
            completed.insert(ev.step_id.clone());
        }
    }
}

fn find_containing_child_lane<'a>(
    step: &'a FlowStepNode,
    target_id: &str,
) -> Option<&'a [FlowStepNode]> {
    for lane in step.branches.values() {
        if find_step(lane, target_id).is_some() {
            return Some(lane);
        }
    }
    for lane in step.cases.values() {
        if find_step(lane, target_id).is_some() {
            return Some(lane);
        }
    }
    [
        &step.default_branch,
        &step.body,
        &step.try_steps,
        &step.catch_steps,
        &step.finally_steps,
    ]
    .into_iter()
    .find(|lane| find_step(lane, target_id).is_some())
    .map(Vec::as_slice)
}

type ResolvedStepInputs = (BTreeMap<String, Value>, BTreeMap<String, Value>);

// ---------------------------------------------------------------------------
// Budget / Cooldown Enforcement & Last Real Event Replay Resolution
// ---------------------------------------------------------------------------

async fn enforce_budget_and_cooldown(
    state: &AppState,
    project_slug: &str,
    spec: &FlowSpec,
    opts: &RunOptions,
) -> BridgeResult<Option<AutomatedRunOutcome>> {
    // Dry runs never consume or hit daily budgets; explicit operator override bypasses caps.
    if opts.dry_run || opts.override_budget {
        return Ok(None);
    }

    let limits = &spec.limits;
    let has_run_cap = limits.max_runs_per_day.is_some_and(|m| m > 0);
    let has_cost_cap = limits.max_daily_cost_usd.is_some_and(|m| m > 0.0);
    let check_cooldown = opts.automated && limits.cooldown_secs > 0;
    if !has_run_cap && !has_cost_cap && !check_cooldown {
        return Ok(None);
    }

    let usage = state
        .store
        .get_flow_daily_usage(project_slug, &spec.id)
        .await?;

    let mut budget_reason: Option<String> = None;
    if let Some(max_runs) = limits.max_runs_per_day
        && max_runs > 0
        && usage.runs_today >= max_runs
    {
        budget_reason = Some(format!(
            "Flow '{}' exceeded daily run limit ({}/{max_runs} runs today)",
            spec.id, usage.runs_today
        ));
    } else if let Some(max_cost) = limits.max_daily_cost_usd
        && max_cost > 0.0
        && usage.cost_today_usd >= max_cost
    {
        budget_reason = Some(format!(
            "Flow '{}' exceeded daily cost budget (${:.4} / ${max_cost:.2} USD today)",
            spec.id, usage.cost_today_usd
        ));
    }

    if let Some(reason) = budget_reason {
        return match limits.on_budget_exceeded {
            BudgetExceededAction::Skip => Ok(Some(AutomatedRunOutcome::Skipped(reason))),
            BudgetExceededAction::Pause => {
                // Disable the Flow automatically and record a cancelled run explaining why.
                let _ = state
                    .store
                    .set_flow_enabled(project_slug, &spec.id, false)
                    .await;
                let msg = format!(
                    "{reason}. Flow has been automatically paused; re-enable it or pass override_budget: true to resume."
                );
                let detail = record_budget_terminated_run(
                    state,
                    project_slug,
                    spec,
                    opts,
                    FlowRunState::Cancelled,
                    "budget_exceeded_paused",
                    &msg,
                    json!({
                        "action": "pause",
                        "flow_paused": true,
                        "runs_today": usage.runs_today,
                        "max_runs_per_day": limits.max_runs_per_day,
                        "cost_today_usd": usage.cost_today_usd,
                        "max_daily_cost_usd": limits.max_daily_cost_usd,
                    }),
                )
                .await?;
                Ok(Some(AutomatedRunOutcome::Executed(Box::new(detail))))
            }
            BudgetExceededAction::Fail => {
                let detail = record_budget_terminated_run(
                    state,
                    project_slug,
                    spec,
                    opts,
                    FlowRunState::Failed,
                    "budget_exceeded",
                    &reason,
                    json!({
                        "action": "fail",
                        "runs_today": usage.runs_today,
                        "max_runs_per_day": limits.max_runs_per_day,
                        "cost_today_usd": usage.cost_today_usd,
                        "max_daily_cost_usd": limits.max_daily_cost_usd,
                    }),
                )
                .await?;
                Ok(Some(AutomatedRunOutcome::Executed(Box::new(detail))))
            }
        };
    }

    if check_cooldown && usage.cooldown_remaining_secs > 0 {
        return Ok(Some(AutomatedRunOutcome::Skipped(format!(
            "Flow '{}' is in cooldown ({}s remaining of {}s window)",
            spec.id, usage.cooldown_remaining_secs, limits.cooldown_secs
        ))));
    }

    Ok(None)
}

#[allow(clippy::too_many_arguments)]
async fn record_budget_terminated_run(
    state: &AppState,
    project_slug: &str,
    spec: &FlowSpec,
    opts: &RunOptions,
    status: FlowRunState,
    code: &str,
    message: &str,
    details: Value,
) -> BridgeResult<FlowRunWithEvents> {
    let mut redacted_keys = Vec::new();
    let redacted_trigger = redact_json_value(&opts.inputs, &mut redacted_keys);
    let run = state
        .store
        .create_flow_run(CreateFlowRunInput {
            id: Some(format!("frun-{}", Uuid::new_v4())),
            flow_id: spec.id.clone(),
            project_slug: project_slug.to_string(),
            status,
            is_dry_run: false,
            trigger_event_id: opts.trigger_event_id.clone(),
            trigger_payload: redacted_trigger,
            parent_run_id: opts.parent_run_id.clone(),
            forked_from_step_id: opts.forked_from_step_id.clone(),
            started_by: opts.actor_id.clone(),
        })
        .await?;
    state
        .store
        .update_flow_run(
            &run.id,
            UpdateFlowRunInput {
                status: Some(status),
                finished_at: Some(now_rfc3339()),
                duration_ms: Some(0),
                error: Some(Some(FlowErrorInfo {
                    code: code.to_string(),
                    message: message.to_string(),
                    step_id: None,
                    retryable: false,
                    details: Some(details),
                })),
                ..UpdateFlowRunInput::default()
            },
        )
        .await?;
    state
        .store
        .get_flow_run_with_events(&run.id)
        .await?
        .ok_or_else(|| BridgeError::NotFound(format!("flow run '{}'", run.id)))
}

async fn resolve_replayed_trigger_payload(
    state: &AppState,
    project_slug: &str,
    flow_id: &str,
    trigger_id: &str,
    explicit_inputs: Value,
    use_last_real_event: bool,
    replay_trigger_from_run_id: Option<&str>,
) -> BridgeResult<(Value, Option<String>)> {
    let explicit_run_id = replay_trigger_from_run_id
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let historical: Option<FlowLastTriggerEvent> = if let Some(rid) = explicit_run_id {
        let run = state
            .store
            .get_flow_run_with_events(rid)
            .await?
            .map(|d| d.run)
            .ok_or_else(|| {
                BridgeError::InvalidInput(format!(
                    "No historical Flow run '{rid}' found to replay trigger payload from"
                ))
            })?;
        if run.project_slug != project_slug {
            return Err(BridgeError::Forbidden);
        }
        Some(FlowLastTriggerEvent {
            run_id: run.id,
            flow_id: run.flow_id,
            trigger_id: trigger_id.to_string(),
            fired_at: run.started_at,
            payload: run.trigger_payload,
        })
    } else if use_last_real_event {
        let found = state
            .store
            .get_last_real_trigger_event(project_slug, flow_id, trigger_id)
            .await?;
        if found.is_none() {
            return Err(BridgeError::InvalidInput(format!(
                "No previous real trigger event found for flow '{flow_id}' (trigger '{trigger_id}'). Trigger or run the flow live once first, or supply sample inputs."
            )));
        }
        found
    } else {
        None
    };

    let Some(event) = historical else {
        return Ok((explicit_inputs, None));
    };

    let mut merged = match event.payload {
        Value::Object(mut map) => {
            map.remove("_meta");
            map
        }
        other => {
            let mut map = Map::new();
            if !other.is_null() {
                map.insert("payload".to_string(), other);
            }
            map
        }
    };

    if let Value::Object(overrides) = explicit_inputs {
        for (k, v) in overrides {
            if k != "_meta" {
                merged.insert(k, v);
            }
        }
    }

    merged.insert(
        "_meta".to_string(),
        json!({
            "replayed_from_run_id": event.run_id,
            "replayed_event_at": event.fired_at,
            "replayed_from_flow_id": event.flow_id,
            "trigger_id": event.trigger_id,
        }),
    );

    Ok((Value::Object(merged), Some(event.run_id)))
}
