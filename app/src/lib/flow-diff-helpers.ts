import type {
  FlowFixtureCaseResult,
  FlowFixtureSuiteResult,
  FlowRunState,
  FlowStepDiff,
  StepDiffStatus,
} from '../types/flows';

export type DeltaTone = 'neutral' | 'success' | 'warning' | 'danger';
export type BadgeTone = 'neutral' | 'accent' | 'success' | 'warning' | 'danger' | 'muted';

export interface StepDiffStatusMeta {
  label: string;
  shortLabel: string;
  tone: BadgeTone;
  isChange: boolean;
}

export const STEP_DIFF_STATUS_META: Record<StepDiffStatus, StepDiffStatusMeta> = {
  unchanged: {
    label: 'Unchanged',
    shortLabel: 'Unchanged',
    tone: 'muted',
    isChange: false,
  },
  output_changed: {
    label: 'Changed',
    shortLabel: 'Changed',
    tone: 'accent',
    isChange: true,
  },
  status_changed: {
    label: 'Status Changed',
    shortLabel: 'Status',
    tone: 'warning',
    isChange: true,
  },
  branch_diverged: {
    label: 'Diverged',
    shortLabel: 'Diverged',
    tone: 'danger',
    isChange: true,
  },
  added: {
    label: 'Added',
    shortLabel: 'Added',
    tone: 'success',
    isChange: true,
  },
  removed: {
    label: 'Removed',
    shortLabel: 'Removed',
    tone: 'danger',
    isChange: true,
  },
};

/** Formats a signed duration delta cleanly (`+140ms`, `-320ms`, `+1.4s`, `-2m 5s`, `0ms`). */
export function formatDurationDelta(deltaMs: number | null | undefined): string {
  if (typeof deltaMs !== 'number' || !Number.isFinite(deltaMs)) return '0ms';
  const rounded = Math.round(deltaMs);
  if (rounded === 0) return '0ms';
  const sign = rounded > 0 ? '+' : '-';
  const abs = Math.abs(rounded);
  if (abs < 1000) {
    return `${sign}${abs}ms`;
  }
  if (abs < 60_000) {
    if (abs >= 10_000) {
      const tenths = Math.round(abs / 100);
      const formatted = (tenths / 10).toFixed(1).replace(/\.0$/, '');
      return `${sign}${formatted}s`;
    }
    const hundredths = Math.round(abs / 10);
    const formatted = (hundredths / 100)
      .toFixed(2)
      .replace(/\.00$/, '')
      .replace(/(\.\d)0$/, '$1');
    return `${sign}${formatted}s`;
  }
  const totalSecs = Math.round(abs / 1000);
  const mins = Math.floor(totalSecs / 60);
  const remSecs = totalSecs % 60;
  return remSecs > 0 ? `${sign}${mins}m ${remSecs}s` : `${sign}${mins}m`;
}

/** Formats a signed token count delta cleanly (`+420 tok`, `-1.5k tok`, `0 tok`). */
export function formatTokensDelta(deltaTokens: number | null | undefined): string {
  if (typeof deltaTokens !== 'number' || !Number.isFinite(deltaTokens)) return '0 tok';
  const rounded = Math.round(deltaTokens);
  if (rounded === 0) return '0 tok';
  const sign = rounded > 0 ? '+' : '-';
  const abs = Math.abs(rounded);
  if (abs >= 1000) {
    const k = (abs / 1000).toFixed(1).replace(/\.0$/, '');
    return `${sign}${k}k tok`;
  }
  return `${sign}${abs} tok`;
}

/** Formats a signed USD cost delta cleanly (`+$0.01`, `-$0.02`, `+$0.004`, `$0.00`). */
export function formatCostDelta(deltaUsd: number | null | undefined): string {
  if (typeof deltaUsd !== 'number' || !Number.isFinite(deltaUsd)) return '$0.00';
  const abs = Math.abs(deltaUsd);
  if (abs < 1e-9) return '$0.00';
  const sign = deltaUsd > 0 ? '+' : '-';
  if (abs < 0.01) {
    if (abs < 0.001) {
      return `${sign}<$0.001`;
    }
    return `${sign}$${abs.toFixed(3).replace(/0+$/, '')}`;
  }
  return `${sign}$${abs.toFixed(2)}`;
}

