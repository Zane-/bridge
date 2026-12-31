"""The voices the worker offers, the one it speaks in, and the samples it makes."""

from __future__ import annotations

import asyncio
import io
import json
import unittest
import wave

from bridge_voice_worker.hub_client import SseEvent
from bridge_voice_worker.protocol import parse_speak_event
from bridge_voice_worker.runtime import VoiceWorkerConfig, VoiceWorkerRuntime
from bridge_voice_worker.vendors import FakeSttProvider, FakeTtsProvider
from bridge_voice_worker.voices import build_catalog, synthesize_wav, voices_for_language

WORKER_SECRET = "worker-secret-for-tests-0123456789abcdef"
KOKORO = ["af_bella", "af_heart", "am_adam", "am_michael", "bf_emma", "bm_george", "jf_alpha"]


class _Hub:
    def __init__(self) -> None:
        self.voices: list[dict[str, object]] = []
        self.previews: list[tuple[str, bytes]] = []

    async def post_voices(self, catalog: dict[str, object]) -> None:
        self.voices.append(catalog)

    async def post_preview(self, preview_id: str, wav: bytes) -> None:
        self.previews.append((preview_id, wav))


class _NoRooms:
    def create_room(self) -> object:
        raise AssertionError("no call is running")


class _Untimed:
    """An engine that cannot list its voices."""


class _Broken(FakeTtsProvider):
    async def synthesize_stream(self, text, voice_id, cancel_event):
        raise ValueError("unknown voice")
        yield  # pragma: no cover


def _runtime(hub: _Hub, tts: object, voice_map: dict[str, str] | None = None) -> VoiceWorkerRuntime:
    config = VoiceWorkerConfig(
        hub_url="http://hub.local:4100", worker_token=WORKER_SECRET, voice_map=voice_map or {}
    )
    return VoiceWorkerRuntime(config, hub, _NoRooms(), FakeSttProvider(), tts)


async def _deliver(runtime: VoiceWorkerRuntime, name: str, data: object) -> None:
    await runtime._handle_sse_event(SseEvent(event=name, data=json.dumps(data)))
    await asyncio.gather(*list(runtime._bg_tasks))


class VoiceListTest(unittest.TestCase):
    def test_english_gets_english_voices_alternating_after_the_default(self) -> None:
        self.assertEqual(
            voices_for_language(KOKORO, "en-us", "af_heart"),
            ["af_heart", "am_adam", "af_bella", "am_michael", "bm_george", "bf_emma"],
        )

    def test_an_iterator_of_voices_gives_the_same_order(self) -> None:
        self.assertEqual(
            voices_for_language(iter(KOKORO), "en-us", "af_heart"),
            voices_for_language(KOKORO, "en-us", "af_heart"),
        )

    def test_other_languages_get_their_own_voices(self) -> None:
        self.assertEqual(voices_for_language(KOKORO, "ja", "af_heart"), ["af_heart", "jf_alpha"])

    def test_the_catalog_offers_what_the_settings_name(self) -> None:
        catalog = build_catalog(FakeTtsProvider(), {"claude-dev": "jf_alpha", "odd": "no such/voice"})
        self.assertEqual(
            catalog,
            {
                "voices": ["fake-a", "fake-b", "fake-c", "jf_alpha"],
                "agent_voices": {"claude-dev": "jf_alpha"},
            },
        )
        self.assertIsNone(build_catalog(_Untimed(), {}))


class SampleTest(unittest.TestCase):
    def test_a_sample_is_a_playable_wav(self) -> None:
        audio = asyncio.run(synthesize_wav(FakeTtsProvider(), "Hi there", "fake-a"))
        with wave.open(io.BytesIO(audio)) as wav:
            self.assertEqual((wav.getnchannels(), wav.getsampwidth()), (1, 2))
            self.assertEqual(wav.getframerate(), 24_000)
            self.assertEqual(wav.getnframes(), 12_000)

    def test_a_long_sample_is_cut(self) -> None:
        audio = asyncio.run(synthesize_wav(FakeTtsProvider(), "word " * 200, "fake-a"))
        with wave.open(io.BytesIO(audio)) as wav:
            self.assertEqual(wav.getnframes(), 24_000 * 20)


class RuntimeVoiceTest(unittest.TestCase):
    def test_a_snapshot_reports_the_voices_and_a_preview_is_sent_back(self) -> None:
        async def run() -> _Hub:
            hub = _Hub()
            runtime = _runtime(hub, FakeTtsProvider(), {"claude-dev": "fake-b"})
            await _deliver(runtime, "snapshot", {"calls": []})
            await _deliver(
                runtime, "preview_voice", {"preview_id": "p1", "voice_id": "fake-a", "text": "Hi"}
            )
            return hub

        hub = asyncio.run(run())
        self.assertEqual(hub.voices[0]["agent_voices"], {"claude-dev": "fake-b"})
        self.assertEqual(hub.previews[0][0], "p1")
        self.assertTrue(hub.previews[0][1].startswith(b"RIFF"))

    def test_a_sample_that_cannot_be_made_is_reported_empty(self) -> None:
        async def run() -> _Hub:
            hub = _Hub()
            await _deliver(
                _runtime(hub, _Broken()),
                "preview_voice",
                {"preview_id": "p2", "voice_id": "nope", "text": "Hi"},
            )
            return hub

        with self.assertLogs("bridge_voice_worker", level="WARNING"):
            hub = asyncio.run(run())
        self.assertEqual(hub.previews, [("p2", b"")])

    def test_speak_carries_the_hubs_voice(self) -> None:
        payload = {"speech_id": "s", "call_id": "c", "agent_id": "a", "text": "t"}
        self.assertIsNone(parse_speak_event(json.dumps(payload)).voice_id)
        named = parse_speak_event(json.dumps({**payload, "voice_id": "af_heart"}))
        self.assertEqual(named.voice_id, "af_heart")


if __name__ == "__main__":
    unittest.main()
