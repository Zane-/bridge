"""Scratch reproductions for the PR #227 review. Each test states the correct behaviour."""

from __future__ import annotations

import asyncio
import types
import unittest

from test_runtime_e2e import (
    WORKER_SECRET,
    _FakeAgentPublisher,
    _FakeRoomFactory,
    _InProcessHub,
    _make_call_dict,
    _wait_until,
)

from bridge_voice_worker.playback import WordTiming
from bridge_voice_worker.protocol import TranscriptDelta
from bridge_voice_worker.room import LiveKitCallRoomFactory
from bridge_voice_worker.runtime import VoiceWorkerConfig, VoiceWorkerRuntime
from bridge_voice_worker.vendors import FakeSttProvider, TtsChunk

LINE = "The dispatcher restarted cleanly after the update"


def config(**kw):
    base = dict(
        hub_url="http://hub.local:4100",
        worker_token=WORKER_SECRET,
        reconnect_initial_secs=0.02,
        stt_retry_initial_secs=0.02,
    )
    base.update(kw)
    return VoiceWorkerConfig(**base)


class GatedTts:
    """Yields every word at once (faster than real time), then waits on a gate."""

    def __init__(self, rate=24_000, ms=100.0, gate=None, stall_after=None):
        self.rate, self.ms, self.gate, self.stall_after = rate, ms, gate, stall_after

    async def synthesize_stream(self, text, voice_id, cancel_event):
        at = 0.0
        for i, word in enumerate(text.split()):
            if self.stall_after is not None and i >= self.stall_after:
                await asyncio.Event().wait()
            yield TtsChunk(
                pcm_samples=int(self.rate * self.ms / 1000),
                sample_rate_hz=self.rate,
                timings=(WordTiming(word, at, at + self.ms),),
            )
            at += self.ms
        if self.gate is not None:
            waits = [asyncio.create_task(self.gate.wait()), asyncio.create_task(cancel_event.wait())]
            await asyncio.wait(waits, return_when=asyncio.FIRST_COMPLETED)
            for w in waits:
                w.cancel()


class ScriptedStt:
    def __init__(self, deltas):
        self.deltas = deltas

    async def transcribe(self, call_id, speaker_id, speaker_kind, frames):
        async for _ in frames:
            for i, (text, final) in enumerate(self.deltas):
                yield TranscriptDelta(call_id, speaker_id, "human", text, final, i)


def fake_rtc(sources):
    """An rtc module whose AudioSource buffers frames and has not played any of them yet."""

    class Source:
        def __init__(self, rate, channels):
            self.rate, self.queued, self.cleared = rate, 0, 0
            sources.append(self)

        @property
        def queued_duration(self):
            return self.queued / self.rate

        async def capture_frame(self, frame):
            self.queued += frame.samples_per_channel

        def clear_queue(self):
            self.cleared += self.queued
            self.queued = 0

    class Local:
        identity = "worker"

        async def publish_track(self, track, options):
            pass

    class Room:
        def __init__(self):
            self.local_participant = Local()

        def on(self, name):
            return lambda fn: fn

        async def connect(self, url, token):
            pass

        async def disconnect(self):
            pass

    return types.SimpleNamespace(
        Room=Room,
        AudioSource=Source,
        AudioFrame=lambda **kw: types.SimpleNamespace(**kw),
        LocalAudioTrack=types.SimpleNamespace(create_audio_track=lambda name, source: object()),
        TrackPublishOptions=lambda **kw: object(),
        TrackSource=types.SimpleNamespace(SOURCE_MICROPHONE=1),
    )


