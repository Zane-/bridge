import { Platform } from 'react-native';

import { ApiError, type ApiClientConfig } from '@/lib/api';
import type {
  BlockExecutionSample,
  CrystallizeReadiness,
  CrystallizeResult,
  DebugFlowRunResponse,
  FlowBlockDefinition,
  FlowBudgetStatus,
  FlowDraft,
  FlowDraftPatchRecord,
  FlowFixProposal,
  FlowFixProposalActionResult,
  FlowFixtureCaseResult,
  FlowFixtureSuiteResult,
  FlowLastEventResponse,
  FlowLastTriggerEvent,
  FlowListFilter,
  FlowPack,
  FlowPackImportResult,
  FlowPatchOp,
  FlowRecord,
  FlowRunDetail,
  FlowRunDiff,
  FlowRunState,
  FlowRunSummary,
  FlowSpec,
  FlowStepDiff,
  FlowStepDiffKind,
  FlowStepEvent,
  FlowStepTraceEntry,
  FlowTestFixture,
  FlowUsageSummary,
  MutationPlanItem,
  StepDiffStatus,
  TestFlowBlockResponse,
} from '@/types/flows';

function isRecord(value: unknown): value is Record<string, unknown> {
  return Boolean(value && typeof value === 'object' && !Array.isArray(value));
}

function buildQuery(
  params?: Record<string, string | number | boolean | undefined | null>,
): string {
  if (!params) return '';
  const search = new URLSearchParams();
  for (const [k, v] of Object.entries(params)) {
    if (v !== undefined && v !== null && v !== '') {
      search.set(k, String(v));
    }
  }
  const str = search.toString();
  return str ? `?${str}` : '';
}

function unwrapObject<T>(raw: unknown, key: string): T {
  if (raw && typeof raw === 'object' && key in raw) {
    const val = (raw as Record<string, unknown>)[key];
    if (val && typeof val === 'object') return val as T;
  }
  return raw as T;
}

function unwrapArray<T>(raw: unknown, ...keys: string[]): T[] {
  if (Array.isArray(raw)) return raw as T[];
  if (raw && typeof raw === 'object') {
    const rec = raw as Record<string, unknown>;
    for (const k of keys) {
      if (Array.isArray(rec[k])) return rec[k] as T[];
    }
  }
  return [];
}

function normalizeBlock(raw: unknown): FlowBlockDefinition {
  const rec = isRecord(raw) ? raw : {};
  const inner = isRecord(rec.definition) ? rec.definition : rec;
  const dryRunRaw = isRecord(inner.dry_run) ? inner.dry_run : {};
  return {
    ...(inner as unknown as FlowBlockDefinition),
    id:
      (typeof inner.id === 'string' && inner.id) ||
      (typeof rec.block_id === 'string' && rec.block_id) ||
      (typeof rec.id === 'string' && rec.id) ||
      '',
    version: typeof inner.version === 'string' && inner.version ? inner.version : '1.0.0',
    kind: inner.kind === 'trigger' ? 'trigger' : 'action',
    name: typeof inner.name === 'string' ? inner.name : String(inner.id ?? ''),
    description: typeof inner.description === 'string' ? inner.description : '',
    inputs: isRecord(inner.inputs)
      ? (inner.inputs as FlowBlockDefinition['inputs'])
      : {},
    outputs: isRecord(inner.outputs)
      ? (inner.outputs as FlowBlockDefinition['outputs'])
      : {},
    dry_run: {
      mode: (dryRunRaw.mode as FlowBlockDefinition['dry_run']['mode']) ?? 'plan_only',
      summary_template:
        typeof dryRunRaw.summary_template === 'string' ? dryRunRaw.summary_template : '',
      ...(dryRunRaw.mock_output !== undefined ? { mock_output: dryRunRaw.mock_output } : {}),
    },
    source:
      typeof rec.source === 'string'
        ? rec.source
        : typeof inner.source === 'string'
          ? inner.source
          : undefined,
    markdown:
      typeof rec.markdown === 'string'
        ? rec.markdown
        : typeof inner.markdown === 'string'
          ? inner.markdown
          : undefined,
  };
}

function normalizeMutationItem(raw: unknown): MutationPlanItem {
  const rec = isRecord(raw) ? raw : {};
  const blockId =
    (typeof rec.block_id === 'string' && rec.block_id) ||
    (typeof rec.action_id === 'string' && rec.action_id) ||
    '';
  return {
    ...(rec as unknown as MutationPlanItem),
    step_id: typeof rec.step_id === 'string' ? rec.step_id : '',
    block_id: blockId,
    action_id: blockId,
    summary: typeof rec.summary === 'string' ? rec.summary : '',
  };
}

