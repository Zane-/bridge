import type { DispatchRun, RunEvent, SessionRoute, SkillMode, WorkItem } from '@/types/bridge';

import { isRunActiveState } from './run-lifecycle';

export interface RunCommandSummary {
  callId: string;
  tool: string;
  summary: string;
  ok: boolean | null;
  exitCode?: number | null;
  durationMs: number | null;
  isTest: boolean;
  ts: string;
}

export interface ToolResultInfo {
  ok: boolean;
  exit_code?: number | null;
  summary?: string | null;
  ts: string;
}

export interface RunSkillsSummary {
  mode: SkillMode;
  skills: string[];
  truncated: string[];
  dropped: number;
}

export interface RunTimelineSummary {
  filesTouched: string[];
  commands: RunCommandSummary[];
  tests: RunCommandSummary[];
  testPassed: number;
  testFailed: number;
  testRunning: number;
  toolCallCount: number;
  toolErrorCount: number;
  errorCount: number;
  toolResultsByCallId: Map<string, ToolResultInfo>;
  toolDurationsByCallId: Map<string, number>;
  skillsUsed: RunSkillsSummary | null;
}

export interface ResolvedRunContext {
  route: SessionRoute | null;
  linkedItem: WorkItem | null;
  branch: string | null;
}

const COMMAND_TOOL_RE =
  /(?:^|_|-)(?:bash|shell|exec|command|terminal|run_command|run_cmd|verify)(?:$|_|-)/i;

const TEST_CMD_RE =
  /\b(?:cargo\s+(?:test|clippy|fmt|nextest|check)|npm\s+(?:test|run\s+(?:typecheck|lint|test|check))|npx\s+(?:tsc|eslint|jest|vitest)|tsc\b|pytest\b|jest\b|vitest\b|go\s+test\b|ui_review_check|bridge_verify)\b/i;

export function isCommandToolCall(tool: string, summary: string): boolean {
  if (COMMAND_TOOL_RE.test(tool.trim())) return true;
  const s = summary.trim();
  return /^(?:\$\s+|cargo\s|npm\s|npx\s|git\s|python3?\s|pytest\b|tsc\b|go\s)/.test(s);
}

export function isTestToolCall(tool: string, summary: string): boolean {
  if (/verify/i.test(tool)) return true;
  return TEST_CMD_RE.test(summary);
}

/**
 * Resolves a run's associated SessionRoute, linked WorkItem/PR, and git branch.
 */
export function resolveRunContext(
  run: DispatchRun,
  sessionRoutes: ReadonlyArray<SessionRoute>,
  items: ReadonlyArray<WorkItem>,
): ResolvedRunContext {
  let route: SessionRoute | null = null;
  if (run.route_id) {
    route = sessionRoutes.find((r) => r.id === run.route_id) ?? null;
  }
  if (!route) {
    const agentLower = run.agent_id.toLowerCase();
    route =
      sessionRoutes.find(
        (r) =>
          r.project_slug === run.project_slug &&
          r.scope_key === run.scope_key &&
          r.agent_id.toLowerCase() === agentLower,
      ) ?? null;
  }

  let linkedItem: WorkItem | null = null;
  if (run.scope_key.startsWith('item:')) {
    const targetId = run.scope_key.slice('item:'.length);
    linkedItem = items.find((i) => i.id === targetId) ?? null;
  } else if (run.scope_key.startsWith('pr:')) {
    const prNum = Number(run.scope_key.slice('pr:'.length));
    if (Number.isFinite(prNum)) {
      linkedItem =
        items.find((i) => i.project_slug === run.project_slug && i.pr_number === prNum) ??
        items.find((i) => i.pr_number === prNum) ??
        null;
    }
  }

  const runBranch = run.worktree_branch?.trim() || null;
  const routeBranch = route?.worktree_branch?.trim() || null;
  const isItemOrPrScope =
    run.scope_key.startsWith('item:') || run.scope_key.startsWith('pr:');
  // Prefer the run's immutable `worktree_branch` recorded at claim time. Only fall back to
  // the route's mutable branch for active or item/PR-scoped legacy runs that lack it.
  const branch =
    runBranch ||
    linkedItem?.branch?.trim() ||
    ((isItemOrPrScope || isRunActiveState(run.state)) ? routeBranch : null);
  return { route, linkedItem, branch };
}

