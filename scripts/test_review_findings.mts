import assert from 'node:assert/strict';
import test from 'node:test';

import {
  countOpenFindings,
  findingState,
  newerReview,
  openFindingsLabel,
} from '../app/src/lib/review-findings.ts';

const finding = { severity: 'low', file_line: 'a.ts:1', summary: 'x' } as const;
const at = (index: number, state: 'open' | 'fixed' | 'dismissed', updated_at: string) => ({
  index,
  state,
  updated_by: 'opus',
  updated_at,
});

test('findings are open until marked, and reopening counts them again', () => {
  // A hub from before findings were tracked sends no updates at all.
  const untouched = { findings: [finding, finding] };
  const tracked = {
    findings: [finding, finding, finding],
    finding_updates: [
      at(0, 'fixed', '2026-12-29T06:00:00Z'),
      at(1, 'dismissed', '2026-12-29T06:00:00Z'),
      at(2, 'open', '2026-12-29T06:00:00Z'),
    ],
  };
  assert.equal(findingState(untouched, 0), 'open');
  assert.equal(findingState(tracked, 1), 'dismissed');
  assert.equal(countOpenFindings([untouched, tracked]), 3);
  assert.equal(countOpenFindings([]), 0);
});

test('a stale copy of a review never replaces a newer one', () => {
  const stale = { findings: [finding] };
  const fixed = { findings: [finding], finding_updates: [at(0, 'fixed', '2026-12-29T06:00:00Z')] };
  const reopened = {
    findings: [finding],
    finding_updates: [at(0, 'open', '2026-12-29T06:00:00.5Z')],
  };
  assert.equal(newerReview(undefined, stale), stale);
  assert.equal(newerReview(fixed, stale), fixed);
  assert.equal(newerReview(stale, fixed), fixed);
  assert.equal(newerReview(fixed, reopened), reopened);
  assert.equal(newerReview(reopened, fixed), reopened);
});

test('the label agrees with the count', () => {
  assert.equal(openFindingsLabel(1), '1 open finding');
  assert.equal(openFindingsLabel(3), '3 open findings');
});
