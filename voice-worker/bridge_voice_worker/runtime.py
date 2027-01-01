"""Voice Worker runtime orchestrating hub SSE events, rooms, STT, TTS, echo guard, and recovery."""

from __future__ import annotations

import asyncio
import inspect
import logging
import time
import uuid
from collections import deque
from collections.abc import AsyncIterator, Awaitable, Callable
from dataclasses import dataclass, field
from datetime import datetime, timezone
from typing import Any

from .echo import (
    DEFAULT_BARGE_IN_MIN_FINAL_TOKENS,
    DEFAULT_BARGE_IN_MIN_PARTIAL_TOKENS,
    DEFAULT_ECHO_CUTOFF_CUSHION_WORDS,
    DEFAULT_ECHO_ONSET_TAIL_WINDOW_MS,
    DEFAULT_ECHO_TAIL_WINDOW_MS,
    EchoGuard,
    echo_window_text,
    should_barge_in,
)
from .hub_client import HubClient, HubHttpError, SseEvent
from .playback import PlaybackCutoffTracker
from .protocol import (
    HubCall,
    HubTicket,
    RouteRequest,
    SpeechReportPayload,
    TranscriptPayload,
    UsagePayload,
    VendorHealth,
    VendorStatusPayload,
    call_started_epoch_ms,
    extract_human_handle,
    parse_call_updated_event,
    parse_preview_voice_event,
    parse_rfc3339,
    parse_route_event,
    parse_snapshot_event,
    parse_speak_event,
    parse_stop_speech_event,
    should_transcribe_track,
    validate_hub_url,
    validate_route_response,
    validate_worker_token_value,
)
from .room import AgentPublisher, CallRoom, CallRoomFactory, HumanAudioTrack
from .vendors import RouterProvider, SttProvider, TtsProvider
from .voices import build_catalog, synthesize_wav

logger = logging.getLogger("bridge_voice_worker")

WORKER_IDENTITY = "worker"
_FRAME_QUEUE_MAX = 64
_CANCELLED_SPEECH_HISTORY = 128
_TTS_CANCELLED = object()
_TTS_ACLOSE_TIMEOUT_SECS = 0.5


@dataclass(frozen=True)
class VoiceWorkerConfig:
    """Runtime settings for the Bridge Voice Huddles worker sidecar."""

    hub_url: str
    worker_token: str
    voice_map: dict[str, str] = field(default_factory=dict)
    default_voice_id: str = "default"
    reconnect_initial_secs: float = 0.5
    reconnect_max_secs: float = 30.0
    room_retry_initial_secs: float = 0.2
    room_retry_max_secs: float = 15.0
    stt_retry_initial_secs: float = 0.5
    stt_retry_max_secs: float = 15.0
    tts_chunk_timeout_secs: float = 10.0
    participant_left_grace_secs: float = 2.0
    reconcile_grace_secs: float = 30.0
    speak_wait_for_room_secs: float = 5.0
    echo_guard_enabled: bool = True
    echo_tail_window_ms: float = DEFAULT_ECHO_TAIL_WINDOW_MS
    echo_onset_tail_window_ms: float = DEFAULT_ECHO_ONSET_TAIL_WINDOW_MS
    echo_cutoff_cushion_words: int = DEFAULT_ECHO_CUTOFF_CUSHION_WORDS
    barge_in_on_transcript: bool = True
    barge_in_min_partial_tokens: int = DEFAULT_BARGE_IN_MIN_PARTIAL_TOKENS
    barge_in_min_final_tokens: int = DEFAULT_BARGE_IN_MIN_FINAL_TOKENS
    sse_read_timeout_secs: float = 45.0
    usage_flush_interval_secs: float = 10.0
    shutdown_usage_drain_secs: float = 10.0

    def __post_init__(self) -> None:
        validate_hub_url(self.hub_url)
        validate_worker_token_value(self.worker_token)
        if self.echo_tail_window_ms < 0.0:
            raise ValueError("echo_tail_window_ms must be non-negative")
        if self.echo_onset_tail_window_ms < 0.0:
            raise ValueError("echo_onset_tail_window_ms must be non-negative")
        if self.echo_cutoff_cushion_words < 0:
            raise ValueError("echo_cutoff_cushion_words must be non-negative")
        if self.barge_in_min_partial_tokens < 1:
            raise ValueError("barge_in_min_partial_tokens must be >= 1")
        if self.barge_in_min_final_tokens < 1:
            raise ValueError("barge_in_min_final_tokens must be >= 1")

    def voice_for_agent(self, agent_id: str) -> str:
        if agent_id in self.voice_map:
            return self.voice_map[agent_id]
        lowered = agent_id.lower()
        for key, voice_id in self.voice_map.items():
            if key.lower() == lowered:
                return voice_id
        return self.default_voice_id


async def _sleep_or_stop(delay_secs: float, stop_event: asyncio.Event) -> bool:
    """Wait ``delay_secs`` unless ``stop_event`` fires first. Returns True if stopped."""
    if stop_event.is_set():
        return True
    if delay_secs <= 0.0:
        return stop_event.is_set()
    try:
        await asyncio.wait_for(stop_event.wait(), timeout=delay_secs)
        return True
    except asyncio.TimeoutError:
        return stop_event.is_set()


async def _next_chunk_or_stop(
    tts_iter: Any,
    cancel_event: asyncio.Event,
    timeout_secs: float,
) -> Any:
    """Await the next TTS chunk, cancelling immediately on ``cancel_event`` or stall timeout."""
    if cancel_event.is_set():
        return _TTS_CANCELLED
    next_task = asyncio.create_task(tts_iter.__anext__())
    cancel_task = asyncio.create_task(cancel_event.wait())
    try:
        done, pending = await asyncio.wait(
            {next_task, cancel_task},
            timeout=timeout_secs,
            return_when=asyncio.FIRST_COMPLETED,
        )
        for task in pending:
            task.cancel()
        if pending:
            await asyncio.gather(*pending, return_exceptions=True)
        if cancel_event.is_set():
            return _TTS_CANCELLED
        if not done:
            raise TimeoutError(f"TTS stream stalled for more than {timeout_secs:.1f}s")
        return next_task.result()
    except asyncio.CancelledError:
        next_task.cancel()
        cancel_task.cancel()
        await asyncio.gather(next_task, cancel_task, return_exceptions=True)
        raise


def _stt_sample_rate_hz(stt: SttProvider) -> int:
    cfg = getattr(stt, "config", None)
    rate = getattr(cfg, "sample_rate_hz", None)
    if isinstance(rate, int) and not isinstance(rate, bool) and rate > 0:
        return rate
    return 16_000


def _room_start_accepts_on_disconnected(room: CallRoom) -> bool:
    try:
        params = inspect.signature(room.start).parameters
    except (TypeError, ValueError):
        return False
    return "on_disconnected" in params or any(
        p.kind == inspect.Parameter.VAR_KEYWORD for p in params.values()
    )


