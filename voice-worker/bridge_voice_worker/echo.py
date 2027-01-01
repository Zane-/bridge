"""Best-effort text echo guard and barge-in policy against agent speaker bleed.

Primary defenses are strict ``user:*`` track filtering (never transcribing agent tracks) and
client-side WebRTC AEC. This module provides two complementary guards:

1. ``EchoGuard`` tracks active and recently ended agent utterances across a tail window wide
   enough for acoustic delay plus local STT finalization, suppressing exact, fuzzy (ASR-drift),
   short 2-word final, and cross-window echoed phrases while letting explicit barge-in commands
   through immediately.
2. ``should_barge_in`` decouples transcript acceptance from interrupting a speaking agent so
   noise hallucinations, backchannels ("yeah", "okay", "mm-hmm"), and short non-command partials
   never cut an agent off mid-sentence, while explicit commands ("stop", "wait", "hold on") and
   sustained multi-word human speech interrupt right away.
"""

from __future__ import annotations

import difflib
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
_EXPLICIT_BARGE_IN_SUFFIXES = _EXPLICIT_BARGE_IN_WORDS | {
    "on",
    "up",
    "second",
    "sec",
    "please",
    "talking",
}
_EXPLICIT_BARGE_IN_PHRASES = frozenset(
    {
        ("hold", "on"),
        ("hold", "up"),
        ("hang", "on"),
        ("excuse", "me"),
        ("one", "second"),
        ("one", "sec"),
        ("never", "mind"),
        ("wait", "up"),
        ("stop", "talking"),
        ("be", "quiet"),
    }
)
_EXPLICIT_BARGE_IN_TRIPLES = frozenset(
    {
        ("wait", "hold", "on"),
        ("hey", "hold", "on"),
        ("no", "hold", "on"),
        ("stop", "right", "there"),
        ("one", "second", "please"),
    }
)
_BACKCHANNEL_WORDS = frozenset(
    {
        "yeah",
        "yep",
        "yes",
        "yup",
        "ok",
        "okay",
        "right",
        "sure",
        "cool",
        "nice",
        "great",
        "fine",
        "good",
        "interesting",
        "true",
        "indeed",
        "uh",
        "um",
        "hmm",
        "hm",
        "mm",
        "mhm",
        "ah",
        "oh",
        "aha",
        "thanks",
        "thank",
        "alright",
        "wow",
        "whoa",
    }
)
_BACKCHANNEL_PHRASES = frozenset(
    {
        ("uh", "huh"),
        ("mm", "hmm"),
        ("got", "it"),
        ("i", "see"),
        ("makes", "sense"),
        ("thank", "you"),
        ("all", "right"),
        ("sounds", "good"),
        ("fair", "enough"),
        ("go", "ahead"),
        ("go", "on"),
    }
)
DEFAULT_ECHO_TAIL_WINDOW_MS = 2500.0
DEFAULT_ECHO_MIN_PHRASE_TOKENS = 3
DEFAULT_ECHO_MIN_TWO_TOKEN_CHARS = 12
DEFAULT_ECHO_MIN_TWO_TOKEN_FINAL_CHARS = 6
DEFAULT_ECHO_CONTAINMENT_THRESHOLD = 0.75
DEFAULT_ECHO_CHAR_SIMILARITY_THRESHOLD = 0.80
DEFAULT_ECHO_CUTOFF_CUSHION_WORDS = 6
DEFAULT_BARGE_IN_MIN_PARTIAL_TOKENS = 3
DEFAULT_BARGE_IN_MIN_FINAL_TOKENS = 2
_FUZZY_TOKEN_MIN_LEN = 4
_FUZZY_TOKEN_RATIO = 0.75
EchoDecision = Literal["allow", "hold", "echo"]


def normalize_tokens(text: str) -> tuple[str, ...]:
    return tuple(_TOKEN_RE.findall(text.lower()))


def _is_explicit_barge_in(delta_tokens: tuple[str, ...]) -> bool:
    if len(delta_tokens) == 1:
        return delta_tokens[0] in _EXPLICIT_BARGE_IN_WORDS
    if len(delta_tokens) == 2:
        if delta_tokens in _EXPLICIT_BARGE_IN_PHRASES:
            return True
        return (
            delta_tokens[0] in _EXPLICIT_BARGE_IN_WORDS
            and delta_tokens[1] in _EXPLICIT_BARGE_IN_SUFFIXES
        )
    if len(delta_tokens) == 3 and delta_tokens in _EXPLICIT_BARGE_IN_TRIPLES:
        return True
    return False


def is_explicit_barge_in(text: str) -> bool:
    """Return True for short explicit interruption commands ('stop', 'wait', 'hold on', etc.)."""
    return _is_explicit_barge_in(normalize_tokens(text))


