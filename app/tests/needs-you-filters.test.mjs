// Run from app/: node --test tests/*.test.mjs   (Node 22.18+ reads the .ts directly)
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

import {
  approvalMatchesKindFilter,
  approvalMatchesStatusFilter,
  buildProjectApprovalsFingerprint,
  classifyApprovalCardKind,
  compareApprovalsNewestFirst,
  countPendingNeedsYouBadge,
  DEFAULT_NEEDS_YOU_KIND,
  DEFAULT_NEEDS_YOU_STATUS,
  emptyNeedsYouFilterMessage,
  filterNeedsYouView,
  formatResolvedApprovalOutcome,
  getApprovalDisplayTimestamp,
  isNeedsYouFilterActive,
  mergeProjectApprovals,
  NEEDS_YOU_HISTORY_LIMIT,
  NEEDS_YOU_KIND_OPTIONS,
  NEEDS_YOU_STATUS_OPTIONS,
  needsYouStatusIncludesPending,
  needsYouStatusIncludesResolved,
  normalizeApprovalState,
} from '../src/lib/needs-you-filters.ts';

const NOW_MS = Date.parse('2026-12-31T12:00:00Z');

function makeApproval(overrides = {}) {
  return {
    id: 'apr-default',
    project_slug: 'alpha',
    channel: 'general',
    requester_id: 'agent-1',
    kind: 'approval',
    action_kind: 'merge_pr',
    title: 'Approve action',
    target: 'pr:42',
    details: 'Details here',
    options: ['Approve', 'Reject'],
    state: 'pending',
    created_at: '2026-12-31T11:00:00Z',
    updated_at: '2026-12-31T11:00:00Z',
    ...overrides,
  };
}

function makeWorkItem(overrides = {}) {
  return {
    id: 'item-1',
    project_slug: 'alpha',
    title: 'Unblock release checklist',
    kind: 'task',
    status: 'blocked',
    priority: 'P1',
    description: '',
    author_id: 'agent-1',
    created_at: '2026-12-31T10:00:00Z',
    updated_at: '2026-12-31T11:30:00Z',
    ...overrides,
  };
}

function makeRoute(overrides = {}) {
  return {
    id: 'route-1',
    agent_id: 'agent-2',
    project_slug: 'alpha',
    scope_key: 'thread:th-1',
    reply_channel: 'thread:th-1',
    runtime: 'local',
    session_id: 'sess-1',
    cwd: '/repo',
    state: 'needs_input',
    permission_profile: 'read_review_reply',
    turn_count: 1,
    consecutive_agent_turns: 0,
    last_dispatched_seq: 1,
    created_at: '2026-12-31T10:00:00Z',
    updated_at: '2026-12-31T11:30:00Z',
    ...overrides,
  };
}

