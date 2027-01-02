export type FlowCategory =
  | 'core'
  | 'logic'
  | 'github'
  | 'dev'
  | 'bridge'
  | 'agent'
  | 'custom';

export type FlowRuntime = 'deterministic' | 'hybrid' | 'agentic';

export type FlowSideEffects =
  | 'none'
  | 'read_only'
  | 'workspace_write'
  | 'bridge_write'
  | 'external_write'
  | 'human_gate';

export type FlowDryRunMode =
  | 'execute_readonly'
  | 'simulate'
  | 'mock_output'
  | 'plan_only';

export type FlowStepState =
  | 'queued'
  | 'running'
  | 'waiting_approval'
  | 'waiting_event'
  | 'succeeded'
  | 'failed'
  | 'skipped'
  | 'cancelled'
  | 'simulated';

export type FlowRunState =
  | 'queued'
  | 'running'
  | 'waiting_approval'
  | 'waiting_event'
  | 'succeeded'
  | 'failed'
  | 'cancelled'
  | 'simulated';

export type FlowSource = 'builtin' | 'user' | 'legacy_autopilot';

/** Filter pills inside the Flows sub-tab: All | My Flows | Built-ins */
export type FlowListFilter = 'all' | 'user' | 'builtin';

export type FlowBlockKind = 'trigger' | 'action';

export type FlowInputWidget =
  | 'text'
  | 'textarea'
  | 'select'
  | 'multiselect'
  | 'toggle'
  | 'number'
  | 'code'
  | 'cron'
  | 'magic_var'
  | 'agent_picker'
  | 'channel_picker'
  | 'secret_picker'
  | 'json_schema';

export interface FlowInputUiMeta {
  widget?: FlowInputWidget;
  placeholder?: string;
  supports_magic_vars?: boolean;
  secret?: boolean;
  group?: string;
  depends_on?: string | null;
  options?: string[];
}

export interface FlowInputFieldSpec {
  type: string;
  required?: boolean;
  default?: unknown;
  description?: string;
  validation?: Record<string, unknown>;
  ui?: FlowInputUiMeta;
}

export interface FlowOutputFieldSpec {
  type: string;
  description?: string;
  sample?: unknown;
}

export interface FlowDryRunSpec {
  mode: FlowDryRunMode;
  summary_template: string;
  mock_output?: unknown;
}

export interface FlowBlockDefinition {
  schema?: string;
  id: string;
  version: string;
  kind: FlowBlockKind;
  name: string;
  description: string;
  category: FlowCategory;
  icon: string;
  color: string;
  runtime: FlowRuntime;
  handler: string | null;
  side_effects: FlowSideEffects;
  dry_run: FlowDryRunSpec;
  inputs: Record<string, FlowInputFieldSpec>;
  outputs: Record<string, FlowOutputFieldSpec>;
  model_policy?: Record<string, unknown> | null;
  retry_policy?: Record<string, unknown> | null;
  crystallized_from?: string | null;
  sealed?: boolean;
  tags?: string[];
  source?: string;
  markdown?: string;
}

export interface FlowTriggerBinding {
  use: string;
  with: Record<string, unknown>;
}

export interface FlowStepSpec {
  id: string;
  name: string;
  use: string;
  with: Record<string, unknown>;
  /** `logic.if_else` (`then` / `else`) or `logic.parallel` named lanes. */
  branches?: Record<string, FlowStepSpec[]>;
  /** `logic.switch` named case lanes. */
  cases?: Record<string, FlowStepSpec[]>;
  /** `logic.switch` default fallback lane. */
  default?: FlowStepSpec[];
  /** `logic.for_each` body steps. */
  body?: FlowStepSpec[];
  /** `logic.try_catch` try lane. */
  try?: FlowStepSpec[];
  /** `logic.try_catch` catch/compensation lane. */
  catch?: FlowStepSpec[];
  /** `logic.try_catch` finally lane. */
  finally?: FlowStepSpec[];
  retry_policy?: Record<string, unknown> | null;
  dry_run_override?: FlowDryRunMode | null;
  when?: string | null;
}

export type FlowBudgetExceededAction = 'skip' | 'pause' | 'fail';

