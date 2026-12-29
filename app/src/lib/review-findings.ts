import type { FindingState, FindingUpdate, ReviewRecord } from '@/types/bridge';

/** The hub rejects longer notes. */
export const MAX_FINDING_NOTE_CHARS = 2000;

type TrackedReview = Pick<ReviewRecord, 'findings' | 'finding_updates'>;

export function findingUpdate(review: TrackedReview, index: number): FindingUpdate | undefined {
  return review.finding_updates?.find((update) => update.index === index);
}

/** A finding nobody has updated is open. */
export function findingState(review: TrackedReview, index: number): FindingState {
  return findingUpdate(review, index)?.state ?? 'open';
}

export function countOpenFindings(reviews: readonly TrackedReview[]): number {
  let open = 0;
  for (const review of reviews) {
    open += review.findings.filter((_, index) => findingState(review, index) === 'open').length;
  }
  return open;
}

export function openFindingsLabel(count: number): string {
  return `${count} open ${count === 1 ? 'finding' : 'findings'}`;
}

function lastUpdateMs(review: TrackedReview): number {
  return Math.max(0, ...(review.finding_updates ?? []).map((u) => Date.parse(u.updated_at) || 0));
}

/**
 * Picks the copy of a review whose findings were updated last, so a cached copy can't undo a
 * change that was just saved. On a tie the second copy wins.
 */
export function newerReview<T extends TrackedReview>(first: T | undefined, second: T): T {
  return first && lastUpdateMs(first) > lastUpdateMs(second) ? first : second;
}
