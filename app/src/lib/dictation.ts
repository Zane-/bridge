export type DictationStatus = 'idle' | 'connecting' | 'listening' | 'finalizing';

export interface MergedDictationResult {
  /** Full text to show in the composer right now (base + finalized + interim). */
  displayText: string;
  /** Committed text once interim settles (base + finalized). */
  committedText: string;
  /** Whether any dictated text (finalized or interim) has been captured in this session. */
  hasDictatedContent: boolean;
}

/**
 * Joins consecutive speech recognition result chunks cleanly without gluing words together
 * when engines omit leading spaces between segments, while keeping punctuation attached.
 */
export function joinTranscriptChunks(chunks: readonly string[]): string {
  let out = '';
  for (const raw of chunks) {
    const piece = raw.replace(/\s+/g, ' ').trim();
    if (!piece) continue;
    if (!out) {
      out = piece;
    } else if (/^[,.;:!?)\]}]/.test(piece)) {
      out = `${out}${piece}`;
    } else {
      out = `${out} ${piece}`;
    }
  }
  return out;
}

/**
 * Joins an existing draft (`base`) with freshly dictated `finalized` and `interim` chunks
 * without inserting double spaces or clobbering trailing newlines.
 */
export function mergeDictationTranscript(
  base: string,
  finalized: string,
  interim: string,
): MergedDictationResult {
  const cleanFinal = finalized.replace(/\s+/g, ' ').trim();
  const cleanInterim = interim.replace(/\s+/g, ' ').trim();

  const joinSegment = (left: string, right: string): string => {
    if (!right) return left;
    if (!left) return right;
    // Don't add a space before standalone punctuation or right after whitespace/newlines.
    if (/[\s\n]$/.test(left) || /^[,.;:!?)\]}]/.test(right)) {
      return `${left}${right}`;
    }
    return `${left} ${right}`;
  };

  const committedText = joinSegment(base, cleanFinal);
  const displayText = joinSegment(committedText, cleanInterim);

  return {
    displayText,
    committedText,
    hasDictatedContent: cleanFinal.length > 0 || cleanInterim.length > 0,
  };
}

/**
 * Computes a perceptually scaled vocal amplitude in `[0, 1]` from Web Audio
 * `AnalyserNode.getByteTimeDomainData` samples (unsigned 8-bit centered at 128).
 */
export function computeRmsAudioLevel(samples: ArrayLike<number>): number {
  const len = samples.length;
  if (len === 0) return 0;
  let sumSq = 0;
  for (let i = 0; i < len; i += 1) {
    const centered = (samples[i] - 128) / 128;
    sumSq += centered * centered;
  }
  const rms = Math.sqrt(sumSq / len);
  // Typical conversational speech RMS sits around 0.03..0.22; curve gently so quiet speech still reads.
  const normalized = Math.max(0, Math.min(1, (rms - 0.012) / 0.19));
  return Math.pow(normalized, 0.72);
}

/**
 * Pure reference for the Symmetric Bars waveform envelope:
 * center-weighted Gaussian profile with mirrored harmonic ripple across `count` bars.
 * Returns normalized bar heights in `[0.16, 1.0]`.
 */
export function computeSymmetricBarHeights(
  energy: number,
  phaseRad: number,
  count = 7,
): number[] {
  const clampedCount = Math.max(3, Math.min(15, Math.round(count)));
  const clampedEnergy = Math.max(0.08, Math.min(1, Number.isFinite(energy) ? energy : 0.18));
  const out: number[] = [];
  const half = (clampedCount - 1) / 2;

  for (let i = 0; i < clampedCount; i += 1) {
    const normPos = half > 0 ? (i - half) / half : 0; // -1..1
    const absDist = Math.abs(normPos);
    const gaussian = Math.exp(-normPos * normPos * 1.45);
    const ripple =
      0.64 +
      0.24 * Math.sin(phaseRad * 1.8 - absDist * 2.4) +
      0.12 * Math.cos(phaseRad * 3.1 + absDist * 1.7);
    const height = Math.max(0.16, Math.min(1, clampedEnergy * ripple * (0.44 + 0.62 * gaussian)));
    out.push(height);
  }
  return out;
}

/**
 * Maps browser Web Speech / native speech recognition error codes into clear user-facing copy.
 */
export function formatDictationError(code: string | undefined): string {
  switch (code) {
    case 'not-allowed':
    case 'service-not-allowed':
    case 'permission-denied':
      return 'Microphone or speech permission denied — allow access in Settings to dictate';
    case 'audio-capture':
      return 'No microphone detected — check your audio input device';
    case 'network':
      return 'Speech recognition needs a network connection right now';
    case 'no-speech':
      return 'No speech detected';
    case 'unsupported':
      return 'Live dictation is not supported in this browser or build';
    default:
      return 'Live dictation stopped unexpectedly';
  }
}

/**
 * Formats an elapsed recording duration in seconds as `m:ss` (tabular friendly).
 */
export function formatDictationTimer(totalSeconds: number): string {
  const safe = Math.max(0, Math.floor(Number.isFinite(totalSeconds) ? totalSeconds : 0));
  const mins = Math.floor(safe / 60);
  const secs = safe % 60;
  return `${mins}:${secs < 10 ? '0' : ''}${secs}`;
}
