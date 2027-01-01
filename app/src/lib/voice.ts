import type {
  Call,
  CallLine,
  CallParticipant,
  CallProposal,
  CallUsage,
  ParticipantKind,
} from '../types/bridge.ts';

export const DEFAULT_AUDIO_CAPTURE_OPTIONS = {
  echoCancellation: true,
  noiseSuppression: true,
} as const;

export const TRANSCRIPT_PAGE_LIMIT = 500;
export const CAPTION_STALE_MS = 15_000;

export const MAX_PROPOSAL_TITLE_CHARS = 200;
export const MAX_PROPOSAL_DESCRIPTION_CHARS = 8_000;
export const MAX_PROPOSAL_FEEDBACK_CHARS = 2_000;

export function utteranceKey(line: Pick<CallLine, 'kind' | 'speaker' | 'utterance_id'>): string {
  return `${line.kind}\0${line.speaker.trim().toLowerCase()}\0${line.utterance_id}`;
}

export function sortCallLines(lines: readonly CallLine[]): CallLine[] {
  return [...lines].sort((a, b) => {
    const aSaved = a.seq !== null;
    const bSaved = b.seq !== null;
    if (aSaved && bSaved) return (a.seq as number) - (b.seq as number);
    if (aSaved) return -1;
    if (bSaved) return 1;
    if (a.started_at_ms !== b.started_at_ms) return a.started_at_ms - b.started_at_ms;
    return a.utterance_id.localeCompare(b.utterance_id);
  });
}

/**
 * Merges a live `caption` event into a call's transcript list according to `docs/voice-protocol.md`:
 * - Replaces any earlier line with the same `(kind, speaker, utterance_id)`.
 * - Clears an utterance when an empty `final` line arrives (never saved or rendered).
 * - Ignores a non-final caption arriving after a saved (`seq !== null`) final line for that utterance.
 */
export function mergeCallCaption(lines: readonly CallLine[], incoming: CallLine): CallLine[] {
  const key = utteranceKey(incoming);
  const existingIdx = lines.findIndex((line) => utteranceKey(line) === key);
  const existing = existingIdx >= 0 ? lines[existingIdx] : null;

  if (existing && existing.final && existing.seq !== null && !incoming.final) {
    return [...lines];
  }

  // Empty final line clears any provisional captions for this utterance.
  if (incoming.final && incoming.text.trim() === '') {
    if (existingIdx < 0) return [...lines];
    return lines.filter((_, idx) => idx !== existingIdx);
  }

  // Preserve an existing seq if a duplicate final caption arrives without one.
  const nextLine: CallLine =
    incoming.final && incoming.seq === null && existing?.seq !== null && existing?.seq !== undefined
      ? { ...incoming, seq: existing.seq }
      : incoming;

  const updated =
    existingIdx >= 0
      ? lines.map((line, idx) => (idx === existingIdx ? nextLine : line))
      : [...lines, nextLine];
  return sortCallLines(updated);
}

/**
 * Reconciles saved transcript lines fetched from `GET /api/calls/{id}/transcript`
 * while keeping any active live (non-final) captions intact.
 */
export function mergeSavedTranscript(
  lines: readonly CallLine[],
  saved: readonly CallLine[],
): CallLine[] {
  let next = [...lines];
  for (const line of saved) {
    next = mergeCallCaption(next, line);
  }
  return sortCallLines(next);
}

export function lastTranscriptSeq(lines: readonly CallLine[]): number {
  let max = 0;
  for (const line of lines) {
    if (line.seq !== null && line.seq > max) {
      max = line.seq;
    }
  }
  return max;
}

/**
 * Removes unfinished (`!final`) captions, e.g. on SSE reconnect or when a call ends so an
 * utterance whose final post was lost can never stay stuck on screen or keep someone "speaking".
 */
export function dropNonFinalCaptions(lines: readonly CallLine[]): CallLine[] {
  const kept = lines.filter((line) => line.final);
  return kept.length === lines.length ? [...lines] : kept;
}

/**
 * Drops unfinished (`!final`) human captions that have not received an update within `staleMs`.
 * Agent replies receive a single non-final caption at speech start and stay until finished,
 * interrupted, reconnect, call end, agent removal, or worker disconnect.
 */