test('default filter constants, option metadata, and predicates match specification', () => {
  assert.equal(DEFAULT_NEEDS_YOU_STATUS, 'pending');
  assert.equal(DEFAULT_NEEDS_YOU_KIND, 'all');
  assert.equal(NEEDS_YOU_HISTORY_LIMIT, 50);

  assert.deepEqual(
    NEEDS_YOU_STATUS_OPTIONS.map((o) => o.id),
    ['pending', 'resolved', 'approved_decided', 'denied_cancelled', 'expired', 'all'],
  );
  assert.deepEqual(
    NEEDS_YOU_KIND_OPTIONS.map((o) => o.id),
    ['all', 'decision', 'approval', 'other'],
  );
  for (const opt of [...NEEDS_YOU_STATUS_OPTIONS, ...NEEDS_YOU_KIND_OPTIONS]) {
    assert.ok(opt.label.length > 0);
    assert.ok(opt.icon.length > 0);
    assert.ok(opt.tone.length > 0);
  }

  assert.equal(needsYouStatusIncludesResolved('pending'), false);
  for (const st of ['resolved', 'approved_decided', 'denied_cancelled', 'expired', 'all']) {
    assert.equal(needsYouStatusIncludesResolved(st), true, `${st} should include resolved`);
  }

  assert.equal(needsYouStatusIncludesPending('pending'), true);
  assert.equal(needsYouStatusIncludesPending('all'), true);
  for (const st of ['resolved', 'approved_decided', 'denied_cancelled', 'expired']) {
    assert.equal(needsYouStatusIncludesPending(st), false, `${st} should not include pending`);
  }

  assert.equal(isNeedsYouFilterActive('pending', 'all'), false);
  assert.equal(isNeedsYouFilterActive('resolved', 'all'), true);
  assert.equal(isNeedsYouFilterActive('pending', 'decision'), true);
  assert.equal(isNeedsYouFilterActive('all', 'other'), true);

  // Defensive state normalization including 'denied' alias
  assert.equal(normalizeApprovalState('rejected'), 'rejected');
  assert.equal(normalizeApprovalState('denied'), 'rejected');
  assert.equal(normalizeApprovalState('canceled'), 'cancelled');
  assert.equal(approvalMatchesStatusFilter({ state: 'denied' }, 'resolved'), true);
  assert.equal(approvalMatchesStatusFilter({ state: 'denied' }, 'denied_cancelled'), true);
  assert.equal(approvalMatchesStatusFilter({ state: 'denied' }, 'approved_decided'), false);
});

