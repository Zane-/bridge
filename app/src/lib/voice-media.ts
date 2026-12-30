import { DEFAULT_AUDIO_CAPTURE_OPTIONS } from '@/lib/voice';
import type { CallTicket } from '@/types/bridge';

export type VoiceMicMode = 'open' | 'ptt';

export interface VoiceAudioCaptureOptions {
  echoCancellation: boolean;
  noiseSuppression: boolean;
}

export interface VoiceMediaSessionState {
  connected: boolean;
  connecting: boolean;
  muted: boolean;
  speaking: boolean;
  error: string | null;
}

export interface VoiceMediaAdapter {
  /** Whether a real LiveKit client transport is compiled into this build. */
  readonly available: boolean;
  /** Short honest reason shown when `available` is false. */
  readonly unavailableReason: string | null;
  readonly defaultCaptureOptions: VoiceAudioCaptureOptions;
  connect: (
    ticket: CallTicket,
    options?: Partial<VoiceAudioCaptureOptions>,
  ) => Promise<void>;
  disconnect: () => Promise<void>;
  setMicrophoneEnabled: (enabled: boolean) => Promise<void>;
}

/**
 * Placeholder media boundary until `livekit-client` is added to `app/package.json`.
 * Never simulates WebRTC or claims a microphone is live.
 */
export const voiceMediaAdapter: VoiceMediaAdapter = {
  available: false,
  unavailableReason:
    'Live audio awaits livekit-client (echo cancellation and noise suppression default on once wired).',
  defaultCaptureOptions: { ...DEFAULT_AUDIO_CAPTURE_OPTIONS },
  connect: async () => {
    throw new Error('livekit-client is not installed in this build yet.');
  },
  disconnect: async () => {},
  setMicrophoneEnabled: async () => {
    throw new Error('livekit-client is not installed in this build yet.');
  },
};
