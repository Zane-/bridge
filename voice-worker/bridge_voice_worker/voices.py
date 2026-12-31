"""Which voices this worker offers, and the samples Settings plays (``docs/voice-protocol.md``)."""

from __future__ import annotations

import asyncio
import io
import re
import wave
from collections.abc import Iterable, Mapping
from typing import Any

MAX_VOICES = 200
MAX_PREVIEW_SECS = 20
_VOICE_ID = re.compile(r"[A-Za-z0-9_.-]{1,64}")


def voices_for_language(available: Iterable[str], lang: str, default_voice: str) -> list[str]:
    """Kokoro voices that suit ``lang``, the default first, then alternating female and male.

    A Kokoro voice name starts with its language (``a`` American, ``b`` British, ``j`` Japanese and
    so on) and its gender (``f`` or ``m``). Neighbours in the list are the ones agents are most
    likely to be given, so they should sound as unlike each other as possible.
    """
    code = lang.strip().lower()
    if code.startswith("en"):
        prefixes = ("b", "a") if code == "en-gb" else ("a", "b")
    else:
        first = {"es": "e", "fr": "f", "hi": "h", "it": "i", "ja": "j", "pt": "p", "zh": "z", "cmn": "z"}
        prefixes = (first.get(code.split("-")[0], default_voice[:1]),)
    # Read once: ``available`` may be an iterator, and each prefix goes through it.
    available = list(available)
    ordered: list[str] = []
    for prefix in prefixes:
        of_prefix = [v for v in available if v[:1] == prefix and v != default_voice]
        female = [v for v in of_prefix if v[1:2] != "m"]
        male = [v for v in of_prefix if v[1:2] == "m"]
        # Start with the gender the default is not.
        pair = (female, male) if default_voice[1:2] == "m" else (male, female)
        for index in range(max(len(female), len(male))):
            ordered.extend(group[index] for group in pair if index < len(group))
    return [default_voice, *ordered]


def build_catalog(tts: Any, voice_map: Mapping[str, str]) -> dict[str, object] | None:
    """The body of ``POST /api/voice/worker/voices``, or None if the engine cannot list voices."""
    list_voices = getattr(tts, "list_voices", None)
    if not callable(list_voices):
        return None
    mapped = {
        agent: voice for agent, voice in voice_map.items() if _VOICE_ID.fullmatch(voice)
    }
    # A voice the worker's settings name is offered even if it is for another language.
    voices = [v for v in dict.fromkeys([*list_voices(), *mapped.values()]) if _VOICE_ID.fullmatch(v)]
    voices = voices[:MAX_VOICES]
    return {
        "voices": voices,
        "agent_voices": {a: v for a, v in list(mapped.items())[:MAX_VOICES] if v in voices},
    }


async def synthesize_wav(tts: Any, text: str, voice_id: str) -> bytes:
    """``text`` in ``voice_id`` as a mono 16-bit WAV, at most ``MAX_PREVIEW_SECS`` long."""
    pcm = bytearray()
    sample_rate_hz = 0
    async for chunk in tts.synthesize_stream(text, voice_id, asyncio.Event()):
        sample_rate_hz = sample_rate_hz or chunk.sample_rate_hz
        # The stand-in engine times words without making sound.
        pcm += chunk.pcm_bytes or bytes(chunk.pcm_samples * 2)
        if len(pcm) >= sample_rate_hz * 2 * MAX_PREVIEW_SECS:
            del pcm[sample_rate_hz * 2 * MAX_PREVIEW_SECS :]
            break
    if not pcm:
        return b""
    out = io.BytesIO()
    with wave.open(out, "wb") as wav:
        wav.setnchannels(1)
        wav.setsampwidth(2)
        wav.setframerate(sample_rate_hz)
        wav.writeframes(bytes(pcm))
    return out.getvalue()
