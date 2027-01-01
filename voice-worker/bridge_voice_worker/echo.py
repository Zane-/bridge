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
DEFAULT_ECHO_ONSET_TAIL_WINDOW_MS = 250.0
DEFAULT_ECHO_NO_ONSET_TAIL_WINDOW_MS = 600.0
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
_DRIFT_RESIDUAL_MIN_RATIO = 0.4
_MAX_JOINED_SIMILARITY_TOKENS = 12
_NEGATION_CONTRACTION_STEMS = frozenset(
    {
        "ain",
        "aren",
        "can",
        "couldn",
        "didn",
        "doesn",
        "don",
        "hadn",
        "hasn",
        "haven",
        "isn",
        "mustn",
        "needn",
        "shan",
        "shouldn",
        "wasn",
        "weren",
        "won",
        "wouldn",
    }
)
_NEGATION_WORDS = frozenset(
    {
        "no",
        "not",
        "never",
        "nope",
        "nah",
        "none",
        "nothing",
        "neither",
        "nor",
        "cannot",
        "without",
        "aint",
        "arent",
        "cant",
        "couldnt",
        "didnt",
        "doesnt",
        "dont",
        "hadnt",
        "hasnt",
        "havent",
        "isnt",
        "mustnt",
        "neednt",
        "shant",
        "shouldnt",
        "wasnt",
        "werent",
        "wont",
        "wouldnt",
    }
)
_CRITICAL_WORDS = (
    _EXPLICIT_BARGE_IN_WORDS
    | _NEGATION_WORDS
    | {"hang", "excuse", "abort", "undo", "revert", "skip", "wrong", "actually", "instead"}
)
EchoDecision = Literal["allow", "hold", "echo"]


def _critical_token_indices(tokens: tuple[str, ...]) -> frozenset[int]:
    """Return token indices of negation/command words (including split ``n't`` contractions)."""
    indices: set[int] = set()
    for i, tok in enumerate(tokens):
        if tok in _CRITICAL_WORDS:
            indices.add(i)
        elif tok == "t" and i > 0 and tokens[i - 1] in _NEGATION_CONTRACTION_STEMS:
            indices.add(i - 1)
            indices.add(i)
    return frozenset(indices)


def _negation_token_indices(tokens: tuple[str, ...]) -> frozenset[int]:
    """Return token indices of negation words (including split ``n't`` contractions)."""
    indices: set[int] = set()
    for i, tok in enumerate(tokens):
        if tok in _NEGATION_WORDS:
            indices.add(i)
        elif tok == "t" and i > 0 and tokens[i - 1] in _NEGATION_CONTRACTION_STEMS:
            indices.add(i - 1)
            indices.add(i)
    return frozenset(indices)


def _contraction_pairs(tokens: tuple[str, ...]) -> tuple[tuple[int, int], ...]:
    return tuple(
        (i - 1, i)
        for i, tok in enumerate(tokens)
        if tok == "t" and i > 0 and tokens[i - 1] in _NEGATION_CONTRACTION_STEMS
    )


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
    if left in _CRITICAL_WORDS or right in _CRITICAL_WORDS:
        return False
    min_len = min(len(left), len(right))
    if min_len < _FUZZY_TOKEN_MIN_LEN:
        return False
    if max(len(left), len(right)) > min_len * 1.6 + 1:
        return False
    matcher = difflib.SequenceMatcher(None, left, right)
    if matcher.real_quick_ratio() < _FUZZY_TOKEN_RATIO:
        return False
    if matcher.quick_ratio() < _FUZZY_TOKEN_RATIO:
        return False
    return matcher.ratio() >= _FUZZY_TOKEN_RATIO


