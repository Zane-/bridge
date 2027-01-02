import type { CallerInfo, ReviewSummary, WorkItem } from '../types/bridge';

/** Whether the item's linked PR (or the item itself) is merged. */
export function isPrMerged(
  item?: Pick<WorkItem, 'status' | 'pr_state'> | null,
): boolean {
  if (!item) return false;
  return item.status === 'merged' || item.pr_state === 'merged';
}

/** Whether the item's linked PR (or the item itself) is closed without merging. */
export function isPrClosed(
  item?: Pick<WorkItem, 'status' | 'pr_state'> | null,
): boolean {
  if (!item) return false;
  return item.status === 'closed' || item.pr_state === 'closed';
}

/** Whether an item or its linked pull request has reached a terminal GitHub state. */
export function isTerminalPr(
  item?: Pick<WorkItem, 'status' | 'pr_state'> | null,
): boolean {
  return isPrMerged(item) || isPrClosed(item);
}

/**
 * Plain-English summary headline when an item or its linked PR is merged/closed,
 * or `null` while the PR is still open.
 */
export function formatTerminalPrStatus(
  item?: Pick<WorkItem, 'status' | 'pr_state' | 'acceptance_criteria'> | null,
): string | null {
  if (!item) return null;
  if (item.status === 'merged') return 'Merged';
  if (item.status === 'closed') return 'Closed';
  if (item.pr_state === 'merged') {
    const uncheckedAcs = (item.acceptance_criteria ?? []).filter((ac) => !ac.done).length;
    return uncheckedAcs > 0
      ? `PR merged · ${uncheckedAcs} AC${uncheckedAcs === 1 ? '' : 's'} remaining`
      : 'PR merged';
  }
  if (item.pr_state === 'closed') return 'PR closed';
  return null;
}

/**
 * Ensures a cached or fallback `ReviewSummary` never displays `"Ready to merge"`,
 * `"Gate passed"`, draft status, or merge blockers once the item or its PR is merged/closed.
 */
export function reconcileTerminalReviewSummary(
  item: Pick<WorkItem, 'status' | 'pr_state' | 'acceptance_criteria'> | null | undefined,
  summary: ReviewSummary | undefined,
): ReviewSummary | undefined {
  if (!item || !summary) return summary;
  const terminalStatus = formatTerminalPrStatus(item);
  if (!terminalStatus) return summary;
  return {
    ...summary,
    review_status: terminalStatus,
    review_bucket: 'ready',
    is_draft: false,
    merge_gate_passed: false,
    gate_blockers: [],
    next_actor: null,
  };
}

/** Label and semantic tone for the PR pill in the item header. */
export function prHeaderBadgeSpec(
  item?: Pick<WorkItem, 'status' | 'pr_number' | 'pr_state'> | null,
): { label: string; tone: 'success' | 'muted' | 'accent' } | null {
  if (!item?.pr_number) return null;
  const merged = isPrMerged(item);
  const closed = isPrClosed(item);
  if (merged) {
    return {
      label: item.status !== 'merged' ? `#${item.pr_number} · Merged` : `#${item.pr_number}`,
      tone: 'success',
    };
  }
  if (closed) {
    return {
      label: item.status !== 'closed' ? `#${item.pr_number} · Closed` : `#${item.pr_number}`,
      tone: 'muted',
    };
  }
  return { label: `#${item.pr_number}`, tone: 'accent' };
}

/** Whether the signed-in human may invoke PR actions (merge/close/draft/ready) on `item`. */
export function canActOnPrItem(
  item: Pick<WorkItem, 'pr_number' | 'status' | 'pr_state' | 'project_slug'> | null | undefined,
  caller: Pick<CallerInfo, 'role' | 'approves_in'> | null | undefined,
): boolean {
  return Boolean(
    item?.pr_number &&
      !isTerminalPr(item) &&
      (caller?.role === 'admin' || caller?.approves_in?.includes(item.project_slug)),
  );
}
