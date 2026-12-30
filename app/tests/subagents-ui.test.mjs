// Run from the repo root: node --test app/tests/*.test.mjs   (Node 22.18+ reads the .ts directly)
import assert from 'node:assert/strict';
import test from 'node:test';

import {
  findSubagentForScope,
  getSubagentSnippet,
  isSubagentActiveStatus,
  mergeSubagentList,
  resolveAgentDisplayName,
  resolveRunScopeLabel,
  sortSubagents,
} from '../src/lib/run-lifecycle.ts';

function makeSubagent(overrides = {}) {
  return {
    id: 'sub-11111111',
    project_slug: 'alpha',
    parent_run_id: 'run-parent',
    parent_agent_id: 'orchestrator',
    parent_item_id: null,
    target_agent_id: 'reviewer',
    role: 'reviewer',
    prompt: 'Audit the latest pull request changes for edge cases.',
    worktree_mode: 'isolated',
    model_override: 'pro-model',
    effort: 'high',
    depth: 1,
    channel: 'subagent:sub-11111111',
    branch: 'bridge/subagent/sub-11111111',
    child_run_id: 'run-child-1',
    status: 'running',
    result_summary: null,
    error: null,
    created_at: '2026-12-30T10:00:00Z',
    updated_at: '2026-12-30T10:01:00Z',
    finished_at: null,
    ...overrides,
  };
}

test('sortSubagents orders active subagents ahead of terminal ones, newest first', () => {
  const olderActive = makeSubagent({
    id: 'sub-a',
    status: 'queued',
    created_at: '2026-12-30T09:00:00Z',
  });
  const newerActive = makeSubagent({
    id: 'sub-b',
    status: 'running',
    created_at: '2026-12-30T10:00:00Z',
  });
  const newerDone = makeSubagent({
    id: 'sub-c',
    status: 'completed',
    created_at: '2026-12-30T11:00:00Z',
  });
  const olderFailed = makeSubagent({
    id: 'sub-d',
    status: 'failed',
    created_at: '2026-12-30T08:00:00Z',
  });

  const sorted = sortSubagents([olderFailed, newerDone, olderActive, newerActive]);
  assert.deepEqual(
    sorted.map((s) => s.id),
    ['sub-b', 'sub-a', 'sub-c', 'sub-d'],
  );
  assert.equal(isSubagentActiveStatus('queued'), true);
  assert.equal(isSubagentActiveStatus('running'), true);
  assert.equal(isSubagentActiveStatus('completed'), false);
  assert.equal(isSubagentActiveStatus('failed'), false);
  assert.equal(isSubagentActiveStatus('cancelled'), false);
});

test('mergeSubagentList upserts live updates and caps terminal history without dropping active rows', () => {
  const initial = [
    makeSubagent({ id: 'sub-1', status: 'running', created_at: '2026-12-30T10:00:00Z' }),
    makeSubagent({ id: 'sub-2', status: 'completed', created_at: '2026-12-30T09:00:00Z' }),
    makeSubagent({ id: 'sub-3', status: 'failed', created_at: '2026-12-30T08:00:00Z' }),
  ];

  const updated = mergeSubagentList(
    initial,
    [
      makeSubagent({
        id: 'sub-1',
        status: 'completed',
        result_summary: 'Verified all invariants.',
        created_at: '2026-12-30T10:00:00Z',
      }),
      makeSubagent({
        id: 'sub-4',
        status: 'queued',
        created_at: '2026-12-30T10:05:00Z',
      }),
    ],
    2,
  );

  assert.deepEqual(
    updated.map((s) => s.id),
    ['sub-4', 'sub-1', 'sub-2'],
  );
  assert.equal(updated[1]?.result_summary, 'Verified all invariants.');
});

test('findSubagentForScope and resolveRunScopeLabel hide raw subagent scope keys', () => {
  const sub = makeSubagent({
    id: 'sub-deadbeef',
    channel: 'subagent:sub-deadbeef',
    child_run_id: 'run-99',
  });
  assert.equal(resolveRunScopeLabel('subagent:sub-deadbeef'), 'Subagent');
  assert.equal(findSubagentForScope('subagent:sub-deadbeef', [sub])?.id, 'sub-deadbeef');
  assert.equal(findSubagentForScope('subagent:unknown', [sub], 'run-99')?.id, 'sub-deadbeef');
  assert.equal(findSubagentForScope('channel:general', [sub]), undefined);
});

test('resolveAgentDisplayName checks agents roster, human members, and falls back to id', () => {
  const agents = [{ agent_id: 'worker-a', display_name: 'Worker Alpha' }];
  const humans = new Map([['alex', { display_name: 'Alex Morgan' }]]);

  assert.equal(resolveAgentDisplayName('WORKER-A', agents, humans), 'Worker Alpha');
  assert.equal(resolveAgentDisplayName('alex', agents, humans), 'Alex Morgan');
  assert.equal(resolveAgentDisplayName('unknown-id', agents, humans), 'unknown-id');
});

test('getSubagentSnippet prioritizes result_summary, then error, then prompt and collapses whitespace', () => {
  assert.deepEqual(
    getSubagentSnippet({
      result_summary: 'All checks\n  passed.',
      error: 'ignored error',
      prompt: 'ignored prompt',
    }),
    { text: 'All checks passed.', isError: false },
  );
  assert.deepEqual(
    getSubagentSnippet({
      result_summary: '   ',
      error: 'Timed out\nwaiting for worker',
      prompt: 'ignored prompt',
    }),
    { text: 'Timed out waiting for worker', isError: true },
  );
  assert.deepEqual(
    getSubagentSnippet({
      result_summary: null,
      error: null,
      prompt: 'Check\n  the   module',
    }),
    { text: 'Check the module', isError: false },
  );
});
