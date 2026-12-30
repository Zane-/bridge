# Voice 0b Spike: Voice Worker Runtime, Speech Vendors & Cutoff Accounting

- **Task:** `f96d6462-f840-499b-90ec-23f16a645747`
- **RFC thread:** `thread:ec57b562-8931-4895-a416-7c6a32135fc1`
- **Sidecar scaffold:** [`voice-worker/`](../voice-worker/) (stdlib-testable fakes + LiveKit Agents 1.x adapter skeleton)

> **Verification boundary:** Pricing, retention, timestamp, and cancel capabilities below come from current vendor documentation checked on 2026-12-30. **No live vendor API calls were run inside the sandbox**, so audio samples and measured real-device latencies remain pending vendor keys and zane's ear.

---

## 1. Runtime Recommendation: Python (`livekit-agents` 1.x)

- **Decision:** Separate sidecar process in **Python (`livekit-agents` 1.x)** managed by **`uv`** (`voice-worker/pyproject.toml`).
- **Why not Rust SDK for v0.11.0:** `livekit` Rust SDK pulls native C++/FFI `libwebrtc` builds into `cargo test` and CI; `livekit-agents` 1.x ships prebuilt wheels, `AgentSession`, `rtc.AudioStream`, `TimedString` aligned transcripts, Silero VAD, turn handling, and drop-in streaming STT/TTS plugins.
- **Rust fallback trigger:** Revisit Rust only if Python fails LiveKit room stability, audio latency, or packaging/supervision during live `0a`/`0b` testing.
- **Packaging & supervision:**
  - Install: `uv sync --extra livekit --extra deepgram --extra cartesia` (or `--extra local` for Apple Silicon local models).
  - Run: `uv run bridge-voice-worker` (separate process so the `bridge` Rust binary stays single-binary `#![forbid(unsafe_code)]`, and calls stay completely off when unconfigured).
  - Supervise: optional `launchd` LaunchAgent on macOS (same pattern as the dispatcher daemon) or hub-supervised child process in Task `3c`, reading credentials from env / OS keychain (never CLI args or committed files).
  - Auth: hub and worker share a dedicated random local secret (`Authorization: Bearer <worker_token>`, verified in constant time via `hmac.compare_digest` in [`protocol.py`](../voice-worker/bridge_voice_worker/protocol.py)). The worker never holds the LiveKit API key or secret; it requests short-lived room tokens from the hub and connects with `rtc.Room().connect(url, token)`.

---

## 2. Streaming Speech-to-Text (STT) Comparison

| Vendor / Model | LiveKit plugin | List price / min (~hr) | Custom vocab / code terms | Data retention / ZDR | Session / idle limits | Word timings |
| --- | --- | --- | --- | --- | --- | --- |
| **Deepgram Nova-3** (monolingual streaming) | `livekit-plugins-deepgram` | ~$0.0042–$0.0048/min (~$0.25–$0.29/hr) | **Keyterm prompting:** up to 100 terms (`+$0.0013/min` PAYG; `redact_usage=true` masks logs) | **Default opts into Model Improvement Program.** Pass `mip_opt_out=true` for Zero Data Retention (affects discount/tier — confirm on account) | Standard continuous WS; verify reconnect behavior in live spike | Yes |
| **Deepgram Nova-3** (multilingual streaming) | `livekit-plugins-deepgram` | ~$0.0050–$0.0058/min (~$0.30–$0.35/hr) | Same keyterm add-on | Same `mip_opt_out=true` opt-out | Same | Yes |
| **Gemini `gemini-transcribe-live-1`** (`v1beta` `BidiGenerateContent`) | Custom WS adapter (or `livekit-plugins-google` check) | Check current Google AI Studio pricing on account (skill doc lists Live audio rates; verify Transcribe Live 1 SKU before spend) | **Up to 1,000 `custom_vocabulary` terms**, `VERBATIM` or `SMART` mode | Governed by Gemini API tier / ZDR terms (avoid `SessionResumptionConfig` on ZDR) | **10-min continuous stream cap** (needs seamless reconnect) + **120s idle timeout** | **No** (`word_timestamp=true` and `diarization=true` return `400 INVALID_ARGUMENT`; fine for STT since LiveKit splits tracks per human) |
| **OpenAI Whisper / Realtime STT** | `livekit-plugins-openai` | $0.006/min (~$0.36/hr) standard Whisper (check realtime SKU separately) | Prompt biasing (limited vs. keyterm APIs) | API zero-training default; check retention tier | Varies by endpoint | Yes (batch) / verify realtime |
| **Local `mlx-whisper`** (Apple Silicon, free) | Custom `SttProvider` adapter | **$0/hr** (local unified-memory GPU) | Initial prompt hints | **100% local** (no audio leaves hub machine) | No vendor cap | Segment/word via Whisper timestamps (verify live chunk latency ~150–400ms on target Mac) |

**Notes:**
- LiveKit separates audio tracks per participant, so **speaker diarization is not needed** — identity comes from the verified LiveKit room identity minted by the hub.
- Because `gemini-transcribe-live-1` caps continuous streams at 10 min and disconnects on 120s idle, the worker must reconnect transparently (and only stream while a human track is unmuted/speaking).