@dataclass
class _ActiveSpeech:
    speech_id: str
    agent_id: str
    cancel_event: asyncio.Event
    task: asyncio.Task[None]
    publisher: AgentPublisher | None = None
    interrupted_reason: str | None = None


@dataclass
class _HumanTrackState:
    identity: str
    handle: str
    stop_event: asyncio.Event
    queue: asyncio.Queue[bytes | None]
    pump_task: asyncio.Task[None]
    stt_task: asyncio.Task[None]


@dataclass
class _CallSession:
    call: HubCall
    room: CallRoom | None = None
    room_connected: bool = False
    agent_publishers: dict[str, AgentPublisher] = field(default_factory=dict)
    agent_tickets: dict[str, HubTicket] = field(default_factory=dict)
    agent_locks: dict[str, asyncio.Lock] = field(default_factory=dict)
    human_tracks: dict[str, _HumanTrackState] = field(default_factory=dict)
    pending_left_tasks: dict[str, asyncio.Task[None]] = field(default_factory=dict)
    reconcile_task: asyncio.Task[None] | None = None
    active_speech: _ActiveSpeech | None = None
    seen_speech_ids: deque[str] = field(default_factory=lambda: deque(maxlen=256))
    stt_health: VendorHealth = "ok"
    tts_health: VendorHealth = "ok"
    last_reported_status: tuple[VendorHealth, VendorHealth] | None = None
    force_status_report: bool = False
    needs_agent_sync: bool = True
    needs_reconcile_humans: bool = False
    room_ready: asyncio.Event = field(default_factory=asyncio.Event)
    conn_wakeup: asyncio.Event = field(default_factory=asyncio.Event)
    conn_task: asyncio.Task[None] | None = None
    close_event: asyncio.Event = field(default_factory=asyncio.Event)
    closing: bool = False
    started_epoch_ms: int | None = None
    local_start_ms: float = 0.0
    pending_stt_samples: dict[int, int] = field(default_factory=dict)
    stt_last_flush_ms: float = 0.0