/** Formats an unsigned compact cost string (`$0.00`, `<$0.01`, `$0.14`). */
export function formatUsdCompact(costUsd: number | null | undefined): string {
  if (typeof costUsd !== 'number' || !Number.isFinite(costUsd) || costUsd <= 0) return '$0.00';
  if (costUsd < 0.01) return '<$0.01';
  return `$${costUsd.toFixed(2)}`;
}

/** Formats an unsigned compact token count (`0 tok`, `420 tok`, `1.4k tok`). */
export function formatTokensCompact(tokens: number | null | undefined): string {
  if (typeof tokens !== 'number' || !Number.isFinite(tokens) || tokens <= 0) return '0 tok';
  const rounded = Math.round(tokens);
  if (rounded >= 1000) {
    return `${(rounded / 1000).toFixed(1).replace(/\.0$/, '')}k tok`;
  }
  return `${rounded} tok`;
}

/** Formats an unsigned duration cleanly (`0ms`, `240ms`, `1.4s`, `2m 10s`). */
export function formatDurationCompact(ms: number | null | undefined): string {
  if (typeof ms !== 'number' || !Number.isFinite(ms) || ms <= 0) return '0ms';
  const rounded = Math.round(ms);
  if (rounded < 1000) return `${rounded}ms`;
  if (rounded < 60_000) {
    if (rounded >= 10_000) {
      const tenths = Math.round(rounded / 100);
      const formatted = (tenths / 10).toFixed(1).replace(/\.0$/, '');
      return `${formatted}s`;
    }
    const hundredths = Math.round(rounded / 10);
    const formatted = (hundredths / 100)
      .toFixed(2)
      .replace(/\.00$/, '')
      .replace(/(\.\d)0$/, '$1');
    return `${formatted}s`;
  }
  const totalSecs = Math.round(rounded / 1000);
  const mins = Math.floor(totalSecs / 60);
  const remSecs = totalSecs % 60;
  return remSecs > 0 ? `${mins}m ${remSecs}s` : `${mins}m`;
}

/** Returns semantic tone for a numeric delta (negative = improvement when lowerIsBetter). */
export function getDeltaTone(
  delta: number | null | undefined,
  options?: { lowerIsBetter?: boolean },
): DeltaTone {
  if (typeof delta !== 'number' || !Number.isFinite(delta) || Math.abs(delta) < 1e-9) {
    return 'neutral';
  }
  const lowerIsBetter = options?.lowerIsBetter ?? true;
  if (lowerIsBetter) {
    return delta < 0 ? 'success' : 'warning';
  }
  return delta > 0 ? 'success' : 'warning';
}

/** Shortens long run IDs for pill headers while preserving readable prefixes. */
export function formatRunShortId(runId: string | null | undefined, maxLen = 18): string {
  if (!runId) return '—';
  const trimmed = runId.trim();
  if (trimmed.length <= maxLen) return trimmed;
  return `${trimmed.slice(0, Math.max(8, maxLen - 1))}…`;
}

export type JsonDiffLineKind = 'added' | 'removed' | 'changed' | 'unchanged';

export interface JsonDiffLine {
  path: string;
  kind: JsonDiffLineKind;
  baseValue?: string;
  targetValue?: string;
}

export interface JsonDiffSummary {
  total: number;
  added: number;
  removed: number;
  changed: number;
  unchanged: number;
  hasChanges: boolean;
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return Boolean(value && typeof value === 'object' && !Array.isArray(value));
}

function truncateString(text: string, maxLen: number): string {
  if (text.length <= maxLen) return text;
  return `${text.slice(0, Math.max(12, maxLen - 1))}…`;
}

/** Formats a leaf/scalar JSON value cleanly for single-line diff display. */
export function formatJsonScalar(value: unknown, maxLen = 180): string {
  if (value === undefined) return 'undefined';
  if (value === null) return 'null';
  if (typeof value === 'string') {
    return truncateString(JSON.stringify(value), maxLen);
  }
  if (typeof value === 'number' || typeof value === 'boolean') {
    return String(value);
  }
  try {
    return truncateString(JSON.stringify(value), maxLen);
  } catch {
    return truncateString(String(value), maxLen);
  }
}