export function pruneStaleLiveCaptions(
  lines: readonly CallLine[],
  updatedAtByKey: Readonly<Record<string, number>>,
  nowMs: number,
  staleMs = CAPTION_STALE_MS,
): CallLine[] {
  let dropped = false;
  const kept = lines.filter((line) => {
    if (line.final || line.kind !== 'human') return true;
    const seenAt = updatedAtByKey[utteranceKey(line)];
    if (seenAt === undefined) return true;
    if (nowMs - seenAt >= staleMs) {
      dropped = true;
      return false;
    }
    return true;
  });
  return dropped ? kept : [...lines];
}

/**
 * Reconciles unfinished captions against the latest `Call` snapshot:
 * - When the call has ended, clears all unfinished captions.
 * - While running, clears unfinished agent captions if the voice worker is down or that agent left.
 */
export function reconcileLiveCaptionsWithCall(
  lines: readonly CallLine[],
  call: Pick<Call, 'ended_at' | 'participants' | 'health'>,
): CallLine[] {
  if (call.ended_at !== null) {
    return dropNonFinalCaptions(lines);
  }
  const workerDown = call.health?.worker === 'down';
  let dropped = false;
  const kept = lines.filter((line) => {
    if (line.final || line.kind !== 'agent') return true;
    if (workerDown) {
      dropped = true;
      return false;
    }
    const stillPresent = call.participants.some(
      (p) =>
        p.kind === 'agent' &&
        p.left_at === null &&
        p.handle.toLowerCase() === line.speaker.trim().toLowerCase(),
    );
    if (!stillPresent) {
      dropped = true;
      return false;
    }
    return true;
  });
  return dropped ? kept : [...lines];
}

/**
 * Fetches every saved transcript page strictly after `afterSeq`, advancing the cursor only
 * with contiguous REST pages (never live SSE caption seqs) until a short page is returned.
 */
export async function fetchTranscriptPages(
  fetchPage: (params: { after?: number; limit: number }) => Promise<CallLine[]>,
  afterSeq: number,
  pageLimit = TRANSCRIPT_PAGE_LIMIT,
  maxPages = 100,
): Promise<{ lines: CallLine[]; fetchedSeq: number }> {
  let cursor = Math.max(0, afterSeq);
  const collected: CallLine[] = [];

  for (let pageIdx = 0; pageIdx < maxPages; pageIdx += 1) {
    const page = await fetchPage({
      after: cursor > 0 ? cursor : undefined,
      limit: pageLimit,
    });
    if (page.length === 0) break;

    collected.push(...page);
    const pageMaxSeq = lastTranscriptSeq(page);
    if (page.length < pageLimit || pageMaxSeq <= cursor) {
      if (pageMaxSeq > cursor) cursor = pageMaxSeq;
      break;
    }
    cursor = pageMaxSeq;
  }

  return { lines: collected, fetchedSeq: cursor };
}

/** On `GET /api/voice`, 404 means an older hub without voice and 409 means voice is off. */
export function isVoiceStatusRouteDisabled(status: number | null | undefined): boolean {
  return status === 404 || status === 409;
}

/** On call and project routes, only 409 means voice is off; 404 means a missing call or project. */
export function isCallRouteVoiceDisabled(status: number | null | undefined): boolean {
  return status === 409;
}

export function hasProposalVersionDrift(
  openedVersion: number | null,
  currentVersion: number,
): boolean {
  return openedVersion !== null && currentVersion !== openedVersion;
}

/**
 * Keeps the highest `version` when `proposal_updated` events arrive out of order.
 */
export function upsertCallProposal(
  proposals: readonly CallProposal[],
  incoming: CallProposal,
): CallProposal[] {
  const existingIdx = proposals.findIndex((p) => p.id === incoming.id);
  if (existingIdx >= 0) {
    const existing = proposals[existingIdx];
    if (existing.version > incoming.version) {
      return [...proposals];
    }
    const next = [...proposals];
    next[existingIdx] = incoming;
    return sortProposals(next);
  }
  return sortProposals([incoming, ...proposals]);
}

export function sortProposals(proposals: readonly CallProposal[]): CallProposal[] {
  return [...proposals].sort((a, b) => {
    const createdCmp = b.created_at.localeCompare(a.created_at);
    if (createdCmp !== 0) return createdCmp;
    return a.id.localeCompare(b.id);
  });
}

