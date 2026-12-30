// Run from the repo root: node --test app/tests/*.test.mjs   (Node 22.18+ reads the .ts directly)
import assert from 'node:assert/strict';
import test from 'node:test';

import {
  CAPTION_STALE_MS,
  DEFAULT_AUDIO_CAPTURE_OPTIONS,
  countOpenProposals,
  dropNonFinalCaptions,
  fetchTranscriptPages,
  formatCallDuration,
  formatUtteranceOffset,
  getActiveCallForProject,
  getActiveSpeakerLine,
  getCallHealthSummary,
  getDisclosureSummary,
  hasAgentLeftCall,
  hasProposalVersionDrift,
  isCallParticipantPresent,
  isDefiniteVoiceUnavailable,
  isVoiceRouteDisabledStatus,
  lastTranscriptSeq,
  mergeCallCaption,
  mergeSavedTranscript,
  pruneStaleLiveCaptions,
  reconcileCallLiveCaptions,
  splitRedactedSegments,
  upsertCall,
  upsertCallProposal,
  utteranceKey,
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

test('fetchTranscriptPages recovers earlier lines when a live caption arrived first', async () => {
  // Simulate live caption seq=5 arriving before any REST load (fetchedSeq is still 0).
  const liveFirst = [line({ seq: 5, utterance_id: 'u-5', text: 'line 5', final: true, started_at_ms: 5000 })];
  const calls = [];
  const serverLines = [1, 2, 3, 4, 5].map((n) =>
    line({ seq: n, utterance_id: `u-${n}`, text: `line ${n}`, final: true, started_at_ms: n * 1000 }),
  );
  const result = await fetchTranscriptPages(
    async ({ after, limit }) => {
      calls.push({ after, limit });
      return serverLines.filter((l) => (after ? l.seq > after : true)).slice(0, limit);
    },
    0,
    500,
  );
  assert.deepEqual(calls, [{ after: undefined, limit: 500 }]);
  assert.equal(result.fetchedSeq, 5);
  const merged = mergeSavedTranscript(liveFirst, result.lines);
  assert.deepEqual(
    merged.map((l) => l.seq),
    [1, 2, 3, 4, 5],
  );
});

test('fetchTranscriptPages starts from contiguous fetchedSeq on reconnect despite higher live seq', async () => {
  const calls = [];
  const serverLines = [9, 10, 11, 12].map((n) =>
    line({ seq: n, utterance_id: `u-${n}`, text: `line ${n}`, final: true, started_at_ms: n * 1000 }),
  );
  const result = await fetchTranscriptPages(
    async ({ after, limit }) => {
      calls.push({ after, limit });
      return serverLines.filter((l) => l.seq > (after ?? 0)).slice(0, limit);
    },
    8,
    500,
  );
  assert.deepEqual(calls, [{ after: 8, limit: 500 }]);
  assert.equal(result.fetchedSeq, 12);
  assert.deepEqual(
    result.lines.map((l) => l.seq),
    [9, 10, 11, 12],
  );
});

test('fetchTranscriptPages paginates across multiple 500-line pages and guards cursor stalls', async () => {
  const total = 1012;
  const serverLines = Array.from({ length: total }, (_, idx) =>
    line({ seq: idx + 1, utterance_id: `u-${idx + 1}`, text: `l${idx + 1}`, final: true }),
  );
  const result = await fetchTranscriptPages(
    async ({ after, limit }) =>
      serverLines.filter((l) => l.seq > (after ?? 0)).slice(0, limit),
    0,
    500,
  );
  assert.equal(result.lines.length, total);
  assert.equal(result.fetchedSeq, total);

  // Guard against infinite loop if a server keeps returning the same seq.
  let attempts = 0;
  const stalled = await fetchTranscriptPages(
    async () => {
      attempts += 1;
      return [line({ seq: 3, utterance_id: 'dup', final: true }), line({ seq: 3, utterance_id: 'dup2', final: true })];
    },
    3,
    2,
  );
  assert.equal(attempts, 1);
  assert.equal(stalled.fetchedSeq, 3);
});

test('dropNonFinalCaptions and stale caption expiry clear stuck human speakers only', () => {
  const live = line({ seq: null, utterance_id: 'u-live', text: 'uhh...', final: false });
  const saved = line({ seq: 1, utterance_id: 'u-1', text: 'done', final: true });
  const updatedAt = { [utteranceKey(live)]: 10_000 };

  assert.equal(getActiveSpeakerLine([saved, live], updatedAt, 10_000 + CAPTION_STALE_MS - 1)?.utterance_id, 'u-live');
  assert.equal(getActiveSpeakerLine([saved, live], updatedAt, 10_000 + CAPTION_STALE_MS), null);
  assert.deepEqual(
    pruneStaleLiveCaptions([saved, live], updatedAt, 10_000 + CAPTION_STALE_MS).map((l) => l.utterance_id),
    ['u-1'],
  );
  assert.deepEqual(
    dropNonFinalCaptions([saved, live]).map((l) => l.utterance_id),
    ['u-1'],
  );
});

test('long agent captions stay active past 15s and clear on end, worker down, or agent leaving', () => {
  const agentReply = line({
    seq: null,
    utterance_id: 'u-agent-long',
    speaker: 'opus-mac',
    kind: 'agent',
    text: 'Walking through all three review findings in detail...',
    final: false,
    started_at_ms: 10_000,
  });
  const staleHuman = line({
    seq: null,
    utterance_id: 'u-human-stale',
    speaker: 'zane',
    kind: 'human',
    text: 'partial',
    final: false,
    started_at_ms: 10_000,
  });
  const updatedAt = {
    [utteranceKey(agentReply)]: 10_000,
    [utteranceKey(staleHuman)]: 10_000,
  };
  const twentySecondsLater = 10_000 + CAPTION_STALE_MS + 5_000;

  assert.deepEqual(
    pruneStaleLiveCaptions([agentReply, staleHuman], updatedAt, twentySecondsLater).map((l) => l.utterance_id),
    ['u-agent-long'],
  );
  assert.equal(
    getActiveSpeakerLine([agentReply, staleHuman], updatedAt, twentySecondsLater)?.utterance_id,
    'u-agent-long',
  );

  const activeCall = {
    ended_at: null,
    health: { worker: 'ok', stt: 'ok', tts: 'ok' },
    participants: [
      { handle: 'opus-mac', kind: 'agent', joined_at: '2026-12-30T10:00:00Z', left_at: null },
    ],
  };
  assert.equal(reconcileCallLiveCaptions([agentReply], activeCall).length, 1);

  // Worker down clears unfinished agent captions, keeps unfinished human captions for timer handling.
  const workerDown = {
    ...activeCall,
    health: { worker: 'down', stt: 'down', tts: 'down' },
  };
  assert.deepEqual(
    reconcileCallLiveCaptions([agentReply, staleHuman], workerDown).map((l) => l.utterance_id),
    ['u-human-stale'],
  );

  // Agent leaving clears that agent's unfinished caption; re-invite preserves it.
  const agentLeft = {
    ...activeCall,
    participants: [
      { handle: 'opus-mac', kind: 'agent', joined_at: '2026-12-30T10:00:00Z', left_at: '2026-12-30T10:01:00Z' },
    ],
  };
  assert.equal(hasAgentLeftCall(agentLeft, 'opus-mac'), true);
  assert.deepEqual(reconcileCallLiveCaptions([agentReply], agentLeft), []);

  const agentReinvited = {
    ...activeCall,
    participants: [
      ...agentLeft.participants,
      { handle: 'opus-mac', kind: 'agent', joined_at: '2026-12-30T10:02:00Z', left_at: null },
    ],
  };
  assert.equal(hasAgentLeftCall(agentReinvited, 'opus-mac'), false);
  assert.equal(reconcileCallLiveCaptions([agentReply], agentReinvited).length, 1);

  // Agent not yet in participants (race before call_updated) is kept.
  assert.equal(hasAgentLeftCall({ participants: [] }, 'opus-mac'), false);
  assert.equal(reconcileCallLiveCaptions([agentReply], { ...activeCall, participants: [] }).length, 1);

  // Ended call clears both unfinished agent and human captions.
  const ended = { ...activeCall, ended_at: '2026-12-30T10:05:00Z' };
  assert.deepEqual(reconcileCallLiveCaptions([agentReply, staleHuman], ended), []);
});

test('getDisclosureSummary reflects call/worker state without Tailscale claims and distinguishes audio vs masked text', () => {
  const ended = getDisclosureSummary({ ended_at: '2026-12-30T11:00:00Z', health: null }, false);
  assert.match(ended.headline, /has ended/);
  assert.doesNotMatch(ended.servicesDetail, /Tailscale/i);
  assert.match(ended.servicesDetail, /Unmasked microphone audio/);
  assert.match(ended.servicesDetail, /masked text/i);
  assert.doesNotMatch(ended.safetyNote, /livekit-client/i);

  const workerDown = getDisclosureSummary(
    { ended_at: null, health: { worker: 'down', stt: 'down', tts: 'down' } },
    false,
  );
  assert.match(workerDown.headline, /offline/i);

  const sttDown = getDisclosureSummary(
    { ended_at: null, health: { worker: 'ok', stt: 'down', tts: 'ok' } },
    false,
  );
  assert.match(sttDown.headline, /Transcription service is down/);

  const healthy = getDisclosureSummary(
    { ended_at: null, health: { worker: 'ok', stt: 'ok', tts: 'ok' } },
    true,
  );
  assert.match(healthy.headline, /enabled/i);
  assert.equal(healthy.safetyNote.includes("isn't available"), false);

  const unknown = getDisclosureSummary({ ended_at: null, health: null }, false);
  assert.match(unknown.headline, /When connected/);
});

test('proposal version drift and definite voice unavailability helpers', () => {
  assert.equal(hasProposalVersionDrift(null, 1), false);
  assert.equal(hasProposalVersionDrift(1, 1), false);
  assert.equal(hasProposalVersionDrift(1, 2), true);
  assert.equal(isDefiniteVoiceUnavailable(404), true);
  assert.equal(isDefiniteVoiceUnavailable(409), true);
  assert.equal(isDefiniteVoiceUnavailable(500), false);
  assert.equal(isDefiniteVoiceUnavailable(503), false);
  assert.equal(isDefiniteVoiceUnavailable(undefined), false);
  assert.equal(isVoiceRouteDisabledStatus(404), false);
  assert.equal(isVoiceRouteDisabledStatus(409), true);
  assert.equal(isVoiceRouteDisabledStatus(500), false);
  assert.equal(isVoiceRouteDisabledStatus(undefined), false);
});
