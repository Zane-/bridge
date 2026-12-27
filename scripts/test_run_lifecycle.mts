import assert from 'node:assert/strict';
import test from 'node:test';

import {
  isRecentlyCompletedRun,
  reconcileAuthoritativeRuns,
  resolveRunScopeLabel,
  summarizeRecentRunOutcomes,
} from '../app/src/lib/run-lifecycle.ts';
import type { DispatchRun } from '../app/src/types/bridge.ts';

function makeRun(overrides: Partial<DispatchRun> & { id: string }): DispatchRun {
  return {
    id: overrides.id,
    route_id: 'route-1',
    agent_id: 'neon-mac',
    project_slug: 'bridge',
    scope_key: 'thread:1448cc98-aaaa',
    trigger_seq: 1,
    trigger_source: 'web',
    trigger_author_id: 'zane',
    trigger_author_role: 'admin',
    state: 'running',
    started_at: '2026-12-27T18:00:00Z',
    reply_channel: 'thread:1448cc98-aaaa',
    permission_profile: 'worktree_edit',
    runtime: 'agy',
    streams_events: true,
    event_count: 1,
    ...overrides,
  };
}

test('reconcileAuthoritativeRuns transitions finished runs immediately even when active_runs is empty', () => {
  const prev = [
    makeRun({ id: 'run-1', state: 'running', started_at: '2026-12-27T18:00:00Z' }),
    makeRun({ id: 'run-2', state: 'running', started_at: '2026-12-27T18:05:00Z' }),
  ];

  // Server reports zero active runs and run-1/run-2 both succeeded in recent_runs.
  const next = reconcileAuthoritativeRuns(
    prev,
    [],
    [
      makeRun({
        id: 'run-2',
        state: 'succeeded',
        started_at: '2026-12-27T18:05:00Z',
        finished_at: '2026-12-27T18:07:00Z',
        duration_ms: 120_000,
      }),
      makeRun({
        id: 'run-1',
        state: 'succeeded',
        started_at: '2026-12-27T18:00:00Z',
        finished_at: '2026-12-27T18:04:00Z',
        duration_ms: 240_000,
      }),
    ],
    'bridge',
  );

  assert.equal(next.filter((r) => r.state === 'running').length, 0);
  assert.equal(next.length, 2);
  assert.equal(next[0]?.id, 'run-2');
  assert.equal(next[0]?.state, 'succeeded');
  assert.equal(next[1]?.id, 'run-1');
  assert.equal(next[1]?.duration_ms, 240_000);
});

test('reconcileAuthoritativeRuns drops stale active runs absent from both active and recent lists while preserving other projects', () => {
  const prev = [
    makeRun({ id: 'stale-bridge', project_slug: 'bridge', state: 'running', started_at: '2026-12-27T17:00:00Z' }),
    makeRun({ id: 'live-penny', project_slug: 'penny', state: 'running', started_at: '2026-12-27T18:09:00Z' }),
    makeRun({ id: 'old-done', project_slug: 'bridge', state: 'succeeded', started_at: '2026-12-27T16:00:00Z' }),
  ];

  const liveBridge = makeRun({
    id: 'live-bridge',
    project_slug: 'bridge',
    state: 'running',
    started_at: '2026-12-27T18:10:00Z',
  });

  const next = reconcileAuthoritativeRuns(prev, [liveBridge], [], 'bridge');
  const ids = next.map((r) => r.id);
  assert.equal(ids.includes('stale-bridge'), false);
  assert.equal(ids.includes('live-bridge'), true);
  assert.equal(ids.includes('live-penny'), true);
  assert.equal(ids.includes('old-done'), true);
});

test('resolveRunScopeLabel resolves thread titles, PR titles, items, and channels cleanly', () => {
  const threads = [{ id: '1448cc98-aaaa', title: 'Free reign on Bridge' }];
  const items = [
    { id: 'item-1', pr_number: 27, title: 'feat(autopilots): event-driven triggers' },
  ];

  assert.equal(
    resolveRunScopeLabel('thread:1448cc98-aaaa', threads, items),
    'Free reign on Bridge',
  );
  assert.equal(resolveRunScopeLabel('thread:deadbeef-9999', threads, items), 'Thread deadbeef');
  assert.equal(
    resolveRunScopeLabel('pr:27', threads, items),
    'PR #27 · feat(autopilots): event-driven triggers',
  );
  assert.equal(resolveRunScopeLabel('pr:99', threads, items), 'PR #99');
  assert.equal(resolveRunScopeLabel('channel:reviews', threads, items), '#reviews');
});

test('summarizeRecentRunOutcomes and isRecentlyCompletedRun classify lifecycle cleanly', () => {
  const nowMs = Date.parse('2026-12-27T18:10:00Z');
  const runs = [
    makeRun({ id: 'a', state: 'succeeded', finished_at: '2026-12-27T18:08:30Z' }),
    makeRun({ id: 'b', state: 'failed', finished_at: '2026-12-27T18:01:00Z' }),
    makeRun({ id: 'c', state: 'cancelled', finished_at: '2026-12-27T18:09:30Z' }),
    makeRun({ id: 'd', state: 'running', started_at: '2026-12-27T18:09:50Z' }),
  ];

  assert.deepEqual(summarizeRecentRunOutcomes(runs), {
    succeeded: 1,
    failed: 1,
    cancelled: 1,
    timedOut: 0,
  });
  assert.equal(isRecentlyCompletedRun(runs[0]!, nowMs), true);
  assert.equal(isRecentlyCompletedRun(runs[1]!, nowMs), false);
  assert.equal(isRecentlyCompletedRun(runs[2]!, nowMs), true);
  assert.equal(isRecentlyCompletedRun(runs[3]!, nowMs), false);
});
