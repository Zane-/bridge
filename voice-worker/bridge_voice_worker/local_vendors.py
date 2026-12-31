"""Local Apple Silicon speech providers: ``mlx-whisper`` (STT) and ``kokoro-onnx`` (TTS).

Optional dependencies live under the ``local`` extra (``uv sync --extra livekit --extra local``).
Imports of ``numpy``, ``mlx_whisper``, and ``kokoro_onnx`` are deferred so core modules and
stdlib unit tests run with zero external packages.
"""

from __future__ import annotations

import array
import asyncio
import logging
import math
import os
import sys
from collections.abc import AsyncIterator, Callable
from dataclasses import dataclass
from pathlib import Path
from typing import Any

from .protocol import TranscriptDelta
from .vendors import TtsChunk

logger = logging.getLogger("bridge_voice_worker.local")

DEFAULT_WHISPER_MODEL = "mlx-community/whisper-large-v3-turbo"
DEFAULT_WHISPER_PROMPT = (
    "Bridge, opus-mac, neon-mac, Tuppence, Neon, Zane, LiveKit, Cargo, clippy, "
    "bridge-server, bridge-dispatch, bridge-mcp, bridge-store, bridge-core, "
    "mlx-whisper, kokoro-onnx, Voice Huddles."
)
DEFAULT_KOKORO_DIR = Path("~/.local/share/bridge/voice")
DEFAULT_KOKORO_MODEL_PATH = DEFAULT_KOKORO_DIR / "kokoro-v1.0.onnx"
DEFAULT_KOKORO_VOICES_PATH = DEFAULT_KOKORO_DIR / "voices-v1.0.bin"
DEFAULT_KOKORO_VOICE = "af_heart"
DEFAULT_LOCAL_VOICE_MAP: dict[str, str] = {
    "opus-mac": "af_heart",
    "neon-mac": "am_michael",
}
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
    vad_rms_threshold: float = 0.012
    min_utterance_secs: float = 0.25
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
            vad_rms_threshold=_env_float("BRIDGE_STT_VAD_RMS_THRESHOLD", 0.012),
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
    Serializes MLX inference calls with a provider-level lock so concurrent speaker tracks never
    overlap Metal command buffers.
    """

    def __init__(
        self,
        config: LocalSttConfig | None = None,
        *,
        transcribe_fn: Callable[..., dict[str, Any]] | None = None,
        np_module: Any = None,
    ) -> None:
        self.config = config or LocalSttConfig()
        self._transcribe_fn = transcribe_fn
        self._np = np_module
        self._lock = asyncio.Lock()
        self._seq = 0

    def ensure_ready(self) -> None:
        """Verify ``numpy`` and ``mlx_whisper`` are importable before joining calls."""
        if self._transcribe_fn is None:
            if self._np is None:
                self._np = _import_numpy()
            self._transcribe_fn = _import_mlx_whisper().transcribe

    def _run_transcribe_sync(self, pcm: bytes, *, initial_prompt: str | None) -> dict[str, Any]:
        self.ensure_ready()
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
        """Transcribe a complete 16 kHz int16 mono PCM buffer under the MLX lock."""
        if len(pcm) < 2:
            return ""
        prompt = self.config.initial_prompt if initial_prompt is None else initial_prompt
        async with self._lock:
            result = await asyncio.to_thread(self._run_transcribe_sync, pcm, initial_prompt=prompt)
        return extract_whisper_text(result, no_speech_threshold=self.config.no_speech_threshold)

    def _next_delta(
        self,
        call_id: str,
        speaker_id: str,
        speaker_kind: str,
        text: str,
        *,
        is_final: bool,
    ) -> TranscriptDelta:
        self._seq += 1
        return TranscriptDelta(
            call_id=call_id,
            speaker_id=speaker_id,
            speaker_kind="human" if speaker_kind == "human" else "agent",
            text=text,
            is_final=is_final,
            seq=self._seq,
        )

    async def transcribe(
        self,
        call_id: str,
        speaker_id: str,
        speaker_kind: str,
        audio_frames: AsyncIterator[bytes],
    ) -> AsyncIterator[TranscriptDelta]:
        self.ensure_ready()
        rate = self.config.sample_rate_hz
        min_samples = max(1, int(round(self.config.min_utterance_secs * rate)))
        partial_interval_samples = max(1, int(round(self.config.partial_interval_secs * rate)))
        silence_finalize_samples = max(1, int(round(self.config.silence_finalize_secs * rate)))
        max_utterance_samples = max(min_samples, int(round(self.config.max_utterance_secs * rate)))
        pre_roll_max_bytes = max(0, int(round(self.config.pre_roll_secs * rate)) * 2)

        remainder = b""
        pre_roll = bytearray()
        utterance = bytearray()
        in_speech = False
        silence_samples = 0
        last_partial_samples = 0
        last_emitted_text = ""

        def _reset_utterance() -> None:
            nonlocal in_speech, silence_samples, last_partial_samples, last_emitted_text
            utterance.clear()
            in_speech = False
            silence_samples = 0
            last_partial_samples = 0
            last_emitted_text = ""

        async def _flush_final() -> TranscriptDelta | None:
            pcm = bytes(utterance)
            had_partial = bool(last_emitted_text)
            _reset_utterance()
            if (len(pcm) // 2) < min_samples:
                if had_partial:
                    return self._next_delta(call_id, speaker_id, speaker_kind, "", is_final=True)
                return None
            text = await self.transcribe_pcm16(pcm)
            if text or had_partial:
                return self._next_delta(call_id, speaker_id, speaker_kind, text, is_final=True)
            return None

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
            voiced = rms >= self.config.vad_rms_threshold

            if not in_speech:
                if voiced:
                    in_speech = True
                    utterance.extend(pre_roll)
                    pre_roll.clear()
                    silence_samples = 0
                    last_partial_samples = 0
                    last_emitted_text = ""
                else:
                    if pre_roll_max_bytes > 0:
                        pre_roll.extend(frame)
                        if len(pre_roll) > pre_roll_max_bytes:
                            del pre_roll[: len(pre_roll) - pre_roll_max_bytes]
                    continue

            utterance.extend(frame)
            utterance_samples = len(utterance) // 2
            if voiced:
                silence_samples = 0
            else:
                silence_samples += frame_samples

            if silence_samples >= silence_finalize_samples or utterance_samples >= max_utterance_samples:
                final_delta = await _flush_final()
                if final_delta is not None:
                    yield final_delta
                continue

            if utterance_samples >= min_samples and (utterance_samples - last_partial_samples) >= partial_interval_samples:
                last_partial_samples = utterance_samples
                partial_text = await self.transcribe_pcm16(bytes(utterance))
                if partial_text and partial_text != last_emitted_text:
                    last_emitted_text = partial_text
                    yield self._next_delta(call_id, speaker_id, speaker_kind, partial_text, is_final=False)

        if in_speech or last_emitted_text:
            trailing = await _flush_final()
            if trailing is not None:
                yield trailing


class KokoroOnnxTtsProvider:
    """Streaming local ``kokoro-onnx`` TTS provider (24 kHz mono int16 PCM, untimed).

    Sub-chunks Kokoro output into ``config.chunk_samples`` (~200 ms) frames so barge-in stops
    playout cleanly mid-sentence. Leaves ``TtsChunk.timings`` empty because ``kokoro-onnx`` does
    not emit word-aligned timestamps, so ``PlaybackCutoffTracker`` uses its conservative
    ``estimated`` fallback.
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
        self._lock = asyncio.Lock()
        self.synthesized_chars = 0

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

        async with self._lock:
            if cancel_event.is_set():
                return
            counted = False
            create_stream = getattr(self._kokoro, "create_stream", None)
            if callable(create_stream):
                stream = create_stream(
                    text=text,
                    voice=voice,
                    speed=self.config.speed,
                    lang=self.config.lang,
                )
                try:
                    async for samples, sample_rate in stream:
                        if cancel_event.is_set():
                            return
                        if not counted:
                            self.synthesized_chars += len(text)
                            counted = True
                        rate = int(sample_rate) if sample_rate else self.config.sample_rate_hz
                        for chunk in self._iter_sub_chunks(samples, rate):
                            if cancel_event.is_set():
                                return
                            yield chunk
                            await asyncio.sleep(0)
                finally:
                    aclose = getattr(stream, "aclose", None)
                    if callable(aclose):
                        try:
                            await aclose()
                        except Exception:  # noqa: BLE001
                            pass
                return

            samples, sample_rate = await asyncio.to_thread(
                self._kokoro.create,
                text,
                voice=voice,
                speed=self.config.speed,
                lang=self.config.lang,
            )
            if cancel_event.is_set():
                return
            self.synthesized_chars += len(text)
            rate = int(sample_rate) if sample_rate else self.config.sample_rate_hz
            for chunk in self._iter_sub_chunks(samples, rate):
                if cancel_event.is_set():
                    return
                yield chunk
                await asyncio.sleep(0)


def load_local_providers(
    stt_config: LocalSttConfig | None = None,
    tts_config: LocalTtsConfig | None = None,
) -> tuple[MlxWhisperSttProvider, KokoroOnnxTtsProvider]:
    """Construct and validate real local ``mlx-whisper`` and ``kokoro-onnx`` providers."""
    stt = MlxWhisperSttProvider(stt_config or LocalSttConfig.from_env())
    tts = KokoroOnnxTtsProvider(tts_config or LocalTtsConfig.from_env())
    stt.ensure_ready()
    tts.ensure_ready()
    logger.info(
        "loaded local speech stack (stt=%s, tts=%s, default_voice=%s)",
        stt.config.model,
        Path(tts.config.model_path).expanduser().name,
        tts.config.default_voice,
    )
    return stt, tts
