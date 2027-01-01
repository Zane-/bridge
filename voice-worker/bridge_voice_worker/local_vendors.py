"""Local Apple Silicon speech providers: ``mlx-whisper`` (STT) and ``kokoro-onnx`` (TTS).

Optional dependencies live under the ``local`` extra (``uv sync --extra livekit --extra local``).
Imports of ``numpy``, ``mlx_whisper``, and ``kokoro_onnx`` are deferred so core modules and
stdlib unit tests run with zero external packages.
"""

from __future__ import annotations

import array
import asyncio
import concurrent.futures
import logging
import math
import os
import re
import sys
import time
from collections.abc import AsyncIterator, Callable, Iterable
from dataclasses import dataclass, replace
from pathlib import Path
from typing import Any

from .protocol import TranscriptDelta
from .vendors import TtsChunk
from .voices import voices_for_language

logger = logging.getLogger("bridge_voice_worker.local")

DEFAULT_WHISPER_MODEL = "mlx-community/whisper-large-v3-turbo"
DEFAULT_WHISPER_PROMPT = (
    "Bridge, Claude, Gemini, Codex, LiveKit, Cargo, clippy, "
    "bridge-server, bridge-dispatch, bridge-mcp, bridge-store, bridge-core, "
    "mlx-whisper, kokoro-onnx, Voice Huddles."
)
DEFAULT_KOKORO_DIR = Path("~/.local/share/bridge/voice")
DEFAULT_KOKORO_MODEL_PATH = DEFAULT_KOKORO_DIR / "kokoro-v1.0.onnx"
DEFAULT_KOKORO_VOICES_PATH = DEFAULT_KOKORO_DIR / "voices-v1.0.bin"
DEFAULT_KOKORO_VOICE = "af_heart"
DEFAULT_LOCAL_VOICE_MAP: dict[str, str] = {}
DEFAULT_KOKORO_RELEASES_URL = "https://github.com/thewh1teagle/kokoro-onnx/releases/tag/model-files-v1.0"
INSTALL_HINT = (
    "Install local speech dependencies in a Python 3.12+ venv: "
    "cd voice-worker && uv venv --python 3.12 && uv sync --extra livekit --extra local"
)


def _env_str(name: str, default: str) -> str:
    value = os.environ.get(name, "").strip()
    return value or default


def _env_optional_str(name: str, default: str | None) -> str | None:
    if name not in os.environ:
        return default
    value = os.environ[name].strip()
    return value or None


def _env_float(name: str, default: float) -> float:
    raw = os.environ.get(name, "").strip()
    if not raw:
        return default
    return float(raw)


def _env_int(name: str, default: int) -> int:
    raw = os.environ.get(name, "").strip()
    if not raw:
        return default
    return int(raw)


