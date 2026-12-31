// Run from app/: node --test tests/*.test.mjs   (Node 22.18+ reads the .ts directly)
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

import {
  filterStalledItems,
  formatStalledBadgeLabel,
  formatStalledPanelHeading,
  formatStalledPrLabel,
  formatStallKindLabel,
  formatStallKindMeta,
  groupStalledItemsByMilestone,
  normalizeStalledItemsResponse,
  sortStalledItems,
  STALL_KIND_LABELS,
} from '../src/lib/stalled-items.ts';

function makeStalledItem(overrides = {}) {
  return {
    item_id: 'item-1',
    project_slug: 'alpha',
    milestone_id: 'ms-1',
    title: 'Implement queue watchdog',
    kind: 'expired_lease',
    summary: 'Claim lease expired 45m ago with no recent activity.',
    owner_id: 'worker-a',
    pr_number: 42,
    stale_since: '2026-12-30T14:00:00Z',
    recommended_action: 'Release or renew claim lease.',
    ...overrides,
  };
}

test('formatStallKindMeta and formatStallKindLabel map all 6 stall kinds and unknown fallback', () => {
  assert.deepEqual(STALL_KIND_LABELS, {
    expired_lease: 'Expired lease',
    quiet_in_progress: 'Quiet',
    approved_unmerged: 'Ready to merge',
    unaddressed_review_or_conflict: 'Needs fixes',
    awaiting_review: 'Awaiting review',
    stale_blocker_ref: 'Stale blocker',
  });

  assert.deepEqual(formatStallKindMeta('expired_lease'), {
    kind: 'expired_lease',
    label: 'Expired lease',
    tone: 'danger',
    icon: 'clock',
    severityRank: 0,
  });
  assert.deepEqual(formatStallKindMeta('unaddressed_review_or_conflict'), {
    kind: 'unaddressed_review_or_conflict',
    label: 'Needs fixes',
    tone: 'danger',
    icon: 'alert',
    severityRank: 1,
  });
  assert.deepEqual(formatStallKindMeta('approved_unmerged'), {
    kind: 'approved_unmerged',
    label: 'Ready to merge',
    tone: 'warning',
    icon: 'code-branch',
    severityRank: 2,
  });
  assert.deepEqual(formatStallKindMeta('awaiting_review'), {
    kind: 'awaiting_review',
    label: 'Awaiting review',
    tone: 'warning',
    icon: 'code-branch',
    severityRank: 3,
  });
  assert.deepEqual(formatStallKindMeta('stale_blocker_ref'), {
    kind: 'stale_blocker_ref',
    label: 'Stale blocker',
    tone: 'warning',
    icon: 'alert',
    severityRank: 4,
  });
  assert.deepEqual(formatStallKindMeta('quiet_in_progress'), {
    kind: 'quiet_in_progress',
    label: 'Quiet',
    tone: 'warning',
    icon: 'clock',
    severityRank: 5,
  });

  assert.equal(formatStallKindLabel('expired_lease'), 'Expired lease');
  assert.equal(formatStallKindLabel('quiet_in_progress'), 'Quiet');
  assert.equal(formatStallKindLabel('approved_unmerged'), 'Ready to merge');
  assert.equal(formatStallKindLabel('unaddressed_review_or_conflict'), 'Needs fixes');
  assert.equal(formatStallKindLabel('awaiting_review'), 'Awaiting review');
  assert.equal(formatStallKindLabel('stale_blocker_ref'), 'Stale blocker');

  // Forward-compatible fallback if a newer hub introduces another kind.
  assert.deepEqual(formatStallKindMeta('future_stall_kind'), {
    kind: 'unknown',
    label: 'Stalled',
    tone: 'warning',
    icon: 'alert',
    severityRank: 99,
  });
});

test('panel heading, stalled badge, and PR label helpers handle edge cases cleanly', () => {
  assert.equal(formatStalledPanelHeading(3), 'Stalled items (3)');
  assert.equal(formatStalledPanelHeading(0), 'Stalled items (0)');
  assert.equal(formatStalledPanelHeading(-2), 'Stalled items (0)');

  assert.equal(formatStalledBadgeLabel(2), '2 stalled');
  assert.equal(formatStalledBadgeLabel(0), '');
  assert.equal(formatStalledBadgeLabel(-1), '');

  assert.equal(formatStalledPrLabel(128), '#128');
  assert.equal(formatStalledPrLabel(null), null);
  assert.equal(formatStalledPrLabel(undefined), null);
  assert.equal(formatStalledPrLabel(0), null);
  assert.equal(formatStalledPrLabel(-5), null);
});

