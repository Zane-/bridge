// Run from the repo root: node --test app/tests/*.test.mjs   (Node 22.18+ reads the .ts directly)
import assert from 'node:assert/strict';
import test from 'node:test';

import {
  CAPTION_STALE_MS,
  DEFAULT_AUDIO_CAPTURE_OPTIONS,
  beginAudioAttempt,
  cancelAudioAttempt,
  collectNativePollCallIds,
  countOpenProposals,
  describeVoiceDisconnect,
  dropNonFinalCaptions,
  fetchTranscriptPages,
  formatCallAudioDuration,
  formatCallCostUsd,
  formatCallDuration,
  formatUtteranceOffset,
  getActiveCallForProject,
  getActiveSpeakerLine,
  getCallAgentReplyBudget,
  getCallAgentStateDisplay,
  getCallHealthSummary,
  getCallSummaryState,
  getCallUsageSummary,
  getDisclosureSummary,
  getSharedScreenshotIds,
  hasProposalVersionDrift,
  isAudioAttemptCurrent,
  isAudioSpeakerActive,
  isCallParticipantPresent,
  isCallRouteVoiceDisabled,
  isPointerPressEvent,
  isTypingOrInteractivePttTarget,
  isVoiceStatusRouteDisabled,
  lastTranscriptSeq,
  mergeCallCaption,
  mergeSavedTranscript,
  normalizeConnectError,
  normalizeMicrophoneError,
  parseLiveKitIdentity,
  pruneStaleLiveCaptions,
  reconcileLiveCaptionsWithCall,
  resolveCallBarCall,
  sanitizeVoiceErrorText,
  shouldEnableMicrophone,
  shouldShowCallBar,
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

test('screenshots shared in a call are listed once, in the order shared', () => {
  const lines = [
    line({ attachment_id: 'b' }),
    line({ utterance_id: 'u-2' }),
    line({ utterance_id: 'u-3', attachment_id: 'a' }),
    line({ utterance_id: 'u-4', attachment_id: 'b' }),
  ];
  assert.deepEqual(getSharedScreenshotIds(lines), ['b', 'a']);
});

test('an ended call waits for a summary only while one can still be written', () => {
  const ended = '2027-01-01T10:00:00Z';
  const soon = Date.parse(ended) + 60_000;
  const agent = (left_at) => ({ handle: 'claude-dev', kind: 'agent', joined_at: ended, left_at });
  const call = (overrides) => ({ ended_at: ended, participants: [agent(ended)], ...overrides });

  assert.equal(getCallSummaryState(call({ ended_at: null }), soon), 'running');
  assert.equal(getCallSummaryState(call({}), soon), 'pending');
  assert.equal(getCallSummaryState(call({ summary: { text: 'Done.' } }), soon), 'written');
  assert.equal(getCallSummaryState(call({}), Date.parse(ended) + 16 * 60_000), 'none');
  // Taken out before the end, so it is not the one to write it.
  const early = [agent('2027-01-01T09:59:00Z')];
  assert.equal(getCallSummaryState(call({ participants: early }), soon), 'none');
});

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

test('dropNonFinalCaptions and stale caption expiry clear human captions only, keeping long agent replies', () => {
  const humanLive = line({ seq: null, utterance_id: 'u-human', speaker: 'zane', kind: 'human', text: 'uhh...', final: false });
  const agentLive = line({ seq: null, utterance_id: 'u-agent', speaker: 'opus-mac', kind: 'agent', text: 'Long spoken reply...', final: false });
  const saved = line({ seq: 1, utterance_id: 'u-1', text: 'done', final: true });
  const updatedAt = {
    [utteranceKey(humanLive)]: 10_000,
    [utteranceKey(agentLive)]: 10_000,
  };

  // Human caption expires at CAPTION_STALE_MS.
  assert.equal(getActiveSpeakerLine([saved, humanLive], updatedAt, 10_000 + CAPTION_STALE_MS - 1)?.utterance_id, 'u-human');
  assert.equal(getActiveSpeakerLine([saved, humanLive], updatedAt, 10_000 + CAPTION_STALE_MS), null);
  assert.deepEqual(
    pruneStaleLiveCaptions([saved, humanLive], updatedAt, 10_000 + CAPTION_STALE_MS).map((l) => l.utterance_id),
    ['u-1'],
  );

  // Agent caption older than 15s (e.g. 45s) stays visible and speaking.
  const later = 10_000 + CAPTION_STALE_MS * 3;
  assert.equal(getActiveSpeakerLine([saved, agentLive], updatedAt, later)?.utterance_id, 'u-agent');
  assert.deepEqual(
    pruneStaleLiveCaptions([saved, humanLive, agentLive], updatedAt, later).map((l) => l.utterance_id),
    ['u-1', 'u-agent'],
  );

  // Reconnect / call end still clears both human and agent unfinished captions.
  assert.deepEqual(
    dropNonFinalCaptions([saved, humanLive, agentLive]).map((l) => l.utterance_id),
    ['u-1'],
  );
});

test('reconcileLiveCaptionsWithCall clears unfinished agent captions on leave, worker down, or call end', () => {
  const saved = line({ seq: 1, utterance_id: 'u-saved', speaker: 'opus-mac', kind: 'agent', text: 'earlier', final: true });
  const opusLive = line({ seq: null, utterance_id: 'u-opus', speaker: 'opus-mac', kind: 'agent', text: 'speaking...', final: false });
  const neonLive = line({ seq: null, utterance_id: 'u-neon', speaker: 'neon-mac', kind: 'agent', text: 'also speaking', final: false });
  const humanLive = line({ seq: null, utterance_id: 'u-zane', speaker: 'zane', kind: 'human', text: 'hi', final: false });
  const all = [saved, opusLive, neonLive, humanLive];

  // When opus-mac leaves, only opus-mac's unfinished caption is cleared.
  const afterLeave = reconcileLiveCaptionsWithCall(all, {
    ended_at: null,
    participants: [
      { handle: 'zane', kind: 'human', joined_at: '2026-12-30T10:00:00Z', left_at: null },
      { handle: 'opus-mac', kind: 'agent', joined_at: '2026-12-30T10:00:00Z', left_at: '2026-12-30T10:05:00Z' },
      { handle: 'neon-mac', kind: 'agent', joined_at: '2026-12-30T10:00:00Z', left_at: null },
    ],
    health: { worker: 'ok', stt: 'ok', tts: 'ok' },
  });
  assert.deepEqual(afterLeave.map((l) => l.utterance_id), ['u-saved', 'u-neon', 'u-zane']);

  // When the worker goes down, all unfinished agent captions are cleared, keeping saved + human.
  const afterWorkerDown = reconcileLiveCaptionsWithCall(all, {
    ended_at: null,
    participants: [
      { handle: 'opus-mac', kind: 'agent', joined_at: '2026-12-30T10:00:00Z', left_at: null },
      { handle: 'neon-mac', kind: 'agent', joined_at: '2026-12-30T10:00:00Z', left_at: null },
    ],
    health: { worker: 'down', stt: 'down', tts: 'down' },
  });
  assert.deepEqual(afterWorkerDown.map((l) => l.utterance_id), ['u-saved', 'u-zane']);

  // When the call ends, all unfinished captions (human + agent) are cleared.
  const afterEnd = reconcileLiveCaptionsWithCall(all, {
    ended_at: '2026-12-30T10:10:00Z',
    participants: [],
    health: null,
  });
  assert.deepEqual(afterEnd.map((l) => l.utterance_id), ['u-saved']);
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
  assert.match(unknown.servicesDetail, /transcript, call router, and/);

  const routed = getDisclosureSummary(
    { ended_at: null, health: null, router: 'small at api.example.com' },
    true,
  );
  assert.match(routed.servicesDetail, /call router \(small at api\.example\.com\)/);
});

test('proposal version drift and route-specific voice-off status helpers', () => {
  assert.equal(hasProposalVersionDrift(null, 1), false);
  assert.equal(hasProposalVersionDrift(1, 1), false);
  assert.equal(hasProposalVersionDrift(1, 2), true);
  // GET /api/voice: 404 (older hub) and 409 mean voice is off.
  assert.equal(isVoiceStatusRouteDisabled(404), true);
  assert.equal(isVoiceStatusRouteDisabled(409), true);
  assert.equal(isVoiceStatusRouteDisabled(500), false);
  assert.equal(isVoiceStatusRouteDisabled(undefined), false);
  // Call and project routes: only 409 means voice is off; 404 means missing call/project.
  assert.equal(isCallRouteVoiceDisabled(409), true);
  assert.equal(isCallRouteVoiceDisabled(404), false);
  assert.equal(isCallRouteVoiceDisabled(500), false);
  assert.equal(isCallRouteVoiceDisabled(undefined), false);
});

test('parseLiveKitIdentity parses user and agent identities and ignores worker/unknown', () => {
  assert.deepEqual(parseLiveKitIdentity('user:zane'), { kind: 'human', handle: 'zane' });
  assert.deepEqual(parseLiveKitIdentity('agent:opus-mac'), { kind: 'agent', handle: 'opus-mac' });
  assert.equal(parseLiveKitIdentity('worker'), null);
  assert.equal(parseLiveKitIdentity('user:   '), null);
  assert.equal(parseLiveKitIdentity('agent:'), null);
  assert.equal(parseLiveKitIdentity(''), null);
  assert.equal(parseLiveKitIdentity(null), null);
});

test('shouldEnableMicrophone enforces open-mic mute, PTT hold, and disconnected guard', () => {
  assert.equal(
    shouldEnableMicrophone({ connected: false, micMode: 'open', micMuted: false, pttHeld: true }),
    false,
  );
  assert.equal(
    shouldEnableMicrophone({ connected: true, micMode: 'open', micMuted: false, pttHeld: false }),
    true,
  );
  assert.equal(
    shouldEnableMicrophone({ connected: true, micMode: 'open', micMuted: true, pttHeld: true }),
    false,
  );
  assert.equal(
    shouldEnableMicrophone({ connected: true, micMode: 'ptt', micMuted: false, pttHeld: false }),
    false,
  );
  assert.equal(
    shouldEnableMicrophone({ connected: true, micMode: 'ptt', micMuted: true, pttHeld: true }),
    true,
  );
});

test('isAudioSpeakerActive matches participant kind and handle case-insensitively', () => {
  const speakers = [
    { kind: 'human', handle: 'Zane' },
    { kind: 'agent', handle: 'opus-mac' },
  ];
  assert.equal(isAudioSpeakerActive(speakers, 'human', 'zane'), true);
  assert.equal(isAudioSpeakerActive(speakers, 'agent', 'zane'), false);
  assert.equal(isAudioSpeakerActive(speakers, 'agent', 'OPUS-MAC'), true);
  assert.equal(isAudioSpeakerActive(speakers, 'human', ''), false);
});

test('disconnect and error normalizers sanitize tokens and give actionable copy', () => {
  assert.equal(describeVoiceDisconnect('client_initiated'), null);
  assert.match(describeVoiceDisconnect('duplicate_identity') ?? '', /another tab or device/i);
  assert.match(describeVoiceDisconnect('participant_removed') ?? '', /removed/i);
  assert.match(describeVoiceDisconnect('room_deleted') ?? '', /closed/i);
  assert.match(describeVoiceDisconnect('server_shutdown') ?? '', /restarted/i);

  const fakeJwt = 'eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ1c2VyOnphbmUifQ.abcDEF123_-xyz';
  const redacted = sanitizeVoiceErrorText(`failed wss://hub:7880?access_token=${fakeJwt}`);
  assert.equal(redacted.includes(fakeJwt), false);
  assert.match(redacted, /access_token=\[REDACTED\]/);

  const denied = new Error('Permission denied');
  denied.name = 'NotAllowedError';
  assert.match(normalizeMicrophoneError(denied), /permission was denied/i);
  assert.match(normalizeMicrophoneError(denied), /still listen/i);

  const notFound = new Error('no device');
  notFound.name = 'NotFoundError';
  assert.match(normalizeMicrophoneError(notFound), /No microphone/i);

  assert.match(
    normalizeConnectError(new Error(`cannot open ?access_token=${fakeJwt}`)),
    /\[REDACTED\]/,
  );
  assert.match(
    normalizeConnectError(new Error('mediaDevices is undefined in insecure context')),
    /HTTPS/i,
  );
});

test('isTypingOrInteractivePttTarget protects inputs and interactive elements from Space PTT', () => {
  assert.equal(isTypingOrInteractivePttTarget('INPUT'), true);
  assert.equal(isTypingOrInteractivePttTarget('textarea'), true);
  assert.equal(isTypingOrInteractivePttTarget('BUTTON'), true);
  assert.equal(isTypingOrInteractivePttTarget('A'), true);
  assert.equal(isTypingOrInteractivePttTarget('DIV', true), true);
  assert.equal(isTypingOrInteractivePttTarget('DIV', false, 'button'), true);
  assert.equal(isTypingOrInteractivePttTarget('DIV', false, 'textbox'), true);
  assert.equal(isTypingOrInteractivePttTarget('BODY', false, null), false);
  assert.equal(isTypingOrInteractivePttTarget('DIV', false, null), false);
});

test('resolveCallBarCall and shouldShowCallBar keep controls visible across project switches and other call routes', () => {
  const callA = {
    id: 'call-a',
    project_slug: 'proj-a',
    title: 'Alpha',
    started_by: 'zane',
    started_at: '2026-12-30T10:00:00Z',
    ended_at: null,
    ended_by: null,
    participants: [],
  };
  const callB = {
    id: 'call-b',
    project_slug: 'proj-b',
    title: 'Beta',
    started_by: 'zane',
    started_at: '2026-12-30T10:05:00Z',
    ended_at: null,
    ended_by: null,
    participants: [],
  };
  const callsById = { 'call-a': callA, 'call-b': callB };

  // Connected in project A after switching to project B (activeCall is B or null): bar stays on A.
  assert.equal(
    resolveCallBarCall({
      audioCallId: 'call-a',
      audioConnected: true,
      audioConnecting: false,
      callsById,
      activeCall: callB,
    })?.id,
    'call-a',
  );
  assert.equal(
    resolveCallBarCall({
      audioCallId: 'call-a',
      audioConnected: false,
      audioConnecting: true,
      callsById,
      activeCall: null,
    })?.id,
    'call-a',
  );
  // Disconnected: falls back to selected project's activeCall.
  assert.equal(
    resolveCallBarCall({
      audioCallId: 'call-a',
      audioConnected: false,
      audioConnecting: false,
      callsById,
      activeCall: callB,
    })?.id,
    'call-b',
  );

  // Bar hides only on barCall's own route; stays visible on other /call/* routes and lobby.
  assert.equal(
    shouldShowCallBar({ isWeb: true, voiceEnabled: true, barCall: callA, pathname: '/call/call-a' }),
    false,
  );
  assert.equal(
    shouldShowCallBar({ isWeb: true, voiceEnabled: true, barCall: callA, pathname: '/call/call-a/' }),
    false,
  );
  assert.equal(
    shouldShowCallBar({ isWeb: true, voiceEnabled: true, barCall: callA, pathname: '/call/call-b' }),
    true,
  );
  assert.equal(
    shouldShowCallBar({ isWeb: true, voiceEnabled: true, barCall: callA, pathname: '/call' }),
    true,
  );
  assert.equal(
    shouldShowCallBar({ isWeb: false, voiceEnabled: true, barCall: callA, pathname: '/chat' }),
    false,
  );
});

test('audio attempt helpers cancel joins in flight on sign-out, call end, or newer join', () => {
  const initial = { seq: 0, callId: null };
  const j1 = beginAudioAttempt(initial, 'call-a');
  assert.equal(isAudioAttemptCurrent(j1.state, j1.attempt, 'call-a'), true);

  // Sign-out cancels pending attempt before api.joinCall resolves.
  const signedOut = cancelAudioAttempt(j1.state);
  assert.equal(signedOut.cancelled, true);
  assert.equal(isAudioAttemptCurrent(signedOut.state, j1.attempt, 'call-a'), false);

  // Call-ended cancels only the matching call.
  const j2 = beginAudioAttempt(signedOut.state, 'call-a');
  const otherEnded = cancelAudioAttempt(j2.state, 'call-b');
  assert.equal(otherEnded.cancelled, false);
  assert.equal(isAudioAttemptCurrent(otherEnded.state, j2.attempt, 'call-a'), true);
  const sameEnded = cancelAudioAttempt(otherEnded.state, 'call-a');
  assert.equal(sameEnded.cancelled, true);
  assert.equal(isAudioAttemptCurrent(sameEnded.state, j2.attempt, 'call-a'), false);

  // Starting a join for call-b supersedes call-a.
  const jA = beginAudioAttempt(sameEnded.state, 'call-a');
  const jB = beginAudioAttempt(jA.state, 'call-b');
  assert.equal(isAudioAttemptCurrent(jB.state, jA.attempt, 'call-a'), false);
  assert.equal(isAudioAttemptCurrent(jB.state, jB.attempt, 'call-b'), true);
});

test('isPointerPressEvent distinguishes pointer clicks from keyboard activation', () => {
  assert.equal(isPointerPressEvent(true, { detail: 0, type: 'click' }), true);
  assert.equal(isPointerPressEvent(false, { detail: 1, type: 'click' }), true);
  assert.equal(isPointerPressEvent(false, { detail: 0, type: 'pointerup' }), true);
  assert.equal(isPointerPressEvent(false, { detail: 0, type: 'mousedown' }), true);
  assert.equal(isPointerPressEvent(false, { detail: 0, type: 'keydown' }), false);
  assert.equal(isPointerPressEvent(false, { detail: 0, type: 'click' }), false);
  assert.equal(isPointerPressEvent(false, null), false);
});

test('getCallAgentStateDisplay maps all Voice 2a agent states and suppresses active detail', () => {
  assert.equal(getCallAgentStateDisplay({}), null);
  assert.equal(getCallAgentStateDisplay({ state: null, state_detail: 'ignored' }), null);

  assert.deepEqual(
    getCallAgentStateDisplay({ state: 'active', state_detail: 'stale detail' }),
    { label: 'Active', tone: 'success', detail: null, isHeld: false },
  );
  assert.deepEqual(
    getCallAgentStateDisplay({ state: 'paused', state_detail: 'dispatching is paused' }),
    { label: 'Paused', tone: 'warning', detail: 'dispatching is paused', isHeld: true },
  );
  assert.deepEqual(getCallAgentStateDisplay({ state: 'paused', state_detail: null }), {
    label: 'Paused',
    tone: 'warning',
    detail: 'Dispatching is paused',
    isHeld: true,
  });
  assert.deepEqual(
    getCallAgentStateDisplay({ state: 'usage_limit', state_detail: 'limit resets at 14:00' }),
    { label: 'Usage limit', tone: 'danger', detail: 'limit resets at 14:00', isHeld: true },
  );
  assert.deepEqual(
    getCallAgentStateDisplay({ state: 'daily_cap', state_detail: 'its daily turn cap is reached' }),
    { label: 'Daily cap', tone: 'warning', detail: 'its daily turn cap is reached', isHeld: true },
  );
  assert.deepEqual(
    getCallAgentStateDisplay({ state: 'turn_budget', state_detail: 'reply budget reached (40/40)' }),
    { label: 'Turn budget', tone: 'danger', detail: 'reply budget reached (40/40)', isHeld: true },
  );
  assert.deepEqual(
    getCallAgentStateDisplay({ state: 'rate_cooled', state_detail: 'cooling off' }),
    { label: 'Rate cooled', tone: 'neutral', detail: 'cooling off', isHeld: false },
  );
});

test('getCallAgentReplyBudget formats stay progress and clamps overflow safely', () => {
  assert.equal(getCallAgentReplyBudget({}), null);
  assert.equal(getCallAgentReplyBudget({ replies_used: 3, reply_budget: 0 }), null);
  assert.equal(getCallAgentReplyBudget({ replies_used: 3, reply_budget: null }), null);

  assert.deepEqual(getCallAgentReplyBudget({ replies_used: null, reply_budget: 40 }), {
    used: 0,
    budget: 40,
    label: '0 / 40 replies',
    exhausted: false,
    ratio: 0,
  });
  assert.deepEqual(getCallAgentReplyBudget({ replies_used: 3, reply_budget: 40 }), {
    used: 3,
    budget: 40,
    label: '3 / 40 replies',
    exhausted: false,
    ratio: 0.075,
  });
  assert.deepEqual(getCallAgentReplyBudget({ replies_used: 40, reply_budget: 40 }), {
    used: 40,
    budget: 40,
    label: '40 / 40 replies',
    exhausted: true,
    ratio: 1,
  });
  assert.deepEqual(getCallAgentReplyBudget({ replies_used: 42, reply_budget: 40 }), {
    used: 42,
    budget: 40,
    label: '42 / 40 replies',
    exhausted: true,
    ratio: 1,
  });
});

test('formatCallCostUsd and formatCallAudioDuration preserve zero and small voice estimates', () => {
  assert.equal(formatCallCostUsd(0), '$0.00');
  assert.equal(formatCallCostUsd(-0.5), '$0.00');
  assert.equal(formatCallCostUsd(Number.NaN), '$0.00');
  assert.equal(formatCallCostUsd(0.00004), '<$0.0001');
  assert.equal(formatCallCostUsd(0.0024), '$0.0024');
  assert.equal(formatCallCostUsd(0.02), '$0.02');
  assert.equal(formatCallCostUsd(1.234), '$1.23');

  assert.equal(formatCallAudioDuration(0), '0s');
  assert.equal(formatCallAudioDuration(20), '<0.1s');
  assert.equal(formatCallAudioDuration(500), '0.5s');
  assert.equal(formatCallAudioDuration(12_400), '12.4s');
  assert.equal(formatCallAudioDuration(125_000), '02:05');
  assert.equal(formatCallAudioDuration(3_661_000), '1:01:01');
});

test('getCallUsageSummary formats all four buckets and trusts hub total_cost_usd', () => {
  assert.equal(getCallUsageSummary(null), null);
  assert.equal(getCallUsageSummary(undefined), null);

  assert.deepEqual(
    getCallUsageSummary({
      stt_audio_ms: 0,
      tts_characters: 0,
      router_input_tokens: 0,
      router_output_tokens: 0,
      agent_turns: 0,
      stt_cost_usd: 0,
      tts_cost_usd: 0,
      router_cost_usd: 0,
      agent_cost_usd: 0,
      total_cost_usd: 0,
    }),
    {
      totalCostUsd: 0,
      totalCostLabel: '$0.00',
      buckets: [
        { key: 'stt', label: 'STT audio', metric: '0s', costUsd: 0, costLabel: '$0.00' },
        { key: 'tts', label: 'TTS speech', metric: '0 chars', costUsd: 0, costLabel: '$0.00' },
        {
          key: 'router',
          label: 'Router tokens',
          metric: '0 in · 0 out',
          costUsd: 0,
          costLabel: '$0.00',
        },
        { key: 'agent', label: 'Agent turns', metric: '0 turns', costUsd: 0, costLabel: '$0.00' },
      ],
    },
  );

  // Deliberately distinct total_cost_usd verifies the UI trusts the hub value instead of summing.
  const summary = getCallUsageSummary({
    stt_audio_ms: 92_000,
    tts_characters: 1,
    router_input_tokens: 2_400,
    router_output_tokens: 320,
    agent_turns: 1,
    stt_cost_usd: 0.0024,
    tts_cost_usd: 0,
    router_cost_usd: 0.0009,
    agent_cost_usd: 0.05,
    total_cost_usd: 0.09,
  });
  assert.deepEqual(summary, {
    totalCostUsd: 0.09,
    totalCostLabel: '$0.09',
    buckets: [
      { key: 'stt', label: 'STT audio', metric: '01:32', costUsd: 0.0024, costLabel: '$0.0024' },
      { key: 'tts', label: 'TTS speech', metric: '1 char', costUsd: 0, costLabel: '$0.00' },
      {
        key: 'router',
        label: 'Router tokens',
        metric: '2.4k in · 320 out',
        costUsd: 0.0009,
        costLabel: '$0.0009',
      },
      { key: 'agent', label: 'Agent turns', metric: '1 turn', costUsd: 0.05, costLabel: '$0.05' },
    ],
  });
});

test('collectNativePollCallIds targets running, audio, and pending-summary calls while skipping archived calls', () => {
  const ended = '2027-01-01T10:00:00Z';
  const soon = Date.parse(ended) + 60_000;
  const later = Date.parse(ended) + 20 * 60_000;
  const agentAtEnd = { handle: 'claude-dev', kind: 'agent', joined_at: ended, left_at: ended };

  const callsById = {
    'call-running': { id: 'call-running', ended_at: null, participants: [] },
    'call-pending-summary': { id: 'call-pending-summary', ended_at: ended, participants: [agentAtEnd] },
    'call-written-summary': {
      id: 'call-written-summary',
      ended_at: ended,
      participants: [agentAtEnd],
      summary: { text: 'Summary done.' },
    },
    'call-archived': { id: 'call-archived', ended_at: ended, participants: [] },
  };

  // Deduplicates audio/active/open calls and includes unloaded + pending-summary open calls.
  assert.deepEqual(
    collectNativePollCallIds({
      openCallIds: ['call-running', 'call-unloaded', 'call-pending-summary', 'call-written-summary', 'call-archived'],
      audioCallId: 'call-audio',
      activeCallId: 'call-running',
      callsById,
      nowMs: soon,
    }),
    ['call-audio', 'call-running', 'call-unloaded', 'call-pending-summary'],
  );

  // Stops polling an ended open call once its summary pending window expires.
  assert.deepEqual(
    collectNativePollCallIds({
      openCallIds: ['call-pending-summary', 'call-archived'],
      audioCallId: null,
      activeCallId: null,
      callsById,
      nowMs: later,
    }),
    [],
  );
});