test('filterNeedsYouView covers every Status x Kind combination (24 cases) with strict project scoping and invariant badge count', () => {
  // Pending items in project alpha (5 total)
  const pDec = makeApproval({
    id: 'apr-p-dec',
    kind: 'decision',
    action_kind: 'decision',
    state: 'pending',
    created_at: '2026-12-31T11:50:00Z',
    updated_at: '2026-12-31T11:50:00Z',
  });
  const pApp = makeApproval({
    id: 'apr-p-app',
    kind: 'approval',
    action_kind: 'merge_pr',
    state: 'pending',
    created_at: '2026-12-31T11:45:00Z',
    updated_at: '2026-12-31T11:45:00Z',
  });
  const pCmd = makeApproval({
    id: 'apr-p-cmd',
    kind: undefined, // legacy/default approval (command permission)
    action_kind: 'tool_command',
    state: 'pending',
    created_at: '2026-12-31T11:40:00Z',
    updated_at: '2026-12-31T11:40:00Z',
  });
  const blockedItem = makeWorkItem({ id: 'item-blocked', project_slug: 'alpha' });
  const pausedRoute = makeRoute({ id: 'route-paused', project_slug: 'alpha' });

  // Resolved history items in project alpha (5 total, deliberately unsorted input)
  const rExp = makeApproval({
    id: 'apr-r-exp',
    kind: 'decision',
    state: 'expired',
    created_at: '2026-12-31T08:00:00Z',
    updated_at: '2026-12-31T11:10:00Z',
    decided_at: null,
  });
  const rDec = makeApproval({
    id: 'apr-r-dec',
    kind: 'decision',
    state: 'decided',
    selected_options: ['Close PR #221 on GitHub'],
    decided_by: 'zane',
    created_at: '2026-12-31T07:00:00Z', // created oldest, decided newest!
    updated_at: '2026-12-31T11:58:00Z',
    decided_at: '2026-12-31T11:58:00Z',
  });
  const rApp = makeApproval({
    id: 'apr-r-app',
    kind: 'approval',
    state: 'approved',
    decision: 'Approve',
    decided_by: 'zane',
    created_at: '2026-12-31T10:00:00Z',
    updated_at: '2026-12-31T11:40:00Z',
    decided_at: '2026-12-31T11:40:00Z',
  });
  const rRej = makeApproval({
    id: 'apr-r-rej',
    kind: 'approval',
    state: 'rejected',
    decision: 'Reject',
    decided_by: 'zane',
    created_at: '2026-12-31T10:30:00Z',
    updated_at: '2026-12-31T11:30:00Z',
    decided_at: '2026-12-31T11:30:00Z',
  });
  const rCan = makeApproval({
    id: 'apr-r-can',
    kind: 'approval',
    state: 'cancelled',
    decided_by: 'bridge',
    decision_note: 'Auto-closed: PR #108 is already closed on GitHub',
    created_at: '2026-12-31T09:00:00Z',
    updated_at: '2026-12-31T11:20:00Z',
    decided_at: '2026-12-31T11:20:00Z',
  });

  // Cross-project beta noise that MUST NEVER appear under alpha
  const betaPending = makeApproval({ id: 'apr-beta-p', project_slug: 'beta', state: 'pending', kind: 'decision' });
  const betaResolved = makeApproval({ id: 'apr-beta-r', project_slug: 'beta', state: 'decided', kind: 'decision', decided_at: '2026-12-31T11:59:00Z' });
  const betaItem = makeWorkItem({ id: 'item-beta', project_slug: 'beta' });
  const betaRoute = makeRoute({ id: 'route-beta', project_slug: 'beta' });

  const baseInput = {
    projectSlug: 'alpha',
    pendingApprovals: [pDec, pApp, pCmd, betaPending],
    historyApprovals: [rExp, rCan, rApp, rRej, rDec, betaResolved],
    storeApprovals: [pDec, rDec, betaResolved],
    needsYouItems: [blockedItem, betaItem],
    needsInputRoutes: [pausedRoute, betaRoute],
  };

  // Expected IDs for all 24 (status x kind) pairs
  const matrix = {
    pending: {
      all: { pending: ['apr-p-dec', 'apr-p-app', 'apr-p-cmd'], resolved: [], items: ['item-blocked'], routes: ['route-paused'] },
      decision: { pending: ['apr-p-dec'], resolved: [], items: [], routes: [] },
      approval: { pending: ['apr-p-app', 'apr-p-cmd'], resolved: [], items: [], routes: [] },
      other: { pending: [], resolved: [], items: ['item-blocked'], routes: ['route-paused'] },
    },
    resolved: {
      all: { pending: [], resolved: ['apr-r-dec', 'apr-r-app', 'apr-r-rej', 'apr-r-can', 'apr-r-exp'], items: [], routes: [] },
      decision: { pending: [], resolved: ['apr-r-dec', 'apr-r-exp'], items: [], routes: [] },
      approval: { pending: [], resolved: ['apr-r-app', 'apr-r-rej', 'apr-r-can'], items: [], routes: [] },
      other: { pending: [], resolved: [], items: [], routes: [] },
    },
    approved_decided: {
      all: { pending: [], resolved: ['apr-r-dec', 'apr-r-app'], items: [], routes: [] },
      decision: { pending: [], resolved: ['apr-r-dec'], items: [], routes: [] },
      approval: { pending: [], resolved: ['apr-r-app'], items: [], routes: [] },
      other: { pending: [], resolved: [], items: [], routes: [] },
    },
    denied_cancelled: {
      all: { pending: [], resolved: ['apr-r-rej', 'apr-r-can'], items: [], routes: [] },
      decision: { pending: [], resolved: [], items: [], routes: [] },
      approval: { pending: [], resolved: ['apr-r-rej', 'apr-r-can'], items: [], routes: [] },
      other: { pending: [], resolved: [], items: [], routes: [] },
    },
    expired: {
      all: { pending: [], resolved: ['apr-r-exp'], items: [], routes: [] },
      decision: { pending: [], resolved: ['apr-r-exp'], items: [], routes: [] },
      approval: { pending: [], resolved: [], items: [], routes: [] },
      other: { pending: [], resolved: [], items: [], routes: [] },
    },
    all: {
      all: {
        pending: ['apr-p-dec', 'apr-p-app', 'apr-p-cmd'],
        resolved: ['apr-r-dec', 'apr-r-app', 'apr-r-rej', 'apr-r-can', 'apr-r-exp'],
        items: ['item-blocked'],
        routes: ['route-paused'],
      },
      decision: { pending: ['apr-p-dec'], resolved: ['apr-r-dec', 'apr-r-exp'], items: [], routes: [] },
      approval: { pending: ['apr-p-app', 'apr-p-cmd'], resolved: ['apr-r-app', 'apr-r-rej', 'apr-r-can'], items: [], routes: [] },
      other: { pending: [], resolved: [], items: ['item-blocked'], routes: ['route-paused'] },
    },
  };

  for (const statusOpt of NEEDS_YOU_STATUS_OPTIONS) {
    for (const kindOpt of NEEDS_YOU_KIND_OPTIONS) {
      const res = filterNeedsYouView({
        ...baseInput,
        status: statusOpt.id,
        kind: kindOpt.id,
      });
      const expected = matrix[statusOpt.id][kindOpt.id];
      const label = `${statusOpt.id} x ${kindOpt.id}`;

      assert.deepEqual(res.pendingApprovals.map((a) => a.id), expected.pending, `${label} pendingApprovals`);
      assert.deepEqual(res.resolvedApprovals.map((a) => a.id), expected.resolved, `${label} resolvedApprovals`);
      assert.deepEqual(res.needsYouItems.map((i) => i.id), expected.items, `${label} needsYouItems`);
      assert.deepEqual(res.needsInputRoutes.map((r) => r.id), expected.routes, `${label} needsInputRoutes`);

      const expectedVisible =
        expected.pending.length +
        expected.resolved.length +
        expected.items.length +
        expected.routes.length;
      assert.equal(res.visibleCount, expectedVisible, `${label} visibleCount`);

      // Badge count invariance: strictly pending items in alpha (5), never inflated by resolved items!
      assert.equal(res.pendingBadgeCount, 5, `${label} pendingBadgeCount must stay 5`);

      // Kind counts always partition All types cleanly
      assert.equal(
        res.kindCounts.all,
        res.kindCounts.decision + res.kindCounts.approval + res.kindCounts.other,
        `${label} kindCounts partition`,
      );
      // Status All always equals Pending + Resolved for the active Kind
      assert.equal(
        res.statusCounts.all,
        res.statusCounts.pending + res.statusCounts.resolved,
        `${label} statusCounts.all = pending + resolved`,
      );

      // Zero beta leaks anywhere
      for (const a of [...res.pendingApprovals, ...res.resolvedApprovals]) {
        assert.equal(a.project_slug, 'alpha', `${label} leaked approval from ${a.project_slug}`);
      }
      for (const item of res.needsYouItems) {
        assert.equal(item.project_slug, 'alpha', `${label} leaked item from ${item.project_slug}`);
      }
      for (const route of res.needsInputRoutes) {
        assert.equal(route.project_slug, 'alpha', `${label} leaked route from ${route.project_slug}`);
      }
    }
  }
});

