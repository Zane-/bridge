#!/usr/bin/env python3
"""Hermetic unit tests for local mlx-whisper STT, kokoro-onnx TTS, and worker wiring."""

from __future__ import annotations

import array
import asyncio
import contextlib
import io
import sys
import tempfile
import threading
import time
import unittest
from collections.abc import AsyncIterator
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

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
)
from bridge_voice_worker.protocol import SpeakRequest  # noqa: E402
from bridge_voice_worker.room import _open_audio_stream  # noqa: E402
from bridge_voice_worker.worker import _run_hub_worker, speak_with_cutoff  # noqa: E402


def _tone_pcm16(samples: int, amplitude: int = 8_000) -> bytes:
    arr = array.array("h", [amplitude if i % 2 == 0 else -amplitude for i in range(samples)])
    if sys.byteorder != "little":
        arr.byteswap()
    return arr.tobytes()


def _silence_pcm16(samples: int) -> bytes:
    return b"\x00\x00" * samples


async def _iter_frames(frames: list[bytes]) -> AsyncIterator[bytes]:
    for frame in frames:
        yield frame
        await asyncio.sleep(0)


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

        frames = [
            _silence_pcm16(100),  # 100ms silence (pre-roll keeps 50ms)
            _tone_pcm16(120),  # voiced start -> 50 + 120 = 170ms
            _tone_pcm16(100),  # voiced -> 270ms (triggers partial >= 200ms)
            _silence_pcm16(100),  # trailing silence 100ms
            _silence_pcm16(120),  # trailing silence 220ms -> finalizes
        ]

        async def _run() -> list[Any]:
            return [
                delta
                async for delta in stt.transcribe("call-1", "user:zane", "human", _iter_frames(frames))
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

        frames = [
            _tone_pcm16(200),  # partial ghost
            _silence_pcm16(250),  # hallucination filtered -> empty final clears caption
            _tone_pcm16(520),  # hits max_utterance_secs -> forced final
            _tone_pcm16(200),  # partial, then EOF flush -> trailing final
        ]

        async def _run() -> list[Any]:
            return [
                delta
                async for delta in stt.transcribe("call-1", "user:zane", "human", _iter_frames(frames))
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

    def test_mlx_whisper_serializes_concurrent_speaker_calls(self) -> None:
        active = 0
        max_active = 0
        guard = threading.Lock()

        def fake_transcribe(audio: Any, **kwargs: Any) -> dict[str, Any]:
            nonlocal active, max_active
            del audio, kwargs
            with guard:
                active += 1
                max_active = max(max_active, active)
            time.sleep(0.03)
            with guard:
                active -= 1
            return {"text": "ok"}

        stt = MlxWhisperSttProvider(
            LocalSttConfig(sample_rate_hz=1_000, min_utterance_secs=0.05),
            transcribe_fn=fake_transcribe,
        )

        async def _run() -> list[str]:
            return await asyncio.gather(
                stt.transcribe_pcm16(_tone_pcm16(100)),
                stt.transcribe_pcm16(_tone_pcm16(100)),
                stt.transcribe_pcm16(_tone_pcm16(100)),
            )

        out = asyncio.run(_run())
        self.assertEqual(out, ["ok", "ok", "ok"])
        self.assertEqual(max_active, 1)

    def test_kokoro_streams_subchunks_cancels_cleanly_and_uses_estimated_cutoff(self) -> None:
        closed = False
        seen_calls: list[dict[str, Any]] = []

        class FakeKokoro:
            def get_voices(self) -> list[str]:
                return ["af_heart", "am_michael"]

            def create_stream(
                self, *, text: str, voice: str, speed: float, lang: str
            ) -> AsyncIterator[tuple[list[float], int]]:
                seen_calls.append({"text": text, "voice": voice, "speed": speed, "lang": lang})

                async def _gen() -> AsyncIterator[tuple[list[float], int]]:
                    nonlocal closed
                    try:
                        # 1000 samples at 1 kHz = 1000ms split into five 200ms sub-chunks.
                        yield ([0.25] * 1_000, 1_000)
                        yield ([0.5] * 1_000, 1_000)
                    finally:
                        closed = True

                return _gen()

        cfg = LocalTtsConfig(sample_rate_hz=1_000, chunk_samples=200)
        tts = KokoroOnnxTtsProvider(cfg, kokoro=FakeKokoro())
        req = SpeakRequest(
            call_id="c1",
            utterance_id="u1",
            agent_id="neon-mac",
            voice_id="am_michael",
            masked_text="alpha beta gamma delta epsilon zeta",
        )
        res = asyncio.run(speak_with_cutoff(tts, req, asyncio.Event(), play_chunks_limit=2))
        self.assertTrue(closed)
        self.assertTrue(res.interrupted)
        self.assertEqual(res.timing_source, "estimated")
        self.assertEqual(res.played_ms, 400.0)
        self.assertEqual(res.unplayed_ms, 200.0)
        self.assertEqual(seen_calls[0]["voice"], "am_michael")
        self.assertEqual(tts.synthesized_chars, len(req.masked_text))

    def test_kokoro_sync_fallback_and_voice_validation(self) -> None:
        class SyncOnlyKokoro:
            def get_voices(self) -> list[str]:
                return ["af_heart", "am_michael"]

            def create(self, text: str, *, voice: str, speed: float, lang: str) -> tuple[list[float], int]:
                del text, speed, lang
                return ([0.1] * 450, 1_000) if voice == "af_heart" else ([], 1_000)

        tts = KokoroOnnxTtsProvider(LocalTtsConfig(sample_rate_hz=1_000, chunk_samples=200), kokoro=SyncOnlyKokoro())

        async def _collect(voice: str) -> list[Any]:
            return [c async for c in tts.synthesize_stream("hello world", voice, asyncio.Event())]

        chunks = asyncio.run(_collect("default"))
        self.assertEqual([c.pcm_samples for c in chunks], [200, 200, 50])
        self.assertTrue(all(c.timings == () for c in chunks))
        with self.assertRaises(ValueError):
            asyncio.run(_collect("nonexistent_voice"))

    def test_kokoro_missing_model_files_raise_actionable_error(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            cfg = LocalTtsConfig(
                model_path=str(Path(tmp) / "missing.onnx"),
                voices_path=str(Path(tmp) / "missing.bin"),
            )
            tts = KokoroOnnxTtsProvider(cfg, np_module=object())
            with self.assertRaises(RuntimeError) as ctx:
                tts.ensure_ready()
            self.assertTrue(
                "missing.onnx" in str(ctx.exception) or "kokoro-onnx is not installed" in str(ctx.exception)
            )

    def test_room_open_audio_stream_requests_16khz_mono(self) -> None:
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

    def test_worker_without_fake_vendors_uses_local_loader_and_fails_cleanly_on_error(self) -> None:
        loaded: list[tuple[LocalSttConfig, LocalTtsConfig]] = []

        def failing_loader(stt_cfg: LocalSttConfig, tts_cfg: LocalTtsConfig) -> tuple[Any, Any]:
            loaded.append((stt_cfg, tts_cfg))
            raise RuntimeError("mlx-whisper is not installed")

        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            code = asyncio.run(
                _run_hub_worker(
                    "http://127.0.0.1:4100",
                    "w" * 32,
                    voice_map={},
                    default_voice_id="default",
                    fake_vendors=False,
                    provider_loader=failing_loader,
                )
            )
        self.assertEqual(code, 2)
        self.assertEqual(len(loaded), 1)
        self.assertIn("mlx-whisper is not installed", stderr.getvalue())
        self.assertNotEqual(DEFAULT_LOCAL_VOICE_MAP["opus-mac"], DEFAULT_LOCAL_VOICE_MAP["neon-mac"])


if __name__ == "__main__":
    unittest.main()
