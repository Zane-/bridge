import type { BadgeTone } from '@/components/badge';
import type {
  DispatchRun,
  Goal,
  GoalCheckinCadence,
  GoalEvidence,
  GoalEvidenceSource,
  GoalStatus,
  ItemStatus,
  WorkItem,
} from '@/types/bridge';

export function goalStatusLabel(status: GoalStatus): string {
  switch (status) {
    case 'draft':
      return 'Draft';
    case 'active':
      return 'Active';
    case 'met':
      return 'Met';
    case 'stalled':
      return 'Stalled';
    case 'paused':
      return 'Paused';
    case 'archived':
      return 'Archived';
  }
}

export function goalStatusTone(status: GoalStatus): BadgeTone {
  switch (status) {
    case 'active':
      return 'success';
    case 'met':
      return 'accent';
    case 'paused':
      return 'warning';
    case 'stalled':
      return 'danger';
    case 'draft':
    case 'archived':
      return 'neutral';
  }
}

export function goalCadenceLabel(cadence: GoalCheckinCadence): string {
  switch (cadence as string) {
    case 'manual':
      return 'Manual check-ins';
    case 'every_6h':
    case 'every6h':
      return 'Every 6h';
    case 'daily':
      return 'Daily';
    case 'on_merge':
      return 'On merge';
    default:
      return cadence;
  }
}

export function goalEvidenceSourceLabel(source: GoalEvidenceSource): string {
  switch (source) {
    case 'hub_measured':
      return 'Hub-measured';
    case 'hypothesis':
      return 'Hypothesis';
    case 'checklist':
      return 'Checklist';
  }
}

export function formatMetricValue(value: number | null | undefined, unit?: string | null): string {
  if (value === null || value === undefined || !Number.isFinite(value)) return '—';
  const abs = Math.abs(value);
  const rounded =
    abs === 0
      ? '0'
      : abs >= 100
        ? value.toFixed(0)
        : abs >= 10
          ? value.toFixed(1).replace(/\.0$/, '')
          : abs >= 1
            ? value.toFixed(2).replace(/\.?0+$/, '')
            : value
                .toPrecision(3)
                .replace(/(\.\d*?[1-9])0+$/, '$1')
                .replace(/\.0+$/, '');
  return unit ? `${rounded} ${unit}` : rounded;
}

export function shortSha(sha?: string | null): string {
  if (!sha) return 'no commit';
  return sha.slice(0, 7);
}

export function useLogScaleByDefault(goal: Pick<Goal, 'baseline_value' | 'target_value'>): boolean {
  const b = goal.baseline_value;
  const t = goal.target_value;
  if (b === null || b === undefined || t === null || t === undefined) return false;
  if (!Number.isFinite(b) || !Number.isFinite(t) || b <= 0 || t <= 0) return false;
  const lo = Math.min(b, t);
  const hi = Math.max(b, t);
  return hi / lo >= 10;
}

export function formatGoalHeadlineValue(goal: Goal): string {
  if (goal.kind === 'checklist') {
    const done = goal.checklist.filter((c) => c.done).length;
    return `${done} / ${goal.checklist.length} done`;
  }
  return formatMetricValue(goal.current_value, goal.metric_unit);
}

export function formatGoalTargetText(goal: Goal): string {
  if (goal.kind === 'checklist') return 'Human sign-off';
  if (goal.target_value === null || goal.target_value === undefined) return 'Target unset';
  return `Target ${formatMetricValue(goal.target_value, goal.metric_unit)}`;
}

export function formatGoalProgressNote(goal: Goal): string {
  if (goal.kind === 'checklist') {
    const done = goal.checklist.filter((c) => c.done).length;
    if (goal.checklist.length === 0) return 'Add checklist steps to track progress';
    return `${done} of ${goal.checklist.length} human-verified steps complete`;
  }
  if (goal.current_value === null || goal.current_value === undefined) {
    return 'Awaiting hub baseline run';
  }
  const b = goal.baseline_value;
  const c = goal.current_value;
  if (
    goal.uses_log_scale &&
    goal.direction === 'lower' &&
    b !== null &&
    b !== undefined &&
    b > 0 &&
    c > 0 &&
    c < b
  ) {
    const factor = (b / c).toFixed(1).replace(/\.0$/, '');
    return `${factor}× faster (log scale)`;
  }
  if (
    goal.uses_log_scale &&
    goal.direction === 'higher' &&
    b !== null &&
    b !== undefined &&
    b > 0 &&
    c > b
  ) {
    const factor = (c / b).toFixed(1).replace(/\.0$/, '');
    return `${factor}× higher (log scale)`;
  }
  if (goal.progress_pct !== null && goal.progress_pct !== undefined) {
    return `${goal.progress_pct}% toward target${goal.uses_log_scale ? ' (log scale)' : ''}`;
  }
  return 'Measured against baseline';
}

export interface TrendPlotPoint {
  id: string;
  label: string;
  value: number;
  source: GoalEvidenceSource;
  measured: boolean;
  commitSha?: string | null;
  recordedBy: string;
  summary: string;
  createdAt: string;
  /** Normalized height from bottom (0 = min, 100 = max). */
  heightPct: number;
}

