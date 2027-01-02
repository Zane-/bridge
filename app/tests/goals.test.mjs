// Run from app/: node --test tests/goals.test.mjs
import assert from 'node:assert/strict';
import test from 'node:test';

import {
  formatGoalActiveWorkSummary,
  parseGoalDailyTurnBudget,
  parseGoalFlatCheckins,
  resolveGoalActiveWork,
  resolveGoalRunTargetLabel,
} from '../src/lib/goals.ts';

function makeItem(overrides = {}) {
  return {
    id: 'item-1',
    project_slug: 'studio',
    title: 'Implement pigment blending',
    kind: 'task',
    status: 'in_progress',
    priority: 'P1',
    description: '',
    author_id: 'dev-a',
    created_at: '2027-01-01T00:00:00Z',
    updated_at: '2027-01-01T01:00:00Z',
    ...overrides,
  };
}

function makeRun(overrides = {}) {
  return {
    id: 'run-1',
    agent_id: 'dev-a',
    project_slug: 'studio',
    scope_key: 'item:item-1',
    trigger_seq: 1,
    trigger_author_id: 'operator',
    state: 'running',
    started_at: '2027-01-01T01:05:00Z',
    reply_channel: 'item:item-1',
    permission_profile: 'worktree_edit',
    runtime: 'claude',
    streams_events: true,
    event_count: 3,
    ...overrides,
  };
}

test('parseGoalDailyTurnBudget and parseGoalFlatCheckins enforce exact integer bounds', () => {
  assert.equal(parseGoalDailyTurnBudget('1'), 1);
  assert.equal(parseGoalDailyTurnBudget(' 25 '), 25);
  assert.equal(parseGoalDailyTurnBudget('500'), 500);
  assert.equal(parseGoalDailyTurnBudget('0'), null);
  assert.equal(parseGoalDailyTurnBudget('501'), null);
  assert.equal(parseGoalDailyTurnBudget('12.5'), null);
  assert.equal(parseGoalDailyTurnBudget('abc'), null);

  assert.equal(parseGoalFlatCheckins('1'), 1);
  assert.equal(parseGoalFlatCheckins('50'), 50);
  assert.equal(parseGoalFlatCheckins('0'), null);
  assert.equal(parseGoalFlatCheckins('51'), null);
});

test('resolveGoalActiveWork matches goal thread, linked items, subtasks, milestone items, and PR runs', () => {
  const goal = {
    project_slug: 'studio',
    thread_id: 'thr-goal',
    links: [
      { goal_id: 'g1', target_kind: 'item', target_id: 'item-parent', created_by: 'op', created_at: '' },
      { goal_id: 'g1', target_kind: 'milestone', target_id: 'ms-1', created_by: 'op', created_at: '' },
      { goal_id: 'g1', target_kind: 'thread', target_id: 'thr-extra', created_by: 'op', created_at: '' },
    ],
  };
  const items = [
    makeItem({ id: 'item-parent', status: 'in_progress', title: 'Brush kernel' }),
    makeItem({ id: 'item-child', parent_id: 'item-parent', status: 'in_review', pr_number: 42, title: 'Pigment shader' }),
    makeItem({ id: 'item-ms', milestone_id: 'ms-1', status: 'ready', title: 'Wet drying pass' }),
    makeItem({ id: 'item-blocked', milestone_id: 'ms-1', status: 'blocked', title: 'Waiting on asset' }),
    makeItem({ id: 'item-other', status: 'in_progress', title: 'Unrelated task' }),
  ];
  const runs = [
    makeRun({ id: 'run-thread', scope_key: 'thread:thr-goal', state: 'queued', agent_id: 'dev-b' }),
    makeRun({ id: 'run-pr', scope_key: 'pr:42', state: 'running', agent_id: 'dev-a' }),
    makeRun({ id: 'run-done', scope_key: 'item:item-parent', state: 'succeeded', agent_id: 'dev-a' }),
    makeRun({ id: 'run-other', scope_key: 'item:item-other', state: 'running', agent_id: 'dev-a' }),
  ];

  const work = resolveGoalActiveWork(goal, items, runs);
  assert.deepEqual(
    work.liveRuns.map((r) => r.id),
    ['run-pr', 'run-thread'],
  );
  assert.deepEqual(
    work.activeItems.map((i) => i.id),
    ['item-parent', 'item-child'],
  );
  assert.equal(work.readyItems.length, 1);
  assert.equal(work.blockedItems.length, 1);
  assert.equal(work.totalItems, 4);
  assert.equal(
    formatGoalActiveWorkSummary(work),
    '1 in progress · 1 in review · 1 ready · 1 blocked',
  );
  assert.equal(resolveGoalRunTargetLabel(runs[0], goal, items), 'Goal thread');
  assert.equal(resolveGoalRunTargetLabel(runs[1], goal, items), 'PR #42 · Pigment shader');
});
