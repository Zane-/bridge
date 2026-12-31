import type { VoiceDisconnectKind, VoiceIdentity } from '@/lib/voice';
import type { CallTicket } from '@/types/bridge';

export type VoiceMicMode = 'open' | 'ptt';

export interface VoiceAudioCaptureOptions {
  echoCancellation: boolean;
  noiseSuppression: boolean;
}

export interface VoiceMediaSessionState {
  connected: boolean;
  connecting: boolean;
  reconnecting: boolean;
  muted: boolean;
  speaking: boolean;
  canPlaybackAudio: boolean;
  activeSpeakers: VoiceIdentity[];
  error: string | null;
  lastDisconnectKind: VoiceDisconnectKind | null;
}

export type VoiceMediaListener = (state: VoiceMediaSessionState) => void;

export interface VoiceMediaAdapter {
  /** Whether a real LiveKit client transport is compiled into this build. */
  readonly available: boolean;
  /** Short honest reason shown when `available` is false. */
  readonly unavailableReason: string | null;
  readonly defaultCaptureOptions: VoiceAudioCaptureOptions;
  getState: () => VoiceMediaSessionState;
  subscribe: (listener: VoiceMediaListener) => () => void;
  connect: (
    ticket: CallTicket,
    options?: Partial<VoiceAudioCaptureOptions>,
  ) => Promise<void>;
  disconnect: () => Promise<void>;
  setMicrophoneEnabled: (
    enabled: boolean,
    options?: Partial<VoiceAudioCaptureOptions>,
  ) => Promise<boolean>;
  resumeAudio: () => Promise<boolean>;
  clearError: () => void;
}

export const INITIAL_VOICE_MEDIA_STATE: VoiceMediaSessionState = {
  connected: false,
  connecting: false,
  reconnecting: false,
  muted: true,
  speaking: false,
  canPlaybackAudio: true,
  activeSpeakers: [],
  error: null,
  lastDisconnectKind: null,
};
