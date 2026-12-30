import type {
  AgentPresence,
  DispatchRun,
  DispatchRunState,
  ForumThread,
  ProjectMemberProfile,
  SubagentStatus,
  SubagentTask,
  WorkItem,
} from '../types/bridge';

export const DEFAULT_MAX_TERMINAL_RUNS = 30;
export const DEFAULT_MAX_TERMINAL_SUBAGENTS = 60;

export function isRunActiveState(state: DispatchRunState): boolean {
  return state === 'queued' || state === 'claimed' || state === 'running';
}

export function isSubagentActiveStatus(status: SubagentStatus): boolean {
  return status === 'queued' || status === 'running';
}

export function sortSubagents(list: ReadonlyArray<SubagentTask>): SubagentTask[] {
  return [...list].sort((a, b) => {
    const aActive = isSubagentActiveStatus(a.status) ? 0 : 1;
    const bActive = isSubagentActiveStatus(b.status) ? 0 : 1;
    if (aActive !== bActive) return aActive - bActive;
    const createdCmp = b.created_at.localeCompare(a.created_at);
    if (createdCmp !== 0) return createdCmp;
    return b.id.localeCompare(a.id);
  });
}

export function mergeSubagentList(
  existing: ReadonlyArray<SubagentTask>,
  incoming: ReadonlyArray<SubagentTask>,
  maxTerminal: number = DEFAULT_MAX_TERMINAL_SUBAGENTS,
): SubagentTask[] {
  if (incoming.length === 0) return [...existing];
  const byId = new Map<string, SubagentTask>();
  for (const s of existing) byId.set(s.id, s);
  for (const s of incoming) byId.set(s.id, s);
  const sorted = sortSubagents(Array.from(byId.values()));
  const active = sorted.filter((s) => isSubagentActiveStatus(s.status));
  const terminal = sorted
    .filter((s) => !isSubagentActiveStatus(s.status))
    .slice(0, maxTerminal);
  return [...active, ...terminal];
}

export function findSubagentForScope(
  scopeKey: string,
  subagents: ReadonlyArray<SubagentTask>,
  runId?: string | null,
): SubagentTask | undefined {
  if (!scopeKey.startsWith('subagent:')) return undefined;
  const subId = scopeKey.slice('subagent:'.length);
  return subagents.find(
    (s) =>
      s.channel === scopeKey ||
      (subId.length > 0 && s.id === subId) ||
      (runId != null && s.child_run_id === runId),
  );
}

export function resolveAgentDisplayName(
  agentId: string,
  agents: ReadonlyArray<Pick<AgentPresence, 'agent_id' | 'display_name'>> = [],
  humanMembersById?: ReadonlyMap<string, Pick<ProjectMemberProfile, 'display_name'>>,
): string {
  const needle = agentId.trim().toLowerCase();
  if (!needle) return agentId;
  const foundAgent = agents.find((a) => a.agent_id.toLowerCase() === needle);
  if (foundAgent?.display_name?.trim()) return foundAgent.display_name.trim();
  const foundHuman = humanMembersById?.get(needle);
  if (foundHuman?.display_name?.trim()) return foundHuman.display_name.trim();
  return agentId;
}

export function getSubagentSnippet(
  subagent: Pick<SubagentTask, 'result_summary' | 'error' | 'prompt'>,
): { text: string; isError: boolean } {
  const summary = subagent.result_summary?.trim();
  if (summary) {
    return { text: summary.replace(/\s+/g, ' '), isError: false };
  }
  const error = subagent.error?.trim();
  if (error) {
    return { text: error.replace(/\s+/g, ' '), isError: true };
  }
  const prompt = subagent.prompt?.trim() ?? '';
  return { text: prompt.replace(/\s+/g, ' '), isError: false };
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
  if (scopeKey.startsWith('subagent:')) {
    return 'Subagent';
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