test('sortStalledItems orders by urgency rank, oldest stale_since first, then item_id', () => {
  const quiet = makeStalledItem({
    item_id: 'item-quiet',
    kind: 'quiet_in_progress',
    stale_since: '2026-12-30T10:00:00Z',
  });
  const approved = makeStalledItem({
    item_id: 'item-approved',
    kind: 'approved_unmerged',
    stale_since: '2026-12-30T11:00:00Z',
  });
  const expiredNewer = makeStalledItem({
    item_id: 'item-exp-b',
    kind: 'expired_lease',
    stale_since: '2026-12-30T13:00:00Z',
  });
  const expiredOlder = makeStalledItem({
    item_id: 'item-exp-a',
    kind: 'expired_lease',
    stale_since: '2026-12-30T12:00:00Z',
  });
  const needsFixes = makeStalledItem({
    item_id: 'item-fixes',
    kind: 'unaddressed_review_or_conflict',
    stale_since: '2026-12-30T09:00:00Z',
  });

  const sorted = sortStalledItems([quiet, approved, expiredNewer, needsFixes, expiredOlder]);
  assert.deepEqual(
    sorted.map((s) => s.item_id),
    ['item-exp-a', 'item-exp-b', 'item-fixes', 'item-approved', 'item-quiet'],
  );
});

test('normalizeStalledItemsResponse gracefully handles non-arrays and malformed entries', () => {
  assert.deepEqual(normalizeStalledItemsResponse(null), []);
  assert.deepEqual(normalizeStalledItemsResponse(undefined), []);
  assert.deepEqual(normalizeStalledItemsResponse({ error: 'not found' }), []);

  const normalized = normalizeStalledItemsResponse([
    null,
    { item_id: '   ', title: 'Missing id' },
    { item_id: 'item-no-title' },
    {
      item_id: ' item-ok ',
      project_slug: ' alpha ',
      milestone_id: '  ',
      title: 'Valid stalled item',
      kind: 'approved_unmerged',
      summary: 'Approved for 3h',
      owner_id: ' worker-b ',
      pr_number: 77,
      stale_since: '2026-12-30T11:00:00Z',
      recommended_action: 'Merge PR #77',
    },
  ]);

  assert.deepEqual(normalized, [
    {
      item_id: 'item-ok',
      project_slug: 'alpha',
      milestone_id: null,
      title: 'Valid stalled item',
      kind: 'approved_unmerged',
      summary: 'Approved for 3h',
      owner_id: 'worker-b',
      pr_number: 77,
      stale_since: '2026-12-30T11:00:00Z',
      recommended_action: 'Merge PR #77',
    },
  ]);
});

test('groupStalledItemsByMilestone separates scheduled milestones, unscheduled items, and counts', () => {
  const items = [
    makeStalledItem({ item_id: 'item-1', milestone_id: 'ms-1', kind: 'quiet_in_progress' }),
    makeStalledItem({ item_id: 'item-2', milestone_id: 'ms-1', kind: 'expired_lease' }),
    makeStalledItem({ item_id: 'item-3', milestone_id: 'ms-2', kind: 'approved_unmerged' }),
    makeStalledItem({ item_id: 'item-4', milestone_id: null, kind: 'stale_blocker_ref' }),
    makeStalledItem({ item_id: 'item-5', milestone_id: '   ', kind: 'unaddressed_review_or_conflict' }),
  ];

  const grouped = groupStalledItemsByMilestone(items);
  assert.deepEqual(grouped.countByMilestoneId, { 'ms-1': 2, 'ms-2': 1 });
  assert.deepEqual(
    grouped.byMilestoneId['ms-1'].map((i) => i.item_id),
    ['item-2', 'item-1'],
  );
  assert.deepEqual(
    grouped.byMilestoneId['ms-2'].map((i) => i.item_id),
    ['item-3'],
  );
  assert.deepEqual(
    grouped.unscheduled.map((i) => i.item_id),
    ['item-5', 'item-4'],
  );
});

