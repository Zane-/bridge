import { countOpenDependencyBlockers, itemNeedsOperator } from '@/lib/format';
import { formatTerminalPrStatus, isTerminalPr } from '@/lib/pr-lifecycle';
import type {
  ApprovalRequest,
  CallerInfo,
  ItemStatus,
  ProjectDispatchSettings,
  ReviewBucket,
  ReviewSummary,
  SessionRoute,
  WorkItem,
} from '@/types/bridge';

/** User-facing name of the `needs_owner` wire bucket. */
export const NEEDS_OWNER_LABEL = 'Needs owner';

type StatusById = ReadonlyMap<string, ItemStatus>;

/** Client-side stand-in until the server's review summary for `item` arrives. */
export function fallbackReviewSummary(item: WorkItem, statusById: StatusById): ReviewSummary {
  const terminalStatus = formatTerminalPrStatus(item);
  if (terminalStatus) {
    return {
      review_status: terminalStatus,
      review_bucket: 'ready',
      review_marks: {
        gemini: { state: 'waiting', label: 'Waiting', stale: false },
        claude: { state: 'waiting', label: 'Waiting', stale: false },
        checks: { state: 'none', label: 'No checks', stale: false },
      },
      head_sha: item.head_sha ?? null,
      is_draft: false,
      merge_gate_passed: false,
      gate_blockers: [],
      next_actor: null,
      last_reviewed_sha: null,
    };
  }
  const isDraft = item.kind === 'pr' && item.status === 'in_progress';
  const hasOpenDep =
    item.status === 'blocked' && countOpenDependencyBlockers(item, statusById) > 0;
  const status =
    item.status === 'blocked'
      ? hasOpenDep
        ? 'Waiting on dependencies'
        : NEEDS_OWNER_LABEL
      : item.status === 'changes_requested'
        ? 'Changes requested'
        : isDraft
          ? 'Draft PR'
          : 'Waiting for reviewer';
  const bucket: ReviewBucket =
    item.status === 'blocked'
      ? hasOpenDep
        ? 'running'
        : 'needs_owner'
      : item.status === 'changes_requested'
        ? 'needs_author'
        : isDraft
          ? 'running'
          : 'needs_reviewer';
  return {
    review_status: status,
    review_bucket: bucket,
    review_marks: {
      gemini: { state: 'waiting', label: 'Waiting', stale: false },
      claude: { state: 'waiting', label: 'Waiting', stale: false },
      checks: { state: 'none', label: 'No checks', stale: false },
    },
    head_sha: item.head_sha ?? null,
    is_draft: isDraft,
    merge_gate_passed: false,
    gate_blockers: ['Waiting for server review gate summary'],
    next_actor: null,
    last_reviewed_sha: null,
  };
}

export function isDraftReviewItem(item: WorkItem, summary: ReviewSummary): boolean {
  if (isTerminalPr(item)) return false;
  return Boolean(
    item.is_draft ||
      summary.is_draft ||
      (item.kind === 'pr' && item.status === 'in_progress'),
  );
}

/**
 * Reviews only surfaces items that are actively in review — never unstarted backlog/ready,
 * already-merged/closed PRs (including tasks kept open for remaining acceptance criteria),
 * or non-PR in-progress tasks (which belong on the Work tab). Draft/WIP PRs are hidden from
 * the default "Ready" view and shown only when the user opts into "+ Drafts".
 */
export function isItemInReviewView(
  item: WorkItem,
  summary: ReviewSummary,
  includeDrafts: boolean,
): boolean {
  if (
    item.archived_at ||
    isTerminalPr(item) ||
    item.status === 'backlog' ||
    item.status === 'ready'
  ) {
    return false;
  }
  const draft = isDraftReviewItem(item, summary);
  if (draft) {
    return includeDrafts;
  }
  if (
    item.status === 'in_review' ||
    item.status === 'changes_requested' ||
    item.status === 'approved'
  ) {
    return true;
  }
  return item.status === 'blocked' && (item.kind === 'pr' || item.pr_number != null);
}