def _matches_ordered_window(
    delta_tokens: tuple[str, ...],
    source_tokens: tuple[str, ...],
    *,
    needed: int,
    fuzzy_tokens: bool,
    delta_critical: frozenset[int],
    source_negations: frozenset[int],
    delta_contractions: tuple[tuple[int, int], ...],
) -> bool:
    count = len(delta_tokens)
    max_span = count + 2
    src_len = len(source_tokens)

    def _token_match(si: int, di: int) -> bool:
        if source_tokens[si] == delta_tokens[di]:
            return True
        if not fuzzy_tokens or di in delta_critical:
            return False
        return _tokens_similar(source_tokens[si], delta_tokens[di])

    for start in range(src_len):
        limit = min(src_len, start + max_span)
        # Allow a single leading delta token mismatch (e.g. garbled first word from Whisper),
        # unless that leading token is a negation or command word.
        for di_start in (0, 1):
            if di_start == 1 and 0 in delta_critical:
                continue
            if di_start >= count or count - di_start < needed:
                continue
            if not _token_match(start, di_start):
                continue
            di = di_start
            matched_di_to_si: dict[int, int] = {}
            matched_sis: set[int] = set()
            first_si = start
            last_si = start
            for si in range(start, limit):
                if di >= count:
                    break
                if _token_match(si, di):
                    matched_di_to_si[di] = si
                    matched_sis.add(si)
                    last_si = si
                    di += 1
                elif di not in delta_critical and di + 1 < count and _token_match(si, di + 1):
                    # Tolerate one dropped/substituted non-critical delta token without losing alignment.
                    matched_di_to_si[di + 1] = si
                    matched_sis.add(si)
                    last_si = si
                    di += 2
            if len(matched_di_to_si) < needed:
                continue
            if not delta_critical.issubset(matched_di_to_si):
                continue
            if any(
                matched_di_to_si[second] != matched_di_to_si[first] + 1
                for first, second in delta_contractions
            ):
                continue
            # Never suppress when the spanned agent window contained a negation word the delta dropped.
            if any(first_si <= nsi <= last_si and nsi not in matched_sis for nsi in source_negations):
                continue
            return True
    return False


def _matches_joined_similarity(
    delta_tokens: tuple[str, ...],
    source_tokens: tuple[str, ...],
    *,
    char_similarity_threshold: float,
    delta_critical: frozenset[int],
    source_negations: frozenset[int],
) -> bool:
    count = len(delta_tokens)
    src_len = len(source_tokens)
    if (
        count < 3
        or count > _MAX_JOINED_SIMILARITY_TOKENS
        or src_len == 0
        or char_similarity_threshold >= 1.0
        or delta_critical
    ):
        return False
    delta_joined = " ".join(delta_tokens)
    delta_len = len(delta_joined)
    if delta_len < 12:
        return False
    min_win = max(1, count - 1)
    max_win = min(src_len, count + 2)
    matcher = difflib.SequenceMatcher(None, "", delta_joined)
    for win in range(min_win, max_win + 1):
        for start in range(src_len - win + 1):
            if any(start <= nsi < start + win for nsi in source_negations):
                continue
            cand = " ".join(source_tokens[start : start + win])
            cand_len = len(cand)
            if cand_len == 0:
                continue
            # Cheap length upper-bound check before SequenceMatcher.
            if (2.0 * min(delta_len, cand_len)) / (delta_len + cand_len) < char_similarity_threshold:
                continue
            matcher.set_seq1(cand)
            if matcher.real_quick_ratio() < char_similarity_threshold:
                continue
            if matcher.quick_ratio() < char_similarity_threshold:
                continue
            if matcher.ratio() >= char_similarity_threshold:
                return True
    return False


