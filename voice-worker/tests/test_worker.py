#!/usr/bin/env python3
"""Hermetic unit tests for voice-worker (stdlib only, no LiveKit or vendor keys required)."""

from __future__ import annotations

import asyncio
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from bridge_voice_worker.playback import PlaybackCutoffTracker, WordTiming  # noqa: E402
from bridge_voice_worker.protocol import (  # noqa: E402
    RouteResponse,
    SpeakRequest,
    should_transcribe_track,
    validate_route_response,
    verify_worker_token,
)
from bridge_voice_worker.vendors import FakeTtsProvider, TtsChunk  # noqa: E402
from bridge_voice_worker.worker import connect_call_room, run_self_test, speak_with_cutoff  # noqa: E402


class VoiceWorkerTests(unittest.TestCase):
    def test_verify_worker_token_constant_time(self) -> None:
        token = "a" * 32
        self.assertTrue(verify_worker_token(token, f"Bearer {token}"))
        self.assertFalse(verify_worker_token(token, "Bearer " + "b" * 32))
        self.assertFalse(verify_worker_token("short-token", "Bearer short-token"))
        self.assertFalse(verify_worker_token(token, token))
        self.assertFalse(verify_worker_token(token, None))
        self.assertFalse(verify_worker_token("", "Bearer "))

    def test_should_transcribe_only_remote_human_tracks(self) -> None:
        self.assertTrue(should_transcribe_track("user:zane", "human", "worker"))
        self.assertFalse(should_transcribe_track("worker", "human", "worker"))
        self.assertFalse(should_transcribe_track("human-zane", "human", "worker"))
        self.assertFalse(should_transcribe_track("agent:opus-mac", "agent", "worker"))
        self.assertFalse(should_transcribe_track("agent:neon-mac", "human", "worker"))
        self.assertFalse(should_transcribe_track("", "human", "worker"))

    def test_validate_route_response_drops_unauthorized_agents(self) -> None:
        raw = RouteResponse(
            wake=("neon-mac", "rogue-agent", "neon-mac"),
            withdraw=("unknown", "opus-mac"),
            reason="matched driver keyword",
            input_tokens=42,
            output_tokens=10,
        )
        cleaned = validate_route_response(raw, {"opus-mac", "neon-mac"})
        self.assertEqual(cleaned.wake, ("neon-mac",))
        self.assertEqual(cleaned.withdraw, ("opus-mac",))

    def test_playback_cutoff_uses_played_samples_not_generated(self) -> None:
        tracker = PlaybackCutoffTracker("alpha  —  beta gamma delta", sample_rate_hz=1_000)
        tracker.record_generated(
            1_000,
            [
                WordTiming("alpha", 0.0, 200.0),
                WordTiming("—", 200.0, 250.0),
                WordTiming("beta", 250.0, 500.0),
                WordTiming("gamma", 500.0, 750.0),
                WordTiming("delta", 750.0, 1_000.0),
            ],
        )
        tracker.record_played(400)  # 400ms played; 600ms still buffered
        report = tracker.finish(interrupted=True)
        self.assertTrue(report.interrupted)
        self.assertEqual(report.spoken_text, "alpha  —  beta")
        self.assertEqual(report.played_chars, len("alpha  —  beta"))
        self.assertEqual(report.played_ms, 400.0)
        self.assertEqual(report.unplayed_ms, 600.0)
        self.assertEqual(report.timing_source, "word_aligned")

    def test_playback_cutoff_zero_played_reports_empty(self) -> None:
        tracker = PlaybackCutoffTracker("hello world", sample_rate_hz=1_000)
        tracker.record_generated(500, [WordTiming("hello", 0.0, 250.0)])
        report = tracker.finish(interrupted=True)
        self.assertEqual(report.spoken_text, "")
        self.assertEqual(report.played_ms, 0.0)
        self.assertEqual(report.unplayed_ms, 500.0)

    def test_playback_cutoff_estimated_fallback_without_timings(self) -> None:
        tracker = PlaybackCutoffTracker("one two three four", sample_rate_hz=1_000)
        tracker.record_generated(1_000)
        tracker.mark_generation_complete()
        tracker.record_played(500)
        report = tracker.finish(interrupted=True)
        self.assertEqual(report.timing_source, "estimated")
        self.assertEqual(report.spoken_text, "one two")

    def test_playback_cutoff_complete_estimated_allows_zero(self) -> None:
        tracker = PlaybackCutoffTracker("one two three four", sample_rate_hz=1_000)
        tracker.record_generated(1_000)
        tracker.mark_generation_complete()
        tracker.record_played(100)
        report = tracker.finish(interrupted=True)
        self.assertEqual(report.timing_source, "estimated")
        self.assertEqual(report.spoken_text, "")
        self.assertEqual(report.played_chars, 0)

    def test_playback_cutoff_streaming_estimated_uses_conservative_rate(self) -> None:
        line = " ".join(["word"] * 30)  # 149 chars
        tracker = PlaybackCutoffTracker(line, sample_rate_hz=1_000)
        tracker.record_generated(1_200)
        tracker.record_played(1_000)
        report = tracker.finish(interrupted=True)
        self.assertEqual(report.timing_source, "estimated")
        self.assertEqual(report.spoken_text, "word word")
        self.assertEqual(report.played_chars, len("word word"))
        self.assertLess(report.played_chars, 20)

        early = PlaybackCutoffTracker("supercalifragilistic", sample_rate_hz=1_000)
        early.record_generated(500)
        early.record_played(200)
        early_report = early.finish(interrupted=True)
        self.assertEqual(early_report.spoken_text, "")
        self.assertEqual(early_report.played_chars, 0)

    def test_playback_cutoff_word_mismatch_stops_at_last_match(self) -> None:
        tracker = PlaybackCutoffTracker("Ship 2 fixes then two more", sample_rate_hz=1_000)
        tracker.record_generated(
            1_000,
            [
                WordTiming("Ship", 0.0, 200.0),
                WordTiming("two", 200.0, 400.0),
                WordTiming("fixes", 400.0, 600.0),
            ],
        )
        tracker.record_played(500)
        report = tracker.finish(interrupted=True)
        self.assertEqual(report.spoken_text, "Ship")
        self.assertEqual(report.played_chars, len("Ship"))

        missing = PlaybackCutoffTracker("foo bar baz", sample_rate_hz=1_000)
        missing.record_generated(
            1_000,
            [WordTiming("foo", 0.0, 200.0), WordTiming("qux", 200.0, 400.0)],
        )
        missing.record_played(500)
        missing_report = missing.finish(interrupted=True)
        self.assertEqual(missing_report.spoken_text, "foo")
        self.assertEqual(missing_report.played_chars, len("foo"))

        prefix = PlaybackCutoffTracker("in indexing now", sample_rate_hz=1_000)
        prefix.record_generated(
            1_000,
            [WordTiming("in", 0.0, 200.0), WordTiming("index", 200.0, 400.0)],
        )
        prefix.record_played(500)
        prefix_report = prefix.finish(interrupted=True)
        self.assertEqual(prefix_report.spoken_text, "in")
        self.assertEqual(prefix_report.played_chars, len("in"))

    def test_playback_cutoff_preserves_leading_whitespace(self) -> None:
        tracker = PlaybackCutoffTracker("  hi there", sample_rate_hz=1_000)
        tracker.record_generated(
            400,
            [WordTiming("hi", 0.0, 200.0), WordTiming("there", 200.0, 400.0)],
        )
        tracker.record_played(400)
        self.assertEqual(tracker.finish(interrupted=False).played_chars, 10)
        self.assertEqual(tracker.finish(interrupted=True).spoken_text, "  hi there")
        self.assertEqual(tracker.finish(interrupted=True).played_chars, 10)

    def test_speak_with_cutoff_untimed_stream_interrupt_is_conservative(self) -> None:
        class UntimedTts:
            async def synthesize_stream(self, text, voice_id, cancel_event):
                del text, voice_id
                for _ in range(5):
                    if cancel_event.is_set():
                        return
                    yield TtsChunk(pcm_samples=600, sample_rate_hz=1_000)

        req = SpeakRequest(
            call_id="c1",
            utterance_id="u2",
            agent_id="neon-mac",
            voice_id="v1",
            masked_text=" ".join(["word"] * 20),
        )
        res = asyncio.run(speak_with_cutoff(UntimedTts(), req, asyncio.Event(), play_chunks_limit=1))
        self.assertTrue(res.interrupted)
        self.assertEqual(res.timing_source, "estimated")
        self.assertLessEqual(res.played_chars, 6)

    def test_connect_call_room_uses_hub_minted_token(self) -> None:
        events: list[tuple[str, object]] = []

        class FakeLocalParticipant:
            identity = "worker"

        class FakeRoom:
            def __init__(self) -> None:
                self.local_participant = FakeLocalParticipant()
                self.handlers: dict[str, object] = {}

            def on(self, name: str):
                def _decorator(fn):
                    self.handlers[name] = fn
                    return fn

                return _decorator

            async def connect(self, url: str, token: str) -> None:
                events.append(("connect", (url, token)))

            async def disconnect(self) -> None:
                events.append(("disconnect", None))

        class FakeRtc:
            Room = FakeRoom

        stop = asyncio.Event()
        stop.set()
        asyncio.run(
            connect_call_room(
                "wss://hub.example.ts.net:7880",
                "hub-minted-jwt",
                stop_event=stop,
                rtc_module=FakeRtc,
            )
        )
        self.assertEqual(
            events,
            [
                ("connect", ("wss://hub.example.ts.net:7880", "hub-minted-jwt")),
                ("disconnect", None),
            ],
        )

    def test_speak_with_cutoff_cancels_mid_buffer(self) -> None:
        tts = FakeTtsProvider(ms_per_word=250.0)
        cancel = asyncio.Event()
        req = SpeakRequest(
            call_id="c1",
            utterance_id="u1",
            agent_id="neon-mac",
            voice_id="v1",
            masked_text="first second third fourth",
        )
        res = asyncio.run(speak_with_cutoff(tts, req, cancel, play_chunks_limit=2))
        self.assertTrue(res.interrupted)
        self.assertEqual(res.spoken_text, "first second")
        self.assertEqual(res.played_chars, len("first second"))
        self.assertEqual(
            res.to_hub_speech_payload(),
            {"state": "interrupted", "played_chars": len("first second")},
        )
        self.assertEqual(res.played_ms, 500.0)
        self.assertEqual(res.unplayed_ms, 250.0)
        self.assertEqual(res.chars_synthesized, len("first second third"))
        self.assertEqual(res.timing_source, "word_aligned")

    def test_self_test_pipeline(self) -> None:
        out = asyncio.run(run_self_test())
        self.assertEqual(out["captions"], 2)
        self.assertEqual(out["routed_wake"], ["gemini-dev"])
        self.assertTrue(out["interrupted"])
        self.assertEqual(out["spoken_text"], "one two")
        self.assertEqual(out["played_chars"], len("one two"))


if __name__ == "__main__":
    unittest.main()
