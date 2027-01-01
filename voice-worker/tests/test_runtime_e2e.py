#!/usr/bin/env python3
"""Hermetic E2E and unit tests for Voice 1b runtime, SSE client, echo guard, and recovery."""

from __future__ import annotations

import asyncio
import errno
import json
import socket
import sys
import threading
import unittest
from collections.abc import AsyncIterator, Callable
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from bridge_voice_worker.echo import (  # noqa: E402
    DEFAULT_ECHO_NO_ONSET_TAIL_WINDOW_MS,
    DEFAULT_ECHO_ONSET_TAIL_WINDOW_MS,
    DEFAULT_ECHO_TAIL_WINDOW_MS,
    EchoGuard,
    echo_window_text,
    is_backchannel,
    is_explicit_barge_in,
    should_barge_in,
)
from bridge_voice_worker.hub_client import HubClient, HubHttpError, SseEvent, parse_sse_lines  # noqa: E402
from bridge_voice_worker.playback import WordTiming  # noqa: E402
from bridge_voice_worker.protocol import (  # noqa: E402
    HubCall,
    HubTicket,
    SpeechReportPayload,
    TranscriptDelta,
    TranscriptPayload,
    UsagePayload,
    VendorStatusPayload,
    is_ticket_valid,
    parse_call,
    parse_speak_event,
    parse_stop_speech_event,
    verify_worker_token,
)
from bridge_voice_worker.room import HumanAudioTrack, LiveKitCallRoomFactory  # noqa: E402
from bridge_voice_worker.runtime import VoiceWorkerConfig, VoiceWorkerRuntime  # noqa: E402
from bridge_voice_worker.vendors import FakeSttProvider, FakeTtsProvider, TtsChunk  # noqa: E402

WORKER_SECRET = "worker-test-secret-0123456789abcdef"


def _first_final_stt(text: str) -> Any:
    """STT test double that emits one final delta on the first frame, then consumes silently."""

    class _FirstFinalStt:
        def __init__(self) -> None:
            self._emitted = False

        async def transcribe(
            self,
            call_id: str,
            speaker_id: str,
            speaker_kind: str,
            audio_frames: AsyncIterator[bytes],
        ) -> AsyncIterator[TranscriptDelta]:
            async for _ in audio_frames:
                if not self._emitted:
                    self._emitted = True
                    yield TranscriptDelta(
                        call_id=call_id,
                        speaker_id=speaker_id,
                        speaker_kind="human" if speaker_kind == "human" else "agent",
                        text=text,
                        is_final=True,
                        seq=1,
                    )

    return _FirstFinalStt()


def _make_call_dict(
    call_id: str = "call-1",
    *,
    ended_at: str | None = None,
    agents: tuple[str, ...] = ("opus-mac", "neon-mac"),
    humans: tuple[str, ...] = ("zane",),
) -> dict[str, Any]:
    participants = [
        {"handle": h, "kind": "human", "joined_at": "2026-12-30T06:00:00Z", "left_at": None}
        for h in humans
    ] + [
        {"handle": a, "kind": "agent", "joined_at": "2026-12-30T06:00:00Z", "left_at": None}
        for a in agents
    ]
    return {
        "id": call_id,
        "project_slug": "bridge",
        "title": "QA huddle",
        "started_by": "zane",
        "started_at": "2026-12-30T06:00:00Z",
        "ended_at": ended_at,
        "ended_by": "zane" if ended_at else None,
        "participants": participants,
    }


def _loopback_allowed() -> bool:
    server: socket.socket | None = None
    client: socket.socket | None = None
    try:
        server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        server.bind(("127.0.0.1", 0))
        server.listen(1)
        addr = server.getsockname()
        client = socket.create_connection(addr, timeout=0.5)
        return True
    except OSError as exc:
        if exc.errno in (errno.EPERM, errno.EACCES):
            return False
        raise
    finally:
        if client is not None:
            client.close()
        if server is not None:
            server.close()


class _InProcessHub:
    """Zero-socket fake implementing the HubClient async interface for sandbox-safe E2E."""

    def __init__(self) -> None:
        self.token_requests: list[tuple[str, str]] = []
        self.left_reports: list[tuple[str, str]] = []
        self.transcripts: list[tuple[str, dict[str, Any]]] = []
        self.speech_reports: list[tuple[str, str, dict[str, Any]]] = []
        self.status_reports: list[tuple[str, dict[str, Any]]] = []
        self.usage_reports: list[tuple[str, dict[str, Any]]] = []
        self.sse_connections = 0
        self.status_code_override: dict[str, int] = {}
        self._snapshot_calls: list[dict[str, Any]] = []
        self._active_queue: asyncio.Queue[SseEvent | None] | None = None

    def set_snapshot(self, calls: list[dict[str, Any]]) -> None:
        self._snapshot_calls = list(calls)

    def push_event(self, event: str, payload: dict[str, Any]) -> None:
        if self._active_queue is not None:
            self._active_queue.put_nowait(SseEvent(event=event, data=json.dumps(payload)))

    def drop_stream(self) -> None:
        if self._active_queue is not None:
            self._active_queue.put_nowait(None)

    async def iter_events(self, stop_event: asyncio.Event) -> AsyncIterator[SseEvent]:
        self.sse_connections += 1
        queue: asyncio.Queue[SseEvent | None] = asyncio.Queue()
        self._active_queue = queue
        yield SseEvent(event="snapshot", data=json.dumps({"calls": self._snapshot_calls}))
        try:
            while not stop_event.is_set():
                get_task = asyncio.create_task(queue.get())
                stop_task = asyncio.create_task(stop_event.wait())
                done, pending = await asyncio.wait(
                    {get_task, stop_task}, return_when=asyncio.FIRST_COMPLETED
                )
                for p in pending:
                    p.cancel()
                if stop_task in done:
                    return
                item = get_task.result()
                if item is None:
                    return
                yield item
        finally:
            if self._active_queue is queue:
                self._active_queue = None

    async def fetch_token(self, call_id: str, identity: str) -> HubTicket:
        self.token_requests.append((call_id, identity))
        return HubTicket(
            url="wss://fake-livekit.local:7880",
            identity=identity,
            token=f"tok-{call_id}-{identity}",
            expires_at="2099-01-01T00:00:00Z",
        )

    async def report_participant_left(self, call_id: str, handle: str) -> None:
        self.left_reports.append((call_id, handle))

    async def post_transcript(self, call_id: str, payload: TranscriptPayload) -> None:
        override = self.status_code_override.get("transcript")
        if override is not None:
            raise HubHttpError(override)
        self.transcripts.append((call_id, payload.to_dict()))

    async def post_speech_report(
        self, call_id: str, speech_id: str, payload: SpeechReportPayload
    ) -> None:
        override = self.status_code_override.get("speech")
        if override is not None:
            raise HubHttpError(override)
        self.speech_reports.append((call_id, speech_id, payload.to_dict()))

    async def post_status(self, call_id: str, payload: VendorStatusPayload) -> None:
        override = self.status_code_override.get("status")
        if override is not None:
            raise HubHttpError(override)
        self.status_reports.append((call_id, payload.to_dict()))

    async def post_usage(self, call_id: str, payload: UsagePayload) -> None:
        override = self.status_code_override.get("usage")
        if override is not None:
            raise HubHttpError(override)
        self.usage_reports.append((call_id, payload.to_dict()))


class _FakeAgentPublisher:
    def __init__(
        self,
        agent_id: str,
        *,
        play_gate: asyncio.Event | None = None,
        partial_on_cancel: bool = False,
    ) -> None:
        self.agent_id = agent_id
        self.chunks_played: list[TtsChunk] = []
        self.interrupted_count = 0
        self.closed = False
        self._play_gate = play_gate
        self._partial_on_cancel = partial_on_cancel

    async def play_chunk(self, chunk: TtsChunk, cancel_event: asyncio.Event) -> int:
        if cancel_event.is_set():
            return 0
        if self._play_gate is not None:
            wait_task = asyncio.create_task(self._play_gate.wait())
            cancel_task = asyncio.create_task(cancel_event.wait())
            done, pending = await asyncio.wait(
                {wait_task, cancel_task}, return_when=asyncio.FIRST_COMPLETED
            )
            for p in pending:
                p.cancel()
            if cancel_task in done:
                return chunk.pcm_samples // 2 if self._partial_on_cancel else 0
        self.chunks_played.append(chunk)
        return chunk.pcm_samples

    async def interrupt(self) -> None:
        self.interrupted_count += 1

    async def close(self) -> None:
        self.closed = True


class _FakeCallRoom:
    def __init__(self, publisher_factory: Callable[[str], _FakeAgentPublisher]) -> None:
        self._publisher_factory = publisher_factory
        self._on_human_track: Callable[[HumanAudioTrack], None] | None = None
        self._on_human_left: Callable[[str], None] | None = None
        self.publishers: dict[str, _FakeAgentPublisher] = {}
        self.connected_tickets: dict[str, HubTicket] = {}
        self.closed = False

    async def start(
        self,
        on_human_track: Callable[[HumanAudioTrack], None],
        on_human_left: Callable[[str], None],
    ) -> None:
        self._on_human_track = on_human_track
        self._on_human_left = on_human_left

    def inject_track(self, identity: str, handle: str, frames: AsyncIterator[bytes]) -> None:
        assert self._on_human_track is not None
        self._on_human_track(HumanAudioTrack(identity=identity, handle=handle, frames=frames))

    def inject_human_left(self, handle: str) -> None:
        assert self._on_human_left is not None
        self._on_human_left(handle)

    async def connect_agent(self, agent_id: str, ticket: HubTicket) -> _FakeAgentPublisher:
        pub = self._publisher_factory(agent_id)
        self.publishers[agent_id] = pub
        self.connected_tickets[agent_id] = ticket
        return pub

    async def disconnect_agent(self, agent_id: str) -> None:
        pub = self.publishers.pop(agent_id, None)
        if pub is not None:
            await pub.close()

    async def close(self) -> None:
        self.closed = True
        for pub in list(self.publishers.values()):
            await pub.close()
        self.publishers.clear()


class _FakeRoomFactory:
    def __init__(
        self, publisher_factory: Callable[[str], _FakeAgentPublisher] | None = None
    ) -> None:
        self.rooms: dict[str, _FakeCallRoom] = {}
        self.worker_tickets: dict[str, HubTicket] = {}
        self._publisher_factory = publisher_factory or (lambda aid: _FakeAgentPublisher(aid))

    async def open_call_room(self, call: HubCall, worker_ticket: HubTicket) -> _FakeCallRoom:
        room = _FakeCallRoom(self._publisher_factory)
        self.rooms[call.id] = room
        self.worker_tickets[call.id] = worker_ticket
        return room


class _RecordingTts:
    """TTS fake recording (text, voice_id) calls and honoring cancel mid-stream."""

    def __init__(self, ms_per_word: float = 250.0, *, fail_once: bool = False) -> None:
        self.calls: list[tuple[str, str]] = []
        self.ms_per_word = ms_per_word
        self._fail_once = fail_once

    async def synthesize_stream(
        self, text: str, voice_id: str, cancel_event: asyncio.Event
    ) -> AsyncIterator[TtsChunk]:
        self.calls.append((text, voice_id))
        if self._fail_once:
            self._fail_once = False
            raise RuntimeError("simulated TTS outage")
        sample_rate_hz = 24_000
        samples = int(sample_rate_hz * (self.ms_per_word / 1000.0))
        elapsed = 0.0
        for word in text.split():
            if cancel_event.is_set():
                return
            timing = WordTiming(word=word, start_ms=elapsed, end_ms=elapsed + self.ms_per_word)
            elapsed += self.ms_per_word
            yield TtsChunk(pcm_samples=samples, sample_rate_hz=sample_rate_hz, timings=(timing,))
            await asyncio.sleep(0)


async def _wait_until(predicate: Callable[[], bool], timeout: float = 3.0) -> None:
    deadline = asyncio.get_running_loop().time() + timeout
    while asyncio.get_running_loop().time() < deadline:
        if predicate():
            return
        await asyncio.sleep(0.01)
    raise AssertionError("timed out waiting for condition")


