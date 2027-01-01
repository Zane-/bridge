#!/usr/bin/env python3
"""Hermetic unit and runtime-level tests for local mlx-whisper STT, kokoro-onnx TTS, and worker wiring."""

from __future__ import annotations

import array
import asyncio
import contextlib
import io
import json
import os
import sys
import tempfile
import threading
import time
import unittest
from collections.abc import AsyncIterator, Callable
from pathlib import Path
from typing import Any
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from bridge_voice_worker.hub_client import SseEvent  # noqa: E402
from bridge_voice_worker.local_vendors import (  # noqa: E402
    DEFAULT_LOCAL_VOICE_MAP,
    KokoroOnnxTtsProvider,
    LocalSttConfig,
    LocalTtsConfig,
    MlxWhisperSttProvider,
    extract_whisper_text,
    float32_to_pcm16_bytes,
    pcm16_rms,
    pcm16_to_float32,
    split_sentences,
)
from bridge_voice_worker.protocol import (  # noqa: E402
    HubCall,
    HubTicket,
    SpeakRequest,
    SpeechReportPayload,
    TranscriptDelta,
    TranscriptPayload,
    UsagePayload,
    VendorStatusPayload,
)
from bridge_voice_worker.room import HumanAudioTrack, _open_audio_stream  # noqa: E402
from bridge_voice_worker.runtime import VoiceWorkerConfig, VoiceWorkerRuntime  # noqa: E402
from bridge_voice_worker.vendors import FakeTtsProvider, TtsChunk  # noqa: E402
from bridge_voice_worker.worker import _run_hub_worker, speak_with_cutoff  # noqa: E402

WORKER_SECRET = "worker-test-secret-0123456789abcdef"


def _tone_pcm16(samples: int, amplitude: int = 8_000) -> bytes:
    arr = array.array("h", [amplitude if i % 2 == 0 else -amplitude for i in range(samples)])
    if sys.byteorder != "little":
        arr.byteswap()
    return arr.tobytes()


def _silence_pcm16(samples: int) -> bytes:
    return b"\x00\x00" * samples


async def _iter_frames(frames: list[bytes], *, delay_secs: float = 0.0) -> AsyncIterator[bytes]:
    for frame in frames:
        yield frame
        if delay_secs > 0.0:
            await asyncio.sleep(delay_secs)
        else:
            await asyncio.sleep(0)


async def _wait_until(predicate: Callable[[], bool], *, timeout_secs: float = 4.0) -> None:
    deadline = time.monotonic() + timeout_secs
    while not predicate():
        if time.monotonic() >= deadline:
            raise AssertionError("timed out waiting for runtime condition")
        await asyncio.sleep(0.01)


class _MiniHub:
    def __init__(self, call_id: str = "call-1") -> None:
        self._call = {
            "id": call_id,
            "project_slug": "bridge",
            "title": "Local STT/TTS check",
            "started_by": "zane",
            "started_at": "2026-12-30T06:00:00Z",
            "ended_at": None,
            "ended_by": None,
            "participants": [
                {"handle": "zane", "kind": "human", "joined_at": "2026-12-30T06:00:00Z", "left_at": None},
                {"handle": "neon-mac", "kind": "agent", "joined_at": "2026-12-30T06:00:00Z", "left_at": None},
            ],
        }
        self.transcripts: list[dict[str, Any]] = []
        self.speech_reports: list[dict[str, Any]] = []
        self.status_reports: list[dict[str, Any]] = []
        self.usage_reports: list[dict[str, Any]] = []

    async def iter_events(self, stop_event: asyncio.Event) -> AsyncIterator[SseEvent]:
        yield SseEvent(event="snapshot", data=json.dumps({"calls": [self._call]}))
        await stop_event.wait()

    async def fetch_token(self, call_id: str, identity: str) -> HubTicket:
        return HubTicket("wss://lk.local", identity, f"tok-{call_id}-{identity}", "2099-01-01T00:00:00Z")

    async def report_participant_left(self, call_id: str, handle: str) -> None:
        del call_id, handle

    async def post_transcript(self, call_id: str, payload: TranscriptPayload) -> None:
        del call_id
        self.transcripts.append(payload.to_dict())

    async def post_speech_report(self, call_id: str, speech_id: str, payload: SpeechReportPayload) -> None:
        del call_id, speech_id
        self.speech_reports.append(payload.to_dict())

    async def post_status(self, call_id: str, payload: VendorStatusPayload) -> None:
        del call_id
        self.status_reports.append(payload.to_dict())

    async def post_usage(self, call_id: str, payload: UsagePayload) -> None:
        del call_id
        self.usage_reports.append(payload.to_dict())


class _MiniPublisher:
    async def play_chunk(self, chunk: TtsChunk, cancel_event: asyncio.Event) -> int:
        del cancel_event
        return chunk.pcm_samples

    async def interrupt(self) -> None:
        pass

    async def close(self) -> None:
        pass


class _MiniRoom:
    def __init__(self) -> None:
        self._on_human_track: Callable[[HumanAudioTrack], None] | None = None
        self.ready = asyncio.Event()

    async def start(
        self,
        on_human_track: Callable[[HumanAudioTrack], None],
        on_human_left: Callable[[str], None],
    ) -> None:
        del on_human_left
        self._on_human_track = on_human_track
        self.ready.set()

    def inject_track(self, identity: str, handle: str, frames: AsyncIterator[bytes]) -> None:
        assert self._on_human_track is not None
        self._on_human_track(HumanAudioTrack(identity=identity, handle=handle, frames=frames))

    async def connect_agent(self, agent_id: str, ticket: HubTicket) -> _MiniPublisher:
        del agent_id, ticket
        return _MiniPublisher()

    async def disconnect_agent(self, agent_id: str) -> None:
        del agent_id

    async def close(self) -> None:
        pass


