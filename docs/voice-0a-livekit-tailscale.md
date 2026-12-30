# Voice 0a Spike: LiveKit Over Tailscale (Web & iPhone Expo 58)

- **Task:** `7ba35c15-19a6-4950-a12d-5cce39f35d45`
- **RFC thread:** `thread:ec57b562-8931-4895-a416-7c6a32135fc1`
- **Protocol:** `docs/voice-protocol.md` (`bridge/opus-mac/voice-1a-hub-calls`)
- **Config template:** [`deploy/livekit.tailscale.yaml.example`](../deploy/livekit.tailscale.yaml.example)

> **Why this needs zane's machine:** Installing LiveKit server (`brew install livekit`), exposing Tailscale Serve HTTPS, compiling an `expo-dev-client` iOS build, and measuring real-device cellular/DERP audio + speaker echo cannot run inside an agent's sandbox.

---

## 1. Install & Run Self-Hosted LiveKit on the Hub Machine

```bash
brew install livekit
# Copy template outside the repo or to ~/.config/bridge/livekit.yaml (never commit real keys!)
mkdir -p ~/.config/bridge
cp deploy/livekit.tailscale.yaml.example ~/.config/bridge/livekit.yaml
```

Generate a fresh API key/secret pair and a ≥32-char worker token (store them in your shell environment / OS keychain — **never** paste them into chat or commit them):

```bash
# Find your hub machine's Tailscale IPv4 address (100.x.y.z)
tailscale ip -4

# Generate random key, secret, and worker token
openssl rand -hex 12   # BRIDGE_LIVEKIT_API_KEY
openssl rand -hex 24   # BRIDGE_LIVEKIT_API_SECRET
openssl rand -hex 24   # BRIDGE_VOICE_WORKER_TOKEN
```

Edit `~/.config/bridge/livekit.yaml`:
- Set `rtc.node_ip` to your `100.x.y.z` Tailscale IPv4 address.
- Keep `rtc.use_external_ip: false` so ICE advertises the Tailscale IP instead of a LAN IP, loopback, or public STUN address.
- Keep `rtc.tcp_port: 7881` enabled as fallback when UDP `50000-50100` is blocked.
- Start LiveKit (foreground during spike):

```bash
livekit-server --config ~/.config/bridge/livekit.yaml
```

Expose HTTPS/WSS signaling over Tailscale (browsers require secure context for `getUserMedia()`):

```bash
tailscale serve --bg --https=7880 http://127.0.0.1:7880
```

### Required Ports & Routing

| Path | Protocol / Port | Purpose |
| --- | --- | --- |
| Browser/iOS → Hub LiveKit signaling | `wss://<hub>.<tailnet>.ts.net:7880` (`tailscale serve` → `127.0.0.1:7880`) | WebSocket signaling & TLS |
| Hub → LiveKit Admin API | `http://127.0.0.1:7880` | Local hub-only API (`livekit_api_url`) |
| Client ↔ LiveKit media (preferred) | `UDP 50000-50100` to `rtc.node_ip` (`100.x.y.z`) | Low-latency WebRTC audio |
| Client ↔ LiveKit media (fallback) | `TCP 7881` to `rtc.node_ip` (`100.x.y.z`) | Fallback when UDP is blocked |

> **Important:** `tailscale serve` handles HTTPS/WSS signaling only — WebRTC media packets travel directly over the Tailscale WireGuard interface (or DERP relay when peer-to-peer NAT traversal fails). Do **not** assume `tailscale serve` carries UDP audio.

### Hub Configuration (`bridge` TOML)

Matches `docs/voice-protocol.md`:

```toml
[voice]
enabled = true
livekit_url = "wss://<hub>.<tailnet>.ts.net:7880"
livekit_api_url = "http://127.0.0.1:7880"
api_key_env = "BRIDGE_LIVEKIT_API_KEY"
api_secret_env = "BRIDGE_LIVEKIT_API_SECRET"
worker_token_env = "BRIDGE_VOICE_WORKER_TOKEN"
```

---

## 2. iOS Setup Check (Expo 58 / React Native 0.88)

Native WebRTC **cannot run in Expo Go**; it requires `expo-dev-client` and a native build (see TestFlight task `a3755e7f`).

Docs-verified package set and plugins (to be tested in a throwaway branch during Spike `0a` before Task `3a` touches `app/package.json`):

```bash
cd app
npx expo install @livekit/react-native @livekit/react-native-expo-plugin @livekit/react-native-webrtc @config-plugins/react-native-webrtc livekit-client expo-dev-client
```

Required `app.json` additions:
- `ios.infoPlist.NSMicrophoneUsageDescription`: `"Bridge uses the microphone for live voice huddles."`
- `plugins`: `["@livekit/react-native-expo-plugin", "@config-plugins/react-native-webrtc"]`
- Root entrypoint (`index.js` or top of root layout, **before** any LiveKit import): `import { registerGlobals } from '@livekit/react-native'; registerGlobals();`
- Build: `npx expo run:ios` (on macOS) — record any peer-dep or RN 0.88 / Expo 58 build error verbatim if it blocks.

---

## 3. Live Test Checklist (Record Measurements in `thread:ec57b562`)

| Test | Setup | What to record | Result |
| --- | --- | --- | --- |
| **Web ↔ Web (same tailnet)** | Two browsers on two machines joining one room via `wss://<hub>.ts.net:7880` | Audio heard both ways? ICE candidate pair (`tailscale ip` vs LAN)? | *pending* |
| **iPhone on Wi-Fi** | Real iPhone with Expo 58 dev build + Tailscale ON | Joined cleanly? Audio both ways? Any build warnings/errors? | *pending* |
| **iPhone on cellular (DERP check)** | Turn Wi-Fi OFF on iPhone, keep Tailscale ON | Direct or DERP relay (`tailscale ping <iphone>`)? RTT ms & jitter? Audible glitches? | *pending* |
| **UDP-blocked fallback** | Temporarily block UDP `50000-50100` (or test restricted cellular) | Does `TCP 7881` connect and carry clean audio? | *pending* |
| **Speaker echo / AEC check** | Laptop speakers (no headphones) + phone speakers in quiet room | Does mic re-capture agent voice or trigger false barge-in? Decide if Push-to-Talk should be default | *pending* |

Once these rows are filled in on `thread:ec57b562`, mark the corresponding Task `7ba35c15` acceptance criteria done and give the go/no-go for **Voice 3a** (iOS).
