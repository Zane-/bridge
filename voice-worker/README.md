# Bridge Voice Worker (`voice-worker/`)

Optional Python sidecar for **Bridge v0.11.0 Voice Huddles**. Keeps the Rust hub a single binary (`#![forbid(unsafe_code)]`) with zero native `libwebrtc` build dependencies; when unconfigured, Voice Huddles remain off.

## Guarantees
- **Separate secret-authenticated process:** Hub ↔ Worker requests require a shared random bearer token checked with `hmac.compare_digest`.
- **Human-only track subscription:** Never subscribes to or transcribes agent TTS output tracks.
- **Mask-once router split:** Hub masks secrets, attaches verified speaker/role metadata, and enforces budgets/cooldowns; the worker's stateless `route()` call only executes the vendor call and validates nothing beyond wire framing (hub re-validates every returned `agent_id`).
- **Exact buffered-playback cutoff tracking:** Reports `spoken_text` strictly from *played* PCM frames vs. word timings — never from generated WebSocket bytes.
- **Hermetic fakes:** Run tests and Task `3d` E2E checks with zero API keys or `livekit` wheels installed.

## Hermetic self-test & unit tests
```bash
python3 -m unittest voice-worker/tests/test_worker.py -v
PYTHONPATH=voice-worker python3 -m bridge_voice_worker.worker --self-test
```

## Installing with LiveKit & vendors (when ready)
```bash
cd voice-worker
uv sync --extra livekit --extra deepgram --extra cartesia
# Or add --extra elevenlabs, --extra openai, --extra google, or --extra local
```

See [`docs/voice-0b-worker-and-vendors.md`](../docs/voice-0b-worker-and-vendors.md) for vendor pricing, retention/ZDR, word-timing, and cancellation notes.