/** The full head SHA a Reviews row stands for: what it shows (shortened) and what it copies. */
export function reviewHeadSha(item: WorkItem, summary: ReviewSummary): string {
  return (summary.head_sha ?? item.head_sha ?? '').trim();
}

function sameId(a?: string | null, b?: string | null): boolean {
  return Boolean(a && b) && a!.trim().toLowerCase() === b!.trim().toLowerCase();
}

export interface NeedsYouInput {
  caller: CallerInfo | null;
  /** Active project; every Needs You count is strictly scoped to this project. */
  projectSlug?: string | null;
  items: readonly WorkItem[];
  reviewSummaries: Readonly<Record<string, ReviewSummary>>;
  pendingApprovals: readonly ApprovalRequest[];
  sessionRoutes: readonly SessionRoute[];
  projectDispatchSettings: readonly ProjectDispatchSettings[];
  /** A hub-wide pause suspends auto-merge, so ready PRs wait for the owner again. */
  dispatchPaused: boolean;
}

/**
 * How many entries on the Activity and Reviews tabs wait on the signed-in viewer.
 *
 * Activity: approval cards they may decide, stopped agent sessions they may resume and, for the
 * hub owner, blocked items. For the owner this equals the count on Activity's "Needs You" tab.
 *
 * Reviews (default view, so drafts are left out): their own PRs that need changes and, for the
 * hub owner, PRs that need an owner decision or are ready to merge. Ready PRs are not counted
 * while the project has auto-merge on and dispatch is running; goal or delegated PRs that still need
 * a card there show up under Activity once the card is raised. PRs waiting for an agent's review or for checks never count.
 */
export function countNeedsYou({
  caller,
  projectSlug,
  items,
  reviewSummaries,
  pendingApprovals,
  sessionRoutes,
  projectDispatchSettings,
  dispatchPaused,
}: NeedsYouInput): { activity: number; reviews: number } {
  if (!caller) return { activity: 0, reviews: 0 };
  const isOwner = caller.role === 'admin';
  const statusById: StatusById = new Map(items.map((item) => [item.id, item.status]));

  // Same rule as ApprovalCard: decision cards stay with the hub owner, strictly in the active project.
  const approvals = pendingApprovals.filter(
    (a) =>
      a.state === 'pending' &&
      (!projectSlug || a.project_slug === projectSlug) &&
      (isOwner ||
        (a.kind !== 'decision' && Boolean(caller.approves_in?.includes(a.project_slug)))),
  ).length;
  const routes = sessionRoutes.filter(
    (r) =>
      r.state === 'needs_input' &&
      (!projectSlug || r.project_slug === projectSlug) &&
      (isOwner || sameId(r.agent_id, caller.agent_id)),
  ).length;

  let blocked = 0;
  let reviews = 0;
  for (const item of items) {
    if (projectSlug && item.project_slug !== projectSlug) continue;
    if (isOwner && itemNeedsOperator(item, reviewSummaries[item.id], statusById)) blocked += 1;
    const summary = reviewSummaries[item.id] ?? fallbackReviewSummary(item, statusById);
    if (!isItemInReviewView(item, summary, false)) continue;
    switch (summary.review_bucket) {
      case 'needs_owner':
        if (isOwner) reviews += 1;
        break;
      case 'needs_author':
        if (sameId(item.author_id, caller.agent_id)) reviews += 1;
        break;
      case 'ready': {
        if (!summary.merge_gate_passed) break;
        const autoMerges =
          !dispatchPaused &&
          projectDispatchSettings.some(
            (s) => s.project_slug === item.project_slug && s.auto_merge === true,
          );
        if (isOwner && !autoMerges) reviews += 1;
        break;
      }
    }
  }
  return { activity: approvals + routes + blocked, reviews };
}

export * from '@/lib/needs-you-filters';
