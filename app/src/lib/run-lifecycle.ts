import type { DispatchRun, DispatchRunState, ForumThread, WorkItem } from '../types/bridge';

export const DEFAULT_MAX_TERMINAL_RUNS = 30;

export function isRunActiveState(state: DispatchRunState): boolean {
  return state === 'queued' || state === 'claimed' || state === 'running';
}

/**
 * Authoritatively reconciles the client's cached `DispatchRun[]` list against fresh
 * server snapshots (`authoritativeActive` = every currently active run for `projectSlug`,
 * `authoritativeRecent` = recent runs across all states for `projectSlug`).
 *
 * Key invariant: any previously cached active run (`queued | claimed | running`) for
 * `projectSlug` that is absent from `authoritativeActive` can NEVER stay stuck as
 * active. If present in `authoritativeRecent` it transitions immediately to its final
 * terminal state (`succeeded`, `failed`, `cancelled`, `timed_out`); otherwise it is
 * evicted from the active set.
 */
export function reconcileAuthoritativeRuns(
  existing: DispatchRun[],
  authoritativeActive: DispatchRun[],
  authoritativeRecent: DispatchRun[],
  projectSlug: string | null,
  maxTerminal: number = DEFAULT_MAX_TERMINAL_RUNS,
): DispatchRun[] {
  const activeById = new Map<string, DispatchRun>();
  const recentById = new Map<string, DispatchRun>();

  for (const r of authoritativeRecent) {
    recentById.set(r.id, r);
    if (isRunActiveState(r.state)) {
      activeById.set(r.id, r);
    }
  }
  for (const r of authoritativeActive) {
    recentById.set(r.id, r);
    if (isRunActiveState(r.state)) {
      activeById.set(r.id, r);
    }
  }

  const byId = new Map<string, DispatchRun>();

  for (const prev of existing) {
    const inScope = !projectSlug || prev.project_slug === projectSlug;
    if (!inScope) {
      byId.set(prev.id, prev);
      continue;
    }

    const authoritative = recentById.get(prev.id);
    if (authoritative) {
      byId.set(authoritative.id, authoritative);
      continue;
    }

    // Previously active in this project, absent from both authoritative active & recent lists:
    // drop it so finished/retired runs never linger as zombie "Running" cards.
    if (isRunActiveState(prev.state)) {
      continue;
    }

    byId.set(prev.id, prev);
  }

  for (const r of recentById.values()) {
    byId.set(r.id, r);
  }

  const all = Array.from(byId.values()).sort((a, b) =>
    b.started_at.localeCompare(a.started_at),
  );
  const active = all.filter((r) => isRunActiveState(r.state));
  const terminal = all.filter((r) => !isRunActiveState(r.state)).slice(0, maxTerminal);
  return [...active, ...terminal];
}

/**
 * Resolves a run's `scope_key` into a human-friendly title using loaded threads & items.
 */
export function resolveRunScopeLabel(
  scopeKey: string,
  threads: ReadonlyArray<Pick<ForumThread, 'id' | 'title'>> = [],
  items: ReadonlyArray<Pick<WorkItem, 'id' | 'pr_number' | 'title'>> = [],
): string {
  if (scopeKey.startsWith('thread:')) {
    const tid = scopeKey.slice('thread:'.length);
    const thread = threads.find((t) => t.id === tid);
    if (thread?.title?.trim()) return thread.title.trim();
    return `Thread ${tid.slice(0, 8)}`;
  }
  if (scopeKey.startsWith('pr:')) {
    const rawNum = scopeKey.slice('pr:'.length);
    const prNum = Number(rawNum);
    const item = Number.isFinite(prNum) ? items.find((i) => i.pr_number === prNum) : undefined;
    if (item?.title?.trim()) return `PR #${rawNum} · ${item.title.trim()}`;
    return `PR #${rawNum}`;
  }
  if (scopeKey.startsWith('item:')) {
    const iid = scopeKey.slice('item:'.length);
    const item = items.find((i) => i.id === iid);
    if (item) {
      return item.pr_number ? `PR #${item.pr_number} · ${item.title}` : item.title;
    }
    return `Item ${iid.slice(0, 8)}`;
  }
  if (scopeKey.startsWith('channel:')) {
    return `#${scopeKey.slice('channel:'.length)}`;
  }
  return scopeKey;
}

export interface RunOutcomeCounts {
  succeeded: number;
  failed: number;
  cancelled: number;
  timedOut: number;
}

export function summarizeRecentRunOutcomes(runs: ReadonlyArray<DispatchRun>): RunOutcomeCounts {
  const counts: RunOutcomeCounts = {
    succeeded: 0,
    failed: 0,
    cancelled: 0,
    timedOut: 0,
  };
  for (const r of runs) {
    if (r.state === 'succeeded') counts.succeeded += 1;
    else if (r.state === 'failed') counts.failed += 1;
    else if (r.state === 'cancelled') counts.cancelled += 1;
    else if (r.state === 'timed_out') counts.timedOut += 1;
  }
  return counts;
}

/**
 * Returns true if a terminal run finished within `windowMs` of `nowMs`, used to keep
 * just-finished runs briefly visible in the live lifecycle section so transitions are
 * clear instead of abruptly vanishing.
 */
export function isRecentlyCompletedRun(
  run: DispatchRun,
  nowMs: number,
  windowMs: number = 3 * 60 * 1000,
): boolean {
  if (isRunActiveState(run.state)) return false;
  const iso = run.finished_at || run.started_at;
  const ts = Date.parse(iso);
  if (!Number.isFinite(ts)) return false;
  const age = nowMs - ts;
  return age >= -5_000 && age <= windowMs;
}