export interface TrendSeries {
  points: TrendPlotPoint[];
  minValue: number;
  maxValue: number;
  targetPct: number | null;
  usedLog: boolean;
}

export function buildTrendSeries(
  evidence: GoalEvidence[],
  baseline: number | null | undefined,
  target: number | null | undefined,
  scale: 'log' | 'linear',
): TrendSeries | null {
  const numericEvidence = [...evidence]
    .reverse()
    .filter(
      (ev): ev is GoalEvidence & { value: number } =>
        ev.source !== 'checklist' && typeof ev.value === 'number' && Number.isFinite(ev.value),
    );
  if (numericEvidence.length === 0) return null;

  const allVals = numericEvidence.map((ev) => ev.value);
  if (typeof baseline === 'number' && Number.isFinite(baseline)) allVals.push(baseline);
  if (typeof target === 'number' && Number.isFinite(target)) allVals.push(target);

  const minValue = Math.min(...allVals);
  const maxValue = Math.max(...allVals);
  const usedLog = scale === 'log' && minValue > 0;
  const mapVal = (v: number) => (usedLog ? Math.log10(v) : v);
  const minM = mapVal(minValue);
  const maxM = mapVal(maxValue);
  const span = maxM - minM || 1;
  const pctAt = (v: number) => Math.max(4, Math.min(96, ((mapVal(v) - minM) / span) * 100));

  const hasBaseline = typeof baseline === 'number' && Number.isFinite(baseline);
  let measuredIdx = 0;
  let baselineLabeled = false;
  let hypIdx = 0;
  const points: TrendPlotPoint[] = numericEvidence.map((ev) => {
    const measured = ev.source === 'hub_measured';
    let label: string;
    if (measured) {
      const matchesBaseline =
        hasBaseline &&
        !baselineLabeled &&
        measuredIdx === 0 &&
        Math.abs(ev.value - baseline) <= 1e-9 * Math.max(1, Math.abs(baseline));
      if (matchesBaseline) {
        baselineLabeled = true;
        measuredIdx += 1;
        label = 'B0';
      } else {
        measuredIdx += 1;
        label = baselineLabeled ? `M${measuredIdx - 1}` : `M${measuredIdx}`;
      }
    } else {
      label = `H${++hypIdx}`;
    }
    return {
      id: ev.id,
      label,
      value: ev.value,
      source: ev.source,
      measured,
      commitSha: ev.commit_sha,
      recordedBy: ev.recorded_by,
      summary: ev.summary,
      createdAt: ev.created_at,
      heightPct: pctAt(ev.value),
    };
  });

  const targetPct =
    typeof target === 'number' && Number.isFinite(target) ? pctAt(target) : null;

  return { points, minValue, maxValue, targetPct, usedLog };
}

export const MIN_GOAL_DAILY_TURN_BUDGET = 1;
export const MAX_GOAL_DAILY_TURN_BUDGET = 500;
export const MIN_GOAL_FLAT_CHECKINS = 1;
export const MAX_GOAL_FLAT_CHECKINS = 50;

export function parseGoalDailyTurnBudget(raw: string): number | null {
  const trimmed = raw.trim();
  if (!/^\d+$/.test(trimmed)) return null;
  const n = Number(trimmed);
  if (!Number.isInteger(n) || n < MIN_GOAL_DAILY_TURN_BUDGET || n > MAX_GOAL_DAILY_TURN_BUDGET) {
    return null;
  }
  return n;
}

export function parseGoalFlatCheckins(raw: string): number | null {
  const trimmed = raw.trim();
  if (!/^\d+$/.test(trimmed)) return null;
  const n = Number(trimmed);
  if (!Number.isInteger(n) || n < MIN_GOAL_FLAT_CHECKINS || n > MAX_GOAL_FLAT_CHECKINS) {
    return null;
  }
  return n;
}

export interface GoalActiveWork {
  liveRuns: DispatchRun[];
  activeItems: WorkItem[];
  readyItems: WorkItem[];
  blockedItems: WorkItem[];
  totalItems: number;
}

const ACTIVE_ITEM_RANK: Partial<Record<ItemStatus, number>> = {
  in_progress: 0,
  in_review: 1,
  changes_requested: 2,
  approved: 3,
};

const RUN_STATE_RANK: Record<string, number> = {
  running: 0,
  claimed: 1,
  queued: 2,
};

function isLiveRunState(state: string): boolean {
  return state === 'running' || state === 'claimed' || state === 'queued';
}

/**
 * Resolves live agent runs and active/ready/blocked linked work items belonging to `goal`
 * (covering the goal's thread, linked threads, linked items + subtasks, linked milestone items,
 * and their PR scopes).
 */
