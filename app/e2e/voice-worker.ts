/// <reference types="node" />

import { type Hub, E2E_VOICE_SECRET } from './hub';

/** Voices the stand-in offers, and how the app words each. */
export const VOICES: Record<string, string> = {
  af_heart: 'Heart · US female',
  am_adam: 'Adam · US male',
  bf_emma: 'Emma · British female',
};

export interface StandInWorker {
  /** Voice samples the hub asked for. */
  previews: { voice_id: string }[];
  /** Replies the hub sent to be spoken. */
  speeches: { speech_id: string; agent_id: string; voice_id?: string }[];
  stop: () => Promise<void>;
}

/** Half a second of silence: 8 kHz, 8-bit mono. */
function silentWav(): ArrayBuffer {
  const samples = 4000;
  const wav = Buffer.alloc(44 + samples, 0x80);
  wav.write('RIFF', 0);
  wav.writeUInt32LE(36 + samples, 4);
  wav.write('WAVEfmt ', 8);
  wav.writeUInt32LE(16, 16);
  wav.writeUInt16LE(1, 20);
  wav.writeUInt16LE(1, 22);
  wav.writeUInt32LE(8000, 24);
  wav.writeUInt32LE(8000, 28);
  wav.writeUInt16LE(1, 32);
  wav.writeUInt16LE(8, 34);
  wav.write('data', 36);
  wav.writeUInt32LE(samples, 40);
  return new Uint8Array(wav).buffer;
}

/**
 * Stands in for the voice worker: holds its events stream open, offers voices, answers sample
 * requests, and reports a stopped reply as cut off before any of it was heard. It never finishes a
 * reply by itself, so an agent stays speaking until a test cuts it off.
 */
export async function startWorker(hub: Hub): Promise<StandInWorker> {
  const abort = new AbortController();
  const headers = { authorization: `Bearer ${E2E_VOICE_SECRET}` };
  const post = async (route: string, type: string, body: string | ArrayBuffer) => {
    const res = await fetch(hub.url + route, {
      method: 'POST',
      headers: { ...headers, 'content-type': type },
      body,
    });
    if (!res.ok) throw new Error(`${route}: ${res.status} ${await res.text()}`);
  };

  const stream = await fetch(`${hub.url}/api/voice/worker/events?speech=stand_ins&router=e2e-router`, {
    headers,
    signal: abort.signal,
  });
  if (!stream.ok || !stream.body) throw new Error(`worker events: ${stream.status}`);
  await post('/api/voice/worker/voices', 'application/json', JSON.stringify({
    voices: Object.keys(VOICES),
    agent_voices: {},
  }));

  const previews: StandInWorker['previews'] = [];
  const speeches: StandInWorker['speeches'] = [];
  const callOf = new Map<string, string>();

  const handle = async (event: string, data: string) => {
    if (event === 'preview_voice') {
      const request = JSON.parse(data) as { preview_id: string; voice_id: string };
      previews.push({ voice_id: request.voice_id });
      await post(`/api/voice/worker/previews/${request.preview_id}`, 'audio/wav', silentWav());
    } else if (event === 'speak') {
      const speech = JSON.parse(data) as StandInWorker['speeches'][number] & { call_id: string };
      callOf.set(speech.speech_id, speech.call_id);
      speeches.push(speech);
    } else if (event === 'stop_speech') {
      const { speech_id } = JSON.parse(data) as { speech_id: string };
      await post(
        `/api/voice/worker/calls/${callOf.get(speech_id)}/speech/${speech_id}`,
        'application/json',
        JSON.stringify({ state: 'interrupted', played_chars: 0 }),
      );
    }
  };

  let failure: unknown;
  const reading = (async () => {
    const decoder = new TextDecoder();
    let buffer = '';
    for await (const chunk of stream.body as unknown as AsyncIterable<Uint8Array>) {
      buffer += decoder.decode(chunk, { stream: true });
      const frames = buffer.split('\n\n');
      buffer = frames.pop() ?? '';
      for (const frame of frames) {
        const event = /^event: ?(.*)$/m.exec(frame)?.[1];
        const data = /^data: ?(.*)$/m.exec(frame)?.[1];
        if (event && data) await handle(event, data);
      }
    }
  })().catch((err: unknown) => {
    if (!abort.signal.aborted) failure = err;
  });

  return {
    previews,
    speeches,
    stop: async () => {
      abort.abort();
      await reading;
      if (failure) throw failure;
    },
  };
}