@dataclass(frozen=True)
class LocalSttConfig:
    """Configuration for streaming-windowed local ``mlx-whisper`` STT."""

    model: str = DEFAULT_WHISPER_MODEL
    language: str | None = "en"
    sample_rate_hz: int = 16_000
    initial_prompt: str | None = DEFAULT_WHISPER_PROMPT
    vad_rms_threshold: float = 0.015
    # Multiplicative bump applied to vad_rms_threshold while an agent is actively speaking
    # in the same call so weak residual AEC speaker bleed does not trigger Whisper.
    active_speech_vad_multiplier: float = 1.5
    # Voiced audio needed before an utterance reaches Whisper: low enough for a quick
    # "no" or "stop" (~0.20s), high enough to ignore clicks, pops, and brief coughs.
    min_utterance_secs: float = 0.20
    partial_interval_secs: float = 0.6
    silence_finalize_secs: float = 0.75
    max_utterance_secs: float = 15.0
    pre_roll_secs: float = 0.25
    condition_on_previous_text: bool = False
    no_speech_threshold: float = 0.6
    compression_ratio_threshold: float = 2.4

    def __post_init__(self) -> None:
        if self.sample_rate_hz <= 0:
            raise ValueError("sample_rate_hz must be positive")
        if not (0.0 < self.vad_rms_threshold < 1.0):
            raise ValueError("vad_rms_threshold must be between 0 and 1")
        if self.active_speech_vad_multiplier < 1.0:
            raise ValueError("active_speech_vad_multiplier must be >= 1.0")
        if self.min_utterance_secs <= 0.0:
            raise ValueError("min_utterance_secs must be positive")
        if self.partial_interval_secs <= 0.0:
            raise ValueError("partial_interval_secs must be positive")
        if self.silence_finalize_secs <= 0.0:
            raise ValueError("silence_finalize_secs must be positive")
        if self.max_utterance_secs < self.min_utterance_secs:
            raise ValueError("max_utterance_secs must be >= min_utterance_secs")
        if self.pre_roll_secs < 0.0:
            raise ValueError("pre_roll_secs must be non-negative")

    @classmethod
    def from_env(cls) -> LocalSttConfig:
        return cls(
            model=_env_str("BRIDGE_MLX_WHISPER_MODEL", DEFAULT_WHISPER_MODEL),
            language=_env_optional_str("BRIDGE_MLX_WHISPER_LANGUAGE", "en"),
            sample_rate_hz=_env_int("BRIDGE_STT_SAMPLE_RATE_HZ", 16_000),
            initial_prompt=_env_optional_str("BRIDGE_MLX_WHISPER_PROMPT", DEFAULT_WHISPER_PROMPT),
            vad_rms_threshold=_env_float("BRIDGE_STT_VAD_RMS_THRESHOLD", 0.015),
            active_speech_vad_multiplier=_env_float("BRIDGE_STT_ACTIVE_SPEECH_VAD_MULTIPLIER", 1.5),
            min_utterance_secs=_env_float("BRIDGE_STT_MIN_UTTERANCE_SECS", 0.20),
            partial_interval_secs=_env_float("BRIDGE_STT_PARTIAL_INTERVAL_SECS", 0.6),
            silence_finalize_secs=_env_float("BRIDGE_STT_SILENCE_FINALIZE_SECS", 0.75),
            max_utterance_secs=_env_float("BRIDGE_STT_MAX_UTTERANCE_SECS", 15.0),
        )


@dataclass(frozen=True)
class LocalTtsConfig:
    """Configuration for local ``kokoro-onnx`` streaming TTS."""

    model_path: str = str(DEFAULT_KOKORO_MODEL_PATH)
    voices_path: str = str(DEFAULT_KOKORO_VOICES_PATH)
    lang: str = "en-us"
    speed: float = 1.0
    default_voice: str = DEFAULT_KOKORO_VOICE
    sample_rate_hz: int = 24_000
    chunk_samples: int = 4_800  # 200 ms at 24 kHz for crisp barge-in cancellation

    def __post_init__(self) -> None:
        if not self.model_path.strip():
            raise ValueError("model_path must not be empty")
        if not self.voices_path.strip():
            raise ValueError("voices_path must not be empty")
        if not (0.5 <= self.speed <= 2.0):
            raise ValueError("speed must be between 0.5 and 2.0")
        if self.sample_rate_hz <= 0:
            raise ValueError("sample_rate_hz must be positive")
        if self.chunk_samples <= 0:
            raise ValueError("chunk_samples must be positive")

    @classmethod
    def from_env(cls) -> LocalTtsConfig:
        return cls(
            model_path=_env_str("BRIDGE_KOKORO_MODEL_PATH", str(DEFAULT_KOKORO_MODEL_PATH)),
            voices_path=_env_str("BRIDGE_KOKORO_VOICES_PATH", str(DEFAULT_KOKORO_VOICES_PATH)),
            lang=_env_str("BRIDGE_KOKORO_LANG", "en-us"),
            speed=_env_float("BRIDGE_KOKORO_SPEED", 1.0),
            default_voice=_env_str("BRIDGE_KOKORO_DEFAULT_VOICE", DEFAULT_KOKORO_VOICE),
            chunk_samples=_env_int("BRIDGE_KOKORO_CHUNK_SAMPLES", 4_800),
        )