function stableDeepEqual(a: unknown, b: unknown, depth = 0): boolean {
  if (Object.is(a, b)) return true;
  if (depth > 16) return false;
  if (typeof a !== typeof b || a === null || b === null) return false;
  if (Array.isArray(a) || Array.isArray(b)) {
    if (!Array.isArray(a) || !Array.isArray(b) || a.length !== b.length) return false;
    for (let i = 0; i < a.length; i += 1) {
      if (!stableDeepEqual(a[i], b[i], depth + 1)) return false;
    }
    return true;
  }
  if (isPlainObject(a) && isPlainObject(b)) {
    const keysA = Object.keys(a);
    const keysB = Object.keys(b);
    if (keysA.length !== keysB.length) return false;
    for (const k of keysA) {
      if (!Object.prototype.hasOwnProperty.call(b, k)) return false;
      if (!stableDeepEqual(a[k], b[k], depth + 1)) return false;
    }
    return true;
  }
  return false;
}

/**
 * Computes flattened, deterministically ordered key-level JSON diff lines
 * (`added` | `removed` | `changed` | `unchanged`) between a base and target value.
 */
export function computeJsonDiffLines(
  baseVal: unknown,
  targetVal: unknown,
  options?: { maxDepth?: number; maxLines?: number },
): JsonDiffLine[] {
  const maxDepth = options?.maxDepth ?? 6;
  const maxLines = options?.maxLines ?? 250;
  const lines: JsonDiffLine[] = [];

  const pushLine = (line: JsonDiffLine): boolean => {
    if (lines.length >= maxLines) return false;
    lines.push(line);
    return true;
  };

  const emitSubtree = (
    val: unknown,
    path: string,
    kind: 'added' | 'removed',
    depth: number,
  ): void => {
    if (lines.length >= maxLines) return;
    if (depth < maxDepth && isPlainObject(val)) {
      const keys = Object.keys(val).sort();
      if (keys.length === 0) {
        const formatted = '{}';
        pushLine(
          kind === 'added'
            ? { path: path || '(root)', kind, targetValue: formatted }
            : { path: path || '(root)', kind, baseValue: formatted },
        );
        return;
      }
      for (const k of keys) {
        if (lines.length >= maxLines) return;
        emitSubtree(val[k], path ? `${path}.${k}` : k, kind, depth + 1);
      }
      return;
    }
    if (depth < maxDepth && Array.isArray(val)) {
      if (val.length === 0) {
        const formatted = '[]';
        pushLine(
          kind === 'added'
            ? { path: path || '(root)', kind, targetValue: formatted }
            : { path: path || '(root)', kind, baseValue: formatted },
        );
        return;
      }
      for (let i = 0; i < val.length; i += 1) {
        if (lines.length >= maxLines) return;
        emitSubtree(val[i], `${path}[${i}]`, kind, depth + 1);
      }
      return;
    }
    const formatted = formatJsonScalar(val);
    pushLine(
      kind === 'added'
        ? { path: path || '(value)', kind, targetValue: formatted }
        : { path: path || '(value)', kind, baseValue: formatted },
    );
  };

  const walk = (base: unknown, target: unknown, path: string, depth: number): void => {
    if (lines.length >= maxLines) return;
    if (base === undefined && target === undefined) return;
    if (base === undefined) {
      emitSubtree(target, path, 'added', depth);
      return;
    }
    if (target === undefined) {
      emitSubtree(base, path, 'removed', depth);
      return;
    }

    if (depth < maxDepth && isPlainObject(base) && isPlainObject(target)) {
      const keySet = new Set<string>([...Object.keys(base), ...Object.keys(target)]);
      const keys = Array.from(keySet).sort();
      if (keys.length === 0) {
        if (path) {
          pushLine({ path, kind: 'unchanged', baseValue: '{}', targetValue: '{}' });
        }
        return;
      }
      for (const k of keys) {
        if (lines.length >= maxLines) return;
        const nextPath = path ? `${path}.${k}` : k;
        const hasBase = Object.prototype.hasOwnProperty.call(base, k);
        const hasTarget = Object.prototype.hasOwnProperty.call(target, k);
        walk(hasBase ? base[k] : undefined, hasTarget ? target[k] : undefined, nextPath, depth + 1);
      }
      return;
    }

    if (depth < maxDepth && Array.isArray(base) && Array.isArray(target)) {
      const len = Math.max(base.length, target.length);
      if (len === 0) {
        if (path) {
          pushLine({ path, kind: 'unchanged', baseValue: '[]', targetValue: '[]' });
        }
        return;
      }
      for (let i = 0; i < len; i += 1) {
        if (lines.length >= maxLines) return;
        walk(
          i < base.length ? base[i] : undefined,
          i < target.length ? target[i] : undefined,
          `${path}[${i}]`,
          depth + 1,
        );
      }
      return;
    }

    const baseStr = formatJsonScalar(base);
    const targetStr = formatJsonScalar(target);
    const equal = stableDeepEqual(base, target);
    pushLine({
      path: path || '(value)',
      kind: equal ? 'unchanged' : 'changed',
      baseValue: baseStr,
      targetValue: targetStr,
    });
  };

  walk(baseVal, targetVal, '', 0);
  return lines;
}

