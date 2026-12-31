import type {
  ApprovalRequest,
  ApprovalState,
  SessionRoute,
  WorkItem,
} from '../types/bridge';

export type NeedsYouStatusFilter =
  | 'pending'
  | 'resolved'
  | 'approved_decided'
  | 'denied_cancelled'
  | 'expired'
  | 'all';

export type NeedsYouKindFilter = 'all' | 'decision' | 'approval' | 'other';

export type NeedsYouFilterTone = 'neutral' | 'accent' | 'success' | 'warning' | 'danger';

export type NeedsYouFilterIcon =
  | 'alert'
  | 'clock'
  | 'check-circle'
  | 'x-circle'
  | 'layers'
  | 'sparkles'
  | 'shield'
  | 'info';

export interface NeedsYouFilterOptionMeta<T extends string> {
  id: T;
  label: string;
  icon: NeedsYouFilterIcon;
  tone: NeedsYouFilterTone;
}

export const DEFAULT_NEEDS_YOU_STATUS: NeedsYouStatusFilter = 'pending';
export const DEFAULT_NEEDS_YOU_KIND: NeedsYouKindFilter = 'all';
export const NEEDS_YOU_HISTORY_LIMIT = 50;

export const NEEDS_YOU_STATUS_OPTIONS: readonly NeedsYouFilterOptionMeta<NeedsYouStatusFilter>[] = [
  { id: 'pending', label: 'Pending', icon: 'alert', tone: 'warning' },
  { id: 'resolved', label: 'Recent Decisions', icon: 'clock', tone: 'accent' },
  { id: 'approved_decided', label: 'Approved / Decided', icon: 'check-circle', tone: 'success' },
  { id: 'denied_cancelled', label: 'Denied / Cancelled', icon: 'x-circle', tone: 'danger' },
  { id: 'expired', label: 'Expired', icon: 'clock', tone: 'warning' },
  { id: 'all', label: 'All', icon: 'layers', tone: 'neutral' },
];

export const NEEDS_YOU_KIND_OPTIONS: readonly NeedsYouFilterOptionMeta<NeedsYouKindFilter>[] = [
  { id: 'all', label: 'All types', icon: 'layers', tone: 'neutral' },
  { id: 'decision', label: 'Decisions', icon: 'sparkles', tone: 'accent' },
  { id: 'approval', label: 'Approvals', icon: 'shield', tone: 'warning' },
  { id: 'other', label: 'Blocked & Other', icon: 'alert', tone: 'danger' },
];

export interface ResolvedApprovalOutcome {
  badgeLabel: string;
  badgeTone: NeedsYouFilterTone;
  badgeIcon: 'check-circle' | 'x-circle' | 'clock' | 'info';
  summaryLine: string;
  chosenOptions: string[];
  customAnswer: string | null;
  note: string | null;
  timestampIso: string;
  isAutoClosed: boolean;
}

export interface FilterNeedsYouInput {
  projectSlug?: string | null;
  status: NeedsYouStatusFilter;
  kind: NeedsYouKindFilter;
  pendingApprovals: readonly ApprovalRequest[];
  historyApprovals: readonly ApprovalRequest[];
  storeApprovals?: readonly ApprovalRequest[];
  needsYouItems: readonly WorkItem[];
  needsInputRoutes: readonly SessionRoute[];
}

export interface FilteredNeedsYouResult {
  /** Strictly pending items needing attention — NEVER inflated by resolved history or active filters. */
  pendingBadgeCount: number;
  pendingApprovals: ApprovalRequest[];
  resolvedApprovals: ApprovalRequest[];
  needsYouItems: WorkItem[];
  needsInputRoutes: SessionRoute[];
  visibleCount: number;
  statusCounts: Record<NeedsYouStatusFilter, number>;
  kindCounts: Record<NeedsYouKindFilter, number>;
}

/**
 * Normalizes an approval state string into a canonical `ApprovalState`.
 * Defensively accepts `'denied'` as an alias for `'rejected'` and `'canceled'` for `'cancelled'`.
 */