export type FlowBudgetStatus = 'ok' | 'warning' | 'exceeded';

export interface FlowLimits {
  max_steps_executed?: number;
  max_duration_secs?: number;
  max_subflow_depth?: number;
  cooldown_secs?: number | null;
  max_runs_per_day?: number | null;
  max_daily_cost_usd?: number | null;
  on_budget_exceeded?: FlowBudgetExceededAction;
}

export interface FlowUsageSummary {
  runs_today: number;
  cost_today_usd: number;
  last_run_at?: string | null;
  cooldown_remaining_secs: number;
  budget_status: FlowBudgetStatus;
  max_runs_per_day?: number | null;
  max_daily_cost_usd?: number | null;
  cooldown_secs?: number | null;
}

export interface FlowLastTriggerEvent {
  run_id: string;
  flow_id: string;
  trigger_id: string;
  fired_at: string;
  payload: Record<string, unknown>;
}

export interface FlowLastEventResponse {
  available: boolean;
  event?: FlowLastTriggerEvent | null;
}

export interface FlowSpec {
  schema?: string;
  id: string;
  version?: string;
  name: string;
  description: string;
  enabled: boolean;
  source: FlowSource;
  builtin_id?: string | null;
  category?: FlowCategory;
  toolchain?: string | null;
  tags?: string[];
  concurrency?: Record<string, unknown> | null;
  limits?: FlowLimits | null;
  trigger: FlowTriggerBinding;
  steps: FlowStepSpec[];
}

export interface FlowRecord {
  id: string;
  project_slug: string;
  name: string;
  description: string;
  source: FlowSource;
  builtin_id?: string | null;
  enabled: boolean;
  trigger_kind: string;
  category?: FlowCategory;
  toolchain?: string | null;
  tags?: string[];
  spec: FlowSpec;
  spec_yaml?: string;
  usage?: FlowUsageSummary | null;
  last_run?: FlowRunSummary | null;
  last_run_id?: string | null;
  last_run_state?: FlowRunState | null;
  last_run_at?: string | null;
  run_count?: number;
  created_by?: string | null;
  created_at?: string;
  updated_at?: string;
}

export type FlowStepDiffKind = 'added' | 'updated' | 'draft_block';

export type FlowPatchOp =
  | {
      op: 'set_meta';
      name?: string;
      description?: string;
      enabled?: boolean;
      tags?: string[];
      limits?: FlowLimits;
    }
  | {
      op: 'set_trigger';
      use?: string;
      with?: Record<string, unknown>;
    }
  | {
      op: 'insert_step';
      step: FlowStepSpec;
      index?: number | null;
      parent_step_id?: string | null;
      lane?: string | null;
    }
  | {
      op: 'update_step';
      step_id: string;
      name?: string;
      use?: string;
      with?: Record<string, unknown>;
    }
  | {
      op: 'move_step';
      step_id: string;
      to_index: number;
      parent_step_id?: string | null;
      lane?: string | null;
    }
  | {
      op: 'remove_step';
      step_id: string;
    }
  | {
      op: 'upsert_draft_block';
      block?: FlowBlockDefinition;
      markdown?: string;
    }
  | {
      op: 'remove_draft_block';
      block_id: string;
    };

export type FlowDraftStatus = 'active' | 'publishing' | 'published' | 'discarded';

export interface FlowDraftPatchRecord {
  source?: 'agent' | 'canvas' | 'system';
  summary?: string;
  ops?: FlowPatchOp[];
  diff_step_ids?: Record<string, FlowStepDiffKind>;
  revision?: number;
  from_revision?: number;
  to_revision?: number;
  actor_kind?: 'user_canvas' | 'agent' | 'system';
  actor_id?: string;
  added_steps?: string[];
  updated_steps?: string[];
  removed_steps?: string[];
  moved_steps?: string[];
  synthesized_blocks?: string[];
  summary_line?: string;
  created_at?: string;
}

export interface FlowDraft {
  id: string;
  project_slug: string;
  flow_id?: string | null;
  revision: number;
  status: FlowDraftStatus;
  thread_id?: string | null;
  assigned_agent_id?: string | null;
  spec: FlowSpec;
  draft_blocks: FlowBlockDefinition[];
  last_patch?: FlowDraftPatchRecord | null;
  created_at?: string;
  updated_at?: string;
}

