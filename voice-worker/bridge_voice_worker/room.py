"""Room abstraction decoupling VoiceWorkerRuntime from livekit-rtc (zero API secrets on worker)."""

from __future__ import annotations

import asyncio
from collections.abc import AsyncIterator, Callable
from dataclasses import dataclass
from typing import Any, Protocol

from .protocol import HubCall, HubTicket, extract_human_handle, should_transcribe_track
from .vendors import TtsChunk


HUMAN_AUDIO_SAMPLE_RATE_HZ = 16_000


@dataclass(frozen=True)
class HumanAudioTrack:
    """Verified remote ``user:*`` audio track subscribed by the worker listener."""

    identity: str
    handle: str
    frames: AsyncIterator[bytes]
    sample_rate_hz: int | None = None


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

    buffers_audio = True

    def __init__(self, agent_id: str, ticket: HubTicket, rtc_module: Any) -> None:
        self._agent_id = agent_id
        self._ticket = ticket
        self._rtc = rtc_module
        self._room: Any = rtc_module.Room()
        self._source: Any = None
        self._sample_rate_hz: int | None = None
        self._connected = False
        self._captured_samples = 0
        self._played_floor_samples = 0
        self._frozen_played_samples: int | None = None

    @property
    def is_connected(self) -> bool:
        return self._connected

    async def connect(self) -> None:
        @self._room.on("disconnected")
        def _on_disconnected(*_args: Any) -> None:
            self._connected = False

        await self._room.connect(self._ticket.url, self._ticket.token)
        self._connected = True

    def begin_speech(self) -> None:
        self._captured_samples = 0
        self._played_floor_samples = 0
        self._frozen_played_samples = None

    def _compute_played_samples(self) -> int:
        if self._frozen_played_samples is not None:
            return self._frozen_played_samples
        if self._captured_samples <= 0 or self._source is None or not self._sample_rate_hz:
            return self._played_floor_samples
        queued_secs = float(getattr(self._source, "queued_duration", 0.0) or 0.0)
        queued_samples = max(0, int(round(queued_secs * self._sample_rate_hz)))
        played = max(self._played_floor_samples, self._captured_samples - min(self._captured_samples, queued_samples))
        self._played_floor_samples = min(self._captured_samples, played)
        return self._played_floor_samples

    def played_samples(self) -> int:
        return self._compute_played_samples()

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
        prev_played = self._compute_played_samples()
        await source.capture_frame(frame)
        self._captured_samples += chunk.pcm_samples
        if cancel_event.is_set():
            await self.interrupt()
        curr_played = self._compute_played_samples()
        return max(0, curr_played - prev_played)

    async def wait_for_playout(self, cancel_event: asyncio.Event) -> None:
        """Wait until queued audio finishes playing or ``cancel_event`` fires."""
        if self._source is None or cancel_event.is_set():
            return
        native_wait = getattr(self._source, "wait_for_playout", None)
        if callable(native_wait):
            wait_task = asyncio.create_task(native_wait())
            cancel_task = asyncio.create_task(cancel_event.wait())
            done, pending = await asyncio.wait(
                {wait_task, cancel_task}, return_when=asyncio.FIRST_COMPLETED
            )
            for task in pending:
                task.cancel()
            if pending:
                await asyncio.gather(*pending, return_exceptions=True)
            if wait_task in done and not cancel_event.is_set():
                self._played_floor_samples = self._captured_samples
            return
        while not cancel_event.is_set():
            queued_secs = float(getattr(self._source, "queued_duration", 0.0) or 0.0)
            if queued_secs <= 0.0:
                self._played_floor_samples = self._captured_samples
                return
            try:
                await asyncio.wait_for(cancel_event.wait(), timeout=min(0.05, max(0.005, queued_secs)))
                return
            except asyncio.TimeoutError:
                self._compute_played_samples()

    async def interrupt(self) -> None:
        if self._source is not None:
            # Measure queued_duration BEFORE clear_queue() resets it to 0.
            if self._frozen_played_samples is None:
                self._frozen_played_samples = self._compute_played_samples()
            clear = getattr(self._source, "clear_queue", None)
            if callable(clear):
                clear()

    async def close(self) -> None:
        await self.interrupt()
        if self._connected:
            self._connected = False
            await self._room.disconnect()


def _open_audio_stream(
    rtc_module: Any,
    track: Any,
    *,
    sample_rate_hz: int = 16_000,
    num_channels: int = 1,
) -> Any:
    """Open a mono int16 PCM ``AudioStream`` resampled to 16 kHz (never silently omit rate)."""
    audio_stream_cls = rtc_module.AudioStream
    from_track = getattr(audio_stream_cls, "from_track", None)
    if callable(from_track):
        return from_track(track=track, sample_rate=sample_rate_hz, num_channels=num_channels)
    return audio_stream_cls(track, sample_rate=sample_rate_hz, num_channels=num_channels)


def _audio_track_kind(rtc_module: Any) -> Any:
    """Return the LiveKit audio TrackKind enum value (KIND_AUDIO in livekit 1.x)."""
    track_kind = rtc_module.TrackKind
    kind = getattr(track_kind, "KIND_AUDIO", None)
    if kind is not None:
        return kind
    return track_kind.TRACK_KIND_AUDIO


