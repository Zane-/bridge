// Native (iPhone) call audio. Web resolves `voice-media.web.ts` instead.
import { AppState, NativeModules, Platform } from 'react-native';

import { DEFAULT_AUDIO_CAPTURE_OPTIONS } from '@/lib/voice';

import {
  INITIAL_VOICE_MEDIA_STATE,
  type VoiceMediaAdapter,
  type VoiceMediaSessionState,
} from './voice-media-types';

export * from './voice-media-types';

const NATIVE_UNAVAILABLE_REASON =
  "Audio isn't available in this build. Install the latest app to talk and listen.";

function unavailableAdapter(): VoiceMediaAdapter {
  const state: VoiceMediaSessionState = { ...INITIAL_VOICE_MEDIA_STATE };
  return {
    available: false,
    unavailableReason: NATIVE_UNAVAILABLE_REASON,
    defaultCaptureOptions: { ...DEFAULT_AUDIO_CAPTURE_OPTIONS },
    getState: () => state,
    subscribe: () => () => {},
    connect: async () => {
      throw new Error(NATIVE_UNAVAILABLE_REASON);
    },
    disconnect: async () => {},
    setMicrophoneEnabled: async () => {
      throw new Error(NATIVE_UNAVAILABLE_REASON);
    },
    resumeAudio: async () => false,
    clearError: () => {},
  };
}

function nativeAdapter(): VoiceMediaAdapter {
  // Expo Go and older builds lack these modules, and using LiveKit there would crash.
  if (!NativeModules.LKRNWebRTCModule || !NativeModules.LivekitReactNativeModule) {
    return unavailableAdapter();
  }

  // Loaded here, not imported: the globals must exist before `livekit-client` is used.
  const { AudioSession, registerGlobals } =
    require('@livekit/react-native') as typeof import('@livekit/react-native');
  registerGlobals();
  const { LiveKitVoiceAdapter } =
    require('./voice-media-room') as typeof import('./voice-media-room');

  const adapter = new LiveKitVoiceAdapter({
    assertSupported: () => {},
    acquire: () => AudioSession.startAudioSession(),
    release: () => AudioSession.stopAudioSession(),
    // A phone call leaves the session inactive. iOS counts activations, so activate
    // again and give the extra count straight back.
    reclaim: async () => {
      await AudioSession.startAudioSession();
      await AudioSession.stopAudioSession();
    },
    // React Native WebRTC plays remote tracks by itself.
    attach: () => null,
    startPlayback: async () => {},
  });

  // iOS only: elsewhere sessions aren't counted, so reclaim's stop would end call audio.
  if (Platform.OS === 'ios') {
    AppState.addEventListener('change', (next) => {
      if (next === 'active') void adapter.reclaimAudioSession();
    });
  }
  return adapter;
}

export const voiceMediaAdapter: VoiceMediaAdapter = nativeAdapter();