/** An image ready to upload. `data_base64` may be a data URI. */
export interface CallImage {
  filename: string;
  content_type: string;
  data_base64: string;
}

export const MAX_PROPOSAL_SCREENSHOTS = 8;

/** Attachment IDs of the screenshots shared in a call, in the order shared, each once. */
export function getSharedScreenshotIds(
  lines: readonly Pick<CallLine, 'attachment_id'>[],
): string[] {
  const ids = new Set<string>();
  for (const line of lines) {
    if (line.attachment_id) ids.add(line.attachment_id);
  }
  return [...ids];
}

/** How long after a call ends the hub still lets its summary be written. */
const SUMMARY_WINDOW_MS = 15 * 60 * 1000;

export type CallSummaryState = 'running' | 'written' | 'pending' | 'none';

/** Only an agent that was in a call to the end writes its summary. */
export function getCallSummaryState(call: Call, nowMs: number): CallSummaryState {
  if (call.ended_at === null) return 'running';
  if (call.summary) return 'written';
  const agentAtEnd = call.participants.some(
    (p) => p.kind === 'agent' && p.left_at === call.ended_at,
  );
  return agentAtEnd && nowMs - Date.parse(call.ended_at) < SUMMARY_WINDOW_MS ? 'pending' : 'none';
}

export function countOpenProposals(proposals: readonly CallProposal[]): number {
  let count = 0;
  for (const p of proposals) {
    if (p.state === 'proposed' || p.state === 'revising') {
      count += 1;
    }
  }
  return count;
}

export function isProposalOpen(proposal: Pick<CallProposal, 'state'>): boolean {
  return proposal.state === 'proposed' || proposal.state === 'revising';
}

export function upsertCall(calls: readonly Call[], incoming: Call): Call[] {
  const idx = calls.findIndex((c) => c.id === incoming.id);
  const next = idx >= 0 ? calls.map((c, i) => (i === idx ? incoming : c)) : [incoming, ...calls];
  return next.sort((a, b) => {
    const activeA = a.ended_at === null ? 1 : 0;
    const activeB = b.ended_at === null ? 1 : 0;
    if (activeA !== activeB) return activeB - activeA;
    return b.started_at.localeCompare(a.started_at);
  });
}

export function getActiveCallForProject(
  calls: readonly Call[],
  projectSlug: string,
): Call | null {
  const target = projectSlug.trim().toLowerCase();
  return (
    calls.find(
      (c) => c.ended_at === null && (!target || c.project_slug.toLowerCase() === target),
    ) ?? null
  );
}

export function isCallParticipantPresent(
  call: Call | null | undefined,
  handle: string,
  kind: ParticipantKind,
): boolean {
  if (!call || !handle.trim()) return false;
  const target = handle.trim().toLowerCase();
  return call.participants.some(
    (p) => p.kind === kind && p.left_at === null && p.handle.toLowerCase() === target,
  );
}

export function getActiveSpeakerLine(
  lines: readonly CallLine[],
  updatedAtByKey?: Readonly<Record<string, number>>,
  nowMs?: number,
  staleMs = CAPTION_STALE_MS,
): CallLine | null {
  for (let i = lines.length - 1; i >= 0; i -= 1) {
    const line = lines[i];
    if (line.final || line.text.trim().length === 0) continue;
    if (line.kind === 'human' && updatedAtByKey && nowMs !== undefined) {
      const seenAt = updatedAtByKey[utteranceKey(line)];
      if (seenAt !== undefined && nowMs - seenAt >= staleMs) {
        continue;
      }
    }
    return line;
  }
  return null;
}

export function formatElapsed(totalSecs: number): string {
  const safe = Math.max(0, Math.floor(totalSecs));
  const hours = Math.floor(safe / 3600);
  const mins = Math.floor((safe % 3600) / 60);
  const secs = safe % 60;
  const mm = String(mins).padStart(2, '0');
  const ss = String(secs).padStart(2, '0');
  if (hours > 0) return `${hours}:${mm}:${ss}`;
  return `${mm}:${ss}`;
}