test('mergeProjectApprovals enforces strict project scope and lets fresher store answers win immediately', () => {
  const olderPending = makeApproval({
    id: 'apr-live-1',
    project_slug: 'alpha',
    kind: 'decision',
    state: 'pending',
    updated_at: '2026-12-31T11:00:00Z',
  });
  const fresherDecided = makeApproval({
    id: 'apr-live-1',
    project_slug: 'alpha',
    kind: 'decision',
    state: 'decided',
    selected_options: ['Ship it'],
    decided_by: 'zane',
    decided_at: '2026-12-31T11:55:00Z',
    updated_at: '2026-12-31T11:55:00Z',
  });
  const sameTsExpired = makeApproval({
    id: 'apr-exp-tie',
    project_slug: 'alpha',
    state: 'expired',
    updated_at: '2026-12-31T11:00:00Z',
  });
  const sameTsPending = makeApproval({
    id: 'apr-exp-tie',
    project_slug: 'alpha',
    state: 'pending',
    updated_at: '2026-12-31T11:00:00Z',
  });
  const otherProject = makeApproval({
    id: 'apr-other',
    project_slug: 'beta',
    state: 'approved',
  });

  // Blank/null project returns [] (never unscoped history)
  assert.deepEqual(mergeProjectApprovals([fresherDecided], [otherProject], ''), []);
  assert.deepEqual(mergeProjectApprovals([fresherDecided], [otherProject], null), []);

  // Store's newly decided card immediately supersedes older fetched pending card
  const merged = mergeProjectApprovals(
    [olderPending, sameTsExpired, otherProject],
    [fresherDecided, sameTsPending, otherProject],
    'alpha',
  );
  assert.equal(merged.length, 2);
  const byId = new Map(merged.map((a) => [a.id, a]));
  assert.equal(byId.get('apr-live-1')?.state, 'decided');
  assert.equal(byId.get('apr-exp-tie')?.state, 'expired');
  assert.equal(byId.has('apr-other'), false);
});