class VoiceWorkerRuntime:
    """Drives Hub SSE events, LiveKit rooms, human-only STT, echo guard, TTS, and recovery."""

    def __init__(
        self,
        config: VoiceWorkerConfig,
        hub: HubClient,
        room_factory: CallRoomFactory,
        stt: SttProvider,
        tts: TtsProvider,
        *,
        router: RouterProvider | None = None,
        clock_ms: Callable[[], float] | None = None,
        sleep_fn: Callable[[float, asyncio.Event], Awaitable[bool]] | None = None,
    ) -> None:
        self._config = config
        self._hub = hub
        self._room_factory = room_factory
        self._stt = stt
        self._tts = tts
        self._router = router
        self._clock_ms = clock_ms or (lambda: time.monotonic() * 1000.0)
        self._sleep_fn = sleep_fn or _sleep_or_stop
        self._echo_guard = EchoGuard(
            tail_window_ms=config.echo_tail_window_ms,
            onset_tail_window_ms=config.echo_onset_tail_window_ms,
            clock_ms=self._clock_ms,
        )
        self._speaking_speech_ids: dict[str, set[str]] = {}
        self._sessions: dict[str, _CallSession] = {}
        self._offered_voices: frozenset[str] = frozenset()
        self._closing_calls: set[str] = set()
        self._cancelled_speech_ids: deque[str] = deque(maxlen=_CANCELLED_SPEECH_HISTORY)
        self._instance_id = uuid.uuid4().hex[:8]
        self._utt_seq = 0
        self._connected = False
        self._reconnect_attempts = 0
        self._loop: asyncio.AbstractEventLoop | None = None
        self._bg_tasks: set[asyncio.Task[None]] = set()
        self._shutdown_drain_tasks: set[asyncio.Task[None]] = set()

    @property
    def active_call_ids(self) -> frozenset[str]:
        return frozenset(self._sessions.keys())

    @property
    def is_connected(self) -> bool:
        return self._connected

    @property
    def reconnect_attempts(self) -> int:
        return self._reconnect_attempts

    def _effective_status(self, session: _CallSession) -> tuple[VendorHealth, VendorHealth]:
        if not session.room_connected:
            return ("down", "down")
        return (session.stt_health, session.tts_health)

    def vendor_status_for(self, call_id: str) -> tuple[VendorHealth, VendorHealth] | None:
        session = self._sessions.get(call_id)
        if session is None:
            return None
        return self._effective_status(session)

    def _track_task(self, coro: Awaitable[None], *, name: str) -> asyncio.Task[None]:
        task = asyncio.create_task(coro, name=name)  # type: ignore[arg-type]
        self._bg_tasks.add(task)
        task.add_done_callback(self._bg_tasks.discard)
        return task

    def _track_drain_task(self, coro: Awaitable[None], *, name: str) -> asyncio.Task[None]:
        task = self._track_task(coro, name=name)
        self._shutdown_drain_tasks.add(task)
        task.add_done_callback(self._shutdown_drain_tasks.discard)
        return task

    def _schedule_close_call(self, call_id: str) -> None:
        if call_id in self._closing_calls or call_id not in self._sessions:
            return
        self._closing_calls.add(call_id)
        self._track_drain_task(self._close_call(call_id), name=f"close-{call_id}")

    async def run(self, stop_event: asyncio.Event) -> None:
        """Connect to the hub SSE stream, reconcile state on snapshots, and recover on drops."""
        self._loop = asyncio.get_running_loop()
        backoff = self._config.reconnect_initial_secs
        try:
            while not stop_event.is_set():
                saw_snapshot = False
                try:
                    async for event in self._hub.iter_events(stop_event):
                        if stop_event.is_set():
                            break
                        if event.event == "snapshot":
                            saw_snapshot = True
                            self._connected = True
                            backoff = self._config.reconnect_initial_secs
                        await self._handle_sse_event(event)
                except asyncio.CancelledError:
                    raise
                except HubHttpError as exc:
                    self._connected = False
                    logger.warning("worker event stream rejected (HTTP %d)", exc.status)
                except Exception as exc:  # noqa: BLE001 - keep worker resilient across disconnects
                    self._connected = False
                    logger.warning("worker event stream dropped: %s", exc)
                finally:
                    self._connected = False

                if stop_event.is_set():
                    break
                if saw_snapshot:
                    backoff = self._config.reconnect_initial_secs
                self._reconnect_attempts += 1
                if await self._sleep_fn(backoff, stop_event):
                    break
                backoff = min(self._config.reconnect_max_secs, backoff * 2.0)
        finally:
            await self.close()

    async def close(self) -> None:
        """Tear down every active call session and drain close/usage tasks before cancelling."""
        for call_id in list(self._sessions):
            await self._close_call(call_id)
        deadline = asyncio.get_running_loop().time() + max(0.0, self._config.shutdown_usage_drain_secs)
        while self._shutdown_drain_tasks:
            remaining = deadline - asyncio.get_running_loop().time()
            draining = list(self._shutdown_drain_tasks)
            if remaining <= 0.0:
                logger.warning(
                    "timed out waiting for %d close/usage task(s) on shutdown",
                    len(draining),
                )
                break
            try:
                await asyncio.wait_for(
                    asyncio.gather(*draining, return_exceptions=True),
                    timeout=remaining,
                )
            except asyncio.TimeoutError:
                logger.warning(
                    "timed out waiting for %d close/usage task(s) on shutdown",
                    len(draining),
                )
                break
        pending = [task for task in self._bg_tasks if not task.done()]
        for task in pending:
            task.cancel()
        if pending:
            await asyncio.gather(*pending, return_exceptions=True)

    async def _handle_sse_event(self, event: SseEvent) -> None:
        if event.event == "snapshot":
            calls = parse_snapshot_event(event.data)
            # First, so the hub can name a voice for whatever is said next.
            await self._post_voices_safe()
            await self._apply_snapshot(calls)
        elif event.event == "call_updated":
            call = parse_call_updated_event(event.data)
            await self._apply_call_update(call)
        elif event.event == "speak":
            speak_ev = parse_speak_event(event.data)
            self._track_task(
                self._handle_speak(
                    speak_ev.call_id,
                    speak_ev.speech_id,
                    speak_ev.agent_id,
                    speak_ev.text,
                    speak_ev.voice_id,
                ),
                name=f"speak-{speak_ev.speech_id}",
            )
        elif event.event == "preview_voice":
            preview = parse_preview_voice_event(event.data)
            self._track_task(
                self._handle_preview(preview.preview_id, preview.voice_id, preview.text),
                name=f"preview-{preview.preview_id}",
            )
        elif event.event == "stop_speech":
            stop_ev = parse_stop_speech_event(event.data)
            await self._handle_stop_speech(stop_ev.speech_id)
        elif event.event == "route":
            question = parse_route_event(event.data)
            self._track_task(self._handle_route(question), name=f"route-{question.route_id}")
        else:
            logger.debug("ignoring unknown worker SSE event %r", event.event)

    async def _handle_route(self, question: RouteRequest) -> None:
        """Ask the router and send the hub its answer. A failed ask is left to expire there."""
        if self._router is None:
            return
        try:
            raw = await self._router.route(question)
        except Exception as exc:  # noqa: BLE001 - a router outage must not disturb the call
            logger.warning("router failed for call %s: %s", question.call_id, exc)
            return
        answer = validate_route_response(raw, set(question.agent_ids) | set(question.raised_hands))
        try:
            await self._hub.post_route(question.call_id, question.route_id, answer.to_dict())
        except HubHttpError as exc:
            # 409: the question closed or the call ended while the router was thinking.
            if exc.status != 409:
                logger.warning(
                    "failed to post router answer for call %s (HTTP %d)", question.call_id, exc.status
                )
        except Exception as exc:  # noqa: BLE001
            logger.warning("failed to post router answer for call %s: %s", question.call_id, exc)

    async def _apply_snapshot(self, calls: tuple[HubCall, ...]) -> None:
        active_by_id = {call.id: call for call in calls if call.is_active}
        for existing_id in list(self._sessions):
            if existing_id not in active_by_id:
                await self._close_call(existing_id)
        for call in active_by_id.values():
            await self._ensure_call(call, force_status=True)

    async def _apply_call_update(self, call: HubCall) -> None:
        if not call.is_active:
            await self._close_call(call.id)
            return
        await self._ensure_call(call, force_status=False)

    async def _ensure_call(self, call: HubCall, *, force_status: bool = False) -> None:
        session = self._sessions.get(call.id)
        if session is None:
            now_ms = self._clock_ms()
            session = _CallSession(
                call=call,
                started_epoch_ms=call_started_epoch_ms(call.started_at),
                local_start_ms=now_ms,
                stt_last_flush_ms=now_ms,
                force_status_report=force_status,
                needs_agent_sync=True,
            )
            self._sessions[call.id] = session
            session.conn_task = self._track_task(
                self._run_call_connection(session), name=f"conn-{call.id}"
            )
            return
        session.call = call
        session.needs_agent_sync = True
        if force_status:
            session.force_status_report = True
        session.conn_wakeup.set()

    async def _run_call_connection(self, session: _CallSession) -> None:
        """Single per-call owner task handling room join, agent sync, drop teardown, and rejoin."""
        call_id = session.call.id
        delay = self._config.room_retry_initial_secs
        while not session.closing and call_id in self._sessions:
            if not session.room_connected:
                if session.room is not None:
                    old_room = session.room
                    session.room = None
                    await self._teardown_room_state(session, old_room)
                joined_room = await self._try_join_room_once(session)
                if session.closing or call_id not in self._sessions:
                    if joined_room is not None:
                        try:
                            await joined_room.close()
                        except Exception as exc:  # noqa: BLE001
                            logger.warning("error closing room for call %s: %s", call_id, exc)
                    return
                if joined_room is None:
                    force = session.force_status_report
                    session.force_status_report = False
                    await self._report_status(session, force=force)
                    if await self._sleep_fn(delay, session.close_event):
                        return
                    delay = min(self._config.room_retry_max_secs, delay * 2.0)
                    continue
                delay = self._config.room_retry_initial_secs
                session.room = joined_room
                session.room_connected = True
                session.room_ready.set()
                session.needs_agent_sync = True
                session.needs_reconcile_humans = True
                force = session.force_status_report
                session.force_status_report = False
                await self._report_status(session, force=force)

            if session.force_status_report and session.room_connected:
                session.force_status_report = False
                await self._report_status(session, force=True)

            if session.room_connected and session.needs_agent_sync:
                session.needs_agent_sync = False
                await self._sync_agents(session)
                # Loop immediately so a disconnect fired during _sync_agents tears down & rejoins.
                continue

            if session.room_connected and session.needs_reconcile_humans:
                session.needs_reconcile_humans = False
                self._schedule_reconcile_missing_humans(session)

            session.conn_wakeup.clear()
            if (
                not session.room_connected
                or session.needs_agent_sync
                or session.force_status_report
                or session.closing
            ):
                continue
            wake_task = asyncio.create_task(session.conn_wakeup.wait())
            close_task = asyncio.create_task(session.close_event.wait())
            _, pending = await asyncio.wait(
                {wake_task, close_task}, return_when=asyncio.FIRST_COMPLETED
            )
            for task in pending:
                task.cancel()
            if pending:
                await asyncio.gather(*pending, return_exceptions=True)

    async def _try_join_room_once(self, session: _CallSession) -> CallRoom | None:
        call_id = session.call.id
        try:
            ticket = await self._hub.fetch_token(call_id, WORKER_IDENTITY)
        except HubHttpError as exc:
            if exc.status in (404, 409):
                logger.info("call %s is no longer active during worker ticket fetch (HTTP %d)", call_id, exc.status)
                self._schedule_close_call(call_id)
                return None
            logger.warning("failed to fetch worker ticket for call %s (HTTP %d)", call_id, exc.status)
            return None
        except Exception as exc:  # noqa: BLE001
            logger.warning("failed to fetch worker ticket for call %s: %s", call_id, exc)
            return None

        if session.closing or call_id not in self._sessions:
            return None
        room: CallRoom | None = None
        joined = False
        try:
            room = await self._room_factory.open_call_room(session.call, ticket)
            on_track = lambda track, cid=call_id: self._schedule_human_track(cid, track)
            on_left = lambda handle, r=room, cid=call_id: self._schedule_human_left(cid, handle, r)
            if _room_start_accepts_on_disconnected(room):
                await room.start(
                    on_human_track=on_track,
                    on_human_left=on_left,
                    on_disconnected=lambda r=room, cid=call_id: self._schedule_room_disconnected(cid, r),  # type: ignore[call-arg]
                )
            else:
                await room.start(on_human_track=on_track, on_human_left=on_left)
            joined = True
        except BaseException as exc:
            if not isinstance(exc, asyncio.CancelledError):
                logger.warning("failed to join LiveKit room for call %s: %s", call_id, exc)
            if room is not None and not joined:
                try:
                    await room.close()
                except Exception:  # noqa: BLE001
                    pass
            if isinstance(exc, asyncio.CancelledError):
                raise
            if not isinstance(exc, Exception):
                raise
            return None
        return room

    def _schedule_room_disconnected(self, call_id: str, dropped_room: CallRoom) -> None:
        loop = self._loop
        if loop is None or loop.is_closed():
            return

        def _apply() -> None:
            session = self._sessions.get(call_id)
            if session is None or session.closing or session.room is not dropped_room:
                return
            session.room_connected = False
            session.room_ready.clear()
            self._cancel_pending_left_tasks(session)
            if session.active_speech is not None:
                session.active_speech.cancel_event.set()
            session.conn_wakeup.set()
            self._track_task(
                self._report_status(session, force=False),
                name=f"status-drop-{call_id}",
            )

        loop.call_soon_threadsafe(_apply)

    def _cancel_pending_left_tasks(self, session: _CallSession) -> None:
        if session.reconcile_task is not None and session.reconcile_task is not asyncio.current_task():
            session.reconcile_task.cancel()
            session.reconcile_task = None
        current = asyncio.current_task()
        for task in list(session.pending_left_tasks.values()):
            if task is not current:
                task.cancel()
        session.pending_left_tasks.clear()

    async def _teardown_room_state(self, session: _CallSession, room: CallRoom | None) -> None:
        self._cancel_pending_left_tasks(session)
        if session.active_speech is not None:
            await self._interrupt_speech_obj(session.active_speech, reason="room_disconnected")
            await self._await_task_quietly(session.active_speech.task)
            session.active_speech = None
        for identity in list(session.human_tracks):
            await self._stop_human_track(session, identity)
        session.agent_publishers.clear()
        session.agent_tickets.clear()
        if room is not None:
            try:
                await room.close()
            except Exception as exc:  # noqa: BLE001
                logger.warning("error closing room for call %s: %s", session.call.id, exc)

    def _schedule_reconcile_missing_humans(self, session: _CallSession) -> None:
        room = session.room
        if room is None or not callable(getattr(room, "has_remote_identity", None)):
            return
        if session.reconcile_task is not None and not session.reconcile_task.done():
            session.reconcile_task.cancel()
        session.reconcile_task = self._track_task(
            self._reconcile_missing_humans(session, room),
            name=f"reconcile-{session.call.id}",
        )

    async def _reconcile_missing_humans(self, session: _CallSession, joined_room: CallRoom) -> None:
        grace = self._config.reconcile_grace_secs
        try:
            if grace > 0.0:
                if await self._sleep_fn(grace, session.close_event):
                    return
        except asyncio.CancelledError:
            return
        if session.closing or not session.room_connected or session.room is not joined_room:
            return
        has_remote = getattr(joined_room, "has_remote_identity", None)
        if not callable(has_remote):
            return
        now_utc = datetime.now(timezone.utc)
        for participant in session.call.participants:
            if participant.kind != "human" or not participant.is_present:
                continue
            handle = participant.handle
            identity = f"user:{handle}"
            if identity in session.human_tracks or has_remote(identity):
                continue
            joined_at = parse_rfc3339(participant.joined_at)
            if joined_at is not None and (now_utc - joined_at).total_seconds() < grace:
                continue
            await self._report_human_left_safe(session.call.id, handle)

    async def _sync_agents(self, session: _CallSession) -> None:
        room = session.room
        if room is None or not session.room_connected:
            return
        present = set(session.call.present_agents)
        for existing_agent in list(session.agent_publishers):
            if not session.room_connected or session.room is not room:
                return
            if existing_agent not in present:
                await self._disconnect_agent(session, existing_agent)
        for agent_id in sorted(present):
            if not session.room_connected or session.room is not room:
                return
            if agent_id not in session.agent_publishers:
                await self._ensure_agent_publisher(session, agent_id)

    async def _ensure_agent_publisher(
        self, session: _CallSession, agent_id: str
    ) -> AgentPublisher | None:
        if session.room is None or not session.room_connected or session.closing:
            return None
        lock = session.agent_locks.setdefault(agent_id, asyncio.Lock())
        async with lock:
            room = session.room
            if room is None or not session.room_connected or session.closing:
                return None
            existing = session.agent_publishers.get(agent_id)
            if existing is not None and getattr(existing, "is_connected", True):
                return existing
            if existing is not None:
                await self._disconnect_agent(session, agent_id)
            try:
                fresh_ticket = await self._hub.fetch_token(session.call.id, f"agent:{agent_id}")
            except HubHttpError as exc:
                logger.warning(
                    "failed to fetch agent token for %s in call %s (HTTP %d)",
                    agent_id,
                    session.call.id,
                    exc.status,
                )
                if exc.status == 409:
                    self._schedule_close_call(session.call.id)
                return None
            except Exception as exc:  # noqa: BLE001
                logger.warning(
                    "failed to fetch agent token for %s in call %s: %s",
                    agent_id,
                    session.call.id,
                    exc,
                )
                return None

            if session.closing or session.room is not room or not session.room_connected:
                return None
            connected = False
            try:
                publisher = await room.connect_agent(agent_id, fresh_ticket)
                connected = True
            except asyncio.CancelledError:
                if not connected:
                    try:
                        await room.disconnect_agent(agent_id)
                    except Exception:  # noqa: BLE001
                        pass
                raise
            except Exception as exc:  # noqa: BLE001
                logger.warning(
                    "failed to connect agent %s publisher in call %s: %s",
                    agent_id,
                    session.call.id,
                    exc,
                )
                return None
            if session.closing or session.room is not room or not session.room_connected:
                try:
                    await publisher.close()
                except Exception:  # noqa: BLE001
                    pass
                return None
            session.agent_publishers[agent_id] = publisher
            session.agent_tickets[agent_id] = fresh_ticket
            return publisher

    async def _disconnect_agent(self, session: _CallSession, agent_id: str) -> None:
        session.agent_publishers.pop(agent_id, None)
        session.agent_tickets.pop(agent_id, None)
        if session.room is not None:
            try:
                await session.room.disconnect_agent(agent_id)
            except Exception as exc:  # noqa: BLE001
                logger.warning("error disconnecting agent %s: %s", agent_id, exc)

    def _notify_stt_speaking(self, call_id: str, speech_id: str, speaking: bool) -> None:
        active_ids = self._speaking_speech_ids.get(call_id)
        if speaking:
            if active_ids is None:
                active_ids = set()
                self._speaking_speech_ids[call_id] = active_ids
            was_empty = not active_ids
            active_ids.add(speech_id)
            if was_empty:
                setter = getattr(self._stt, "set_call_speaking", None)
                if callable(setter):
                    setter(call_id, True)
        else:
            if active_ids is not None:
                active_ids.discard(speech_id)
                if not active_ids:
                    self._speaking_speech_ids.pop(call_id, None)
                    setter = getattr(self._stt, "set_call_speaking", None)
                    if callable(setter):
                        setter(call_id, False)

    def _clear_stt_speaking(self, call_id: str) -> None:
        if self._speaking_speech_ids.pop(call_id, None) is not None:
            setter = getattr(self._stt, "set_call_speaking", None)
            if callable(setter):
                setter(call_id, False)

    async def _close_call(self, call_id: str) -> None:
        session = self._sessions.pop(call_id, None)
        if session is None:
            self._closing_calls.discard(call_id)
            return
        try:
            session.closing = True
            session.room_connected = False
            session.room_ready.clear()
            session.close_event.set()
            self._echo_guard.clear_call(call_id)
            self._clear_stt_speaking(call_id)

            if session.conn_task is not None and session.conn_task is not asyncio.current_task():
                session.conn_task.cancel()
                await self._await_task_quietly(session.conn_task)
            session.conn_task = None

            room = session.room
            session.room = None
            await self._teardown_room_state(session, room)
            self._enqueue_stt_flush(session)
        finally:
            self._closing_calls.discard(call_id)

    def _schedule_human_track(self, call_id: str, track: HumanAudioTrack) -> None:
        loop = self._loop
        if loop is None or loop.is_closed():
            return

        def _spawn() -> None:
            self._track_task(
                self._start_human_track(call_id, track),
                name=f"stt-{call_id}-{track.identity}",
            )

        loop.call_soon_threadsafe(_spawn)

    def _schedule_human_left(
        self, call_id: str, handle: str, source_room: CallRoom | None = None
    ) -> None:
        loop = self._loop
        if loop is None or loop.is_closed():
            return

        def _spawn() -> None:
            session = self._sessions.get(call_id)
            if session is None or session.closing or not session.room_connected:
                return
            if source_room is not None and session.room is not source_room:
                return
            existing = session.pending_left_tasks.pop(handle, None)
            if existing is not None:
                existing.cancel()
            task = self._track_task(
                self._handle_human_left(call_id, handle, source_room),
                name=f"left-{call_id}-{handle}",
            )
            session.pending_left_tasks[handle] = task

        loop.call_soon_threadsafe(_spawn)

    async def _start_human_track(self, call_id: str, track: HumanAudioTrack) -> None:
        session = self._sessions.get(call_id)
        if session is None or session.closing:
            return
        if not should_transcribe_track(track.identity, "human", WORKER_IDENTITY):
            return
        handle = extract_human_handle(track.identity)
        if handle is None:
            return

        # A fresh track for the same human cancels any pending left grace period (e.g., second device).
        pending_left = session.pending_left_tasks.pop(handle, None)
        if pending_left is not None:
            pending_left.cancel()

        if track.identity in session.human_tracks:
            await self._stop_human_track(session, track.identity)

        stop_event = asyncio.Event()
        queue: asyncio.Queue[bytes | None] = asyncio.Queue(maxsize=_FRAME_QUEUE_MAX)

        async def _pump_frames() -> None:
            try:
                async for frame in track.frames:
                    if stop_event.is_set():
                        break
                    if queue.full():
                        try:
                            queue.get_nowait()
                        except asyncio.QueueEmpty:
                            pass
                    queue.put_nowait(frame)
            except asyncio.CancelledError:
                raise
            except Exception as exc:  # noqa: BLE001
                logger.warning("audio frame stream failed for %s in call %s: %s", track.identity, call_id, exc)
            finally:
                while queue.full():
                    try:
                        queue.get_nowait()
                    except asyncio.QueueEmpty:
                        break
                try:
                    queue.put_nowait(None)
                except asyncio.QueueFull:
                    pass

        pump_task = asyncio.create_task(_pump_frames(), name=f"pump-{call_id}-{handle}")
        stt_task = asyncio.create_task(
            self._run_stt_loop(
                session,
                track.identity,
                handle,
                queue,
                stop_event,
                track_sample_rate_hz=track.sample_rate_hz,
            ),
            name=f"stt-loop-{call_id}-{handle}",
        )
        session.human_tracks[track.identity] = _HumanTrackState(
            identity=track.identity,
            handle=handle,
            stop_event=stop_event,
            queue=queue,
            pump_task=pump_task,
            stt_task=stt_task,
        )

    async def _stop_human_track(self, session: _CallSession, identity: str) -> None:
        state = session.human_tracks.pop(identity, None)
        if state is None:
            return
        state.stop_event.set()
        try:
            state.queue.put_nowait(None)
        except asyncio.QueueFull:
            pass
        current = asyncio.current_task()
        to_await: list[asyncio.Task[None]] = []
        for task in (state.pump_task, state.stt_task):
            task.cancel()
            if task is not current:
                to_await.append(task)
        if to_await:
            await asyncio.gather(*to_await, return_exceptions=True)
        self._enqueue_stt_flush(session)

    async def _run_stt_loop(
        self,
        session: _CallSession,
        identity: str,
        handle: str,
        queue: asyncio.Queue[bytes | None],
        stop_event: asyncio.Event,
        *,
        track_sample_rate_hz: int | None = None,
    ) -> None:
        call_id = session.call.id
        retry_delay = self._config.stt_retry_initial_secs
        track_ended = False
        current_utterance_id: str | None = None
        current_started_at_ms = 0
        stt_rate = (
            track_sample_rate_hz
            if isinstance(track_sample_rate_hz, int)
            and not isinstance(track_sample_rate_hz, bool)
            and track_sample_rate_hz > 0
            else _stt_sample_rate_hz(self._stt)
        )
        remainder_bytes = 0

        async def _iter_frames() -> AsyncIterator[bytes]:
            nonlocal track_ended, remainder_bytes
            while not stop_event.is_set() and not session.closing:
                frame = await queue.get()
                if frame is None:
                    track_ended = True
                    return
                if frame:
                    total_bytes = remainder_bytes + len(frame)
                    samples = total_bytes // 2
                    remainder_bytes = total_bytes & 1
                    if samples > 0:
                        session.pending_stt_samples[stt_rate] = (
                            session.pending_stt_samples.get(stt_rate, 0) + samples
                        )
                        if (
                            self._clock_ms() - session.stt_last_flush_ms
                            >= self._config.usage_flush_interval_secs * 1000.0
                        ):
                            self._enqueue_stt_flush(session)
                yield frame

        try:
            while not stop_event.is_set() and not session.closing and not track_ended:
                stream: Any = None
                try:
                    stream = self._stt.transcribe(call_id, identity, "human", _iter_frames())
                    async for delta in stream:
                        if stop_event.is_set() or session.closing:
                            return
                        if not should_transcribe_track(identity, "human", WORKER_IDENTITY):
                            return
                        if session.stt_health != "ok":
                            await self._set_vendor_health(session, stt="ok")
                        retry_delay = self._config.stt_retry_initial_secs

                        text = delta.text
                        if not text.strip():
                            if delta.is_final:
                                if current_utterance_id is not None:
                                    await self._post_transcript_safe(
                                        call_id,
                                        TranscriptPayload(
                                            identity=identity,
                                            utterance_id=current_utterance_id,
                                            text="",
                                            final=True,
                                            started_at_ms=current_started_at_ms,
                                        ),
                                    )
                                current_utterance_id = None
                                self._enqueue_stt_flush(session)
                            continue

                        if self._config.echo_guard_enabled:
                            decision = self._echo_guard.classify_delta(
                                call_id,
                                text,
                                is_final=delta.is_final,
                                onset_ms=delta.onset_ms,
                            )
                            if decision in ("echo", "hold"):
                                logger.debug("suppressed (%s) delta in call %s", decision, call_id)
                                if delta.is_final:
                                    if current_utterance_id is not None:
                                        await self._post_transcript_safe(
                                            call_id,
                                            TranscriptPayload(
                                                identity=identity,
                                                utterance_id=current_utterance_id,
                                                text="",
                                                final=True,
                                                started_at_ms=current_started_at_ms,
                                            ),
                                        )
                                    current_utterance_id = None
                                    self._enqueue_stt_flush(session)
                                continue

                        if (
                            self._config.barge_in_on_transcript
                            and session.active_speech is not None
                            and should_barge_in(
                                text,
                                is_final=delta.is_final,
                                min_partial_tokens=self._config.barge_in_min_partial_tokens,
                                min_final_tokens=self._config.barge_in_min_final_tokens,
                            )
                        ):
                            await self._interrupt_speech_obj(session.active_speech, reason="barge_in")

                        if current_utterance_id is None:
                            self._utt_seq += 1
                            current_utterance_id = f"{self._instance_id}-{handle}-{self._utt_seq}"
                            current_started_at_ms = self._utterance_started_ms(session)

                        payload = TranscriptPayload(
                            identity=identity,
                            utterance_id=current_utterance_id,
                            text=text,
                            final=delta.is_final,
                            started_at_ms=current_started_at_ms,
                        )
                        await self._post_transcript_safe(call_id, payload)
                        if delta.is_final:
                            current_utterance_id = None
                            self._enqueue_stt_flush(session)
                    if track_ended:
                        return
                except asyncio.CancelledError:
                    raise
                except Exception as exc:  # noqa: BLE001 - report vendor outage and retry
                    logger.warning("STT failure in call %s for %s: %s", call_id, identity, exc)
                    await self._set_vendor_health(session, stt="down")
                    if await self._sleep_fn(retry_delay, stop_event):
                        return
                    retry_delay = min(self._config.stt_retry_max_secs, retry_delay * 2.0)
                finally:
                    aclose = getattr(stream, "aclose", None)
                    if callable(aclose):
                        try:
                            await aclose()
                        except Exception:  # noqa: BLE001
                            pass
        finally:
            self._enqueue_stt_flush(session)

    def _utterance_started_ms(self, session: _CallSession) -> int:
        elapsed_ms = max(0.0, self._clock_ms() - session.local_start_ms)
        if session.started_epoch_ms is not None:
            now_epoch_ms = int(time.time() * 1000.0)
            return max(0, now_epoch_ms - session.started_epoch_ms)
        return int(elapsed_ms)

    async def _handle_human_left(
        self, call_id: str, handle: str, source_room: CallRoom | None = None
    ) -> None:
        session = self._sessions.get(call_id)
        if session is None or session.closing or not session.room_connected:
            return
        if source_room is not None and session.room is not source_room:
            return
        grace = self._config.participant_left_grace_secs
        try:
            if grace > 0.0:
                if await self._sleep_fn(grace, session.close_event):
                    return
        except asyncio.CancelledError:
            return
        finally:
            if session.pending_left_tasks.get(handle) is asyncio.current_task():
                session.pending_left_tasks.pop(handle, None)

        if session.closing or call_id not in self._sessions or not session.room_connected:
            return
        if session.room is None or (source_room is not None and session.room is not source_room):
            return
        has_remote = getattr(session.room, "has_remote_identity", None)
        if callable(has_remote) and has_remote(f"user:{handle}"):
            return
        await self._stop_human_track(session, f"user:{handle}")
        await self._report_human_left_safe(call_id, handle)

    async def _report_human_left_safe(self, call_id: str, handle: str) -> None:
        try:
            await self._hub.report_participant_left(call_id, handle)
        except HubHttpError as exc:
            if exc.status in (404, 409):
                logger.debug("participant left ignored for ended call %s (HTTP %d)", call_id, exc.status)
                return
            logger.warning("failed to report participant left in call %s (HTTP %d)", call_id, exc.status)
        except Exception as exc:  # noqa: BLE001
            logger.warning("failed to report participant left in call %s: %s", call_id, exc)

    async def _post_voices_safe(self) -> None:
        catalog = build_catalog(self._tts, self._config.voice_map)
        post = getattr(self._hub, "post_voices", None)
        if catalog is None or not callable(post):
            return
        self._offered_voices = frozenset(catalog["voices"])  # type: ignore[arg-type]
        try:
            await post(catalog)
        except Exception as exc:  # noqa: BLE001 - an older hub has no such route
            logger.warning("could not tell the hub which voices there are: %s", exc)

    async def _handle_preview(self, preview_id: str, voice_id: str, text: str) -> None:
        try:
            wav = await synthesize_wav(self._tts, text, voice_id)
        except Exception as exc:  # noqa: BLE001 - report the failure rather than let it time out
            logger.warning("could not make a sample of voice %r: %s", voice_id, exc)
            wav = b""
        try:
            await self._hub.post_preview(preview_id, wav)
        except Exception as exc:  # noqa: BLE001 - whoever asked may have given up
            logger.warning("could not send a voice sample: %s", exc)

    async def _handle_speak(
        self,
        call_id: str,
        speech_id: str,
        agent_id: str,
        text: str,
        hub_voice_id: str | None = None,
    ) -> None:
        if speech_id in self._cancelled_speech_ids:
            await self._post_speech_safe(
                call_id, speech_id, SpeechReportPayload(state="interrupted", played_chars=0)
            )
            return

        session = self._sessions.get(call_id)
        if session is None or session.closing:
            return
        if speech_id in session.seen_speech_ids:
            return
        session.seen_speech_ids.append(speech_id)

        while session.active_speech is not None:
            prev = session.active_speech
            await self._interrupt_speech_obj(prev, reason="replaced")
            await self._await_task_quietly(prev.task)

        if session.closing or call_id not in self._sessions:
            return

        cancel_event = asyncio.Event()
        active = _ActiveSpeech(
            speech_id=speech_id,
            agent_id=agent_id,
            cancel_event=cancel_event,
            task=asyncio.current_task(),  # type: ignore[arg-type]
        )
        session.active_speech = active

        if speech_id in self._cancelled_speech_ids:
            cancel_event.set()
            active.interrupted_reason = "stop_speech"

        if not session.room_connected and not cancel_event.is_set() and not session.closing:
            await self._wait_for_room_ready(session, cancel_event)

        if cancel_event.is_set() or speech_id in self._cancelled_speech_ids:
            if session.active_speech is active:
                session.active_speech = None
            await self._post_speech_safe(
                call_id, speech_id, SpeechReportPayload(state="interrupted", played_chars=0)
            )
            return

        publisher = await self._ensure_agent_publisher(session, agent_id)
        if publisher is None:
            if session.active_speech is active:
                session.active_speech = None
            await self._post_speech_safe(
                call_id, speech_id, SpeechReportPayload(state="failed", played_chars=0)
            )
            return
        active.publisher = publisher

        if cancel_event.is_set() or speech_id in self._cancelled_speech_ids:
            if session.active_speech is active:
                session.active_speech = None
            await self._post_speech_safe(
                call_id, speech_id, SpeechReportPayload(state="interrupted", played_chars=0)
            )
            return

        begin_speech = getattr(publisher, "begin_speech", None)
        if callable(begin_speech):
            begin_speech()

        voice_id = (
            hub_voice_id
            if hub_voice_id in self._offered_voices
            else self._config.voice_for_agent(agent_id)
        )
        tracker: PlaybackCutoffTracker | None = None
        buffers_audio = bool(getattr(publisher, "buffers_audio", False))
        interrupted = False
        failed = False
        played_text = ""
        tts_stream: Any = None
        saw_chunk = False
        chars_synthesized = 0
        timing_source = "estimated"

        try:
            if self._config.echo_guard_enabled:
                self._echo_guard.begin_speech(call_id, speech_id, text)
            self._notify_stt_speaking(call_id, speech_id, True)
            await self._post_speech_safe(
                call_id, speech_id, SpeechReportPayload(state="started", played_chars=0)
            )
            tts_stream = self._tts.synthesize_stream(text, voice_id, cancel_event)
            tts_iter = tts_stream.__aiter__()
            while True:
                if cancel_event.is_set() or session.closing:
                    interrupted = True
                    break
                try:
                    chunk = await _next_chunk_or_stop(
                        tts_iter, cancel_event, self._config.tts_chunk_timeout_secs
                    )
                except StopAsyncIteration:
                    break
                if chunk is _TTS_CANCELLED:
                    interrupted = True
                    break
                saw_chunk = True
                chars_synthesized += max(0, int(chunk.chars_synthesized))
                if session.tts_health != "ok":
                    await self._set_vendor_health(session, tts="ok")
                if tracker is None:
                    tracker = PlaybackCutoffTracker(text, sample_rate_hz=chunk.sample_rate_hz)
                tracker.record_generated(chunk.pcm_samples, list(chunk.timings))
                played_now = await publisher.play_chunk(chunk, cancel_event)
                tracker.record_played(played_now)
                if cancel_event.is_set() or (not buffers_audio and played_now < chunk.pcm_samples):
                    interrupted = True
                    break

            if not interrupted and not cancel_event.is_set() and not session.closing:
                wait_playout = getattr(publisher, "wait_for_playout", None)
                if callable(wait_playout):
                    await wait_playout(cancel_event)
                if cancel_event.is_set() or session.closing:
                    interrupted = True
                else:
                    if tracker is not None:
                        tracker.mark_generation_complete()
                    if session.tts_health != "ok":
                        await self._set_vendor_health(session, tts="ok")
            else:
                interrupted = True
        except asyncio.CancelledError:
            interrupted = True
            raise
        except Exception as exc:  # noqa: BLE001 - report vendor outage and partial played_chars
            failed = True
            logger.warning("TTS failure in call %s for speech %s: %s", call_id, speech_id, exc)
            await self._set_vendor_health(session, tts="down")
        finally:
            if tts_stream is not None:
                aclose = getattr(tts_stream, "aclose", None)
                if callable(aclose):
                    try:
                        await asyncio.wait_for(aclose(), timeout=_TTS_ACLOSE_TIMEOUT_SECS)
                    except (asyncio.TimeoutError, Exception):  # noqa: BLE001
                        pass
            if failed or interrupted or cancel_event.is_set():
                try:
                    # Freeze queued_duration -> played_samples before clear_queue() runs.
                    await publisher.interrupt()
                except Exception:  # noqa: BLE001
                    pass

            if tracker is not None:
                played_fn = getattr(publisher, "played_samples", None)
                if callable(played_fn):
                    tracker.set_played_samples(int(played_fn()))

            if failed:
                if tracker is None:
                    final_payload = SpeechReportPayload(state="failed", played_chars=0)
                    played_text = ""
                else:
                    report = tracker.finish(interrupted=True)
                    played_text = report.spoken_text
                    timing_source = report.timing_source
                    final_payload = SpeechReportPayload(state="failed", played_chars=report.played_chars)
            elif interrupted or cancel_event.is_set():
                if tracker is None:
                    final_payload = SpeechReportPayload(state="interrupted", played_chars=0)
                    played_text = ""
                else:
                    report = tracker.finish(interrupted=True)
                    played_text = report.spoken_text
                    timing_source = report.timing_source
                    final_payload = SpeechReportPayload(state="interrupted", played_chars=report.played_chars)
            else:
                if tracker is None:
                    played_text = text
                    final_payload = SpeechReportPayload(state="finished", played_chars=len(text))
                else:
                    report = tracker.finish(interrupted=False)
                    played_text = report.spoken_text
                    timing_source = report.timing_source
                    final_payload = SpeechReportPayload(state="finished", played_chars=report.played_chars)

            self._notify_stt_speaking(call_id, speech_id, False)
            if self._config.echo_guard_enabled:
                was_cut_short = bool(failed or interrupted or cancel_event.is_set())
                echo_end_text = (
                    ""
                    if not saw_chunk and was_cut_short
                    else echo_window_text(
                        text,
                        played_text,
                        timing_source=timing_source,
                        interrupted=was_cut_short,
                        cushion_words=self._config.echo_cutoff_cushion_words,
                    )
                )
                self._echo_guard.end_speech(call_id, speech_id, echo_end_text)
            tts_chars = chars_synthesized if chars_synthesized > 0 else (len(text) if saw_chunk else 0)
            if tts_chars > 0:
                self._enqueue_usage_post(
                    session,
                    UsagePayload(kind="tts", characters=tts_chars, cost_usd=0.0),
                )
            if session.active_speech is active:
                session.active_speech = None
            await self._post_speech_safe(call_id, speech_id, final_payload)

    async def _wait_for_room_ready(self, session: _CallSession, cancel_event: asyncio.Event) -> None:
        wait_secs = self._config.speak_wait_for_room_secs
        if wait_secs <= 0.0 or session.room_connected or session.closing or cancel_event.is_set():
            return
        ready_task = asyncio.create_task(session.room_ready.wait())
        cancel_task = asyncio.create_task(cancel_event.wait())
        close_task = asyncio.create_task(session.close_event.wait())
        try:
            _, pending = await asyncio.wait(
                {ready_task, cancel_task, close_task},
                timeout=wait_secs,
                return_when=asyncio.FIRST_COMPLETED,
            )
            for task in pending:
                task.cancel()
            if pending:
                await asyncio.gather(*pending, return_exceptions=True)
        except asyncio.CancelledError:
            for task in (ready_task, cancel_task, close_task):
                task.cancel()
            await asyncio.gather(ready_task, cancel_task, close_task, return_exceptions=True)
            raise

    async def _handle_stop_speech(self, speech_id: str) -> None:
        if speech_id not in self._cancelled_speech_ids:
            self._cancelled_speech_ids.append(speech_id)
        for session in list(self._sessions.values()):
            active = session.active_speech
            if active is not None and active.speech_id == speech_id:
                await self._interrupt_speech_obj(active, reason="stop_speech")
                return

    async def _interrupt_speech_obj(self, active: _ActiveSpeech, *, reason: str) -> None:
        if active.interrupted_reason is None:
            active.interrupted_reason = reason
        active.cancel_event.set()
        if active.publisher is not None:
            try:
                await active.publisher.interrupt()
            except Exception as exc:  # noqa: BLE001
                logger.warning("error interrupting publisher for %s: %s", active.speech_id, exc)

    async def _set_vendor_health(
        self,
        session: _CallSession,
        *,
        stt: VendorHealth | None = None,
        tts: VendorHealth | None = None,
    ) -> None:
        if stt is not None:
            session.stt_health = stt
        if tts is not None:
            session.tts_health = tts
        await self._report_status(session, force=False)

    async def _report_status(self, session: _CallSession, *, force: bool) -> None:
        current = self._effective_status(session)
        if not force and session.last_reported_status == current:
            return
        payload = VendorStatusPayload(stt=current[0], tts=current[1])
        try:
            await self._hub.post_status(session.call.id, payload)
            session.last_reported_status = current
        except HubHttpError as exc:
            if exc.status == 409:
                self._schedule_close_call(session.call.id)
                return
            if exc.status == 404:
                logger.debug("hub /status route unavailable (HTTP 404) for call %s", session.call.id)
                return
            logger.warning("failed to report vendor status for call %s (HTTP %d)", session.call.id, exc.status)
        except Exception as exc:  # noqa: BLE001
            logger.warning("failed to report vendor status for call %s: %s", session.call.id, exc)

    async def _post_transcript_safe(self, call_id: str, payload: TranscriptPayload) -> None:
        try:
            await self._hub.post_transcript(call_id, payload)
        except HubHttpError as exc:
            if exc.status == 409:
                self._schedule_close_call(call_id)
                return
            if exc.status == 404:
                logger.debug("hub /transcript route unavailable (HTTP 404) for call %s", call_id)
                return
            logger.warning("failed to post transcript for call %s (HTTP %d)", call_id, exc.status)
        except Exception as exc:  # noqa: BLE001
            logger.warning("failed to post transcript for call %s: %s", call_id, exc)

    def _enqueue_usage_post(
        self, session: _CallSession, payload: UsagePayload
    ) -> asyncio.Task[None]:
        return self._track_drain_task(
            self._post_usage_safe(session.call.id, payload),
            name=f"usage-{payload.kind}-{session.call.id}",
        )

    def _enqueue_stt_flush(self, session: _CallSession) -> None:
        if not session.pending_stt_samples:
            return
        total_seconds = sum(
            samples / rate
            for rate, samples in session.pending_stt_samples.items()
            if samples > 0 and rate > 0
        )
        if total_seconds * 1000.0 < 0.5:
            return
        session.pending_stt_samples.clear()
        session.stt_last_flush_ms = self._clock_ms()
        self._enqueue_usage_post(
            session,
            UsagePayload(kind="stt", audio_seconds=total_seconds, cost_usd=0.0),
        )

    async def _post_usage_safe(self, call_id: str, payload: UsagePayload) -> None:
        try:
            await self._hub.post_usage(call_id, payload)
        except HubHttpError as exc:
            if exc.status == 409:
                logger.debug("usage report ignored for ended call %s (HTTP 409)", call_id)
                self._schedule_close_call(call_id)
                return
            if exc.status == 404:
                logger.debug("hub /usage route unavailable (HTTP 404) for call %s", call_id)
                return
            logger.warning(
                "failed to post %s usage for call %s (HTTP %d)",
                payload.kind,
                call_id,
                exc.status,
            )
        except Exception as exc:  # noqa: BLE001
            logger.warning("failed to post %s usage for call %s: %s", payload.kind, call_id, exc)

    async def _post_speech_safe(
        self, call_id: str, speech_id: str, payload: SpeechReportPayload
    ) -> None:
        try:
            await self._hub.post_speech_report(call_id, speech_id, payload)
        except HubHttpError as exc:
            if exc.status == 409:
                self._schedule_close_call(call_id)
                return
            if exc.status == 404:
                logger.debug("hub /speech route unavailable (HTTP 404) for call %s", call_id)
                return
            logger.warning(
                "failed to post speech report for %s in call %s (HTTP %d)",
                speech_id,
                call_id,
                exc.status,
            )
        except Exception as exc:  # noqa: BLE001
            logger.warning("failed to post speech report for %s in call %s: %s", speech_id, call_id, exc)

    @staticmethod
    async def _await_task_quietly(task: asyncio.Task[None]) -> None:
        if task is asyncio.current_task():
            return
        try:
            await task
        except (asyncio.CancelledError, Exception):  # noqa: BLE001
            pass