function normalizeTrace(raw: unknown): FlowStepTraceEntry[] {
  if (Array.isArray(raw)) {
    return raw.map((item) => {
      if (typeof item === 'string') {
        return { title: item };
      }
      if (isRecord(item)) {
        const kind = typeof item.kind === 'string' ? item.kind : undefined;
        const isErr = Boolean(item.is_error) || (kind === 'schema_validation' && item.valid === false);
        return {
          ts:
            (typeof item.ts === 'string' && item.ts) ||
            (typeof item.timestamp === 'string' && item.timestamp) ||
            undefined,
          kind,
          title:
            (typeof item.title === 'string' && item.title) ||
            (typeof item.summary === 'string' && item.summary) ||
            (typeof item.kind === 'string' && item.kind) ||
            (typeof item.command === 'string' && item.command) ||
            'Trace Event',
          detail:
            typeof item.detail === 'string'
              ? item.detail
              : typeof item.message === 'string'
                ? item.message
                : item.detail !== undefined && item.detail !== null
                  ? JSON.stringify(item.detail, null, 2)
                  : undefined,
          is_error: isErr,
          attempt: typeof item.attempt === 'number' ? item.attempt : undefined,
          repaired:
            typeof item.repaired === 'boolean'
              ? item.repaired
              : kind === 'schema_retry' && !isErr
                ? true
                : undefined,
          metadata: isRecord(item.metadata) ? item.metadata : undefined,
        };
      }
      return { title: String(item) };
    });
  }
  if (typeof raw === 'string' && raw.trim()) {
    return [{ title: 'Trace', detail: raw }];
  }
  if (isRecord(raw)) {
    const entries: FlowStepTraceEntry[] = [];
    if (Array.isArray(raw.entries)) {
      return normalizeTrace(raw.entries);
    }
    if (typeof raw.command === 'string') {
      entries.push({
        kind: 'command',
        title: raw.command,
        detail:
          raw.exit_code !== undefined ? `exit_code=${String(raw.exit_code)}` : undefined,
        is_error: typeof raw.exit_code === 'number' && raw.exit_code !== 0,
      });
    }
    if (typeof raw.stdout === 'string' && raw.stdout.trim()) {
      entries.push({ kind: 'stdout', title: 'stdout', detail: raw.stdout });
    }
    if (typeof raw.stderr === 'string' && raw.stderr.trim()) {
      entries.push({ kind: 'stderr', title: 'stderr', detail: raw.stderr, is_error: true });
    }
    if (typeof raw.prompt === 'string' && raw.prompt.trim()) {
      entries.push({ kind: 'prompt', title: 'Agent Prompt', detail: raw.prompt });
    }
    if (typeof raw.reasoning === 'string' && raw.reasoning.trim()) {
      entries.push({ kind: 'reasoning', title: 'Agent Reasoning', detail: raw.reasoning });
    }
    if (Array.isArray(raw.tool_calls)) {
      for (const tc of raw.tool_calls) {
        entries.push(
          isRecord(tc)
            ? {
                kind: 'tool_call',
                title: String(tc.tool ?? tc.name ?? 'Tool Call'),
                detail: JSON.stringify(tc, null, 2),
              }
            : { kind: 'tool_call', title: String(tc) },
        );
      }
    }
    if (entries.length === 0 && Object.keys(raw).length > 0) {
      entries.push({
        kind: typeof raw.kind === 'string' ? raw.kind : 'trace',
        title: typeof raw.title === 'string' ? raw.title : 'Execution Trace',
        detail: JSON.stringify(raw, null, 2),
      });
    }
    return entries;
  }
  return [];
}

function normalizeStepEvent(raw: unknown): FlowStepEvent {
  const rec = isRecord(raw) ? raw : {};
  return {
    ...(rec as unknown as FlowStepEvent),
    id: typeof rec.id === 'string' ? rec.id : '',
    run_id: typeof rec.run_id === 'string' ? rec.run_id : '',
    seq: typeof rec.seq === 'number' ? rec.seq : 0,
    step_id: typeof rec.step_id === 'string' ? rec.step_id : '',
    block_id: typeof rec.block_id === 'string' ? rec.block_id : '',
    attempt: typeof rec.attempt === 'number' ? rec.attempt : 1,
    raw_inputs: isRecord(rec.raw_inputs) ? rec.raw_inputs : {},
    resolved_inputs: isRecord(rec.resolved_inputs) ? rec.resolved_inputs : {},
    trace: normalizeTrace(rec.trace),
    redacted_secrets: Array.isArray(rec.redacted_secrets)
      ? rec.redacted_secrets.map((s) => String(s))
      : [],
    duration_ms: typeof rec.duration_ms === 'number' ? rec.duration_ms : 0,
    tokens_used: typeof rec.tokens_used === 'number' ? rec.tokens_used : 0,
    cost_usd: typeof rec.cost_usd === 'number' ? rec.cost_usd : 0,
    child_run_id: typeof rec.child_run_id === 'string' && rec.child_run_id ? rec.child_run_id : null,
  };
}

function normalizeUsageSummary(raw: unknown): FlowUsageSummary | null {
  if (!isRecord(raw)) return null;
  const statusRaw = raw.budget_status;
  const budgetStatus: FlowBudgetStatus =
    statusRaw === 'warning' || statusRaw === 'exceeded' ? statusRaw : 'ok';
  return {
    runs_today: typeof raw.runs_today === 'number' ? raw.runs_today : 0,
    cost_today_usd: typeof raw.cost_today_usd === 'number' ? raw.cost_today_usd : 0,
    last_run_at: typeof raw.last_run_at === 'string' ? raw.last_run_at : null,
    cooldown_remaining_secs:
      typeof raw.cooldown_remaining_secs === 'number' ? raw.cooldown_remaining_secs : 0,
    budget_status: budgetStatus,
    max_runs_per_day:
      typeof raw.max_runs_per_day === 'number' ? raw.max_runs_per_day : null,
    max_daily_cost_usd:
      typeof raw.max_daily_cost_usd === 'number' ? raw.max_daily_cost_usd : null,
    cooldown_secs: typeof raw.cooldown_secs === 'number' ? raw.cooldown_secs : null,
  };
}

function normalizeLastEventResponse(raw: unknown): FlowLastEventResponse {
  if (!isRecord(raw)) return { available: false, event: null };
  const evRaw = isRecord(raw.event) ? raw.event : null;
  if (!evRaw) {
    return { available: false, event: null };
  }
  const event: FlowLastTriggerEvent = {
    run_id: typeof evRaw.run_id === 'string' ? evRaw.run_id : '',
    flow_id: typeof evRaw.flow_id === 'string' ? evRaw.flow_id : '',
    trigger_id: typeof evRaw.trigger_id === 'string' ? evRaw.trigger_id : '',
    fired_at: typeof evRaw.fired_at === 'string' ? evRaw.fired_at : '',
    payload: isRecord(evRaw.payload) ? evRaw.payload : {},
  };
  return {
    available: raw.available !== false && Boolean(event.run_id),
    event,
  };
}