test('compareApprovalsNewestFirst orders by decided_at || updated_at || created_at descending', () => {
  const createdOldDecidedNew = makeApproval({
    id: 'apr-1',
    state: 'decided',
    created_at: '2026-12-30T00:00:00Z',
    updated_at: '2026-12-31T11:59:00Z',
    decided_at: '2026-12-31T11:59:00Z',
  });
  const updatedMid = makeApproval({
    id: 'apr-2',
    state: 'expired',
    created_at: '2026-12-31T10:00:00Z',
    updated_at: '2026-12-31T11:30:00Z',
    decided_at: null,
  });
  const createdOnlyOld = makeApproval({
    id: 'apr-3',
    state: 'cancelled',
    created_at: '2026-12-31T11:00:00Z',
    updated_at: '',
    decided_at: null,
  });

  const sorted = [createdOnlyOld, updatedMid, createdOldDecidedNew].sort(compareApprovalsNewestFirst);
  assert.deepEqual(sorted.map((a) => a.id), ['apr-1', 'apr-2', 'apr-3']);
});

test('buildProjectApprovalsFingerprint tracks active project mutations and ignores other projects', () => {
  const aPending = makeApproval({ id: 'apr-1', project_slug: 'alpha', state: 'pending', updated_at: '2026-12-31T11:00:00Z' });
  const aDecided = makeApproval({ id: 'apr-1', project_slug: 'alpha', state: 'decided', updated_at: '2026-12-31T11:05:00Z', decided_at: '2026-12-31T11:05:00Z' });
  const b1 = makeApproval({ id: 'apr-b', project_slug: 'beta', state: 'pending', updated_at: '2026-12-31T11:00:00Z' });
  const b2 = makeApproval({ id: 'apr-b', project_slug: 'beta', state: 'approved', updated_at: '2026-12-31T11:10:00Z', decided_at: '2026-12-31T11:10:00Z' });

  assert.equal(buildProjectApprovalsFingerprint([aPending], ''), '');
  const fp1 = buildProjectApprovalsFingerprint([aPending, b1], 'alpha');
  const fp2 = buildProjectApprovalsFingerprint([b2, aPending], 'alpha');
  const fp3 = buildProjectApprovalsFingerprint([aDecided, b2], 'alpha');

  assert.equal(fp1, fp2, 'beta changes must not alter alpha fingerprint');
  assert.notEqual(fp1, fp3, 'alpha decision must change alpha fingerprint');
});