/**
 * Aggregates files touched, commands run, test/check outcomes, and per-tool durations
 * from a run's chronological `RunEvent[]` stream.
 *
 * `runActive` controls whether test calls without a recorded `tool_result` count as
 * currently running (prevents finished/cancelled runs from showing phantom "running" tests).
 */
export function summarizeRunTimeline(
  events: ReadonlyArray<RunEvent>,
  runActive = false,
): RunTimelineSummary {
  const toolResultsByCallId = new Map<string, ToolResultInfo>();
  const toolDurationsByCallId = new Map<string, number>();

  for (const ev of events) {
    if (ev.kind === 'tool_result') {
      toolResultsByCallId.set(ev.data.call_id, {
        ok: ev.data.ok,
        exit_code: ev.data.exit_code,
        summary: ev.data.summary,
        ts: ev.ts,
      });
    }
  }

  const filesSet = new Set<string>();
  const commands: RunCommandSummary[] = [];
  const tests: RunCommandSummary[] = [];
  let toolCallCount = 0;
  let toolErrorCount = 0;
  let errorCount = 0;
  let testPassed = 0;
  let testFailed = 0;
  let testRunning = 0;
  let skillsUsed: RunSkillsSummary | null = null;

  for (const ev of events) {
    if (ev.kind === 'error') {
      errorCount += 1;
      continue;
    }
    if (ev.kind === 'skills') {
      skillsUsed = {
        mode: ev.data.mode,
        skills: ev.data.skills ?? [],
        truncated: ev.data.truncated ?? [],
        dropped: ev.data.dropped ?? 0,
      };
      continue;
    }
    if (ev.kind !== 'tool_call') continue;

    toolCallCount += 1;
    for (const rawFile of ev.data.files) {
      const f = rawFile.trim();
      if (f) filesSet.add(f);
    }

    const res = toolResultsByCallId.get(ev.data.call_id);
    let durationMs: number | null = null;
    if (res) {
      const startMs = Date.parse(ev.ts);
      const endMs = Date.parse(res.ts);
      if (Number.isFinite(startMs) && Number.isFinite(endMs) && endMs >= startMs) {
        durationMs = endMs - startMs;
        toolDurationsByCallId.set(ev.data.call_id, durationMs);
      }
      if (!res.ok) {
        toolErrorCount += 1;
      }
    }

    const isCmd = isCommandToolCall(ev.data.tool, ev.data.summary);
    const isTest = isTestToolCall(ev.data.tool, ev.data.summary);
    if (isCmd || isTest) {
      const entry: RunCommandSummary = {
        callId: ev.data.call_id,
        tool: ev.data.tool,
        summary: ev.data.summary,
        ok: res ? res.ok : null,
        exitCode: res?.exit_code,
        durationMs,
        isTest,
        ts: ev.ts,
      };
      if (isCmd) commands.push(entry);
      if (isTest) {
        tests.push(entry);
        if (res) {
          if (res.ok) testPassed += 1;
          else testFailed += 1;
        } else if (runActive) {
          testRunning += 1;
        }
      }
    }
  }

  return {
    filesTouched: Array.from(filesSet),
    commands,
    tests,
    testPassed,
    testFailed,
    testRunning,
    toolCallCount,
    toolErrorCount,
    errorCount,
    toolResultsByCallId,
    toolDurationsByCallId,
    skillsUsed,
  };
}

/**
 * Matches active and recent runs linked to a specific WorkItem or PR via explicit
 * `item:<id>` / `pr:<number>` scope OR the run's immutable `worktree_branch` recorded at
 * claim time (never via the route's mutable current branch).
 */
export function matchRunsForItem(
  item: WorkItem,
  runs: ReadonlyArray<DispatchRun>,
): DispatchRun[] {
  const itemScope = `item:${item.id}`;
  const prScope = item.pr_number != null ? `pr:${item.pr_number}` : null;
  const itemBranch = item.branch?.trim() || null;

  const matched = runs.filter((run) => {
    if (run.project_slug !== item.project_slug) return false;
    if (run.scope_key === itemScope) return true;
    if (prScope && run.scope_key === prScope) return true;
    if (itemBranch && run.worktree_branch?.trim() === itemBranch) return true;
    return false;
  });

  return matched.sort((a, b) => {
    const aActive = isRunActiveState(a.state);
    const bActive = isRunActiveState(b.state);
    if (aActive !== bActive) return aActive ? -1 : 1;
    return b.started_at.localeCompare(a.started_at);
  });
}