function normalizeRunSummary(raw: unknown): FlowRunSummary {
  const rec = isRecord(raw) ? raw : {};
  const triggerPayload = isRecord(rec.trigger_payload) ? rec.trigger_payload : null;
  const meta = triggerPayload && isRecord(triggerPayload._meta) ? triggerPayload._meta : null;
  const replayedFromRunId =
    (typeof rec.replayed_from_run_id === 'string' && rec.replayed_from_run_id) ||
    (triggerPayload && typeof triggerPayload.replayed_from_run_id === 'string'
      ? triggerPayload.replayed_from_run_id
      : null) ||
    (meta && typeof meta.replayed_from_run_id === 'string' ? meta.replayed_from_run_id : null) ||
    null;
  const replayedEventAt =
    (typeof rec.replayed_event_at === 'string' && rec.replayed_event_at) ||
    (triggerPayload && typeof triggerPayload.replayed_event_at === 'string'
      ? triggerPayload.replayed_event_at
      : null) ||
    (meta && typeof meta.replayed_event_at === 'string' ? meta.replayed_event_at : null) ||
    null;
  return {
    ...(rec as unknown as FlowRunSummary),
    id: typeof rec.id === 'string' ? rec.id : '',
    flow_id: typeof rec.flow_id === 'string' ? rec.flow_id : '',
    project_slug: typeof rec.project_slug === 'string' ? rec.project_slug : '',
    is_dry_run: Boolean(rec.is_dry_run),
    mutation_plan: Array.isArray(rec.mutation_plan)
      ? rec.mutation_plan.map(normalizeMutationItem)
      : [],
    started_at: typeof rec.started_at === 'string' ? rec.started_at : '',
    duration_ms: typeof rec.duration_ms === 'number' ? rec.duration_ms : 0,
    total_tokens: typeof rec.total_tokens === 'number' ? rec.total_tokens : 0,
    cost_usd: typeof rec.cost_usd === 'number' ? rec.cost_usd : 0,
    replayed_from_run_id: replayedFromRunId,
    replayed_event_at: replayedEventAt,
  };
}

function normalizeFlowRecord(raw: unknown): FlowRecord {
  const rec = isRecord(raw) ? raw : {};
  const spec = isRecord(rec.spec) ? (rec.spec as unknown as FlowSpec) : undefined;
  let lastRun: FlowRunSummary | null | undefined = isRecord(rec.last_run)
    ? normalizeRunSummary(rec.last_run)
    : (rec.last_run as null | undefined);
  if (
    !lastRun &&
    typeof rec.last_run_id === 'string' &&
    rec.last_run_id &&
    typeof rec.last_run_state === 'string'
  ) {
    lastRun = {
      id: rec.last_run_id,
      flow_id: typeof rec.id === 'string' ? rec.id : '',
      flow_name: typeof rec.name === 'string' ? rec.name : undefined,
      project_slug: typeof rec.project_slug === 'string' ? rec.project_slug : '',
      status: rec.last_run_state as FlowRunState,
      is_dry_run: rec.last_run_state === 'simulated',
      mutation_plan: [],
      started_at: typeof rec.last_run_at === 'string' ? rec.last_run_at : '',
      duration_ms: 0,
      total_tokens: 0,
      cost_usd: 0,
    };
  }
  return {
    ...(rec as unknown as FlowRecord),
    category: (rec.category as FlowRecord['category']) ?? spec?.category,
    toolchain: (rec.toolchain as string | null | undefined) ?? spec?.toolchain ?? null,
    tags: Array.isArray(rec.tags) ? (rec.tags as string[]) : spec?.tags,
    usage: normalizeUsageSummary(rec.usage),
    last_run: lastRun ?? null,
  };
}

function normalizeDraftPatch(raw: unknown): FlowDraftPatchRecord | null {
  if (!isRecord(raw)) return null;
  const diffMap: Record<string, FlowStepDiffKind> = isRecord(raw.diff_step_ids)
    ? { ...(raw.diff_step_ids as Record<string, FlowStepDiffKind>) }
    : {};
  if (Array.isArray(raw.added_steps)) {
    for (const id of raw.added_steps) {
      if (typeof id === 'string') diffMap[id] = 'added';
    }
  }
  if (Array.isArray(raw.updated_steps)) {
    for (const id of raw.updated_steps) {
      if (typeof id === 'string' && !diffMap[id]) diffMap[id] = 'updated';
    }
  }
  if (Array.isArray(raw.moved_steps)) {
    for (const id of raw.moved_steps) {
      if (typeof id === 'string' && !diffMap[id]) diffMap[id] = 'updated';
    }
  }
  const actorKind = raw.actor_kind;
  const source: FlowDraftPatchRecord['source'] =
    raw.source === 'agent' || raw.source === 'canvas' || raw.source === 'system'
      ? raw.source
      : actorKind === 'agent'
        ? 'agent'
        : actorKind === 'user_canvas'
          ? 'canvas'
          : actorKind === 'system'
            ? 'system'
            : undefined;
  return {
    ...(raw as unknown as FlowDraftPatchRecord),
    source,
    summary:
      (typeof raw.summary === 'string' && raw.summary) ||
      (typeof raw.summary_line === 'string' && raw.summary_line) ||
      undefined,
    revision:
      typeof raw.revision === 'number'
        ? raw.revision
        : typeof raw.to_revision === 'number'
          ? raw.to_revision
          : undefined,
    diff_step_ids: Object.keys(diffMap).length > 0 ? diffMap : undefined,
  };
}

function normalizeDraft(raw: unknown): FlowDraft {
  const rec = isRecord(raw) ? raw : {};
  return {
    ...(rec as unknown as FlowDraft),
    draft_blocks: Array.isArray(rec.draft_blocks) ? rec.draft_blocks.map(normalizeBlock) : [],
    last_patch: normalizeDraftPatch(rec.last_patch),
  };
}