test('countPendingNeedsYouBadge strictly excludes resolved items and other projects', () => {
  const count = countPendingNeedsYouBadge({
    projectSlug: 'alpha',
    pendingApprovals: [
      makeApproval({ id: 'p1', project_slug: 'alpha', state: 'pending' }),
      makeApproval({ id: 'r1', project_slug: 'alpha', state: 'decided' }),
      makeApproval({ id: 'r2', project_slug: 'alpha', state: 'approved' }),
      makeApproval({ id: 'r3', project_slug: 'alpha', state: 'rejected' }),
      makeApproval({ id: 'r4', project_slug: 'alpha', state: 'cancelled' }),
      makeApproval({ id: 'r5', project_slug: 'alpha', state: 'expired' }),
      makeApproval({ id: 'other-p', project_slug: 'beta', state: 'pending' }),
    ],
    needsYouItems: [
      makeWorkItem({ id: 'i1', project_slug: 'alpha' }),
      makeWorkItem({ id: 'i2', project_slug: 'beta' }),
    ],
    needsInputRoutes: [
      makeRoute({ id: 'rt1', project_slug: 'alpha', state: 'needs_input' }),
      makeRoute({ id: 'rt2', project_slug: 'alpha', state: 'idle' }),
      makeRoute({ id: 'rt3', project_slug: 'beta', state: 'needs_input' }),
    ],
  });
  assert.equal(count, 3);
});