export function resolveGoalActiveWork(
  goal: Pick<Goal, 'project_slug' | 'thread_id' | 'links'>,
  projectItems: readonly WorkItem[],
  activeRuns: readonly DispatchRun[],
): GoalActiveWork {
  const slugLower = goal.project_slug.trim().toLowerCase();
  const scopeKeys = new Set<string>();
  const linkedItemIds = new Set<string>();
  const linkedMilestoneIds = new Set<string>();

  if (goal.thread_id?.trim()) {
    scopeKeys.add(`thread:${goal.thread_id.trim()}`);
  }
  for (const link of goal.links ?? []) {
    const targetId = link.target_id.trim();
    if (!targetId) continue;
    if (link.target_kind === 'thread') {
      scopeKeys.add(`thread:${targetId}`);
    } else if (link.target_kind === 'item') {
      linkedItemIds.add(targetId);
      scopeKeys.add(`item:${targetId}`);
    } else if (link.target_kind === 'milestone') {
      linkedMilestoneIds.add(targetId);
    }
  }

  const goalItems: WorkItem[] = [];
  for (const item of projectItems) {
    if (item.archived_at) continue;
    if (item.project_slug.trim().toLowerCase() !== slugLower) continue;
    const matches =
      linkedItemIds.has(item.id) ||
      Boolean(item.parent_id && linkedItemIds.has(item.parent_id)) ||
      Boolean(item.milestone_id && linkedMilestoneIds.has(item.milestone_id));
    if (!matches) continue;
    goalItems.push(item);
    scopeKeys.add(`item:${item.id}`);
    if (typeof item.pr_number === 'number') {
      scopeKeys.add(`pr:${item.pr_number}`);
    }
  }

  const seenRuns = new Set<string>();
  const liveRuns: DispatchRun[] = [];
  for (const run of activeRuns) {
    if (!isLiveRunState(run.state)) continue;
    if (run.project_slug.trim().toLowerCase() !== slugLower) continue;
    if (!scopeKeys.has(run.scope_key) && !scopeKeys.has(run.reply_channel)) continue;
    if (seenRuns.has(run.id)) continue;
    seenRuns.add(run.id);
    liveRuns.push(run);
  }
  liveRuns.sort((a, b) => {
    const rankDiff = (RUN_STATE_RANK[a.state] ?? 9) - (RUN_STATE_RANK[b.state] ?? 9);
    if (rankDiff !== 0) return rankDiff;
    return (b.started_at || '').localeCompare(a.started_at || '');
  });

  const activeItems = goalItems
    .filter((item) => item.status in ACTIVE_ITEM_RANK)
    .sort((a, b) => {
      const rankDiff = (ACTIVE_ITEM_RANK[a.status] ?? 9) - (ACTIVE_ITEM_RANK[b.status] ?? 9);
      if (rankDiff !== 0) return rankDiff;
      return (b.updated_at || '').localeCompare(a.updated_at || '');
    });
  const readyItems = goalItems.filter((item) => item.status === 'ready');
  const blockedItems = goalItems.filter((item) => item.status === 'blocked');

  return {
    liveRuns,
    activeItems,
    readyItems,
    blockedItems,
    totalItems: goalItems.length,
  };
}

/** Concise one-line summary of linked work currently in flight or queued for a goal. */
export function formatGoalActiveWorkSummary(work: GoalActiveWork): string | null {
  const parts: string[] = [];
  const inProgress = work.activeItems.filter((i) => i.status === 'in_progress').length;
  const inReview = work.activeItems.filter(
    (i) => i.status === 'in_review' || i.status === 'changes_requested' || i.status === 'approved',
  ).length;
  if (inProgress > 0) parts.push(`${inProgress} in progress`);
  if (inReview > 0) parts.push(`${inReview} in review`);
  if (work.readyItems.length > 0) parts.push(`${work.readyItems.length} ready`);
  if (work.blockedItems.length > 0) parts.push(`${work.blockedItems.length} blocked`);
  return parts.length > 0 ? parts.join(' · ') : null;
}

/** Short human-readable label for what a live agent run on a goal is currently touching. */
export function resolveGoalRunTargetLabel(
  run: Pick<DispatchRun, 'scope_key'>,
  goal: Pick<Goal, 'thread_id'>,
  projectItems: readonly WorkItem[],
): string {
  const scope = run.scope_key.trim();
  if (scope.startsWith('item:')) {
    const id = scope.slice('item:'.length);
    const item = projectItems.find((i) => i.id === id);
    if (item) return item.pr_number ? `PR #${item.pr_number} · ${item.title}` : item.title;
    return `Task ${id.slice(0, 8)}`;
  }
  if (scope.startsWith('pr:')) {
    const num = Number(scope.slice('pr:'.length));
    const item = Number.isFinite(num)
      ? projectItems.find((i) => i.pr_number === num)
      : undefined;
    if (item) return `PR #${num} · ${item.title}`;
    return `PR #${scope.slice('pr:'.length)}`;
  }
  if (scope.startsWith('thread:')) {
    const tid = scope.slice('thread:'.length);
    if (goal.thread_id && tid === goal.thread_id) return 'Goal thread';
    return 'Linked thread';
  }
  return scope;
}
