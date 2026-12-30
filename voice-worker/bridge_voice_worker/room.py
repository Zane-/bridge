"""Room abstraction decoupling VoiceWorkerRuntime from livekit-rtc (zero API secrets on worker)."""

from __future__ import annotations

import asyncio
from collections.abc import AsyncIterator, Callable
from dataclasses import dataclass
from typing import Any, Protocol

from .protocol import HubCall, HubTicket, extract_human_handle, should_transcribe_track
from .vendors import TtsChunk


@dataclass(frozen=True)
class HumanAudioTrack:
    """Verified remote ``user:*`` audio track subscribed by the worker listener."""

    identity: str
    handle: str
    frames: AsyncIterator[bytes]


class AgentPublisher(Protocol):
    """Publish-only LiveKit connection speaking for one ``agent:<id>`` participant."""

    async def play_chunk(self, chunk: TtsChunk, cancel_event: asyncio.Event) -> int:
        """Send one synthesized chunk to playout and return samples actually played."""
        ...

    async def interrupt(self) -> None:
        """Stop playout and clear any buffered audio immediately."""
        ...

    async def close(self) -> None: ...


class CallRoom(Protocol):
    """Listener connection (``worker``) plus per-agent speaker connections for one call."""

    async def start(
        self,
        on_human_track: Callable[[HumanAudioTrack], None],
        on_human_left: Callable[[str], None],
    ) -> None: ...

    async def connect_agent(self, agent_id: str, ticket: HubTicket) -> AgentPublisher: ...

    async def disconnect_agent(self, agent_id: str) -> None: ...

    async def close(self) -> None: ...


class CallRoomFactory(Protocol):
    async def open_call_room(self, call: HubCall, worker_ticket: HubTicket) -> CallRoom: ...


class LiveKitAgentPublisher:
    """Streams PCM frames into a publish-only ``agent:<id>`` LiveKit room connection."""

    def __init__(self, agent_id: str, ticket: HubTicket, rtc_module: Any) -> None:
        self._agent_id = agent_id
        self._ticket = ticket
        self._rtc = rtc_module
        self._room: Any = rtc_module.Room()
        self._source: Any = None
        self._sample_rate_hz: int | None = None
        self._connected = False

    async def connect(self) -> None:
        await self._room.connect(self._ticket.url, self._ticket.token)
        self._connected = True

    async def _ensure_track(self, sample_rate_hz: int) -> Any:
        if self._source is not None:
            return self._source
        source = self._rtc.AudioSource(sample_rate_hz, 1)
        track = self._rtc.LocalAudioTrack.create_audio_track(f"agent-{self._agent_id}", source)
        options = self._rtc.TrackPublishOptions(source=self._rtc.TrackSource.SOURCE_MICROPHONE)
        await self._room.local_participant.publish_track(track, options)
        self._source = source
        self._sample_rate_hz = sample_rate_hz
        return source

    async def play_chunk(self, chunk: TtsChunk, cancel_event: asyncio.Event) -> int:
        if cancel_event.is_set() or chunk.pcm_samples <= 0:
            return 0
        source = await self._ensure_track(chunk.sample_rate_hz)
        pcm = chunk.pcm_bytes
        if not pcm:
            pcm = b"\x00\x00" * chunk.pcm_samples
        frame = self._rtc.AudioFrame(
            data=pcm,
            sample_rate=chunk.sample_rate_hz,
            num_channels=1,
            samples_per_channel=chunk.pcm_samples,
        )
        await source.capture_frame(frame)
        if cancel_event.is_set():
            queued_secs = float(getattr(source, "queued_duration", 0.0) or 0.0)
            await self.interrupt()
            queued_samples = int(round(queued_secs * chunk.sample_rate_hz))
            return max(0, chunk.pcm_samples - min(chunk.pcm_samples, queued_samples))
        return chunk.pcm_samples

    async def interrupt(self) -> None:
        if self._source is not None:
            clear = getattr(self._source, "clear_queue", None)
            if callable(clear):
                clear()

    async def close(self) -> None:
        await self.interrupt()
        if self._connected:
            self._connected = False
            await self._room.disconnect()


class LiveKitCallRoom:
    """Connects the subscribe-only ``worker`` ear and per-agent publish-only rooms."""

    def __init__(self, worker_ticket: HubTicket, rtc_module: Any) -> None:
        self._worker_ticket = worker_ticket
        self._rtc = rtc_module
        self._room: Any = rtc_module.Room()
        self._agents: dict[str, LiveKitAgentPublisher] = {}
        self._connected = False

    async def start(
        self,
        on_human_track: Callable[[HumanAudioTrack], None],
        on_human_left: Callable[[str], None],
    ) -> None:
        @self._room.on("track_subscribed")
        def _on_track_subscribed(
            track: Any,
            _publication: Any,
            participant: Any,
        ) -> None:
            if track.kind != self._rtc.TrackKind.TRACK_KIND_AUDIO:
                return
            own_id = self._room.local_participant.identity
            kind = str(participant.attributes.get("bridge_kind", "human"))
            if not should_transcribe_track(participant.identity, kind, own_id):
                return
            handle = extract_human_handle(participant.identity)
            if handle is None:
                return

            async def _frames() -> AsyncIterator[bytes]:
                stream = self._rtc.AudioStream(track)
                try:
                    async for event in stream:
                        frame = event.frame
                        yield bytes(frame.data)
                finally:
                    aclose = getattr(stream, "aclose", None)
                    if callable(aclose):
                        await aclose()

            on_human_track(
                HumanAudioTrack(identity=participant.identity, handle=handle, frames=_frames())
            )

        @self._room.on("participant_disconnected")
        def _on_participant_disconnected(participant: Any) -> None:
            handle = extract_human_handle(participant.identity)
            if handle is not None:
                on_human_left(handle)

        await self._room.connect(self._worker_ticket.url, self._worker_ticket.token)
        self._connected = True

    async def connect_agent(self, agent_id: str, ticket: HubTicket) -> AgentPublisher:
        existing = self._agents.get(agent_id)
        if existing is not None:
            return existing
        publisher = LiveKitAgentPublisher(agent_id, ticket, self._rtc)
        await publisher.connect()
        self._agents[agent_id] = publisher
        return publisher

    async def disconnect_agent(self, agent_id: str) -> None:
        publisher = self._agents.pop(agent_id, None)
        if publisher is not None:
            await publisher.close()

    async def close(self) -> None:
        for agent_id in list(self._agents):
            await self.disconnect_agent(agent_id)
        if self._connected:
            self._connected = False
            await self._room.disconnect()


class LiveKitCallRoomFactory:
    """Lazy-importing factory creating LiveKit rooms strictly from hub-minted tickets."""

    def __init__(self, rtc_module: Any = None) -> None:
        self._rtc = rtc_module

    def _load_rtc(self) -> Any:
        if self._rtc is not None:
            return self._rtc
        try:
            from livekit import rtc  # type: ignore[import-not-found]
        except ImportError as exc:
            raise RuntimeError(
                f"livekit is not installed ({exc}). Install with: cd voice-worker && uv sync --extra livekit"
            ) from exc
        self._rtc = rtc
        return rtc

    async def open_call_room(self, call: HubCall, worker_ticket: HubTicket) -> CallRoom:
        del call
        return LiveKitCallRoom(worker_ticket, self._load_rtc())
