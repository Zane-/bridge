import { DEFAULT_AUDIO_CAPTURE_OPTIONS } from '@/lib/voice';

import {
  INITIAL_VOICE_MEDIA_STATE,
  type VoiceMediaAdapter,
  type VoiceMediaSessionState,
} from './voice-media-types';

export * from './voice-media-types';

const NATIVE_UNAVAILABLE_REASON =
  "Audio isn't available in this version yet. Echo cancellation and noise suppression will default on once it is.";

const stubState: VoiceMediaSessionState = { ...INITIAL_VOICE_MEDIA_STATE };

/**
 * Native stub media boundary until Voice 3a wires native WebRTC (`@livekit/react-native`).
 * Keeps `livekit-client` out of iOS/Android bundles and never fakes a live microphone.
 */
export const voiceMediaAdapter: VoiceMediaAdapter = {
  available: false,
  unavailableReason: NATIVE_UNAVAILABLE_REASON,
  defaultCaptureOptions: { ...DEFAULT_AUDIO_CAPTURE_OPTIONS },
  getState: () => stubState,
  subscribe: () => () => {},
  connect: async () => {
    throw new Error("Audio isn't available in this version yet.");
  },
  disconnect: async () => {},
  setMicrophoneEnabled: async () => {
    throw new Error("Audio isn't available in this version yet.");
  },
  resumeAudio: async () => false,
  clearError: () => {},
};
