# Bridge Voice Worker (`voice-worker/`)

Optional Python sidecar for **Bridge v0.11.0 Voice Huddles**. Keeps the Rust hub a single binary (`#![forbid(unsafe_code)]`) with zero native `libwebrtc` build dependencies; when unconfigured, Voice Huddles remain off.

## Guarantees
- **Separate secret-authenticated process:** Hub ↔ Worker requests send `Authorization: Bearer <worker_token>` (≥32 chars, checked in constant time via `hmac.compare_digest` / SHA-256 digest on the hub). The worker **never** holds the LiveKit API key or secret; it requests short-lived room tokens from the hub and connects with `rtc.Room().connect(url, token)`.
- **Human-only track subscription + echo guard & barge-in gating:** Connects with `RoomOptions(auto_subscribe=False)` and subscribes explicitly only to remote `user:*` audio tracks (never `agent:*` or `worker`). As a backstop to client WebRTC AEC, `EchoGuard` retains active speech and a 2.5 s post-speech window for slow STT finalization (plus a 6-word cushion when untimed TTS like Kokoro is interrupted), applying the tail only when VAD audio onset fell during speech or within the 250 ms post-speech acoustic allowance (`onset_ms`, to be tuned on real speakers in Voice 3d; providers without onset timestamps fall back to the 600 ms window). It suppresses exact, fuzzy (ASR-drift), cross-turn, and short 2-word final echoed phrases while never forgiving an unaligned command/negation word (e.g. `"don't restart the hub"`, `"No, merge the pull request"`), a dropped negation from the agent's line, or a non-exact ordinary-word change whose residual words contain a digit or have a low joined character ratio (`< 0.4`, e.g. `"set the timeout to 60 seconds"`, `"close the pull request and restart the hub"`). Barge-in is decoupled from transcript acceptance via `should_barge_in`: explicit commands (`"stop"`, `"wait"`, `"hold on"`, `"hang on"`, `"excuse me"`, `"pause"`, `"quiet"`, `"cancel"`, `"shh"`) interrupt immediately even on partials; backchannels (`"yeah"`, `"okay"`, `"right"`, `"mm-hmm"`, `"got it"`) and 1-word non-command fragments never interrupt; other speech interrupts at ≥3 tokens (partial) or ≥2 tokens (final). While an agent is speaking in a call, local STT raises its VAD threshold by `active_speech_vad_multiplier` (default `1.5×`, `0.015 → 0.0225`). **Known limit:** a *1-word* final from an agent's own line can still appear as a caption (though it no longer interrupts that agent unless it is an explicit barge-in command); while the agent is speaking or within the 250 ms post-speech onset allowance (600 ms without onset timestamps), a human reply that literally repeats the agent's own words or replaces an ordinary word with a similarly spelled one (e.g. `"use Redis for the cache"` vs Postgres, `"disable the flag in production"` vs enable, or `"first restart the hub"`) can still be suppressed as echo; verify on real speakers in Voice 3d.
- **Second-device & drop resilience:** Skips `left` reports when LiveKit disconnects a participant for `DUPLICATE_IDENTITY` (or the identity is still in the room), and applies a short grace period (`participant_left_grace_secs`) cancelled by reconnect. Retries failed room joins and mid-call room disconnects with exponential backoff while reporting `{"stt": "down", "tts": "down"}` until connected.
- **On-demand streaming synthesis & exact cutoff tracking:** Synthesizes strictly when `speak` arrives (never on participant join or hand raise), streams chunks straight to `AgentPublisher.play_chunk`, speaks in the `voice_id` the hub names for that agent (falling back to `BRIDGE_VOICE_MAP`), and reports `{"state": "started|finished|interrupted|failed", "played_chars": N}` counted strictly from **played** PCM samples (conservative rate fallback while streaming untimed audio, bounded word matching, verbatim offsets).
- **Vendor outage reporting & reconnect recovery:** Reconnects to `GET /api/voice/worker/events` with exponential backoff and replaces state from the new `snapshot`. Reports vendor health to `POST /api/voice/worker/calls/{id}/status` as `{"stt": "ok|down", "tts": "ok|down"}` on transitions and after each `snapshot` so recovery clears stale outages. Retries failed STT streams automatically without dropping the human track pump.
- **Mask-once router split:** Hub masks secrets, attaches verified speaker/role metadata, and enforces budgets/cooldowns; the worker's stateless `route()` call only executes the vendor call (hub re-validates every returned `agent_id`).
- **Hermetic fakes (zero dependencies):** Core modules and all unit/E2E tests run with Python 3.11+ stdlib only — no LiveKit wheels or vendor keys required.