class ReviewRepro(unittest.TestCase):
    def drive(self, body, *, rooms, stt=None, tts=None, hub=None, cfg=None):
        hub = hub or _InProcessHub()
        hub.set_snapshot([_make_call_dict("call-1", humans=("zane", "kim"))])

        async def _run():
            rt = VoiceWorkerRuntime(cfg or config(), hub, rooms, stt or FakeSttProvider(), tts or GatedTts())
            stop = asyncio.Event()
            task = asyncio.create_task(rt.run(stop))
            try:
                await _wait_until(lambda: bool(hub.status_reports))
                await body(rt, hub)
            finally:
                stop.set()
                await asyncio.wait_for(asyncio.gather(task, return_exceptions=True), 5)

        asyncio.run(_run())

    def reports(self, hub):
        return [(r["state"], r["played_chars"]) for _, _, r in hub.speech_reports]

    def speak(self, hub, sid="s1"):
        hub.push_event("speak", {"speech_id": sid, "call_id": "call-1", "agent_id": "neon-mac", "text": LINE})

    def test_1_growing_partial_echo_does_not_interrupt_or_caption(self):
        gate = asyncio.Event()
        rooms = _FakeRoomFactory(lambda a: _FakeAgentPublisher(a, play_gate=gate))
        words = LINE.split()
        stt = ScriptedStt([(" ".join(words[:n]), n == 5) for n in range(1, 6)])

        async def body(rt, hub):
            self.speak(hub)
            await _wait_until(lambda: ("started", 0) in self.reports(hub))

            async def frame():
                yield b"\0" * 320

            rooms.rooms["call-1"].inject_track("user:zane", "zane", frame())
            await asyncio.sleep(0.2)
            print("\n[1] captions:", [p["text"] for _, p in hub.transcripts], "speech:", self.reports(hub))
            self.assertEqual(hub.transcripts, [])
            self.assertNotIn("interrupted", [s for s, _ in self.reports(hub)])

        self.drive(body, rooms=rooms, stt=stt)

    def test_2_stop_does_not_count_buffered_audio_as_played(self):
        sources = []
        rooms = LiveKitCallRoomFactory(fake_rtc(sources))

        async def body(rt, hub):
            self.speak(hub)
            await _wait_until(lambda: bool(sources) and sources[0].queued == 7 * 2400)
            hub.push_event("stop_speech", {"speech_id": "s1"})
            await _wait_until(lambda: len(hub.speech_reports) == 2)
            print("\n[2] nothing played, reported:", self.reports(hub), "of", len(LINE))
            self.assertEqual(self.reports(hub)[-1], ("interrupted", 0))

        self.drive(body, rooms=rooms, tts=GatedTts(gate=asyncio.Event()))

    def test_3_finished_waits_for_playout_and_tail_can_be_stopped(self):
        sources = []
        rooms = LiveKitCallRoomFactory(fake_rtc(sources))

        async def body(rt, hub):
            self.speak(hub)
            await asyncio.sleep(0.2)
            print("\n[3] still queued (s):", sources[0].queued_duration, "reports:", self.reports(hub))
            hub.push_event("stop_speech", {"speech_id": "s1"})
            await asyncio.sleep(0.1)
            print("[3] queued after stop_speech (s):", sources[0].queued_duration)
            self.assertEqual(sources[0].queued, 0)

        self.drive(body, rooms=rooms)

    def test_4_cutoff_uses_the_vendor_sample_rate(self):
        played = []

        class Pub(_FakeAgentPublisher):
            async def play_chunk(self, chunk, cancel_event):
                if len(played) == 2:
                    await cancel_event.wait()
                    return 0
                played.append(chunk)
                return chunk.pcm_samples

        rooms = _FakeRoomFactory(Pub)

        async def body(rt, hub):
            self.speak(hub)
            await _wait_until(lambda: len(played) == 2)
            await asyncio.sleep(0.05)
            hub.push_event("stop_speech", {"speech_id": "s1"})
            await _wait_until(lambda: len(hub.speech_reports) == 2)
            chars = self.reports(hub)[-1][1]
            print("\n[4] 2 words played at 48 kHz, reported:", repr(LINE[:chars]))
            self.assertEqual(LINE[:chars], "The dispatcher")

        self.drive(body, rooms=rooms, tts=GatedTts(rate=48_000))

    def test_5_conflict_on_transcript_closes_the_room(self):
        rooms = _FakeRoomFactory()
        hub = _InProcessHub()
        hub.status_code_override["transcript"] = 409

        async def body(rt, hub):
            async def frame():
                yield b"\0" * 320
                await asyncio.sleep(5)

            room = rooms.rooms["call-1"]
            room.inject_track("user:zane", "zane", frame())
            await _wait_until(lambda: not rt.active_call_ids)
            await asyncio.sleep(0.1)
            print("\n[5] session gone, room closed:", room.closed)
            self.assertTrue(room.closed)

        self.drive(body, rooms=rooms, hub=hub)

    def test_6_failed_room_join_is_retried(self):
        class Flaky(_FakeRoomFactory):
            tries = 0

            async def open_call_room(self, call, ticket):
                self.tries += 1
                if self.tries == 1:
                    raise RuntimeError("livekit restarting")
                return await super().open_call_room(call, ticket)

        rooms = Flaky()

        async def body(rt, hub):
            await asyncio.sleep(1.0)
            print("\n[6] join attempts after 1s:", rooms.tries, "status:", hub.status_reports)
            self.assertGreater(rooms.tries, 1)

        self.drive(body, rooms=rooms)

    def test_7_stalled_tts_can_be_stopped(self):
        rooms = _FakeRoomFactory()

        async def body(rt, hub):
            self.speak(hub)
            await asyncio.sleep(0.1)
            hub.push_event("stop_speech", {"speech_id": "s1"})
            await asyncio.sleep(0.5)
            print("\n[7] reports 0.5s after stop:", self.reports(hub))
            try:
                self.assertIn("interrupted", [s for s, _ in self.reports(hub)])
            finally:
                for t in list(rt._bg_tasks):
                    t.cancel()

        self.drive(body, rooms=rooms, tts=GatedTts(stall_after=2))


if __name__ == "__main__":
    unittest.main()
