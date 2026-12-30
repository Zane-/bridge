# Bridge Voice Worker (`voice-worker/`)

Optional Python sidecar for **Bridge v0.11.0 Voice Huddles**. Keeps the Rust hub a single binary (`#![forbid(unsafe_code)]`) with zero native `libwebrtc` build dependencies; when unconfigured, Voice Huddles remain off.

## Guarantees
- **Separate secret-authenticated process:** Hub ↔ Worker requests send `Authorization: Bearer <worker_token>` (≥32 chars, checked in constant time via `hmac.compare_digest` / SHA-256 digest on the hub). The worker **never** holds the LiveKit API key or secret; it requests short-lived room tokens from the hub and connects with `rtc.Room().connect(url, token)`.
- **Human-only track subscription + echo guard:** Connects with `RoomOptions(auto_subscribe=False)` and subscribes explicitly only to remote `user:*` audio tracks (never `agent:*` or `worker`). As a backstop to client WebRTC AEC, `EchoGuard` holds 1–2 word partials that match the agent's active/tail line and suppresses multi-word echoed phrases so speaker bleed neither becomes a transcript line nor interrupts that agent, while explicit human barge-ins (`"stop"`, `"wait"`, `"hold on"`) still interrupt immediately. **Known limit:** a *final* result of 1 word (or 2 short words under 12 chars) from an agent's own line — e.g. when the agent pauses after a short phrase — can still become a caption and interrupt that agent (intentional trade-off against swallowing real replies like `"yes"`; verify on real speakers in Voice 3d).
- **Second-device & drop resilience:** Skips `left` reports when LiveKit disconnects a participant for `DUPLICATE_IDENTITY` (or the identity is still in the room), and applies a short grace period (`participant_left_grace_secs`) cancelled by reconnect. Retries failed room joins and mid-call room disconnects with exponential backoff while reporting `{"stt": "down", "tts": "down"}` until connected.
- **On-demand streaming synthesis & exact cutoff tracking:** Synthesizes strictly when `speak` arrives (never on participant join or hand raise), streams chunks straight to `AgentPublisher.play_chunk`, selects a distinct `voice_id` per agent from `BRIDGE_VOICE_MAP`, and reports `{"state": "started|finished|interrupted|failed", "played_chars": N}` counted strictly from **played** PCM samples (conservative rate fallback while streaming untimed audio, bounded word matching, verbatim offsets).
- **Vendor outage reporting & reconnect recovery:** Reconnects to `GET /api/voice/worker/events` with exponential backoff and replaces state from the new `snapshot`. Reports vendor health to `POST /api/voice/worker/calls/{id}/status` as `{"stt": "ok|down", "tts": "ok|down"}` on transitions and after each `snapshot` so recovery clears stale outages. Retries failed STT streams automatically without dropping the human track pump.
- **Mask-once router split:** Hub masks secrets, attaches verified speaker/role metadata, and enforces budgets/cooldowns; the worker's stateless `route()` call only executes the vendor call (hub re-validates every returned `agent_id`).
- **Hermetic fakes (zero dependencies):** Core modules and all unit/E2E tests run with Python 3.11+ stdlib only — no LiveKit wheels or vendor keys required.

## Running tests & self-test
```bash
python3 -m unittest discover -s voice-worker/tests -v
PYTHONPATH=voice-worker python3 -m bridge_voice_worker.worker --self-test
```

## Running against a Bridge hub (fake vendors until Voice 0b picks real vendors)
```bash
export BRIDGE_HUB_URL="http://127.0.0.1:4100"
export BRIDGE_VOICE_WORKER_TOKEN="..."  # same >=32-char secret configured on hub
export BRIDGE_VOICE_MAP='{"opus-mac":"voice-opus","neon-mac":"voice-neon"}'
uv run bridge-voice-worker --fake-vendors
```

## Installing with LiveKit & vendors (when ready)
```bash
cd voice-worker
uv sync --extra livekit --extra deepgram --extra cartesia
# Or add --extra elevenlabs, --extra openai, --extra google, or --extra local
```

See [`docs/voice-protocol.md`](../docs/voice-protocol.md) for the hub protocol and [`docs/voice-0b-worker-and-vendors.md`](../docs/voice-0b-worker-and-vendors.md) for vendor pricing, retention/ZDR, word-timing, and cancellation notes.