export function formatCallDuration(
  startedAt: string,
  endedAt?: string | null,
  nowMs = Date.now(),
): string {
  const startMs = Date.parse(startedAt);
  if (!Number.isFinite(startMs)) return '00:00';
  const endMs = endedAt ? Date.parse(endedAt) : nowMs;
  if (!Number.isFinite(endMs)) return '00:00';
  return formatElapsed((endMs - startMs) / 1000);
}

export function formatUtteranceOffset(startedAtMs: number): string {
  return formatElapsed(startedAtMs / 1000);
}

export interface TextSegment {
  text: string;
  redacted: boolean;
}

export function splitRedactedSegments(text: string): TextSegment[] {
  const token = '[REDACTED]';
  if (!text.includes(token)) {
    return [{ text, redacted: false }];
  }
  const parts = text.split(token);
  const out: TextSegment[] = [];
  for (let i = 0; i < parts.length; i += 1) {
    if (parts[i]) {
      out.push({ text: parts[i], redacted: false });
    }
    if (i < parts.length - 1) {
      out.push({ text: token, redacted: true });
    }
  }
  return out;
}

export interface CallHealthSummary {
  anyDown: boolean;
  label: string;
  downServices: ('worker' | 'stt' | 'tts')[];
}

export function getCallHealthSummary(call: Call | null | undefined): CallHealthSummary | null {
  if (!call || call.ended_at !== null || !call.health) return null;
  const downServices: ('worker' | 'stt' | 'tts')[] = [];
  if (call.health.worker === 'down') downServices.push('worker');
  if (call.health.stt === 'down') downServices.push('stt');
  if (call.health.tts === 'down') downServices.push('tts');
  if (downServices.length === 0) {
    return { anyDown: false, label: 'All healthy', downServices };
  }
  if (downServices.includes('worker')) {
    return { anyDown: true, label: 'Voice worker offline', downServices };
  }
  const pretty = downServices.map((s) => s.toUpperCase()).join(' & ');
  return { anyDown: true, label: `${pretty} down`, downServices };
}

export interface DisclosureSummary {
  headline: string;
  servicesDetail: string;
  safetyNote: string;
}

export interface VoiceIdentity {
  kind: ParticipantKind;
  handle: string;
}

export type VoiceDisconnectKind =
  | 'client_initiated'
  | 'duplicate_identity'
  | 'participant_removed'
  | 'room_deleted'
  | 'room_closed'
  | 'server_shutdown'
  | 'join_failure'
  | 'other';

/**
 * Parses a LiveKit participant identity according to `docs/voice-protocol.md`:
 * - `user:<handle>` -> human participant
 * - `agent:<agent_id>` -> agent participant
 * - `worker` or unknown -> null
 */
export function parseLiveKitIdentity(identity: string | null | undefined): VoiceIdentity | null {
  if (!identity) return null;
  const trimmed = identity.trim();
  if (trimmed.startsWith('user:')) {
    const handle = trimmed.slice('user:'.length).trim();
    return handle ? { kind: 'human', handle } : null;
  }
  if (trimmed.startsWith('agent:')) {
    const handle = trimmed.slice('agent:'.length).trim();
    return handle ? { kind: 'agent', handle } : null;
  }
  return null;
}

/**
 * Determines whether the local microphone track should be enabled (unmuted).
 * Never enables the mic while disconnected.
 */
export function shouldEnableMicrophone(input: {
  connected: boolean;
  micMode: 'open' | 'ptt';
  micMuted: boolean;
  pttHeld: boolean;
}): boolean {
  if (!input.connected) return false;
  if (input.micMode === 'ptt') return input.pttHeld;
  return !input.micMuted;
}

/** Returns true if a LiveKit active-speaker entry matches the given participant. */
export function isAudioSpeakerActive(
  speakers: readonly VoiceIdentity[],
  kind: ParticipantKind,
  handle: string,
): boolean {
  const target = handle.trim().toLowerCase();
  if (!target) return false;
  return speakers.some((s) => s.kind === kind && s.handle.toLowerCase() === target);
}

/** Strips JWTs and access_token query values so tickets never leak into UI errors or logs. */
export function sanitizeVoiceErrorText(raw: string): string {
  return raw
    .replace(/eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+/g, '[REDACTED]')
    .replace(/access_token=[^&\s]+/gi, 'access_token=[REDACTED]')
    .trim();
}