class _MiniRoomFactory:
    def __init__(self) -> None:
        self.room = _MiniRoom()

    async def open_call_room(self, call: HubCall, worker_ticket: HubTicket) -> _MiniRoom:
        del call, worker_ticket
        return self.room


class LocalVendorsTests(unittest.TestCase):
    def test_pcm16_helpers_round_trip_clip_and_handle_odd_bytes(self) -> None:
        raw = _tone_pcm16(4, amplitude=16_384) + b"\x7f"
        self.assertAlmostEqual(pcm16_rms(raw), 0.5, places=3)
        self.assertEqual(pcm16_rms(_silence_pcm16(10)), 0.0)
        floats = pcm16_to_float32(raw)
        self.assertEqual(len(floats), 4)
        self.assertAlmostEqual(floats[0], 0.5, places=3)
        clipped = float32_to_pcm16_bytes([-2.0, -0.5, 0.0, 0.5, 2.0])
        out = array.array("h")
        out.frombytes(clipped)
        if sys.byteorder != "little":
            out.byteswap()
        self.assertEqual(list(out), [-32767, -16383, 0, 16383, 32767])

    def test_split_sentences_keeps_punctuation_and_merges_tiny_fragments(self) -> None:
        self.assertEqual(
            split_sentences(
                "First sentence done. Ok. Second sentence is longer! Third longer line?\nFourth sentence here."
            ),
            [
                "First sentence done. Ok.",
                "Second sentence is longer!",
                "Third longer line?",
                "Fourth sentence here.",
            ],
        )
        self.assertEqual(split_sentences("   "), [])

    def test_extract_whisper_text_filters_silence_hallucinations(self) -> None:
        result = {
            "text": "Thank you. Let's check bridge-dispatch.",
            "segments": [
                {"text": "Thank you.", "no_speech_prob": 0.9, "avg_logprob": -1.5},
                {"text": "Let's check bridge-dispatch.", "no_speech_prob": 0.1, "avg_logprob": -0.2},
            ],
        }
        self.assertEqual(
            extract_whisper_text(result, no_speech_threshold=0.6),
            "Let's check bridge-dispatch.",
        )

    def test_mlx_whisper_ignores_silence_and_emits_partial_then_final(self) -> None:
        calls: list[dict[str, Any]] = []

        def fake_transcribe(audio: Any, **kwargs: Any) -> dict[str, Any]:
            calls.append({"samples": len(audio), "kwargs": kwargs})
            if len(calls) == 1:
                return {"text": "Check neon"}
            return {
                "segments": [
                    {"text": "Check neon-mac and opus-mac.", "no_speech_prob": 0.05, "avg_logprob": -0.2}
                ]
            }

        cfg = LocalSttConfig(
            model="mlx-community/whisper-large-v3-turbo",
            sample_rate_hz=1_000,
            initial_prompt="opus-mac, neon-mac, bridge-dispatch",
            min_utterance_secs=0.1,
            partial_interval_secs=0.2,
            silence_finalize_secs=0.2,
            max_utterance_secs=5.0,
            pre_roll_secs=0.05,
        )
        stt = MlxWhisperSttProvider(cfg, transcribe_fn=fake_transcribe)
        try:
            frames = [
                _silence_pcm16(100),  # pre-roll keeps 50ms
                _tone_pcm16(120),  # 50 + 120 = 170ms total (120ms voiced)
                _tone_pcm16(100),  # 270ms total -> partial
                _silence_pcm16(100),  # trailing silence 100ms
                _silence_pcm16(120),  # trailing silence 220ms -> final
            ]

            async def _run() -> list[Any]:
                return [
                    delta
                    async for delta in stt.transcribe(
                        "call-1", "user:zane", "human", _iter_frames(frames, delay_secs=0.01)
                    )
                ]

            deltas = asyncio.run(_run())
            self.assertEqual(len(deltas), 2)
            self.assertFalse(deltas[0].is_final)
            self.assertEqual(deltas[0].text, "Check neon")
            self.assertTrue(deltas[1].is_final)
            self.assertEqual(deltas[1].text, "Check neon-mac and opus-mac.")
            self.assertLess(deltas[0].seq, deltas[1].seq)
            self.assertEqual(calls[0]["samples"], 270)
            self.assertEqual(calls[0]["kwargs"]["initial_prompt"], "opus-mac, neon-mac, bridge-dispatch")
            self.assertFalse(calls[0]["kwargs"]["condition_on_previous_text"])
            self.assertEqual(calls[0]["kwargs"]["language"], "en")
        finally:
            stt.close()

    def test_mlx_whisper_rejects_short_click_and_skips_trailing_silence_partials(self) -> None:
        calls: list[int] = []

        def fake_transcribe(audio: Any, **kwargs: Any) -> dict[str, Any]:
            del kwargs
            calls.append(len(audio))
            return {"text": "real speech"}

        cfg = LocalSttConfig(
            sample_rate_hz=1_000,
            min_utterance_secs=0.25,
            partial_interval_secs=0.1,
            silence_finalize_secs=0.6,
            max_utterance_secs=5.0,
            pre_roll_secs=0.0,
        )
        stt = MlxWhisperSttProvider(cfg, transcribe_fn=fake_transcribe)
        try:
            # Single 10 ms loud click followed by silence must trigger ZERO Whisper calls.
            click_frames = [_tone_pcm16(10)] + [_silence_pcm16(50) for _ in range(15)]

            async def _run(frames: list[bytes]) -> list[Any]:
                return [
                    d async for d in stt.transcribe("call-1", "user:zane", "human", _iter_frames(frames))
                ]

            self.assertEqual(asyncio.run(_run(click_frames)), [])
            self.assertEqual(calls, [])

            # Voiced segment (260ms) followed by 650ms of trailing silence (no partial during tail).
            voiced_tail_frames = [
                _tone_pcm16(260),
                _silence_pcm16(150),
                _silence_pcm16(150),
                _silence_pcm16(150),
                _silence_pcm16(200),
            ]
            deltas = asyncio.run(_run(voiced_tail_frames))
            # Only the voiced frame could schedule a partial, then the single final fires.
            self.assertEqual(len(calls), 2)
            self.assertTrue(deltas[-1].is_final)
            self.assertEqual(deltas[-1].text, "real speech")
        finally:
            stt.close()

    def test_mlx_whisper_clears_stale_partial_and_flushes_eof_and_max_len(self) -> None:
        responses = iter(
            [
                {"text": "partial ghost"},
                {"segments": [{"text": "Thank you.", "no_speech_prob": 0.95, "avg_logprob": -1.8}]},
                {"text": "long monologue part one"},
                {"text": "trailing"},
                {"text": "trailing tail"},
            ]
        )

        def fake_transcribe(audio: Any, **kwargs: Any) -> dict[str, Any]:
            del audio, kwargs
            return next(responses)

        cfg = LocalSttConfig(
            sample_rate_hz=1_000,
            min_utterance_secs=0.1,
            partial_interval_secs=0.15,
            silence_finalize_secs=0.2,
            max_utterance_secs=0.5,
            pre_roll_secs=0.0,
        )
        stt = MlxWhisperSttProvider(cfg, transcribe_fn=fake_transcribe)
        try:
            frames = [
                _tone_pcm16(200),  # partial ghost
                _silence_pcm16(250),  # hallucination filtered -> empty final clears caption
                _tone_pcm16(520),  # hits max_utterance_secs -> forced final
                _tone_pcm16(200),  # partial, then EOF flush -> trailing final
            ]

            async def _run() -> list[Any]:
                return [
                    delta
                    async for delta in stt.transcribe(
                        "call-1", "user:zane", "human", _iter_frames(frames, delay_secs=0.015)
                    )
                ]

            deltas = asyncio.run(_run())
            self.assertEqual(
                [(d.text, d.is_final) for d in deltas],
                [
                    ("partial ghost", False),
                    ("", True),
                    ("long monologue part one", True),
                    ("trailing", False),
                    ("trailing tail", True),
                ],
            )
        finally:
            stt.close()

    def test_default_minimum_keeps_a_short_word_and_logs_a_discarded_click(self) -> None:
        calls: list[int] = []

        def fake_transcribe(audio: Any, **kwargs: Any) -> dict[str, Any]:
            del kwargs
            calls.append(len(audio))
            return {"text": "stop"}

        stt = MlxWhisperSttProvider(LocalSttConfig(), transcribe_fn=fake_transcribe)
        silence = [_silence_pcm16(160) for _ in range(100)]  # 1 s of 10 ms frames at 16 kHz
        try:

            async def _run(voiced_frames: int) -> list[Any]:
                frames = [_tone_pcm16(160) for _ in range(voiced_frames)] + silence
                return [d async for d in stt.transcribe("call-1", "user:zane", "human", _iter_frames(frames))]

            with self.assertLogs("bridge_voice_worker.local", level="DEBUG") as logs:
                self.assertEqual(asyncio.run(_run(1)), [])  # single 10 ms click
            self.assertEqual(calls, [])
            self.assertEqual(len(logs.records), 1)
            self.assertIn("discarding utterance from user:zane", logs.output[0])

            deltas = asyncio.run(_run(20))  # 0.2 s word
            self.assertEqual([(d.text, d.is_final) for d in deltas], [("stop", True)])
        finally:
            stt.close()

    def test_short_tail_after_max_length_split_is_transcribed(self) -> None:
        calls: list[int] = []

        def fake_transcribe(audio: Any, **kwargs: Any) -> dict[str, Any]:
            del kwargs
            calls.append(len(audio))
            return {"text": f"len={len(audio)}"}

        cfg = LocalSttConfig(
            sample_rate_hz=1_000,
            min_utterance_secs=0.25,
            partial_interval_secs=5.0,
            silence_finalize_secs=0.3,
            max_utterance_secs=1.0,
            pre_roll_secs=0.0,
        )
        stt = MlxWhisperSttProvider(cfg, transcribe_fn=fake_transcribe)

        async def _run(frames: list[bytes]) -> list[str]:
            return [d.text async for d in stt.transcribe("call-1", "user:zane", "human", _iter_frames(frames))]

        long_speech = [_tone_pcm16(100) for _ in range(10)]
        silence = [_silence_pcm16(100) for _ in range(5)]
        click = [_tone_pcm16(10)]
        try:
            # 0.1 s of speech left over after the split, ended by silence and then by EOF.
            tail = [_tone_pcm16(100)]
            self.assertEqual(asyncio.run(_run(long_speech + tail + silence)), ["len=1000", "len=400"])
            self.assertEqual(asyncio.run(_run(long_speech + tail)), ["len=1000", "len=100"])

            # A split followed only by silence sends nothing more, and the next click is
            # measured against the minimum again.
            calls.clear()
            self.assertEqual(asyncio.run(_run(long_speech + silence + click + silence)), ["len=1000"])
            self.assertEqual(calls, [1_000])
        finally:
            stt.close()

    def test_min_utterance_secs_reads_env(self) -> None:
        with mock.patch.dict(os.environ, {"BRIDGE_STT_MIN_UTTERANCE_SECS": "0.4"}):
            self.assertEqual(LocalSttConfig.from_env().min_utterance_secs, 0.4)
        with mock.patch.dict(os.environ, {"BRIDGE_STT_MIN_UTTERANCE_SECS": ""}):
            self.assertEqual(LocalSttConfig.from_env().min_utterance_secs, LocalSttConfig().min_utterance_secs)
        with mock.patch.dict(
            os.environ,
            {
                "BRIDGE_STT_VAD_RMS_THRESHOLD": "0.025",
                "BRIDGE_STT_ACTIVE_SPEECH_VAD_MULTIPLIER": "1.8",
            },
        ):
            cfg = LocalSttConfig.from_env()
            self.assertEqual(cfg.vad_rms_threshold, 0.025)
            self.assertEqual(cfg.active_speech_vad_multiplier, 1.8)
        with self.assertRaises(ValueError):
            LocalSttConfig(active_speech_vad_multiplier=0.8)

    def test_active_speech_vad_multiplier_applies_only_to_speaking_call(self) -> None:
        calls: list[str] = []

        def fake_transcribe(audio: Any, **kwargs: Any) -> dict[str, Any]:
            del kwargs
            calls.append(f"len={len(audio)}")
            return {"text": "speech"}

        cfg = LocalSttConfig(
            sample_rate_hz=1_000,
            vad_rms_threshold=0.02,
            active_speech_vad_multiplier=2.0,  # 0.04 while speaking
            min_utterance_secs=0.1,
            partial_interval_secs=5.0,
            silence_finalize_secs=0.2,
            max_utterance_secs=5.0,
            pre_roll_secs=0.0,
        )
        stt = MlxWhisperSttProvider(cfg, transcribe_fn=fake_transcribe)
        try:
            # amplitude 983 -> RMS ~0.030 (above 0.02 idle threshold, below 0.04 speaking threshold).
            weak_bleed = [_tone_pcm16(150, amplitude=983), _silence_pcm16(250)]
            # amplitude 2000 -> RMS ~0.061 (above 0.04 speaking threshold).
            loud_human = [_tone_pcm16(150, amplitude=2_000), _silence_pcm16(250)]

            async def _run(call_id: str, frames: list[bytes]) -> list[str]:
                return [
                    d.text async for d in stt.transcribe(call_id, "user:zane", "human", _iter_frames(frames))
                ]

            stt.set_call_speaking("call-a", True)
            self.assertEqual(asyncio.run(_run("call-a", weak_bleed)), [])
            self.assertEqual(calls, [])
            # Another call is unaffected by call-a speaking.
            self.assertEqual(asyncio.run(_run("call-b", weak_bleed)), ["speech"])
            # Loud human speech still breaks through on call-a.
            self.assertEqual(asyncio.run(_run("call-a", loud_human)), ["speech"])
            # After call-a stops speaking, normal quiet speech triggers again.
            stt.set_call_speaking("call-a", False)
            self.assertEqual(asyncio.run(_run("call-a", weak_bleed)), ["speech"])
        finally:
            stt.close()

    def test_mlx_whisper_records_voiced_onset_ms_on_partial_and_final_deltas(self) -> None:
        now = [100.0]

        def fake_transcribe(audio: Any, **kwargs: Any) -> dict[str, Any]:
            del audio, kwargs
            return {"text": "ship it"}

        cfg = LocalSttConfig(
            sample_rate_hz=1_000,
            vad_rms_threshold=0.02,
            min_utterance_secs=0.1,
            partial_interval_secs=0.1,
            silence_finalize_secs=0.2,
            max_utterance_secs=0.5,
            pre_roll_secs=0.2,
        )
        stt = MlxWhisperSttProvider(cfg, transcribe_fn=fake_transcribe, clock_ms=lambda: now[0])
        try:
            steps = [
                (100.0, _silence_pcm16(100)),  # pre-roll at t=100 (must NOT become onset)
                (1250.0, _tone_pcm16(150, amplitude=2_000)),  # first voiced frame at t=1250
                (1400.0, _tone_pcm16(150, amplitude=2_000)),  # triggers partial
                (1600.0, _silence_pcm16(250)),  # finalizes utterance at t=1600
                (4000.0, _tone_pcm16(300, amplitude=2_000)),  # max-length split part 1 at t=4000
                (4400.0, _tone_pcm16(300, amplitude=2_000)),  # triggers split; continuation onset=4400
                (4550.0, _tone_pcm16(150, amplitude=2_000)),  # voiced audio in continuation segment
                (4700.0, _silence_pcm16(250)),  # finalizes continuation segment
            ]

            async def _frames() -> AsyncIterator[bytes]:
                for ts, pcm in steps:
                    now[0] = ts
                    yield pcm
                    await asyncio.sleep(0)

            async def _collect() -> list[TranscriptDelta]:
                return [
                    d
                    async for d in stt.transcribe("call-1", "user:zane", "human", _frames())
                ]

            deltas = asyncio.run(_collect())
            finals = [d for d in deltas if d.is_final]
            self.assertEqual(len(finals), 3)
            # First utterance keeps voiced onset (1250), not pre-roll (100) and not post-Whisper time.
            self.assertEqual(finals[0].onset_ms, 1250.0)
            self.assertEqual(finals[1].onset_ms, 4000.0)
            self.assertEqual(finals[2].onset_ms, 4400.0)
            for partial in [d for d in deltas if not d.is_final]:
                self.assertIn(partial.onset_ms, (1250.0, 4000.0, 4400.0))
        finally:
            stt.close()

    def test_worker_echo_barge_in_env_config_fails_fast_on_invalid_values(self) -> None:
        from bridge_voice_worker.worker import _load_echo_barge_in_config

        with mock.patch.dict(
            os.environ,
            {
                "BRIDGE_ECHO_TAIL_WINDOW_MS": "3000",
                "BRIDGE_ECHO_ONSET_TAIL_WINDOW_MS": "500",
                "BRIDGE_ECHO_CUTOFF_CUSHION_WORDS": "4",
                "BRIDGE_BARGE_IN_MIN_PARTIAL_TOKENS": "4",
                "BRIDGE_BARGE_IN_MIN_FINAL_TOKENS": "3",
            },
        ):
            self.assertEqual(
                _load_echo_barge_in_config(),
                {
                    "echo_tail_window_ms": 3000.0,
                    "echo_onset_tail_window_ms": 500.0,
                    "echo_cutoff_cushion_words": 4,
                    "barge_in_min_partial_tokens": 4,
                    "barge_in_min_final_tokens": 3,
                },
            )
        with mock.patch.dict(os.environ, {"BRIDGE_ECHO_TAIL_WINDOW_MS": "-1"}):
            with self.assertRaises(ValueError):
                _load_echo_barge_in_config()
        with mock.patch.dict(os.environ, {"BRIDGE_ECHO_ONSET_TAIL_WINDOW_MS": "-1"}):
            with self.assertRaises(ValueError):
                _load_echo_barge_in_config()
        stderr = io.StringIO()
        with (
            mock.patch.dict(os.environ, {"BRIDGE_BARGE_IN_MIN_PARTIAL_TOKENS": "0"}),
            contextlib.redirect_stderr(stderr),
        ):
            code = asyncio.run(
                _run_hub_worker(
                    "http://127.0.0.1:4100",
                    WORKER_SECRET,
                    voice_map={},
                    default_voice_id="default",
                    fake_vendors=True,
                )
            )
        self.assertEqual(code, 2)
        self.assertIn("BRIDGE_BARGE_IN_MIN_PARTIAL_TOKENS", stderr.getvalue())

    def test_worker_exits_cleanly_when_model_warmup_raises_oserror(self) -> None:
        def failing_download(*_args: Any, **_kwargs: Any) -> dict[str, Any]:
            raise ConnectionError("connection reset while downloading")

        fake_mlx = mock.Mock(transcribe=failing_download)
        stderr = io.StringIO()
        module = "bridge_voice_worker.local_vendors"
        with (
            mock.patch(f"{module}._import_numpy", return_value=None),
            mock.patch(f"{module}._import_mlx_whisper", return_value=fake_mlx),
            contextlib.redirect_stderr(stderr),
        ):
            code = asyncio.run(
                _run_hub_worker(
                    "http://127.0.0.1:4100",
                    WORKER_SECRET,
                    voice_map={},
                    default_voice_id="default",
                    fake_vendors=False,
                )
            )
        self.assertEqual(code, 2)
        self.assertIn("Failed to load the local speech models", stderr.getvalue())
        self.assertIn("ConnectionError: connection reset while downloading", stderr.getvalue())

    def test_worker_exits_cleanly_on_httpx_download_error(self) -> None:
        class FakeHttpError(Exception):
            pass

        def failing_loader(_stt: LocalSttConfig, _tts: LocalTtsConfig) -> tuple[Any, Any]:
            raise FakeHttpError("peer closed connection")

        stderr = io.StringIO()
        with (
            mock.patch.dict(sys.modules, {"httpx": mock.Mock(HTTPError=FakeHttpError)}),
            contextlib.redirect_stderr(stderr),
        ):
            code = asyncio.run(
                _run_hub_worker(
                    "http://127.0.0.1:4100",
                    WORKER_SECRET,
                    voice_map={},
                    default_voice_id="default",
                    fake_vendors=False,
                    provider_loader=failing_loader,
                )
            )
        self.assertEqual(code, 2)
        self.assertIn("peer closed connection", stderr.getvalue())

    def test_mlx_whisper_executor_stays_serialized_across_cancellation(self) -> None:
        active = 0
        max_active = 0
        started_first = threading.Event()
        guard = threading.Lock()

        def fake_transcribe(audio: Any, **kwargs: Any) -> dict[str, Any]:
            nonlocal active, max_active
            del audio, kwargs
            with guard:
                active += 1
                max_active = max(max_active, active)
                started_first.set()
            time.sleep(0.08)
            with guard:
                active -= 1
            return {"text": "ok"}

        stt = MlxWhisperSttProvider(
            LocalSttConfig(sample_rate_hz=1_000, min_utterance_secs=0.05),
            transcribe_fn=fake_transcribe,
        )
        try:
            async def _run() -> str:
                task1 = asyncio.create_task(stt.transcribe_pcm16(_tone_pcm16(100)))
                await _wait_until(started_first.is_set)
                task1.cancel()
                with contextlib.suppress(asyncio.CancelledError):
                    await task1
                return await stt.transcribe_pcm16(_tone_pcm16(100))

            self.assertEqual(asyncio.run(_run()), "ok")
            self.assertEqual(max_active, 1)
        finally:
            stt.close()

    def test_slow_mlx_whisper_through_runtime_drops_zero_speech_samples(self) -> None:
        # Repro for review finding #1: 4.0s of 10ms frames (400 frames >> runtime queue of 64)
        # while Whisper takes 0.9s per call must still deliver the FULL 4.0s buffer on final.
        sample_rate = 1_000
        seen_samples: list[int] = []

        def slow_transcribe(audio: Any, **kwargs: Any) -> dict[str, Any]:
            del kwargs
            seen_samples.append(len(audio))
            time.sleep(0.9)
            return {"text": f"len={len(audio)}"}

        stt = MlxWhisperSttProvider(
            LocalSttConfig(
                sample_rate_hz=sample_rate,
                min_utterance_secs=0.2,
                partial_interval_secs=0.5,
                silence_finalize_secs=0.3,
                max_utterance_secs=10.0,
                pre_roll_secs=0.0,
            ),
            transcribe_fn=slow_transcribe,
        )
        hub = _MiniHub()
        rooms = _MiniRoomFactory()
        cfg = VoiceWorkerConfig(hub_url="http://127.0.0.1:4100", worker_token=WORKER_SECRET)

        async def _run() -> None:
            runtime = VoiceWorkerRuntime(cfg, hub, rooms, stt, FakeTtsProvider())  # type: ignore[arg-type]
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(rooms.room.ready.is_set)
                # 400 x 10ms voiced frames (4,000 samples) + 40 x 10ms silence frames (400 samples).
                frames = [_tone_pcm16(10) for _ in range(400)] + [_silence_pcm16(10) for _ in range(40)]
                rooms.room.inject_track("user:zane", "zane", _iter_frames(frames, delay_secs=0.001))
                await _wait_until(lambda: any(t["final"] for t in hub.transcripts), timeout_secs=6.0)
            finally:
                stop.set()
                await task
                stt.close()

        asyncio.run(_run())
        finals = [t for t in hub.transcripts if t["final"]]
        self.assertEqual(len(finals), 1)
        # 4000 voiced samples + 300 trailing silence samples finalized = 4300 samples (no drop!).
        self.assertEqual(max(seen_samples), 4_300)
        self.assertEqual(finals[0]["text"], "len=4300")
        stt_secs = sum(u["audio_seconds"] for u in hub.usage_reports if u["kind"] == "stt")
        self.assertAlmostEqual(stt_secs, 4.4, places=6)
        self.assertTrue(all(u["cost_usd"] == 0.0 for u in hub.usage_reports))

        # Also verify two concurrent speakers at 0.5s inference each drop zero speech samples.
        seen_by_speaker: list[int] = []
        active = 0
        max_active = 0
        guard = threading.Lock()

        def slow_dual(audio: Any, **kwargs: Any) -> dict[str, Any]:
            nonlocal active, max_active
            del kwargs
            with guard:
                active += 1
                max_active = max(max_active, active)
                seen_by_speaker.append(len(audio))
            time.sleep(0.5)
            with guard:
                active -= 1
            return {"text": f"len={len(audio)}"}

        hub_dual = _MiniHub()
        hub_dual._call["participants"].append(
            {"handle": "alex", "kind": "human", "joined_at": "2026-12-30T06:00:00Z", "left_at": None}
        )
        rooms_dual = _MiniRoomFactory()
        stt_dual = MlxWhisperSttProvider(
            LocalSttConfig(
                sample_rate_hz=sample_rate,
                min_utterance_secs=0.2,
                partial_interval_secs=0.5,
                silence_finalize_secs=0.3,
                max_utterance_secs=10.0,
                pre_roll_secs=0.0,
            ),
            transcribe_fn=slow_dual,
        )

        async def _run_dual() -> None:
            runtime = VoiceWorkerRuntime(cfg, hub_dual, rooms_dual, stt_dual, FakeTtsProvider())  # type: ignore[arg-type]
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(rooms_dual.room.ready.is_set)
                frames_a = [_tone_pcm16(10) for _ in range(400)] + [_silence_pcm16(10) for _ in range(40)]
                frames_b = [_tone_pcm16(10) for _ in range(400)] + [_silence_pcm16(10) for _ in range(40)]
                rooms_dual.room.inject_track("user:zane", "zane", _iter_frames(frames_a, delay_secs=0.001))
                rooms_dual.room.inject_track("user:alex", "alex", _iter_frames(frames_b, delay_secs=0.001))
                await _wait_until(
                    lambda: sum(1 for t in hub_dual.transcripts if t["final"]) == 2,
                    timeout_secs=8.0,
                )
            finally:
                stop.set()
                await task
                stt_dual.close()

        asyncio.run(_run_dual())
        self.assertEqual(max_active, 1)
        finals_dual = sorted(t["text"] for t in hub_dual.transcripts if t["final"])
        self.assertEqual(finals_dual, ["len=4300", "len=4300"])
        dual_stt_secs = sum(u["audio_seconds"] for u in hub_dual.usage_reports if u["kind"] == "stt")
        self.assertAlmostEqual(dual_stt_secs, 8.8, places=6)
        self.assertTrue(all(u["cost_usd"] == 0.0 for u in hub_dual.usage_reports))

    def test_runtime_clears_stale_partial_on_empty_and_echo_suppressed_final(self) -> None:
        class _ScriptedStt:
            def __init__(self, deltas: list[TranscriptDelta]) -> None:
                self._deltas = deltas

            async def transcribe(
                self,
                call_id: str,
                speaker_id: str,
                speaker_kind: str,
                audio_frames: AsyncIterator[bytes],
            ) -> AsyncIterator[TranscriptDelta]:
                del call_id, speaker_id, speaker_kind
                async for _ in audio_frames:
                    for delta in self._deltas:
                        yield delta
                    return

        # Case 1: empty final clears previously posted partial with the same utterance_id.
        hub1 = _MiniHub()
        rooms1 = _MiniRoomFactory()
        stt1 = _ScriptedStt(
            [
                TranscriptDelta("call-1", "user:zane", "human", "ghost caption", False, 1),
                TranscriptDelta("call-1", "user:zane", "human", "", True, 2),
            ]
        )
        cfg = VoiceWorkerConfig(hub_url="http://127.0.0.1:4100", worker_token=WORKER_SECRET)

        async def _run_case(hub: _MiniHub, rooms: _MiniRoomFactory, stt: Any, echo_text: str | None) -> None:
            runtime = VoiceWorkerRuntime(cfg, hub, rooms, stt, FakeTtsProvider())  # type: ignore[arg-type]
            if echo_text is not None:
                runtime._echo_guard.begin_speech("call-1", "sp-1", echo_text)
            stop = asyncio.Event()
            task = asyncio.create_task(runtime.run(stop))
            try:
                await _wait_until(rooms.room.ready.is_set)
                rooms.room.inject_track("user:zane", "zane", _iter_frames([b"\x00\x00"]))
                await _wait_until(lambda: len(hub.transcripts) >= 2)
            finally:
                stop.set()
                await task

        asyncio.run(_run_case(hub1, rooms1, stt1, None))
        self.assertEqual(len(hub1.transcripts), 2)
        self.assertEqual(hub1.transcripts[0]["text"], "ghost caption")
        self.assertFalse(hub1.transcripts[0]["final"])
        self.assertEqual(hub1.transcripts[1]["text"], "")
        self.assertTrue(hub1.transcripts[1]["final"])
        self.assertEqual(hub1.transcripts[0]["utterance_id"], hub1.transcripts[1]["utterance_id"])

        # Case 2: echo-suppressed final clears previously posted partial with the same utterance_id.
        hub2 = _MiniHub()
        rooms2 = _MiniRoomFactory()
        stt2 = _ScriptedStt(
            [
                TranscriptDelta("call-1", "user:zane", "human", "alpha beta", False, 1),
                TranscriptDelta("call-1", "user:zane", "human", "alpha beta gamma delta", True, 2),
            ]
        )
        # First partial "alpha beta" is held if it matches, so start with a non-matching partial.
        stt2 = _ScriptedStt(
            [
                TranscriptDelta("call-1", "user:zane", "human", "wait alpha", False, 1),
                TranscriptDelta("call-1", "user:zane", "human", "alpha beta gamma delta", True, 2),
            ]
        )
        asyncio.run(_run_case(hub2, rooms2, stt2, "alpha beta gamma delta epsilon"))
        self.assertEqual(len(hub2.transcripts), 2)
        self.assertEqual(hub2.transcripts[0]["text"], "wait alpha")
        self.assertEqual(hub2.transcripts[1]["text"], "")
        self.assertTrue(hub2.transcripts[1]["final"])
        self.assertEqual(hub2.transcripts[0]["utterance_id"], hub2.transcripts[1]["utterance_id"])

    def test_kokoro_sentence_split_serializes_cancel_and_reports_estimated_cutoff(self) -> None:
        active = 0
        max_active = 0
        started_first = threading.Event()
        guard = threading.Lock()
        seen_sentences: list[tuple[str, str]] = []

        class SentenceKokoro:
            def get_voices(self) -> list[str]:
                return ["af_heart", "am_michael"]

            def create(self, text: str, *, voice: str, speed: float, lang: str) -> tuple[list[float], int]:
                nonlocal active, max_active
                del speed, lang
                with guard:
                    active += 1
                    max_active = max(max_active, active)
                    seen_sentences.append((voice, text))
                    started_first.set()
                time.sleep(0.05)
                with guard:
                    active -= 1
                # 600 samples at 1 kHz = 600ms -> three 200ms sub-chunks.
                return ([0.25] * 600, 1_000)

        cfg = LocalTtsConfig(sample_rate_hz=1_000, chunk_samples=200)
        tts = KokoroOnnxTtsProvider(cfg, kokoro=SentenceKokoro())
        try:
            req = SpeakRequest(
                call_id="c1",
                utterance_id="u1",
                agent_id="neon-mac",
                voice_id="am_michael",
                masked_text="First sentence right here. Second sentence should never run.",
            )
            res = asyncio.run(speak_with_cutoff(tts, req, asyncio.Event(), play_chunks_limit=2))
            self.assertTrue(res.interrupted)
            self.assertEqual(res.timing_source, "estimated")
            self.assertEqual(res.played_ms, 400.0)
            self.assertEqual(res.unplayed_ms, 200.0)
            self.assertEqual(seen_sentences, [("am_michael", "First sentence right here.")])
            self.assertEqual(tts.synthesized_chars, len("First sentence right here."))

            async def _collect_chunk_chars() -> list[int]:
                chunks = [
                    c
                    async for c in tts.synthesize_stream(
                        "One. Two words here.", "af_heart", asyncio.Event()
                    )
                ]
                return [c.chars_synthesized for c in chunks]

            chunk_chars = asyncio.run(_collect_chunk_chars())
            self.assertEqual(chunk_chars, [len("One."), 0, 0, len("Two words here."), 0, 0])
            self.assertEqual(sum(chunk_chars), len("One.") + len("Two words here."))

            # Cancelling one synthesis mid-flight and starting another must stay serialized.
            async def _overlap_check() -> list[TtsChunk]:
                cancel = asyncio.Event()
                started_first.clear()
                gen1 = tts.synthesize_stream("One long sentence here.", "af_heart", cancel)
                task1 = asyncio.create_task(gen1.__anext__())
                await _wait_until(started_first.is_set)
                cancel.set()
                task1.cancel()
                with contextlib.suppress(asyncio.CancelledError, StopAsyncIteration):
                    await task1
                return [c async for c in tts.synthesize_stream("Next reply.", "af_heart", asyncio.Event())]

            chunks = asyncio.run(_overlap_check())
            self.assertEqual([c.pcm_samples for c in chunks], [200, 200, 200])
            self.assertEqual(max_active, 1)
        finally:
            tts.close()

    def test_kokoro_create_stream_fallback_closes_on_cancel(self) -> None:
        closed = False

        class StreamOnlyKokoro:
            def get_voices(self) -> list[str]:
                return ["af_heart", "am_michael"]

            def create_stream(
                self, *, text: str, voice: str, speed: float, lang: str
            ) -> AsyncIterator[tuple[list[float], int]]:
                del text, voice, speed, lang

                async def _gen() -> AsyncIterator[tuple[list[float], int]]:
                    nonlocal closed
                    try:
                        yield ([0.25] * 600, 1_000)
                        yield ([0.5] * 600, 1_000)
                    finally:
                        closed = True

                return _gen()

        tts = KokoroOnnxTtsProvider(LocalTtsConfig(sample_rate_hz=1_000, chunk_samples=200), kokoro=StreamOnlyKokoro())
        try:
            req = SpeakRequest(
                call_id="c1",
                utterance_id="u2",
                agent_id="opus-mac",
                voice_id="default",
                masked_text="alpha beta gamma delta",
            )
            res = asyncio.run(speak_with_cutoff(tts, req, asyncio.Event(), play_chunks_limit=1))
            self.assertTrue(closed)
            self.assertTrue(res.interrupted)
            self.assertEqual(res.played_ms, 200.0)
        finally:
            tts.close()

    def test_kokoro_create_stream_emits_chars_on_first_non_empty_chunk(self) -> None:
        class LeadingEmptyStreamKokoro:
            def get_voices(self) -> list[str]:
                return ["af_heart"]

            def create_stream(
                self, *, text: str, voice: str, speed: float, lang: str
            ) -> AsyncIterator[tuple[list[float], int]]:
                del text, voice, speed, lang

                async def _gen() -> AsyncIterator[tuple[list[float], int]]:
                    yield ([], 1_000)
                    yield ([0.25] * 400, 1_000)

                return _gen()

        tts = KokoroOnnxTtsProvider(
            LocalTtsConfig(sample_rate_hz=1_000, chunk_samples=200),
            kokoro=LeadingEmptyStreamKokoro(),
        )
        try:
            line = "alpha beta gamma"

            async def _collect() -> list[int]:
                return [
                    c.chars_synthesized
                    async for c in tts.synthesize_stream(line, "default", asyncio.Event())
                ]

            self.assertEqual(asyncio.run(_collect()), [len(line), 0])
            self.assertEqual(tts.synthesized_chars, len(line))
        finally:
            tts.close()

    def test_kokoro_missing_model_files_raise_actionable_error(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            cfg = LocalTtsConfig(
                model_path=str(Path(tmp) / "missing.onnx"),
                voices_path=str(Path(tmp) / "missing.bin"),
            )
            tts = KokoroOnnxTtsProvider(cfg, np_module=object())
            try:
                with self.assertRaises(RuntimeError) as ctx:
                    tts.ensure_ready()
                self.assertTrue(
                    "missing.onnx" in str(ctx.exception) or "kokoro-onnx is not installed" in str(ctx.exception)
                )
            finally:
                tts.close()

    def test_room_open_audio_stream_requests_16khz_and_refuses_rateless_fallback(self) -> None:
        calls: list[tuple[str, dict[str, Any]]] = []

        class FakeAudioStream:
            @staticmethod
            def from_track(**kwargs: Any) -> str:
                calls.append(("from_track", kwargs))
                return "stream-16k"

        class FakeRtc:
            AudioStream = FakeAudioStream

        out = _open_audio_stream(FakeRtc, "trk-1", sample_rate_hz=16_000, num_channels=1)
        self.assertEqual(out, "stream-16k")
        self.assertEqual(calls, [("from_track", {"track": "trk-1", "sample_rate": 16_000, "num_channels": 1})])

        class RatelessRtc:
            @staticmethod
            def AudioStream(track: Any) -> Any:  # noqa: N802
                return track

        with self.assertRaises(TypeError):
            _open_audio_stream(RatelessRtc, "trk-1", sample_rate_hz=16_000, num_channels=1)

    def test_worker_without_fake_vendors_validates_voices_and_fails_cleanly(self) -> None:
        loaded: list[tuple[LocalSttConfig, LocalTtsConfig]] = []

        def failing_loader(stt_cfg: LocalSttConfig, tts_cfg: LocalTtsConfig) -> tuple[Any, Any]:
            loaded.append((stt_cfg, tts_cfg))
            raise RuntimeError("mlx-whisper is not installed")

        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            code = asyncio.run(
                _run_hub_worker(
                    "http://127.0.0.1:4100",
                    WORKER_SECRET,
                    voice_map={},
                    default_voice_id="default",
                    fake_vendors=False,
                    provider_loader=failing_loader,
                )
            )
        self.assertEqual(code, 2)
        self.assertEqual(len(loaded), 1)
        self.assertIn("mlx-whisper is not installed", stderr.getvalue())
        self.assertEqual(DEFAULT_LOCAL_VOICE_MAP, {})

        # Bad mapped voice name fails at startup with exit 2 and names the bad voice.
        class BadVoiceKokoro:
            def get_voices(self) -> list[str]:
                return ["af_heart", "am_michael"]

        tts = KokoroOnnxTtsProvider(kokoro=BadVoiceKokoro())
        stt = MlxWhisperSttProvider(transcribe_fn=lambda *_a, **_k: {"text": ""})
        stderr2 = io.StringIO()
        with contextlib.redirect_stderr(stderr2):
            code2 = asyncio.run(
                _run_hub_worker(
                    "http://127.0.0.1:4100",
                    WORKER_SECRET,
                    voice_map={"claude-dev": "voice-invalid"},
                    default_voice_id="default",
                    fake_vendors=False,
                    provider_loader=lambda _s, _t: (stt, tts),
                )
            )
        self.assertEqual(code2, 2)
        self.assertIn("voice-invalid", stderr2.getvalue())


if __name__ == "__main__":
    unittest.main()
