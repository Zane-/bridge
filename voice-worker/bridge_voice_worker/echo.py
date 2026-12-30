"""Best-effort text echo guard against agent speaker bleed into human microphones.

Primary defenses are strict ``user:*`` track filtering (never transcribing agent tracks) and
client-side WebRTC AEC. This guard catches multi-word phrases echoed back from an agent's active
speech (or short post-speech tail window) so speaker bleed neither becomes a transcript line nor
interrupts the speaking agent, while letting short human barge-ins ("stop", "wait", "hold on")
through immediately.
"""

from __future__ import annotations

import math
import re
import time
from collections.abc import Callable
from dataclasses import dataclass

from typing import Literal

_TOKEN_RE = re.compile(r"\w+")
_EXPLICIT_BARGE_IN_WORDS = frozenset(
    {"stop", "wait", "no", "hey", "hold", "pause", "quiet", "cancel", "shh"}
)
EchoDecision = Literal["allow", "hold", "echo"]


def normalize_tokens(text: str) -> tuple[str, ...]:
    return tuple(_TOKEN_RE.findall(text.lower()))


def _is_explicit_barge_in(delta_tokens: tuple[str, ...]) -> bool:
    if len(delta_tokens) == 1:
        return delta_tokens[0] in _EXPLICIT_BARGE_IN_WORDS
    if delta_tokens == ("hold", "on"):
        return True
    if (
        len(delta_tokens) == 2
        and delta_tokens[0] in _EXPLICIT_BARGE_IN_WORDS
        and delta_tokens[1] in (_EXPLICIT_BARGE_IN_WORDS | {"on", "up", "second", "please"})
    ):
        return True
    return False


def _contains_contiguous(source_tokens: tuple[str, ...], needle: tuple[str, ...]) -> bool:
    count = len(needle)
    if count == 0 or count > len(source_tokens):
        return False
    for i in range(len(source_tokens) - count + 1):
        if source_tokens[i : i + count] == needle:
            return True
    return False


def _matches_active_tokens(
    delta_tokens: tuple[str, ...],
    source_tokens: tuple[str, ...],
    *,
    min_phrase_tokens: int,
    min_two_token_chars: int,
    containment_threshold: float,
) -> bool:
    count = len(delta_tokens)
    if count == 0 or not source_tokens:
        return False
    if count == 1:
        # Single words are never finalized as echo; partials are handled via classify_delta().
        return False
    if count == 2:
        joined_len = len(" ".join(delta_tokens))
        if joined_len < min_two_token_chars:
            return False
        return _contains_contiguous(source_tokens, delta_tokens)
    if count < min_phrase_tokens:
        return False

    # Contiguous exact window check first.
    if _contains_contiguous(source_tokens, delta_tokens):
        return True

    # Fuzzy ordered match within a tight span (tolerates a dropped word from mic bleed).
    needed = max(min_phrase_tokens, math.ceil(count * containment_threshold))
    max_span = count + 2
    for start in range(len(source_tokens)):
        if source_tokens[start] != delta_tokens[0]:
            continue
        limit = min(len(source_tokens), start + max_span)
        di = 0
        for si in range(start, limit):
            if di < count and source_tokens[si] == delta_tokens[di]:
                di += 1
        if di >= needed:
            return True
    return False


@dataclass
class _ActiveSpeechWindow:
    speech_id: str
    tokens: tuple[str, ...]
    ended_at_ms: float | None = None


class EchoGuard:
    """Tracks active and recently ended agent utterances per call."""

    def __init__(
        self,
        *,
        tail_window_ms: float = 600.0,
        min_phrase_tokens: int = 3,
        min_two_token_chars: int = 12,
        containment_threshold: float = 0.8,
        clock_ms: Callable[[], float] | None = None,
    ) -> None:
        self.tail_window_ms = max(0.0, tail_window_ms)
        self.min_phrase_tokens = max(2, min_phrase_tokens)
        self.min_two_token_chars = max(1, min_two_token_chars)
        self.containment_threshold = min(1.0, max(0.5, containment_threshold))
        self._clock_ms = clock_ms or (lambda: time.monotonic() * 1000.0)
        self._windows: dict[str, list[_ActiveSpeechWindow]] = {}

    def begin_speech(self, call_id: str, speech_id: str, text: str) -> None:
        tokens = normalize_tokens(text)
        if not tokens:
            return
        entries = self._prune(call_id, self._clock_ms())
        entries.append(_ActiveSpeechWindow(speech_id=speech_id, tokens=tokens))
        self._windows[call_id] = entries

    def end_speech(self, call_id: str, speech_id: str, played_text: str) -> None:
        now = self._clock_ms()
        played_tokens = normalize_tokens(played_text)
        entries = self._windows.get(call_id, [])
        updated: list[_ActiveSpeechWindow] = []
        for entry in entries:
            if entry.speech_id == speech_id:
                if played_tokens and self.tail_window_ms > 0.0:
                    updated.append(
                        _ActiveSpeechWindow(
                            speech_id=speech_id,
                            tokens=played_tokens,
                            ended_at_ms=now,
                        )
                    )
            else:
                updated.append(entry)
        self._windows[call_id] = updated
        self._prune(call_id, now)

    def classify_delta(self, call_id: str, text: str, *, is_final: bool) -> EchoDecision:
        """Return ``'echo'``, ``'hold'`` (growing 1-2 word partial matching agent), or ``'allow'``."""
        now = self._clock_ms()
        entries = self._prune(call_id, now)
        if not entries:
            return "allow"
        delta_tokens = normalize_tokens(text)
        if not delta_tokens:
            return "echo"
        if _is_explicit_barge_in(delta_tokens):
            return "allow"
        if any(
            _matches_active_tokens(
                delta_tokens,
                entry.tokens,
                min_phrase_tokens=self.min_phrase_tokens,
                min_two_token_chars=self.min_two_token_chars,
                containment_threshold=self.containment_threshold,
            )
            for entry in entries
        ):
            return "echo"
        # Hold short 1-2 word partials that appear in an active/tail agent line until they grow or finalize.
        if (
            not is_final
            and len(delta_tokens) <= 2
            and any(_contains_contiguous(entry.tokens, delta_tokens) for entry in entries)
        ):
            return "hold"
        return "allow"

    def is_echo(self, call_id: str, text: str) -> bool:
        return self.classify_delta(call_id, text, is_final=True) == "echo"

    def clear_call(self, call_id: str) -> None:
        self._windows.pop(call_id, None)

    def _prune(self, call_id: str, now_ms: float) -> list[_ActiveSpeechWindow]:
        entries = self._windows.get(call_id)
        if not entries:
            return []
        kept = [
            entry
            for entry in entries
            if entry.ended_at_ms is None or (now_ms - entry.ended_at_ms) <= self.tail_window_ms
        ]
        if kept:
            self._windows[call_id] = kept
        else:
            self._windows.pop(call_id, None)
        return kept