/** Maps a normalized LiveKit disconnect reason to user-facing copy (null for intentional leave). */
export function describeVoiceDisconnect(kind: VoiceDisconnectKind): string | null {
  switch (kind) {
    case 'client_initiated':
      return null;
    case 'duplicate_identity':
      return 'Call audio moved to another tab or device.';
    case 'participant_removed':
      return 'You were removed from the call audio.';
    case 'room_deleted':
    case 'room_closed':
      return 'The call room closed.';
    case 'server_shutdown':
      return 'The LiveKit server restarted. Tap Connect audio to rejoin.';
    case 'join_failure':
      return 'Could not connect to call audio. Tap Connect audio to retry.';
    case 'other':
      return 'Call audio disconnected. Tap Connect audio to rejoin.';
  }
}

function errorNameAndMessage(err: unknown): { name: string; message: string } {
  if (err && typeof err === 'object') {
    const rec = err as { name?: unknown; message?: unknown };
    return {
      name: typeof rec.name === 'string' ? rec.name : '',
      message: typeof rec.message === 'string' ? rec.message : '',
    };
  }
  return { name: '', message: typeof err === 'string' ? err : '' };
}

/** Maps browser microphone capture errors to honest, actionable messages. */
export function normalizeMicrophoneError(err: unknown): string {
  const { name, message } = errorNameAndMessage(err);
  const safeMsg = sanitizeVoiceErrorText(message);
  // React Native WebRTC reports a refused permission as SecurityError.
  if (
    name === 'NotAllowedError' ||
    name === 'PermissionDeniedError' ||
    (name === 'SecurityError' && /permission denied/i.test(message))
  ) {
    return 'Microphone permission was denied. You can still listen to the call.';
  }
  if (name === 'NotFoundError' || name === 'DevicesNotFoundError') {
    return 'No microphone was found on this device. You can still listen to the call.';
  }
  if (name === 'NotReadableError' || name === 'TrackStartError') {
    return 'Your microphone is busy or unavailable in another app.';
  }
  if (name === 'OverconstrainedError') {
    return 'The microphone did not accept the default audio settings.';
  }
  if (safeMsg) {
    return `Could not enable microphone: ${safeMsg}`;
  }
  return 'Could not enable microphone. You can still listen to the call.';
}

/** Maps LiveKit room connection errors to safe, actionable user-facing copy. */
export function normalizeConnectError(err: unknown): string {
  const { name, message } = errorNameAndMessage(err);
  const safeMsg = sanitizeVoiceErrorText(message);
  if (/secure context|mediadevices/i.test(safeMsg)) {
    return 'Browser audio requires HTTPS (or localhost).';
  }
  if (name === 'NotAllowedError' || name === 'PermissionDeniedError') {
    return 'Microphone permission was denied.';
  }
  if (safeMsg) {
    return `Could not connect call audio: ${safeMsg}`;
  }
  return 'Could not connect call audio. Check that LiveKit is running and reachable.';
}

const PTT_IGNORED_TAGS = new Set(['INPUT', 'TEXTAREA', 'SELECT', 'BUTTON', 'A', 'SUMMARY']);
const PTT_IGNORED_ROLES = new Set([
  'button',
  'link',
  'textbox',
  'checkbox',
  'radio',
  'switch',
  'tab',
  'menuitem',
  'combobox',
  'option',
]);

/** Returns true when Spacebar belongs to an input or interactive element instead of push-to-talk. */
export function isTypingOrInteractivePttTarget(
  tagName: string | null | undefined,
  isContentEditable = false,
  role: string | null | undefined = null,
): boolean {
  if (isContentEditable) return true;
  if (tagName && PTT_IGNORED_TAGS.has(tagName.toUpperCase())) return true;
  if (role && PTT_IGNORED_ROLES.has(role.toLowerCase())) return true;
  return false;
}

/**
 * Picks which call the persistent Call Bar should control:
 * prefers the call with active/connecting audio even after switching projects or viewing another call.
 */
export function resolveCallBarCall(input: {
  audioCallId: string | null;
  audioConnected: boolean;
  audioConnecting: boolean;
  callsById: Readonly<Record<string, Call>>;
  activeCall: Call | null;
}): Call | null {
  if (input.audioCallId && (input.audioConnected || input.audioConnecting)) {
    const audioCall = input.callsById[input.audioCallId];
    if (audioCall) return audioCall;
  }
  return input.activeCall;
}

