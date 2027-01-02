// Run from app/: node --test tests/*.test.mjs
import assert from 'node:assert/strict';
import test from 'node:test';

import {
  canActOnPrItem,
  formatTerminalPrStatus,
  isPrClosed,
  isPrMerged,
  isTerminalPr,
  prHeaderBadgeSpec,
  reconcileTerminalReviewSummary,
} from '../src/lib/pr-lifecycle.ts';

function sampleSummary(overrides = {}) {
  return {
    review_status: 'Ready to merge',
    review_bucket: 'ready',
    review_marks: {
      gemini: { state: 'approved', label: 'Approved', stale: false },
      claude: { state: 'author', label: 'Author', stale: false },
      checks: { state: 'approved', label: 'Passing', stale: false },
    },
    head_sha: '1354659e00000000000000000000000000000000',
    is_draft: false,
    merge_gate_passed: true,
    gate_blockers: [],
    next_actor: 'Merge ready',
    last_reviewed_sha: '1354659e00000000000000000000000000000000',
    ...overrides,
  };
}

test('merged PR kept open for unchecked ACs never reports Ready to merge or allows PR actions', () => {
  const item = {
    project_slug: 'bridge',
    status: 'ready',
    pr_number: 267,
    pr_state: 'merged',
    acceptance_criteria: [
      { id: 'ac-1', text: 'Ship PR actions', done: true },
      { id: 'ac-2', text: 'Manual QA', done: false },
    ],
  };

  assert.equal(isPrMerged(item), true);
  assert.equal(isPrClosed(item), false);
  assert.equal(isTerminalPr(item), true);
  assert.equal(formatTerminalPrStatus(item), 'PR merged · 1 AC remaining');
  assert.deepEqual(prHeaderBadgeSpec(item), { label: '#267 · Merged', tone: 'success' });
  assert.equal(canActOnPrItem(item, { role: 'admin', approves_in: [] }), false);

  const reconciled = reconcileTerminalReviewSummary(item, sampleSummary());
  assert.equal(reconciled.review_status, 'PR merged · 1 AC remaining');
  assert.equal(reconciled.merge_gate_passed, false);
  assert.equal(reconciled.next_actor, null);
  assert.deepEqual(reconciled.gate_blockers, []);
  assert.equal(reconciled.is_draft, false);
  assert.equal(reconciled.review_marks.gemini.label, 'Approved');
});

test('plural unchecked ACs and zero unchecked ACs format cleanly for merged PRs', () => {
  const twoAcs = {
    status: 'in_progress',
    pr_number: 289,
    pr_state: 'merged',
    acceptance_criteria: [
      { id: 'ac-1', text: 'One', done: false },
      { id: 'ac-2', text: 'Two', done: false },
    ],
  };
  assert.equal(formatTerminalPrStatus(twoAcs), 'PR merged · 2 ACs remaining');

  const allDone = {
    status: 'in_progress',
    pr_number: 290,
    pr_state: 'merged',
    acceptance_criteria: [{ id: 'ac-1', text: 'One', done: true }],
  };
  assert.equal(formatTerminalPrStatus(allDone), 'PR merged');

  const mergedItem = {
    status: 'merged',
    pr_number: 290,
    pr_state: 'merged',
    acceptance_criteria: [],
  };
  assert.equal(formatTerminalPrStatus(mergedItem), 'Merged');
  assert.deepEqual(prHeaderBadgeSpec(mergedItem), { label: '#290', tone: 'success' });
});

test('closed PR clears stale merge gate and blocks PR actions', () => {
  const closedPr = {
    project_slug: 'bridge',
    status: 'in_progress',
    pr_number: 305,
    pr_state: 'closed',
    acceptance_criteria: [],
  };

  assert.equal(isPrMerged(closedPr), false);
  assert.equal(isPrClosed(closedPr), true);
  assert.equal(isTerminalPr(closedPr), true);
  assert.equal(formatTerminalPrStatus(closedPr), 'PR closed');
  assert.deepEqual(prHeaderBadgeSpec(closedPr), { label: '#305 · Closed', tone: 'muted' });
  assert.equal(canActOnPrItem(closedPr, { role: 'admin', approves_in: [] }), false);

  const reconciled = reconcileTerminalReviewSummary(
    closedPr,
    sampleSummary({ is_draft: true, gate_blockers: ['PR is still a draft'] }),
  );
  assert.equal(reconciled.review_status, 'PR closed');
  assert.equal(reconciled.merge_gate_passed, false);
  assert.equal(reconciled.is_draft, false);
  assert.deepEqual(reconciled.gate_blockers, []);
  assert.equal(reconciled.next_actor, null);
});

test('open PR keeps server review summary and permits owner/project-admin PR actions', () => {
  const openPr = {
    project_slug: 'bridge',
    status: 'approved',
    pr_number: 315,
    pr_state: 'open',
    acceptance_criteria: [],
  };

  assert.equal(isTerminalPr(openPr), false);
  assert.equal(formatTerminalPrStatus(openPr), null);
  assert.deepEqual(prHeaderBadgeSpec(openPr), { label: '#315', tone: 'accent' });
  assert.equal(canActOnPrItem(openPr, { role: 'admin', approves_in: [] }), true);
  assert.equal(canActOnPrItem(openPr, { role: 'agent', approves_in: ['bridge'] }), true);
  assert.equal(canActOnPrItem(openPr, { role: 'agent', approves_in: ['other'] }), false);

  const summary = sampleSummary();
  assert.strictEqual(reconcileTerminalReviewSummary(openPr, summary), summary);
});