class Voice1bUnitTests(unittest.TestCase):
    def test_parse_sse_lines_handles_comments_multiline_and_crlf(self) -> None:
        lines = [
            ": keep-alive\r\n",
            "\r\n",
            "event: snapshot\r\n",
            'data: {"calls":\r\n',
            "data: []}\r\n",
            "\r\n",
            "event: stop_speech\n",
            'data: {"speech_id":"s1"}\n',
            "\n",
        ]
        events = list(parse_sse_lines(lines))
        self.assertEqual(len(events), 2)
        self.assertEqual(events[0].event, "snapshot")
        self.assertEqual(json.loads(events[0].data), {"calls": []})
        self.assertEqual(events[1].event, "stop_speech")
        self.assertEqual(json.loads(events[1].data), {"speech_id": "s1"})

    def test_protocol_parsers_and_ticket_validity(self) -> None:
        call = parse_call(_make_call_dict("c99"))
        self.assertTrue(call.is_active)
        self.assertEqual(call.present_agents, ("opus-mac", "neon-mac"))
        self.assertEqual(call.present_humans, ("zane",))
        speak = parse_speak_event(
            json.dumps({"speech_id": "s1", "call_id": "c99", "agent_id": "neon-mac", "text": "Hi"})
        )
        self.assertEqual(speak.agent_id, "neon-mac")
        self.assertEqual(parse_stop_speech_event('{"speech_id":"s1"}').speech_id, "s1")
        expired = HubTicket("wss://x", "worker", "t", "2020-01-01T00:00:00Z")
        valid = HubTicket("wss://x", "worker", "t", "2099-01-01T00:00:00Z")
        self.assertFalse(is_ticket_valid(expired))
        self.assertTrue(is_ticket_valid(valid))

    def test_echo_guard_suppresses_bleed_but_allows_short_barge_in(self) -> None:
        now = [1000.0]
        guard = EchoGuard(tail_window_ms=600.0, clock_ms=lambda: now[0])
        guard.begin_speech("c1", "s1", "The Rust dispatcher looks completely healthy right now.")

        self.assertTrue(guard.is_echo("c1", "dispatcher looks completely healthy"))
        self.assertTrue(guard.is_echo("c1", "dispatcher completely healthy"))
        self.assertTrue(guard.is_echo("c1", "completely healthy"))

        self.assertFalse(guard.is_echo("c1", "stop"))
        self.assertFalse(guard.is_echo("c1", "wait"))
        self.assertFalse(guard.is_echo("c1", "stop the"))
        self.assertFalse(guard.is_echo("c1", "wait hold on"))
        self.assertFalse(guard.is_echo("c1", "actually check the cargo tests"))
        self.assertFalse(guard.is_echo("c1", "dispatcher is broken right now"))

        guard.end_speech("c1", "s1", "The Rust dispatcher looks")
        now[0] = 1500.0
        self.assertTrue(guard.is_echo("c1", "the rust dispatcher"))
        self.assertFalse(guard.is_echo("c1", "completely healthy right now"))
        now[0] = 1700.0
        self.assertFalse(guard.is_echo("c1", "the rust dispatcher"))

        # Growing 1-2 word partials matching active speech are held (or echoed if >=12 chars); explicit barge-ins pass.
        guard.begin_speech("c1", "s2", "The dispatcher restarted cleanly after the update.")
        self.assertEqual(guard.classify_delta("c1", "The", is_final=False), "hold")
        self.assertEqual(guard.classify_delta("c1", "after the", is_final=False), "hold")
        self.assertEqual(guard.classify_delta("c1", "The dispatcher", is_final=False), "echo")
        self.assertEqual(guard.classify_delta("c1", "The bug", is_final=False), "allow")
        self.assertEqual(guard.classify_delta("c1", "The", is_final=True), "allow")
        self.assertEqual(guard.classify_delta("c1", "wait", is_final=False), "allow")
        self.assertEqual(guard.classify_delta("c1", "stop", is_final=False), "allow")
        self.assertEqual(guard.classify_delta("c1", "hold on", is_final=False), "allow")

    def test_echo_guard_extended_tail_asr_drift_short_finals_and_cross_window(self) -> None:
        now = [1000.0]
        guard = EchoGuard(clock_ms=lambda: now[0])
        self.assertEqual(guard.tail_window_ms, DEFAULT_ECHO_TAIL_WINDOW_MS)
        self.assertGreaterEqual(guard.tail_window_ms, 2500.0)

        # Late finalization (~2.0s post-speech) matches ONLY when audio onset fell during speech or
        # within the shorter acoustic allowance; providers without onset fall back to 600ms.
        guard.begin_speech("c1", "s1", "Using kokoro onnx for local voice synthesis right now.")
        guard.end_speech("c1", "s1", "Using kokoro onnx for local voice synthesis right now.")
        now[0] = 3000.0
        self.assertTrue(guard.is_echo("c1", "using kokoro wongs for voice synthesis", onset_ms=800.0))
        self.assertTrue(guard.is_echo("c1", "wongs for voice synthesis", onset_ms=1200.0))
        self.assertTrue(guard.is_echo("c1", "right now", onset_ms=900.0))
        self.assertFalse(guard.is_echo("c1", "go ahead", onset_ms=900.0))
        self.assertFalse(guard.is_echo("c1", "using kokoro onnx for voice synthesis"))
        self.assertFalse(guard.is_echo("c1", "using kokoro onnx for voice synthesis", onset_ms=1700.0))
        # Backchannel/short partial holds apply when audio onset is eligible, not to late answers.
        self.assertEqual(guard.classify_delta("c1", "right now", is_final=False, onset_ms=900.0), "hold")
        self.assertEqual(guard.classify_delta("c1", "right now", is_final=False, onset_ms=1700.0), "allow")
        now[0] = 3600.0
        self.assertFalse(guard.is_echo("c1", "using kokoro onnx for voice synthesis", onset_ms=800.0))

        # Phonetic drift ("SQLite" -> "eskew light", dropped word, garbled first word).
        guard.begin_speech("c1", "s2", "The voice worker uses SQLite for storage.")
        self.assertTrue(guard.is_echo("c1", "the voice worker uses sqlite"))
        self.assertTrue(guard.is_echo("c1", "the voice workr uses sqlite"))
        self.assertTrue(guard.is_echo("c1", "voice worker uses eskew light"))
        self.assertFalse(guard.is_echo("c1", "actually check the cargo tests"))
        self.assertFalse(guard.is_echo("c1", "the voice worker is broken now"))
        # Distinct phrase containing "wait" inside an echoed line is still suppressed (and drift
        # elsewhere in the line still matches when "wait" is aligned exactly).
        guard.begin_speech("c1", "s3", "Please wait for the Rust build to finish cleanly.")
        self.assertTrue(guard.is_echo("c1", "wait for the rust build"))
        self.assertFalse(guard.is_echo("c1", "wait hold on"))
        self.assertFalse(guard.is_echo("c1", "hang on"))
        self.assertFalse(guard.is_echo("c1", "excuse me"))
        guard.clear_call("c1")
        guard.begin_speech("c1", "s4", "Please wait for the kokoro onnx build to finish.")
        self.assertTrue(guard.is_echo("c1", "wait for the kokoro wongs build"))
        guard.clear_call("c1")
        guard.begin_speech("c1", "s5", "Please don't restart the hub.")
        self.assertTrue(guard.is_echo("c1", "don't restart the hub"))

        # Cross-window bleed spanning end of turn 1 and start of turn 2.
        guard.clear_call("c1")
        guard.begin_speech("c1", "a1", "Everything in cargo check is green")
        guard.end_speech("c1", "a1", "Everything in cargo check is green")
        guard.begin_speech("c1", "a2", "and we can push the branch now.")
        self.assertTrue(guard.is_echo("c1", "is green and we can push"))

        # Cutoff cushion extends untimed ("estimated") TTS only, never exact word-aligned cutoffs.
        full = "one two three four five six seven eight nine ten"
        self.assertEqual(
            echo_window_text(full, "one two", timing_source="word_aligned", interrupted=True, cushion_words=4),
            "one two",
        )
        self.assertEqual(
            echo_window_text(full, "one two", timing_source="estimated", interrupted=True, cushion_words=4),
            "one two three four five six",
        )
        self.assertEqual(
            echo_window_text(full, "one two", timing_source="estimated", interrupted=False, cushion_words=4),
            full,
        )

    def test_echo_guard_allows_corrections_in_agents_own_words(self) -> None:
        guard = EchoGuard(clock_ms=lambda: 1000.0)
        guard.begin_speech("c1", "s1", "Next I will merge the pull request and restart the hub.")
        for correction in (
            "No, merge the pull request",
            "don't restart the hub",
            "never restart the hub",
            "do not merge the pull request",
            "stop, merge the pull request",
            "wait, restart the hub",
        ):
            self.assertEqual(
                guard.classify_delta("c1", correction, is_final=True),
                "allow",
                correction,
            )

        guard.clear_call("c1")
        guard.begin_speech("c1", "s2", "I think we should deploy the hub tonight.")
        self.assertEqual(
            guard.classify_delta("c1", "we should not deploy the hub tonight", is_final=True),
            "allow",
        )

        # Agent having a negation/command word elsewhere must not excuse a correction.
        guard.clear_call("c1")
        guard.begin_speech("c1", "s3", "There is no conflict, so next I will merge the pull request.")
        self.assertEqual(guard.classify_delta("c1", "No, merge the pull request", is_final=True), "allow")

        # Dropping a negation word from the agent's line flips meaning and must not be suppressed.
        guard.clear_call("c1")
        guard.begin_speech("c1", "s4", "I will not restart the hub tonight.")
        self.assertEqual(guard.classify_delta("c1", "I will restart the hub tonight.", is_final=True), "allow")

        # Fuzzy token matching must never equate a command word ("stop") with a similar word ("step").
        guard.clear_call("c1")
        guard.begin_speech("c1", "s5", "Next step is to merge the pull request.")
        self.assertEqual(guard.classify_delta("c1", "Stop, is to merge the pull request.", is_final=True), "allow")

        # Replies changing an ordinary number, name, or verb must not be forgiven as ASR drift.
        ordinary_changes = (
            ("Set the timeout to 30 seconds.", "set the timeout to 60 seconds"),
            ("Next I will merge the pull request and restart the hub.", "merge the other pull request"),
            ("Next I will merge the pull request and restart the hub.", "restart the staging hub"),
            ("Next I will merge the pull request and restart the hub.", "close the pull request and restart the hub"),
            ("I think we should deploy the hub tonight.", "we should deploy the hub tomorrow"),
            ("Assign the review to Gemini.", "assign the review to Claude"),
            ("I will not merge the pull request, I will close the pull request.", "I will merge the pull request"),
        )
        for idx, (agent_line, reply) in enumerate(ordinary_changes):
            guard.clear_call("c1")
            guard.begin_speech("c1", f"ord-{idx}", agent_line)
            self.assertEqual(
                guard.classify_delta("c1", reply, is_final=True),
                "allow",
                reply,
            )

    def test_echo_guard_allows_post_speech_answers_and_skips_long_similarity_fallback(self) -> None:
        now = [1000.0]
        guard = EchoGuard(clock_ms=lambda: now[0])
        self.assertEqual(guard.onset_tail_window_ms, DEFAULT_ECHO_ONSET_TAIL_WINDOW_MS)
        self.assertEqual(guard.onset_tail_window_ms, 250.0)
        self.assertEqual(guard.no_onset_tail_window_ms, DEFAULT_ECHO_NO_ONSET_TAIL_WINDOW_MS)
        self.assertEqual(guard.no_onset_tail_window_ms, 600.0)

        cases = (
            ("The branch is ready. Do you want me to ship it?", "Ship it."),
            ("Should I merge it now or wait for review?", "merge it now"),
            ("Should I merge it now or wait for review?", "Wait for review."),
            ("Should we pick the first or second option?", "second option"),
            ("Should we use Postgres for the cache or Redis?", "use Postgres for the cache"),
        )
        for idx, (agent_line, reply) in enumerate(cases):
            now[0] = 1000.0
            guard.clear_call("c1")
            guard.begin_speech("c1", f"s-{idx}", agent_line)
            guard.end_speech("c1", f"s-{idx}", agent_line)
            # Final arrives 1.8 s after agent finishes.
            now[0] = 2800.0
            self.assertEqual(
                guard.classify_delta("c1", reply, is_final=True, onset_ms=1700.0),
                "allow",
                f"onset after speech: {reply}",
            )
            self.assertEqual(
                guard.classify_delta("c1", reply, is_final=True),
                "allow",
                f"no onset past 600ms: {reply}",
            )
            # Echo that actually started while the agent was speaking is still suppressed.
            self.assertEqual(
                guard.classify_delta("c1", reply, is_final=True, onset_ms=800.0),
                "echo",
                f"onset during speech: {reply}",
            )

        # Known onset uses the shorter 250 ms allowance while no-onset keeps the 600 ms tail.
        now[0] = 1000.0
        guard.clear_call("c1")
        guard.begin_speech("c1", "s-quick", "The branch is ready. Do you want me to ship it?")
        guard.end_speech("c1", "s-quick", "The branch is ready. Do you want me to ship it?")
        now[0] = 2800.0
        self.assertEqual(guard.classify_delta("c1", "Ship it.", is_final=True, onset_ms=1200.0), "echo")
        for offset_ms in (400.0, 600.0, 700.0):
            self.assertEqual(
                guard.classify_delta("c1", "Ship it.", is_final=True, onset_ms=1000.0 + offset_ms),
                "allow",
                f"onset +{offset_ms}ms",
            )
        now[0] = 1500.0
        self.assertEqual(guard.classify_delta("c1", "Ship it.", is_final=True), "echo")
        now[0] = 1700.0
        self.assertEqual(guard.classify_delta("c1", "Ship it.", is_final=True), "allow")

        # Long non-matching partials (>12 tokens) skip joined SequenceMatcher fallback entirely.
        from unittest.mock import patch

        from bridge_voice_worker.echo import _matches_joined_similarity

        guard.clear_call("c1")
        long_line = " ".join(f"agentword{i}" for i in range(120))
        long_partial = " ".join(f"humanword{i}" for i in range(31))
        guard.begin_speech("c1", "s-long", long_line)
        self.assertEqual(guard.classify_delta("c1", long_partial, is_final=False), "allow")
        with patch("bridge_voice_worker.echo.difflib.SequenceMatcher") as seq_mock:
            self.assertFalse(
                _matches_joined_similarity(
                    tuple(long_partial.split()),
                    tuple(long_line.split()),
                    char_similarity_threshold=0.80,
                    delta_critical=frozenset(),
                    source_negations=frozenset(),
                )
            )
            self.assertEqual(seq_mock.call_count, 0)

    def test_should_barge_in_filters_backchannels_and_short_partials(self) -> None:
        for cmd in ("stop", "wait", "hold on", "hang on", "excuse me", "pause", "quiet", "cancel", "shh", "wait hold on"):
            self.assertTrue(is_explicit_barge_in(cmd), cmd)
            self.assertTrue(should_barge_in(cmd, is_final=False), cmd)
            self.assertTrue(should_barge_in(cmd, is_final=True), cmd)

        for ack in ("yeah", "yep", "yes", "ok", "okay", "right", "mm-hmm", "uh huh", "got it", "yeah okay", "thanks"):
            self.assertTrue(is_backchannel(ack), ack)
            self.assertFalse(should_barge_in(ack, is_final=False), ack)
            self.assertFalse(should_barge_in(ack, is_final=True), ack)

        # Single non-command word never interrupts; 2-word non-command waits for final; 3+ interrupts on partial.
        self.assertFalse(should_barge_in("cleanly", is_final=False))
        self.assertFalse(should_barge_in("cleanly", is_final=True))
        self.assertFalse(should_barge_in("check branch", is_final=False))
        self.assertTrue(should_barge_in("check branch", is_final=True))
        self.assertTrue(should_barge_in("actually check the", is_final=False))
        self.assertFalse(should_barge_in("   ", is_final=True))

    def test_livekit_factory_filters_non_human_tracks(self) -> None:
        subscribed: list[str] = []

        class FakeLocal:
            identity = "worker"

        class FakeRoom:
            def __init__(self) -> None:
                self.local_participant = FakeLocal()
                self.handlers: dict[str, Callable[..., Any]] = {}

            def on(self, name: str):
                def _wrap(fn):
                    self.handlers[name] = fn
                    return fn

                return _wrap

            async def connect(self, url: str, token: str) -> None:
                del url, token

            async def disconnect(self) -> None:
                pass

        class FakeTrackKind:
            KIND_AUDIO = 1

        class FakeTrack:
            kind = 1

        class FakeParticipant:
            def __init__(self, identity: str, attrs: dict[str, str] | None = None) -> None:
                self.identity = identity
                self.attributes = attrs or {}

        class _EmptyAsyncIter:
            def __aiter__(self):
                return self

            async def __anext__(self):
                raise StopAsyncIteration

        class FakeRtc:
            Room = FakeRoom
            TrackKind = FakeTrackKind

            @staticmethod
            def AudioStream(track: Any) -> Any:  # noqa: N802
                del track
                return _EmptyAsyncIter()

        async def _run() -> None:
            factory = LiveKitCallRoomFactory(rtc_module=FakeRtc)
            room = await factory.open_call_room(
                parse_call(_make_call_dict("c1")),
                HubTicket("wss://lk.local", "worker", "jwt", "2099-01-01T00:00:00Z"),
            )
            subscribed_rates: list[int | None] = []
            await room.start(
                on_human_track=lambda track: (
                    subscribed.append(track.identity),
                    subscribed_rates.append(track.sample_rate_hz),
                ),
                on_human_left=lambda _h: None,
            )
            handler = room._room.handlers["track_subscribed"]  # type: ignore[attr-defined]
            handler(FakeTrack(), None, FakeParticipant("agent:neon-mac", {"bridge_kind": "agent"}))
            handler(FakeTrack(), None, FakeParticipant("worker", {"bridge_kind": "human"}))
            handler(FakeTrack(), None, FakeParticipant("user:zane"))
            await room.close()
            self.assertEqual(subscribed_rates, [16_000])

        asyncio.run(_run())
        self.assertEqual(subscribed, ["user:zane"])

    def test_hub_client_sends_bearer_auth_and_redacts_secret_on_errors(self) -> None:
        from unittest.mock import patch

        requests: list[tuple[str, str, dict[str, str], bytes | None]] = []

        class FakeResp:
            def __init__(self, status: int, body: bytes) -> None:
                self.status = status
                self._body = body
                self._lines = body.splitlines(keepends=True)
                self._idx = 0

            def read(self) -> bytes:
                return self._body

            def readline(self) -> bytes:
                if self._idx >= len(self._lines):
                    return b""
                line = self._lines[self._idx]
                self._idx += 1
                return line

        class FakeConn:
            def __init__(self, resp: FakeResp) -> None:
                self._resp = resp
                self.sock = None

            def request(self, method: str, path: str, body: bytes | None = None, headers: dict[str, str] | None = None) -> None:
                requests.append((method, path, dict(headers or {}), body))

            def getresponse(self) -> FakeResp:
                return self._resp

            def close(self) -> None:
                pass

        responses = [
            FakeResp(401, b'{"error":"unauthorized"}'),
            FakeResp(200, b'{"url":"wss://lk.local:7880","identity":"worker","token":"jwt","expires_at":"2099-01-01T00:00:00Z"}'),
            FakeResp(200, b'event: snapshot\ndata: {"calls":[]}\n\n'),
            FakeResp(204, b""),
        ]

        def _fake_make_conn(base_url: str, timeout_secs: float):
            del base_url, timeout_secs
            return FakeConn(responses.pop(0)), ""

        client = HubClient("http://hub.local:4100", WORKER_SECRET)
        self.assertNotIn(WORKER_SECRET, repr(client))
        with patch("bridge_voice_worker.hub_client._make_connection", side_effect=_fake_make_conn):
            with self.assertRaises(HubHttpError) as ctx:
                asyncio.run(client.fetch_token("call 1", "worker"))
            self.assertEqual(ctx.exception.status, 401)
            self.assertNotIn(WORKER_SECRET, str(ctx.exception))

            ticket = asyncio.run(client.fetch_token("call 1", "worker"))
            self.assertEqual(ticket.identity, "worker")

            async def _read_sse() -> list[SseEvent]:
                return [ev async for ev in client.iter_events(asyncio.Event())]

            events = asyncio.run(_read_sse())
            self.assertEqual(events, [SseEvent(event="snapshot", data='{"calls":[]}')])

            asyncio.run(
                client.post_usage(
                    "call 1",
                    UsagePayload(kind="stt", audio_seconds=1.5, cost_usd=0.0),
                )
            )

        self.assertEqual(requests[0][0], "POST")
        self.assertEqual(requests[0][1], "/api/voice/worker/calls/call%201/token")
        self.assertEqual(requests[0][2]["Authorization"], f"Bearer {WORKER_SECRET}")
        self.assertEqual(requests[2][0], "GET")
        self.assertEqual(requests[2][1], "/api/voice/worker/events")
        self.assertEqual(requests[2][2]["Accept"], "text/event-stream")
        self.assertEqual(requests[3][0], "POST")
        self.assertEqual(requests[3][1], "/api/voice/worker/calls/call%201/usage")
        self.assertEqual(requests[3][2]["Authorization"], f"Bearer {WORKER_SECRET}")
        self.assertEqual(requests[3][2]["Content-Type"], "application/json")
        self.assertEqual(
            json.loads((requests[3][3] or b"{}").decode("utf-8")),
            {
                "kind": "stt",
                "audio_seconds": 1.5,
                "characters": 0,
                "input_tokens": 0,
                "output_tokens": 0,
                "cost_usd": 0.0,
            },
        )
        sanitized = UsagePayload(
            kind="tts",
            audio_seconds=float("nan"),
            characters=-10,
            input_tokens=-1,
            output_tokens=-2,
            cost_usd=float("inf"),
        ).to_dict()
        self.assertEqual(
            sanitized,
            {
                "kind": "tts",
                "audio_seconds": 0.0,
                "characters": 0,
                "input_tokens": 0,
                "output_tokens": 0,
                "cost_usd": 0.0,
            },
        )

    def test_livekit_room_auto_subscribe_false_and_duplicate_identity_ignored(self) -> None:
        connect_options: list[object] = []
        subscribed_pubs: list[str] = []
        left_events: list[str] = []
        disconnect_events: list[str] = []

        class FakeDisconnectReason:
            DUPLICATE_IDENTITY = 2
            CLIENT_INITIATED = 1

        class FakeRoomOptions:
            def __init__(self, auto_subscribe: bool = True) -> None:
                self.auto_subscribe = auto_subscribe

        class FakeLocal:
            identity = "worker"

        class FakePub:
            def __init__(self, sid: str, kind: int = 1) -> None:
                self.sid = sid
                self.kind = kind

            def set_subscribed(self, flag: bool) -> None:
                if flag:
                    subscribed_pubs.append(self.sid)

        class FakeParticipant:
            def __init__(self, identity: str, pubs: dict[str, FakePub] | None = None, attrs: dict[str, str] | None = None) -> None:
                self.identity = identity
                self.track_publications = pubs or {}
                self.attributes = attrs or {}

        class FakeRoom:
            def __init__(self) -> None:
                self.local_participant = FakeLocal()
                self.handlers: dict[str, Callable[..., Any]] = {}
                self.remote_participants: dict[str, FakeParticipant] = {
                    "p1": FakeParticipant("user:zane", {"pub-human": FakePub("pub-human")}),
                    "p2": FakeParticipant("agent:neon-mac", {"pub-agent": FakePub("pub-agent")}, {"bridge_kind": "agent"}),
                }

            def on(self, name: str):
                def _wrap(fn):
                    self.handlers[name] = fn
                    return fn

                return _wrap

            async def connect(self, url: str, token: str, options: Any = None) -> None:
                del url, token
                connect_options.append(options)

            async def disconnect(self) -> None:
                pass

        class FakeTrackKind:
            KIND_AUDIO = 1

        class FakeRtc:
            Room = FakeRoom
            RoomOptions = FakeRoomOptions
            DisconnectReason = FakeDisconnectReason
            TrackKind = FakeTrackKind

        async def _run() -> None:
            factory = LiveKitCallRoomFactory(rtc_module=FakeRtc)
            room = await factory.open_call_room(
                parse_call(_make_call_dict("c1")),
                HubTicket("wss://lk.local", "worker", "jwt", "2099-01-01T00:00:00Z"),
            )
            await room.start(
                on_human_track=lambda _t: None,
                on_human_left=left_events.append,
                on_disconnected=lambda: disconnect_events.append("dropped"),
            )
            disc = room._room.handlers["participant_disconnected"]  # type: ignore[attr-defined]
            disc(FakeParticipant("user:zane"), FakeDisconnectReason.DUPLICATE_IDENTITY)
            disc(FakeParticipant("user:zane"), FakeDisconnectReason.CLIENT_INITIATED)
            room._room.remote_participants.clear()  # type: ignore[attr-defined]
            disc(FakeParticipant("user:kim"), FakeDisconnectReason.CLIENT_INITIATED)
            room._room.handlers["disconnected"]()  # type: ignore[attr-defined]
            await room.close()

        asyncio.run(_run())
        self.assertEqual(len(connect_options), 1)
        self.assertFalse(connect_options[0].auto_subscribe)  # type: ignore[attr-defined]
        self.assertEqual(subscribed_pubs, ["pub-human"])
        self.assertEqual(left_events, ["kim"])
        self.assertEqual(disconnect_events, ["dropped"])


