import { requireOptionalNativeModule } from 'expo-modules-core';
import { Platform } from 'react-native';

import { formatDictationError } from '@/lib/dictation';

export interface DictationCallbacks {
  onListening: () => void;
  onTranscript: (finalized: string, interim: string) => void;
  onLevel: (level: number) => void;
  onEnd: (finalized: string) => void;
  onError: (code: string, message: string) => void;
}

export interface DictationSession {
  stop: () => void;
  cancel: () => void;
}

interface BridgeLiveDictationNativeModule {
  isAvailable?: () => boolean;
  start: (locale?: string) => Promise<void>;
  stop: () => Promise<void>;
  cancel: () => Promise<void>;
  addListener: (
    eventName: 'onListening' | 'onTranscript' | 'onLevel' | 'onEnd' | 'onError',
    listener: (payload: Record<string, unknown>) => void,
  ) => { remove: () => void };
}

const nativeModule =
  Platform.OS === 'ios'
    ? requireOptionalNativeModule<BridgeLiveDictationNativeModule>('BridgeLiveDictation')
    : null;

export function isDictationSupported(): boolean {
  if (!nativeModule) return false;
  try {
    return typeof nativeModule.isAvailable === 'function' ? nativeModule.isAvailable() : true;
  } catch {
    return false;
  }
}

/**
 * Starts native iOS live speech dictation (`SFSpeechRecognizer` + `AVAudioEngine` live RMS meter)
 * when running in the compiled native iOS build. Gracefully reports `unsupported` otherwise.
 */
export function startLiveDictation(callbacks: DictationCallbacks): DictationSession {
  if (!nativeModule) {
    callbacks.onError('unsupported', formatDictationError('unsupported'));
    return { stop: () => {}, cancel: () => {} };
  }

  let closed = false;
  let stopSafetyTimer: ReturnType<typeof setTimeout> | null = null;
  const subs: { remove: () => void }[] = [];

  const teardown = () => {
    if (stopSafetyTimer) {
      clearTimeout(stopSafetyTimer);
      stopSafetyTimer = null;
    }
    for (const sub of subs) {
      try {
        sub.remove();
      } catch {
        // ignore
      }
    }
    subs.length = 0;
  };

  subs.push(
    nativeModule.addListener('onListening', () => {
      if (!closed) callbacks.onListening();
    }),
    nativeModule.addListener('onTranscript', (ev) => {
      if (closed) return;
      const finalized = typeof ev.finalized === 'string' ? ev.finalized : '';
      const interim = typeof ev.interim === 'string' ? ev.interim : '';
      callbacks.onTranscript(finalized, interim);
    }),
    nativeModule.addListener('onLevel', (ev) => {
      if (closed) return;
      const level = typeof ev.level === 'number' && Number.isFinite(ev.level) ? ev.level : 0.14;
      callbacks.onLevel(Math.max(0, Math.min(1, level)));
    }),
    nativeModule.addListener('onEnd', (ev) => {
      if (closed) return;
      closed = true;
      teardown();
      const finalized = typeof ev.finalized === 'string' ? ev.finalized : '';
      callbacks.onEnd(finalized);
    }),
    nativeModule.addListener('onError', (ev) => {
      if (closed) return;
      closed = true;
      teardown();
      const code = typeof ev.code === 'string' ? ev.code : 'unknown';
      callbacks.onError(code, formatDictationError(code));
    }),
  );

  void nativeModule.start().catch((err: unknown) => {
    if (closed) return;
    closed = true;
    teardown();
    const code =
      err instanceof Error && err.message.toLowerCase().includes('permission')
        ? 'permission-denied'
        : 'audio-capture';
    callbacks.onError(code, formatDictationError(code));
  });

  return {
    stop: () => {
      if (closed) return;
      if (!stopSafetyTimer) {
        stopSafetyTimer = setTimeout(() => {
          stopSafetyTimer = null;
          if (!closed) {
            closed = true;
            teardown();
            callbacks.onEnd('');
          }
        }, 1500);
      }
      void nativeModule.stop().catch(() => {
        if (!closed) {
          closed = true;
          teardown();
          callbacks.onEnd('');
        }
      });
    },
    cancel: () => {
      if (closed) return;
      closed = true;
      teardown();
      void nativeModule.cancel().catch(() => {});
    },
  };
}