function normalizeRunDetail(raw: unknown): FlowRunDetail {
  const rec = isRecord(raw) ? raw : {};
  const rawEvents = Array.isArray(rec.events)
    ? rec.events
    : Array.isArray(rec.step_events)
      ? rec.step_events
      : [];
  const events = rawEvents.map(normalizeStepEvent);
  const childRuns = Array.isArray(rec.child_runs)
    ? rec.child_runs.map(normalizeRunSummary)
    : undefined;
  if (isRecord(rec.run)) {
    return {
      run: normalizeRunSummary(rec.run),
      events,
      flow: isRecord(rec.flow) ? normalizeFlowRecord(rec.flow) : null,
      ...(childRuns ? { child_runs: childRuns } : {}),
    };
  }
  return {
    run: normalizeRunSummary(rec),
    events,
    flow: null,
    ...(childRuns ? { child_runs: childRuns } : {}),
  };
}

function normalizeFixProposal(raw: unknown): FlowFixProposal {
  const rec = isRecord(raw) ? raw : {};
  return {
    ...(rec as unknown as FlowFixProposal),
    id: typeof rec.id === 'string' ? rec.id : '',
    project_slug: typeof rec.project_slug === 'string' ? rec.project_slug : '',
    flow_id: typeof rec.flow_id === 'string' ? rec.flow_id : '',
    run_id: typeof rec.run_id === 'string' ? rec.run_id : '',
    title: typeof rec.title === 'string' ? rec.title : 'Flow Fix Proposal',
    diagnosis: typeof rec.diagnosis === 'string' ? rec.diagnosis : '',
    ops: Array.isArray(rec.ops) ? (rec.ops as FlowPatchOp[]) : [],
    status: (typeof rec.status === 'string'
      ? rec.status
      : 'proposed') as FlowFixProposal['status'],
    created_at: typeof rec.created_at === 'string' ? rec.created_at : '',
    updated_at: typeof rec.updated_at === 'string' ? rec.updated_at : '',
  };
}

function normalizeFixture(raw: unknown): FlowTestFixture {
  const rec = isRecord(raw) ? raw : {};
  return {
    ...(rec as unknown as FlowTestFixture),
    id: typeof rec.id === 'string' ? rec.id : '',
    project_slug: typeof rec.project_slug === 'string' ? rec.project_slug : '',
    flow_id: typeof rec.flow_id === 'string' ? rec.flow_id : '',
    name: typeof rec.name === 'string' ? rec.name : 'Pinned Fixture',
    trigger_id: typeof rec.trigger_id === 'string' ? rec.trigger_id : '',
    trigger_payload: isRecord(rec.trigger_payload) ? rec.trigger_payload : {},
    created_at: typeof rec.created_at === 'string' ? rec.created_at : '',
  };
}

function normalizeFixtureSuiteResult(raw: unknown): FlowFixtureSuiteResult {
  const rec = isRecord(raw) ? raw : {};
  const inner = isRecord(rec.result) ? rec.result : rec;
  const cases: FlowFixtureCaseResult[] = Array.isArray(inner.cases)
    ? inner.cases.map((c) => {
        const cr = isRecord(c) ? c : {};
        return {
          fixture_id: typeof cr.fixture_id === 'string' ? cr.fixture_id : '',
          fixture_name: typeof cr.fixture_name === 'string' ? cr.fixture_name : '',
          run_id: typeof cr.run_id === 'string' ? cr.run_id : '',
          passed: Boolean(cr.passed),
          expected_status: (typeof cr.expected_status === 'string'
            ? cr.expected_status
            : null) as FlowRunState | null,
          actual_status: (typeof cr.actual_status === 'string'
            ? cr.actual_status
            : 'simulated') as FlowRunState,
          duration_ms: typeof cr.duration_ms === 'number' ? cr.duration_ms : 0,
          failed_step_id: typeof cr.failed_step_id === 'string' ? cr.failed_step_id : null,
          error_message: typeof cr.error_message === 'string' ? cr.error_message : null,
        };
      })
    : [];
  const total = typeof inner.total === 'number' ? inner.total : cases.length;
  const passed =
    typeof inner.passed === 'number' ? inner.passed : cases.filter((c) => c.passed).length;
  const failed = typeof inner.failed === 'number' ? inner.failed : Math.max(0, total - passed);
  return {
    flow_id: typeof inner.flow_id === 'string' ? inner.flow_id : '',
    draft_id: typeof inner.draft_id === 'string' ? inner.draft_id : null,
    total,
    passed,
    failed,
    all_passed:
      typeof inner.all_passed === 'boolean' ? inner.all_passed : total > 0 && failed === 0,
    cases,
  };
}

function normalizeRunDiff(raw: unknown): FlowRunDiff {
  const rec = isRecord(raw) ? raw : {};
  const inner = isRecord(rec.diff) ? rec.diff : rec;
  const steps: FlowStepDiff[] = Array.isArray(inner.steps)
    ? inner.steps.map((s) => {
        const sr = isRecord(s) ? s : {};
        return {
          ...(sr as unknown as FlowStepDiff),
          step_id: typeof sr.step_id === 'string' ? sr.step_id : '',
          block_id: typeof sr.block_id === 'string' ? sr.block_id : '',
          status: (typeof sr.status === 'string' ? sr.status : 'unchanged') as StepDiffStatus,
          changed_paths: Array.isArray(sr.changed_paths)
            ? sr.changed_paths.map((p) => String(p))
            : [],
        };
      })
    : [];
  return {
    base_run: normalizeRunSummary(inner.base_run),
    target_run: normalizeRunSummary(inner.target_run),
    status_changed: Boolean(inner.status_changed),
    duration_delta_ms:
      typeof inner.duration_delta_ms === 'number' ? inner.duration_delta_ms : 0,
    tokens_delta: typeof inner.tokens_delta === 'number' ? inner.tokens_delta : 0,
    cost_delta_usd: typeof inner.cost_delta_usd === 'number' ? inner.cost_delta_usd : 0,
    diverged_at_step_id:
      typeof inner.diverged_at_step_id === 'string' ? inner.diverged_at_step_id : null,
    steps,
  };
}