/**
 * Returns true when the persistent Call Bar should be shown on web.
 * Hides only on the route for `barCall` itself so controls stay visible on other `/call/*` routes.
 */
export function shouldShowCallBar(input: {
  isWeb: boolean;
  voiceEnabled: boolean;
  barCall: Pick<Call, 'id'> | null;
  pathname: string;
}): boolean {
  if (!input.isWeb || !input.voiceEnabled || !input.barCall) return false;
  const cleanPath = input.pathname.split('?')[0].split('#')[0].replace(/\/+$/, '');
  const encodedRoute = `/call/${encodeURIComponent(input.barCall.id)}`;
  const rawRoute = `/call/${input.barCall.id}`;
  return cleanPath !== encodedRoute && cleanPath !== rawRoute;
}

export interface AudioAttemptState {
  seq: number;
  callId: string | null;
}

/** Allocates a fresh audio-join attempt before awaiting `POST /api/calls/{id}/join`. */
export function beginAudioAttempt(
  state: AudioAttemptState,
  callId: string,
): { state: AudioAttemptState; attempt: number } {
  const attempt = state.seq + 1;
  return {
    state: { seq: attempt, callId },
    attempt,
  };
}

/** Invalidates the active/pending audio-join attempt (all calls, or only `onlyCallId`). */
export function cancelAudioAttempt(
  state: AudioAttemptState,
  onlyCallId?: string,
): { state: AudioAttemptState; cancelled: boolean } {
  if (onlyCallId !== undefined && state.callId !== onlyCallId) {
    return { state, cancelled: false };
  }
  return {
    state: { seq: state.seq + 1, callId: null },
    cancelled: true,
  };
}

/** Returns true only when `attempt` for `callId` has not been superseded or cancelled. */
export function isAudioAttemptCurrent(
  state: AudioAttemptState,
  attempt: number,
  callId: string,
): boolean {
  return state.seq === attempt && state.callId === callId;
}

/** Detects whether a web press event came from a pointer/touch rather than keyboard activation. */
export function isPointerPressEvent(
  sawPointerDown: boolean,
  nativeEvent: { detail?: unknown; type?: unknown } | null | undefined,
): boolean {
  if (sawPointerDown) return true;
  if (!nativeEvent) return false;
  if (typeof nativeEvent.detail === 'number' && nativeEvent.detail > 0) return true;
  if (typeof nativeEvent.type === 'string') {
    return (
      nativeEvent.type.startsWith('mouse') ||
      nativeEvent.type.startsWith('pointer') ||
      nativeEvent.type.startsWith('touch')
    );
  }
  return false;
}

/**
 * Builds truthful disclosure wording grounded only in what the app knows from `call` state.
 */
export function getDisclosureSummary(
  call: Pick<Call, 'ended_at' | 'health' | 'router'>,
  mediaAvailable: boolean,
): DisclosureSummary {
  const health = call.ended_at === null ? call.health ?? null : null;
  let headline: string;
  if (call.ended_at !== null) {
    headline = 'This call has ended — Bridge does not store audio.';
  } else if (health?.worker === 'down') {
    headline = 'Voice worker is offline — live transcription is unavailable right now. Bridge does not store audio.';
  } else if (health?.stt === 'down') {
    headline = 'Transcription service is down — live transcription is unavailable right now. Bridge does not store audio.';
  } else if (health?.worker === 'ok') {
    headline = 'Live transcription is enabled — Bridge does not store audio.';
  } else {
    headline = 'When connected, calls are transcribed — Bridge does not store audio.';
  }

  const workerStatus =
    call.ended_at !== null
      ? 'call ended'
      : health?.worker === 'down'
        ? 'offline'
        : health?.worker === 'ok'
          ? 'connected'
          : 'status unknown';

  const speechStatus =
    call.ended_at !== null
      ? 'inactive'
      : !health
        ? 'not reported yet'
        : `STT ${health.stt}, TTS ${health.tts}`;

  const router = call.router?.trim();
  const routerLabel = router ? `call router (${router})` : 'call router';

  const servicesDetail =
    `Unmasked microphone audio goes to the configured LiveKit server and speech-to-text service for transcription. ` +
    `Only masked text goes to the transcript, ${routerLabel}, and text-to-speech service ` +
    `(worker: ${workerStatus}; ${speechStatus}). ` +
    `Echo cancellation and noise suppression default on when call audio is available.`;

  const safetyNote =
    `Agents use single-project bcall_ credentials and only read unless the hub owner turns on actions for a call. Speaking never approves tasks, merges, or deploys.` +
    (mediaAvailable ? '' : " Audio isn't available in this version yet.");

  return { headline, servicesDetail, safetyNote };
}

