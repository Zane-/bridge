"""Vendor-agnostic STT/TTS/Router interfaces with hermetic fakes for tests & E2E."""

from __future__ import annotations

import asyncio
from collections.abc import AsyncIterator
from dataclasses import dataclass
from typing import Protocol

from .playback import WordTiming
from .protocol import RouteRequest, RouteResponse, TranscriptDelta


@dataclass(frozen=True)
class TtsChunk:
    """One synthesized PCM chunk plus optional aligned word timings."""

    pcm_samples: int
    sample_rate_hz: int
    timings: tuple[WordTiming, ...] = ()
    pcm_bytes: bytes = b""
    chars_synthesized: int = 0


class SttProvider(Protocol):
    async def transcribe(
        self,
        call_id: str,
        speaker_id: str,
        speaker_kind: str,
        audio_frames: AsyncIterator[bytes],
    ) -> AsyncIterator[TranscriptDelta]: ...


class TtsProvider(Protocol):
    async def synthesize_stream(
        self,
        text: str,
        voice_id: str,
        cancel_event: asyncio.Event,
    ) -> AsyncIterator[TtsChunk]: ...


class RouterProvider(Protocol):
    label: str
    """What the call's disclosure says the transcript is sent to."""

    async def route(self, req: RouteRequest) -> RouteResponse: ...


class FakeSttProvider:
    """Deterministic STT fake yielding partial then final caption deltas."""

    def __init__(self, script: list[str] | None = None) -> None:
        self._script = script or ["Checking the voice worker pipeline."]
        self._seq = 0

    async def transcribe(
        self,
        call_id: str,
        speaker_id: str,
        speaker_kind: str,
        audio_frames: AsyncIterator[bytes],
    ) -> AsyncIterator[TranscriptDelta]:
        idx = 0
        async for _ in audio_frames:
            text = self._script[min(idx, len(self._script) - 1)]
            words = text.split()
            if len(words) > 1:
                self._seq += 1
                yield TranscriptDelta(
                    call_id=call_id,
                    speaker_id=speaker_id,
                    speaker_kind="human" if speaker_kind == "human" else "agent",
                    text=" ".join(words[: max(1, len(words) // 2)]),
                    is_final=False,
                    seq=self._seq,
                )
            self._seq += 1
            yield TranscriptDelta(
                call_id=call_id,
                speaker_id=speaker_id,
                speaker_kind="human" if speaker_kind == "human" else "agent",
                text=text,
                is_final=True,
                seq=self._seq,
            )
            idx += 1


class FakeTtsProvider:
    """Deterministic word-timed TTS fake honoring ``cancel_event`` mid-stream."""

    def __init__(self, sample_rate_hz: int = 24_000, ms_per_word: float = 250.0) -> None:
        self.sample_rate_hz = sample_rate_hz
        self.ms_per_word = ms_per_word
        self.synthesized_chars = 0
        self.cancelled_mid_stream = False

    def list_voices(self) -> list[str]:
        return ["fake-a", "fake-b", "fake-c"]

    async def synthesize_stream(
        self,
        text: str,
        voice_id: str,
        cancel_event: asyncio.Event,
    ) -> AsyncIterator[TtsChunk]:
        del voice_id
        self.cancelled_mid_stream = False
        words = text.split()
        samples_per_word = int(self.sample_rate_hz * (self.ms_per_word / 1000.0))
        elapsed_ms = 0.0
        for idx, word in enumerate(words):
            if cancel_event.is_set():
                self.cancelled_mid_stream = True
                return
            chunk_chars = len(word) + (1 if idx > 0 else 0)
            self.synthesized_chars += chunk_chars
            timing = WordTiming(word=word, start_ms=elapsed_ms, end_ms=elapsed_ms + self.ms_per_word)
            elapsed_ms += self.ms_per_word
            yield TtsChunk(
                pcm_samples=samples_per_word,
                sample_rate_hz=self.sample_rate_hz,
                timings=(timing,),
                chars_synthesized=chunk_chars,
            )
            await asyncio.sleep(0)


class FakeRouterProvider:
    """Deterministic cheap-router fake waking agents whose name or keyword matches."""

    label = "stand-in router"

    def __init__(self, wake_on_keywords: dict[str, tuple[str, ...]] | None = None) -> None:
        self._keywords = wake_on_keywords or {}

    async def route(self, req: RouteRequest) -> RouteResponse:
        said = " ".join(line.text for line in req.lines if line.kind == "human").lower()
        wake: list[str] = []
        for agent in req.agents:
            terms = self._keywords.get(agent.agent_id, (agent.agent_id, *agent.names))
            if any(term.lower() in said for term in terms):
                wake.append(agent.agent_id)
        return RouteResponse(
            wake=tuple(wake),
            withdraw=(),
            reason="fake keyword match" if wake else "no relevant match",
            input_tokens=max(1, len(said) // 4),
            output_tokens=12,
        )
