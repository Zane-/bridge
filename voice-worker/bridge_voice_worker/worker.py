"""Bridge Voice Huddles sidecar entrypoint (LiveKit Agents 1.x adapter + hermetic self-test)."""

from __future__ import annotations

import argparse
import asyncio
import json
import logging
import os
import signal
import sys
from collections.abc import Callable
from dataclasses import replace
from typing import Any

from .echo import (
    DEFAULT_BARGE_IN_MIN_FINAL_TOKENS,
    DEFAULT_BARGE_IN_MIN_PARTIAL_TOKENS,
    DEFAULT_ECHO_CUTOFF_CUSHION_WORDS,
    DEFAULT_ECHO_ONSET_TAIL_WINDOW_MS,
    DEFAULT_ECHO_TAIL_WINDOW_MS,
)
from .hub_client import HubClient
from .local_vendors import (
    DEFAULT_LOCAL_VOICE_MAP,
    LocalSttConfig,
    LocalTtsConfig,
    load_local_providers,
)
from .playback import PlaybackCutoffTracker
from .protocol import (
    RouteAgent,
    RouteLine,
    RouteRequest,
    SpeakRequest,
    SpeakResult,
    should_transcribe_track,
    validate_route_response,
)
from .room import LiveKitCallRoomFactory
from .router import OpenAiRouterProvider, RouterConfig
from .runtime import VoiceWorkerConfig, VoiceWorkerRuntime
from .vendors import FakeRouterProvider, FakeSttProvider, FakeTtsProvider, RouterProvider, SttProvider, TtsProvider

