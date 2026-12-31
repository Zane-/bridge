// Run from the repo root: node --test app/tests/*.test.mjs
import assert from 'node:assert/strict';
import test from 'node:test';

import { sharingVoiceWith, voiceLabel, voiceSummary } from '../src/lib/agent-voices.ts';

function row(agent_id, overrides = {}) {
  return {
    agent_id,
    display_name: agent_id,
    voice_id: 'af_heart',
    source: 'assigned',
    unavailable: null,
    ...overrides,
  };
}

const data = (...agents) => ({ worker_connected: true, voices: ['af_heart'], agents });

test('a Kokoro voice reads as a name, accent and gender', () => {
  assert.equal(voiceLabel('af_heart'), 'Heart · US female');
  assert.equal(voiceLabel('bm_george'), 'George · British male');
  assert.equal(voiceLabel('fake-a'), 'fake-a');
  assert.equal(voiceLabel('xf_name'), 'xf_name');
});

test('agents sharing a voice are named', () => {
  const one = row('one');
  const all = data(one, row('two'), row('three', { voice_id: 'am_adam' }));
  assert.deepEqual(sharingVoiceWith(all, one), ['two']);
  assert.match(voiceSummary(all, one), /picked automatically · also two$/);
});

test('the summary says where the voice came from', () => {
  const chosen = row('one', { source: 'chosen' });
  assert.equal(voiceSummary(data(chosen), chosen), 'Heart · US female · chosen by you');
  const waiting = row('one', { voice_id: null, source: 'unknown' });
  assert.equal(voiceSummary(data(waiting), waiting), 'Waiting for the voice worker');
  const gone = row('one', { unavailable: 'bm_george' });
  assert.equal(
    voiceSummary(data(gone), gone),
    'George · British male is not available, using Heart · US female',
  );
});