export function normalizeApprovalState(state?: string | null): ApprovalState | 'unknown' {
  const s = (state ?? '').trim().toLowerCase();
  switch (s) {
    case 'pending':
      return 'pending';
    case 'approved':
      return 'approved';
    case 'rejected':
    case 'denied':
      return 'rejected';
    case 'decided':
      return 'decided';
    case 'cancelled':
    case 'canceled':
      return 'cancelled';
    case 'expired':
      return 'expired';
    default:
      return 'unknown';
  }
}

export function isApprovalPending(approval: Pick<ApprovalRequest, 'state'>): boolean {
  return normalizeApprovalState(approval.state) === 'pending';
}

export function isApprovalResolved(approval: Pick<ApprovalRequest, 'state'>): boolean {
  const state = normalizeApprovalState(approval.state);
  return (
    state === 'approved' ||
    state === 'rejected' ||
    state === 'decided' ||
    state === 'cancelled' ||
    state === 'expired'
  );
}

/** Whether the status filter displays non-pending historical approvals and requires fetching history. */
export function needsYouStatusIncludesResolved(status: NeedsYouStatusFilter): boolean {
  return status !== 'pending';
}

/** Whether the status filter displays pending approvals, blocked work items, and paused routes. */
export function needsYouStatusIncludesPending(status: NeedsYouStatusFilter): boolean {
  return status === 'pending' || status === 'all';
}

export function isNeedsYouFilterActive(
  status: NeedsYouStatusFilter,
  kind: NeedsYouKindFilter,
): boolean {
  return status !== DEFAULT_NEEDS_YOU_STATUS || kind !== DEFAULT_NEEDS_YOU_KIND;
}

export function classifyApprovalCardKind(
  approval: Pick<ApprovalRequest, 'kind'>,
): Exclude<NeedsYouKindFilter, 'all'> {
  const raw = (approval.kind ?? 'approval').trim().toLowerCase();
  if (raw === 'decision') return 'decision';
  if (raw === 'approval' || raw === '') return 'approval';
  return 'other';
}

export function approvalMatchesStatusFilter(
  approval: Pick<ApprovalRequest, 'state'>,
  status: NeedsYouStatusFilter,
): boolean {
  const state = normalizeApprovalState(approval.state);
  switch (status) {
    case 'pending':
      return state === 'pending';
    case 'resolved':
      return isApprovalResolved({ state: approval.state });
    case 'approved_decided':
      return state === 'approved' || state === 'decided';
    case 'denied_cancelled':
      return state === 'rejected' || state === 'cancelled';
    case 'expired':
      return state === 'expired';
    case 'all':
      return state === 'pending' || isApprovalResolved({ state: approval.state });
  }
}

export function approvalMatchesKindFilter(
  approval: Pick<ApprovalRequest, 'kind'>,
  kind: NeedsYouKindFilter,
): boolean {
  if (kind === 'all') return true;
  return classifyApprovalCardKind(approval) === kind;
}

/** Non-approval pending items (blocked items, paused sessions) appear only when Status includes Pending. */
export function otherPendingMatchesFilters(
  status: NeedsYouStatusFilter,
  kind: NeedsYouKindFilter,
): boolean {
  return needsYouStatusIncludesPending(status) && (kind === 'all' || kind === 'other');
}

/** Timestamp shown on an approval card: created_at while pending, decided_at || updated_at || created_at once resolved. */
export function getApprovalDisplayTimestamp(
  approval: Pick<ApprovalRequest, 'state' | 'decided_at' | 'updated_at' | 'created_at'>,
): string {
  if (isApprovalPending(approval)) {
    return approval.created_at;
  }
  return approval.decided_at || approval.updated_at || approval.created_at;
}

/** Effective timestamp used for sorting resolved approval cards newest-first. */
export function getApprovalSortTimestamp(
  approval: Pick<ApprovalRequest, 'decided_at' | 'updated_at' | 'created_at'>,
): string {
  return approval.decided_at || approval.updated_at || approval.created_at;
}

function parseIsoMs(iso?: string | null): number {
  if (!iso) return 0;
  const ts = Date.parse(iso);
  return Number.isFinite(ts) ? ts : 0;
}