function normalizeCrystallizeReadiness(raw: unknown): CrystallizeReadiness {
  const rec = isRecord(raw) ? raw : {};
  const r = isRecord(rec.readiness) ? rec.readiness : rec;
  const rawSamples = Array.isArray(rec.samples)
    ? rec.samples
    : Array.isArray(r.samples)
      ? r.samples
      : [];
  const samples: BlockExecutionSample[] = rawSamples.map((s) => {
    const sr = isRecord(s) ? s : {};
    return {
      run_id: typeof sr.run_id === 'string' ? sr.run_id : '',
      step_id: typeof sr.step_id === 'string' ? sr.step_id : '',
      resolved_inputs: isRecord(sr.resolved_inputs) ? sr.resolved_inputs : {},
      output: sr.output,
      duration_ms: typeof sr.duration_ms === 'number' ? sr.duration_ms : 0,
      tokens_used: typeof sr.tokens_used === 'number' ? sr.tokens_used : 0,
      cost_usd: typeof sr.cost_usd === 'number' ? sr.cost_usd : 0,
      created_at: typeof sr.created_at === 'string' ? sr.created_at : '',
    };
  });
  return {
    block_id: typeof r.block_id === 'string' ? r.block_id : undefined,
    eligible: Boolean(r.eligible),
    sample_count: typeof r.sample_count === 'number' ? r.sample_count : samples.length,
    min_samples: typeof r.min_samples === 'number' ? r.min_samples : 3,
    avg_duration_ms: typeof r.avg_duration_ms === 'number' ? r.avg_duration_ms : 0,
    avg_cost_usd: typeof r.avg_cost_usd === 'number' ? r.avg_cost_usd : 0,
    already_crystallized: Boolean(r.already_crystallized),
    crystallized_from:
      typeof r.crystallized_from === 'string' ? r.crystallized_from : null,
    samples,
  };
}