export interface MutationPlanItem {
  step_id: string;
  block_id: string;
  action_id?: string;
  step_name?: string;
  side_effects: FlowSideEffects;
  dry_run_mode: FlowDryRunMode;
  target?: string | null;
  summary: string;
  payload_preview?: unknown;
}

export interface FlowErrorPayload {
  code?: string;
  message: string;
  hint?: string | null;
}

export interface FlowStepTraceEntry {
  ts?: string;
  kind?: string;
  title: string;
  detail?: string;
  is_error?: boolean;
  attempt?: number;
  repaired?: boolean;
  metadata?: Record<string, unknown>;
}

export interface FlowStepEvent {
  id: string;
  run_id: string;
  seq: number;
  step_id: string;
  block_id: string;
  step_name?: string;
  runtime?: FlowRuntime;
  state: FlowStepState;
  attempt: number;
  raw_inputs: Record<string, unknown>;
  resolved_inputs: Record<string, unknown>;
  output?: unknown;
  trace: FlowStepTraceEntry[];
  error?: FlowErrorPayload | null;
  redacted_secrets: string[];
  duration_ms: number;
  tokens_used: number;
  cost_usd: number;
  child_run_id?: string | null;
  created_at?: string;
}

export interface FlowRunSummary {
  id: string;
  flow_id: string;
  flow_name?: string;
  project_slug: string;
  status: FlowRunState;
  is_dry_run: boolean;
  trigger_event_id?: string | null;
  trigger_summary?: string | null;
  trigger_payload?: Record<string, unknown> | null;
  mutation_plan: MutationPlanItem[];
  started_at: string;
  finished_at?: string | null;
  duration_ms: number;
  total_tokens: number;
  cost_usd: number;
  failed_step_id?: string | null;
  error?: FlowErrorPayload | null;
  parent_run_id?: string | null;
  forked_from_step_id?: string | null;
  debug_thread_id?: string | null;
  approval_id?: string | null;
  started_by?: string | null;
  replayed_from_run_id?: string | null;
  replayed_event_at?: string | null;
}

export interface FlowRunDetail {
  run: FlowRunSummary;
  events: FlowStepEvent[];
  flow?: FlowRecord | null;
  child_runs?: FlowRunSummary[];
}

export interface DebugFlowRunResponse {
  thread_id: string;
  run_id: string;
  message_id?: string | null;
  reused?: boolean;
}

export interface TestFlowBlockResponse {
  valid: boolean;
  block?: FlowBlockDefinition | null;
  errors?: string[];
  diagnostics?: Array<string | { severity?: string; message: string }>;
  warnings?: string[];
  output?: unknown;
  dry_run_preview?: unknown;
  mutation_plan?: MutationPlanItem[];
  trace?: FlowStepTraceEntry[];
  error?: string | null;
}

export interface FlowValidationIssue {
  step_id: string;
  field?: string;
  severity: 'error' | 'warning';
  message: string;
  expr?: string;
}

export interface MagicVariableOption {
  expr: string;
  label: string;
  type: string;
  description?: string;
}

export interface MagicVariableGroup {
  source_id: string;
  source_label: string;
  options: MagicVariableOption[];
}

export interface FlowGraphNode {
  id: string;
  title: string;
  block_id: string;
  category: FlowCategory;
  runtime: FlowRuntime;
  is_trigger: boolean;
  x: number;
  y: number;
  width: number;
  height: number;
  lane_label?: string | null;
}

export interface FlowGraphEdge {
  from: string;
  to: string;
  label: string;
  raw_label: string;
}

export interface FlowGraphLayout {
  width: number;
  height: number;
  nodes: FlowGraphNode[];
  edges: FlowGraphEdge[];
}

// ===== Wave 1 Feature #2: Closed-Loop Agent Fix Proposals =====

export type FlowFixProposalStatus =
  | 'proposed'
  | 'dry_run_passed'
  | 'dry_run_failed'
  | 'applied'
  | 'dismissed';

