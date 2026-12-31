import type {
  CallerInfo,
  HookExecutionTrace,
  HookPhase,
  HookRunStatus,
  HookTraceItem,
  MemoryRecallLogEntry,
  ProjectHookDescriptor,
  ProjectHookSetting,
  ProjectHooksSettingsResponse,
  RunContextTraceResponse,
  UpdateProjectHookSettingInput,
} from '../types/bridge';

export type ContextHookBadgeTone = 'neutral' | 'accent' | 'success' | 'warning' | 'danger' | 'muted';

export type ContextHookIconName =
  | 'check'
  | 'clock'
  | 'alert'
  | 'layers'
  | 'pin'
  | 'sparkles'
  | 'info'
  | 'pause'
  | 'file'
  | 'now';

export const HOOK_PHASES: readonly HookPhase[] = ['pre_turn', 'post_turn', 'session_event'];

export const HOOK_RUN_STATUSES: readonly HookRunStatus[] = [
  'ok',
  'skipped',
  'timed_out',
  'error',
  'disabled',
];

export const LEGACY_MEMORY_TRACE_ID_PREFIX = 'legacy-memory-recall:';

export const HOOK_OVERRIDE_BOUNDS = {
  priorityMin: 0,
  priorityMax: 65_535,
  timeoutMsMin: 100,
  timeoutMsMax: 15_000,
  charBudgetMin: 1,
  charBudgetMax: 32_000,
} as const;

export interface HookPhaseMeta {
  phase: HookPhase;
  label: string;
  shortLabel: string;
  tone: ContextHookBadgeTone;
}

export interface HookStatusMeta {
  status: HookRunStatus;
  label: string;
  tone: ContextHookBadgeTone;
  icon: ContextHookIconName;
  isWarning: boolean;
}

export interface TraceItemKindMeta {
  label: string;
  tone: ContextHookBadgeTone;
  icon: ContextHookIconName;
}

export interface RunContextTraceSummary {
  hookCount: number;
  totalDurationMs: number;
  totalItemsInjected: number;
  totalCharsInjected: number;
  cacheHitCount: number;
  warningCount: number;
  hasWarnings: boolean;
  byPhase: Record<HookPhase, HookExecutionTrace[]>;
  phasesPresent: HookPhase[];
}

export interface EffectiveHookSettingsSummary {
  enabled: boolean;
  priority: number;
  timeoutMs: number;
  charBudget: number;
  priorityOverridden: boolean;
  timeoutOverridden: boolean;
  charBudgetOverridden: boolean;
  hasOverrides: boolean;
  summaryLine: string;
}

export interface HookOverridesDraft {
  priorityText: string;
  timeoutMsText: string;
  charBudgetText: string;
}

export type HookOverridesValidationResult =
  | {
      ok: true;
      patch: Pick<
        UpdateProjectHookSettingInput,
        'priority_override' | 'timeout_ms_override' | 'char_budget_override'
      >;
    }
  | {
      ok: false;
      error: string;
    };

export function normalizeHookPhase(raw: unknown): HookPhase {
  if (raw === 'pre_turn' || raw === 'post_turn' || raw === 'session_event') {
    return raw;
  }
  return 'pre_turn';
}

export function normalizeHookRunStatus(raw: unknown): HookRunStatus {
  if (
    raw === 'ok' ||
    raw === 'skipped' ||
    raw === 'timed_out' ||
    raw === 'error' ||
    raw === 'disabled'
  ) {
    return raw;
  }
  return 'ok';
}

export function isHookWarningStatus(status: HookRunStatus | string): boolean {
  return status === 'timed_out' || status === 'error';
}

export function isUnsupportedContextHooksError(err: unknown): boolean {
  if (!err || typeof err !== 'object') return false;
  const status = (err as { status?: unknown }).status;
  return status === 404 || status === 405 || status === 501;
}

export function isAbortError(err: unknown): boolean {
  if (!err || typeof err !== 'object') return false;
  return (err as { name?: unknown }).name === 'AbortError';
}

export function isLegacyAdaptedTrace(trace: Pick<HookExecutionTrace, 'id'>): boolean {
  return trace.id.startsWith(LEGACY_MEMORY_TRACE_ID_PREFIX);
}

function toNonNegativeNumber(value: unknown, fallback = 0): number {
  if (typeof value === 'number' && Number.isFinite(value) && value >= 0) {
    return value;
  }
  return fallback;
}

function toNullableNonNegativeInt(value: unknown): number | null {
  if (typeof value === 'number' && Number.isFinite(value) && value >= 0) {
    return Math.round(value);
  }
  return null;
}