def _drift_ok(
    delta_tokens: tuple[str, ...],
    source_tokens: tuple[str, ...],
    *,
    source_negations: frozenset[int] = frozenset(),
) -> bool:
    """Confirm non-exact matches look like ASR drift rather than a changed ordinary word."""
    n = len(delta_tokens)
    src_len = len(source_tokens)
    if n == 0 or src_len == 0:
        return False
    # Precompute prefix/suffix similar-token runs per start/end index to avoid re-scoring across wins.
    prefix = [0] * src_len
    for start in range(src_len):
        limit = min(n, src_len - start)
        p = 0
        while p < limit and _tokens_similar(source_tokens[start + p], delta_tokens[p]):
            p += 1
        prefix[start] = p
    suffix = [0] * (src_len + 1)
    for end in range(1, src_len + 1):
        limit = min(n, end)
        s = 0
        while s < limit and _tokens_similar(source_tokens[end - 1 - s], delta_tokens[n - 1 - s]):
            s += 1
        suffix[end] = s
    best = (-1, 0.0)
    for win in range(max(1, n - 2), min(src_len, n + 2) + 1):
        limit = min(n, win)
        for start in range(src_len - win + 1):
            end = start + win
            p = min(prefix[start], limit)
            s = min(suffix[end], limit - p)
            matched = p + s
            if matched < best[0]:
                continue
            if any(start + p <= nsi < end - s for nsi in source_negations):
                continue
            left_d = delta_tokens[p : n - s]
            left_s = source_tokens[start + p : end - s]
            if not left_d:
                score = 1.0
            elif any(ch.isdigit() for tok in left_d for ch in tok):
                score = 0.0
            else:
                score = difflib.SequenceMatcher(None, "".join(left_s), "".join(left_d)).ratio()
            best = max(best, (matched, score))
    return best[1] >= _DRIFT_RESIDUAL_MIN_RATIO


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

    # Contiguous exact window check first (preserves every word including negations/commands in place).
    if _contains_contiguous(source_tokens, delta_tokens):
        return True

    delta_critical = _critical_token_indices(delta_tokens)
    delta_contractions = _contraction_pairs(delta_tokens)
    source_negations = _negation_token_indices(source_tokens)

    # Fuzzy ordered match (tolerates dropped/drifted non-critical words only),
    # followed by phonetic/split-word ASR drift fallback (e.g. "kokoro-onnx" -> "kokoro wongs").
    needed = max(min_phrase_tokens, math.ceil(count * containment_threshold))
    matched = (
        _matches_ordered_window(
            delta_tokens,
            source_tokens,
            needed=needed,
            fuzzy_tokens=False,
            delta_critical=delta_critical,
            source_negations=source_negations,
            delta_contractions=delta_contractions,
        )
        or _matches_ordered_window(
            delta_tokens,
            source_tokens,
            needed=needed,
            fuzzy_tokens=True,
            delta_critical=delta_critical,
            source_negations=source_negations,
            delta_contractions=delta_contractions,
        )
        or _matches_joined_similarity(
            delta_tokens,
            source_tokens,
            char_similarity_threshold=char_similarity_threshold,
            delta_critical=delta_critical,
            source_negations=source_negations,
        )
    )
    if not matched:
        return False
    return _drift_ok(delta_tokens, source_tokens, source_negations=source_negations)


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
        onset_tail_window_ms: float = DEFAULT_ECHO_ONSET_TAIL_WINDOW_MS,
        no_onset_tail_window_ms: float = DEFAULT_ECHO_NO_ONSET_TAIL_WINDOW_MS,
        min_phrase_tokens: int = DEFAULT_ECHO_MIN_PHRASE_TOKENS,
        min_two_token_chars: int = DEFAULT_ECHO_MIN_TWO_TOKEN_CHARS,
        min_two_token_final_chars: int = DEFAULT_ECHO_MIN_TWO_TOKEN_FINAL_CHARS,
        containment_threshold: float = DEFAULT_ECHO_CONTAINMENT_THRESHOLD,
        char_similarity_threshold: float = DEFAULT_ECHO_CHAR_SIMILARITY_THRESHOLD,
        clock_ms: Callable[[], float] | None = None,
    ) -> None:
        self.tail_window_ms = max(0.0, tail_window_ms)
        self.onset_tail_window_ms = max(0.0, onset_tail_window_ms)
        self.no_onset_tail_window_ms = max(0.0, no_onset_tail_window_ms)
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

    def _window_eligible(
        self,
        entry: _ActiveSpeechWindow,
        *,
        now_ms: float,
        onset_ms: float | None,
    ) -> bool:
        if entry.ended_at_ms is None:
            return True
        if onset_ms is not None:
            allowance = min(self.tail_window_ms, self.onset_tail_window_ms)
            if allowance <= 0.0:
                return False
            return onset_ms <= entry.ended_at_ms + allowance
        # Providers without audio onset timestamps fall back to the 600 ms tail.
        allowance = min(self.tail_window_ms, self.no_onset_tail_window_ms)
        if allowance <= 0.0:
            return False
        return (now_ms - entry.ended_at_ms) <= allowance

    def classify_delta(
        self,
        call_id: str,
        text: str,
        *,
        is_final: bool,
        onset_ms: float | None = None,
    ) -> EchoDecision:
        """Return ``'echo'``, ``'hold'`` (growing 1-2 word partial matching agent), or ``'allow'``."""
        now = self._clock_ms()
        pruned = self._prune(call_id, now)
        if not pruned:
            return "allow"
        entries = [entry for entry in pruned if self._window_eligible(entry, now_ms=now, onset_ms=onset_ms)]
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

    def is_echo(self, call_id: str, text: str, *, onset_ms: float | None = None) -> bool:
        return self.classify_delta(call_id, text, is_final=True, onset_ms=onset_ms) == "echo"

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
