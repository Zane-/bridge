// Run from the repo root: node --test app/tests/*.test.mjs   (Node 22.18+ reads the .ts directly)
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

import {
  approvalDraftKey,
  clearApprovalDraft,
  EMPTY_APPROVAL_DRAFT,
  MAX_APPROVAL_DRAFTS,
  readApprovalDraft,
  subscribeApprovalDrafts,
  updateApprovalDraft,
} from '../src/lib/approval-drafts.ts';

test('a draft outlives the card that wrote it', () => {
  const key = approvalDraftKey('sam', 'apr-1');
  const unsubscribe = subscribeApprovalDrafts(() => {});
  updateApprovalDraft(key, () => ({ note: 'half typed', selectedLabels: ['Fast'] }));
  unsubscribe(); // the card scrolled away
  assert.equal(readApprovalDraft(key).note, 'half typed');
  assert.deepEqual(readApprovalDraft(key).selectedLabels, ['Fast']);
  clearApprovalDraft(key);
  assert.equal(readApprovalDraft(key), EMPTY_APPROVAL_DRAFT);
});

test('drafts stay with their request and their viewer', () => {
  updateApprovalDraft(approvalDraftKey('sam', 'apr-2'), () => ({ note: 'mine' }));
  assert.equal(readApprovalDraft(approvalDraftKey('sam', 'apr-3')).note, '');
  assert.equal(readApprovalDraft(approvalDraftKey('alex', 'apr-2')).note, '');
  clearApprovalDraft(approvalDraftKey('sam', 'apr-2'));
});

test('every mounted copy of a card hears about a change', () => {
  const key = approvalDraftKey('sam', 'apr-4');
  let calls = 0;
  const stop = subscribeApprovalDrafts(() => (calls += 1));
  updateApprovalDraft(key, () => ({ note: 'a' }));
  clearApprovalDraft(key);
  clearApprovalDraft(key); // nothing left to clear, so nothing to announce
  stop();
  updateApprovalDraft(key, () => ({ note: 'b' }));
  assert.equal(calls, 2);
  clearApprovalDraft(key);
});

test('the least recently edited draft is dropped first', () => {
  const key = (i) => approvalDraftKey('sam', `apr-cap-${i}`);
  for (let i = 0; i < MAX_APPROVAL_DRAFTS; i += 1) {
    updateApprovalDraft(key(i), () => ({ note: String(i) }));
  }
  updateApprovalDraft(key(0), () => ({ note: 'edited again' }));
  updateApprovalDraft(key('new'), () => ({ note: 'new' }));
  assert.equal(readApprovalDraft(key(0)).note, 'edited again');
  assert.equal(readApprovalDraft(key(1)), EMPTY_APPROVAL_DRAFT);
});

test('the approval card keeps answers in the draft store, not in component state', () => {
  const card = readFileSync(new URL('../src/components/approval-card.tsx', import.meta.url), 'utf8');
  assert.match(card, /useSyncExternalStore\(subscribeApprovalDrafts/);
  assert.doesNotMatch(card, /const \[(note|selectedLabels|otherSelected|otherText)\b.*useState/);
});