function normalizeTraceItem(raw: unknown): HookTraceItem | null {
  if (!raw || typeof raw !== 'object') return null;
  const r = raw as Record<string, unknown>;
  const itemId = typeof r.item_id === 'string' ? r.item_id.trim() : '';
  const title = typeof r.title === 'string' ? r.title.trim() : '';
  if (!itemId && !title) return null;
  const kind = typeof r.kind === 'string' && r.kind.trim() ? r.kind.trim() : 'item';
  const score = typeof r.score === 'number' && Number.isFinite(r.score) ? r.score : null;
  const reason = typeof r.reason === 'string' && r.reason.trim() ? r.reason.trim() : null;
  return {
    item_id: itemId || title,
    title: title || itemId,
    kind,
    score,
    reason,
  };
}

export function normalizeRunContextTraceResponse(
  raw: unknown,
  fallbackRunId = '',
  fallbackProjectSlug = '',
): RunContextTraceResponse {
  const obj = raw && typeof raw === 'object' && !Array.isArray(raw) ? (raw as Record<string, unknown>) : null;
  const rawTraces = Array.isArray(raw)
    ? raw
    : obj && Array.isArray(obj.traces)
      ? obj.traces
      : [];

  const runId = obj && typeof obj.run_id === 'string' && obj.run_id.trim() ? obj.run_id.trim() : fallbackRunId;
  const projectSlug =
    obj && typeof obj.project_slug === 'string' && obj.project_slug.trim()
      ? obj.project_slug.trim()
      : fallbackProjectSlug;

  const traces: HookExecutionTrace[] = [];
  for (let i = 0; i < rawTraces.length; i += 1) {
    const entry = rawTraces[i];
    if (!entry || typeof entry !== 'object') continue;
    const e = entry as Record<string, unknown>;
    const hookId = typeof e.hook_id === 'string' ? e.hook_id.trim() : '';
    if (!hookId) continue;
    const items = Array.isArray(e.items)
      ? e.items
          .map((item) => normalizeTraceItem(item))
          .filter((item): item is HookTraceItem => item !== null)
      : [];
    const note = typeof e.note === 'string' && e.note.trim() ? e.note.trim() : null;
    traces.push({
      id: typeof e.id === 'string' && e.id.trim() ? e.id.trim() : `${hookId}-${i + 1}`,
      project_slug:
        typeof e.project_slug === 'string' && e.project_slug.trim()
          ? e.project_slug.trim()
          : projectSlug,
      run_id: typeof e.run_id === 'string' && e.run_id.trim() ? e.run_id.trim() : runId,
      hook_id: hookId,
      phase: normalizeHookPhase(e.phase),
      status: normalizeHookRunStatus(e.status),
      duration_ms: toNonNegativeNumber(e.duration_ms, 0),
      cache_hit: Boolean(e.cache_hit),
      chars_injected: toNonNegativeNumber(e.chars_injected, 0),
      items,
      note,
      created_at: typeof e.created_at === 'string' ? e.created_at : '',
    });
  }

  return {
    run_id: runId,
    project_slug: projectSlug,
    traces,
  };
}

/**
 * Adapts legacy `GET /api/runs/{id}/memories` entries into a single synthetic `memory.recall`
 * `HookExecutionTrace` so historical runs and pre-M2 hubs render seamlessly in the unified trace UI.
 */
export function adaptLegacyRunMemoriesToTraces(
  entries: ReadonlyArray<MemoryRecallLogEntry>,
  runId: string,
  projectSlug = '',
): HookExecutionTrace[] {
  if (!entries || entries.length === 0) return [];

  const seen = new Set<string>();
  const pinned: MemoryRecallLogEntry[] = [];
  const ambient: MemoryRecallLogEntry[] = [];
  const other: MemoryRecallLogEntry[] = [];

  let resolvedProject = projectSlug.trim();
  let resolvedRunId = runId.trim();
  let createdAt = '';

  for (const entry of entries) {
    const keyId = entry.memory_id || entry.memory_slug || entry.memory_title;
    if (!keyId) continue;
    const dedupKey = `${entry.recall_mode}:${keyId}`;
    if (seen.has(dedupKey)) continue;
    seen.add(dedupKey);

    if (!resolvedProject && entry.project_slug) resolvedProject = entry.project_slug;
    if (!resolvedRunId && entry.run_id) resolvedRunId = entry.run_id;
    if (entry.created_at && (!createdAt || entry.created_at > createdAt)) {
      createdAt = entry.created_at;
    }

    if (entry.recall_mode === 'pinned') pinned.push(entry);
    else if (entry.recall_mode === 'ambient') ambient.push(entry);
    else other.push(entry);
  }

  const ordered = [...pinned, ...ambient, ...other];
  if (ordered.length === 0) return [];

  const items: HookTraceItem[] = ordered.map((entry) => ({
    item_id: entry.memory_id || entry.memory_slug || entry.memory_title,
    title: entry.memory_title || entry.memory_slug || entry.memory_id,
    kind: entry.recall_mode,
    score: typeof entry.score === 'number' && Number.isFinite(entry.score) ? entry.score : null,
    reason: entry.reason?.trim() ? entry.reason.trim() : null,
  }));

  return [
    {
      id: `${LEGACY_MEMORY_TRACE_ID_PREFIX}${resolvedRunId || 'run'}`,
      project_slug: resolvedProject,
      run_id: resolvedRunId,
      hook_id: 'memory.recall',
      phase: 'pre_turn',
      status: 'ok',
      duration_ms: 0,
      cache_hit: false,
      chars_injected: 0,
      items,
      note: 'Legacy recall log',
      created_at: createdAt,
    },
  ];
}