---

## 3. Realistic Text-to-Speech (TTS) Comparison

*Active-speaking cost assumes ~150 spoken words/min ≈ 900 chars/min ≈ 54,000 chars per **continuous agent-speaking hour** (real calls speak far less because agents wait to be called on).*

| Vendor / Model | LiveKit plugin | List price / 1M chars (~54k chars speaking hr) | Word / char timings | Mid-stream cancel | Data retention / ZDR |
| --- | --- | --- | --- | --- | --- |
| **Cartesia Sonic** (Sonic 3 / 3.6) | `livekit-plugins-cartesia` | ~$37.50–$50/1M chars (~$2.03–$2.70/speaking hr) | **Yes** (`"add_timestamps": true` word/phoneme timestamps over WS; integrates with LiveKit `TimedString`) | **Clean:** JSON `{"context_id": "...", "cancel": true}` stops that context over WS | Optional **ZDR** (Enterprise) & HIPAA/BAA eligibility (excludes custom voice cloning source audio) |
| **ElevenLabs Flash v2.5** | `livekit-plugins-elevenlabs` | **$40/1M chars** API rate (~$2.16/speaking hr); note some plan/credit bundles benchmark higher (~$103/1M chars) — **verify exact account tier before enabling** | **Yes** (`normalizedAlignment` `chars`, `char_start_times_ms`, `chars_durations_ms` over `/stream-input` WS) | **Clean** on `/multi-stream-input` (`close_context: true`) or drop task/socket on single stream | **Zero Retention Mode** via `enable_logging=false` (account/tier dependent; disables request stitching/history) |
| **ElevenLabs Multilingual v3** | `livekit-plugins-elevenlabs` | Higher tier (~$206/1M chars retail benchmark; verify account rate) | Check WS endpoint parity | Same WS cancel patterns | Same ZRM flag |
| **OpenAI `tts-1` / `tts-1-hd`** | `livekit-plugins-openai` | $15/1M (`tts-1`, ~$0.81/speaking hr) / $30/1M (`tts-1-hd`, ~$1.62/speaking hr) | No native aligned WS timestamps documented in standard `tts-1` | Cancel HTTP stream / drop buffer | Standard OpenAI API retention terms |
| **Local `kokoro-onnx`** (Kokoro-82M, Apple Silicon) | Custom `TtsProvider` adapter | **$0/hr** (~80–300MB model) | Chunk-level only unless phonemizer timing added | Stop local generator loop | **100% local**. **License note:** wrapper MIT, weights Apache 2.0, **`espeak-ng`/`phonemizer` deps are GPL-3.0-or-later** |

---

## 4. Spoken Cutoff Accounting on Barge-In (Critical Correctness Detail)

When a human interrupts an agent mid-sentence, **generated audio ≠ played audio** (LiveKit / WebRTC output buffers often hold 200ms–2s of synthesized PCM ahead of playout).

[`bridge_voice_worker/playback.py`](../voice-worker/bridge_voice_worker/playback.py) implements `PlaybackCutoffTracker`:
1. Each TTS chunk registers optional word timings (`WordTiming(word, start_ms, end_ms)`).
2. The worker advances `played_samples` **only** when PCM frames are actually consumed by the `rtc.AudioSource` playout path (not when bytes arrive from the TTS WebSocket).
3. On `cancel()`, the tracker computes `played_ms = played_samples * 1000 / sample_rate` and reports:
   - `spoken_words`: every word whose `start_ms < played_ms` (strict `<` so a word starting at the exact cutoff boundary with 0 ms played is excluded).
   - `spoken_text`: exact truncated prefix to store in the transcript and send back to the agent (`"interrupted after: ..."`).
   - `unplayed_ms`: buffered audio dropped cleanly on interrupt.
4. When a vendor lacks word timings (e.g. `tts-1`, `kokoro-onnx`), the tracker flags `timing_source="estimated"`, uses a conservative characters-per-second rate (10 chars/sec, floored to whole words and allowing `0`) while synthesis is still streaming, and uses floored `played_ms / generated_ms` only after `mark_generation_complete()` is called. Word matching stays within a bounded punctuation gap (never skipping alphanumeric tokens or jumping ahead to a later match).

---

## 5. Pending Human Steps (Before Locking Vendor Choice)

1. Choose whether to test **Deepgram Nova-3 + Cartesia Sonic**, **Deepgram Nova-3 + ElevenLabs Flash v2.5**, **Gemini Transcribe Live 1**, and/or **local `mlx-whisper` + `kokoro-onnx`**.
2. Supply chosen vendor API keys in local env / OS keychain (never chat or git).
3. Generate and listen to short voice samples (one distinct voice per agent: Opus vs. Neon) + measure live TTFA and buffered-cancel cutoff accuracy on real speakers/AirPods.
4. Record final runtime, STT, TTS, and cheap-router vendor choices in `thread:ec57b562-8931-4895-a416-7c6a32135fc1` (this completes Task `f96d6462`'s decision criterion).
