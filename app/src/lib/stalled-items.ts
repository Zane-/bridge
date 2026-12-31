import type { StalledItem, StallKind } from '../types/bridge';

export type StallKindTone = 'danger' | 'warning';
export type StallKindIcon = 'clock' | 'alert' | 'code-branch';

export interface StallKindMeta {
  kind: StallKind | 'unknown';
  label: string;
  tone: StallKindTone;
  icon: StallKindIcon;
  severityRank: number;
}

export interface StalledItemsMilestoneGroups {
  byMilestoneId: Record<string, StalledItem[]>;
  unscheduled: StalledItem[];
  countByMilestoneId: Record<string, number>;
}

export interface StalledItemsFilter {
  projectSlug?: string | null;
  milestoneId?: string | null;
  unscheduledOnly?: boolean;
  kinds?: readonly StallKind[];
  query?: string | null;
}

export const STALL_KIND_LABELS: Record<StallKind, string> = {
  expired_lease: 'Expired lease',
  quiet_in_progress: 'Quiet',
  approved_unmerged: 'Ready to merge',
  unaddressed_review_or_conflict: 'Needs fixes',
  awaiting_review: 'Awaiting review',
  stale_blocker_ref: 'Stale blocker',
};

const FALLBACK_STALL_META: StallKindMeta = {
  kind: 'unknown',
  label: 'Stalled',
  tone: 'warning',
  icon: 'alert',
  severityRank: 99,
};

export function formatStallKindMeta(kind: StallKind | string): StallKindMeta {
  switch (kind) {
    case 'expired_lease':
      return {
        kind: 'expired_lease',
        label: STALL_KIND_LABELS.expired_lease,
        tone: 'danger',
        icon: 'clock',
        severityRank: 0,
      };
    case 'unaddressed_review_or_conflict':
      return {
        kind: 'unaddressed_review_or_conflict',
        label: STALL_KIND_LABELS.unaddressed_review_or_conflict,
        tone: 'danger',
        icon: 'alert',
        severityRank: 1,
      };
    case 'approved_unmerged':
      return {
        kind: 'approved_unmerged',
        label: STALL_KIND_LABELS.approved_unmerged,
        tone: 'warning',
        icon: 'code-branch',
        severityRank: 2,
      };
    case 'awaiting_review':
      return {
        kind: 'awaiting_review',
        label: STALL_KIND_LABELS.awaiting_review,
        tone: 'warning',
        icon: 'code-branch',
        severityRank: 3,
      };
    case 'stale_blocker_ref':
      return {
        kind: 'stale_blocker_ref',
        label: STALL_KIND_LABELS.stale_blocker_ref,
        tone: 'warning',
        icon: 'alert',
        severityRank: 4,
      };
    case 'quiet_in_progress':
      return {
        kind: 'quiet_in_progress',
        label: STALL_KIND_LABELS.quiet_in_progress,
        tone: 'warning',
        icon: 'clock',
        severityRank: 5,
      };
    default:
      return FALLBACK_STALL_META;
  }
}

export function formatStallKindLabel(kind: StallKind | string): string {
  return formatStallKindMeta(kind).label;
}

export function formatStalledPanelHeading(count: number): string {
  const safeCount = Number.isFinite(count) && count > 0 ? Math.floor(count) : 0;
  return `Stalled items (${safeCount})`;
}

export function formatStalledBadgeLabel(count: number): string {
  const safeCount = Number.isFinite(count) && count > 0 ? Math.floor(count) : 0;
  return safeCount > 0 ? `${safeCount} stalled` : '';
}

export function formatStalledPrLabel(prNumber?: number | null): string | null {
  if (typeof prNumber !== 'number' || !Number.isInteger(prNumber) || prNumber <= 0) {
    return null;
  }
  return `#${prNumber}`;
}

function parseTimestampMs(iso?: string | null): number {
  if (!iso) return Number.POSITIVE_INFINITY;
  const ts = Date.parse(iso);
  return Number.isFinite(ts) ? ts : Number.POSITIVE_INFINITY;
}