test('filterStalledItems filters by project, milestone, unscheduled flag, kind, and query', () => {
  const items = [
    makeStalledItem({
      item_id: 'item-a1',
      project_slug: 'alpha',
      milestone_id: 'ms-1',
      title: 'Fix auth retry',
      kind: 'expired_lease',
      owner_id: 'worker-a',
      pr_number: 101,
    }),
    makeStalledItem({
      item_id: 'item-a2',
      project_slug: 'alpha',
      milestone_id: 'ms-2',
      title: 'Merge cache cleanup',
      kind: 'approved_unmerged',
      owner_id: 'worker-b',
      pr_number: 205,
    }),
    makeStalledItem({
      item_id: 'item-a3',
      project_slug: 'alpha',
      milestone_id: null,
      title: 'Unblock release checklist',
      kind: 'stale_blocker_ref',
      owner_id: null,
      pr_number: null,
    }),
    makeStalledItem({
      item_id: 'item-b1',
      project_slug: 'beta',
      milestone_id: 'ms-1',
      title: 'Other project work',
      kind: 'expired_lease',
      owner_id: 'worker-a',
      pr_number: 303,
    }),
  ];

  assert.deepEqual(
    filterStalledItems(items, { projectSlug: 'alpha' }).map((i) => i.item_id),
    ['item-a1', 'item-a2', 'item-a3'],
  );

  assert.deepEqual(
    filterStalledItems(items, { projectSlug: 'alpha', milestoneId: 'ms-2' }).map((i) => i.item_id),
    ['item-a2'],
  );

  assert.deepEqual(
    filterStalledItems(items, { projectSlug: 'alpha', unscheduledOnly: true }).map((i) => i.item_id),
    ['item-a3'],
  );

  assert.deepEqual(
    filterStalledItems(items, {
      projectSlug: 'alpha',
      kinds: ['approved_unmerged', 'stale_blocker_ref'],
    }).map((i) => i.item_id),
    ['item-a2', 'item-a3'],
  );

  // Query matches PR number, owner, title, and formatted kind label.
  assert.deepEqual(
    filterStalledItems(items, { projectSlug: 'alpha', query: '#205' }).map((i) => i.item_id),
    ['item-a2'],
  );
  assert.deepEqual(
    filterStalledItems(items, { projectSlug: 'alpha', query: 'worker-a' }).map((i) => i.item_id),
    ['item-a1'],
  );
  assert.deepEqual(
    filterStalledItems(items, { projectSlug: 'alpha', query: 'ready to merge' }).map((i) => i.item_id),
    ['item-a2'],
  );
  assert.deepEqual(
    filterStalledItems(items, { projectSlug: 'alpha', query: 'checklist' }).map((i) => i.item_id),
    ['item-a3'],
  );
});

test('API client, MilestoneEditorModal, BoardScreen, and RoadmapView wire auto_drive and stalled items cleanly', () => {
  const apiSrc = readFileSync(new URL('../src/lib/api.ts', import.meta.url), 'utf8');
  assert.match(apiSrc, /listStalledItems:/);
  assert.match(apiSrc, /\/api\/stalled/);

  const modalSrc = readFileSync(
    new URL('../src/components/milestone-editor-modal.tsx', import.meta.url),
    'utf8',
  );
  assert.match(modalSrc, /const isAdmin = caller\?\.role === 'admin';/);
  assert.match(modalSrc, /BridgeSwitch/);
  assert.match(modalSrc, /Autonomous drive/);
  assert.match(
    modalSrc,
    /Automatically hand out ready tasks and nudge stalled work under work-queue guardrails\./,
  );
  assert.match(modalSrc, /auto_drive:\s*autoDrive/);

  // Only hub owner/admin renders the Autonomous drive switch.
  const autoDriveSection = modalSrc.match(
    /\{isAdmin \? \(\s*<View[\s\S]*?Autonomous drive[\s\S]*?<BridgeSwitch[\s\S]*?accessibilityLabel="Autonomous drive"[\s\S]*?\/>\s*<\/View>\s*\) : null\}/,
  );
  assert.ok(
    autoDriveSection,
    'expected Autonomous drive switch block to be gated behind {isAdmin ? (...) : null}',
  );

  // Both updateMilestone and createMilestone omit auto_drive unless caller is hub owner/admin.
  const updateCall = modalSrc.match(/await updateMilestone\([\s\S]*?\}\);/);
  assert.ok(updateCall, 'expected updateMilestone call in handleSave');
  assert.match(updateCall[0], /\.\.\.\(isAdmin \? \{ auto_drive: autoDrive \} : \{\}\)/);
  assert.doesNotMatch(updateCall[0], /^\s*auto_drive\s*:/m);

  const createCall = modalSrc.match(/await createMilestone\([\s\S]*?\}\);/);
  assert.ok(createCall, 'expected createMilestone call in handleSave');
  assert.match(createCall[0], /\.\.\.\(isAdmin \? \{ auto_drive: autoDrive \} : \{\}\)/);
  assert.doesNotMatch(createCall[0], /^\s*auto_drive\s*:/m);

  const boardSrc = readFileSync(
    new URL('../src/screens/board-screen.tsx', import.meta.url),
    'utf8',
  );
  assert.match(boardSrc, /api\.listStalledItems/);
  assert.match(boardSrc, /stalledItems=\{stalledItems\}/);
  assert.match(boardSrc, /onRefreshStalled=/);

  const roadmapSrc = readFileSync(
    new URL('../src/components/roadmap-view.tsx', import.meta.url),
    'utf8',
  );
  assert.match(roadmapSrc, /StalledItemsPanel/);
  assert.match(roadmapSrc, /m\.auto_drive/);
  assert.match(roadmapSrc, /label="Auto-drive"/);
  assert.match(roadmapSrc, /formatStalledBadgeLabel\(milestoneStalledCount\)/);
});