## Running tests & self-test
```bash
python3 -m unittest discover -s voice-worker/tests -v
PYTHONPATH=voice-worker python3 -m bridge_voice_worker.worker --self-test
```

## Running against a Bridge hub (real local speech — default)
Running **without** `--fake-vendors` uses local **`mlx-whisper`** (STT) and **`kokoro-onnx`** (TTS) on Apple Silicon ($0 spend, zero cloud audio egress):

```bash
cd voice-worker
uv venv --python 3.12
uv sync --extra livekit --extra local
# Download kokoro-v1.0.onnx and voices-v1.0.bin into ~/.local/share/bridge/voice/
# from https://github.com/thewh1teagle/kokoro-onnx/releases/tag/model-files-v1.0

export BRIDGE_HUB_URL="http://127.0.0.1:4100"
export BRIDGE_VOICE_WORKER_TOKEN="..."  # same >=32-char secret configured on hub
# The hub gives each agent its own voice; change them in Settings → Voice Calls.
# Optional default for an agent the owner has not chosen a voice for:
# export BRIDGE_VOICE_MAP='{"claude-dev":"af_heart","gemini-dev":"am_michael"}'
# export BRIDGE_MLX_WHISPER_MODEL="mlx-community/whisper-large-v3-turbo"
# export BRIDGE_MLX_WHISPER_PROMPT="Bridge, claude-dev, gemini-dev, Claude, Gemini, bridge-dispatch, ..."
# export BRIDGE_STT_VAD_RMS_THRESHOLD=0.015         # idle RMS gate (raise on loud speakers)
# export BRIDGE_STT_ACTIVE_SPEECH_VAD_MULTIPLIER=1.5  # VAD multiplier while an agent speaks
# export BRIDGE_STT_MIN_UTTERANCE_SECS=0.20         # voiced audio needed before Whisper runs
# export BRIDGE_ECHO_TAIL_WINDOW_MS=2500            # post-speech echo retention window (ms)
# export BRIDGE_ECHO_ONSET_TAIL_WINDOW_MS=250       # post-speech onset allowance (ms); no-onset fallback stays 600 ms
# export BRIDGE_ECHO_CUTOFF_CUSHION_WORDS=6         # extra echo words for untimed TTS cutoffs
# export BRIDGE_BARGE_IN_MIN_PARTIAL_TOKENS=3       # non-command partial words to interrupt
# export BRIDGE_BARGE_IN_MIN_FINAL_TOKENS=2         # non-command final words to interrupt
# export BRIDGE_KOKORO_MODEL_PATH="$HOME/.local/share/bridge/voice/kokoro-v1.0.onnx"
# export BRIDGE_KOKORO_VOICES_PATH="$HOME/.local/share/bridge/voice/voices-v1.0.bin"
uv run bridge-voice-worker
```

Pass `--fake-vendors` only for hermetic hub/LiveKit smoke tests without local models. Missing dependencies, Kokoro model files, or a failed model download fail fast with exit code `2` (never silently falling back to fakes). Set `BRIDGE_VOICE_LOG_LEVEL=DEBUG` to see utterances discarded for being too short.

## The router (optional)
The router is a cheap model that looks at what people said at a pause and picks which agents, if any, should draft a reply and raise a hand. It works with any OpenAI-compatible `/chat/completions` endpoint and is **off unless the URL and model are set**: without it, agents answer only when addressed or called on.

```bash
export BRIDGE_ROUTER_URL="http://127.0.0.1:11434/v1"  # https:// unless on this machine
export BRIDGE_ROUTER_MODEL="…"
# export BRIDGE_ROUTER_API_KEY="…"
# export BRIDGE_ROUTER_INPUT_USD_PER_MTOK=0.10        # so the call's cost includes the router
# export BRIDGE_ROUTER_OUTPUT_USD_PER_MTOK=0.40
```

A hosted endpoint receives the call's transcript, with secrets masked by the hub. The model and host are shown in the call's disclosure. The rules the hub applies are in [`docs/voice-protocol.md`](../docs/voice-protocol.md).

## Installing with optional cloud fallbacks (future)
```bash
cd voice-worker
uv sync --extra livekit --extra deepgram --extra cartesia
# Or add --extra elevenlabs, --extra openai, or --extra google
```

See [`docs/voice-protocol.md`](../docs/voice-protocol.md) for the hub protocol and [`docs/voice-0b-worker-and-vendors.md`](../docs/voice-0b-worker-and-vendors.md) for vendor pricing, retention/ZDR, word-timing, and cancellation notes.