export function sortStalledItems(items: readonly StalledItem[]): StalledItem[] {
  return [...items].sort((a, b) => {
    const rankDiff = formatStallKindMeta(a.kind).severityRank - formatStallKindMeta(b.kind).severityRank;
    if (rankDiff !== 0) return rankDiff;
    const tsDiff = parseTimestampMs(a.stale_since) - parseTimestampMs(b.stale_since);
    if (tsDiff !== 0) return tsDiff;
    return a.item_id.localeCompare(b.item_id);
  });
}

export function normalizeStalledItemsResponse(raw: unknown): StalledItem[] {
  if (!Array.isArray(raw)) return [];
  const valid: StalledItem[] = [];
  for (const entry of raw) {
    if (!entry || typeof entry !== 'object') continue;
    const rec = entry as Partial<StalledItem>;
    if (typeof rec.item_id !== 'string' || !rec.item_id.trim()) continue;
    if (typeof rec.title !== 'string') continue;
    const trimmedMilestoneId = typeof rec.milestone_id === 'string' ? rec.milestone_id.trim() : '';
    const trimmedOwnerId = typeof rec.owner_id === 'string' ? rec.owner_id.trim() : '';
    valid.push({
      item_id: rec.item_id.trim(),
      project_slug: typeof rec.project_slug === 'string' ? rec.project_slug.trim() : '',
      milestone_id: trimmedMilestoneId || null,
      title: rec.title,
      kind: rec.kind as StallKind,
      summary: typeof rec.summary === 'string' ? rec.summary : '',
      owner_id: trimmedOwnerId || null,
      pr_number: typeof rec.pr_number === 'number' && Number.isInteger(rec.pr_number) ? rec.pr_number : null,
      stale_since: typeof rec.stale_since === 'string' ? rec.stale_since : '',
      recommended_action: typeof rec.recommended_action === 'string' ? rec.recommended_action : '',
    });
  }
  return sortStalledItems(valid);
}

export function groupStalledItemsByMilestone(
  items: readonly StalledItem[],
): StalledItemsMilestoneGroups {
  const byMilestoneId: Record<string, StalledItem[]> = {};
  const countByMilestoneId: Record<string, number> = {};
  const unscheduled: StalledItem[] = [];

  for (const item of sortStalledItems(items)) {
    const milestoneId = item.milestone_id?.trim() ?? '';
    if (!milestoneId) {
      unscheduled.push(item);
      continue;
    }
    if (!byMilestoneId[milestoneId]) {
      byMilestoneId[milestoneId] = [];
    }
    byMilestoneId[milestoneId].push(item);
    countByMilestoneId[milestoneId] = (countByMilestoneId[milestoneId] ?? 0) + 1;
  }

  return { byMilestoneId, unscheduled, countByMilestoneId };
}

export function filterStalledItems(
  items: readonly StalledItem[],
  filter?: StalledItemsFilter,
): StalledItem[] {
  const projectSlug = filter?.projectSlug?.trim() ?? '';
  const milestoneId = filter?.milestoneId?.trim() ?? '';
  const unscheduledOnly = Boolean(filter?.unscheduledOnly);
  const kindSet = filter?.kinds && filter.kinds.length > 0 ? new Set(filter.kinds) : null;
  const query = filter?.query?.trim().toLowerCase() ?? '';

  return sortStalledItems(items).filter((item) => {
    if (projectSlug && item.project_slug !== projectSlug) {
      return false;
    }
    const itemMilestoneId = item.milestone_id?.trim() ?? '';
    if (unscheduledOnly && itemMilestoneId.length > 0) {
      return false;
    }
    if (milestoneId && itemMilestoneId !== milestoneId) {
      return false;
    }
    if (kindSet && !kindSet.has(item.kind)) {
      return false;
    }
    if (query) {
      const prLabel = formatStalledPrLabel(item.pr_number)?.toLowerCase() ?? '';
      const kindLabel = formatStallKindLabel(item.kind).toLowerCase();
      const haystacks = [
        item.title.toLowerCase(),
        item.summary.toLowerCase(),
        (item.owner_id ?? '').toLowerCase(),
        item.item_id.toLowerCase(),
        prLabel,
        kindLabel,
      ];
      if (!haystacks.some((h) => h.includes(query))) {
        return false;
      }
    }
    return true;
  });
}
