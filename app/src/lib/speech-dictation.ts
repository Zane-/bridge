import { requireOptionalNativeModule } from 'expo-modules-core';
import { Platform } from 'react-native';

import { formatDictationError } from '@/lib/dictation';
import {
  disambiguateTranscript,
  type DictationContextHints,
  type DictationSegmentAlternative,
} from '@/lib/dictation-context';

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

export interface DictationStartOptions {
  locale?: string;
  context?: DictationContextHints | null;
  draftPrefix?: string;
}

interface BridgeLiveDictationStartOptions {
  locale?: string;
  contextualStrings?: string[];
  customPhrases?: string[];
}

interface BridgeLiveDictationNativeModule {
  isAvailable?: () => boolean;
  start: (options?: BridgeLiveDictationStartOptions) => Promise<void>;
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

function parseSegments(raw: unknown): DictationSegmentAlternative[] {
  if (!Array.isArray(raw) || raw.length === 0) return [];
  const out: DictationSegmentAlternative[] = [];
  for (const entry of raw) {
    if (!entry || typeof entry !== 'object') continue;
    const record = entry as Record<string, unknown>;
    const substring = typeof record.substring === 'string' ? record.substring : '';
    const rawAlternatives = Array.isArray(record.alternatives) ? record.alternatives : [];
    const alternatives: string[] = [];
    for (const alt of rawAlternatives) {
      if (typeof alt === 'string' && alt.length > 0) {
        alternatives.push(alt);
      }
    }
    if (!substring && alternatives.length === 0) continue;
    const confidence =
      typeof record.confidence === 'number' && Number.isFinite(record.confidence)
        ? record.confidence
        : undefined;
    out.push(
      confidence !== undefined
        ? { substring, alternatives, confidence }
        : { substring, alternatives },
    );
  }
  return out;
}

function buildNativeStartOptions(
  options?: DictationStartOptions,
): BridgeLiveDictationStartOptions | undefined {
  if (!options) return undefined;
  const payload: BridgeLiveDictationStartOptions = {};
  if (typeof options.locale === 'string' && options.locale.trim().length > 0) {
    payload.locale = options.locale.trim();
  }
  if (options.context?.contextualStrings && options.context.contextualStrings.length > 0) {
    payload.contextualStrings = options.context.contextualStrings;
  }
  if (options.context?.customPhrases && options.context.customPhrases.length > 0) {
    payload.customPhrases = options.context.customPhrases;
  }
  return Object.keys(payload).length > 0 ? payload : undefined;
}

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
export function startLiveDictation(
  callbacks: DictationCallbacks,
  options?: DictationStartOptions,
): DictationSession {
  if (!nativeModule) {
    callbacks.onError('unsupported', formatDictationError('unsupported'));
    return { stop: () => {}, cancel: () => {} };
  }

  let closed = false;
  let stopSafetyTimer: ReturnType<typeof setTimeout> | null = null;
  const subs: { remove: () => void }[] = [];

  const applyDisambiguation = (
    text: string,
    segments: readonly DictationSegmentAlternative[],
  ): string => {
    if (!text) return '';
    if (!options?.context && segments.length === 0) return text;
    return disambiguateTranscript(text, {
      context: options?.context,
      segments,
      draftPrefix: options?.draftPrefix,
    });
  };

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
      const segments = parseSegments(ev.segments);
      const rawFinalized = typeof ev.finalized === 'string' ? ev.finalized : '';
      const rawInterim = typeof ev.interim === 'string' ? ev.interim : '';
      const finalized = applyDisambiguation(rawFinalized, segments);
      const interim = applyDisambiguation(rawInterim, segments);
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
      const segments = parseSegments(ev.segments);
      const rawFinalized = typeof ev.finalized === 'string' ? ev.finalized : '';
      const finalized = applyDisambiguation(rawFinalized, segments);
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

  void nativeModule.start(buildNativeStartOptions(options)).catch((err: unknown) => {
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