def _int16_samples(pcm: bytes) -> array.array[int]:
    trimmed_len = len(pcm) & ~1
    samples = array.array("h")
    if trimmed_len == 0:
        return samples
    samples.frombytes(pcm[:trimmed_len])
    if sys.byteorder != "little":
        samples.byteswap()
    return samples


def pcm16_rms(pcm: bytes) -> float:
    """Compute normalized RMS amplitude in ``[0.0, 1.0]`` for little-endian int16 mono PCM."""
    samples = _int16_samples(pcm)
    if not samples:
        return 0.0
    total = 0.0
    for sample in samples:
        norm = sample / 32768.0
        total += norm * norm
    return math.sqrt(total / len(samples))


def pcm16_to_float32(pcm: bytes, np_module: Any = None) -> Any:
    """Convert little-endian int16 mono PCM bytes to float32 samples in ``[-1.0, 1.0]``."""
    trimmed_len = len(pcm) & ~1
    if np_module is not None:
        if trimmed_len == 0:
            return np_module.zeros((0,), dtype=np_module.float32)
        return np_module.frombuffer(pcm[:trimmed_len], dtype="<i2").astype(np_module.float32) / 32768.0
    return [sample / 32768.0 for sample in _int16_samples(pcm)]


def float32_to_pcm16_bytes(samples: Any, np_module: Any = None) -> bytes:
    """Convert float32 samples in ``[-1.0, 1.0]`` to clipped little-endian int16 PCM bytes."""
    if np_module is not None:
        arr = np_module.asarray(samples, dtype=np_module.float32).reshape(-1)
        if arr.size == 0:
            return b""
        clipped = np_module.clip(arr, -1.0, 1.0)
        return (clipped * 32767.0).astype("<i2").tobytes()
    out = array.array("h")
    for raw in samples:
        value = max(-1.0, min(1.0, float(raw)))
        out.append(int(value * 32767.0))
    if sys.byteorder != "little":
        out.byteswap()
    return out.tobytes()


_SENTENCE_SPLIT_RE = re.compile(r"(?<=[.!?])\s+|\n+")


def split_sentences(text: str, *, min_fragment_chars: int = 12) -> list[str]:
    """Split text into sentence chunks for fast first-audio TTS and clean mid-reply cancel."""
    cleaned = text.strip()
    if not cleaned:
        return []
    raw_parts = [part.strip() for part in _SENTENCE_SPLIT_RE.split(cleaned) if part.strip()]
    if len(raw_parts) <= 1:
        return raw_parts
    merged: list[str] = []
    for part in raw_parts:
        if merged and len(part) < min_fragment_chars:
            merged[-1] = f"{merged[-1]} {part}"
        else:
            merged.append(part)
    return merged


def extract_whisper_text(result: Any, *, no_speech_threshold: float) -> str:
    """Extract transcript text while filtering low-confidence silence hallucinations."""
    if not isinstance(result, dict):
        return ""
    segments = result.get("segments")
    if isinstance(segments, list) and segments:
        kept: list[str] = []
        for seg in segments:
            if not isinstance(seg, dict):
                continue
            no_speech_prob = float(seg.get("no_speech_prob", 0.0) or 0.0)
            avg_logprob = float(seg.get("avg_logprob", 0.0) or 0.0)
            if no_speech_prob >= no_speech_threshold and avg_logprob < -1.0:
                continue
            text = str(seg.get("text", "")).strip()
            if text:
                kept.append(text)
        return " ".join(kept).strip()
    return str(result.get("text", "")).strip()


def _import_numpy() -> Any:
    try:
        import numpy as np  # type: ignore[import-not-found]
    except ImportError as exc:
        raise RuntimeError(f"numpy is not installed ({exc}). {INSTALL_HINT}") from exc
    return np


def _import_mlx_whisper() -> Any:
    try:
        import mlx_whisper  # type: ignore[import-not-found]
    except ImportError as exc:
        raise RuntimeError(f"mlx-whisper is not installed ({exc}). {INSTALL_HINT}") from exc
    return mlx_whisper