def _is_backchannel_tokens(tokens: tuple[str, ...]) -> bool:
    if not tokens:
        return False
    if tokens in _BACKCHANNEL_PHRASES:
        return True
    if all(tok in _BACKCHANNEL_WORDS for tok in tokens):
        return True
    # Also recognize compositions of backchannel words and two-word phrases (e.g. "yeah got it").
    idx = 0
    while idx < len(tokens):
        if idx + 1 < len(tokens) and tokens[idx : idx + 2] in _BACKCHANNEL_PHRASES:
            idx += 2
        elif tokens[idx] in _BACKCHANNEL_WORDS:
            idx += 1
        else:
            return False
    return True


def is_backchannel(text: str) -> bool:
    """Return True for brief acknowledgments or fillers that should not cut off a speaking agent."""
    return _is_backchannel_tokens(normalize_tokens(text))


def should_barge_in(
    text: str,
    *,
    is_final: bool,
    min_partial_tokens: int = DEFAULT_BARGE_IN_MIN_PARTIAL_TOKENS,
    min_final_tokens: int = DEFAULT_BARGE_IN_MIN_FINAL_TOKENS,
) -> bool:
    """Decide whether a non-echoed STT delta should interrupt an actively speaking agent.

    Explicit interruption commands always interrupt immediately (even on partials). Backchannels
    and filler tokens never interrupt. Other speech requires ``min_partial_tokens`` words while
    still partial or ``min_final_tokens`` words once finalized.
    """
    tokens = normalize_tokens(text)
    if not tokens:
        return False
    if _is_explicit_barge_in(tokens):
        return True
    if _is_backchannel_tokens(tokens):
        return False
    needed = max(1, min_final_tokens if is_final else min_partial_tokens)
    return len(tokens) >= needed


def echo_window_text(
    full_text: str,
    played_text: str,
    *,
    timing_source: str,
    interrupted: bool,
    cushion_words: int = DEFAULT_ECHO_CUTOFF_CUSHION_WORDS,
) -> str:
    """Return the agent text window that may still bleed acoustically after speech ends.

    Untimed TTS (e.g. local ``kokoro-onnx``) estimates ``played_text`` conservatively at 10
    chars/sec for hub transcript accuracy, which can under-report the last words already playing
    through speakers. Adding a small word cushion strictly for ``EchoGuard`` covers that gap
    without exposing an entire unplayed monologue to suppression.
    """
    if not interrupted:
        return full_text or played_text
    if timing_source != "estimated" or cushion_words <= 0 or not full_text:
        return played_text
    full_words = full_text.split()
    played_words = played_text.split()
    if len(played_words) >= len(full_words):
        return full_text
    return " ".join(full_words[: len(played_words) + cushion_words])


def _contains_contiguous(source_tokens: tuple[str, ...], needle: tuple[str, ...]) -> bool:
    count = len(needle)
    if count == 0 or count > len(source_tokens):
        return False
    for i in range(len(source_tokens) - count + 1):
        if source_tokens[i : i + count] == needle:
            return True
    return False


def _tokens_similar(left: str, right: str) -> bool:
    if left == right:
        return True
    min_len = min(len(left), len(right))
    if min_len < _FUZZY_TOKEN_MIN_LEN:
        return False
    if max(len(left), len(right)) > min_len * 1.6 + 1:
        return False
    return difflib.SequenceMatcher(None, left, right).ratio() >= _FUZZY_TOKEN_RATIO


def _matches_ordered_window(
    delta_tokens: tuple[str, ...],
    source_tokens: tuple[str, ...],
    *,
    needed: int,
    fuzzy_tokens: bool,
) -> bool:
    count = len(delta_tokens)
    max_span = count + 2
    src_len = len(source_tokens)
    matcher = _tokens_similar if fuzzy_tokens else (lambda a, b: a == b)
    for start in range(src_len):
        limit = min(src_len, start + max_span)
        # Allow a single leading delta token mismatch (e.g. garbled first word from Whisper).
        for di_start in (0, 1):
            if di_start >= count or count - di_start < needed:
                continue
            if not matcher(source_tokens[start], delta_tokens[di_start]):
                continue
            di = di_start
            matched = 0
            for si in range(start, limit):
                if di >= count:
                    break
                if matcher(source_tokens[si], delta_tokens[di]):
                    matched += 1
                    di += 1
                elif di + 1 < count and matcher(source_tokens[si], delta_tokens[di + 1]):
                    # Tolerate one dropped/substituted delta token without losing alignment.
                    matched += 1
                    di += 2
            if matched >= needed:
                return True
    return False


