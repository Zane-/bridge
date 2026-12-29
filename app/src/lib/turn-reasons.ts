import { agentCostLabel } from '@/lib/cost';
import type { AgentRunStats, TurnReason } from '@/types/bridge';

const LABELS: Record<TurnReason, string> = {
  person: 'People',
  agent: 'Other agents',
  pr_updated: 'PR updates',
  changes_requested: 'Changes requested',
  conflicts: 'PR conflicts',
  verification_failed: 'Failed verification',
  verification_passed: 'Passed verification',
  unblocked: 'Unblocked tasks',
  work_queue: 'Work queue',
  goal_checkin: 'Goal check-ins',
  schedule: 'Scheduled autopilots',
  other_hub: 'Other Bridge notices',
};

export interface TurnReasonRow {
  key: string;
  label: string;
  turns: string;
  cost: string;
}

/** One row per reason, in the hub's order. A reason this app doesn't know keeps its own name. */
export function turnReasonRows(stats?: Pick<AgentRunStats, 'by_reason'>): TurnReasonRow[] {
  return (stats?.by_reason ?? []).map((entry) => ({
    key: entry.reason,
    label: LABELS[entry.reason] ?? String(entry.reason).replaceAll('_', ' '),
    turns: `${entry.runs} ${entry.runs === 1 ? 'turn' : 'turns'}`,
    cost: agentCostLabel(entry),
  }));
}

/** The biggest reasons on one line, such as `Other agents 12 · People 8 · 3 more`. */
export function turnReasonSummary(stats?: Pick<AgentRunStats, 'by_reason'>, shown = 3): string {
  const entries = stats?.by_reason ?? [];
  const parts = turnReasonRows(stats)
    .slice(0, shown)
    .map((row, i) => `${row.label} ${entries[i]?.runs ?? 0}`);
  if (entries.length > shown) parts.push(`${entries.length - shown} more`);
  return parts.join(' · ');
}