logger = logging.getLogger("bridge_voice_worker")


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
    tracker: PlaybackCutoffTracker | None = None
    chunks_played = 0
    chars_before = getattr(tts, "synthesized_chars", 0)
    interrupted = False

    async for chunk in tts.synthesize_stream(req.masked_text, req.voice_id, cancel_event):
        if tracker is None:
            tracker = PlaybackCutoffTracker(req.masked_text, sample_rate_hz=chunk.sample_rate_hz)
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
    else:
        if tracker is not None and not cancel_event.is_set():
            tracker.mark_generation_complete()

    if tracker is None:
        tracker = PlaybackCutoffTracker(req.masked_text)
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
    router = FakeRouterProvider({"claude-dev": ("claude",), "gemini-dev": ("dispatcher", "driver")})
    tts = FakeTtsProvider(ms_per_word=250.0)

    deltas = []
    if should_transcribe_track("user:alex", "human", "worker"):
        async for delta in stt.transcribe("call-1", "user:alex", "human", _one_frame()):
            deltas.append(delta)

    final_line = deltas[-1].text
    route_req = RouteRequest(
        route_id="route-1",
        call_id="call-1",
        lines=(RouteLine(speaker="alex", kind="human", text=final_line),),
        agents=(RouteAgent("claude-dev"), RouteAgent("gemini-dev")),
    )
    raw_route = await router.route(route_req)
    validated = validate_route_response(raw_route, set(route_req.agent_ids))

    cancel = asyncio.Event()
    speak_req = SpeakRequest(
        call_id="call-1",
        utterance_id="utt-1",
        agent_id="gemini-dev",
        voice_id="fake-gemini",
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


async def connect_call_room(
    livekit_url: str,
    room_token: str,
    stop_event: asyncio.Event | None = None,
    rtc_module: Any = None,
) -> Any:
    """Connect to a call room using a hub-minted token (no LiveKit API key/secret on worker)."""
    if rtc_module is None:
        from livekit import rtc  # type: ignore[import-not-found]

        rtc_module = rtc

    room = rtc_module.Room()

    @room.on("track_subscribed")
    def on_track_subscribed(
        track: Any,
        _publication: Any,
        participant: Any,
    ) -> None:
        audio_kind = getattr(rtc_module.TrackKind, "KIND_AUDIO", None)
        if audio_kind is None:
            audio_kind = rtc_module.TrackKind.TRACK_KIND_AUDIO
        if track.kind != audio_kind:
            return
        own_id = room.local_participant.identity
        kind = str(participant.attributes.get("bridge_kind", "human"))
        if not should_transcribe_track(participant.identity, kind, own_id):
            return
        _ = rtc_module.AudioStream(track)

    await room.connect(livekit_url, room_token)
    if stop_event is not None:
        try:
            await stop_event.wait()
        finally:
            await room.disconnect()
    return room


def _run_livekit_worker() -> int:
    livekit_url = os.environ.get("BRIDGE_LIVEKIT_URL", "").strip()
    room_token = os.environ.get("BRIDGE_LIVEKIT_TOKEN", "").strip()
    if not livekit_url or not room_token:
        print(
            "Missing BRIDGE_LIVEKIT_URL or BRIDGE_LIVEKIT_TOKEN (hub-minted room token; "
            "the worker never holds the LiveKit API key or secret).",
            file=sys.stderr,
        )
        return 2
    try:
        from livekit import rtc  # type: ignore[import-not-found]
    except ImportError as exc:
        print(
            f"livekit is not installed ({exc}). Install with: cd voice-worker && uv sync --extra livekit",
            file=sys.stderr,
        )
        return 2

    asyncio.run(connect_call_room(livekit_url, room_token, asyncio.Event(), rtc_module=rtc))
    return 0


def _model_load_errors() -> tuple[type[Exception], ...]:
    """Errors a failed model download or load raises besides ``RuntimeError``/``ValueError``."""
    try:
        import httpx  # type: ignore[import-not-found]
    except ImportError:
        return (OSError,)
    # huggingface_hub downloads over httpx, whose errors are not OSError subclasses.
    return (OSError, httpx.HTTPError)


def _env_float(env_name: str, default: float) -> float:
    raw = os.environ.get(env_name, "").strip()
    if not raw:
        return default
    return float(raw)


def _env_int(env_name: str, default: int) -> int:
    raw = os.environ.get(env_name, "").strip()
    if not raw:
        return default
    return int(raw)


def _load_echo_barge_in_config() -> dict[str, Any]:
    settings = {
        "echo_tail_window_ms": _env_float("BRIDGE_ECHO_TAIL_WINDOW_MS", DEFAULT_ECHO_TAIL_WINDOW_MS),
        "echo_onset_tail_window_ms": _env_float(
            "BRIDGE_ECHO_ONSET_TAIL_WINDOW_MS", DEFAULT_ECHO_ONSET_TAIL_WINDOW_MS
        ),
        "echo_cutoff_cushion_words": _env_int(
            "BRIDGE_ECHO_CUTOFF_CUSHION_WORDS", DEFAULT_ECHO_CUTOFF_CUSHION_WORDS
        ),
        "barge_in_min_partial_tokens": _env_int(
            "BRIDGE_BARGE_IN_MIN_PARTIAL_TOKENS", DEFAULT_BARGE_IN_MIN_PARTIAL_TOKENS
        ),
        "barge_in_min_final_tokens": _env_int(
            "BRIDGE_BARGE_IN_MIN_FINAL_TOKENS", DEFAULT_BARGE_IN_MIN_FINAL_TOKENS
        ),
    }
    if settings["echo_tail_window_ms"] < 0.0:
        raise ValueError("BRIDGE_ECHO_TAIL_WINDOW_MS must be non-negative")
    if settings["echo_onset_tail_window_ms"] < 0.0:
        raise ValueError("BRIDGE_ECHO_ONSET_TAIL_WINDOW_MS must be non-negative")
    if settings["echo_cutoff_cushion_words"] < 0:
        raise ValueError("BRIDGE_ECHO_CUTOFF_CUSHION_WORDS must be non-negative")
    if settings["barge_in_min_partial_tokens"] < 1:
        raise ValueError("BRIDGE_BARGE_IN_MIN_PARTIAL_TOKENS must be >= 1")
    if settings["barge_in_min_final_tokens"] < 1:
        raise ValueError("BRIDGE_BARGE_IN_MIN_FINAL_TOKENS must be >= 1")
    return settings


def _load_voice_map(env_name: str) -> dict[str, str]:
    raw = os.environ.get(env_name, "").strip()
    if not raw:
        return {}
    parsed = json.loads(raw)
    if not isinstance(parsed, dict) or not all(
        isinstance(k, str) and isinstance(v, str) for k, v in parsed.items()
    ):
        raise ValueError(f"{env_name} must be a JSON object mapping agent_id to voice_id")
    return dict(parsed)


async def _run_hub_worker(
    hub_url: str,
    worker_token: str,
    *,
    voice_map: dict[str, str],
    default_voice_id: str,
    fake_vendors: bool,
    stt_config: LocalSttConfig | None = None,
    tts_config: LocalTtsConfig | None = None,
    provider_loader: Callable[
        [LocalSttConfig, LocalTtsConfig], tuple[SttProvider, TtsProvider]
    ] = load_local_providers,
    stop_event: asyncio.Event | None = None,
) -> int:
    effective_voice_map = dict(voice_map)
    effective_default_voice = default_voice_id
    stt: SttProvider
    tts: TtsProvider
    router: RouterProvider | None

    if fake_vendors:
        try:
            echo_barge_in = _load_echo_barge_in_config()
        except ValueError as exc:
            print(str(exc), file=sys.stderr)
            return 2
        stt = FakeSttProvider()
        tts = FakeTtsProvider()
        router = FakeRouterProvider()
    else:
        resolved_stt_cfg = stt_config or LocalSttConfig.from_env()
        resolved_tts_cfg = tts_config or LocalTtsConfig.from_env()
        effective_voice_map = {**DEFAULT_LOCAL_VOICE_MAP, **voice_map}
        if effective_default_voice == "default":
            effective_default_voice = resolved_tts_cfg.default_voice
        startup_voices = list(dict.fromkeys([effective_default_voice, *effective_voice_map.values()]))
        # Before the models load, so that a mistake here fails at once.
        try:
            router_config = RouterConfig.from_env()
            echo_barge_in = _load_echo_barge_in_config()
        except ValueError as exc:
            print(str(exc), file=sys.stderr)
            return 2
        router = OpenAiRouterProvider(router_config) if router_config else None
        try:
            if provider_loader is load_local_providers:
                stt, tts = load_local_providers(
                    resolved_stt_cfg, resolved_tts_cfg, validate_voices=startup_voices
                )
            else:
                stt, tts = provider_loader(resolved_stt_cfg, resolved_tts_cfg)
                validate_fn = getattr(tts, "validate_voices", None)
                if callable(validate_fn):
                    try:
                        validate_fn(startup_voices)
                    except Exception:
                        for provider in (stt, tts):
                            close_fn = getattr(provider, "close", None)
                            if callable(close_fn):
                                close_fn()
                        raise
        except (RuntimeError, ValueError) as exc:
            print(str(exc), file=sys.stderr)
            return 2
        except _model_load_errors() as exc:
            logger.debug("local speech model load failed", exc_info=True)
            print(
                f"Failed to load the local speech models ({type(exc).__name__}: {exc}). "
                f"The first run downloads the Whisper model {resolved_stt_cfg.model}; "
                "check network access and free disk space, then start the worker again.",
                file=sys.stderr,
            )
            return 2

    config = VoiceWorkerConfig(
        hub_url=hub_url,
        worker_token=worker_token,
        voice_map=effective_voice_map,
        default_voice_id=effective_default_voice,
        **echo_barge_in,
    )
    hub = HubClient(
        config.hub_url,
        config.worker_token,
        sse_read_timeout_secs=config.sse_read_timeout_secs,
        speech_engine="stand_ins" if fake_vendors else "local",
        router_label=router.label if router else None,
    )
    runtime = VoiceWorkerRuntime(
        config,
        hub,
        LiveKitCallRoomFactory(),
        stt,
        tts,
        router=router,
    )
    run_stop = stop_event if stop_event is not None else asyncio.Event()
    loop = asyncio.get_running_loop()
    for sig in (signal.SIGINT, signal.SIGTERM):
        try:
            loop.add_signal_handler(sig, run_stop.set)
        except NotImplementedError:
            pass
    try:
        await runtime.run(run_stop)
    finally:
        for provider in (stt, tts):
            close_fn = getattr(provider, "close", None)
            if callable(close_fn):
                close_fn()
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Bridge Voice Huddles Python worker")
    parser.add_argument("--self-test", action="store_true", help="Run hermetic fake-vendor smoke test")
    parser.add_argument("--hub-url", default=os.environ.get("BRIDGE_HUB_URL", ""), help="Bridge hub base URL")
    parser.add_argument(
        "--worker-token-env",
        default="BRIDGE_VOICE_WORKER_TOKEN",
        help="Environment variable holding the shared worker secret (>=32 chars)",
    )
    parser.add_argument(
        "--voice-map-env",
        default="BRIDGE_VOICE_MAP",
        help="Environment variable holding JSON {agent_id: voice_id} overrides",
    )
    parser.add_argument(
        "--default-voice",
        default=os.environ.get("BRIDGE_DEFAULT_VOICE", "default"),
        help="Fallback voice ID when an agent has no voice_map entry",
    )
    parser.add_argument(
        "--fake-vendors",
        action="store_true",
        help="Use deterministic fake STT/TTS/router providers against the hub",
    )
    parser.add_argument(
        "--whisper-model",
        default=None,
        help="Local mlx-whisper model repo or path (env: BRIDGE_MLX_WHISPER_MODEL)",
    )
    parser.add_argument(
        "--whisper-prompt",
        default=None,
        help="Initial prompt biasing for agent names and code terms (env: BRIDGE_MLX_WHISPER_PROMPT)",
    )
    parser.add_argument(
        "--whisper-language",
        default=None,
        help="Language code for mlx-whisper; empty string for auto-detect (env: BRIDGE_MLX_WHISPER_LANGUAGE)",
    )
    parser.add_argument(
        "--kokoro-model",
        default=None,
        help="Path to kokoro-v1.0.onnx model file (env: BRIDGE_KOKORO_MODEL_PATH)",
    )
    parser.add_argument(
        "--kokoro-voices",
        default=None,
        help="Path to voices-v1.0.bin file (env: BRIDGE_KOKORO_VOICES_PATH)",
    )
    parser.add_argument(
        "--kokoro-lang",
        default=None,
        help="Language code for kokoro-onnx phonemization (env: BRIDGE_KOKORO_LANG)",
    )
    parser.add_argument(
        "--kokoro-speed",
        type=float,
        default=None,
        help="Speech rate multiplier for kokoro-onnx, 0.5 to 2.0 (env: BRIDGE_KOKORO_SPEED)",
    )
    parser.add_argument(
        "--log-level",
        default=os.environ.get("BRIDGE_VOICE_LOG_LEVEL", "INFO"),
        help="Python logging level",
    )
    args = parser.parse_args(argv)
    logging.basicConfig(level=getattr(logging, args.log_level.upper(), logging.INFO))
    if args.self_test:
        print(json.dumps(asyncio.run(run_self_test()), indent=2))
        return 0
    if args.hub_url:
        token = os.environ.get(args.worker_token_env, "")
        try:
            voice_map = _load_voice_map(args.voice_map_env)
            stt_cfg: LocalSttConfig | None = None
            tts_cfg: LocalTtsConfig | None = None
            if not args.fake_vendors:
                stt_cfg = LocalSttConfig.from_env()
                stt_overrides: dict[str, Any] = {}
                if args.whisper_model is not None:
                    stt_overrides["model"] = args.whisper_model.strip() or stt_cfg.model
                if args.whisper_language is not None:
                    stt_overrides["language"] = args.whisper_language.strip() or None
                if args.whisper_prompt is not None:
                    stt_overrides["initial_prompt"] = args.whisper_prompt.strip() or None
                if stt_overrides:
                    stt_cfg = replace(stt_cfg, **stt_overrides)

                tts_cfg = LocalTtsConfig.from_env()
                tts_overrides: dict[str, Any] = {}
                if args.kokoro_model is not None:
                    tts_overrides["model_path"] = args.kokoro_model.strip()
                if args.kokoro_voices is not None:
                    tts_overrides["voices_path"] = args.kokoro_voices.strip()
                if args.kokoro_lang is not None:
                    tts_overrides["lang"] = args.kokoro_lang.strip() or "en-us"
                if args.kokoro_speed is not None:
                    tts_overrides["speed"] = args.kokoro_speed
                if tts_overrides:
                    tts_cfg = replace(tts_cfg, **tts_overrides)
            return asyncio.run(
                _run_hub_worker(
                    args.hub_url,
                    token,
                    voice_map=voice_map,
                    default_voice_id=args.default_voice,
                    fake_vendors=args.fake_vendors,
                    stt_config=stt_cfg,
                    tts_config=tts_cfg,
                )
            )
        except ValueError as exc:
            print(str(exc), file=sys.stderr)
            return 2
    return _run_livekit_worker()


if __name__ == "__main__":
    sys.exit(main())