export function compareApprovalsNewestFirst(
  a: Pick<ApprovalRequest, 'id' | 'decided_at' | 'updated_at' | 'created_at'>,
  b: Pick<ApprovalRequest, 'id' | 'decided_at' | 'updated_at' | 'created_at'>,
): number {
  const aMs = parseIsoMs(getApprovalSortTimestamp(a));
  const bMs = parseIsoMs(getApprovalSortTimestamp(b));
  if (aMs !== bMs) return bMs - aMs;
  const aCreated = parseIsoMs(a.created_at);
  const bCreated = parseIsoMs(b.created_at);
  if (aCreated !== bCreated) return bCreated - aCreated;
  return b.id.localeCompare(a.id);
}

export function matchesProjectScope(
  itemProjectSlug?: string | null,
  activeProjectSlug?: string | null,
): boolean {
  const active = activeProjectSlug?.trim() ?? '';
  if (!active) return true;
  return (itemProjectSlug?.trim() ?? '') === active;
}

function pickFresherApproval(
  existing: ApprovalRequest,
  candidate: ApprovalRequest,
): ApprovalRequest {
  const existingUpdated = parseIsoMs(
    existing.updated_at || existing.decided_at || existing.created_at,
  );
  const candidateUpdated = parseIsoMs(
    candidate.updated_at || candidate.decided_at || candidate.created_at,
  );
  if (candidateUpdated !== existingUpdated) {
    return candidateUpdated > existingUpdated ? candidate : existing;
  }
  const existingPending = isApprovalPending(existing);
  const candidatePending = isApprovalPending(candidate);
  if (existingPending !== candidatePending) {
    return candidatePending ? existing : candidate;
  }
  return existing;
}

/**
 * Merges server-fetched approval history with live store approvals, strictly scoped to
 * `projectSlug`. Returns an empty list if `projectSlug` is blank so history is never unscoped.
 */
export function mergeProjectApprovals(
  fetchedHistory: readonly ApprovalRequest[],
  storeApprovals: readonly ApprovalRequest[],
  projectSlug?: string | null,
): ApprovalRequest[] {
  const slug = projectSlug?.trim() ?? '';
  if (!slug) return [];

  const byId = new Map<string, ApprovalRequest>();
  for (const apr of fetchedHistory) {
    if (apr.project_slug !== slug) continue;
    const prev = byId.get(apr.id);
    byId.set(apr.id, prev ? pickFresherApproval(prev, apr) : apr);
  }
  for (const apr of storeApprovals) {
    if (apr.project_slug !== slug) continue;
    const prev = byId.get(apr.id);
    byId.set(apr.id, prev ? pickFresherApproval(prev, apr) : apr);
  }
  return Array.from(byId.values());
}

/**
 * Stable fingerprint of approvals belonging to `projectSlug` so Needs You refreshes its
 * historical view whenever an approval is created, decided, cancelled, or updated in the store.
 */
export function buildProjectApprovalsFingerprint(
  approvals: readonly ApprovalRequest[],
  projectSlug?: string | null,
): string {
  const slug = projectSlug?.trim() ?? '';
  if (!slug) return '';
  return approvals
    .filter((a) => a.project_slug === slug)
    .map((a) => `${a.id}:${a.state}:${a.updated_at}:${a.decided_at ?? ''}`)
    .sort()
    .join('|');
}

/**
 * Computes the strictly-pending Needs You badge count for a project.
 * Resolved/historical approvals NEVER contribute to this count.
 */
export function countPendingNeedsYouBadge(input: {
  projectSlug?: string | null;
  pendingApprovals: readonly ApprovalRequest[];
  needsYouItems: readonly WorkItem[];
  needsInputRoutes: readonly SessionRoute[];
}): number {
  const slug = input.projectSlug?.trim() || null;
  const pendingCount = input.pendingApprovals.filter(
    (a) => isApprovalPending(a) && matchesProjectScope(a.project_slug, slug),
  ).length;
  const itemsCount = input.needsYouItems.filter((item) =>
    matchesProjectScope(item.project_slug, slug),
  ).length;
  const routesCount = input.needsInputRoutes.filter(
    (r) => r.state === 'needs_input' && matchesProjectScope(r.project_slug, slug),
  ).length;
  return pendingCount + itemsCount + routesCount;
}

/**
 * Filters and sorts Needs You items across Status × Kind while strictly preserving project
 * isolation and pending-only badge counts.
 */