test('formatResolvedApprovalOutcome formats decided, approved, denied, auto-closed, cancelled, and expired cards cleanly', () => {
  // Pending returns null and displays created_at
  const pending = makeApproval({ state: 'pending', created_at: '2026-12-31T11:00:00Z', updated_at: '2026-12-31T11:50:00Z' });
  assert.equal(formatResolvedApprovalOutcome(pending, { nowMs: NOW_MS }), null);
  assert.equal(getApprovalDisplayTimestamp(pending), '2026-12-31T11:00:00Z');

  // Decided single-choice decision card
  const decidedSingle = makeApproval({
    kind: 'decision',
    state: 'decided',
    selected_options: ['Close PR #221 on GitHub'],
    decided_by: 'zane',
    decided_at: '2026-12-31T11:58:00Z',
    updated_at: '2026-12-31T11:58:00Z',
    created_at: '2026-12-31T10:00:00Z',
  });
  const outDecided = formatResolvedApprovalOutcome(decidedSingle, { nowMs: NOW_MS });
  assert.deepEqual(outDecided, {
    badgeLabel: 'Decided',
    badgeTone: 'accent',
    badgeIcon: 'check-circle',
    summaryLine: 'Decided: Close PR #221 on GitHub · by zane · 2m ago',
    chosenOptions: ['Close PR #221 on GitHub'],
    customAnswer: null,
    note: null,
    timestampIso: '2026-12-31T11:58:00Z',
    isAutoClosed: false,
  });
  assert.equal(getApprovalDisplayTimestamp(decidedSingle), '2026-12-31T11:58:00Z');

  // Decided multi-select + custom Other + note
  const decidedMulti = makeApproval({
    kind: 'decision',
    state: 'decided',
    selected_options: ['Add caching', 'Keep fallback'],
    decision_text: 'Use bounded LRU',
    decision_note: 'Roll out behind flag',
    decided_by: 'zane',
    decided_at: '2026-12-31T11:55:00Z',
  });
  const outMulti = formatResolvedApprovalOutcome(decidedMulti, { nowMs: NOW_MS });
  assert.equal(outMulti?.summaryLine, 'Decided: Add caching, Keep fallback · by zane · 5m ago');
  assert.deepEqual(outMulti?.chosenOptions, ['Add caching', 'Keep fallback']);
  assert.equal(outMulti?.customAnswer, 'Use bounded LRU');
  assert.equal(outMulti?.note, 'Roll out behind flag');

  // Decided custom Other only (no duplicate customAnswer)
  const decidedOtherOnly = makeApproval({
    kind: 'decision',
    state: 'decided',
    selected_options: [],
    decision_text: 'Defer to next milestone',
    decided_by: 'zane',
    decided_at: '2026-12-31T11:50:00Z',
  });
  const outOtherOnly = formatResolvedApprovalOutcome(decidedOtherOnly, { nowMs: NOW_MS });
  assert.equal(outOtherOnly?.summaryLine, 'Decided: Defer to next milestone · by zane · 10m ago');
  assert.equal(outOtherOnly?.customAnswer, null);

  // Legacy neutral decided non-decision approval never shows green/check
  const legacyDecided = makeApproval({
    kind: 'approval',
    state: 'decided',
    decision: 'Hold merge',
    decided_by: 'zane',
    decided_at: '2026-12-31T11:56:00Z',
  });
  const outLegacy = formatResolvedApprovalOutcome(legacyDecided, { nowMs: NOW_MS });
  assert.equal(outLegacy?.badgeLabel, 'Decided');
  assert.equal(outLegacy?.badgeTone, 'neutral');
  assert.equal(outLegacy?.badgeIcon, 'info');
  assert.equal(outLegacy?.summaryLine, 'Decided: Hold merge · by zane · 4m ago');

  // Approved (standard "Approve" avoids "Approved: Approve", custom command rule shows label)
  const approvedStd = makeApproval({
    state: 'approved',
    decision: 'Approve',
    decided_by: 'zane',
    decided_at: '2026-12-31T11:52:00Z',
  });
  const outAppStd = formatResolvedApprovalOutcome(approvedStd, { nowMs: NOW_MS });
  assert.equal(outAppStd?.badgeLabel, 'Approved');
  assert.equal(outAppStd?.badgeTone, 'success');
  assert.equal(outAppStd?.badgeIcon, 'check-circle');
  assert.equal(outAppStd?.summaryLine, 'Approved · by zane · 8m ago');

  const approvedCustom = makeApproval({
    state: 'approved',
    decision: 'Allow always: cargo test',
    decided_by: 'zane',
    decided_at: '2026-12-31T11:52:00Z',
  });
  assert.equal(
    formatResolvedApprovalOutcome(approvedCustom, { nowMs: NOW_MS })?.summaryLine,
    'Approved: Allow always: cargo test · by zane · 8m ago',
  );

  // Denied / rejected (both canonical 'rejected' and alias 'denied')
  const rejected = makeApproval({
    state: 'rejected',
    decision: 'Reject',
    decision_note: 'Wait for unit tests',
    decided_by: 'zane',
    decided_at: '2026-12-31T11:45:00Z',
  });
  const outRej = formatResolvedApprovalOutcome(rejected, { nowMs: NOW_MS });
  assert.equal(outRej?.badgeLabel, 'Denied');
  assert.equal(outRej?.badgeTone, 'danger');
  assert.equal(outRej?.badgeIcon, 'x-circle');
  assert.equal(outRej?.summaryLine, 'Denied · by zane · 15m ago');
  assert.equal(outRej?.note, 'Wait for unit tests');

  const deniedAlias = makeApproval({
    state: 'denied',
    decision: 'Block release',
    decided_by: 'alice',
    decided_at: '2026-12-31T11:45:00Z',
  });
  assert.equal(
    formatResolvedApprovalOutcome(deniedAlias, { nowMs: NOW_MS })?.summaryLine,
    'Denied: Block release · by alice · 15m ago',
  );

  // Auto-closed cancelled card promotes auto-cancel note cleanly with no duplicate note
  const autoClosed = makeApproval({
    state: 'cancelled',
    decided_by: 'bridge',
    decision_note: 'Auto-closed: PR #108 is already closed on GitHub.',
    decided_at: '2026-12-31T11:54:00Z',
  });
  const outAuto = formatResolvedApprovalOutcome(autoClosed, { nowMs: NOW_MS });
  assert.equal(outAuto?.badgeLabel, 'Cancelled');
  assert.equal(outAuto?.badgeTone, 'neutral');
  assert.equal(outAuto?.badgeIcon, 'x-circle');
  assert.equal(outAuto?.isAutoClosed, true);
  assert.equal(outAuto?.summaryLine, 'Auto-closed: PR #108 is already closed on GitHub · 6m ago');
  assert.equal(outAuto?.note, null);

  // Manual cancel falls back to updated_at
  const manualCancel = makeApproval({
    state: 'cancelled',
    decided_by: null,
    decided_at: null,
    updated_at: '2026-12-31T11:48:00Z',
  });
  const outCancel = formatResolvedApprovalOutcome(manualCancel, { nowMs: NOW_MS });
  assert.equal(outCancel?.isAutoClosed, false);
  assert.equal(outCancel?.summaryLine, 'Cancelled · 12m ago');
  assert.equal(getApprovalDisplayTimestamp(manualCancel), '2026-12-31T11:48:00Z');

  // Expired card
  const expired = makeApproval({
    state: 'expired',
    decided_by: null,
    decided_at: null,
    updated_at: '2026-12-31T11:00:00Z',
  });
  const outExp = formatResolvedApprovalOutcome(expired, { nowMs: NOW_MS });
  assert.equal(outExp?.badgeLabel, 'Expired');
  assert.equal(outExp?.badgeTone, 'warning');
  assert.equal(outExp?.badgeIcon, 'clock');
  assert.equal(outExp?.summaryLine, 'Expired without a decision · 1h ago');
});