export function summarizeRunContextTraces(
  traces: ReadonlyArray<HookExecutionTrace>,
): RunContextTraceSummary {
  const byPhase: Record<HookPhase, HookExecutionTrace[]> = {
    pre_turn: [],
    post_turn: [],
    session_event: [],
  };

  let totalDurationMs = 0;
  let totalItemsInjected = 0;
  let totalCharsInjected = 0;
  let cacheHitCount = 0;
  let warningCount = 0;

  for (const trace of traces) {
    const phase = normalizeHookPhase(trace.phase);
    byPhase[phase].push(trace);
    totalDurationMs += toNonNegativeNumber(trace.duration_ms, 0);
    totalItemsInjected += Array.isArray(trace.items) ? trace.items.length : 0;
    totalCharsInjected += toNonNegativeNumber(trace.chars_injected, 0);
    if (trace.cache_hit) cacheHitCount += 1;
    if (isHookWarningStatus(trace.status)) warningCount += 1;
  }

  const phasesPresent = HOOK_PHASES.filter((phase) => byPhase[phase].length > 0);

  return {
    hookCount: traces.length,
    totalDurationMs,
    totalItemsInjected,
    totalCharsInjected,
    cacheHitCount,
    warningCount,
    hasWarnings: warningCount > 0,
    byPhase,
    phasesPresent,
  };
}

export function formatHookPhaseMeta(phase: HookPhase | string): HookPhaseMeta {
  switch (phase) {
    case 'post_turn':
      return {
        phase: 'post_turn',
        label: 'Post-Turn',
        shortLabel: 'Post-turn',
        tone: 'neutral',
      };
    case 'session_event':
      return {
        phase: 'session_event',
        label: 'Session Event',
        shortLabel: 'Session',
        tone: 'muted',
      };
    case 'pre_turn':
    default:
      return {
        phase: 'pre_turn',
        label: 'Pre-Turn',
        shortLabel: 'Pre-turn',
        tone: 'accent',
      };
  }
}

export function formatHookStatusMeta(
  status: HookRunStatus | string,
  cacheHit = false,
): HookStatusMeta {
  switch (status) {
    case 'timed_out':
      return {
        status: 'timed_out',
        label: 'Timed Out',
        tone: 'warning',
        icon: 'clock',
        isWarning: true,
      };
    case 'error':
      return {
        status: 'error',
        label: 'Error',
        tone: 'danger',
        icon: 'alert',
        isWarning: true,
      };
    case 'skipped':
      return {
        status: 'skipped',
        label: 'Skipped',
        tone: 'muted',
        icon: 'info',
        isWarning: false,
      };
    case 'disabled':
      return {
        status: 'disabled',
        label: 'Disabled',
        tone: 'muted',
        icon: 'pause',
        isWarning: false,
      };
    case 'ok':
    default:
      if (cacheHit) {
        return {
          status: 'ok',
          label: 'Cached',
          tone: 'accent',
          icon: 'now',
          isWarning: false,
        };
      }
      return {
        status: 'ok',
        label: 'OK',
        tone: 'success',
        icon: 'check',
        isWarning: false,
      };
  }
}

