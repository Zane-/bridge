"""Buffered-playback cutoff accounting aligned to actually played PCM frames."""

from __future__ import annotations

from dataclasses import dataclass
from typing import Literal


@dataclass(frozen=True)
class WordTiming:
    """Relative start/end timestamp (milliseconds) for one synthesized word."""

    word: str
    start_ms: float
    end_ms: float


@dataclass(frozen=True)
class PlaybackReport:
    """Exact cutoff summary for storing the transcript and updating interrupted agent context."""

    spoken_text: str
    played_chars: int
    interrupted: bool
    played_ms: float
    generated_ms: float
    unplayed_ms: float
    timing_source: Literal["word_aligned", "estimated"]


def _scalar_offset_for_word_count(full_text: str, spoken_words: list[str]) -> int:
    """Return the Unicode scalar offset into ``full_text`` ending after ``spoken_words``.

    Preserves exact whitespace and non-ASCII characters (matching Rust ``str::chars().count()``
    as specified by ``docs/voice-protocol.md``).
    """
    if not spoken_words:
        return 0
    cursor = 0
    for word in spoken_words:
        idx = full_text.find(word, cursor)
        if idx < 0:
            # Fallback when vendor normalizes punctuation/contractions differently from input text.
            return min(len(full_text), len(" ".join(spoken_words)))
        cursor = idx + len(word)
    return cursor


class PlaybackCutoffTracker:
    """Tracks generated vs. actually played PCM samples so barge-in never over-reports speech.

    Call ``record_generated`` when TTS chunks arrive, and ``record_played`` only when the audio
    output device / LiveKit ``AudioSource`` finishes sending frames for playout.
    """

    def __init__(self, full_text: str, sample_rate_hz: int = 24_000) -> None:
        if sample_rate_hz <= 0:
            raise ValueError("sample_rate_hz must be positive")
        self.full_text = full_text.strip()
        self.sample_rate_hz = sample_rate_hz
        self._generated_samples = 0
        self._played_samples = 0
        self._timings: list[WordTiming] = []

    def record_generated(self, sample_count: int, timings: list[WordTiming] | None = None) -> None:
        if sample_count > 0:
            self._generated_samples += sample_count
        if timings:
            self._timings.extend(timings)

    def record_played(self, sample_count: int) -> None:
        if sample_count > 0:
            self._played_samples = min(self._generated_samples, self._played_samples + sample_count)

    @property
    def generated_ms(self) -> float:
        return (self._generated_samples * 1000.0) / self.sample_rate_hz

    @property
    def played_ms(self) -> float:
        return (self._played_samples * 1000.0) / self.sample_rate_hz

    def finish(self, interrupted: bool) -> PlaybackReport:
        played_ms = self.played_ms
        generated_ms = self.generated_ms
        unplayed_ms = max(0.0, generated_ms - played_ms)

        if not interrupted:
            return PlaybackReport(
                spoken_text=self.full_text,
                played_chars=len(self.full_text),
                interrupted=False,
                played_ms=played_ms,
                generated_ms=generated_ms,
                unplayed_ms=0.0,
                timing_source="word_aligned" if self._timings else "estimated",
            )

        if self._played_samples == 0:
            return PlaybackReport(
                spoken_text="",
                played_chars=0,
                interrupted=True,
                played_ms=0.0,
                generated_ms=generated_ms,
                unplayed_ms=unplayed_ms,
                timing_source="word_aligned" if self._timings else "estimated",
            )

        if self._timings:
            ordered = sorted(self._timings, key=lambda t: (t.start_ms, t.end_ms))
            # Strict `<` so a word whose start sits on the exact cutoff boundary (0 ms played)
            # is never reported as spoken.
            spoken = [t.word for t in ordered if t.start_ms < played_ms and t.word]
            played_chars = _scalar_offset_for_word_count(self.full_text, spoken)
            return PlaybackReport(
                spoken_text=self.full_text[:played_chars],
                played_chars=played_chars,
                interrupted=True,
                played_ms=played_ms,
                generated_ms=generated_ms,
                unplayed_ms=unplayed_ms,
                timing_source="word_aligned",
            )

        # Fallback when vendor omits word timings (e.g., OpenAI tts-1 / local Kokoro).
        words = self.full_text.split()
        if not words or generated_ms <= 0:
            played_chars = 0
        else:
            ratio = min(1.0, max(0.0, played_ms / generated_ms))
            count = max(1, int(round(len(words) * ratio)))
            played_chars = _scalar_offset_for_word_count(self.full_text, words[:count])
        return PlaybackReport(
            spoken_text=self.full_text[:played_chars],
            played_chars=played_chars,
            interrupted=True,
            played_ms=played_ms,
            generated_ms=generated_ms,
            unplayed_ms=unplayed_ms,
            timing_source="estimated",
        )