def _matches_joined_similarity(
    delta_tokens: tuple[str, ...],
    source_tokens: tuple[str, ...],
    *,
    char_similarity_threshold: float,
) -> bool:
    count = len(delta_tokens)
    src_len = len(source_tokens)
    if count < 3 or src_len == 0 or char_similarity_threshold >= 1.0:
        return False
    delta_joined = " ".join(delta_tokens)
    delta_len = len(delta_joined)
    if delta_len < 12:
        return False
    min_win = max(1, count - 1)
    max_win = min(src_len, count + 2)
    for win in range(min_win, max_win + 1):
        for start in range(src_len - win + 1):
            cand = " ".join(source_tokens[start : start + win])
            cand_len = len(cand)
            if cand_len == 0:
                continue
            # Cheap length upper-bound check before SequenceMatcher.
            if (2.0 * min(delta_len, cand_len)) / (delta_len + cand_len) < char_similarity_threshold:
                continue
            if difflib.SequenceMatcher(None, delta_joined, cand).ratio() >= char_similarity_threshold:
                return True
    return False


def _matches_active_tokens(
    delta_tokens: tuple[str, ...],
    source_tokens: tuple[str, ...],
    *,
    is_final: bool,
    min_phrase_tokens: int,
    min_two_token_chars: int,
    min_two_token_final_chars: int,
    containment_threshold: float,
    char_similarity_threshold: float,
) -> bool:
    count = len(delta_tokens)
    if count == 0 or not source_tokens:
        return False
    if count == 1:
        # Single words are never finalized as echo; partials are handled via classify_delta().
        return False
    if count == 2:
        joined_len = len(" ".join(delta_tokens))
        min_chars = min_two_token_final_chars if is_final else min_two_token_chars
        if joined_len < min_chars:
            return False
        if is_final and _is_backchannel_tokens(delta_tokens):
            return False
        return _contains_contiguous(source_tokens, delta_tokens)
    if count < min_phrase_tokens:
        return False

    # Contiguous exact window check first.
    if _contains_contiguous(source_tokens, delta_tokens):
        return True

    # Fuzzy ordered match (tolerates dropped words, garbled first word, or ASR token drift).
    needed = max(min_phrase_tokens, math.ceil(count * containment_threshold))
    if _matches_ordered_window(delta_tokens, source_tokens, needed=needed, fuzzy_tokens=False):
        return True
    if _matches_ordered_window(delta_tokens, source_tokens, needed=needed, fuzzy_tokens=True):
        return True

    # Phonetic/split-word ASR drift fallback (e.g. "kokoro-onnx" -> "kokoro wongs").
    return _matches_joined_similarity(
        delta_tokens,
        source_tokens,
        char_similarity_threshold=char_similarity_threshold,
    )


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
        tail_window_ms: float = DEFAULT_ECHO_TAIL_WINDOW_MS,
        min_phrase_tokens: int = DEFAULT_ECHO_MIN_PHRASE_TOKENS,
        min_two_token_chars: int = DEFAULT_ECHO_MIN_TWO_TOKEN_CHARS,
        min_two_token_final_chars: int = DEFAULT_ECHO_MIN_TWO_TOKEN_FINAL_CHARS,
        containment_threshold: float = DEFAULT_ECHO_CONTAINMENT_THRESHOLD,
        char_similarity_threshold: float = DEFAULT_ECHO_CHAR_SIMILARITY_THRESHOLD,
        clock_ms: Callable[[], float] | None = None,
    ) -> None:
        self.tail_window_ms = max(0.0, tail_window_ms)
        self.min_phrase_tokens = max(2, min_phrase_tokens)
        self.min_two_token_chars = max(1, min_two_token_chars)
        self.min_two_token_final_chars = max(1, min_two_token_final_chars)
        self.containment_threshold = min(1.0, max(0.5, containment_threshold))
        self.char_similarity_threshold = min(1.0, max(0.6, char_similarity_threshold))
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
        match_kwargs = {
            "is_final": is_final,
            "min_phrase_tokens": self.min_phrase_tokens,
            "min_two_token_chars": self.min_two_token_chars,
            "min_two_token_final_chars": self.min_two_token_final_chars,
            "containment_threshold": self.containment_threshold,
            "char_similarity_threshold": self.char_similarity_threshold,
        }
        if any(_matches_active_tokens(delta_tokens, entry.tokens, **match_kwargs) for entry in entries):
            return "echo"
        # Catch bleed spanning two consecutive active/tail turns in the same call.
        if len(entries) > 1 and len(delta_tokens) >= self.min_phrase_tokens:
            combined: list[str] = []
            for entry in entries:
                combined.extend(entry.tokens)
            if _matches_active_tokens(delta_tokens, tuple(combined), **match_kwargs):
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
