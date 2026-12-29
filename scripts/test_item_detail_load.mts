import assert from 'node:assert/strict';
import test from 'node:test';

import {
  classifyItemLoadError,
  createItemNoteDrafts,
  describeLoadError,
  itemNoteDraftKey,
} from '../app/src/lib/item-detail-load.ts';

function apiError(status: number, message: string): Error {
  return Object.assign(new Error(message), { status });
}

test('only a 404 is reported as a missing item', () => {
  assert.deepEqual(classifyItemLoadError(apiError(404, "not found: work item 'x'")), {
    kind: 'not_found',
  });
  for (const status of [403, 408, 429, 500, 502, 503]) {
    assert.equal(classifyItemLoadError(apiError(status, 'nope')).kind, 'error', String(status));
  }
  assert.equal(classifyItemLoadError(new TypeError('Failed to fetch')).kind, 'error');
  assert.equal(classifyItemLoadError(undefined).kind, 'error');
});

test('load errors keep the hub message and hide proxy pages and fetch internals', () => {
  assert.equal(describeLoadError(apiError(500, 'database is locked')), 'database is locked (500)');
  assert.equal(describeLoadError(apiError(500, 'Request failed (500)')), 'Request failed (500)');
  assert.equal(
    describeLoadError(apiError(502, '<!DOCTYPE html><html>Bad gateway</html>')),
    'Request failed (502)',
  );
  assert.equal(describeLoadError(apiError(500, 'x'.repeat(5000))), 'Request failed (500)');
  assert.match(describeLoadError(new Error('signal is aborted')), /^Could not reach the hub/);
});

test('note drafts stay with the item and viewer they were written for', () => {
  const drafts = createItemNoteDrafts();
  const a = itemNoteDraftKey('zoe', 'item-a');
  const b = itemNoteDraftKey('zoe', 'item-b');
  drafts.set(a, 'note for A');
  assert.equal(drafts.get(b), '');
  drafts.set(b, 'note for B');
  drafts.set(b, '');
  assert.equal(drafts.get(a), 'note for A');
  assert.equal(drafts.get(b), '');
  assert.equal(drafts.get(itemNoteDraftKey('sam', 'item-a')), '');
});

test('every open copy of an item hears about its draft changing, until it unsubscribes', () => {
  const drafts = createItemNoteDrafts();
  let calls = 0;
  const stop = drafts.subscribe(() => {
    calls += 1;
  });
  drafts.set('k', 'one');
  drafts.set('k', 'one');
  drafts.set('k', (prev) => `${prev} two`);
  assert.equal(drafts.get('k'), 'one two');
  assert.equal(calls, 2);
  stop();
  drafts.set('k', '');
  assert.equal(calls, 2);
});
