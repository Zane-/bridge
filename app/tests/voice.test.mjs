// Run from the repo root: node --test app/tests/*.test.mjs   (Node 22.18+ reads the .ts directly)
import assert from 'node:assert/strict';
import test from 'node:test';

import {
  DEFAULT_AUDIO_CAPTURE_OPTIONS,
  countOpenProposals,
  formatCallDuration,
  formatUtteranceOffset,
  getActiveCallForProject,
  getActiveSpeakerLine,
  getCallHealthSummary,
  isCallParticipantPresent,
  lastTranscriptSeq,
  mergeCallCaption,
  mergeSavedTranscript,
  splitRedactedSegments,
  upsertCall,
  upsertCallProposal,
} from '../src/lib/voice.ts';

function line(overrides = {}) {
  return {
    seq: null,
    call_id: 'call-1',
    project_slug: 'bridge',
    utterance_id: 'u-1',
    speaker: 'zane',
    kind: 'human',
    text: 'hello',
    started_at_ms: 1000,
    final: false,
    interrupted: false,
    ...overrides,
  };
}

function proposal(overrides = {}) {
  return {
    id: 'p-1',
    call_id: 'call-1',
    project_slug: 'bridge',
    kind: 'task',
    title: 'Initial',
    description: '',
    proposed_by: 'opus-mac',
    proposed_by_kind: 'agent',
    version: 1,
    state: 'proposed',
    feedback: null,
    feedback_by: null,
    item_id: null,
    decided_by: null,
    created_at: '2026-12-30T10:00:00Z',
    updated_at: '2026-12-30T10:00:00Z',
    ...overrides,
  };
}

test('default audio capture enables echo cancellation and noise suppression', () => {
  assert.deepEqual(DEFAULT_AUDIO_CAPTURE_OPTIONS, {
    echoCancellation: true,
    noiseSuppression: true,
  });
});

test('mergeCallCaption replaces matching (kind, speaker, utterance_id) case-insensitively', () => {
  let lines = [];
  lines = mergeCallCaption(lines, line({ text: 'hel' }));
  lines = mergeCallCaption(lines, line({ speaker: 'Zane', text: 'hello world' }));
  assert.equal(lines.length, 1);
  assert.equal(lines[0].text, 'hello world');
});

test('mergeCallCaption keeps distinct utterances for same id across human and agent', () => {
  let lines = [];
  lines = mergeCallCaption(lines, line({ kind: 'human', speaker: 'zane', utterance_id: 'u-1' }));
  lines = mergeCallCaption(lines, line({ kind: 'agent', speaker: 'zane', utterance_id: 'u-1' }));
  assert.equal(lines.length, 2);
});

test('mergeCallCaption clears provisional utterance when empty final arrives', () => {
  let lines = [line({ text: 'um' })];
  lines = mergeCallCaption(lines, line({ text: '   ', final: true }));
  assert.equal(lines.length, 0);
});

test('mergeCallCaption ignores stale non-final caption after saved final line', () => {
  let lines = [line({ seq: 5, text: 'done', final: true })];
  lines = mergeCallCaption(lines, line({ seq: null, text: 'stale partial', final: false }));
  assert.equal(lines.length, 1);
  assert.equal(lines[0].seq, 5);
  assert.equal(lines[0].text, 'done');
  assert.equal(lines[0].final, true);
});

test('mergeSavedTranscript keeps active non-final captions after saved lines', () => {
  const existing = [
    line({ seq: 1, utterance_id: 'u-1', text: 'first', final: true, started_at_ms: 100 }),
    line({ seq: null, utterance_id: 'u-live', text: 'still speaking', final: false, started_at_ms: 9000 }),
  ];
  const saved = [
    line({ seq: 2, utterance_id: 'u-2', text: 'second', final: true, started_at_ms: 3000 }),
  ];
  const merged = mergeSavedTranscript(existing, saved);
  assert.deepEqual(
    merged.map((l) => l.utterance_id),
    ['u-1', 'u-2', 'u-live'],
  );
  assert.equal(lastTranscriptSeq(merged), 2);
  assert.equal(getActiveSpeakerLine(merged)?.utterance_id, 'u-live');
});

test('upsertCallProposal keeps highest version when events arrive out of order', () => {
  let list = [];
  list = upsertCallProposal(list, proposal({ version: 3, title: 'v3', state: 'revising' }));
  list = upsertCallProposal(list, proposal({ version: 2, title: 'v2', state: 'proposed' }));
  assert.equal(list.length, 1);
  assert.equal(list[0].version, 3);
  assert.equal(list[0].title, 'v3');
  list = upsertCallProposal(list, proposal({ version: 4, title: 'v4', state: 'approved', item_id: 'abc' }));
  assert.equal(list[0].version, 4);
  assert.equal(list[0].state, 'approved');
  assert.equal(countOpenProposals(list), 0);
});

test('countOpenProposals counts proposed and revising only', () => {
  const list = [
    proposal({ id: '1', state: 'proposed' }),
    proposal({ id: '2', state: 'revising' }),
    proposal({ id: '3', state: 'approved' }),
    proposal({ id: '4', state: 'denied' }),
  ];
  assert.equal(countOpenProposals(list), 2);
});

test('upsertCall and getActiveCallForProject track running calls per project', () => {
  const ended = {
    id: 'c-old',
    project_slug: 'bridge',
    title: 'Old',
    started_by: 'zane',
    started_at: '2026-12-30T08:00:00Z',
    ended_at: '2026-12-30T08:30:00Z',
    ended_by: 'zane',
    participants: [],
  };
  const live = {
    id: 'c-live',
    project_slug: 'bridge',
    title: 'Live',
    started_by: 'zane',
    started_at: '2026-12-30T09:00:00Z',
    ended_at: null,
    ended_by: null,
    participants: [
      { handle: 'zane', kind: 'human', joined_at: '2026-12-30T09:00:00Z', left_at: null },
      { handle: 'opus-mac', kind: 'agent', joined_at: '2026-12-30T09:01:00Z', left_at: '2026-12-30T09:05:00Z' },
    ],
    health: { worker: 'ok', stt: 'down', tts: 'ok' },
  };
  const calls = upsertCall([ended], live);
  assert.equal(calls[0].id, 'c-live');
  assert.equal(getActiveCallForProject(calls, 'bridge')?.id, 'c-live');
  assert.equal(getActiveCallForProject(calls, 'other'), null);
  assert.equal(isCallParticipantPresent(live, 'Zane', 'human'), true);
  assert.equal(isCallParticipantPresent(live, 'opus-mac', 'agent'), false);
  assert.deepEqual(getCallHealthSummary(live), {
    anyDown: true,
    label: 'STT down',
    downServices: ['stt'],
  });
});

test('duration and redacted segment formatting helpers', () => {
  assert.equal(
    formatCallDuration('2026-12-30T10:00:00Z', '2026-12-30T10:02:05Z'),
    '02:05',
  );
  assert.equal(formatUtteranceOffset(3_661_000), '1:01:01');
  assert.deepEqual(splitRedactedSegments('key [REDACTED] ok [REDACTED]'), [
    { text: 'key ', redacted: false },
    { text: '[REDACTED]', redacted: true },
    { text: ' ok ', redacted: false },
    { text: '[REDACTED]', redacted: true },
  ]);
});