export interface CallAgentStateDisplay {
  label: string;
  tone: 'success' | 'warning' | 'danger' | 'neutral';
  detail: string | null;
  isHeld: boolean;
}

/**
 * Maps a Voice 2a agent participant's `state` and `state_detail` to a badge and readable copy.
 * Returns `null` when the hub omitted `state` (older hubs or human participants).
 */
export function getCallAgentStateDisplay(
  participant: Pick<CallParticipant, 'state' | 'state_detail'>,
): CallAgentStateDisplay | null {
  const state = participant.state ?? null;
  if (!state) return null;
  const rawDetail = participant.state_detail?.trim() || null;
  switch (state) {
    case 'active':
      return { label: 'Active', tone: 'success', detail: null, isHeld: false };
    case 'paused':
      return {
        label: 'Paused',
        tone: 'warning',
        detail: rawDetail ?? 'Dispatching is paused',
        isHeld: true,
      };
    case 'usage_limit':
      return {
        label: 'Usage limit',
        tone: 'danger',
        detail: rawDetail ?? 'Provider reported a usage limit',
        isHeld: true,
      };
    case 'daily_cap':
      return {
        label: 'Daily cap',
        tone: 'warning',
        detail: rawDetail ?? 'Daily turn cap reached',
        isHeld: true,
      };
    case 'turn_budget':
      return {
        label: 'Turn budget',
        tone: 'danger',
        detail: rawDetail ?? 'Stay reply budget reached',
        isHeld: true,
      };
    default: {
      const fallback = String(state).replace(/_/g, ' ').trim();
      if (!fallback) return null;
      return {
        label: fallback.charAt(0).toUpperCase() + fallback.slice(1),
        tone: 'neutral',
        detail: rawDetail,
        isHeld: false,
      };
    }
  }
}

export interface CallAgentReplyBudget {
  used: number;
  budget: number;
  label: string;
  exhausted: boolean;
  ratio: number;
}

/**
 * Formats an agent's per-stay reply budget (`replies_used / reply_budget`).
 * Returns `null` when `reply_budget` is missing or non-positive.
 */
export function getCallAgentReplyBudget(
  participant: Pick<CallParticipant, 'replies_used' | 'reply_budget'>,
): CallAgentReplyBudget | null {
  const rawUsed = participant.replies_used;
  const rawBudget = participant.reply_budget;
  if (rawBudget == null || !Number.isFinite(rawBudget) || rawBudget <= 0) {
    return null;
  }
  const budget = Math.floor(rawBudget);
  if (budget <= 0) return null;
  const used =
    rawUsed != null && Number.isFinite(rawUsed) && rawUsed > 0 ? Math.floor(rawUsed) : 0;
  return {
    used,
    budget,
    label: `${used} / ${budget} replies`,
    exhausted: used >= budget,
    ratio: Math.min(1, used / budget),
  };
}

/**
 * Formats a call cost bucket in USD. Preserves `$0.00` for zero/local usage and shows
 * four decimals below one cent so small STT/TTS/router estimates stay distinguishable.
 */
export function formatCallCostUsd(usd: number | null | undefined): string {
  if (usd == null || !Number.isFinite(usd) || usd <= 0) return '$0.00';
  if (usd < 0.0001) return '<$0.0001';
  if (usd < 0.01) return `$${usd.toFixed(4)}`;
  return `$${usd.toFixed(2)}`;
}

/** Formats transcribed STT audio duration cleanly for compact usage tiles. */
export function formatCallAudioDuration(ms: number | null | undefined): string {
  if (ms == null || !Number.isFinite(ms) || ms <= 0) return '0s';
  if (ms < 50) return '<0.1s';
  if (ms < 60_000) return `${(ms / 1000).toFixed(1)}s`;
  return formatElapsed(ms / 1000);
}