export function filterNeedsYouView({
  projectSlug,
  status,
  kind,
  pendingApprovals,
  historyApprovals,
  storeApprovals = [],
  needsYouItems,
  needsInputRoutes,
}: FilterNeedsYouInput): FilteredNeedsYouResult {
  const slug = projectSlug?.trim() || null;

  const scopedPendingMap = new Map<string, ApprovalRequest>();
  for (const apr of pendingApprovals) {
    if (!isApprovalPending(apr) || !matchesProjectScope(apr.project_slug, slug)) continue;
    scopedPendingMap.set(apr.id, apr);
  }
  const scopedPendingApprovals = Array.from(scopedPendingMap.values());
  const scopedNeedsYouItems = needsYouItems.filter((item) =>
    matchesProjectScope(item.project_slug, slug),
  );
  const scopedNeedsInputRoutes = needsInputRoutes.filter(
    (r) => r.state === 'needs_input' && matchesProjectScope(r.project_slug, slug),
  );

  const pendingBadgeCount =
    scopedPendingApprovals.length + scopedNeedsYouItems.length + scopedNeedsInputRoutes.length;

  const mergedProjectHistory = slug
    ? mergeProjectApprovals(historyApprovals, storeApprovals, slug)
    : [];

  const pendingIds = new Set(scopedPendingApprovals.map((a) => a.id));
  const allResolvedApprovals = mergedProjectHistory
    .filter((a) => isApprovalResolved(a) && !pendingIds.has(a.id))
    .sort(compareApprovalsNewestFirst);

  const countFor = (st: NeedsYouStatusFilter, k: NeedsYouKindFilter): number => {
    let total = 0;
    if (needsYouStatusIncludesPending(st)) {
      for (const a of scopedPendingApprovals) {
        if (approvalMatchesKindFilter(a, k)) total += 1;
      }
    }
    if (needsYouStatusIncludesResolved(st)) {
      for (const a of allResolvedApprovals) {
        if (approvalMatchesStatusFilter(a, st) && approvalMatchesKindFilter(a, k)) {
          total += 1;
        }
      }
    }
    if (otherPendingMatchesFilters(st, k)) {
      total += scopedNeedsYouItems.length + scopedNeedsInputRoutes.length;
    }
    return total;
  };

  const statusCounts: Record<NeedsYouStatusFilter, number> = {
    pending: countFor('pending', kind),
    resolved: countFor('resolved', kind),
    approved_decided: countFor('approved_decided', kind),
    denied_cancelled: countFor('denied_cancelled', kind),
    expired: countFor('expired', kind),
    all: countFor('all', kind),
  };

  const kindCounts: Record<NeedsYouKindFilter, number> = {
    all: countFor(status, 'all'),
    decision: countFor(status, 'decision'),
    approval: countFor(status, 'approval'),
    other: countFor(status, 'other'),
  };

  const filteredPendingApprovals = needsYouStatusIncludesPending(status)
    ? scopedPendingApprovals.filter((a) => approvalMatchesKindFilter(a, kind))
    : [];

  const filteredResolvedApprovals = needsYouStatusIncludesResolved(status)
    ? allResolvedApprovals.filter(
        (a) => approvalMatchesStatusFilter(a, status) && approvalMatchesKindFilter(a, kind),
      )
    : [];

  const includeOtherPending = otherPendingMatchesFilters(status, kind);
  const filteredNeedsYouItems = includeOtherPending ? scopedNeedsYouItems : [];
  const filteredNeedsInputRoutes = includeOtherPending ? scopedNeedsInputRoutes : [];

  const visibleCount =
    filteredPendingApprovals.length +
    filteredResolvedApprovals.length +
    filteredNeedsYouItems.length +
    filteredNeedsInputRoutes.length;

  return {
    pendingBadgeCount,
    pendingApprovals: filteredPendingApprovals,
    resolvedApprovals: filteredResolvedApprovals,
    needsYouItems: filteredNeedsYouItems,
    needsInputRoutes: filteredNeedsInputRoutes,
    visibleCount,
    statusCounts,
    kindCounts,
  };
}

