import {
  computeRmsAudioLevel,
  formatDictationError,
  joinTranscriptChunks,
} from '@/lib/dictation';
import {
  type DictationContextHints,
  disambiguateTranscript,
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

interface SpeechRecognitionAlternativeLike {
  transcript?: string;
  confidence?: number;
}

interface SpeechRecognitionResultLike {
  isFinal?: boolean;
  length: number;
  [index: number]: SpeechRecognitionAlternativeLike | undefined;
}

interface SpeechRecognitionEventLike {
  resultIndex?: number;
  results: {
    length: number;
    [index: number]: SpeechRecognitionResultLike | undefined;
  };
}

interface SpeechRecognitionErrorEventLike {
  error?: string;
}

interface SpeechRecognitionLike {
  continuous: boolean;
  interimResults: boolean;
  maxAlternatives?: number;
  lang: string;
  onstart: (() => void) | null;
  onsoundstart?: (() => void) | null;
  onspeechstart?: (() => void) | null;
  onspeechend?: (() => void) | null;
  onresult: ((event: SpeechRecognitionEventLike) => void) | null;
  onerror: ((event: SpeechRecognitionErrorEventLike) => void) | null;
  onend: (() => void) | null;
  start: () => void;
  stop: () => void;
  abort: () => void;
}

type SpeechRecognitionCtor = new () => SpeechRecognitionLike;

function getSpeechRecognitionCtor(): SpeechRecognitionCtor | null {
  if (typeof window === 'undefined') return null;
  const win = window as unknown as {
    SpeechRecognition?: SpeechRecognitionCtor;
    webkitSpeechRecognition?: SpeechRecognitionCtor;
  };
  return win.SpeechRecognition ?? win.webkitSpeechRecognition ?? null;
}

function isIosWebKit(): boolean {
  if (typeof navigator === 'undefined') return false;
  const ua = navigator.userAgent ?? '';
  return (
    /iPad|iPhone|iPod/.test(ua) ||
    (navigator.platform === 'MacIntel' && (navigator.maxTouchPoints ?? 0) > 1)
  );
}

export function isDictationSupported(): boolean {
  return getSpeechRecognitionCtor() !== null;
}

/**
 * Starts live browser speech dictation using the Web Speech API plus real microphone RMS
 * metering via Web Audio `AnalyserNode` where supported without contending with WebKit's
 * exclusive iOS audio session.
 */
export function startLiveDictation(
  callbacks: DictationCallbacks,
  options?: DictationStartOptions,
): DictationSession {
  const Ctor = getSpeechRecognitionCtor();
  if (!Ctor) {
    callbacks.onError('unsupported', formatDictationError('unsupported'));
    return { stop: () => {}, cancel: () => {} };
  }

  const context = options?.context ?? null;
  const baseDraftPrefix = options?.draftPrefix ?? '';
  const requestedLocale = options?.locale?.trim() || '';

  let closed = false;
  let stopping = false;
  let cancelling = false;
  let hasStarted = false;
  let committedPrefix = '';
  let sessionFinal = '';
  let sessionInterim = '';
  let fallbackSpeaking = false;
  let wordPulseUntil = 0;
  let consecutiveEmptyRestarts = 0;
  let hadResultInCycle = false;

  let mediaStream: MediaStream | null = null;
  let audioCtx: AudioContext | null = null;
  let meterTimer: ReturnType<typeof setInterval> | null = null;
  let restartTimer: ReturnType<typeof setTimeout> | null = null;
  let stopSafetyTimer: ReturnType<typeof setTimeout> | null = null;
  let activeRec: SpeechRecognitionLike | null = null;

  const buildPrefix = (parts: readonly string[]): string =>
    parts.map((p) => p.trim()).filter(Boolean).join(' ');

  const finalizeText = (raw: string): string => {
    if (!context || !raw) return raw;
    return disambiguateTranscript(raw, {
      context,
      draftPrefix: baseDraftPrefix || undefined,
    });
  };

  const combinedFinal = (): string => {
    const a = committedPrefix.trim();
    const b = sessionFinal.trim();
    if (!a) return b;
    if (!b) return a;
    const joined = `${a} ${b}`;
    return context ? finalizeText(joined) : joined;
  };

  const cleanupMeterResources = () => {
    if (meterTimer !== null) {
      clearInterval(meterTimer);
      meterTimer = null;
    }
    if (mediaStream) {
      for (const track of mediaStream.getTracks()) {
        try {
          track.stop();
        } catch {
          // ignore
        }
      }
      mediaStream = null;
    }
    if (audioCtx) {
      const ctx = audioCtx;
      audioCtx = null;
      void ctx.close().catch(() => {});
    }
  };

  const cleanupAudio = () => {
    if (restartTimer !== null) {
      clearTimeout(restartTimer);
      restartTimer = null;
    }
    if (stopSafetyTimer !== null) {
      clearTimeout(stopSafetyTimer);
      stopSafetyTimer = null;
    }
    cleanupMeterResources();
  };

  const startFallbackMeter = () => {
    if (meterTimer !== null || closed || stopping) return;
    let tick = 0;
    meterTimer = setInterval(() => {
      if (closed) return;
      tick += 1;
      const now = Date.now();
      const pulsing = now < wordPulseUntil;
      if (pulsing || fallbackSpeaking) {
        const wave = 0.48 + 0.28 * Math.sin(tick * 0.7) + 0.16 * Math.cos(tick * 1.15);
        callbacks.onLevel(Math.max(0.22, Math.min(0.95, wave)));
      } else {
        callbacks.onLevel(0.14 + 0.05 * Math.sin(tick * 0.28));
      }
    }, 65);
  };

  const startRealMicMeter = () => {
    if (closed || stopping) return;
    // On iOS Safari / WebKit, opening getUserMedia alongside webkitSpeechRecognition can
    // interrupt the exclusive AVAudioSession. Use speech-activity metering there instead.
    if (
      isIosWebKit() ||
      typeof navigator === 'undefined' ||
      !navigator.mediaDevices?.getUserMedia
    ) {
      startFallbackMeter();
      return;
    }

    const AudioCtx =
      (window as unknown as { AudioContext?: typeof AudioContext; webkitAudioContext?: typeof AudioContext })
        .AudioContext ??
      (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
    if (!AudioCtx) {
      startFallbackMeter();
      return;
    }

    void navigator.mediaDevices
      .getUserMedia({
        audio: {
          echoCancellation: true,
          noiseSuppression: true,
          autoGainControl: true,
        },
      })
      .then((stream) => {
        if (closed || stopping) {
          for (const t of stream.getTracks()) t.stop();
          return;
        }
        try {
          mediaStream = stream;
          const ctx = new AudioCtx();
          audioCtx = ctx;
          if (ctx.state === 'suspended') {
            void ctx.resume().catch(() => {});
          }
          const source = ctx.createMediaStreamSource(stream);
          const analyser = ctx.createAnalyser();
          analyser.fftSize = 256;
          analyser.smoothingTimeConstant = 0.45;
          source.connect(analyser);
          const buffer = new Uint8Array(analyser.fftSize);
          meterTimer = setInterval(() => {
            if (closed) return;
            analyser.getByteTimeDomainData(buffer);
            const rmsLevel = computeRmsAudioLevel(buffer);
            const pulseFloor = Date.now() < wordPulseUntil ? 0.34 : 0.12;
            callbacks.onLevel(Math.max(pulseFloor, rmsLevel));
          }, 48);
        } catch {
          cleanupMeterResources();
          if (!closed && !stopping) {
            startFallbackMeter();
          }
        }
      })
      .catch(() => {
        cleanupMeterResources();
        if (!closed && !stopping) {
          // Fall back cleanly to speech-event energy so dictation works even if AnalyserNode fails.
          startFallbackMeter();
        }
      });
  };

  const launchRecognition = () => {
    if (closed) return;
    const rec = new Ctor();
    activeRec = rec;
    hadResultInCycle = false;
    rec.continuous = true;
    rec.interimResults = true;
    rec.maxAlternatives = 5;
    rec.lang =
      requestedLocale ||
      (typeof navigator !== 'undefined' && navigator.language ? navigator.language : 'en-US');

    rec.onstart = () => {
      if (closed) return;
      if (!hasStarted) {
        hasStarted = true;
        callbacks.onListening();
        startRealMicMeter();
      }
    };

    rec.onsoundstart = () => {
      if (!closed) fallbackSpeaking = true;
    };

    rec.onspeechstart = () => {
      if (!closed) {
        fallbackSpeaking = true;
        wordPulseUntil = Date.now() + 900;
      }
    };

    rec.onspeechend = () => {
      if (!closed) fallbackSpeaking = false;
    };

    rec.onresult = (event) => {
      if (closed || cancelling) return;
      const finalChunks: string[] = [];
      const interimChunks: string[] = [];
      const len = event.results?.length ?? 0;
      for (let i = 0; i < len; i += 1) {
        const res = event.results[i];
        const rawPiece = res?.[0]?.transcript ?? '';
        if (!rawPiece) continue;
        let piece = rawPiece;
        if (context) {
          const altCount = Math.min(res?.length ?? 0, 5);
          const alternatives: string[] = [];
          for (let j = 0; j < altCount; j += 1) {
            const altText = res?.[j]?.transcript;
            if (altText && altText.trim()) {
              alternatives.push(altText);
            }
          }
          const chunkPrefix = buildPrefix([
            baseDraftPrefix,
            committedPrefix,
            ...finalChunks,
            ...(res?.isFinal ? [] : interimChunks),
          ]);
          piece = disambiguateTranscript(rawPiece, {
            context,
            alternatives,
            draftPrefix: chunkPrefix || undefined,
          });
        }
        if (res?.isFinal) {
          finalChunks.push(piece);
        } else {
          interimChunks.push(piece);
        }
      }
      const joinedFinal = joinTranscriptChunks(finalChunks);
      const joinedInterim = joinTranscriptChunks(interimChunks);
      sessionFinal = context
        ? disambiguateTranscript(joinedFinal, {
            context,
            draftPrefix: buildPrefix([baseDraftPrefix, committedPrefix]) || undefined,
          })
        : joinedFinal;
      sessionInterim = context
        ? disambiguateTranscript(joinedInterim, {
            context,
            draftPrefix: buildPrefix([baseDraftPrefix, committedPrefix, sessionFinal]) || undefined,
          })
        : joinedInterim;
      if (sessionFinal || sessionInterim) {
        hadResultInCycle = true;
        consecutiveEmptyRestarts = 0;
      }
      wordPulseUntil = Date.now() + 650;
      callbacks.onTranscript(combinedFinal(), sessionInterim);
    };

    rec.onerror = (event) => {
      if (closed || cancelling) return;
      const code = event?.error ?? 'unknown';
      if (code === 'aborted') return;
      // Ignore transient `no-speech` during continuous listening; let onend decide whether to keep going.
      if (code === 'no-speech' && !stopping) return;
      closed = true;
      cleanupAudio();
      callbacks.onError(code, formatDictationError(code));
    };

    rec.onend = () => {
      if (activeRec === rec) activeRec = null;
      if (closed || cancelling) return;

      // Commit everything captured by this recognizer cycle.
      const merged = combinedFinal();
      const rawCommitted = sessionInterim.trim()
        ? `${merged}${merged ? ' ' : ''}${sessionInterim.trim()}`
        : merged;
      committedPrefix = finalizeText(rawCommitted);
      sessionFinal = '';
      sessionInterim = '';

      if (stopping) {
        closed = true;
        cleanupAudio();
        callbacks.onEnd(committedPrefix);
        return;
      }

      if (hadResultInCycle) {
        consecutiveEmptyRestarts = 0;
      } else {
        consecutiveEmptyRestarts += 1;
        if (consecutiveEmptyRestarts >= 5) {
          closed = true;
          cleanupAudio();
          callbacks.onEnd(committedPrefix);
          return;
        }
      }

      // Some mobile/desktop engines stop continuous recognition after a breath pause;
      // restart seamlessly with backoff while keeping accumulated finalized words intact.
      const backoffMs = Math.min(1200, 150 * Math.pow(2, Math.max(0, consecutiveEmptyRestarts - 1)));
      restartTimer = setTimeout(() => {
        restartTimer = null;
        if (!closed && !stopping && !cancelling) {
          launchRecognition();
        }
      }, backoffMs);
    };

    try {
      rec.start();
    } catch {
      closed = true;
      cleanupAudio();
      callbacks.onError('audio-capture', formatDictationError('audio-capture'));
    }
  };

  const emitStoppedEnd = () => {
    const finalText = finalizeText(
      [combinedFinal(), sessionInterim.trim()].filter(Boolean).join(' '),
    );
    callbacks.onEnd(finalText);
  };

  launchRecognition();

  return {
    stop: () => {
      if (closed || stopping || cancelling) return;
      stopping = true;
      if (restartTimer !== null) {
        clearTimeout(restartTimer);
        restartTimer = null;
      }
      const rec = activeRec;
      if (rec) {
        stopSafetyTimer = setTimeout(() => {
          stopSafetyTimer = null;
          if (!closed && !cancelling) {
            closed = true;
            activeRec = null;
            cleanupAudio();
            try {
              rec.abort();
            } catch {
              // ignore
            }
            emitStoppedEnd();
          }
        }, 900);
        try {
          rec.stop();
        } catch {
          closed = true;
          cleanupAudio();
          emitStoppedEnd();
        }
      } else {
        closed = true;
        cleanupAudio();
        emitStoppedEnd();
      }
    },
    cancel: () => {
      if (closed) return;
      closed = true;
      cancelling = true;
      const rec = activeRec;
      activeRec = null;
      cleanupAudio();
      if (rec) {
        try {
          rec.abort();
        } catch {
          // ignore
        }
      }
    },
  };
}