export function formatTraceItemKindMeta(kind: string): TraceItemKindMeta {
  const normalized = (kind || '').trim().toLowerCase();
  switch (normalized) {
    case 'pinned':
      return { label: 'Pinned', tone: 'accent', icon: 'pin' };
    case 'ambient':
      return { label: 'Ambient', tone: 'success', icon: 'sparkles' };
    case 'indexed':
      return { label: 'Indexed', tone: 'neutral', icon: 'layers' };
    case 'checkpoint':
      return { label: 'Checkpoint', tone: 'accent', icon: 'clock' };
    case 'playbook':
      return { label: 'Playbook', tone: 'success', icon: 'file' };
    case 'skill':
      return { label: 'Skill', tone: 'accent', icon: 'now' };
    default: {
      const label = normalized
        ? normalized
            .replace(/[_-]+/g, ' ')
            .replace(/\b\w/g, (ch) => ch.toUpperCase())
        : 'Item';
      return { label, tone: 'neutral', icon: 'layers' };
    }
  }
}

export function formatHookDurationMs(ms: number): string {
  if (!Number.isFinite(ms) || ms < 0) return '0ms';
  if (ms < 1000) return `${Math.round(ms)}ms`;
  const secs = ms / 1000;
  return secs < 10 ? `${secs.toFixed(1)}s` : `${Math.round(secs)}s`;
}

export function formatInjectedChars(chars: number): string {
  if (!Number.isFinite(chars) || chars <= 0) return '0 chars';
  if (chars < 1000) return `${Math.round(chars)} chars`;
  return `${(chars / 1000).toFixed(1)}k chars`;
}

export function formatTraceScore(score?: number | null): string | null {
  if (score == null || !Number.isFinite(score)) return null;
  if (score >= 0 && score <= 1) {
    return `${Math.round(score * 100)}%`;
  }
  return score.toFixed(2);
}

export function normalizeProjectHookDescriptor(
  raw: unknown,
  fallbackProjectSlug = '',
): ProjectHookDescriptor | null {
  if (!raw || typeof raw !== 'object') return null;
  const r = raw as Record<string, unknown>;
  const hookId = typeof r.hook_id === 'string' ? r.hook_id.trim() : '';
  if (!hookId) return null;

  const rawPhases = Array.isArray(r.phases) ? r.phases : [];
  const phases: HookPhase[] = [];
  for (const p of rawPhases) {
    if (p === 'pre_turn' || p === 'post_turn' || p === 'session_event') {
      if (!phases.includes(p)) phases.push(p);
    }
  }
  if (phases.length === 0) phases.push('pre_turn');

  const rawSetting =
    r.setting && typeof r.setting === 'object' ? (r.setting as Record<string, unknown>) : null;
  const setting: ProjectHookSetting = {
    project_slug:
      rawSetting && typeof rawSetting.project_slug === 'string' && rawSetting.project_slug.trim()
        ? rawSetting.project_slug.trim()
        : fallbackProjectSlug,
    hook_id:
      rawSetting && typeof rawSetting.hook_id === 'string' && rawSetting.hook_id.trim()
        ? rawSetting.hook_id.trim()
        : hookId,
    enabled: rawSetting && typeof rawSetting.enabled === 'boolean' ? rawSetting.enabled : true,
    priority_override: rawSetting ? toNullableNonNegativeInt(rawSetting.priority_override) : null,
    timeout_ms_override: rawSetting ? toNullableNonNegativeInt(rawSetting.timeout_ms_override) : null,
    char_budget_override: rawSetting ? toNullableNonNegativeInt(rawSetting.char_budget_override) : null,
    updated_at: rawSetting && typeof rawSetting.updated_at === 'string' ? rawSetting.updated_at : '',
  };

  return {
    hook_id: hookId,
    display_name:
      typeof r.display_name === 'string' && r.display_name.trim() ? r.display_name.trim() : hookId,
    description: typeof r.description === 'string' ? r.description.trim() : '',
    phases,
    default_priority: Math.round(toNonNegativeNumber(r.default_priority, 100)),
    default_timeout_ms: Math.round(toNonNegativeNumber(r.default_timeout_ms, 2500)),
    default_char_budget: Math.round(toNonNegativeNumber(r.default_char_budget, 8000)),
    setting,
  };
}

export function normalizeProjectHooksSettingsResponse(
  raw: unknown,
  fallbackProjectSlug = '',
): ProjectHooksSettingsResponse {
  const obj =
    raw && typeof raw === 'object' && !Array.isArray(raw) ? (raw as Record<string, unknown>) : null;
  const projectSlug =
    obj && typeof obj.project_slug === 'string' && obj.project_slug.trim()
      ? obj.project_slug.trim()
      : fallbackProjectSlug;
  const rawHooks = Array.isArray(raw)
    ? raw
    : obj && Array.isArray(obj.hooks)
      ? obj.hooks
      : [];

  const hooks: ProjectHookDescriptor[] = [];
  for (const item of rawHooks) {
    const normalized = normalizeProjectHookDescriptor(item, projectSlug);
    if (normalized) hooks.push(normalized);
  }

  return {
    project_slug: projectSlug,
    hooks,
  };
}