def _is_duplicate_identity_reason(reason: Any, rtc_module: Any) -> bool:
    if reason is None:
        return False
    reason_enum = getattr(rtc_module, "DisconnectReason", None)
    duplicate_val = getattr(reason_enum, "DUPLICATE_IDENTITY", None) if reason_enum is not None else None
    if duplicate_val is not None and reason == duplicate_val:
        return True
    name = getattr(reason, "name", None)
    if isinstance(name, str) and name.upper() == "DUPLICATE_IDENTITY":
        return True
    if isinstance(reason, str) and reason.upper() == "DUPLICATE_IDENTITY":
        return True
    # LiveKit proto DisconnectReason.DUPLICATE_IDENTITY == 2.
    if isinstance(reason, int) and not isinstance(reason, bool) and reason == 2:
        return True
    return False


class LiveKitCallRoom:
    """Connects the subscribe-only ``worker`` ear and per-agent publish-only rooms."""

    def __init__(self, worker_ticket: HubTicket, rtc_module: Any) -> None:
        self._worker_ticket = worker_ticket
        self._rtc = rtc_module
        self._room: Any = rtc_module.Room()
        self._agents: dict[str, LiveKitAgentPublisher] = {}
        self._connected = False
        self._closing = False

    def has_remote_identity(self, identity: str) -> bool:
        remotes = getattr(self._room, "remote_participants", None)
        if not isinstance(remotes, dict):
            return False
        return any(getattr(p, "identity", None) == identity for p in remotes.values())

    def _subscribe_if_human_audio(self, publication: Any, participant: Any) -> None:
        if getattr(publication, "kind", None) != _audio_track_kind(self._rtc):
            return
        own_id = self._room.local_participant.identity
        attrs = getattr(participant, "attributes", None) or {}
        kind = str(attrs.get("bridge_kind", "human"))
        if should_transcribe_track(participant.identity, kind, own_id):
            set_sub = getattr(publication, "set_subscribed", None)
            if callable(set_sub):
                set_sub(True)

    async def start(
        self,
        on_human_track: Callable[[HumanAudioTrack], None],
        on_human_left: Callable[[str], None],
        on_disconnected: Callable[[], None] | None = None,
    ) -> None:
        @self._room.on("track_published")
        def _on_track_published(publication: Any, participant: Any) -> None:
            self._subscribe_if_human_audio(publication, participant)

        @self._room.on("track_subscribed")
        def _on_track_subscribed(
            track: Any,
            _publication: Any,
            participant: Any,
        ) -> None:
            if track.kind != _audio_track_kind(self._rtc):
                return
            own_id = self._room.local_participant.identity
            attrs = getattr(participant, "attributes", None) or {}
            kind = str(attrs.get("bridge_kind", "human"))
            if not should_transcribe_track(participant.identity, kind, own_id):
                return
            handle = extract_human_handle(participant.identity)
            if handle is None:
                return

            async def _frames() -> AsyncIterator[bytes]:
                stream = _open_audio_stream(
                    self._rtc,
                    track,
                    sample_rate_hz=HUMAN_AUDIO_SAMPLE_RATE_HZ,
                    num_channels=1,
                )
                try:
                    async for event in stream:
                        frame = event.frame
                        yield bytes(frame.data)
                finally:
                    aclose = getattr(stream, "aclose", None)
                    if callable(aclose):
                        await aclose()

            on_human_track(
                HumanAudioTrack(
                    identity=participant.identity,
                    handle=handle,
                    frames=_frames(),
                    sample_rate_hz=HUMAN_AUDIO_SAMPLE_RATE_HZ,
                )
            )

        @self._room.on("participant_disconnected")
        def _on_participant_disconnected(participant: Any, *args: Any) -> None:
            reason = args[0] if args else getattr(participant, "disconnect_reason", None)
            if _is_duplicate_identity_reason(reason, self._rtc):
                return
            if self.has_remote_identity(participant.identity):
                return
            handle = extract_human_handle(participant.identity)
            if handle is not None:
                on_human_left(handle)

        @self._room.on("disconnected")
        def _on_disconnected(*_args: Any) -> None:
            self._connected = False
            if not self._closing and on_disconnected is not None:
                on_disconnected()

        room_options_cls = getattr(self._rtc, "RoomOptions", None)
        if callable(room_options_cls):
            options = room_options_cls(auto_subscribe=False)
            await self._room.connect(self._worker_ticket.url, self._worker_ticket.token, options=options)
        else:
            await self._room.connect(self._worker_ticket.url, self._worker_ticket.token)
        self._connected = True

        # Subscribe explicitly to audio tracks already published before the worker joined.
        remotes = getattr(self._room, "remote_participants", None)
        if isinstance(remotes, dict):
            for participant in remotes.values():
                pubs = getattr(participant, "track_publications", None)
                if isinstance(pubs, dict):
                    for publication in pubs.values():
                        self._subscribe_if_human_audio(publication, participant)

    async def connect_agent(self, agent_id: str, ticket: HubTicket) -> AgentPublisher:
        existing = self._agents.get(agent_id)
        if existing is not None and existing.is_connected:
            return existing
        if existing is not None:
            await self.disconnect_agent(agent_id)
        publisher = LiveKitAgentPublisher(agent_id, ticket, self._rtc)
        await publisher.connect()
        self._agents[agent_id] = publisher
        return publisher

    async def disconnect_agent(self, agent_id: str) -> None:
        publisher = self._agents.pop(agent_id, None)
        if publisher is not None:
            await publisher.close()

    async def close(self) -> None:
        self._closing = True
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
