// How Settings words a voice. Pure, so app/tests can read it directly.

import type { AgentVoiceRow, AgentVoices } from '../types/bridge';

const ACCENTS: Record<string, string> = {
  a: 'US',
  b: 'British',
  e: 'Spanish',
  f: 'French',
  h: 'Hindi',
  i: 'Italian',
  j: 'Japanese',
  p: 'Portuguese',
  z: 'Chinese',
};

const GENDERS: Record<string, string> = { f: 'female', m: 'male' };

/** `af_heart` reads "Heart · US female". An ID of any other shape is shown as it is. */
export function voiceLabel(voiceId: string): string {
  const match = /^([a-z])([a-z])_([A-Za-z0-9]+)$/.exec(voiceId);
  const accent = match ? ACCENTS[match[1]] : undefined;
  const gender = match ? GENDERS[match[2]] : undefined;
  if (!match || !accent || !gender) return voiceId;
  const name = match[3].charAt(0).toUpperCase() + match[3].slice(1);
  return `${name} · ${accent} ${gender}`;
}

/** Other agents that sound like this one. */
export function sharingVoiceWith(data: AgentVoices, row: AgentVoiceRow): string[] {
  if (!row.voice_id) return [];
  return data.agents
    .filter((other) => other.voice_id === row.voice_id && other.agent_id !== row.agent_id)
    .map((other) => other.agent_id);
}

/** The line under an agent's name. */
export function voiceSummary(data: AgentVoices, row: AgentVoiceRow): string {
  if (row.unavailable) {
    const stand = row.voice_id ? `, using ${voiceLabel(row.voice_id)}` : '';
    return `${voiceLabel(row.unavailable)} is not available${stand}`;
  }
  if (!row.voice_id) return 'Waiting for the voice worker';
  const shared = sharingVoiceWith(data, row);
  const how =
    row.source === 'chosen'
      ? 'chosen by you'
      : row.source === 'worker'
        ? "from the worker's settings"
        : 'picked automatically';
  const also = shared.length > 0 ? ` · also ${shared.join(', ')}` : '';
  return `${voiceLabel(row.voice_id)} · ${how}${also}`;
}