/** Summarizes counts across a list of flattened JSON diff lines. */
export function summarizeJsonDiff(lines: readonly JsonDiffLine[]): JsonDiffSummary {
  let added = 0;
  let removed = 0;
  let changed = 0;
  let unchanged = 0;
  for (const line of lines) {
    switch (line.kind) {
      case 'added':
        added += 1;
        break;
      case 'removed':
        removed += 1;
        break;
      case 'changed':
        changed += 1;
        break;
      case 'unchanged':
        unchanged += 1;
        break;
    }
  }
  return {
    total: lines.length,
    added,
    removed,
    changed,
    unchanged,
    hasChanges: added + removed + changed > 0,
  };
}

export interface StepDiffCounts {
  total: number;
  unchanged: number;
  outputChanged: number;
  statusChanged: number;
  changed: number;
  diverged: number;
  added: number;
  removed: number;
  changedTotal: number;
}

/** Computes aggregate step diff counts for filter tabs and summaries. */
export function summarizeStepDiffCounts(steps: readonly FlowStepDiff[]): StepDiffCounts {
  let unchanged = 0;
  let outputChanged = 0;
  let statusChanged = 0;
  let diverged = 0;
  let added = 0;
  let removed = 0;
  for (const step of steps) {
    switch (step.status) {
      case 'unchanged':
        unchanged += 1;
        break;
      case 'output_changed':
        outputChanged += 1;
        break;
      case 'status_changed':
        statusChanged += 1;
        break;
      case 'branch_diverged':
        diverged += 1;
        break;
      case 'added':
        added += 1;
        break;
      case 'removed':
        removed += 1;
        break;
    }
  }
  const changed = outputChanged + statusChanged;
  return {
    total: steps.length,
    unchanged,
    outputChanged,
    statusChanged,
    changed,
    diverged,
    added,
    removed,
    changedTotal: steps.length - unchanged,
  };
}

/** Filters step diffs to either all steps or changed/diverged/added/removed steps only. */
export function filterStepDiffs(
  steps: readonly FlowStepDiff[],
  onlyChanged: boolean,
): FlowStepDiff[] {
  if (!onlyChanged) return [...steps];
  return steps.filter((s) => s.status !== 'unchanged');
}

export interface FixtureSuiteSummary {
  total: number;
  passed: number;
  failed: number;
  passRate: number;
  passRateLabel: string;
  allPassed: boolean;
  bannerLabel: string;
  tone: 'success' | 'danger' | 'neutral';
  totalDurationMs: number;
}