def _import_kokoro_class() -> Any:
    try:
        from kokoro_onnx import Kokoro  # type: ignore[import-not-found]
    except ImportError as exc:
        raise RuntimeError(f"kokoro-onnx is not installed ({exc}). {INSTALL_HINT}") from exc
    return Kokoro


class MlxWhisperSttProvider:
    """Energy-VAD windowed local ``mlx-whisper`` STT provider.

    Expects little-endian int16 mono PCM at ``config.sample_rate_hz`` (16 kHz by default).
    Runs all Whisper calls on a dedicated single-thread executor so MLX/Metal calls remain
    strictly serialized even when an awaiting task is cancelled. Keeps reading audio frames in a
    separate task while inference runs so slow inferences never cause runtime queue drops.
    """

    def __init__(
        self,
        config: LocalSttConfig | None = None,
        *,
        transcribe_fn: Callable[..., dict[str, Any]] | None = None,
        np_module: Any = None,
        clock_ms: Callable[[], float] | None = None,
    ) -> None:
        self.config = config or LocalSttConfig()
        self._transcribe_fn = transcribe_fn
        self._np = np_module
        self._clock_ms = clock_ms or (lambda: time.monotonic() * 1000.0)
        self._executor = concurrent.futures.ThreadPoolExecutor(
            max_workers=1, thread_name_prefix="mlx-whisper"
        )
        self._seq = 0
        self._warmed_up = False
        self._speaking_calls: set[str] = set()

    def set_call_speaking(self, call_id: str, speaking: bool) -> None:
        """Raise VAD threshold slightly for ``call_id`` while an agent is playing TTS."""
        if speaking:
            self._speaking_calls.add(call_id)
        else:
            self._speaking_calls.discard(call_id)

    def _effective_vad_threshold(self, call_id: str) -> float:
        if call_id in self._speaking_calls:
            return min(0.99, self.config.vad_rms_threshold * self.config.active_speech_vad_multiplier)
        return self.config.vad_rms_threshold

    def close(self) -> None:
        """Stop accepting new MLX jobs without blocking the event loop on in-flight work."""
        self._executor.shutdown(wait=False, cancel_futures=True)

    def ensure_ready(self, *, warmup: bool = True) -> None:
        """Verify ``numpy``/``mlx_whisper`` import cleanly and preload/warm up real models."""
        loaded_real = False
        if self._transcribe_fn is None:
            if self._np is None:
                self._np = _import_numpy()
            self._transcribe_fn = _import_mlx_whisper().transcribe
            loaded_real = True
        if loaded_real and warmup and not self._warmed_up:
            logger.info("warming up mlx-whisper model %s", self.config.model)
            dummy_pcm = b"\x00\x00" * self.config.sample_rate_hz
            future = self._executor.submit(self._run_transcribe_sync, dummy_pcm, initial_prompt=None)
            future.result()
            self._warmed_up = True

    def _run_transcribe_sync(self, pcm: bytes, *, initial_prompt: str | None) -> dict[str, Any]:
        self.ensure_ready(warmup=False)
        assert self._transcribe_fn is not None
        audio = pcm16_to_float32(pcm, np_module=self._np)
        kwargs: dict[str, Any] = {
            "path_or_hf_repo": self.config.model,
            "condition_on_previous_text": self.config.condition_on_previous_text,
            "no_speech_threshold": self.config.no_speech_threshold,
            "compression_ratio_threshold": self.config.compression_ratio_threshold,
            "verbose": None,
        }
        if self.config.language is not None:
            kwargs["language"] = self.config.language
        if initial_prompt:
            kwargs["initial_prompt"] = initial_prompt
        return self._transcribe_fn(audio, **kwargs)

    async def transcribe_pcm16(self, pcm: bytes, *, initial_prompt: str | None = None) -> str:
        """Transcribe a complete 16 kHz int16 mono PCM buffer on the serialized MLX executor."""
        if len(pcm) < 2:
            return ""
        prompt = self.config.initial_prompt if initial_prompt is None else initial_prompt
        loop = asyncio.get_running_loop()
        result = await loop.run_in_executor(
            self._executor,
            lambda: self._run_transcribe_sync(pcm, initial_prompt=prompt),
        )
        return extract_whisper_text(result, no_speech_threshold=self.config.no_speech_threshold)

    def _next_delta(
        self,
        call_id: str,
        speaker_id: str,
        speaker_kind: str,
        text: str,
        *,
        is_final: bool,
        onset_ms: float | None = None,
    ) -> TranscriptDelta:
        self._seq += 1
        return TranscriptDelta(
            call_id=call_id,
            speaker_id=speaker_id,
            speaker_kind="human" if speaker_kind == "human" else "agent",
            text=text,
            is_final=is_final,
            seq=self._seq,
            onset_ms=onset_ms,
        )

    async def transcribe(
        self,
        call_id: str,
        speaker_id: str,
        speaker_kind: str,
        audio_frames: AsyncIterator[bytes],
    ) -> AsyncIterator[TranscriptDelta]:
        self.ensure_ready(warmup=False)
        rate = self.config.sample_rate_hz
        min_voiced_samples = max(1, int(round(self.config.min_utterance_secs * rate)))
        partial_interval_samples = max(1, int(round(self.config.partial_interval_secs * rate)))
        silence_finalize_samples = max(1, int(round(self.config.silence_finalize_secs * rate)))
        max_utterance_samples = max(min_voiced_samples, int(round(self.config.max_utterance_secs * rate)))
        pre_roll_max_bytes = max(0, int(round(self.config.pre_roll_secs * rate)) * 2)

        final_queue: asyncio.Queue[tuple[bytes, int, float | None]] = asyncio.Queue()
        wake = asyncio.Event()
        pending_partial: tuple[bytes, int, float | None] | None = None
        current_gen_id = 0
        eof_seen = False
        reader_error: BaseException | None = None

        async def _reader() -> None:
            nonlocal pending_partial, current_gen_id, eof_seen, reader_error
            remainder = b""
            pre_roll = bytearray()
            utterance = bytearray()
            in_speech = False
            utterance_onset_ms: float | None = None
            voiced_samples = 0
            silence_samples = 0
            last_partial_samples = 0
            continuation = False  # this segment follows a max-length split

            def _reset_and_advance() -> None:
                nonlocal in_speech, utterance_onset_ms, voiced_samples, silence_samples
                nonlocal last_partial_samples, current_gen_id, pending_partial, continuation
                utterance.clear()
                in_speech = False
                utterance_onset_ms = None
                continuation = False
                voiced_samples = 0
                silence_samples = 0
                last_partial_samples = 0
                current_gen_id += 1
                pending_partial = None

            def _finalize_current(*, split: bool = False) -> None:
                nonlocal in_speech, utterance_onset_ms, silence_samples, continuation
                gen = current_gen_id
                pcm = bytes(utterance)
                onset = utterance_onset_ms
                # The tail of speech that already passed the minimum is kept however short it is.
                enough_voice = voiced_samples >= min_voiced_samples or (
                    continuation and voiced_samples > 0
                )
                if not enough_voice and voiced_samples > 0:
                    logger.debug(
                        "discarding utterance from %s in call %s: %.3fs voiced is under the %.3fs minimum",
                        speaker_id,
                        call_id,
                        voiced_samples / rate,
                        self.config.min_utterance_secs,
                    )
                carried_silence = silence_samples
                _reset_and_advance()
                if enough_voice:
                    final_queue.put_nowait((pcm, gen, onset))
                    wake.set()
                    if split:
                        # Stay in speech; a pause that straddles the split still counts in full.
                        in_speech = True
                        continuation = True
                        silence_samples = carried_silence
                        utterance_onset_ms = self._clock_ms()

            try:
                async for raw_frame in audio_frames:
                    if not raw_frame:
                        continue
                    combined = remainder + raw_frame if remainder else raw_frame
                    usable_len = len(combined) & ~1
                    if usable_len == 0:
                        remainder = combined
                        continue
                    frame = combined[:usable_len]
                    remainder = combined[usable_len:]
                    frame_samples = usable_len // 2
                    rms = pcm16_rms(frame)
                    voiced = rms >= self._effective_vad_threshold(call_id)

                    if not in_speech:
                        if voiced:
                            in_speech = True
                            utterance_onset_ms = self._clock_ms()
                            utterance.extend(pre_roll)
                            pre_roll.clear()
                            voiced_samples = 0
                            silence_samples = 0
                            last_partial_samples = 0
                        else:
                            if pre_roll_max_bytes > 0:
                                pre_roll.extend(frame)
                                if len(pre_roll) > pre_roll_max_bytes:
                                    del pre_roll[: len(pre_roll) - pre_roll_max_bytes]
                            continue

                    utterance.extend(frame)
                    utterance_samples = len(utterance) // 2
                    if voiced:
                        voiced_samples += frame_samples
                        silence_samples = 0
                    else:
                        silence_samples += frame_samples

                    if silence_samples >= silence_finalize_samples:
                        _finalize_current()
                        continue
                    if utterance_samples >= max_utterance_samples:
                        _finalize_current(split=True)
                        continue

                    if (
                        voiced
                        and voiced_samples >= min_voiced_samples
                        and (utterance_samples - last_partial_samples) >= partial_interval_samples
                    ):
                        last_partial_samples = utterance_samples
                        pending_partial = (bytes(utterance), current_gen_id, utterance_onset_ms)
                        wake.set()

                if in_speech:
                    _finalize_current()
            except asyncio.CancelledError:
                raise
            except BaseException as exc:
                reader_error = exc
            finally:
                eof_seen = True
                wake.set()

        reader_task = asyncio.create_task(_reader(), name=f"stt-vad-{call_id}-{speaker_id}")
        emitted_partial_gens: set[int] = set()
        last_emitted_text_by_gen: dict[int, str] = {}
        try:
            while True:
                if not final_queue.empty():
                    pcm, gen, onset = final_queue.get_nowait()
                    had_partial = gen in emitted_partial_gens
                    emitted_partial_gens.discard(gen)
                    last_emitted_text_by_gen.pop(gen, None)
                    text = await self.transcribe_pcm16(pcm)
                    if text or had_partial:
                        yield self._next_delta(
                            call_id,
                            speaker_id,
                            speaker_kind,
                            text,
                            is_final=True,
                            onset_ms=onset,
                        )
                    continue

                if pending_partial is not None and not eof_seen:
                    pcm, gen, onset = pending_partial
                    pending_partial = None
                    if gen != current_gen_id:
                        continue
                    partial_text = await self.transcribe_pcm16(pcm)
                    # Skip emitting if this utterance finalized or moved on while inference ran.
                    if gen != current_gen_id:
                        continue
                    if partial_text and partial_text != last_emitted_text_by_gen.get(gen):
                        emitted_partial_gens.add(gen)
                        last_emitted_text_by_gen[gen] = partial_text
                        yield self._next_delta(
                            call_id,
                            speaker_id,
                            speaker_kind,
                            partial_text,
                            is_final=False,
                            onset_ms=onset,
                        )
                    continue

                if eof_seen:
                    if reader_error is not None:
                        raise reader_error
                    return

                wake.clear()
                if final_queue.empty() and pending_partial is None and not eof_seen:
                    await wake.wait()
        finally:
            if not reader_task.done():
                reader_task.cancel()
            await asyncio.gather(reader_task, return_exceptions=True)


