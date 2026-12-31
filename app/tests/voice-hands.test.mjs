// Run from the repo root: node --test app/tests/*.test.mjs
import assert from 'node:assert/strict';
import test from 'node:test';

import {
  describeHand,
  getAgentFloorState,
  getCallHands,
  shouldApplyCallSnapshot,
} from '../src/lib/voice-hands.ts';

function hand(agent_id, overrides = {}) {
  return {
    agent_id,
    state: 'raised',
    reason: 'router',
    request_id: `req-${agent_id}`,
    preview: 'The index is missing.',
    ready: false,
    stale: false,
    requested_at: '2026-12-31T10:00:00Z',
    raised_at: '2026-12-31T10:00:05Z',
    called_at: null,
    ...overrides,
  };
}

function agent(handle, left_at = null) {
  return { kind: 'agent', handle, left_at };
}

const call = (overrides = {}) => ({
  ended_at: null,
  participants: [agent('One'), agent('two'), agent('gone', '2026-12-31T10:00:00Z')],
  ...overrides,
});

test('a hub without a hand queue reads as everyone listening', () => {
  assert.deepEqual(getCallHands(call()), []);
  assert.equal(getAgentFloorState(call(), 'one'), 'listening');
});

test('hands keep the hub order and drop agents that left', () => {
  const hands = [hand('two'), hand('gone'), hand('one')];
  assert.deepEqual(
    getCallHands(call({ hands })).map((entry) => entry.agent_id),
    ['two', 'one'],
  );
  assert.deepEqual(getCallHands(call({ hands, ended_at: '2026-12-31T11:00:00Z' })), []);
});

test('each hand state has one floor state', () => {
  const state = (overrides) =>
    getAgentFloorState(call({ hands: [hand('one', overrides)] }), 'one');
  assert.equal(state({ state: 'drafting' }), 'thinking');
  assert.equal(state({ state: 'raised' }), 'hand_up');
  assert.equal(state({ state: 'called', ready: false }), 'thinking');
  assert.equal(state({ state: 'called', ready: true }), 'queued');
});

test('speaking comes from the hub or from what the app hears', () => {
  assert.equal(getAgentFloorState(call({ speaking: 'one' }), 'One'), 'speaking');
  assert.equal(getAgentFloorState(call(), 'one', true), 'speaking');
});

test('a queue row shows the preview, and says when it is stale', () => {
  assert.deepEqual(describeHand(hand('one')), {
    state: 'hand_up',
    note: 'The index is missing.',
    canCallOn: true,
  });
  assert.equal(describeHand(hand('one', { preview: '  ' })).note, 'Has something to add');
  assert.equal(describeHand(hand('one', { state: 'drafting' })).note, 'Preparing an answer');
  assert.match(describeHand(hand('one', { stale: true })).note, /moved on/);
  assert.equal(describeHand(hand('one', { state: 'called' })).canCallOn, false);
});

test('a REST call snapshot is skipped if a live SSE call_updated arrived in flight', () => {
  assert.equal(shouldApplyCallSnapshot(0, 0), true);
  assert.equal(shouldApplyCallSnapshot(3, 3), true);
  assert.equal(shouldApplyCallSnapshot(3, 4), false);
  assert.equal(shouldApplyCallSnapshot(0, 2), false);
});