export function createFlowsApi(config: ApiClientConfig) {
  async function request<T>(
    method: 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE',
    path: string,
    body?: unknown,
    timeoutMs = 20_000,
  ): Promise<T> {
    const base = config.getServerUrl().trim().replace(/\/+$/, '');
    const url = `${base}${path}`;
    const headers: Record<string, string> = {
      Accept: 'application/json',
    };
    if (method === 'GET') {
      headers['Cache-Control'] = 'no-cache';
      headers.Pragma = 'no-cache';
    }
    const isWeb = Platform.OS === 'web';
    const token = config.getToken().trim();
    if (!isWeb && token) {
      headers.Authorization = `Bearer ${token}`;
    }

    const controller = typeof AbortController !== 'undefined' ? new AbortController() : null;
    const timeoutId =
      controller && timeoutMs > 0
        ? setTimeout(() => {
            controller.abort();
          }, timeoutMs)
        : null;

    const init: RequestInit = {
      method,
      headers,
      ...(isWeb ? { credentials: 'include' as const, cache: 'no-store' as const } : {}),
      ...(controller ? { signal: controller.signal } : {}),
    };

    if (body !== undefined) {
      headers['Content-Type'] = 'application/json';
      init.body = JSON.stringify(body);
    }

    let res: Response;
    try {
      res = await fetch(url, init);
    } finally {
      if (timeoutId !== null) clearTimeout(timeoutId);
    }

    if (res.status === 401) {
      config.onUnauthorized?.();
    }

    const text = await res.text();
    let parsed: unknown = null;
    if (text) {
      try {
        parsed = JSON.parse(text);
      } catch {
        parsed = text;
      }
    }

    if (!res.ok) {
      let errMsg = `HTTP ${res.status}`;
      if (isRecord(parsed)) {
        if (typeof parsed.error === 'string' && parsed.error.trim()) {
          errMsg = parsed.error.trim();
        } else if (typeof parsed.message === 'string' && parsed.message.trim()) {
          errMsg = parsed.message.trim();
        }
      } else if (typeof parsed === 'string' && parsed.trim()) {
        errMsg = parsed.trim();
      }
      throw new ApiError(res.status, errMsg, parsed);
    }

    return parsed as T;
  }

  return {
    listFlows: async (project: string, filter: FlowListFilter = 'all'): Promise<FlowRecord[]> => {
      const raw = await request<unknown>(
        'GET',
        `/api/flows${buildQuery({ project, filter })}`,
      );
      return unwrapArray<unknown>(raw, 'flows', 'items').map(normalizeFlowRecord);
    },

    getFlow: async (id: string, project?: string): Promise<FlowRecord> => {
      const raw = await request<unknown>(
        'GET',
        `/api/flows/${encodeURIComponent(id)}${buildQuery({ project })}`,
      );
      return normalizeFlowRecord(unwrapObject<unknown>(raw, 'flow'));
    },

    upsertFlow: async (payload: {
      project_slug: string;
      id?: string;
      spec?: FlowSpec;
      spec_yaml?: string;
      name?: string;
      description?: string;
      enabled?: boolean;
    }): Promise<FlowRecord> => {
      const raw = await request<unknown>('POST', '/api/flows', payload);
      return normalizeFlowRecord(unwrapObject<unknown>(raw, 'flow'));
    },

    updateFlow: async (
      id: string,
      payload: {
        project_slug?: string;
        spec?: FlowSpec;
        spec_yaml?: string;
        name?: string;
        description?: string;
        enabled?: boolean;
      },
    ): Promise<FlowRecord> => {
      const raw = await request<unknown>('PUT', `/api/flows/${encodeURIComponent(id)}`, payload);
      return normalizeFlowRecord(unwrapObject<unknown>(raw, 'flow'));
    },

    deleteFlow: (id: string, project?: string) =>
      request<{ deleted?: boolean; id?: string }>(
        'DELETE',
        `/api/flows/${encodeURIComponent(id)}${buildQuery({ project })}`,
      ),

    toggleFlow: async (id: string, enabled?: boolean, project?: string): Promise<FlowRecord> => {
      const raw = await request<unknown>(
        'POST',
        `/api/flows/${encodeURIComponent(id)}/toggle${buildQuery({ project })}`,
        {
          ...(project ? { project_slug: project } : {}),
          ...(enabled !== undefined ? { enabled } : {}),
        },
      );
      return normalizeFlowRecord(unwrapObject<unknown>(raw, 'flow'));
    },

    cloneFlow: async (
      id: string,
      payload?: { project_slug?: string; name?: string; new_id?: string },
    ): Promise<FlowRecord> => {
      const raw = await request<unknown>(
        'POST',
        `/api/flows/${encodeURIComponent(id)}/clone`,
        payload ?? {},
      );
      return normalizeFlowRecord(unwrapObject<unknown>(raw, 'flow'));
    },

    runFlow: async (
      id: string,
      payload?: {
        project_slug?: string;
        dry_run?: boolean;
        inputs?: Record<string, unknown>;
        use_last_real_event?: boolean;
        replay_trigger_from_run_id?: string;
        override_budget?: boolean;
      },
    ): Promise<FlowRunDetail> => {
      const raw = await request<unknown>(
        'POST',
        `/api/flows/${encodeURIComponent(id)}/run`,
        {
          dry_run: payload?.dry_run ?? false,
          inputs: payload?.inputs ?? {},
          ...(payload?.project_slug ? { project_slug: payload.project_slug } : {}),
          ...(payload?.use_last_real_event !== undefined
            ? { use_last_real_event: payload.use_last_real_event }
            : {}),
          ...(payload?.replay_trigger_from_run_id
            ? { replay_trigger_from_run_id: payload.replay_trigger_from_run_id }
            : {}),
          ...(payload?.override_budget !== undefined
            ? { override_budget: payload.override_budget }
            : {}),
        },
        45_000,
      );
      return normalizeRunDetail(raw);
    },

    getFlowLastEvent: async (id: string, project?: string): Promise<FlowLastEventResponse> => {
      const raw = await request<unknown>(
        'GET',
        `/api/flows/${encodeURIComponent(id)}/last-event${buildQuery({ project })}`,
      );
      return normalizeLastEventResponse(raw);
    },

    listFlowBlocks: async (project?: string): Promise<FlowBlockDefinition[]> => {
      const raw = await request<unknown>(
        'GET',
        `/api/flows/blocks${buildQuery({ project })}`,
      );
      return unwrapArray<unknown>(raw, 'blocks', 'items').map(normalizeBlock);
    },

    upsertFlowBlock: async (payload: {
      project_slug?: string;
      markdown: string;
      kind?: 'trigger' | 'action';
    }): Promise<FlowBlockDefinition> => {
      const raw = await request<unknown>('POST', '/api/flows/blocks', payload);
      return normalizeBlock(unwrapObject<unknown>(raw, 'block'));
    },

    deleteFlowBlock: (id: string, project?: string) =>
      request<{ deleted?: boolean; id?: string }>(
        'DELETE',
        `/api/flows/blocks/${encodeURIComponent(id)}${buildQuery({ project })}`,
      ),

    testFlowBlock: async (payload: {
      project_slug?: string;
      block_id?: string;
      markdown?: string;
      inputs?: Record<string, unknown>;
      sample_inputs?: Record<string, unknown>;
      dry_run?: boolean;
    }): Promise<TestFlowBlockResponse> => {
      const raw = await request<TestFlowBlockResponse>('POST', '/api/flows/blocks/test', {
        ...payload,
        inputs: payload.inputs ?? payload.sample_inputs ?? {},
        dry_run: payload.dry_run ?? true,
      });
      return {
        ...raw,
        block: raw.block ? normalizeBlock(raw.block) : raw.block,
        mutation_plan: Array.isArray(raw.mutation_plan)
          ? raw.mutation_plan.map(normalizeMutationItem)
          : raw.mutation_plan,
        trace: raw.trace !== undefined ? normalizeTrace(raw.trace) : raw.trace,
      };
    },

    listFlowDrafts: async (project: string): Promise<FlowDraft[]> => {
      const raw = await request<unknown>(
        'GET',
        `/api/flows/drafts${buildQuery({ project })}`,
      );
      return unwrapArray<unknown>(raw, 'drafts', 'items').map(normalizeDraft);
    },

    createFlowDraft: async (payload: {
      project_slug: string;
      prompt?: string;
      flow_id?: string;
      agent_id?: string;
      name?: string;
      spec?: FlowSpec;
    }): Promise<FlowDraft> => {
      const raw = await request<unknown>('POST', '/api/flows/drafts', payload, 30_000);
      const draft = normalizeDraft(unwrapObject<unknown>(raw, 'draft'));
      if (
        raw &&
        typeof raw === 'object' &&
        'thread_id' in raw &&
        typeof (raw as { thread_id?: unknown }).thread_id === 'string' &&
        !draft.thread_id
      ) {
        return { ...draft, thread_id: (raw as { thread_id: string }).thread_id };
      }
      return draft;
    },

    getFlowDraft: async (draftId: string): Promise<FlowDraft> => {
      const raw = await request<unknown>(
        'GET',
        `/api/flows/drafts/${encodeURIComponent(draftId)}`,
      );
      return normalizeDraft(unwrapObject<unknown>(raw, 'draft'));
    },

    patchFlowDraft: async (
      draftId: string,
      payload: {
        base_revision: number;
        ops: FlowPatchOp[];
        source?: 'canvas' | 'agent' | 'system';
        summary?: string;
      },
    ): Promise<FlowDraft> => {
      const raw = await request<unknown>(
        'POST',
        `/api/flows/drafts/${encodeURIComponent(draftId)}/patch`,
        payload,
      );
      return normalizeDraft(unwrapObject<unknown>(raw, 'draft'));
    },

    dryRunFlowDraft: async (
      draftId: string,
      options?:
        | {
            inputs?: Record<string, unknown>;
            use_last_real_event?: boolean;
            replay_trigger_from_run_id?: string;
          }
        | Record<string, unknown>,
    ): Promise<FlowRunDetail> => {
      const isOpts =
        isRecord(options) &&
        ('use_last_real_event' in options ||
          'replay_trigger_from_run_id' in options ||
          'inputs' in options);
      const body = isOpts
        ? {
            inputs: isRecord(options.inputs) ? options.inputs : {},
            ...(options.use_last_real_event !== undefined
              ? { use_last_real_event: Boolean(options.use_last_real_event) }
              : {}),
            ...(typeof options.replay_trigger_from_run_id === 'string' &&
            options.replay_trigger_from_run_id
              ? { replay_trigger_from_run_id: options.replay_trigger_from_run_id }
              : {}),
          }
        : { inputs: isRecord(options) ? options : {} };
      const raw = await request<unknown>(
        'POST',
        `/api/flows/drafts/${encodeURIComponent(draftId)}/dry-run`,
        body,
        45_000,
      );
      return normalizeRunDetail(raw);
    },

    getDraftLastEvent: async (draftId: string): Promise<FlowLastEventResponse> => {
      const raw = await request<unknown>(
        'GET',
        `/api/flows/drafts/${encodeURIComponent(draftId)}/last-event`,
      );
      return normalizeLastEventResponse(raw);
    },

    publishFlowDraft: async (
      draftId: string,
      payload?: { enable?: boolean; destination?: 'project_db' | 'workspace_repo'; promote_blocks?: boolean },
    ): Promise<FlowRecord> => {
      const raw = await request<unknown>(
        'POST',
        `/api/flows/drafts/${encodeURIComponent(draftId)}/publish`,
        payload ?? {},
      );
      return normalizeFlowRecord(unwrapObject<unknown>(raw, 'flow'));
    },

    discardFlowDraft: (draftId: string) =>
      request<{ discarded?: boolean; draft?: FlowDraft }>(
        'POST',
        `/api/flows/drafts/${encodeURIComponent(draftId)}/discard`,
        {},
      ),

    listFlowRuns: async (params?: {
      project?: string;
      flow_id?: string;
      status?: FlowRunState;
      dry_run?: boolean;
      limit?: number;
    }): Promise<FlowRunSummary[]> => {
      const raw = await request<unknown>('GET', `/api/flows/runs${buildQuery(params)}`);
      return unwrapArray<unknown>(raw, 'runs', 'items').map(normalizeRunSummary);
    },

    getFlowRun: async (runId: string): Promise<FlowRunDetail> => {
      const raw = await request<unknown>(
        'GET',
        `/api/flows/runs/${encodeURIComponent(runId)}`,
      );
      return normalizeRunDetail(raw);
    },

    replayFlowRun: async (
      runId: string,
      payload: {
        from_step_id: string;
        input_overrides?: Record<string, unknown>;
        dry_run?: boolean;
      },
    ): Promise<FlowRunDetail> => {
      const raw = await request<unknown>(
        'POST',
        `/api/flows/runs/${encodeURIComponent(runId)}/replay`,
        payload,
        45_000,
      );
      return normalizeRunDetail(raw);
    },

    approveFlowRun: async (
      runId: string,
      payload: {
        approved: boolean;
        note?: string;
        step_id?: string;
      },
    ): Promise<FlowRunDetail> => {
      const raw = await request<unknown>(
        'POST',
        `/api/flows/runs/${encodeURIComponent(runId)}/approve`,
        payload,
        30_000,
      );
      return normalizeRunDetail(raw);
    },

    cancelFlowRun: async (runId: string, reason?: string): Promise<FlowRunSummary> => {
      const raw = await request<unknown>(
        'POST',
        `/api/flows/runs/${encodeURIComponent(runId)}/cancel`,
        reason ? { reason } : {},
      );
      return normalizeRunSummary(unwrapObject<unknown>(raw, 'run'));
    },

    /** First-class "Debug with Agent" action for failed runs. */
    debugFlowRun: (
      runId: string,
      payload?: {
        step_id?: string;
        agent_id?: string;
        force_new?: boolean;
        note?: string;
      },
    ) =>
      request<DebugFlowRunResponse>(
        'POST',
        `/api/flows/runs/${encodeURIComponent(runId)}/debug`,
        payload ?? {},
        30_000,
      ),

    // ===== Wave 1 Feature #2: Closed-Loop Agent Fix Proposals =====

    createFixProposal: async (
      runId: string,
      payload: {
        title: string;
        diagnosis: string;
        ops: FlowPatchOp[];
        failed_step_id?: string;
        thread_id?: string;
      },
    ): Promise<FlowFixProposal> => {
      const raw = await request<unknown>(
        'POST',
        `/api/flows/runs/${encodeURIComponent(runId)}/proposals`,
        payload,
      );
      return normalizeFixProposal(unwrapObject<unknown>(raw, 'proposal'));
    },

    getFixProposal: async (proposalId: string): Promise<FlowFixProposal> => {
      const raw = await request<unknown>(
        'GET',
        `/api/flows/proposals/${encodeURIComponent(proposalId)}`,
      );
      return normalizeFixProposal(unwrapObject<unknown>(raw, 'proposal'));
    },

    dryRunFixProposal: async (proposalId: string): Promise<FlowFixProposalActionResult> => {
      const raw = await request<unknown>(
        'POST',
        `/api/flows/proposals/${encodeURIComponent(proposalId)}/dry-run`,
        {},
        45_000,
      );
      const rec = isRecord(raw) ? raw : {};
      return {
        proposal: normalizeFixProposal(rec.proposal ?? rec),
        run: isRecord(rec.run) ? normalizeRunDetail(rec) : null,
        flow: isRecord(rec.flow) ? normalizeFlowRecord(rec.flow) : null,
      };
    },

    applyFixProposal: async (proposalId: string): Promise<FlowFixProposalActionResult> => {
      const raw = await request<unknown>(
        'POST',
        `/api/flows/proposals/${encodeURIComponent(proposalId)}/apply`,
        {},
        45_000,
      );
      const rec = isRecord(raw) ? raw : {};
      return {
        proposal: normalizeFixProposal(rec.proposal ?? rec),
        run: isRecord(rec.run) ? normalizeRunDetail(rec) : null,
        flow: isRecord(rec.flow) ? normalizeFlowRecord(rec.flow) : null,
      };
    },

    // ===== Wave 1 Feature #3: One-Tap Crystallize =====

    getBlockCrystallizeInfo: async (
      blockId: string,
      project: string,
    ): Promise<CrystallizeReadiness> => {
      const raw = await request<unknown>(
        'GET',
        `/api/flows/blocks/${encodeURIComponent(blockId)}/crystallize-info${buildQuery({ project })}`,
      );
      return normalizeCrystallizeReadiness(raw);
    },

    crystallizeBlock: async (
      blockId: string,
      payload: {
        project_slug: string;
        handler?: string;
        markdown?: string;
        dry_run_only?: boolean;
        force?: boolean;
      },
    ): Promise<CrystallizeResult> => {
      const raw = await request<unknown>(
        'POST',
        `/api/flows/blocks/${encodeURIComponent(blockId)}/crystallize`,
        payload,
        45_000,
      );
      const rec = isRecord(raw) ? raw : {};
      const inner = isRecord(rec.result) ? rec.result : rec;
      return {
        block: normalizeBlock(inner.block ?? rec.block),
        verified_cases: Array.isArray(inner.verified_cases)
          ? (inner.verified_cases as CrystallizeResult['verified_cases'])
          : [],
        match_rate: typeof inner.match_rate === 'number' ? inner.match_rate : 0,
        promoted: Boolean(inner.promoted),
        previous_markdown:
          typeof inner.previous_markdown === 'string' ? inner.previous_markdown : null,
      };
    },

    uncrystallizeBlock: async (
      blockId: string,
      payload: { project_slug: string },
    ): Promise<FlowBlockDefinition> => {
      const raw = await request<unknown>(
        'POST',
        `/api/flows/blocks/${encodeURIComponent(blockId)}/uncrystallize`,
        payload,
      );
      return normalizeBlock(unwrapObject<unknown>(raw, 'block'));
    },

    // ===== Wave 1 Feature #4: Run-to-Run Diff & Pinned Test Fixtures =====

    diffFlowRuns: async (baseRunId: string, targetRunId: string): Promise<FlowRunDiff> => {
      const raw = await request<unknown>(
        'GET',
        `/api/flows/runs/diff${buildQuery({ base: baseRunId, target: targetRunId })}`,
      );
      return normalizeRunDiff(raw);
    },

    listFlowFixtures: async (flowId: string, project: string): Promise<FlowTestFixture[]> => {
      const raw = await request<unknown>(
        'GET',
        `/api/flows/${encodeURIComponent(flowId)}/fixtures${buildQuery({ project })}`,
      );
      return unwrapArray<unknown>(raw, 'fixtures', 'items').map(normalizeFixture);
    },

    createFlowFixture: async (
      flowId: string,
      payload: {
        project_slug: string;
        name: string;
        description?: string;
        source_run_id?: string;
        trigger_payload?: Record<string, unknown>;
        expected_status?: FlowRunState;
      },
    ): Promise<FlowTestFixture> => {
      const raw = await request<unknown>(
        'POST',
        `/api/flows/${encodeURIComponent(flowId)}/fixtures`,
        payload,
      );
      return normalizeFixture(unwrapObject<unknown>(raw, 'fixture'));
    },

    deleteFlowFixture: (fixtureId: string) =>
      request<{ deleted?: boolean; id?: string }>(
        'DELETE',
        `/api/flows/fixtures/${encodeURIComponent(fixtureId)}`,
      ),

    runFlowFixtures: async (
      flowId: string,
      payload?: { project_slug?: string },
    ): Promise<FlowFixtureSuiteResult> => {
      const raw = await request<unknown>(
        'POST',
        `/api/flows/${encodeURIComponent(flowId)}/test-fixtures`,
        payload ?? {},
        60_000,
      );
      return normalizeFixtureSuiteResult(raw);
    },

    runDraftFixtures: async (draftId: string): Promise<FlowFixtureSuiteResult> => {
      const raw = await request<unknown>(
        'POST',
        `/api/flows/drafts/${encodeURIComponent(draftId)}/test-fixtures`,
        {},
        60_000,
      );
      return normalizeFixtureSuiteResult(raw);
    },

    // ===== Wave 1 Feature #8: Shareable Flow Packs =====

    exportFlowPack: async (flowId: string, project: string): Promise<FlowPack> => {
      const raw = await request<unknown>(
        'GET',
        `/api/flows/${encodeURIComponent(flowId)}/pack${buildQuery({ project })}`,
      );
      return unwrapObject<FlowPack>(raw, 'pack');
    },

    importFlowPack: async (payload: {
      project_slug: string;
      pack: FlowPack;
      new_flow_id?: string;
      new_flow_name?: string;
    }): Promise<FlowPackImportResult> => {
      const raw = await request<unknown>('POST', '/api/flows/packs/import', payload, 30_000);
      const rec = isRecord(raw) ? raw : {};
      const inner = isRecord(rec.result) ? rec.result : rec;
      return {
        flow: normalizeFlowRecord(inner.flow),
        imported_blocks: Array.isArray(inner.imported_blocks)
          ? inner.imported_blocks.map(normalizeBlock)
          : [],
        skipped_blocks: Array.isArray(inner.skipped_blocks)
          ? inner.skipped_blocks.map((s) => String(s))
          : [],
        warnings: Array.isArray(inner.warnings) ? inner.warnings.map((w) => String(w)) : [],
      };
    },
  };
}

export type FlowsApiClient = ReturnType<typeof createFlowsApi>;