class Voice1bRuntimeTests(unittest.TestCase):
    def _config(self, **overrides: Any) -> VoiceWorkerConfig:
        params: dict[str, Any] = {
            "hub_url": "http://hub.local:4100",
            "worker_token": WORKER_SECRET,
            "voice_map": {"opus-mac": "voice-opus", "neon-mac": "voice-neon"},
            "default_voice_id": "voice-default",
            "reconnect_initial_secs": 0.02,
            "reconnect_max_secs": 0.05,
            "room_retry_initial_secs": 0.02,
            "room_retry_max_secs": 0.05,
            "stt_retry_initial_secs": 0.02,
            "stt_retry_max_secs": 0.05,
            "participant_left_grace_secs": 0.02,
        }
        params.update(overrides)
        return VoiceWorkerConfig(**params)

    def test_per_speaker_stt_ignores_non_human_and_reports_left(self) -> None:
        hub = _InProcessHub()
        hub.set_snapshot([_make_call_dict("call-1", humans=("zane", "kim"))])
        rooms = _FakeRoomFactory()
        tts = _RecordingTts()
        stt = FakeSttProvider(["Checking the dispatcher."])

        async def _run() -> None:
            runtime = VoiceWorkerRuntime(self._config(), hub, rooms, stt, tts)  # type: ignore[arg-type]
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(lambda: "call-1" in rooms.rooms)
                room = rooms.rooms["call-1"]

                async def _one_frame() -> AsyncIterator[bytes]:
                    yield b"\x00" * 320
                    await asyncio.sleep(0.05)

                room.inject_track("agent:neon-mac", "neon-mac", _one_frame())
                room.inject_track("worker", "worker", _one_frame())
                room.inject_track("user:zane", "zane", _one_frame())
                await _wait_until(lambda: any(p.get("final") is True for _, p in hub.transcripts))

                self.assertEqual(tts.calls, [])

                room.inject_human_left("zane")
                await _wait_until(lambda: ("call-1", "zane") in hub.left_reports)
            finally:
                stop.set()
                await task

        asyncio.run(_run())
        self.assertTrue(all(p["identity"] == "user:zane" for _, p in hub.transcripts))
        self.assertEqual(len({p["utterance_id"] for _, p in hub.transcripts}), 1)
        finals = [p for _, p in hub.transcripts if p["final"]]
        self.assertEqual(finals[0]["text"], "Checking the dispatcher.")
        self.assertGreaterEqual(finals[0]["started_at_ms"], 0)
        self.assertIn(("call-1", "worker"), hub.token_requests)
        self.assertIn(("call-1", "agent:opus-mac"), hub.token_requests)
        self.assertIn(("call-1", "agent:neon-mac"), hub.token_requests)
        self.assertEqual(hub.status_reports[0], ("call-1", {"stt": "ok", "tts": "ok"}))

    def test_speak_uses_agent_voice_streams_and_stops_on_stop_speech(self) -> None:
        hub = _InProcessHub()
        hub.set_snapshot([_make_call_dict("call-1")])
        play_gate = asyncio.Event()
        second_chunk_entered = asyncio.Event()
        gate_neon = False
        chunk_count = 0

        class GatedPublisher(_FakeAgentPublisher):
            async def play_chunk(self, chunk: TtsChunk, cancel_event: asyncio.Event) -> int:
                nonlocal chunk_count
                if not gate_neon or self.agent_id != "neon-mac":
                    self.chunks_played.append(chunk)
                    return chunk.pcm_samples
                chunk_count += 1
                if chunk_count == 1:
                    self.chunks_played.append(chunk)
                    return chunk.pcm_samples
                if chunk_count == 2:
                    second_chunk_entered.set()
                    return await super().play_chunk(chunk, cancel_event)
                return chunk.pcm_samples

        rooms = _FakeRoomFactory(
            lambda aid: GatedPublisher(aid, play_gate=play_gate, partial_on_cancel=False)
        )
        tts = _RecordingTts()

        async def _run() -> None:
            runtime = VoiceWorkerRuntime(self._config(), hub, rooms, FakeSttProvider(), tts)  # type: ignore[arg-type]
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(lambda: "call-1" in rooms.rooms)
                hub.push_event(
                    "speak",
                    {"speech_id": "s1", "call_id": "call-1", "agent_id": "opus-mac", "text": "All green."},
                )
                await _wait_until(
                    lambda: any(sid == "s1" and b["state"] == "finished" for _, sid, b in hub.speech_reports)
                )

                nonlocal gate_neon, chunk_count
                gate_neon = True
                chunk_count = 0
                hub.push_event(
                    "speak",
                    {
                        "speech_id": "s2",
                        "call_id": "call-1",
                        "agent_id": "neon-mac",
                        "text": "one two three four",
                    },
                )
                await asyncio.wait_for(second_chunk_entered.wait(), timeout=2.0)
                hub.push_event("stop_speech", {"speech_id": "s2"})
                await _wait_until(
                    lambda: any(sid == "s2" and b["state"] == "interrupted" for _, sid, b in hub.speech_reports)
                )
            finally:
                stop.set()
                await task

        asyncio.run(_run())
        self.assertEqual(tts.calls[0], ("All green.", "voice-opus"))
        self.assertEqual(tts.calls[1], ("one two three four", "voice-neon"))
        s1_states = [b for _, sid, b in hub.speech_reports if sid == "s1"]
        self.assertEqual(s1_states[0], {"state": "started", "played_chars": 0})
        self.assertEqual(s1_states[-1], {"state": "finished", "played_chars": len("All green.")})
        s2_states = [b for _, sid, b in hub.speech_reports if sid == "s2"]
        self.assertEqual(s2_states[0], {"state": "started", "played_chars": 0})
        self.assertEqual(s2_states[-1], {"state": "interrupted", "played_chars": len("one")})

    def test_echo_bleed_neither_transcribes_nor_interrupts_but_barge_in_does(self) -> None:
        hub = _InProcessHub()
        hub.set_snapshot([_make_call_dict("call-1")])
        play_gate = asyncio.Event()
        speaking_now = asyncio.Event()
        frames_q: asyncio.Queue[bytes | None] = asyncio.Queue()

        class BlockingPublisher(_FakeAgentPublisher):
            async def play_chunk(self, chunk: TtsChunk, cancel_event: asyncio.Event) -> int:
                speaking_now.set()
                return await super().play_chunk(chunk, cancel_event)

        class QueueStt:
            def __init__(self) -> None:
                self._outputs = [
                    "Rust dispatcher looks completely healthy",
                    "wait hold on",
                ]
                self._idx = 0

            async def transcribe(
                self, call_id: str, speaker_id: str, speaker_kind: str, audio_frames: AsyncIterator[bytes]
            ) -> AsyncIterator[TranscriptDelta]:
                async for _ in audio_frames:
                    text = self._outputs[min(self._idx, len(self._outputs) - 1)]
                    self._idx += 1
                    yield TranscriptDelta(
                        call_id=call_id,
                        speaker_id=speaker_id,
                        speaker_kind="human",
                        text=text,
                        is_final=True,
                        seq=self._idx,
                    )

        rooms = _FakeRoomFactory(lambda aid: BlockingPublisher(aid, play_gate=play_gate))
        tts = _RecordingTts()

        async def _frame_stream() -> AsyncIterator[bytes]:
            while True:
                item = await frames_q.get()
                if item is None:
                    return
                yield item

        async def _run() -> None:
            runtime = VoiceWorkerRuntime(self._config(), hub, rooms, QueueStt(), tts)  # type: ignore[arg-type]
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(lambda: "call-1" in rooms.rooms)
                rooms.rooms["call-1"].inject_track("user:zane", "zane", _frame_stream())
                hub.push_event(
                    "speak",
                    {
                        "speech_id": "s-echo",
                        "call_id": "call-1",
                        "agent_id": "neon-mac",
                        "text": "The Rust dispatcher looks completely healthy right now.",
                    },
                )
                await asyncio.wait_for(speaking_now.wait(), timeout=2.0)

                frames_q.put_nowait(b"\x01" * 160)
                await asyncio.sleep(0.05)
                self.assertEqual(hub.transcripts, [])
                self.assertFalse(
                    any(sid == "s-echo" and b["state"] == "interrupted" for _, sid, b in hub.speech_reports)
                )

                frames_q.put_nowait(b"\x02" * 160)
                await _wait_until(
                    lambda: any(sid == "s-echo" and b["state"] == "interrupted" for _, sid, b in hub.speech_reports)
                    and len(hub.transcripts) == 1
                )
                frames_q.put_nowait(None)
            finally:
                stop.set()
                await task

        asyncio.run(_run())
        self.assertEqual(hub.transcripts[0][1]["text"], "wait hold on")
        s_echo_final = [b for _, sid, b in hub.speech_reports if sid == "s-echo"][-1]
        self.assertEqual(s_echo_final, {"state": "interrupted", "played_chars": 0})

    def test_backchannel_and_short_partial_do_not_interrupt_but_command_and_sustained_speech_do(self) -> None:
        hub = _InProcessHub()
        hub.set_snapshot([_make_call_dict("call-1")])
        play_gate = asyncio.Event()
        speaking_now = asyncio.Event()
        frames_q: asyncio.Queue[bytes | None] = asyncio.Queue()

        class BlockingPublisher(_FakeAgentPublisher):
            async def play_chunk(self, chunk: TtsChunk, cancel_event: asyncio.Event) -> int:
                speaking_now.set()
                return await super().play_chunk(chunk, cancel_event)

        scripted = [
            TranscriptDelta("call-1", "user:zane", "human", "cleanly", False, 1),
            TranscriptDelta("call-1", "user:zane", "human", "yeah okay", True, 2),
            TranscriptDelta("call-1", "user:zane", "human", "check branch", False, 3),
            TranscriptDelta("call-1", "user:zane", "human", "actually check the cargo", False, 4),
        ]

        class ScriptedStt:
            def __init__(self) -> None:
                self._idx = 0

            async def transcribe(
                self, call_id: str, speaker_id: str, speaker_kind: str, audio_frames: AsyncIterator[bytes]
            ) -> AsyncIterator[TranscriptDelta]:
                del call_id, speaker_id, speaker_kind
                async for _ in audio_frames:
                    if self._idx < len(scripted):
                        delta = scripted[self._idx]
                        self._idx += 1
                        yield delta

        rooms = _FakeRoomFactory(lambda aid: BlockingPublisher(aid, play_gate=play_gate))
        tts = _RecordingTts()

        async def _frame_stream() -> AsyncIterator[bytes]:
            while True:
                item = await frames_q.get()
                if item is None:
                    return
                yield item

        async def _run() -> None:
            runtime = VoiceWorkerRuntime(self._config(), hub, rooms, ScriptedStt(), tts)  # type: ignore[arg-type]
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(lambda: "call-1" in rooms.rooms)
                rooms.rooms["call-1"].inject_track("user:zane", "zane", _frame_stream())
                hub.push_event(
                    "speak",
                    {
                        "speech_id": "s-gate",
                        "call_id": "call-1",
                        "agent_id": "neon-mac",
                        "text": "I am explaining the full dispatcher flow right now.",
                    },
                )
                await asyncio.wait_for(speaking_now.wait(), timeout=2.0)

                # 1-word partial, backchannel final, and 2-word partial must NOT interrupt.
                for idx in range(3):
                    frames_q.put_nowait(bytes([idx + 1]) * 160)
                    await asyncio.sleep(0.03)
                await _wait_until(lambda: len(hub.transcripts) == 3)
                self.assertFalse(
                    any(sid == "s-gate" and b["state"] == "interrupted" for _, sid, b in hub.speech_reports)
                )

                # 4-word sustained partial interrupts immediately.
                frames_q.put_nowait(b"\x04" * 160)
                await _wait_until(
                    lambda: any(sid == "s-gate" and b["state"] == "interrupted" for _, sid, b in hub.speech_reports)
                )
                frames_q.put_nowait(None)
            finally:
                stop.set()
                await task

        asyncio.run(_run())

    def test_late_post_speech_echo_after_untimed_interrupt_is_suppressed(self) -> None:
        hub = _InProcessHub()
        hub.set_snapshot([_make_call_dict("call-1")])
        now = [1000.0]
        frames_q: asyncio.Queue[bytes | None] = asyncio.Queue()

        class UntimedTts:
            async def synthesize_stream(
                self, text: str, voice_id: str, cancel_event: asyncio.Event
            ) -> AsyncIterator[TtsChunk]:
                del text, voice_id
                # 1s of untimed audio: PlaybackCutoffTracker estimates conservatively (~10 chars).
                if not cancel_event.is_set():
                    yield TtsChunk(pcm_samples=24_000, sample_rate_hz=24_000, timings=())

        class TailEchoStt:
            def __init__(self) -> None:
                self._deltas = [
                    TranscriptDelta(
                        call_id="call-1",
                        speaker_id="user:zane",
                        speaker_kind="human",
                        text="dispatcher restarted cleanly after",
                        is_final=True,
                        seq=1,
                        onset_ms=1000.0,  # began while agent was speaking
                    ),
                    TranscriptDelta(
                        call_id="call-1",
                        speaker_id="user:zane",
                        speaker_kind="human",
                        text="restarted cleanly",
                        is_final=True,
                        seq=2,
                        onset_ms=1700.0,  # human reply began >600ms after interrupt
                    ),
                ]

            async def transcribe(
                self, call_id: str, speaker_id: str, speaker_kind: str, audio_frames: AsyncIterator[bytes]
            ) -> AsyncIterator[TranscriptDelta]:
                del call_id, speaker_id, speaker_kind
                async for _ in audio_frames:
                    if self._deltas:
                        yield self._deltas.pop(0)

        class InterruptOnChunkPub(_FakeAgentPublisher):
            async def play_chunk(self, chunk: TtsChunk, cancel_event: asyncio.Event) -> int:
                cancel_event.set()
                return chunk.pcm_samples // 2

        rooms = _FakeRoomFactory(lambda aid: InterruptOnChunkPub(aid))

        async def _frame_stream() -> AsyncIterator[bytes]:
            while True:
                item = await frames_q.get()
                if item is None:
                    return
                yield item

        async def _run() -> None:
            runtime = VoiceWorkerRuntime(
                self._config(),
                hub,
                rooms,
                TailEchoStt(),  # type: ignore[arg-type]
                UntimedTts(),  # type: ignore[arg-type]
                clock_ms=lambda: now[0],
            )
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(lambda: "call-1" in rooms.rooms)
                rooms.rooms["call-1"].inject_track("user:zane", "zane", _frame_stream())
                hub.push_event(
                    "speak",
                    {
                        "speech_id": "s-untimed",
                        "call_id": "call-1",
                        "agent_id": "neon-mac",
                        "text": "The dispatcher restarted cleanly after the update finished.",
                    },
                )
                await _wait_until(
                    lambda: any(sid == "s-untimed" and b["state"] == "interrupted" for _, sid, b in hub.speech_reports)
                )
                # Simulate 1.5s latency (beyond old 600ms tail window): echo that started during
                # speech is suppressed, while an answer that began after speech ended is kept.
                now[0] = 2500.0
                frames_q.put_nowait(b"\x01" * 160)
                await asyncio.sleep(0.06)
                self.assertEqual(hub.transcripts, [])
                frames_q.put_nowait(b"\x02" * 160)
                await _wait_until(lambda: len(hub.transcripts) == 1)
                self.assertEqual(hub.transcripts[0][1]["text"], "restarted cleanly")
                frames_q.put_nowait(None)
            finally:
                stop.set()
                await task

        asyncio.run(_run())

    def test_vendor_outage_reports_down_then_recovers_to_ok(self) -> None:
        hub = _InProcessHub()
        hub.set_snapshot([_make_call_dict("call-1")])
        rooms = _FakeRoomFactory()
        tts = _RecordingTts(fail_once=True)

        class FlakyStt:
            def __init__(self) -> None:
                self.attempts = 0

            async def transcribe(
                self, call_id: str, speaker_id: str, speaker_kind: str, audio_frames: AsyncIterator[bytes]
            ) -> AsyncIterator[TranscriptDelta]:
                self.attempts += 1
                if self.attempts == 1:
                    raise RuntimeError("simulated STT outage")
                async for _ in audio_frames:
                    yield TranscriptDelta(
                        call_id=call_id,
                        speaker_id=speaker_id,
                        speaker_kind="human",
                        text="recovered caption",
                        is_final=True,
                        seq=1,
                    )

        async def _run() -> None:
            runtime = VoiceWorkerRuntime(self._config(), hub, rooms, FlakyStt(), tts)  # type: ignore[arg-type]
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(lambda: "call-1" in rooms.rooms)

                async def _frames() -> AsyncIterator[bytes]:
                    await asyncio.sleep(0.05)
                    yield b"\x00" * 160
                    await asyncio.sleep(0.05)

                rooms.rooms["call-1"].inject_track("user:zane", "zane", _frames())
                await _wait_until(
                    lambda: any(s == {"stt": "down", "tts": "ok"} for _, s in hub.status_reports)
                )
                await _wait_until(
                    lambda: any(p["text"] == "recovered caption" for _, p in hub.transcripts)
                    and hub.status_reports[-1] == ("call-1", {"stt": "ok", "tts": "ok"})
                )

                hub.push_event(
                    "speak",
                    {"speech_id": "t1", "call_id": "call-1", "agent_id": "opus-mac", "text": "Hello."},
                )
                await _wait_until(
                    lambda: any(sid == "t1" and b["state"] == "failed" for _, sid, b in hub.speech_reports)
                )
                self.assertIn(("call-1", {"stt": "ok", "tts": "down"}), hub.status_reports)
                hub.push_event(
                    "speak",
                    {"speech_id": "t2", "call_id": "call-1", "agent_id": "opus-mac", "text": "Back."},
                )
                await _wait_until(
                    lambda: any(sid == "t2" and b["state"] == "finished" for _, sid, b in hub.speech_reports)
                )
                self.assertEqual(hub.status_reports[-1], ("call-1", {"stt": "ok", "tts": "ok"}))
            finally:
                stop.set()
                await task

        asyncio.run(_run())

    def test_reconnect_replaces_state_from_new_snapshot_and_handles_missing_1c_routes(self) -> None:
        hub = _InProcessHub()
        hub.set_snapshot([_make_call_dict("call-old")])
        hub.status_code_override["status"] = 404
        rooms = _FakeRoomFactory()

        async def _run() -> None:
            runtime = VoiceWorkerRuntime(
                self._config(), hub, rooms, FakeSttProvider(), FakeTtsProvider()  # type: ignore[arg-type]
            )
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(lambda: "call-old" in runtime.active_call_ids)
                hub.set_snapshot([_make_call_dict("call-new")])
                hub.drop_stream()
                await _wait_until(lambda: hub.sse_connections >= 2)
                await _wait_until(lambda: runtime.active_call_ids == frozenset({"call-new"}))
                self.assertTrue(rooms.rooms["call-old"].closed)
                self.assertGreaterEqual(runtime.reconnect_attempts, 1)

                hub.push_event(
                    "call_updated",
                    {"call": _make_call_dict("call-new", ended_at="2026-12-30T06:09:00Z")},
                )
                await _wait_until(lambda: not runtime.active_call_ids)
                # The session is dropped before its room has finished closing.
                await _wait_until(lambda: rooms.rooms["call-new"].closed)
            finally:
                stop.set()
                await task

        asyncio.run(_run())

    def test_stop_speech_before_speak_never_plays_audio(self) -> None:
        hub = _InProcessHub()
        hub.set_snapshot([_make_call_dict("call-1")])
        rooms = _FakeRoomFactory()
        tts = _RecordingTts()

        async def _run() -> None:
            runtime = VoiceWorkerRuntime(self._config(), hub, rooms, FakeSttProvider(), tts)  # type: ignore[arg-type]
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(lambda: "call-1" in rooms.rooms)
                hub.push_event("stop_speech", {"speech_id": "early-1"})
                hub.push_event(
                    "speak",
                    {"speech_id": "early-1", "call_id": "call-1", "agent_id": "neon-mac", "text": "Never."},
                )
                await _wait_until(
                    lambda: any(
                        sid == "early-1" and b == {"state": "interrupted", "played_chars": 0}
                        for _, sid, b in hub.speech_reports
                    )
                )
            finally:
                stop.set()
                await task

        asyncio.run(_run())
        self.assertEqual(tts.calls, [])

    def test_failed_room_join_reports_down_and_recovers_on_retry(self) -> None:
        hub = _InProcessHub()
        hub.set_snapshot([_make_call_dict("call-1")])

        class FlakyFactory(_FakeRoomFactory):
            def __init__(self) -> None:
                super().__init__()
                self.tries = 0

            async def open_call_room(self, call: HubCall, worker_ticket: HubTicket) -> _FakeCallRoom:
                self.tries += 1
                if self.tries == 1:
                    raise RuntimeError("livekit restarting")
                return await super().open_call_room(call, worker_ticket)

        rooms = FlakyFactory()

        async def _run() -> None:
            runtime = VoiceWorkerRuntime(self._config(), hub, rooms, FakeSttProvider(), FakeTtsProvider())  # type: ignore[arg-type]
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(
                    lambda: rooms.tries >= 2 and hub.status_reports[-1] == ("call-1", {"stt": "ok", "tts": "ok"})
                )
            finally:
                stop.set()
                await task

        asyncio.run(_run())
        self.assertEqual(hub.status_reports[0], ("call-1", {"stt": "down", "tts": "down"}))
        self.assertEqual(hub.status_reports[-1], ("call-1", {"stt": "ok", "tts": "ok"}))

    def test_agent_publisher_reused_past_connect_token_expiry(self) -> None:
        hub = _InProcessHub()
        hub.set_snapshot([_make_call_dict("call-1", agents=("neon-mac",))])

        class ExpiringTokenHub(_InProcessHub):
            async def fetch_token(self, call_id: str, identity: str) -> HubTicket:
                self.token_requests.append((call_id, identity))
                return HubTicket(
                    url="wss://fake-livekit.local:7880",
                    identity=identity,
                    token=f"tok-{call_id}-{identity}",
                    expires_at="2020-01-01T00:00:00Z",
                )

        exp_hub = ExpiringTokenHub()
        exp_hub.set_snapshot([_make_call_dict("call-1", agents=("neon-mac",))])
        rooms = _FakeRoomFactory()

        async def _run() -> None:
            runtime = VoiceWorkerRuntime(self._config(), exp_hub, rooms, FakeSttProvider(), _RecordingTts())  # type: ignore[arg-type]
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(lambda: "neon-mac" in rooms.rooms.get("call-1", _FakeCallRoom(lambda a: _FakeAgentPublisher(a))).publishers)
                exp_hub.push_event(
                    "speak",
                    {"speech_id": "reuse-1", "call_id": "call-1", "agent_id": "neon-mac", "text": "Hi."},
                )
                await _wait_until(
                    lambda: any(sid == "reuse-1" and b["state"] == "finished" for _, sid, b in exp_hub.speech_reports)
                )
            finally:
                stop.set()
                await task

        asyncio.run(_run())
        self.assertEqual(exp_hub.token_requests.count(("call-1", "agent:neon-mac")), 1)

    def test_reconnect_cancels_pending_human_left_grace_report(self) -> None:
        hub = _InProcessHub()
        hub.set_snapshot([_make_call_dict("call-1", humans=("zane",))])
        rooms = _FakeRoomFactory()

        async def _run() -> None:
            runtime = VoiceWorkerRuntime(
                self._config(participant_left_grace_secs=0.15),
                hub,
                rooms,
                FakeSttProvider(),
                FakeTtsProvider(),
            )  # type: ignore[arg-type]
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(lambda: "call-1" in rooms.rooms)
                room = rooms.rooms["call-1"]
                room.inject_human_left("zane")
                await asyncio.sleep(0.03)

                async def _frames() -> AsyncIterator[bytes]:
                    yield b"\x00" * 160

                room.inject_track("user:zane", "zane", _frames())
                await asyncio.sleep(0.2)
            finally:
                stop.set()
                await task

        asyncio.run(_run())
        self.assertEqual(hub.left_reports, [])

    def test_tts_stall_timeout_reports_down_and_failed(self) -> None:
        hub = _InProcessHub()
        hub.set_snapshot([_make_call_dict("call-1")])
        rooms = _FakeRoomFactory()

        class StallingTts:
            async def synthesize_stream(self, text: str, voice_id: str, cancel_event: asyncio.Event):
                del text, voice_id, cancel_event
                yield TtsChunk(pcm_samples=2400, sample_rate_hz=24_000, timings=(WordTiming("hi", 0.0, 100.0),))
                await asyncio.Event().wait()

        async def _run() -> None:
            runtime = VoiceWorkerRuntime(
                self._config(tts_chunk_timeout_secs=0.1),
                hub,
                rooms,
                FakeSttProvider(),
                StallingTts(),
            )  # type: ignore[arg-type]
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(lambda: "call-1" in rooms.rooms)
                hub.push_event(
                    "speak",
                    {"speech_id": "stall-1", "call_id": "call-1", "agent_id": "neon-mac", "text": "hi there"},
                )
                await _wait_until(
                    lambda: any(sid == "stall-1" and b["state"] == "failed" for _, sid, b in hub.speech_reports)
                )
            finally:
                stop.set()
                await task

        asyncio.run(_run())
        self.assertIn(("call-1", {"stt": "ok", "tts": "down"}), hub.status_reports)

    def test_single_conn_owner_handles_update_during_retry_drop_during_sync_and_reconcile(self) -> None:
        class ManagedServer:
            def __init__(self, *, fail_first: int = 0, join_secs: float = 0.0, agent_secs: float = 0.0) -> None:
                self.fail_first = fail_first
                self.join_secs = join_secs
                self.agent_secs = agent_secs
                self.opens = 0
                self.current: ManagedRoom | None = None
                self.rooms: list[ManagedRoom] = []
                self.present_remote: set[str] = {"user:zane", "user:kim"}

            async def open_call_room(self, call: HubCall, worker_ticket: HubTicket) -> ManagedRoom:
                del call, worker_ticket
                self.opens += 1
                room = ManagedRoom(self, fail=self.opens <= self.fail_first)
                self.rooms.append(room)
                return room

        class ManagedRoom:
            def __init__(self, server: ManagedServer, *, fail: bool) -> None:
                self.server = server
                self.fail = fail
                self.closed = False
                self.live = False
                self.agents: list[_FakeAgentPublisher] = []
                self.on_left: Callable[[str], None] | None = None
                self.on_disconnected: Callable[[], None] | None = None

            async def start(
                self,
                on_human_track: Callable[[HumanAudioTrack], None],
                on_human_left: Callable[[str], None],
                on_disconnected: Callable[[], None] | None = None,
            ) -> None:
                del on_human_track
                self.on_left = on_human_left
                self.on_disconnected = on_disconnected
                if self.server.join_secs:
                    await asyncio.sleep(self.server.join_secs)
                if self.fail:
                    raise RuntimeError("livekit restarting")
                prev = self.server.current
                self.server.current = self
                self.live = True
                if prev is not None and prev.live:
                    prev.drop()

            def drop(self) -> None:
                self.live = False
                if self.server.current is self:
                    self.server.current = None
                if self.on_disconnected and not self.closed:
                    self.on_disconnected()

            def has_remote_identity(self, identity: str) -> bool:
                return identity in self.server.present_remote

            async def connect_agent(self, agent_id: str, ticket: HubTicket) -> _FakeAgentPublisher:
                del ticket
                if self.server.agent_secs:
                    await asyncio.sleep(self.server.agent_secs)
                pub = _FakeAgentPublisher(agent_id)
                self.agents.append(pub)
                return pub

            async def disconnect_agent(self, agent_id: str) -> None:
                del agent_id

            async def close(self) -> None:
                self.closed = True
                self.live = False
                for pub in self.agents:
                    await pub.close()

        # Case 1: call_updated during retry opens only once; drop during agent sync closes old room & rejoins.
        server = ManagedServer(fail_first=1, join_secs=0.05, agent_secs=0.1)
        hub = _InProcessHub()
        hub.set_snapshot([_make_call_dict("call-1", humans=("zane", "kim"))])

        async def _run() -> None:
            runtime = VoiceWorkerRuntime(
                self._config(participant_left_grace_secs=0.05, reconcile_grace_secs=0.05),
                hub,
                server,  # type: ignore[arg-type]
                FakeSttProvider(),
                FakeTtsProvider(),
            )
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(lambda: server.opens == 2)
                hub.push_event("call_updated", {"call": _make_call_dict("call-1", humans=("zane", "kim"))})
                await _wait_until(lambda: server.current is not None and len(server.current.agents) == 2)
                self.assertEqual(server.opens, 2)

                old_room = server.current
                assert old_room is not None
                # Human kim left while worker drops & rejoins; zane is still present.
                server.present_remote = {"user:zane"}
                assert old_room.on_left is not None
                old_room.on_left("zane")
                old_room.drop()
                await _wait_until(lambda: server.opens == 3 and server.current is not None)
                self.assertTrue(old_room.closed)
                self.assertTrue(all(pub.closed for pub in old_room.agents))
                # Post-rejoin reconcile reports only absent kim, never zane.
                await _wait_until(lambda: ("call-1", "kim") in hub.left_reports)
                self.assertNotIn(("call-1", "zane"), hub.left_reports)
            finally:
                stop.set()
                await task

        asyncio.run(_run())

    def test_failed_tts_clears_queued_audio_immediately(self) -> None:
        sources: list[Any] = []

        class FakeSource:
            def __init__(self, rate: int, channels: int) -> None:
                del channels
                self.rate = rate
                self.queued = 0
                sources.append(self)

            @property
            def queued_duration(self) -> float:
                return self.queued / self.rate

            async def capture_frame(self, frame: Any) -> None:
                self.queued += frame.samples_per_channel

            def clear_queue(self) -> None:
                self.queued = 0

        class FakeLocal:
            identity = "worker"

            async def publish_track(self, track: Any, options: Any) -> None:
                del track, options

        class FakeRoom:
            def __init__(self) -> None:
                self.local_participant = FakeLocal()

            def on(self, name: str):
                del name
                return lambda fn: fn

            async def connect(self, url: str, token: str) -> None:
                del url, token

            async def disconnect(self) -> None:
                pass

        class FakeRtc:
            Room = FakeRoom
            AudioSource = FakeSource

            @staticmethod
            def AudioFrame(**kw: Any) -> Any:  # noqa: N802
                import types

                return types.SimpleNamespace(**kw)

            class LocalAudioTrack:
                @staticmethod
                def create_audio_track(name: str, source: Any) -> object:
                    del name, source
                    return object()

            @staticmethod
            def TrackPublishOptions(**kw: Any) -> object:  # noqa: N802
                del kw
                return object()

            class TrackSource:
                SOURCE_MICROPHONE = 1

        class StallAfterTwo:
            async def synthesize_stream(self, text: str, voice_id: str, cancel_event: asyncio.Event):
                del voice_id, cancel_event
                for i, word in enumerate(text.split()):
                    if i >= 2:
                        await asyncio.Event().wait()
                    yield TtsChunk(pcm_samples=2400, sample_rate_hz=24_000, timings=(WordTiming(word, i * 100.0, (i + 1) * 100.0),))

        hub = _InProcessHub()
        hub.set_snapshot([_make_call_dict("call-1")])
        rooms = LiveKitCallRoomFactory(FakeRtc)

        async def _run() -> None:
            runtime = VoiceWorkerRuntime(
                self._config(tts_chunk_timeout_secs=0.1), hub, rooms, FakeSttProvider(), StallAfterTwo()
            )  # type: ignore[arg-type]
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(lambda: bool(hub.status_reports))
                hub.push_event(
                    "speak",
                    {"speech_id": "fail-buf", "call_id": "call-1", "agent_id": "neon-mac", "text": "one two three four"},
                )
                await _wait_until(
                    lambda: any(sid == "fail-buf" and b["state"] == "failed" for _, sid, b in hub.speech_reports)
                )
            finally:
                stop.set()
                await task

        asyncio.run(_run())
        self.assertEqual(sources[0].queued, 0)

    def test_reconcile_skips_recently_joined_human_and_speak_serializes_agent_join(self) -> None:
        from datetime import datetime, timezone

        now_iso = datetime.now(timezone.utc).isoformat().replace("+00:00", "Z")

        class SlowServer:
            def __init__(self, *, join_secs: float = 0.0, agent_secs: float = 0.0) -> None:
                self.join_secs = join_secs
                self.agent_secs = agent_secs
                self.opens = 0
                self.rooms: list[SlowRoom] = []
                self.agent_connects = 0

            async def open_call_room(self, call: HubCall, worker_ticket: HubTicket) -> SlowRoom:
                del call, worker_ticket
                self.opens += 1
                room = SlowRoom(self)
                self.rooms.append(room)
                return room

        class SlowRoom:
            def __init__(self, server: SlowServer) -> None:
                self.server = server
                self.closed = False

            async def start(
                self,
                on_human_track: Callable[[HumanAudioTrack], None],
                on_human_left: Callable[[str], None],
                on_disconnected: Callable[[], None] | None = None,
            ) -> None:
                del on_human_track, on_human_left, on_disconnected
                if self.server.join_secs:
                    await asyncio.sleep(self.server.join_secs)

            def has_remote_identity(self, identity: str) -> bool:
                del identity
                return False

            async def connect_agent(self, agent_id: str, ticket: HubTicket) -> _FakeAgentPublisher:
                del ticket
                self.server.agent_connects += 1
                if self.server.agent_secs:
                    await asyncio.sleep(self.server.agent_secs)
                return _FakeAgentPublisher(agent_id)

            async def disconnect_agent(self, agent_id: str) -> None:
                del agent_id

            async def close(self) -> None:
                self.closed = True

        fresh = _make_call_dict("call-1", humans=("zane",), agents=("neon-mac",))
        fresh["started_at"] = now_iso
        for p in fresh["participants"]:
            p["joined_at"] = now_iso

        # Case 1: recently joined human not evicted; speak during join waits & connects agent once.
        server = SlowServer(join_secs=0.08, agent_secs=0.1)
        hub = _InProcessHub()
        hub.set_snapshot([fresh])

        async def _run() -> None:
            runtime = VoiceWorkerRuntime(
                self._config(reconcile_grace_secs=1.0),
                hub,
                server,  # type: ignore[arg-type]
                FakeSttProvider(),
                _RecordingTts(),
            )
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(lambda: server.opens == 1)
                hub.push_event(
                    "speak",
                    {"speech_id": "sp-join", "call_id": "call-1", "agent_id": "neon-mac", "text": "Hi."},
                )
                await _wait_until(
                    lambda: any(sid == "sp-join" and b["state"] == "finished" for _, sid, b in hub.speech_reports)
                )
                await asyncio.sleep(0.1)
                self.assertEqual(server.agent_connects, 1)
                self.assertEqual(hub.left_reports, [])
            finally:
                stop.set()
                await task

        asyncio.run(_run())

        # Case 2: call ending mid-join closes the half-open room.
        end_server = SlowServer(join_secs=0.15)
        end_hub = _InProcessHub()
        end_hub.set_snapshot([fresh])

        async def _run_cancel() -> None:
            runtime = VoiceWorkerRuntime(
                self._config(),
                end_hub,
                end_server,  # type: ignore[arg-type]
                FakeSttProvider(),
                FakeTtsProvider(),
            )
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(lambda: end_server.opens == 1)
                await asyncio.sleep(0.03)
                ended = dict(fresh, ended_at=now_iso)
                end_hub.push_event("call_updated", {"call": ended})
                await _wait_until(lambda: not runtime.active_call_ids and end_server.rooms[0].closed)
                self.assertTrue(end_server.rooms[0].closed)
            finally:
                stop.set()
                await task

        asyncio.run(_run_cancel())

    def test_livekit_buffered_playout_waits_and_reports_only_played_on_stop(self) -> None:
        sources: list[Any] = []

        class FakeSource:
            def __init__(self, rate: int, channels: int) -> None:
                del channels
                self.rate = rate
                self.queued = 0
                self.cleared = 0
                sources.append(self)

            @property
            def queued_duration(self) -> float:
                return self.queued / self.rate

            async def capture_frame(self, frame: Any) -> None:
                self.queued += frame.samples_per_channel

            def clear_queue(self) -> None:
                self.cleared += self.queued
                self.queued = 0

        class FakeLocal:
            identity = "worker"

            async def publish_track(self, track: Any, options: Any) -> None:
                del track, options

        class FakeRoom:
            def __init__(self) -> None:
                self.local_participant = FakeLocal()

            def on(self, name: str):
                del name
                return lambda fn: fn

            async def connect(self, url: str, token: str) -> None:
                del url, token

            async def disconnect(self) -> None:
                pass

        class FakeRtc:
            Room = FakeRoom
            AudioSource = FakeSource

            @staticmethod
            def AudioFrame(**kw: Any) -> Any:  # noqa: N802
                import types

                return types.SimpleNamespace(**kw)

            class LocalAudioTrack:
                @staticmethod
                def create_audio_track(name: str, source: Any) -> object:
                    del name, source
                    return object()

            @staticmethod
            def TrackPublishOptions(**kw: Any) -> object:  # noqa: N802
                del kw
                return object()

            class TrackSource:
                SOURCE_MICROPHONE = 1

        class FastTts:
            async def synthesize_stream(self, text: str, voice_id: str, cancel_event: asyncio.Event):
                del voice_id, cancel_event
                at = 0.0
                for word in text.split():
                    yield TtsChunk(pcm_samples=2400, sample_rate_hz=24_000, timings=(WordTiming(word, at, at + 100.0),))
                    at += 100.0

        hub = _InProcessHub()
        hub.set_snapshot([_make_call_dict("call-1")])
        rooms = LiveKitCallRoomFactory(FakeRtc)

        async def _run() -> None:
            runtime = VoiceWorkerRuntime(self._config(), hub, rooms, FakeSttProvider(), FastTts())  # type: ignore[arg-type]
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(lambda: bool(hub.status_reports))
                hub.push_event(
                    "speak",
                    {"speech_id": "buf-1", "call_id": "call-1", "agent_id": "neon-mac", "text": "one two three four"},
                )
                await _wait_until(lambda: bool(sources) and sources[0].queued == 4 * 2400)
                await asyncio.sleep(0.05)
                # Still queued: must NOT have emitted finished yet.
                self.assertEqual([b["state"] for _, sid, b in hub.speech_reports if sid == "buf-1"], ["started"])
                hub.push_event("stop_speech", {"speech_id": "buf-1"})
                await _wait_until(
                    lambda: any(sid == "buf-1" and b["state"] == "interrupted" for _, sid, b in hub.speech_reports)
                )
                self.assertEqual(sources[0].queued, 0)
            finally:
                stop.set()
                await task

        asyncio.run(_run())
        self.assertEqual(
            [b for _, sid, b in hub.speech_reports if sid == "buf-1"][-1],
            {"state": "interrupted", "played_chars": 0},
        )

    def test_cutoff_uses_vendor_48khz_sample_rate(self) -> None:
        played: list[TtsChunk] = []

        class Pub(_FakeAgentPublisher):
            async def play_chunk(self, chunk: TtsChunk, cancel_event: asyncio.Event) -> int:
                if len(played) == 2:
                    await cancel_event.wait()
                    return 0
                played.append(chunk)
                return chunk.pcm_samples

        class Tts48k:
            async def synthesize_stream(self, text: str, voice_id: str, cancel_event: asyncio.Event):
                del voice_id, cancel_event
                at = 0.0
                for word in text.split():
                    yield TtsChunk(pcm_samples=4800, sample_rate_hz=48_000, timings=(WordTiming(word, at, at + 100.0),))
                    at += 100.0

        line = "The dispatcher restarted cleanly"
        hub = _InProcessHub()
        hub.set_snapshot([_make_call_dict("call-1")])
        rooms = _FakeRoomFactory(Pub)

        async def _run() -> None:
            runtime = VoiceWorkerRuntime(self._config(), hub, rooms, FakeSttProvider(), Tts48k())  # type: ignore[arg-type]
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(lambda: "call-1" in rooms.rooms)
                hub.push_event("speak", {"speech_id": "r48", "call_id": "call-1", "agent_id": "neon-mac", "text": line})
                await _wait_until(lambda: len(played) == 2)
                hub.push_event("stop_speech", {"speech_id": "r48"})
                await _wait_until(
                    lambda: any(sid == "r48" and b["state"] == "interrupted" for _, sid, b in hub.speech_reports)
                )
            finally:
                stop.set()
                await task

        asyncio.run(_run())
        chars = [b["played_chars"] for _, sid, b in hub.speech_reports if sid == "r48"][-1]
        self.assertEqual(line[:chars], "The dispatcher")

    def test_transcript_409_closes_room_without_self_cancel(self) -> None:
        hub = _InProcessHub()
        hub.set_snapshot([_make_call_dict("call-1")])
        hub.status_code_override["transcript"] = 409
        rooms = _FakeRoomFactory()

        async def _run() -> None:
            runtime = VoiceWorkerRuntime(self._config(), hub, rooms, FakeSttProvider(), FakeTtsProvider())  # type: ignore[arg-type]
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(lambda: "call-1" in rooms.rooms)
                room = rooms.rooms["call-1"]

                async def _frame() -> AsyncIterator[bytes]:
                    yield b"\x00" * 320
                    await asyncio.sleep(5)

                room.inject_track("user:zane", "zane", _frame())
                await _wait_until(lambda: not runtime.active_call_ids and room.closed)
                self.assertTrue(room.closed)
            finally:
                stop.set()
                await task

        asyncio.run(_run())

    def test_stop_speech_unblocks_stalled_tts_immediately(self) -> None:
        hub = _InProcessHub()
        hub.set_snapshot([_make_call_dict("call-1")])
        rooms = _FakeRoomFactory()

        class StallingAfterTwo:
            async def synthesize_stream(self, text: str, voice_id: str, cancel_event: asyncio.Event):
                del voice_id, cancel_event
                at = 0.0
                for i, word in enumerate(text.split()):
                    if i >= 2:
                        await asyncio.Event().wait()
                    yield TtsChunk(pcm_samples=2400, sample_rate_hz=24_000, timings=(WordTiming(word, at, at + 100.0),))
                    at += 100.0

        line = "The dispatcher restarted cleanly"

        async def _run() -> None:
            runtime = VoiceWorkerRuntime(
                self._config(tts_chunk_timeout_secs=30.0), hub, rooms, FakeSttProvider(), StallingAfterTwo()
            )  # type: ignore[arg-type]
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(lambda: "call-1" in rooms.rooms)
                hub.push_event("speak", {"speech_id": "st-1", "call_id": "call-1", "agent_id": "neon-mac", "text": line})
                await asyncio.sleep(0.05)
                hub.push_event("stop_speech", {"speech_id": "st-1"})
                await _wait_until(
                    lambda: any(sid == "st-1" and b["state"] == "interrupted" for _, sid, b in hub.speech_reports),
                    timeout=1.0,
                )
            finally:
                stop.set()
                await task

        asyncio.run(_run())
        chars = [b["played_chars"] for _, sid, b in hub.speech_reports if sid == "st-1"][-1]
        self.assertEqual(line[:chars], "The dispatcher")

    def test_usage_reports_stt_and_tts_without_double_counting_or_cross_call_leak(self) -> None:
        hub = _InProcessHub()
        hub.set_snapshot(
            [
                _make_call_dict("call-a", humans=("zane",), agents=("neon-mac",)),
                _make_call_dict("call-b", humans=("kim",), agents=("opus-mac",)),
            ]
        )
        rooms = _FakeRoomFactory()
        stt = FakeSttProvider(["Checking the usage report."])
        tts = FakeTtsProvider(ms_per_word=50.0)

        async def _run() -> None:
            runtime = VoiceWorkerRuntime(self._config(), hub, rooms, stt, tts)  # type: ignore[arg-type]
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(lambda: {"call-a", "call-b"} <= set(rooms.rooms))
                room_a = rooms.rooms["call-a"]
                room_b = rooms.rooms["call-b"]

                async def _ignored() -> AsyncIterator[bytes]:
                    yield b"\x00" * 640

                async def _split_frames() -> AsyncIterator[bytes]:
                    # Odd-byte split frames totaling 1000 bytes = 500 samples @ 16 kHz = 0.03125 s.
                    yield b"\x00" * 321
                    yield b"\x00" * 679

                async def _frames_b() -> AsyncIterator[bytes]:
                    # 640 bytes = 320 samples @ 16 kHz = 0.02 s.
                    yield b"\x00" * 640

                room_a.inject_track("agent:neon-mac", "neon-mac", _ignored())
                room_a.inject_track("worker", "worker", _ignored())
                room_a.inject_track("user:zane", "zane", _split_frames())
                room_b.inject_track("user:kim", "kim", _frames_b())

                hub.push_event(
                    "speak",
                    {"speech_id": "sa", "call_id": "call-a", "agent_id": "neon-mac", "text": "alpha beta gamma"},
                )
                hub.push_event(
                    "speak",
                    {"speech_id": "sb", "call_id": "call-b", "agent_id": "opus-mac", "text": "one two"},
                )

                await _wait_until(
                    lambda: (
                        sum(1 for c, u in hub.usage_reports if c == "call-a" and u["kind"] == "stt") >= 1
                        and sum(1 for c, u in hub.usage_reports if c == "call-b" and u["kind"] == "stt") >= 1
                        and sum(1 for c, u in hub.usage_reports if c == "call-a" and u["kind"] == "tts") >= 1
                        and sum(1 for c, u in hub.usage_reports if c == "call-b" and u["kind"] == "tts") >= 1
                    )
                )
            finally:
                stop.set()
                await task

        asyncio.run(_run())
        stt_a = sum(u["audio_seconds"] for c, u in hub.usage_reports if c == "call-a" and u["kind"] == "stt")
        stt_b = sum(u["audio_seconds"] for c, u in hub.usage_reports if c == "call-b" and u["kind"] == "stt")
        tts_a = sum(u["characters"] for c, u in hub.usage_reports if c == "call-a" and u["kind"] == "tts")
        tts_b = sum(u["characters"] for c, u in hub.usage_reports if c == "call-b" and u["kind"] == "tts")
        self.assertAlmostEqual(stt_a, 500 / 16_000, places=6)
        self.assertAlmostEqual(stt_b, 320 / 16_000, places=6)
        self.assertEqual(tts_a, len("alpha beta gamma"))
        self.assertEqual(tts_b, len("one two"))
        self.assertTrue(all(u["cost_usd"] == 0.0 for _, u in hub.usage_reports))

    def test_usage_reports_interrupted_failed_fallback_and_late_after_call_end(self) -> None:
        hub = _InProcessHub()
        hub.set_snapshot([_make_call_dict("call-1")])
        play_gate = asyncio.Event()
        second_entered = asyncio.Event()
        gate_active = False
        played_count = 0

        class GatedPub(_FakeAgentPublisher):
            async def play_chunk(self, chunk: TtsChunk, cancel_event: asyncio.Event) -> int:
                nonlocal played_count
                if not gate_active:
                    return chunk.pcm_samples
                played_count += 1
                if played_count == 1:
                    return chunk.pcm_samples
                second_entered.set()
                return await super().play_chunk(chunk, cancel_event)

        rooms = _FakeRoomFactory(lambda aid: GatedPub(aid, play_gate=play_gate))
        tts = FakeTtsProvider(ms_per_word=50.0)
        now = [0.0]

        async def _run() -> None:
            runtime = VoiceWorkerRuntime(
                self._config(usage_flush_interval_secs=100.0),
                hub,
                rooms,
                FakeSttProvider(),
                tts,
                clock_ms=lambda: now[0],
            )  # type: ignore[arg-type]
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(lambda: "call-1" in rooms.rooms)
                # 1. Fail-before-first-chunk TTS reports zero usage.
                runtime._tts = _RecordingTts(fail_once=True)  # type: ignore[assignment]
                hub.push_event(
                    "speak",
                    {"speech_id": "s-fail", "call_id": "call-1", "agent_id": "neon-mac", "text": "never synthesized"},
                )
                await _wait_until(
                    lambda: any(sid == "s-fail" and b["state"] == "failed" for _, sid, b in hub.speech_reports)
                )
                await asyncio.sleep(0.03)
                self.assertEqual([u for _, u in hub.usage_reports if u["kind"] == "tts"], [])

                # 2. Provider without per-chunk chars falls back to len(text) once chunks are yielded.
                runtime._tts = _RecordingTts()  # type: ignore[assignment]
                hub.push_event(
                    "speak",
                    {"speech_id": "s-fb", "call_id": "call-1", "agent_id": "opus-mac", "text": "fallback reply"},
                )
                await _wait_until(
                    lambda: sum(u["characters"] for _, u in hub.usage_reports if u["kind"] == "tts")
                    == len("fallback reply")
                )

                # 3. Active FakeTtsProvider speech + active human track both flush late after call ends.
                runtime._tts = tts
                nonlocal gate_active, played_count
                gate_active = True
                played_count = 0
                frames_q: asyncio.Queue[bytes | None] = asyncio.Queue()

                async def _open_track() -> AsyncIterator[bytes]:
                    while True:
                        item = await frames_q.get()
                        if item is None:
                            return
                        yield item

                frame_consumed = asyncio.Event()

                class QuietStt:
                    async def transcribe(self, call_id, speaker_id, speaker_kind, audio_frames):
                        del call_id, speaker_id, speaker_kind
                        async for _ in audio_frames:
                            frame_consumed.set()
                        if False:
                            yield  # pragma: no cover

                runtime._stt = QuietStt()  # type: ignore[assignment]
                rooms.rooms["call-1"].inject_track("user:zane", "zane", _open_track())
                await frames_q.put(b"\x00" * 3200)  # 1600 samples @ 16 kHz = 0.1 s (no final emitted)
                await asyncio.wait_for(frame_consumed.wait(), timeout=2.0)

                hub.push_event(
                    "speak",
                    {"speech_id": "s-late", "call_id": "call-1", "agent_id": "neon-mac", "text": "one two three four"},
                )
                await asyncio.wait_for(second_entered.wait(), timeout=2.0)
                self.assertEqual([u for _, u in hub.usage_reports if u["kind"] == "stt"], [])

                # End the call mid-utterance and mid-speech; late reports drain asynchronously.
                hub.push_event(
                    "call_updated",
                    {"call": _make_call_dict("call-1", ended_at="2026-12-30T06:05:00Z")},
                )
                await _wait_until(
                    lambda: (
                        not runtime.active_call_ids
                        and sum(u["audio_seconds"] for _, u in hub.usage_reports if u["kind"] == "stt") > 0
                        and sum(u["characters"] for _, u in hub.usage_reports if u["kind"] == "tts")
                        == len("fallback reply") + len("one two")
                    )
                )
                stt_secs = sum(u["audio_seconds"] for _, u in hub.usage_reports if u["kind"] == "stt")
                tts_total = sum(u["characters"] for _, u in hub.usage_reports if u["kind"] == "tts")
                self.assertAlmostEqual(stt_secs, 0.1, places=6)
                self.assertEqual(tts_total, len("fallback reply") + len("one two"))
            finally:
                stop.set()
                await task

        asyncio.run(_run())

    def test_usage_flushes_periodically_and_holds_sub_half_ms_remainder(self) -> None:
        hub = _InProcessHub()
        hub.set_snapshot([_make_call_dict("call-1")])
        rooms = _FakeRoomFactory()
        now = [0.0]

        class QuietStt:
            async def transcribe(self, call_id, speaker_id, speaker_kind, audio_frames):
                del call_id, speaker_id, speaker_kind
                async for _ in audio_frames:
                    pass
                if False:
                    yield  # pragma: no cover

        async def _run() -> None:
            runtime = VoiceWorkerRuntime(
                self._config(usage_flush_interval_secs=1.0),
                hub,
                rooms,
                QuietStt(),  # type: ignore[arg-type]
                FakeTtsProvider(),
                clock_ms=lambda: now[0],
            )
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(lambda: "call-1" in rooms.rooms)
                frames_q: asyncio.Queue[bytes | None] = asyncio.Queue()

                async def _stream() -> AsyncIterator[bytes]:
                    while True:
                        item = await frames_q.get()
                        if item is None:
                            return
                        yield item

                rooms.rooms["call-1"].inject_track("user:zane", "zane", _stream())
                now[0] = 2_000.0
                # 1 sample at 16 kHz = 0.0625 ms (< 0.5 ms) must stay buffered, not post 0 ms.
                await frames_q.put(b"\x00" * 2)
                await asyncio.sleep(0.05)
                self.assertEqual(hub.usage_reports, [])

                # 15 more samples = 16 total = 1.0 ms -> flushes cleanly.
                await frames_q.put(b"\x00" * 30)
                await _wait_until(lambda: len(hub.usage_reports) == 1)
                self.assertAlmostEqual(hub.usage_reports[0][1]["audio_seconds"], 0.001, places=6)
                await frames_q.put(None)
            finally:
                stop.set()
                await task

        asyncio.run(_run())

    def test_shutdown_drains_scheduled_close_usage_without_cancelling(self) -> None:
        started = asyncio.Event()
        delivered = 0

        class SlowUsageHub(_InProcessHub):
            async def post_usage(self, call_id: str, payload: UsagePayload) -> None:
                nonlocal delivered
                started.set()
                await asyncio.sleep(0.2)
                delivered += 1
                self.usage_reports.append((call_id, payload.to_dict()))

        hub = SlowUsageHub()
        hub.set_snapshot([_make_call_dict("call-1")])
        rooms = _FakeRoomFactory()
        frame_consumed = asyncio.Event()

        class QuietStt:
            async def transcribe(self, call_id, speaker_id, speaker_kind, audio_frames):
                del call_id, speaker_id, speaker_kind
                async for _ in audio_frames:
                    frame_consumed.set()
                if False:
                    yield  # pragma: no cover

        async def _run() -> None:
            runtime = VoiceWorkerRuntime(
                self._config(usage_flush_interval_secs=100.0, shutdown_usage_drain_secs=2.0),
                hub,
                rooms,
                QuietStt(),  # type: ignore[arg-type]
                FakeTtsProvider(),
            )
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(lambda: "call-1" in rooms.rooms)
                frames_q: asyncio.Queue[bytes | None] = asyncio.Queue()

                async def _stream() -> AsyncIterator[bytes]:
                    while True:
                        item = await frames_q.get()
                        if item is None:
                            return
                        yield item

                rooms.rooms["call-1"].inject_track("user:zane", "zane", _stream())
                await frames_q.put(b"\x00" * 3200)  # 0.1 s @ 16 kHz
                await asyncio.wait_for(frame_consumed.wait(), timeout=2.0)

                # Trigger a scheduled close (same path as 409 / expired ticket) and shut down mid-POST.
                runtime._schedule_close_call("call-1")
                await asyncio.wait_for(started.wait(), timeout=2.0)
                stop.set()
                await task
            finally:
                stop.set()

        asyncio.run(_run())
        self.assertEqual(delivered, 1)
        self.assertAlmostEqual(hub.usage_reports[0][1]["audio_seconds"], 0.1, places=6)

    def test_ending_one_call_with_slow_usage_does_not_delay_other_call(self) -> None:
        call1_usage_started = asyncio.Event()
        call1_usage_release = asyncio.Event()

        class SlowCall1UsageHub(_InProcessHub):
            async def post_usage(self, call_id: str, payload: UsagePayload) -> None:
                if call_id == "call-1":
                    call1_usage_started.set()
                    await call1_usage_release.wait()
                self.usage_reports.append((call_id, payload.to_dict()))

        hub = SlowCall1UsageHub()
        hub.set_snapshot(
            [
                _make_call_dict("call-1", humans=("zane",), agents=("neon-mac",)),
                _make_call_dict("call-2", humans=("kim",), agents=("opus-mac",)),
            ]
        )
        rooms = _FakeRoomFactory()
        frame_consumed = asyncio.Event()

        class QuietStt:
            async def transcribe(self, call_id, speaker_id, speaker_kind, audio_frames):
                del call_id, speaker_id, speaker_kind
                async for _ in audio_frames:
                    frame_consumed.set()
                if False:
                    yield  # pragma: no cover

        async def _run() -> None:
            runtime = VoiceWorkerRuntime(
                self._config(usage_flush_interval_secs=100.0),
                hub,
                rooms,
                QuietStt(),  # type: ignore[arg-type]
                FakeTtsProvider(ms_per_word=50.0),
            )
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(lambda: {"call-1", "call-2"} <= set(rooms.rooms))
                frames_q: asyncio.Queue[bytes | None] = asyncio.Queue()

                async def _stream() -> AsyncIterator[bytes]:
                    while True:
                        item = await frames_q.get()
                        if item is None:
                            return
                        yield item

                rooms.rooms["call-1"].inject_track("user:zane", "zane", _stream())
                await frames_q.put(b"\x00" * 3200)
                await asyncio.wait_for(frame_consumed.wait(), timeout=2.0)

                hub.push_event(
                    "call_updated",
                    {"call": _make_call_dict("call-1", ended_at="2026-12-30T06:05:00Z")},
                )
                await asyncio.wait_for(call1_usage_started.wait(), timeout=2.0)
                # Even while call-1's usage POST is blocked, call-2 must process speak immediately.
                hub.push_event(
                    "speak",
                    {"speech_id": "s2", "call_id": "call-2", "agent_id": "opus-mac", "text": "fast path"},
                )
                await _wait_until(
                    lambda: any(sid == "s2" and b["state"] == "finished" for _, sid, b in hub.speech_reports),
                    timeout=0.5,
                )
                call1_usage_release.set()
                await _wait_until(
                    lambda: any(c == "call-1" and u["kind"] == "stt" for c, u in hub.usage_reports)
                )
            finally:
                call1_usage_release.set()
                stop.set()
                await task

        asyncio.run(_run())

    def test_track_sample_rate_overrides_stt_config_rate(self) -> None:
        hub = _InProcessHub()
        hub.set_snapshot([_make_call_dict("call-1")])
        rooms = _FakeRoomFactory()

        class Config48kStt:
            class _Cfg:
                sample_rate_hz = 48_000

            config = _Cfg()

            async def transcribe(self, call_id, speaker_id, speaker_kind, audio_frames):
                del call_id, speaker_id, speaker_kind
                async for _ in audio_frames:
                    pass
                if False:
                    yield  # pragma: no cover

        async def _run() -> None:
            runtime = VoiceWorkerRuntime(
                self._config(usage_flush_interval_secs=100.0),
                hub,
                rooms,
                Config48kStt(),  # type: ignore[arg-type]
                FakeTtsProvider(),
            )
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(lambda: "call-1" in rooms.rooms)
                room = rooms.rooms["call-1"]

                async def _frames() -> AsyncIterator[bytes]:
                    # 3200 bytes = 1600 samples -> 0.1 s at 16 kHz (not 0.0333 s at 48 kHz).
                    yield b"\x00" * 3200

                assert room._on_human_track is not None
                room._on_human_track(
                    HumanAudioTrack(
                        identity="user:zane",
                        handle="zane",
                        frames=_frames(),
                        sample_rate_hz=16_000,
                    )
                )
                await _wait_until(lambda: len(hub.usage_reports) == 1)
            finally:
                stop.set()
                await task

        asyncio.run(_run())
        self.assertAlmostEqual(hub.usage_reports[0][1]["audio_seconds"], 0.1, places=6)

    def test_usage_404_ignored_and_409_closes_call_cleanly(self) -> None:
        hub_404 = _InProcessHub()
        hub_404.set_snapshot([_make_call_dict("call-404")])
        hub_404.status_code_override["usage"] = 404
        rooms_404 = _FakeRoomFactory()

        async def _run_404() -> None:
            runtime = VoiceWorkerRuntime(
                self._config(), hub_404, rooms_404, FakeSttProvider(), FakeTtsProvider()
            )  # type: ignore[arg-type]
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(lambda: "call-404" in rooms_404.rooms)
                hub_404.push_event(
                    "speak",
                    {"speech_id": "s1", "call_id": "call-404", "agent_id": "neon-mac", "text": "hello"},
                )
                await _wait_until(
                    lambda: any(sid == "s1" and b["state"] == "finished" for _, sid, b in hub_404.speech_reports)
                )
                await asyncio.sleep(0.05)
                self.assertIn("call-404", runtime.active_call_ids)
            finally:
                stop.set()
                await task

        asyncio.run(_run_404())

        hub_409 = _InProcessHub()
        hub_409.set_snapshot([_make_call_dict("call-409")])
        hub_409.status_code_override["usage"] = 409
        rooms_409 = _FakeRoomFactory()

        async def _run_409() -> None:
            runtime = VoiceWorkerRuntime(
                self._config(), hub_409, rooms_409, FakeSttProvider(), FakeTtsProvider()
            )  # type: ignore[arg-type]
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(lambda: "call-409" in rooms_409.rooms)
                hub_409.push_event(
                    "speak",
                    {"speech_id": "s2", "call_id": "call-409", "agent_id": "neon-mac", "text": "hello"},
                )
                await _wait_until(lambda: not runtime.active_call_ids and rooms_409.rooms["call-409"].closed)
            finally:
                stop.set()
                await task

        asyncio.run(_run_409())

    def test_runtime_posts_usage_through_hub_client_to_stand_in_hub(self) -> None:
        from unittest.mock import patch

        lock = threading.Lock()
        received: list[tuple[str, str, dict[str, Any]]] = []
        usage_totals = {"stt_audio_ms": 0, "tts_characters": 0, "cost_usd": 0.0}
        sse_push: list[Callable[[bytes], None]] = []

        class _MemResp:
            def __init__(self, status: int, body: bytes, stream_chunks: list[bytes] | None = None) -> None:
                self.status = status
                self._body = body
                self._chunks = list(stream_chunks) if stream_chunks is not None else []
                self._cond: threading.Condition | None = None
                self._closed = False

            def attach_stream(self, cond: threading.Condition, chunks: list[bytes]) -> None:
                self._cond = cond
                self._chunks = chunks

            def read(self) -> bytes:
                return self._body

            def readline(self) -> bytes:
                assert self._cond is not None
                with self._cond:
                    while not self._chunks and not self._closed:
                        self._cond.wait(timeout=0.05)
                    if not self._chunks:
                        return b""
                    return self._chunks.pop(0)

            def close_stream(self) -> None:
                if self._cond is not None:
                    with self._cond:
                        self._closed = True
                        self._cond.notify_all()

        class _MemConn:
            def __init__(self) -> None:
                self.sock = None
                self._resp: _MemResp | None = None

            def request(
                self,
                method: str,
                path: str,
                body: bytes | None = None,
                headers: dict[str, str] | None = None,
            ) -> None:
                hdrs = headers or {}
                if not verify_worker_token(WORKER_SECRET, hdrs.get("Authorization")):
                    self._resp = _MemResp(401, b'{"error":"unauthorized"}')
                    return
                if method == "GET" and path == "/api/voice/worker/events":
                    cond = threading.Condition()
                    chunks = (
                        "event: snapshot\ndata: "
                        + json.dumps({"calls": [_make_call_dict("call-wire")]})
                        + "\n\n"
                    ).encode("utf-8").splitlines(keepends=True)
                    resp = _MemResp(200, b"")
                    resp.attach_stream(cond, chunks)
                    self._resp = resp

                    def _emit(chunk: bytes) -> None:
                        with cond:
                            chunks.extend(chunk.splitlines(keepends=True))
                            cond.notify_all()

                    sse_push.append(_emit)
                    return
                parsed = json.loads(body.decode("utf-8")) if body else {}
                with lock:
                    received.append((method, path, parsed))
                if path.endswith("/token"):
                    self._resp = _MemResp(
                        200,
                        json.dumps(
                            {
                                "url": "wss://lk.local:7880",
                                "identity": parsed["identity"],
                                "token": "jwt",
                                "expires_at": "2099-01-01T00:00:00Z",
                            }
                        ).encode("utf-8"),
                    )
                    return
                if path.endswith("/usage"):
                    with lock:
                        if parsed["kind"] == "stt":
                            usage_totals["stt_audio_ms"] += round(parsed["audio_seconds"] * 1000.0)
                        elif parsed["kind"] == "tts":
                            usage_totals["tts_characters"] += parsed["characters"]
                        usage_totals["cost_usd"] += parsed["cost_usd"]
                    self._resp = _MemResp(204, b"")
                    return
                self._resp = _MemResp(204, b"")

            def getresponse(self) -> _MemResp:
                assert self._resp is not None
                return self._resp

            def close(self) -> None:
                if self._resp is not None:
                    self._resp.close_stream()

        client = HubClient("http://stand-in-hub.local:4100", WORKER_SECRET)
        rooms = _FakeRoomFactory()

        async def _run() -> None:
            with patch(
                "bridge_voice_worker.hub_client._make_connection",
                side_effect=lambda _u, _t: (_MemConn(), ""),
            ):
                runtime = VoiceWorkerRuntime(
                    self._config(),
                    client,
                    rooms,
                    _first_final_stt("Stand-in hub check."),
                    FakeTtsProvider(ms_per_word=50.0),
                )
                stop = asyncio.Event()
                task = asyncio.create_task(runtime.run(stop))
                try:
                    await _wait_until(lambda: "call-wire" in rooms.rooms and bool(sse_push))
                    frames_q: asyncio.Queue[bytes | None] = asyncio.Queue()

                    async def _stream() -> AsyncIterator[bytes]:
                        while True:
                            item = await frames_q.get()
                            if item is None:
                                return
                            yield item

                    rooms.rooms["call-wire"].inject_track("user:zane", "zane", _stream())
                    # 1600 samples at 16 kHz = 100 ms.
                    await frames_q.put(b"\x00" * 3200)
                    await _wait_until(lambda: usage_totals["stt_audio_ms"] == 100)

                    sse_push[0](
                        (
                            "event: speak\ndata: "
                            + json.dumps(
                                {
                                    "speech_id": "sw-1",
                                    "call_id": "call-wire",
                                    "agent_id": "neon-mac",
                                    "text": "Wire check ok.",
                                }
                            )
                            + "\n\n"
                        ).encode("utf-8")
                    )
                    await _wait_until(lambda: usage_totals["tts_characters"] == len("Wire check ok."))

                    # Queue more audio (no final emitted) and end the call so the final STT report arrives late.
                    await frames_q.put(b"\x00" * 1600)  # +50 ms
                    await asyncio.sleep(0.05)
                    self.assertEqual(usage_totals["stt_audio_ms"], 100)
                    sse_push[0](
                        (
                            "event: call_updated\ndata: "
                            + json.dumps({"call": _make_call_dict("call-wire", ended_at="2026-12-30T06:05:00Z")})
                            + "\n\n"
                        ).encode("utf-8")
                    )
                    await _wait_until(
                        lambda: not runtime.active_call_ids and usage_totals["stt_audio_ms"] == 150
                    )
                finally:
                    stop.set()
                    await task

        asyncio.run(_run())
        self.assertEqual(usage_totals["stt_audio_ms"], 150)
        self.assertEqual(usage_totals["tts_characters"], len("Wire check ok."))
        self.assertEqual(usage_totals["cost_usd"], 0.0)
        usage_posts = [p for m, p, _ in received if m == "POST" and p.endswith("/usage")]
        self.assertTrue(all(p == "/api/voice/worker/calls/call-wire/usage" for p in usage_posts))
        self.assertGreaterEqual(len(usage_posts), 3)


