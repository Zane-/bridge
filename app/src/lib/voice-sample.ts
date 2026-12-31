// The iPhone app has no player for voice samples yet; `voice-sample.web.ts` plays them.

export const canPlayVoiceSamples = false;

export function playVoiceSample(_wav: ArrayBuffer): Promise<void> {
  return Promise.reject(new Error('Voice samples play in the web app'));
}