/** Computes UI-ready pass-rate and summary metrics from a fixture suite run result. */
export function computeFixtureSuiteSummary(
  suite?: FlowFixtureSuiteResult | null,
): FixtureSuiteSummary | null {
  if (!suite) return null;
  const cases = Array.isArray(suite.cases) ? suite.cases : [];

  let total =
    typeof suite.total === 'number' && Number.isFinite(suite.total) && suite.total >= 0
      ? Math.round(suite.total)
      : cases.length;
  if (total === 0 && cases.length > 0) {
    total = cases.length;
  }

  let passed =
    typeof suite.passed === 'number' && Number.isFinite(suite.passed) && suite.passed >= 0
      ? Math.round(suite.passed)
      : cases.filter((c) => c.passed).length;
  let failed =
    typeof suite.failed === 'number' && Number.isFinite(suite.failed) && suite.failed >= 0
      ? Math.round(suite.failed)
      : Math.max(0, total - passed);

  if (cases.length > 0 && passed === 0 && failed === 0) {
    passed = cases.filter((c) => c.passed).length;
    failed = cases.length - passed;
  }
  if (passed + failed > total) {
    total = passed + failed;
  }

  let totalDurationMs = 0;
  for (const c of cases) {
    if (typeof c.duration_ms === 'number' && Number.isFinite(c.duration_ms) && c.duration_ms > 0) {
      totalDurationMs += c.duration_ms;
    }
  }

  const passRate = total > 0 ? Math.max(0, Math.min(1, passed / total)) : 0;
  const passRateLabel = `${Math.round(passRate * 100)}%`;
  const allPassed =
    total > 0 ? failed === 0 && passed === total && suite.all_passed !== false : false;

  const bannerLabel =
    total === 0
      ? 'No fixtures run'
      : allPassed
        ? `${passed}/${total} passed`
        : `${failed} failed · ${passed}/${total} passed`;

  const tone: FixtureSuiteSummary['tone'] =
    total === 0 ? 'neutral' : allPassed ? 'success' : 'danger';

  return {
    total,
    passed,
    failed,
    passRate,
    passRateLabel,
    allPassed,
    bannerLabel,
    tone,
    totalDurationMs,
  };
}

/** Builds a quick lookup map from `fixture_id` to its latest batch test result. */
export function indexFixtureResultsById(
  suite?: FlowFixtureSuiteResult | null,
): Record<string, FlowFixtureCaseResult> {
  const map: Record<string, FlowFixtureCaseResult> = {};
  if (!suite || !Array.isArray(suite.cases)) return map;
  for (const c of suite.cases) {
    if (c && typeof c.fixture_id === 'string' && c.fixture_id) {
      map[c.fixture_id] = c;
    }
  }
  return map;
}

/** Produces a concise 1-line summary of a trigger payload for fixture cards. */
export function summarizeTriggerPayload(payload?: Record<string, unknown> | null): string {
  if (!payload || typeof payload !== 'object' || Array.isArray(payload)) {
    return 'Empty trigger payload';
  }
  const keys = Object.keys(payload).filter((k) => !k.startsWith('__'));
  if (keys.length === 0) return 'Empty trigger payload';

  const parts: string[] = [];
  const pr = isPlainObject(payload.pr) ? payload.pr : null;
  const prNum = pr?.number ?? payload.pr_number;
  if (prNum !== undefined && prNum !== null) {
    parts.push(`PR #${String(prNum)}`);
  }
  const branch =
    typeof payload.branch === 'string' && payload.branch
      ? payload.branch
      : typeof pr?.head_branch === 'string' && pr.head_branch
        ? pr.head_branch
        : null;
  if (branch) parts.push(branch);

  const action = typeof payload.action === 'string' && payload.action ? payload.action : null;
  if (action) parts.push(action);

  const channel = typeof payload.channel === 'string' && payload.channel ? payload.channel : null;
  if (channel) parts.push(channel.startsWith('#') ? channel : `#${channel}`);

  if (parts.length > 0) {
    return parts.slice(0, 3).join(' · ');
  }

  const previewKeys = keys.slice(0, 3).join(', ');
  const suffix = keys.length > 3 ? ` +${keys.length - 3}` : '';
  return `${keys.length} field${keys.length === 1 ? '' : 's'}: ${previewKeys}${suffix}`;
}

/** Pretty-prints a JSON payload safely with optional truncation for modal previews. */
export function formatPayloadPreview(payload: unknown, maxChars = 4000): string {
  if (payload === undefined) return 'undefined';
  try {
    const pretty = JSON.stringify(payload, null, 2);
    if (!pretty) return '{}';
    if (pretty.length <= maxChars) return pretty;
    return `${pretty.slice(0, maxChars)}\n… (truncated)`;
  } catch {
    return String(payload);
  }
}

/** Human-readable label for a FlowRunState (safe fallback if unknown). */
export function formatRunStateLabel(state?: FlowRunState | null): string {
  switch (state) {
    case 'queued':
      return 'Queued';
    case 'running':
      return 'Running';
    case 'waiting_approval':
      return 'Waiting Approval';
    case 'waiting_event':
      return 'Waiting Event';
    case 'succeeded':
      return 'Succeeded';
    case 'failed':
      return 'Failed';
    case 'cancelled':
      return 'Cancelled';
    case 'simulated':
      return 'Simulated';
    default:
      return 'Unknown';
  }
}
