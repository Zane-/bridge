import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import test from 'node:test';

import type {
  ApprovalRequest,
  CallerInfo,
  ReviewBucket,
  ReviewSummary,
  SessionRoute,
  WorkItem,
} from '../app/src/types/bridge.ts';

// Resolve the app's `@/` path alias so the test exercises the real rules in lib/format.ts too.
registerHooks({
  resolve: (specifier, context, next) =>
    specifier.startsWith('@/')
      ? next(new URL(`../app/src/${specifier.slice(2)}.ts`, import.meta.url).href, context)
      : next(specifier, context),
});
const { countNeedsYou, fallbackReviewSummary, reviewHeadSha } = await import(
  '../app/src/lib/needs-you.ts'
);

const owner: CallerInfo = { agent_id: 'owner', role: 'admin' };
const member: CallerInfo = { agent_id: 'sam', role: 'agent', approves_in: ['web'] };

function item(id: string, overrides: Partial<WorkItem> = {}): WorkItem {
  return {
    id,
    project_slug: 'web',
    title: id,
    kind: 'pr',
    status: 'in_review',
    priority: 'P1',
    description: '',
    author_id: 'agent-a',
    created_at: '2026-12-28T00:00:00Z',
    updated_at: '2026-12-28T00:00:00Z',
    ...overrides,
  };
}

function summary(review_bucket: ReviewBucket, overrides: Partial<ReviewSummary> = {}): ReviewSummary {
  return {
    ...fallbackReviewSummary(item('x'), new Map()),
    review_bucket,
    ...overrides,
  };
}

const approval = (id: string, overrides: Partial<ApprovalRequest> = {}) =>
  ({ id, project_slug: 'web', kind: 'approval', state: 'pending', ...overrides }) as ApprovalRequest;
const route = (id: string, overrides: Partial<SessionRoute> = {}) =>
  ({ id, project_slug: 'web', agent_id: 'agent-a', state: 'needs_input', ...overrides }) as SessionRoute;

function count(overrides: Partial<Parameters<typeof countNeedsYou>[0]> = {}) {
  return countNeedsYou({
    caller: owner,
    projectSlug: 'web',
    items: [],
    reviewSummaries: {},
    pendingApprovals: [],
    sessionRoutes: [],
    projectDispatchSettings: [],
    dispatchPaused: false,
    ...overrides,
  });
}

test('nothing is badged before sign-in or with an empty project', () => {
  assert.deepEqual(count(), { activity: 0, reviews: 0 });
  assert.deepEqual(
    count({ caller: null, items: [item('a', { status: 'blocked' })], pendingApprovals: [approval('1')] }),
    { activity: 0, reviews: 0 },
  );
});

test('owner Activity badge counts only active-project approvals, blocked items, and stopped sessions', () => {
  const { activity } = count({
    items: [
      item('up', { status: 'in_progress' }),
      item('blocked', { kind: 'task', status: 'blocked' }),
      item('other-blocked', { kind: 'task', status: 'blocked', project_slug: 'other' }),
      item('chained', { kind: 'task', status: 'blocked', blocked_by: ['up'] }),
      item('archived', { status: 'blocked', archived_at: '2026-12-28T00:00:00Z' }),
    ],
    pendingApprovals: [
      approval('1'),
      approval('2', { project_slug: 'other', kind: 'decision' }),
      approval('3', { state: 'approved' }),
    ],
    sessionRoutes: [
      route('r1'),
      route('r2', { state: 'idle' }),
      route('r3', { project_slug: 'other' }),
    ],
  });
  assert.equal(activity, 3);
});

test('a member is badged only for what they can act on', () => {
  const counts = count({
    caller: member,
    items: [
      item('blocked', { status: 'blocked' }),
      item('ready', { status: 'approved' }),
      item('mine', { status: 'changes_requested', author_id: 'Sam' }),
      item('theirs', { status: 'changes_requested' }),
    ],
    reviewSummaries: { ready: summary('ready') },
    pendingApprovals: [
      approval('1'),
      approval('2', { kind: 'decision' }),
      approval('3', { project_slug: 'other' }),
    ],
    sessionRoutes: [route('r1'), route('r2', { agent_id: 'sam' })],
  });
  assert.deepEqual(counts, { activity: 2, reviews: 1 });
});

test('owner Reviews badge counts owner decisions and mergeable PRs, not waits on agents or checks', () => {
  const items = [
    item('decide', { status: 'blocked' }),
    item('ready', { status: 'approved' }),
    item('reviewer'),
    item('author', { status: 'changes_requested' }),
    item('checks', { status: 'approved' }),
    item('draft', { status: 'blocked', is_draft: true }),
    item('merged', { status: 'merged' }),
    item('merged_open_acs', { status: 'approved', pr_number: 267, pr_state: 'merged' }),
    item('closed_pr_open_task', { status: 'in_review', pr_number: 268, pr_state: 'closed' }),
    item('elsewhere', { status: 'blocked', project_slug: 'other' }),
  ];
  const reviewSummaries = {
    decide: summary('needs_owner'),
    ready: summary('ready'),
    reviewer: summary('needs_reviewer'),
    author: summary('needs_author'),
    checks: summary('running'),
    draft: summary('needs_owner', { is_draft: true }),
    merged: summary('ready'),
    merged_open_acs: summary('ready', { merge_gate_passed: true }),
    closed_pr_open_task: summary('needs_owner'),
  };
  assert.equal(count({ items, reviewSummaries }).reviews, 2);
  // With auto-merge on, a ready PR does not wait for the owner.
  const projectDispatchSettings = [{ project_slug: 'web', auto_merge: true }];
  assert.equal(count({ items, reviewSummaries, projectDispatchSettings }).reviews, 1);
  // A dispatch pause suspends auto-merge, so it waits for the owner again.
  assert.equal(
    count({ items, reviewSummaries, projectDispatchSettings, dispatchPaused: true }).reviews,
    2,
  );
});

test('the copied SHA is the one the row shows, even when the item disagrees or has none', () => {
  const shown = summary('ready', { head_sha: 'aaaaaaaa11111111' });
  assert.equal(reviewHeadSha(item('a', { head_sha: 'bbbbbbbb22222222' }), shown), 'aaaaaaaa11111111');
  assert.equal(reviewHeadSha(item('a', { head_sha: null }), shown), 'aaaaaaaa11111111');
  assert.equal(
    reviewHeadSha(item('a', { head_sha: 'bbbbbbbb22222222' }), summary('ready', { head_sha: null })),
    'bbbbbbbb22222222',
  );
});

test('blocked items read "Needs owner" with the generic needs_owner bucket', () => {
  const s = fallbackReviewSummary(item('a', { status: 'blocked' }), new Map());
  assert.equal(s.review_status, 'Needs owner');
  assert.equal(s.review_bucket, 'needs_owner');
});