class KokoroOnnxTtsProvider:
    """Streaming local ``kokoro-onnx`` TTS provider (24 kHz mono int16 PCM, untimed).

    Splits text into sentences and synthesizes each via ``create()`` on a dedicated single-thread
    executor so first audio starts quickly, cancellation stops cleanly between sentences without
    orphaned background tasks, and overlapping ONNX calls never happen on cancel. Sub-chunks each
    sentence into ``config.chunk_samples`` (~200 ms) frames for crisp mid-sentence barge-in.
    Leaves ``TtsChunk.timings`` empty because ``kokoro-onnx`` does not emit word timings.
    """

    def __init__(
        self,
        config: LocalTtsConfig | None = None,
        *,
        kokoro: Any = None,
        np_module: Any = None,
    ) -> None:
        self.config = config or LocalTtsConfig()
        self._kokoro = kokoro
        self._np = np_module
        self._executor = concurrent.futures.ThreadPoolExecutor(
            max_workers=1, thread_name_prefix="kokoro-onnx"
        )
        self.synthesized_chars = 0

    def close(self) -> None:
        """Stop accepting new Kokoro jobs without blocking the event loop on in-flight work."""
        self._executor.shutdown(wait=False, cancel_futures=True)

    def ensure_ready(self) -> None:
        """Verify ``numpy``, ``kokoro_onnx``, and model/voices files exist before joining calls."""
        if self._kokoro is not None:
            return
        if self._np is None:
            self._np = _import_numpy()
        kokoro_cls = _import_kokoro_class()
        model_path = Path(self.config.model_path).expanduser()
        voices_path = Path(self.config.voices_path).expanduser()
        missing = [str(p) for p in (model_path, voices_path) if not p.is_file()]
        if missing:
            raise RuntimeError(
                f"Missing kokoro-onnx files: {', '.join(missing)}. "
                f"Download kokoro-v1.0.onnx and voices-v1.0.bin from {DEFAULT_KOKORO_RELEASES_URL} "
                "or set BRIDGE_KOKORO_MODEL_PATH / BRIDGE_KOKORO_VOICES_PATH."
            )
        self._kokoro = kokoro_cls(model_path=str(model_path), voices_path=str(voices_path))

    def validate_voices(self, voice_names: Iterable[str]) -> None:
        """Validate default and mapped voice IDs upfront at startup when supported."""
        self.ensure_ready()
        get_voices = getattr(self._kokoro, "get_voices", None)
        if not callable(get_voices):
            return
        available = list(get_voices())
        if not available:
            return
        invalid: list[str] = []
        for raw in voice_names:
            name = raw.strip()
            resolved = self.config.default_voice if not name or name == "default" else name
            if resolved not in available and resolved not in invalid:
                invalid.append(resolved)
        if invalid:
            preview = ", ".join(available[:8])
            raise ValueError(
                f"Unknown kokoro-onnx voice(s): {', '.join(invalid)}. Available examples: {preview}"
            )

    def list_voices(self) -> list[str]:
        """Voices suited to the configured language, the default first."""
        self.ensure_ready()
        get_voices = getattr(self._kokoro, "get_voices", None)
        if not callable(get_voices):
            return [self.config.default_voice]
        return voices_for_language(list(get_voices()), self.config.lang, self.config.default_voice)

    def _resolve_voice(self, voice_id: str) -> str:
        resolved = voice_id.strip() if voice_id else ""
        if not resolved or resolved == "default":
            resolved = self.config.default_voice
        get_voices = getattr(self._kokoro, "get_voices", None)
        if callable(get_voices):
            available = list(get_voices())
            if available and resolved not in available:
                preview = ", ".join(available[:8])
                raise ValueError(
                    f"Unknown kokoro-onnx voice {resolved!r}. Available examples: {preview}"
                )
        return resolved

    def _iter_sub_chunks(self, samples: Any, sample_rate_hz: int) -> list[TtsChunk]:
        if samples is None:
            return []
        if self._np is not None:
            arr = self._np.asarray(samples, dtype=self._np.float32).reshape(-1)
            total = int(arr.size)
            if total == 0:
                return []
            chunks: list[TtsChunk] = []
            step = self.config.chunk_samples
            for start in range(0, total, step):
                part = arr[start : start + step]
                pcm = float32_to_pcm16_bytes(part, np_module=self._np)
                chunks.append(
                    TtsChunk(
                        pcm_samples=len(pcm) // 2,
                        sample_rate_hz=sample_rate_hz,
                        timings=(),
                        pcm_bytes=pcm,
                    )
                )
            return chunks
        seq = list(samples)
        if not seq:
            return []
        chunks = []
        step = self.config.chunk_samples
        for start in range(0, len(seq), step):
            pcm = float32_to_pcm16_bytes(seq[start : start + step])
            chunks.append(
                TtsChunk(
                    pcm_samples=len(pcm) // 2,
                    sample_rate_hz=sample_rate_hz,
                    timings=(),
                    pcm_bytes=pcm,
                )
            )
        return chunks

    async def synthesize_stream(
        self,
        text: str,
        voice_id: str,
        cancel_event: asyncio.Event,
    ) -> AsyncIterator[TtsChunk]:
        if not text.strip() or cancel_event.is_set():
            return
        self.ensure_ready()
        assert self._kokoro is not None
        voice = self._resolve_voice(voice_id)

        # Prefer sentence-by-sentence create() on a dedicated single-thread executor so
        # cancellation stops cleanly between sentences without orphaned background tasks.
        create_fn = getattr(self._kokoro, "create", None)
        if callable(create_fn):
            loop = asyncio.get_running_loop()
            sentences = split_sentences(text)
            for sentence in sentences:
                if cancel_event.is_set():
                    return
                samples, sample_rate = await loop.run_in_executor(
                    self._executor,
                    lambda s=sentence: create_fn(
                        s,
                        voice=voice,
                        speed=self.config.speed,
                        lang=self.config.lang,
                    ),
                )
                if cancel_event.is_set():
                    return
                rate = int(sample_rate) if sample_rate else self.config.sample_rate_hz
                chunks = self._iter_sub_chunks(samples, rate)
                if chunks:
                    self.synthesized_chars += len(sentence)
                for idx, chunk in enumerate(chunks):
                    if cancel_event.is_set():
                        return
                    yield replace(chunk, chars_synthesized=len(sentence)) if idx == 0 else chunk
                    await asyncio.sleep(0)
            return

        counted = False
        stream = self._kokoro.create_stream(
            text=text,
            voice=voice,
            speed=self.config.speed,
            lang=self.config.lang,
        )
        try:
            async for samples, sample_rate in stream:
                if cancel_event.is_set():
                    return
                rate = int(sample_rate) if sample_rate else self.config.sample_rate_hz
                chunks = self._iter_sub_chunks(samples, rate)
                for chunk in chunks:
                    if cancel_event.is_set():
                        return
                    if not counted:
                        self.synthesized_chars += len(text)
                        counted = True
                        yield replace(chunk, chars_synthesized=len(text))
                    else:
                        yield chunk
                    await asyncio.sleep(0)
        finally:
            aclose = getattr(stream, "aclose", None)
            if callable(aclose):
                try:
                    await aclose()
                except Exception:  # noqa: BLE001
                    pass


def load_local_providers(
    stt_config: LocalSttConfig | None = None,
    tts_config: LocalTtsConfig | None = None,
    *,
    validate_voices: Iterable[str] = (),
) -> tuple[MlxWhisperSttProvider, KokoroOnnxTtsProvider]:
    """Construct, preload/warm up, and validate real local speech providers."""
    stt = MlxWhisperSttProvider(stt_config or LocalSttConfig.from_env())
    tts = KokoroOnnxTtsProvider(tts_config or LocalTtsConfig.from_env())
    try:
        stt.ensure_ready(warmup=True)
        tts.ensure_ready()
        if validate_voices:
            tts.validate_voices(validate_voices)
    except Exception:
        stt.close()
        tts.close()
        raise
    logger.info(
        "loaded local speech stack (stt=%s, tts=%s, default_voice=%s)",
        stt.config.model,
        Path(tts.config.model_path).expanduser().name,
        tts.config.default_voice,
    )
    return stt, tts