export function effectivePriority(hook: ProjectHookDescriptor): number {
  return hook.setting?.priority_override ?? hook.default_priority;
}

export function effectiveTimeoutMs(hook: ProjectHookDescriptor): number {
  return hook.setting?.timeout_ms_override ?? hook.default_timeout_ms;
}

export function effectiveCharBudget(hook: ProjectHookDescriptor): number {
  return hook.setting?.char_budget_override ?? hook.default_char_budget;
}

export function hasHookOverrides(hook: ProjectHookDescriptor): boolean {
  return (
    hook.setting?.priority_override != null ||
    hook.setting?.timeout_ms_override != null ||
    hook.setting?.char_budget_override != null
  );
}

export function formatEffectiveHookSettings(
  hook: ProjectHookDescriptor,
): EffectiveHookSettingsSummary {
  const enabled = hook.setting?.enabled ?? true;
  const priority = effectivePriority(hook);
  const timeoutMs = effectiveTimeoutMs(hook);
  const charBudget = effectiveCharBudget(hook);
  const priorityOverridden = hook.setting?.priority_override != null;
  const timeoutOverridden = hook.setting?.timeout_ms_override != null;
  const charBudgetOverridden = hook.setting?.char_budget_override != null;
  const hasOverrides = priorityOverridden || timeoutOverridden || charBudgetOverridden;

  const summaryLine = `Priority ${priority} · Timeout ${formatHookDurationMs(timeoutMs)} · Budget ${formatInjectedChars(charBudget)}`;

  return {
    enabled,
    priority,
    timeoutMs,
    charBudget,
    priorityOverridden,
    timeoutOverridden,
    charBudgetOverridden,
    hasOverrides,
    summaryLine,
  };
}

export function canManageProjectHooks(
  caller?: Pick<CallerInfo, 'role'> | null,
): boolean {
  return caller?.role === 'admin';
}

export function createHookOverridesDraft(hook: ProjectHookDescriptor): HookOverridesDraft {
  return {
    priorityText:
      hook.setting?.priority_override != null ? String(hook.setting.priority_override) : '',
    timeoutMsText:
      hook.setting?.timeout_ms_override != null ? String(hook.setting.timeout_ms_override) : '',
    charBudgetText:
      hook.setting?.char_budget_override != null ? String(hook.setting.char_budget_override) : '',
  };
}

function parseOptionalIntInRange(
  raw: string,
  label: string,
  min: number,
  max: number,
): { ok: true; value: number | null } | { ok: false; error: string } {
  const trimmed = raw.trim();
  if (!trimmed) return { ok: true, value: null };
  if (!/^\d+$/.test(trimmed)) {
    return { ok: false, error: `${label} must be a whole number from ${min} to ${max}.` };
  }
  const num = Number(trimmed);
  if (!Number.isSafeInteger(num) || num < min || num > max) {
    return { ok: false, error: `${label} must be a whole number from ${min} to ${max}.` };
  }
  return { ok: true, value: num };
}

export function validateHookOverridesDraft(
  draft: HookOverridesDraft,
): HookOverridesValidationResult {
  const priority = parseOptionalIntInRange(
    draft.priorityText,
    'Priority',
    HOOK_OVERRIDE_BOUNDS.priorityMin,
    HOOK_OVERRIDE_BOUNDS.priorityMax,
  );
  if (!priority.ok) return priority;

  const timeoutMs = parseOptionalIntInRange(
    draft.timeoutMsText,
    'Timeout (ms)',
    HOOK_OVERRIDE_BOUNDS.timeoutMsMin,
    HOOK_OVERRIDE_BOUNDS.timeoutMsMax,
  );
  if (!timeoutMs.ok) return timeoutMs;

  const charBudget = parseOptionalIntInRange(
    draft.charBudgetText,
    'Char budget',
    HOOK_OVERRIDE_BOUNDS.charBudgetMin,
    HOOK_OVERRIDE_BOUNDS.charBudgetMax,
  );
  if (!charBudget.ok) return charBudget;

  return {
    ok: true,
    patch: {
      priority_override: priority.value,
      timeout_ms_override: timeoutMs.value,
      char_budget_override: charBudget.value,
    },
  };
}