test('classifyApprovalCardKind and emptyNeedsYouFilterMessage handle all combinations', () => {
  assert.equal(classifyApprovalCardKind({ kind: 'decision' }), 'decision');
  assert.equal(classifyApprovalCardKind({ kind: 'approval' }), 'approval');
  assert.equal(classifyApprovalCardKind({ kind: undefined }), 'approval');
  assert.equal(classifyApprovalCardKind({ kind: 'custom_other' }), 'other');
  assert.equal(approvalMatchesKindFilter({ kind: 'decision' }, 'all'), true);
  assert.equal(approvalMatchesKindFilter({ kind: 'decision' }, 'decision'), true);
  assert.equal(approvalMatchesKindFilter({ kind: 'decision' }, 'approval'), false);

  for (const st of NEEDS_YOU_STATUS_OPTIONS) {
    for (const k of NEEDS_YOU_KIND_OPTIONS) {
      const msg = emptyNeedsYouFilterMessage(st.id, k.id);
      assert.ok(msg.title.length > 0, `${st.id} x ${k.id} title`);
      assert.ok(msg.subtitle.length > 0, `${st.id} x ${k.id} subtitle`);
    }
  }
  const otherResolved = emptyNeedsYouFilterMessage('resolved', 'other');
  assert.match(otherResolved.subtitle, /Pending or All/i);
});

test('Needs You UI wiring preserves race guards, read-only resolved cards, and pending-only badges', () => {
  const nowScreen = readFileSync(new URL('../src/screens/now-screen.tsx', import.meta.url), 'utf8');
  assert.match(nowScreen, /BridgeFilterDropdown/);
  assert.match(nowScreen, /BridgeFilterActiveTags/);
  assert.match(nowScreen, /api\.listApprovals\(\{\s*project_slug:/);
  assert.match(nowScreen, /historyReqSeqRef/);
  assert.match(nowScreen, /activeProjectSlugRef/);
  assert.match(nowScreen, /buildProjectApprovalsFingerprint/);
  assert.match(nowScreen, /const totalNeedsYou = filteredNeedsYou\.pendingBadgeCount/);
  assert.match(nowScreen, /Reset to Pending/);

  const approvalCard = readFileSync(
    new URL('../src/components/approval-card.tsx', import.meta.url),
    'utf8',
  );
  assert.match(approvalCard, /formatResolvedApprovalOutcome/);
  assert.match(approvalCard, /getApprovalDisplayTimestamp/);
  // Interactive decision controls remain strictly gated on isPending
  assert.match(approvalCard, /\{isPending && canDecide \?/);

  const notificationBell = readFileSync(
    new URL('../src/components/notification-bell.tsx', import.meta.url),
    'utf8',
  );
  assert.match(notificationBell, /a\.state === 'pending'/);
});
