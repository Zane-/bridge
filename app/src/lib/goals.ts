import type { BadgeTone } from '@/components/badge';
import type { IconName } from '@/components/icon';
import type {
  DispatchRun,
  Goal,
  GoalAutonomy,
  GoalAutonomyLevel,
  GoalCheckin,
  GoalCheckinCadence,
  GoalCrewMember,
  GoalCrewRole,
  GoalEvidence,
  GoalEvidenceSource,
  GoalExperiment,
  GoalExperimentStatus,
  GoalMeeting,
  GoalMeetingConfig,
  GoalMeetingStatus,
  GoalStatus,
  GoalStepSubmission,
  ItemStatus,
  Milestone,
  Priority,
  UpdateGoalAutonomyInput,
  UpsertGoalMeetingConfigInput,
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
export const MIN_GOAL_MAX_CONCURRENT_TASKS = 1;
export const MAX_GOAL_MAX_CONCURRENT_TASKS = 8;
export const DEFAULT_GOAL_MAX_CONCURRENT_TASKS = 2;
export const MIN_MEETING_INTERVAL_MINS = 60;
export const MAX_MEETING_INTERVAL_MINS = 10080;
export const MIN_MEETING_ROUNDS = 1;
export const MAX_MEETING_ROUNDS = 3;
export const MIN_MEETING_MAX_TURNS = 2;
export const MAX_MEETING_MAX_TURNS = 20;
export const MAX_GOAL_STEERING_FOCUS_CHARS = 1000;

export const GOAL_CREW_ROLES: readonly GoalCrewRole[] = [
  'lead',
  'builder',
  'critic',
  'researcher',
  'general',
];

export const GOAL_STEP_SIGNOFF_APPROVE_DECISION = 'Verify & check off';
export const GOAL_STEP_SIGNOFF_ITERATE_DECISION = 'Request iteration';
export const GOAL_STEP_SIGNOFF_DEFER_DECISION = 'Defer for now';

export function normalizeGoalAutonomy(
  autonomy?: Partial<GoalAutonomy> | null,
): GoalAutonomy {
  const agentEdits = Boolean(autonomy?.agent_edits);
  const autoMerge = Boolean(autonomy?.auto_merge);
  const rawLevel = autonomy?.autonomy_level;
  const autonomy_level: GoalAutonomyLevel =
    rawLevel === 'advise' || rawLevel === 'plan_and_build' || rawLevel === 'full_auto'
      ? rawLevel
      : !agentEdits
        ? 'advise'
        : autoMerge
          ? 'full_auto'
          : 'plan_and_build';
  const rawConcurrent = autonomy?.max_concurrent_tasks;
  const max_concurrent_tasks =
    typeof rawConcurrent === 'number' && Number.isFinite(rawConcurrent)
      ? Math.max(
          MIN_GOAL_MAX_CONCURRENT_TASKS,
          Math.min(MAX_GOAL_MAX_CONCURRENT_TASKS, Math.round(rawConcurrent)),
        )
      : DEFAULT_GOAL_MAX_CONCURRENT_TASKS;
  return {
    autonomy_level,
    agent_edits: autonomy_level !== 'advise' || agentEdits,
    auto_drive: Boolean(autonomy?.auto_drive),
    auto_merge: autoMerge,
    auto_resume_daily: Boolean(autonomy?.auto_resume_daily),
    max_concurrent_tasks,
    crew: Array.isArray(autonomy?.crew) ? autonomy.crew : [],
  };
}

export function buildAutonomyPresetPatch(level: GoalAutonomyLevel): UpdateGoalAutonomyInput {
  switch (level) {
    case 'advise':
      return {
        autonomy_level: 'advise',
        agent_edits: false,
        auto_drive: false,
        auto_merge: false,
      };
    case 'plan_and_build':
      return {
        autonomy_level: 'plan_and_build',
        agent_edits: true,
        auto_drive: true,
        auto_merge: false,
        auto_resume_daily: true,
        max_concurrent_tasks: DEFAULT_GOAL_MAX_CONCURRENT_TASKS,
      };
    case 'full_auto':
      return {
        autonomy_level: 'full_auto',
        agent_edits: true,
        auto_drive: true,
        auto_merge: true,
        auto_resume_daily: true,
        max_concurrent_tasks: DEFAULT_GOAL_MAX_CONCURRENT_TASKS,
      };
  }
}

export function goalAutonomyLevelLabel(level: GoalAutonomyLevel): string {
  switch (level) {
    case 'advise':
      return 'Advise';
    case 'plan_and_build':
      return 'Plan & Build';
    case 'full_auto':
      return 'Full Auto';
  }
}

export function goalAutonomyLevelTone(level: GoalAutonomyLevel): BadgeTone {
  switch (level) {
    case 'advise':
      return 'neutral';
    case 'plan_and_build':
      return 'accent';
    case 'full_auto':
      return 'warning';
  }
}

export function goalCrewRoleLabel(role: GoalCrewRole): string {
  switch (role) {
    case 'lead':
      return 'Lead';
    case 'builder':
      return 'Builder';
    case 'critic':
      return 'Critic';
    case 'researcher':
      return 'Researcher';
    case 'general':
      return 'General';
  }
}

export function nextGoalCrewRole(role: GoalCrewRole): GoalCrewRole {
  const idx = GOAL_CREW_ROLES.indexOf(role);
  return GOAL_CREW_ROLES[(idx + 1) % GOAL_CREW_ROLES.length] ?? 'general';
}

export function goalMeetingStatusLabel(status: GoalMeetingStatus): string {
  switch (status) {
    case 'discussing':
      return 'Discussing';
    case 'committing':
      return 'Scribe Committing';
    case 'completed':
      return 'Completed';
    case 'cancelled':
      return 'Cancelled';
    case 'failed':
      return 'Failed';
  }
}

export function goalMeetingStatusTone(status: GoalMeetingStatus): BadgeTone {
  switch (status) {
    case 'discussing':
    case 'committing':
      return 'accent';
    case 'completed':
      return 'success';
    case 'cancelled':
      return 'neutral';
    case 'failed':
      return 'danger';
  }
}

export function isGoalMeetingActive(meeting: Pick<GoalMeeting, 'status'>): boolean {
  return meeting.status === 'discussing' || meeting.status === 'committing';
}

export function formatMeetingSchedule(
  config: Pick<GoalMeetingConfig, 'schedule_kind' | 'interval_mins'>,
): string {
  switch (config.schedule_kind) {
    case 'interval': {
      const mins = config.interval_mins ?? 360;
      if (mins === 1440) return 'Daily';
      if (mins % 1440 === 0) return `Every ${mins / 1440}d`;
      if (mins % 60 === 0) return `Every ${mins / 60}h`;
      return `Every ${mins}m`;
    }
    case 'on_queue_empty':
      return 'When queue empties';
    case 'on_merge':
      return 'On PR merge';
    case 'manual':
      return 'Manual only';
  }
}

export function defaultCrewStrategySyncConfig(
  participants: GoalCrewMember[] = [],
): UpsertGoalMeetingConfigInput {
  return {
    title: 'Crew Strategy Sync',
    enabled: true,
    schedule_kind: 'interval',
    interval_mins: 360,
    participants,
    agenda_prompt:
      'Review current goal progress, share ideas and critique assumptions, unblock stuck tasks, and commit the highest-leverage next wave of milestones, tasks, and experiments.',
    discussion_rounds: 2,
    max_turns: 8,
    allow_actions: true,
    post_mode: 'linked_thread_with_recap',
  };
}

export function goalExperimentStatusLabel(status: GoalExperimentStatus): string {
  switch (status) {
    case 'proposed':
      return 'Proposed';
    case 'running':
      return 'Running';
    case 'kept':
      return 'Kept';
    case 'discarded':
      return 'Discarded';
    case 'inconclusive':
      return 'Inconclusive';
  }
}

export function goalExperimentStatusTone(status: GoalExperimentStatus): BadgeTone {
  switch (status) {
    case 'proposed':
      return 'neutral';
    case 'running':
      return 'accent';
    case 'kept':
      return 'success';
    case 'discarded':
      return 'danger';
    case 'inconclusive':
      return 'warning';
  }
}

export function formatExperimentDelta(
  exp: Pick<GoalExperiment, 'delta' | 'baseline_value' | 'result_value'>,
  unit?: string | null,
): string | null {
  const delta =
    typeof exp.delta === 'number' && Number.isFinite(exp.delta)
      ? exp.delta
      : typeof exp.result_value === 'number' &&
          Number.isFinite(exp.result_value) &&
          typeof exp.baseline_value === 'number' &&
          Number.isFinite(exp.baseline_value)
        ? exp.result_value - exp.baseline_value
        : null;
  if (delta === null) return null;
  const sign = delta > 0 ? '+' : '';
  return `${sign}${formatMetricValue(delta, unit)}`;
}

export interface GoalMissionState {
  label: string;
  detail?: string;
  tone: BadgeTone;
  icon: IconName;
}

export function describeGoalMissionState({
  goal,
  activeWork,
  activeMeeting,
  pendingSubmissionsCount = 0,
}: {
  goal: Pick<Goal, 'status' | 'paused_reason' | 'checkin_cadence' | 'autonomy'>;
  activeWork: Pick<GoalActiveWork, 'liveRuns' | 'activeItems' | 'readyItems' | 'blockedItems'>;
  activeMeeting?: Pick<
    GoalMeeting,
    'status' | 'current_round' | 'discussion_rounds' | 'turns_taken' | 'max_turns' | 'title'
  > | null;
  pendingSubmissionsCount?: number;
}): GoalMissionState {
  const autonomy = normalizeGoalAutonomy(goal.autonomy);

  if (activeMeeting && isGoalMeetingActive(activeMeeting)) {
    if (activeMeeting.status === 'committing') {
      return {
        label: 'Meeting committing · Scribe finalizing',
        detail: `${activeMeeting.title} · ${activeMeeting.turns_taken}/${activeMeeting.max_turns} turns`,
        tone: 'accent',
        icon: 'sparkles',
      };
    }
    return {
      label: `Meeting in progress · Round ${Math.max(1, activeMeeting.current_round)}/${Math.max(1, activeMeeting.discussion_rounds)}`,
      detail: `${activeMeeting.title} · ${activeMeeting.turns_taken}/${activeMeeting.max_turns} turns`,
      tone: 'accent',
      icon: 'message',
    };
  }

  if (
    goal.status === 'paused' &&
    goal.paused_reason === 'budget_exhausted' &&
    autonomy.auto_resume_daily
  ) {
    return {
      label: 'Budget sleeping · resumes UTC 00:00',
      tone: 'warning',
      icon: 'clock',
    };
  }

  if (goal.status === 'paused' && goal.paused_reason === 'target_met') {
    return {
      label: 'Target reached · awaiting sign-off',
      tone: 'success',
      icon: 'check-circle',
    };
  }

  if (pendingSubmissionsCount > 0) {
    return {
      label: `${pendingSubmissionsCount} step${pendingSubmissionsCount === 1 ? '' : 's'} awaiting your sign-off`,
      tone: 'warning',
      icon: 'alert',
    };
  }

  if (goal.status === 'active' && autonomy.auto_drive) {
    const activeCount = Math.max(activeWork.liveRuns.length, activeWork.activeItems.length);
    if (activeCount > 0) {
      return {
        label: `Auto-driving · ${activeCount} active task${activeCount === 1 ? '' : 's'}`,
        tone: 'success',
        icon: 'now',
      };
    }
    if (activeWork.readyItems.length > 0) {
      return {
        label: `Auto-driving · ${activeWork.readyItems.length} ready`,
        tone: 'accent',
        icon: 'play',
      };
    }
    return {
      label: 'Auto-driving · ready for next wave',
      tone: 'accent',
      icon: 'sparkles',
    };
  }

  if (activeWork.liveRuns.length > 0) {
    return {
      label: `${activeWork.liveRuns.length} agent${activeWork.liveRuns.length === 1 ? '' : 's'} working`,
      tone: 'accent',
      icon: 'now',
    };
  }

  switch (goal.status) {
    case 'draft':
      return { label: 'Draft · ready to activate', tone: 'neutral', icon: 'edit' };
    case 'met':
      return { label: 'Goal met', tone: 'success', icon: 'check-circle' };
    case 'stalled':
      return { label: 'Stalled · needs direction', tone: 'danger', icon: 'alert' };
    case 'paused':
      return {
        label:
          goal.paused_reason === 'budget_exhausted'
            ? 'Paused · daily budget reached'
            : goal.paused_reason === 'flat_streak'
              ? 'Paused · flat check-in streak'
              : 'Paused',
        tone: 'warning',
        icon: 'pause',
      };
    case 'archived':
      return { label: 'Archived', tone: 'neutral', icon: 'archive' };
    case 'active':
      return {
        label: `Active · ${goalCadenceLabel(goal.checkin_cadence)}`,
        tone: 'success',
        icon: 'now',
      };
  }
}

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
  meetingThreadIds: readonly string[] = [],
): GoalActiveWork {
  const slugLower = goal.project_slug.trim().toLowerCase();
  const scopeKeys = new Set<string>();
  const linkedItemIds = new Set<string>();
  const linkedMilestoneIds = new Set<string>();

  if (goal.thread_id?.trim()) {
    scopeKeys.add(`thread:${goal.thread_id.trim()}`);
  }
  for (const tid of meetingThreadIds) {
    if (tid?.trim()) scopeKeys.add(`thread:${tid.trim()}`);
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

export interface GoalWorkSummary extends GoalActiveWork {
  allItems: WorkItem[];
  mergedItems: WorkItem[];
  humanItems: WorkItem[];
  agentItems: WorkItem[];
  directItemIds: Set<string>;
  milestoneItemIds: Set<string>;
  linkedMilestones: Milestone[];
  checklistStepByTarget: Map<string, string>;
}

/**
 * Full work breakdown for a Goal's Work tab, combining directly linked items, subtasks,
 * and every item belonging to a linked milestone.
 */
export function computeGoalWorkSummary(
  goal: Pick<Goal, 'project_slug' | 'thread_id' | 'links'>,
  projectItems: readonly WorkItem[],
  projectMilestones: readonly Milestone[],
  activeRuns: readonly DispatchRun[],
  meetings: readonly Pick<GoalMeeting, 'transcript_thread_id'>[] = [],
): GoalWorkSummary {
  const meetingThreadIds = meetings
    .map((m) => m.transcript_thread_id ?? '')
    .filter((id): id is string => Boolean(id));
  const base = resolveGoalActiveWork(goal, projectItems, activeRuns, meetingThreadIds);

  const slugLower = goal.project_slug.trim().toLowerCase();
  const directItemIds = new Set<string>();
  const linkedMilestoneIds = new Set<string>();
  const checklistStepByTarget = new Map<string, string>();

  for (const link of goal.links ?? []) {
    const targetId = link.target_id.trim();
    if (!targetId) continue;
    if (link.checklist_item_id?.trim()) {
      checklistStepByTarget.set(`${link.target_kind}:${targetId}`, link.checklist_item_id.trim());
    }
    if (link.target_kind === 'item') directItemIds.add(targetId);
    else if (link.target_kind === 'milestone') linkedMilestoneIds.add(targetId);
  }

  const linkedMilestones = projectMilestones.filter(
    (m) =>
      m.project_slug.trim().toLowerCase() === slugLower && linkedMilestoneIds.has(m.id),
  );

  const allItems: WorkItem[] = [];
  const milestoneItemIds = new Set<string>();
  for (const item of projectItems) {
    if (item.archived_at) continue;
    if (item.project_slug.trim().toLowerCase() !== slugLower) continue;
    const isDirect =
      directItemIds.has(item.id) || Boolean(item.parent_id && directItemIds.has(item.parent_id));
    const isViaMilestone = Boolean(item.milestone_id && linkedMilestoneIds.has(item.milestone_id));
    if (!isDirect && !isViaMilestone) continue;
    allItems.push(item);
    if (isViaMilestone) milestoneItemIds.add(item.id);
  }

  const mergedItems = allItems.filter((i) => i.status === 'merged' || i.status === 'closed');
  const { humanItems, agentItems } = splitGoalWorkItems(allItems);

  return {
    ...base,
    allItems,
    mergedItems,
    humanItems,
    agentItems,
    directItemIds,
    milestoneItemIds,
    linkedMilestones,
    checklistStepByTarget,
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
  meetings: readonly Pick<GoalMeeting, 'title' | 'transcript_thread_id'>[] = [],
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
    const meeting = meetings.find((m) => m.transcript_thread_id === tid);
    if (meeting) return `Meeting · ${meeting.title}`;
    return 'Linked thread';
  }
  return scope;
}

export interface GoalAgentTurnEntry {
  agent_id: string;
  turns: number;
}

export interface GoalTurnBurnSummary {
  turnsUsedToday: number;
  dailyTurnBudget: number;
  budgetRatioPct: number;
  byAgent: GoalAgentTurnEntry[];
}

/**
 * Resolves live daily turn burn and sorted per-agent breakdown for a goal, falling back to
 * the latest check-in snapshot only on older hubs that do not populate `goal.turns_used_today`.
 */
export function resolveGoalTurnBurn(
  goal: Pick<Goal, 'daily_turn_budget' | 'turns_used_today' | 'turns_by_agent'>,
  latestCheckin?: Pick<GoalCheckin, 'turns_used_today'> | null,
): GoalTurnBurnSummary {
  const rawUsed =
    typeof goal.turns_used_today === 'number' && Number.isFinite(goal.turns_used_today)
      ? goal.turns_used_today
      : typeof latestCheckin?.turns_used_today === 'number' &&
          Number.isFinite(latestCheckin.turns_used_today)
        ? latestCheckin.turns_used_today
        : 0;
  const turnsUsedToday = Math.max(0, Math.round(rawUsed));
  const dailyTurnBudget =
    typeof goal.daily_turn_budget === 'number' && Number.isFinite(goal.daily_turn_budget)
      ? Math.max(0, Math.round(goal.daily_turn_budget))
      : 0;
  const budgetRatioPct =
    dailyTurnBudget > 0 ? Math.min(100, Math.round((turnsUsedToday / dailyTurnBudget) * 100)) : 0;

  const byAgent: GoalAgentTurnEntry[] = [];
  if (goal.turns_by_agent && typeof goal.turns_by_agent === 'object') {
    for (const [agentId, count] of Object.entries(goal.turns_by_agent)) {
      const trimmed = agentId.trim();
      if (!trimmed || typeof count !== 'number' || !Number.isFinite(count) || count <= 0) {
        continue;
      }
      byAgent.push({ agent_id: trimmed, turns: Math.round(count) });
    }
  }
  byAgent.sort((a, b) => {
    if (b.turns !== a.turns) return b.turns - a.turns;
    return a.agent_id.localeCompare(b.agent_id);
  });

  return {
    turnsUsedToday,
    dailyTurnBudget,
    budgetRatioPct,
    byAgent,
  };
}

/** Formats per-agent turn counts compactly (e.g. `dev-a 14 · dev-b 9`). */
export function formatAgentTurnBreakdown(
  entries: readonly GoalAgentTurnEntry[],
  agentLabelById?: ReadonlyMap<string, string>,
  maxShown = 4,
): string | null {
  if (entries.length === 0) return null;
  const shown = entries.slice(0, Math.max(1, maxShown)).map((entry) => {
    const label = agentLabelById?.get(entry.agent_id.toLowerCase()) || entry.agent_id;
    return `${label} ${entry.turns}`;
  });
  const overflow = entries.length - shown.length;
  if (overflow > 0) shown.push(`+${overflow}`);
  return shown.join(' · ');
}

export function isWorkItemDone(item: Pick<WorkItem, 'status'>): boolean {
  return item.status === 'merged' || item.status === 'closed';
}

export interface GoalHumanAgentSplit {
  humanItems: WorkItem[];
  agentItems: WorkItem[];
}

/**
 * Splits linked goal work into open human-only items (`needs_human === true && !done`)
 * versus agent-driveable / completed items.
 */
export function splitGoalWorkItems(items: readonly WorkItem[]): GoalHumanAgentSplit {
  const humanItems: WorkItem[] = [];
  const agentItems: WorkItem[] = [];
  for (const item of items) {
    if (item.needs_human === true && !isWorkItemDone(item)) {
      humanItems.push(item);
    } else {
      agentItems.push(item);
    }
  }
  return { humanItems, agentItems };
}

export interface GoalChecklistStepProgress {
  stepId: string;
  total: number;
  merged: number;
  inProgress: number;
  inReview: number;
  ready: number;
  blocked: number;
  needsHuman: number;
  pct: number;
  allMerged: boolean;
  summaryLabel: string;
  items: WorkItem[];
}

/**
 * Rolls up linked tasks (direct item links, child subtasks, and items inside linked milestones)
 * tagged to each qualitative checklist step.
 */
export function computeGoalChecklistProgress(
  goal: Pick<Goal, 'project_slug' | 'checklist' | 'links'>,
  projectItems: readonly WorkItem[],
): Record<string, GoalChecklistStepProgress> {
  const slugLower = goal.project_slug.trim().toLowerCase();
  const directItemsByStep = new Map<string, Set<string>>();
  const milestonesByStep = new Map<string, Set<string>>();

  for (const link of goal.links ?? []) {
    const stepId = link.checklist_item_id?.trim();
    const targetId = link.target_id.trim();
    if (!stepId || !targetId) continue;
    if (link.target_kind === 'item') {
      let set = directItemsByStep.get(stepId);
      if (!set) {
        set = new Set<string>();
        directItemsByStep.set(stepId, set);
      }
      set.add(targetId);
    } else if (link.target_kind === 'milestone') {
      let set = milestonesByStep.get(stepId);
      if (!set) {
        set = new Set<string>();
        milestonesByStep.set(stepId, set);
      }
      set.add(targetId);
    }
  }

  const eligibleItems = projectItems.filter(
    (item) => !item.archived_at && item.project_slug.trim().toLowerCase() === slugLower,
  );

  const result: Record<string, GoalChecklistStepProgress> = {};
  for (const step of goal.checklist ?? []) {
    const directIds = directItemsByStep.get(step.id);
    const milestoneIds = milestonesByStep.get(step.id);
    const matched: WorkItem[] = [];
    if (directIds || milestoneIds) {
      for (const item of eligibleItems) {
        const matchesDirect = Boolean(
          directIds &&
            (directIds.has(item.id) || (item.parent_id && directIds.has(item.parent_id))),
        );
        const matchesMilestone = Boolean(
          milestoneIds && item.milestone_id && milestoneIds.has(item.milestone_id),
        );
        if (matchesDirect || matchesMilestone) {
          matched.push(item);
        }
      }
    }

    const total = matched.length;
    let merged = 0;
    let inProgress = 0;
    let inReview = 0;
    let ready = 0;
    let blocked = 0;
    let needsHuman = 0;

    for (const item of matched) {
      if (isWorkItemDone(item)) {
        merged += 1;
      } else {
        if (item.status === 'in_progress') inProgress += 1;
        else if (
          item.status === 'in_review' ||
          item.status === 'changes_requested' ||
          item.status === 'approved'
        ) {
          inReview += 1;
        } else if (item.status === 'ready') ready += 1;
        else if (item.status === 'blocked') blocked += 1;
        if (item.needs_human === true) needsHuman += 1;
      }
    }

    const pct = total > 0 ? Math.round((merged / total) * 100) : 0;
    const allMerged = total > 0 && merged === total;
    let summaryLabel = '';
    if (total > 0) {
      if (allMerged) {
        summaryLabel = step.done
          ? `${merged}/${total} linked tasks merged`
          : 'All linked tasks merged — ready for sign-off';
      } else {
        const parts = [`${merged}/${total} merged`];
        if (inProgress > 0) parts.push(`${inProgress} in progress`);
        if (inReview > 0) parts.push(`${inReview} in review`);
        if (ready > 0) parts.push(`${ready} ready`);
        if (blocked > 0) parts.push(`${blocked} blocked`);
        if (needsHuman > 0) parts.push(`${needsHuman} needs human`);
        summaryLabel = parts.join(' · ');
      }
    }

    result[step.id] = {
      stepId: step.id,
      total,
      merged,
      inProgress,
      inReview,
      ready,
      blocked,
      needsHuman,
      pct,
      allMerged,
      summaryLabel,
      items: matched,
    };
  }

  return result;
}

const WORK_GROUP_STATUS_RANK: Record<ItemStatus, number> = {
  in_progress: 0,
  in_review: 1,
  changes_requested: 2,
  approved: 3,
  blocked: 4,
  ready: 5,
  backlog: 6,
  merged: 7,
  closed: 8,
};

const WORK_GROUP_PRIORITY_RANK: Record<Priority, number> = {
  P0: 0,
  P1: 1,
  P2: 2,
  P3: 3,
};

function sortWorkGroupItems(items: readonly WorkItem[]): WorkItem[] {
  return [...items].sort((a, b) => {
    const statusDiff = (WORK_GROUP_STATUS_RANK[a.status] ?? 9) - (WORK_GROUP_STATUS_RANK[b.status] ?? 9);
    if (statusDiff !== 0) return statusDiff;
    const prioDiff = (WORK_GROUP_PRIORITY_RANK[a.priority] ?? 9) - (WORK_GROUP_PRIORITY_RANK[b.priority] ?? 9);
    if (prioDiff !== 0) return prioDiff;
    return (b.updated_at || '').localeCompare(a.updated_at || '');
  });
}

export interface GoalMilestoneWorkGroup {
  id: string;
  milestone: Milestone | null;
  title: string;
  items: WorkItem[];
  doneCount: number;
  totalCount: number;
  completionPct: number;
}

/**
 * Groups goal work items under their linked Milestone headers (ordered by `sort_order`)
 * plus an `"Unassigned / Direct Tasks"` group for items not belonging to a linked milestone.
 */
export function groupGoalWorkByMilestone(
  allItems: readonly WorkItem[],
  linkedMilestones: readonly Milestone[],
): GoalMilestoneWorkGroup[] {
  const sortedMilestones = [...linkedMilestones].sort((a, b) => {
    if (a.sort_order !== b.sort_order) return a.sort_order - b.sort_order;
    return (a.created_at || '').localeCompare(b.created_at || '');
  });

  const milestoneIdSet = new Set(sortedMilestones.map((m) => m.id));
  const itemsByMilestone = new Map<string, WorkItem[]>();
  const directItems: WorkItem[] = [];

  for (const item of allItems) {
    if (item.milestone_id && milestoneIdSet.has(item.milestone_id)) {
      const list = itemsByMilestone.get(item.milestone_id);
      if (list) list.push(item);
      else itemsByMilestone.set(item.milestone_id, [item]);
    } else {
      directItems.push(item);
    }
  }

  const groups: GoalMilestoneWorkGroup[] = sortedMilestones.map((ms) => {
    const grouped = sortWorkGroupItems(itemsByMilestone.get(ms.id) ?? []);
    const doneCount = grouped.filter((item) => isWorkItemDone(item)).length;
    const totalCount = grouped.length;
    const completionPct = totalCount > 0 ? Math.round((doneCount / totalCount) * 100) : 0;
    return {
      id: `milestone:${ms.id}`,
      milestone: ms,
      title: ms.title,
      items: grouped,
      doneCount,
      totalCount,
      completionPct,
    };
  });

  if (directItems.length > 0) {
    const sortedDirect = sortWorkGroupItems(directItems);
    const doneCount = sortedDirect.filter((item) => isWorkItemDone(item)).length;
    const totalCount = sortedDirect.length;
    groups.push({
      id: 'direct',
      milestone: null,
      title: 'Unassigned / Direct Tasks',
      items: sortedDirect,
      doneCount,
      totalCount,
      completionPct: totalCount > 0 ? Math.round((doneCount / totalCount) * 100) : 0,
    });
  }

  return groups;
}

/** Counts unresolved (`!merged && !closed`) dependencies listed in `item.blocked_by`. */
export function countOpenBlockers(
  item: Pick<WorkItem, 'blocked_by'>,
  itemsById: ReadonlyMap<string, Pick<WorkItem, 'id' | 'status'>>,
): number {
  const seen = new Set<string>();
  let open = 0;
  for (const rawId of item.blocked_by ?? []) {
    const id = rawId.trim();
    if (!id || seen.has(id)) continue;
    seen.add(id);
    const dep = itemsById.get(id);
    if (!dep || !isWorkItemDone(dep)) {
      open += 1;
    }
  }
  return open;
}

export type GoalProofSourceKind = 'evidence' | 'experiment' | 'step_submission';

export interface GoalProofItem {
  attachmentId: string;
  sourceKind: GoalProofSourceKind;
  sourceLabel: 'Evidence' | 'Experiment' | 'Step Sign-off';
  timestamp: string;
  actor: string;
  title?: string;
  summary: string;
  deltaLabel?: string | null;
  sourceId: string;
}

const PROOF_SOURCE_RANK: Record<GoalProofSourceKind, number> = {
  step_submission: 0,
  experiment: 1,
  evidence: 2,
};

/**
 * Gathers every unique `attachment_id` across evidence, experiments, and step sign-off submissions,
 * ordered chronologically (newest first) with source metadata for the Proof & Renders Gallery.
 */
export function collectGoalProofItems(
  evidence: readonly GoalEvidence[],
  experiments: readonly GoalExperiment[],
  stepSubmissions: readonly GoalStepSubmission[],
  metricUnit?: string | null,
): GoalProofItem[] {
  const candidates: GoalProofItem[] = [];

  for (const ev of evidence) {
    const attachmentId = ev.attachment_id?.trim();
    if (!attachmentId) continue;
    const metricLabel =
      typeof ev.value === 'number' && Number.isFinite(ev.value)
        ? formatMetricValue(ev.value, metricUnit)
        : null;
    candidates.push({
      attachmentId,
      sourceKind: 'evidence',
      sourceLabel: 'Evidence',
      timestamp: ev.created_at || '',
      actor: ev.recorded_by,
      summary: ev.summary?.trim() || metricLabel || goalEvidenceSourceLabel(ev.source),
      deltaLabel: metricLabel,
      sourceId: ev.id,
    });
  }

  for (const exp of experiments) {
    const delta = formatExperimentDelta(exp, metricUnit);
    for (const rawId of exp.attachment_ids ?? []) {
      const attachmentId = rawId?.trim();
      if (!attachmentId) continue;
      candidates.push({
        attachmentId,
        sourceKind: 'experiment',
        sourceLabel: 'Experiment',
        timestamp: exp.updated_at || exp.created_at || '',
        actor: exp.proposed_by,
        title: exp.title,
        summary: exp.outcome_notes?.trim() || exp.hypothesis?.trim() || exp.title,
        deltaLabel: delta ? `Δ ${delta}` : null,
        sourceId: exp.id,
      });
    }
  }

  for (const sub of stepSubmissions) {
    for (const rawId of sub.attachment_ids ?? []) {
      const attachmentId = rawId?.trim();
      if (!attachmentId) continue;
      candidates.push({
        attachmentId,
        sourceKind: 'step_submission',
        sourceLabel: 'Step Sign-off',
        timestamp: sub.created_at || '',
        actor: sub.submitted_by,
        summary: sub.summary?.trim() || sub.proof?.trim() || 'Step sign-off proof',
        deltaLabel: null,
        sourceId: sub.id,
      });
    }
  }

  candidates.sort((a, b) => {
    const timeDiff = (b.timestamp || '').localeCompare(a.timestamp || '');
    if (timeDiff !== 0) return timeDiff;
    const rankDiff = PROOF_SOURCE_RANK[a.sourceKind] - PROOF_SOURCE_RANK[b.sourceKind];
    if (rankDiff !== 0) return rankDiff;
    return a.attachmentId.localeCompare(b.attachmentId);
  });

  const seen = new Set<string>();
  const unique: GoalProofItem[] = [];
  for (const entry of candidates) {
    if (seen.has(entry.attachmentId)) continue;
    seen.add(entry.attachmentId);
    unique.push(entry);
  }
  return unique;
}