export interface FlowFixProposal {
  id: string;
  project_slug: string;
  flow_id: string;
  flow_name?: string | null;
  run_id: string;
  thread_id?: string | null;
  failed_step_id?: string | null;
  title: string;
  diagnosis: string;
  ops: FlowPatchOp[];
  status: FlowFixProposalStatus;
  dry_run_id?: string | null;
  dry_run_summary?: string | null;
  applied_run_id?: string | null;
  created_by?: string | null;
  created_at: string;
  updated_at: string;
}

export interface FlowFixProposalActionResult {
  proposal: FlowFixProposal;
  run?: FlowRunDetail | null;
  flow?: FlowRecord | null;
}

// ===== Wave 1 Feature #3: One-Tap Crystallize =====

export interface BlockExecutionSample {
  run_id: string;
  step_id: string;
  resolved_inputs: Record<string, unknown>;
  output: unknown;
  duration_ms: number;
  tokens_used: number;
  cost_usd: number;
  created_at: string;
}

export interface CrystallizeReadiness {
  block_id?: string;
  eligible: boolean;
  sample_count: number;
  min_samples: number;
  avg_duration_ms: number;
  avg_cost_usd: number;
  already_crystallized: boolean;
  crystallized_from?: string | null;
  samples: BlockExecutionSample[];
}

export interface CrystallizeVerifyCase {
  run_id: string;
  matched: boolean;
  expected_output: unknown;
  actual_output: unknown;
  diff_summary?: string | null;
}

export interface CrystallizeResult {
  block: FlowBlockDefinition;
  verified_cases: CrystallizeVerifyCase[];
  match_rate: number;
  promoted: boolean;
  previous_markdown?: string | null;
}

// ===== Wave 1 Feature #4: Run-to-Run Diff & Pinned Test Fixtures =====

export interface FlowTestFixture {
  id: string;
  project_slug: string;
  flow_id: string;
  name: string;
  description?: string | null;
  source_run_id?: string | null;
  trigger_id: string;
  trigger_payload: Record<string, unknown>;
  expected_status?: FlowRunState | null;
  created_by?: string | null;
  created_at: string;
}

export interface FlowFixtureCaseResult {
  fixture_id: string;
  fixture_name: string;
  run_id: string;
  passed: boolean;
  expected_status?: FlowRunState | null;
  actual_status: FlowRunState;
  duration_ms: number;
  failed_step_id?: string | null;
  error_message?: string | null;
}

export interface FlowFixtureSuiteResult {
  flow_id: string;
  draft_id?: string | null;
  total: number;
  passed: number;
  failed: number;
  all_passed: boolean;
  cases: FlowFixtureCaseResult[];
}

export type StepDiffStatus =
  | 'unchanged'
  | 'output_changed'
  | 'status_changed'
  | 'branch_diverged'
  | 'added'
  | 'removed';

export interface FlowStepDiff {
  step_id: string;
  step_name?: string | null;
  block_id: string;
  status: StepDiffStatus;
  base_state?: FlowStepState | null;
  target_state?: FlowStepState | null;
  base_duration_ms?: number | null;
  target_duration_ms?: number | null;
  duration_delta_ms?: number | null;
  base_inputs?: Record<string, unknown> | null;
  target_inputs?: Record<string, unknown> | null;
  base_output?: unknown;
  target_output?: unknown;
  changed_paths?: string[];
  summary?: string | null;
}

export interface FlowRunDiff {
  base_run: FlowRunSummary;
  target_run: FlowRunSummary;
  status_changed: boolean;
  duration_delta_ms: number;
  tokens_delta: number;
  cost_delta_usd: number;
  diverged_at_step_id?: string | null;
  steps: FlowStepDiff[];
}

// ===== Wave 1 Feature #8: Shareable Flow Packs =====

export interface FlowPackBlock {
  id: string;
  kind: FlowBlockKind;
  version?: string;
  markdown: string;
}

export interface FlowPack {
  schema: string;
  exported_at: string;
  flow_id: string;
  flow_name: string;
  flow_yaml: string;
  custom_blocks: FlowPackBlock[];
}

export interface FlowPackImportResult {
  flow: FlowRecord;
  imported_blocks: FlowBlockDefinition[];
  skipped_blocks?: string[];
  warnings?: string[];
}