function formatCallCount(count: number | null | undefined): string {
  if (count == null || !Number.isFinite(count) || count <= 0) return '0';
  const safe = Math.round(count);
  if (safe < 1000) return String(safe);
  if (safe < 1_000_000) return `${(safe / 1000).toFixed(1).replace(/\.0$/, '')}k`;
  return `${(safe / 1_000_000).toFixed(2).replace(/\.?0+$/, '')}M`;
}

export interface CallUsageBucket {
  key: 'stt' | 'tts' | 'router' | 'agent';
  label: string;
  metric: string;
  costUsd: number;
  costLabel: string;
}

export interface CallUsageSummary {
  totalCostUsd: number;
  totalCostLabel: string;
  buckets: CallUsageBucket[];
}

function safeNonNeg(value: number | null | undefined): number {
  return typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : 0;
}

/**
 * Builds the four-bucket usage and cost summary directly from the hub's `call.usage` record.
 * Never recomputes `total_cost_usd` client-side.
 */
export function getCallUsageSummary(usage: CallUsage | null | undefined): CallUsageSummary | null {
  if (!usage) return null;
  const sttCost = safeNonNeg(usage.stt_cost_usd);
  const ttsCost = safeNonNeg(usage.tts_cost_usd);
  const routerCost = safeNonNeg(usage.router_cost_usd);
  const agentCost = safeNonNeg(usage.agent_cost_usd);
  const totalCost = safeNonNeg(usage.total_cost_usd);
  const turns = Math.round(safeNonNeg(usage.agent_turns));
  const chars = Math.round(safeNonNeg(usage.tts_characters));

  return {
    totalCostUsd: totalCost,
    totalCostLabel: formatCallCostUsd(totalCost),
    buckets: [
      {
        key: 'stt',
        label: 'STT audio',
        metric: formatCallAudioDuration(usage.stt_audio_ms),
        costUsd: sttCost,
        costLabel: formatCallCostUsd(sttCost),
      },
      {
        key: 'tts',
        label: 'TTS speech',
        metric: `${formatCallCount(chars)} ${chars === 1 ? 'char' : 'chars'}`,
        costUsd: ttsCost,
        costLabel: formatCallCostUsd(ttsCost),
      },
      {
        key: 'router',
        label: 'Router tokens',
        metric: `${formatCallCount(usage.router_input_tokens)} in · ${formatCallCount(usage.router_output_tokens)} out`,
        costUsd: routerCost,
        costLabel: formatCallCostUsd(routerCost),
      },
      {
        key: 'agent',
        label: 'Agent turns',
        metric: `${formatCallCount(turns)} ${turns === 1 ? 'turn' : 'turns'}`,
        costUsd: agentCost,
        costLabel: formatCallCostUsd(agentCost),
      },
    ],
  };
}

export const NATIVE_VOICE_ACTIVE_POLL_MS = 1_500;
export const NATIVE_VOICE_IDLE_POLL_MS = 10_000;

/**
 * Determine which call IDs should be actively polled on native platforms (where Bridge uses
 * incremental REST polling instead of browser SSE).
 *
 * Includes:
 * - Any open call screen whose call is not yet known to have ended, or is still awaiting its
 *   after-call summary within the pending window.
 * - The call currently connected to LiveKit audio (`audioCallId`), if any.
 * - The project's active running call (`activeCallId`), if any.
 */
export function collectNativePollCallIds(opts: {
  openCallIds: Iterable<string>;
  audioCallId: string | null;
  activeCallId: string | null;
  callsById: Record<string, Call>;
  nowMs?: number;
}): string[] {
  const ids = new Set<string>();
  const now = opts.nowMs ?? Date.now();

  if (opts.audioCallId) {
    ids.add(opts.audioCallId);
  }
  if (opts.activeCallId) {
    ids.add(opts.activeCallId);
  }
  for (const id of opts.openCallIds) {
    if (!id) continue;
    const call = opts.callsById[id];
    if (!call || call.ended_at === null) {
      ids.add(id);
      continue;
    }
    if (getCallSummaryState(call, now) === 'pending') {
      ids.add(id);
    }
  }
  return Array.from(ids);
}