@unittest.skipUnless(_loopback_allowed(), "loopback TCP connect blocked in this sandbox")
class Voice1bLoopbackHttpTests(unittest.TestCase):
    def test_hub_client_round_trips_auth_sse_and_posts_over_http(self) -> None:
        seen_posts: list[tuple[str, dict[str, Any]]] = []
        auth_failures: list[int] = []

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
                del format, args

            def _send_json(self, status: int, body: dict[str, Any]) -> None:
                raw = json.dumps(body).encode("utf-8")
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

            def _auth(self) -> bool:
                if verify_worker_token(WORKER_SECRET, self.headers.get("Authorization")):
                    return True
                auth_failures.append(1)
                self._send_json(401, {"error": "unauthorized"})
                return False

            def do_GET(self) -> None:  # noqa: N802
                if not self._auth():
                    return
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.send_header("Connection", "close")
                self.end_headers()
                payload = json.dumps({"calls": [_make_call_dict("call-http")]})
                self.wfile.write(f"event: snapshot\ndata: {payload}\n\n".encode("utf-8"))
                self.wfile.flush()

            def do_POST(self) -> None:  # noqa: N802
                if not self._auth():
                    return
                length = int(self.headers.get("Content-Length", "0") or "0")
                raw = self.rfile.read(length).decode("utf-8") if length > 0 else "{}"
                body = json.loads(raw) if raw.strip() else {}
                seen_posts.append((self.path, body))
                if self.path.endswith("/token"):
                    self._send_json(
                        200,
                        {
                            "url": "wss://lk.local:7880",
                            "identity": body["identity"],
                            "token": "jwt",
                            "expires_at": "2099-01-01T00:00:00Z",
                        },
                    )
                    return
                if self.path.endswith("/usage"):
                    self.send_response(204)
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                    return
                self._send_json(200, {"ok": True})

        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        url = f"http://127.0.0.1:{server.server_address[1]}"
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            bad = HubClient(url, "x" * 32)
            self.assertNotIn("x" * 32, repr(bad))
            with self.assertRaises(HubHttpError) as ctx:
                asyncio.run(bad.fetch_token("call-http", "worker"))
            self.assertEqual(ctx.exception.status, 401)
            self.assertNotIn("x" * 32, str(ctx.exception))

            client = HubClient(url, WORKER_SECRET)

            async def _exercise() -> list[SseEvent]:
                events: list[SseEvent] = []
                async for ev in client.iter_events(asyncio.Event()):
                    events.append(ev)
                await client.fetch_token("call-http", "worker")
                await client.post_transcript(
                    "call-http",
                    TranscriptPayload("user:zane", "u1", "hi", True, 12),
                )
                await client.post_speech_report(
                    "call-http", "s1", SpeechReportPayload("interrupted", 4)
                )
                await client.post_status("call-http", VendorStatusPayload("ok", "down"))
                await client.post_usage(
                    "call-http",
                    UsagePayload(kind="stt", audio_seconds=2.5, cost_usd=0.0),
                )
                await client.post_usage(
                    "call-http",
                    UsagePayload(kind="tts", characters=18, cost_usd=0.0),
                )
                await client.report_participant_left("call-http", "zane")
                return events

            events = asyncio.run(_exercise())
            self.assertEqual(len(events), 1)
            self.assertEqual(events[0].event, "snapshot")
            self.assertEqual(len(auth_failures), 1)
            self.assertEqual(
                [path for path, _ in seen_posts],
                [
                    "/api/voice/worker/calls/call-http/token",
                    "/api/voice/worker/calls/call-http/transcript",
                    "/api/voice/worker/calls/call-http/speech/s1",
                    "/api/voice/worker/calls/call-http/status",
                    "/api/voice/worker/calls/call-http/usage",
                    "/api/voice/worker/calls/call-http/usage",
                    "/api/voice/worker/calls/call-http/participants/zane/left",
                ],
            )
            usage_bodies = [body for path, body in seen_posts if path.endswith("/usage")]
            self.assertEqual(
                usage_bodies,
                [
                    {
                        "kind": "stt",
                        "audio_seconds": 2.5,
                        "characters": 0,
                        "input_tokens": 0,
                        "output_tokens": 0,
                        "cost_usd": 0.0,
                    },
                    {
                        "kind": "tts",
                        "audio_seconds": 0.0,
                        "characters": 18,
                        "input_tokens": 0,
                        "output_tokens": 0,
                        "cost_usd": 0.0,
                    },
                ],
            )
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=2.0)

    def test_runtime_posts_usage_to_stand_in_hub_including_late_after_end(self) -> None:
        lock = threading.Lock()
        ended_at: dict[str, float] = {}
        totals = {"stt_audio_ms": 0, "tts_characters": 0, "cost_usd": 0.0}
        sse_queues: list[Any] = []
        import queue as thread_queue
        import time as _time

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
                del format, args

            def _send_json(self, status: int, body: dict[str, Any]) -> None:
                raw = json.dumps(body).encode("utf-8")
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

            def _auth(self) -> bool:
                if verify_worker_token(WORKER_SECRET, self.headers.get("Authorization")):
                    return True
                self._send_json(401, {"error": "unauthorized"})
                return False

            def do_GET(self) -> None:  # noqa: N802
                if not self._auth():
                    return
                q: thread_queue.Queue[bytes | None] = thread_queue.Queue()
                sse_queues.append(q)
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.send_header("Connection", "close")
                self.end_headers()
                snap = json.dumps({"calls": [_make_call_dict("call-e2e")]})
                self.wfile.write(f"event: snapshot\ndata: {snap}\n\n".encode("utf-8"))
                self.wfile.flush()
                while True:
                    item = q.get()
                    if item is None:
                        break
                    try:
                        self.wfile.write(item)
                        self.wfile.flush()
                    except OSError:
                        break

            def do_POST(self) -> None:  # noqa: N802
                if not self._auth():
                    return
                length = int(self.headers.get("Content-Length", "0") or "0")
                raw = self.rfile.read(length).decode("utf-8") if length > 0 else "{}"
                body = json.loads(raw) if raw.strip() else {}
                if self.path.endswith("/token"):
                    self._send_json(
                        200,
                        {
                            "url": "wss://lk.local:7880",
                            "identity": body["identity"],
                            "token": "jwt",
                            "expires_at": "2099-01-01T00:00:00Z",
                        },
                    )
                    return
                if self.path == "/api/voice/worker/calls/call-e2e/usage":
                    with lock:
                        end_ts = ended_at.get("call-e2e")
                        if end_ts is not None and (_time.monotonic() - end_ts) > 30.0:
                            self._send_json(409, {"error": "this call has ended"})
                            return
                        if body["kind"] == "stt":
                            totals["stt_audio_ms"] += round(body["audio_seconds"] * 1000.0)
                        elif body["kind"] == "tts":
                            totals["tts_characters"] += body["characters"]
                        totals["cost_usd"] += body["cost_usd"]
                    self.send_response(204)
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                    return
                self.send_response(204)
                self.send_header("Content-Length", "0")
                self.end_headers()

        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        url = f"http://127.0.0.1:{server.server_address[1]}"
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            client = HubClient(url, WORKER_SECRET)
            rooms = _FakeRoomFactory()
            cfg = VoiceWorkerConfig(hub_url=url, worker_token=WORKER_SECRET, usage_flush_interval_secs=100.0)

            async def _run() -> None:
                runtime = VoiceWorkerRuntime(
                    cfg, client, rooms, _first_final_stt("Live hub test."), FakeTtsProvider(ms_per_word=50.0)
                )
                stop = asyncio.Event()
                task = asyncio.create_task(runtime.run(stop))
                try:
                    await _wait_until(lambda: "call-e2e" in rooms.rooms and bool(sse_queues))
                    frames_q: asyncio.Queue[bytes | None] = asyncio.Queue()

                    async def _stream() -> AsyncIterator[bytes]:
                        while True:
                            item = await frames_q.get()
                            if item is None:
                                return
                            yield item

                    rooms.rooms["call-e2e"].inject_track("user:zane", "zane", _stream())
                    await frames_q.put(b"\x00" * 6400)  # 200 ms @ 16 kHz
                    await _wait_until(lambda: totals["stt_audio_ms"] == 200)
                    sse_queues[0].put(
                        (
                            "event: speak\ndata: "
                            + json.dumps(
                                {
                                    "speech_id": "se-1",
                                    "call_id": "call-e2e",
                                    "agent_id": "neon-mac",
                                    "text": "Stand in ok.",
                                }
                            )
                            + "\n\n"
                        ).encode("utf-8")
                    )
                    await _wait_until(lambda: totals["tts_characters"] == len("Stand in ok."))
                    await frames_q.put(b"\x00" * 1600)  # +50 ms flushed after call ends
                    await asyncio.sleep(0.05)
                    self.assertEqual(totals["stt_audio_ms"], 200)
                    with lock:
                        ended_at["call-e2e"] = _time.monotonic()
                    sse_queues[0].put(
                        (
                            "event: call_updated\ndata: "
                            + json.dumps({"call": _make_call_dict("call-e2e", ended_at="2026-12-30T06:05:00Z")})
                            + "\n\n"
                        ).encode("utf-8")
                    )
                    await _wait_until(
                        lambda: not runtime.active_call_ids and totals["stt_audio_ms"] == 250
                    )
                finally:
                    stop.set()
                    for q in sse_queues:
                        q.put(None)
                    await task

            asyncio.run(_run())
            self.assertEqual(totals["stt_audio_ms"], 250)
            self.assertEqual(totals["tts_characters"], len("Stand in ok."))
            self.assertEqual(totals["cost_usd"], 0.0)
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=2.0)


if __name__ == "__main__":
    unittest.main()
