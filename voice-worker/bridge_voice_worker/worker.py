"""Bridge Voice Huddles sidecar entrypoint (LiveKit Agents 1.x adapter + hermetic self-test)."""

from __future__ import annotations

import argparse
import asyncio
import json
import sys
from typing import Any

from .playback import PlaybackCutoffTracker
from .protocol import (
    RouteRequest,
    SpeakRequest,
    SpeakResult,
    should_transcribe_track,
    validate_route_response,
)
from .vendors import FakeRouterProvider, FakeSttProvider, FakeTtsProvider, TtsProvider


async def speak_with_cutoff(
    tts: TtsProvider,
    req: SpeakRequest,
    cancel_event: asyncio.Event,
    play_chunks_limit: int | None = None,
) -> SpeakResult:
    """Stream synthesis strictly on call-on, stopping cleanly on ``cancel_event``.

    ``play_chunks_limit`` simulates output buffering in tests where fewer chunks reached the
    speaker than were already synthesized over the WebSocket.
    """
    tracker = PlaybackCutoffTracker(req.masked_text)
    chunks_played = 0
    chars_before = getattr(tts, "synthesized_chars", 0)
    interrupted = False

    async for chunk in tts.synthesize_stream(req.masked_text, req.voice_id, cancel_event):
        tracker.record_generated(chunk.pcm_samples, list(chunk.timings))
        if play_chunks_limit is not None and chunks_played >= play_chunks_limit:
            cancel_event.set()
            interrupted = True
            break
        tracker.record_played(chunk.pcm_samples)
        chunks_played += 1
        if cancel_event.is_set():
            interrupted = True
            break

    report = tracker.finish(interrupted=interrupted or cancel_event.is_set())
    chars_after = getattr(tts, "synthesized_chars", chars_before + len(req.masked_text))
    return SpeakResult(
        utterance_id=req.utterance_id,
        agent_id=req.agent_id,
        spoken_text=report.spoken_text,
        played_chars=report.played_chars,
        interrupted=report.interrupted,
        played_ms=report.played_ms,
        unplayed_ms=report.unplayed_ms,
        timing_source=report.timing_source,
        chars_synthesized=max(0, chars_after - chars_before),
        full_text=req.masked_text,
    )


async def run_self_test() -> dict[str, Any]:
    """Exercise STT -> masked route -> on-demand TTS -> buffered barge-in cutoff hermetically."""
    async def _one_frame():
        yield b"\x00" * 320

    stt = FakeSttProvider(["Let's ask about the Rust dispatcher driver."])
    router = FakeRouterProvider({"opus-mac": ("claude",), "neon-mac": ("dispatcher", "driver")})
    tts = FakeTtsProvider(ms_per_word=250.0)

    deltas = []
    if should_transcribe_track("user:zane", "human", "worker"):
        async for delta in stt.transcribe("call-1", "user:zane", "human", _one_frame()):
            deltas.append(delta)

    final_line = deltas[-1].text
    route_req = RouteRequest(
        call_id="call-1",
        masked_window=f"[user:zane|admin]: {final_line}",
        allowed_agent_ids=("opus-mac", "neon-mac"),
    )
    raw_route = await router.route(route_req)
    validated = validate_route_response(raw_route, set(route_req.allowed_agent_ids))

    cancel = asyncio.Event()
    speak_req = SpeakRequest(
        call_id="call-1",
        utterance_id="utt-1",
        agent_id="neon-mac",
        voice_id="fake-neon",
        masked_text="one two three four five six",
    )
    speak_res = await speak_with_cutoff(tts, speak_req, cancel, play_chunks_limit=2)
    return {
        "captions": len(deltas),
        "final_caption": final_line,
        "routed_wake": list(validated.wake),
        "spoken_text": speak_res.spoken_text,
        "played_chars": speak_res.played_chars,
        "interrupted": speak_res.interrupted,
        "played_ms": speak_res.played_ms,
        "unplayed_ms": speak_res.unplayed_ms,
        "timing_source": speak_res.timing_source,
    }


def _run_livekit_worker() -> int:
    try:
        from livekit import agents, rtc  # type: ignore[import-not-found]
    except ImportError as exc:
        print(
            f"livekit-agents is not installed ({exc}). Install with: cd voice-worker && uv sync --extra livekit",
            file=sys.stderr,
        )
        return 2

    async def entrypoint(ctx: agents.JobContext) -> None:
        own_id = ctx.room.local_participant.identity

        @ctx.room.on("track_subscribed")
        def on_track_subscribed(
            track: rtc.Track,
            _publication: rtc.RemoteTrackPublication,
            participant: rtc.RemoteParticipant,
        ) -> None:
            if track.kind != rtc.TrackKind.TRACK_KIND_AUDIO:
                return
            kind = str(participant.attributes.get("bridge_kind", "human"))
            if not should_transcribe_track(participant.identity, kind, own_id):
                return
            # Task 1b wires rtc.AudioStream(track) -> configured SttProvider -> hub delta endpoint.
            _ = rtc.AudioStream(track)

        await ctx.connect()

    agents.cli.run_app(agents.WorkerOptions(entrypoint_fnc=entrypoint))
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Bridge Voice Huddles Python worker")
    parser.add_argument("--self-test", action="store_true", help="Run hermetic fake-vendor smoke test")
    args = parser.parse_args(argv)
    if args.self_test:
        print(json.dumps(asyncio.run(run_self_test()), indent=2))
        return 0
    return _run_livekit_worker()


if __name__ == "__main__":
    sys.exit(main())
