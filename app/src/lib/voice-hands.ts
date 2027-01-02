// The hand queue and what each agent in a call is doing. Pure, so app/tests can read it directly.

import type { Call, CallHand } from '../types/bridge';

export type AgentFloorState = 'listening' | 'thinking' | 'hand_up' | 'queued' | 'speaking';

export const FLOOR_STATE_DISPLAY: Record<
  AgentFloorState,
  { label: string; tone: 'neutral' | 'accent' | 'warning' | 'success' }
> = {
  listening: { label: 'Listening', tone: 'neutral' },
  thinking: { label: 'Thinking', tone: 'neutral' },
  hand_up: { label: 'Hand up', tone: 'warning' },
  queued: { label: 'Up next', tone: 'success' },
  speaking: { label: 'Speaking', tone: 'accent' },
};

function same(a: string, b: string): boolean {
  return a.toLowerCase() === b.toLowerCase();
}

function handState(hand: CallHand): AgentFloorState {
  if (hand.state === 'raised') return 'hand_up';
  if (hand.state === 'called' && hand.ready) return 'queued';
  return 'thinking';
}

/** Hands of agents still in a running call, in the hub's order. */
export function getCallHands(call: Call): CallHand[] {
  if (call.ended_at !== null) return [];
  return (call.hands ?? []).filter((hand) =>
    call.participants.some(
      (p) => p.kind === 'agent' && p.left_at === null && same(p.handle, hand.agent_id),
    ),
  );
}

/** `heard`: the app is already playing or captioning this agent. */
export function getAgentFloorState(call: Call, agentId: string, heard = false): AgentFloorState {
  if (heard || (call.speaking && same(call.speaking, agentId))) return 'speaking';
  const hand = getCallHands(call).find((entry) => same(entry.agent_id, agentId));
  return hand ? handState(hand) : 'listening';
}

/** One row of the queue: what to call the hand, and whether it can still be called on. */
export function describeHand(hand: CallHand): {
  state: AgentFloorState;
  note: string;
  canCallOn: boolean;
} {
  const state = handState(hand);
  const note = hand.stale
    ? 'The conversation has moved on. Calling on it drafts again.'
    : state === 'thinking'
      ? 'Preparing an answer'
      : hand.preview?.trim() || 'Has something to add';
  return { state, note, canCallOn: hand.state !== 'called' };
}

/**
 * Returns false when an SSE `call_updated` arrived for the same call while an HTTP
 * request was in flight, preventing a stale HTTP response from clobbering newer state.
 */
export function shouldApplyCallSnapshot(
  sseEpochBefore: number,
  currentSseEpoch: number,
): boolean {
  return currentSseEpoch <= sseEpochBefore;
}
