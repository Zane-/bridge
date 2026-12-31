"""Buffered-playback cutoff accounting aligned to actually played PCM frames."""

from __future__ import annotations

from dataclasses import dataclass
from typing import Literal

DEFAULT_ESTIMATED_CHARS_PER_SEC = 10.0
_MAX_PUNCTUATION_GAP = 4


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
    as specified by ``docs/voice-protocol.md``). Matches only within a bounded punctuation gap
    from ``cursor`` without skipping any alphanumeric token; on mismatch, stops at the last
    matched word so cutoffs always err on the short side.
    """
    if not spoken_words:
        return 0
    cursor = 0
    text_len = len(full_text)
    for word in spoken_words:
        if not word:
            continue
        scan = cursor
        while scan < text_len and full_text[scan].isspace():
            scan += 1
        matched_at: int | None = None
        punct_skipped = 0
        while scan < text_len:
            if full_text.startswith(word, scan):
                end = scan + len(word)
                if end >= text_len or not word[-1].isalnum() or not full_text[end].isalnum():
                    matched_at = scan
                    break
            ch = full_text[scan]
            if ch.isspace():
                scan += 1
                continue
            if ch.isalnum() or punct_skipped >= _MAX_PUNCTUATION_GAP:
                break
            punct_skipped += 1
            scan += 1
        if matched_at is None:
            return cursor
        cursor = matched_at + len(word)
    return cursor


def _estimated_offset_by_rate(full_text: str, played_ms: float, chars_per_sec: float) -> int:
    """Conservatively floor ``played_ms`` at ``chars_per_sec`` to whole-word offsets."""
    if played_ms <= 0.0 or chars_per_sec <= 0.0 or not full_text:
        return 0
    budget = int((played_ms / 1000.0) * chars_per_sec)
    if budget <= 0:
        return 0
    words = full_text.split()
    if not words:
        return 0
    cursor = 0
    for word in words:
        advance = _scalar_offset_for_word_count(full_text[cursor:], [word])
        if advance == 0:
            break
        next_cursor = cursor + advance
        if next_cursor > budget:
            break
        cursor = next_cursor
    return cursor


class PlaybackCutoffTracker:
    """Tracks generated vs. actually played PCM samples so barge-in never over-reports speech.

    Call ``record_generated`` when TTS chunks arrive, ``mark_generation_complete`` once the full
    utterance finishes synthesizing, and ``record_played`` only when the audio output device /
    LiveKit ``AudioSource`` finishes sending frames for playout.
    """

    def __init__(
        self,
        full_text: str,
        sample_rate_hz: int = 24_000,
        estimated_chars_per_sec: float = DEFAULT_ESTIMATED_CHARS_PER_SEC,
    ) -> None:
        if sample_rate_hz <= 0:
            raise ValueError("sample_rate_hz must be positive")
        if estimated_chars_per_sec <= 0:
            raise ValueError("estimated_chars_per_sec must be positive")
        # Keep the hub-supplied text verbatim so played_chars indexes directly into it.
        self.full_text = full_text
        self.sample_rate_hz = sample_rate_hz
        self.estimated_chars_per_sec = estimated_chars_per_sec
        self._generated_samples = 0
        self._played_samples = 0
        self._generation_complete = False
        self._timings: list[WordTiming] = []

    def record_generated(self, sample_count: int, timings: list[WordTiming] | None = None) -> None:
        if sample_count > 0:
            self._generated_samples += sample_count
        if timings:
            self._timings.extend(timings)

    def mark_generation_complete(self) -> None:
        self._generation_complete = True

    @property
    def generation_complete(self) -> bool:
        return self._generation_complete

    def record_played(self, sample_count: int) -> None:
        if sample_count > 0:
            self._played_samples = min(self._generated_samples, self._played_samples + sample_count)

    def set_played_samples(self, sample_count: int) -> None:
        """Set exact played samples measured for the whole speech (clamped to generated)."""
        self._played_samples = min(self._generated_samples, max(0, sample_count))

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
        if not self._generation_complete:
            # While still streaming, generated_ms covers only a prefix of the line, so use a
            # conservative rate instead of played_ms / generated_ms.
            played_chars = _estimated_offset_by_rate(
                self.full_text, played_ms, self.estimated_chars_per_sec
            )
        else:
            words = self.full_text.split()
            if not words or generated_ms <= 0:
                played_chars = 0
            else:
                ratio = min(1.0, max(0.0, played_ms / generated_ms))
                count = int(len(words) * ratio)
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