function formatCompactRelativeTime(iso?: string | null, nowMs = Date.now()): string {
  if (!iso) return '';
  const ts = Date.parse(iso);
  if (!Number.isFinite(ts)) return iso;
  const diffSecs = Math.round((nowMs - ts) / 1000);
  if (Math.abs(diffSecs) < 10) return 'just now';
  if (diffSecs < 0) {
    const abs = Math.abs(diffSecs);
    if (abs < 60) return `in ${abs}s`;
    if (abs < 3600) return `in ${Math.floor(abs / 60)}m`;
    return `in ${Math.floor(abs / 3600)}h`;
  }
  if (diffSecs < 60) return `${diffSecs}s ago`;
  if (diffSecs < 3600) return `${Math.floor(diffSecs / 60)}m ago`;
  if (diffSecs < 86400) return `${Math.floor(diffSecs / 3600)}h ago`;
  if (diffSecs < 86400 * 30) return `${Math.floor(diffSecs / 86400)}d ago`;
  return iso.slice(0, 10);
}

function isRedundantApprovalLabel(decision: string, kind: 'approved' | 'denied'): boolean {
  const lower = decision.trim().toLowerCase();
  if (kind === 'approved') {
    return lower === 'approve' || lower === 'approved';
  }
  return lower === 'reject' || lower === 'rejected' || lower === 'deny' || lower === 'denied';
}

function joinParts(parts: readonly (string | null | undefined)[]): string {
  return parts
    .map((p) => (p ?? '').trim())
    .filter((p) => p.length > 0)
    .join(' · ');
}

/**
 * Formats a resolved approval/decision card's badge metadata and prominent read-only outcome
 * summary. Returns `null` for pending cards.
 */
export function formatResolvedApprovalOutcome(
  approval: ApprovalRequest,
  opts?: { nowMs?: number; relativeTime?: string | null },
): ResolvedApprovalOutcome | null {
  const state = normalizeApprovalState(approval.state);
  if (state === 'pending' || state === 'unknown') {
    return null;
  }

  const isDecision = classifyApprovalCardKind(approval) === 'decision';
  const timestampIso = getApprovalDisplayTimestamp(approval);
  const relTime =
    opts?.relativeTime !== undefined
      ? (opts.relativeTime ?? '').trim()
      : formatCompactRelativeTime(timestampIso, opts?.nowMs);
  const decidedBy = approval.decided_by?.trim() || null;
  const bySegment = decidedBy ? `by ${decidedBy}` : null;
  const noteRaw = approval.decision_note?.trim() || null;
  const customRaw = approval.decision_text?.trim() || null;
  const decisionRaw = approval.decision?.trim() || null;
  const chosenOptions = (approval.selected_options ?? [])
    .map((o) => o.trim())
    .filter((o) => o.length > 0);

  switch (state) {
    case 'decided': {
      const primaryChoice =
        chosenOptions.length > 0
          ? chosenOptions.join(', ')
          : customRaw || decisionRaw;
      const customAnswer =
        customRaw && chosenOptions.length > 0 && !chosenOptions.includes(customRaw)
          ? customRaw
          : null;
      const head = primaryChoice ? `Decided: ${primaryChoice}` : 'Decided';
      return {
        badgeLabel: 'Decided',
        // Legacy non-decision neutral cards never display green/check so they cannot be mistaken
        // for approvals.
        badgeTone: isDecision ? 'accent' : 'neutral',
        badgeIcon: isDecision ? 'check-circle' : 'info',
        summaryLine: joinParts([head, bySegment, relTime]),
        chosenOptions,
        customAnswer,
        note: noteRaw,
        timestampIso,
        isAutoClosed: false,
      };
    }

    case 'approved': {
      const informativeChoice =
        decisionRaw && !isRedundantApprovalLabel(decisionRaw, 'approved')
          ? decisionRaw
          : null;
      const head = informativeChoice ? `Approved: ${informativeChoice}` : 'Approved';
      return {
        badgeLabel: 'Approved',
        badgeTone: 'success',
        badgeIcon: 'check-circle',
        summaryLine: joinParts([head, bySegment, relTime]),
        chosenOptions,
        customAnswer: customRaw,
        note: noteRaw,
        timestampIso,
        isAutoClosed: false,
      };
    }

    case 'rejected': {
      const informativeChoice =
        decisionRaw && !isRedundantApprovalLabel(decisionRaw, 'denied')
          ? decisionRaw
          : null;
      const head = informativeChoice ? `Denied: ${informativeChoice}` : 'Denied';
      return {
        badgeLabel: 'Denied',
        badgeTone: 'danger',
        badgeIcon: 'x-circle',
        summaryLine: joinParts([head, bySegment, relTime]),
        chosenOptions,
        customAnswer: customRaw,
        note: noteRaw,
        timestampIso,
        isAutoClosed: false,
      };
    }

    case 'cancelled': {
      const isAutoClosed = Boolean(
        noteRaw &&
          (/^auto-closed\b/i.test(noteRaw) ||
            (decidedBy !== null && decidedBy.toLowerCase() === 'bridge')),
      );
      if (isAutoClosed && noteRaw) {
        const cleanNote = noteRaw.replace(/\.+$/, '');
        const head = /^auto-closed\b/i.test(cleanNote) ? cleanNote : `Auto-closed: ${cleanNote}`;
        return {
          badgeLabel: 'Cancelled',
          badgeTone: 'neutral',
          badgeIcon: 'x-circle',
          summaryLine: joinParts([head, relTime]),
          chosenOptions: [],
          customAnswer: null,
          note: null,
          timestampIso,
          isAutoClosed: true,
        };
      }
      return {
        badgeLabel: 'Cancelled',
        badgeTone: 'neutral',
        badgeIcon: 'x-circle',
        summaryLine: joinParts(['Cancelled', bySegment, relTime]),
        chosenOptions: [],
        customAnswer: null,
        note: noteRaw,
        timestampIso,
        isAutoClosed: false,
      };
    }

    case 'expired': {
      return {
        badgeLabel: 'Expired',
        badgeTone: 'warning',
        badgeIcon: 'clock',
        summaryLine: joinParts(['Expired without a decision', relTime]),
        chosenOptions: [],
        customAnswer: null,
        note: noteRaw,
        timestampIso,
        isAutoClosed: false,
      };
    }
  }
}

