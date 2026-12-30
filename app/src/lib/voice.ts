import type { Call, CallLine, CallProposal, ParticipantKind } from '../types/bridge.ts';

export const DEFAULT_AUDIO_CAPTURE_OPTIONS = {
  echoCancellation: true,
  noiseSuppression: true,
} as const;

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

export function getActiveSpeakerLine(lines: readonly CallLine[]): CallLine | null {
  for (let i = lines.length - 1; i >= 0; i -= 1) {
    const line = lines[i];
    if (!line.final && line.text.trim().length > 0) {
      return line;
    }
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