export function emptyNeedsYouFilterMessage(
  status: NeedsYouStatusFilter,
  kind: NeedsYouKindFilter,
): { title: string; subtitle: string } {
  if (kind === 'other' && !needsYouStatusIncludesPending(status)) {
    return {
      title: 'No history for Blocked & Other',
      subtitle: 'Blocked work items and paused sessions only appear under Pending or All.',
    };
  }
  switch (status) {
    case 'resolved':
      if (kind === 'decision') {
        return {
          title: 'No recent decisions',
          subtitle: 'Answered decision cards for this project will appear here.',
        };
      }
      if (kind === 'approval') {
        return {
          title: 'No recent approvals',
          subtitle: 'Completed approval requests for this project will appear here.',
        };
      }
      return {
        title: 'No recent decisions yet',
        subtitle: 'Decided, approved, denied, cancelled, and expired cards will appear here.',
      };
    case 'approved_decided':
      return {
        title: 'No approved or decided cards',
        subtitle: 'Approved requests and answered decisions for this project appear here.',
      };
    case 'denied_cancelled':
      return {
        title: 'No denied or cancelled cards',
        subtitle: 'Denied requests, manual cancellations, and auto-closed cards appear here.',
      };
    case 'expired':
      return {
        title: 'No expired cards',
        subtitle: 'Requests that timed out without a decision appear here.',
      };
    case 'all':
      if (kind === 'decision') {
        return {
          title: 'No decision cards',
          subtitle: 'Pending and recent decision cards for this project appear here.',
        };
      }
      if (kind === 'approval') {
        return {
          title: 'No approval cards',
          subtitle: 'Pending and recent approval requests for this project appear here.',
        };
      }
      if (kind === 'other') {
        return {
          title: 'No blocked items or paused sessions',
          subtitle: 'Work items waiting on you and sessions needing input appear here.',
        };
      }
      return {
        title: 'Nothing in Needs You yet',
        subtitle: 'Pending requests and recent decisions for this project appear here.',
      };
    case 'pending':
    default:
      if (kind === 'decision') {
        return {
          title: 'No pending decisions',
          subtitle: 'No decision cards are waiting on you right now.',
        };
      }
      if (kind === 'approval') {
        return {
          title: 'No pending approvals',
          subtitle: 'No approval requests are waiting on you right now.',
        };
      }
      return {
        title: 'No blocked items or paused sessions',
        subtitle: 'No blocked work items or sessions need your input right now.',
      };
  }
}
