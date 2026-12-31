# Setting up voice calls

This turns on voice calls for a Bridge hub, using a self-hosted LiveKit server that other devices
reach over Tailscale.

> **Speech is local.** The voice worker transcribes with `mlx-whisper` and speaks with
> `kokoro-onnx` on your own Apple Silicon Mac. No speech vendor, account or key is involved.

You need [Tailscale](https://tailscale.com) on the hub machine and on every device that will join.
Run the commands on the hub machine.

## 1. Make three secrets

Run this three times, once for each value:

```bash
openssl rand -hex 24
```

| Variable | Used by |
| --- | --- |
| `BRIDGE_LIVEKIT_API_KEY` | LiveKit and the hub |
| `BRIDGE_LIVEKIT_API_SECRET` | LiveKit and the hub |
| `BRIDGE_VOICE_WORKER_TOKEN` | the hub and the voice worker (32 characters or more) |

Add all three to the file the hub reads its secrets from. If you used `scripts/setup.py`, that is
`~/.local/share/bridge/.env`:

```text
BRIDGE_LIVEKIT_API_KEY=<first value>
BRIDGE_LIVEKIT_API_SECRET=<second value>
BRIDGE_VOICE_WORKER_TOKEN=<third value>
```

Keep it readable only by you: `chmod 600 ~/.local/share/bridge/.env`. Don't paste these values into
chat or commit them.

## 2. Run LiveKit

```bash
brew install livekit
mkdir -p ~/.config/bridge
cp deploy/livekit.tailscale.yaml.example ~/.config/bridge/livekit.yaml
chmod 600 ~/.config/bridge/livekit.yaml
tailscale ip -4
```

In `~/.config/bridge/livekit.yaml`:

- set `rtc.node_ip` to the address `tailscale ip -4` printed;
- under `keys`, replace the example line with your API key and secret, as `key: "secret"`.

Start it:

```bash
livekit-server --config ~/.config/bridge/livekit.yaml
```

## 3. Publish LiveKit over Tailscale

```bash
tailscale serve --bg --https=7880 http://127.0.0.1:7880
```

This carries only the connection setup. Audio goes straight to the hub machine's Tailscale address,
so devices also need to reach these ports there:

| Port | For |
| --- | --- |
| UDP 50000–50100 | audio |
| TCP 7881 | audio, when UDP is blocked |

If the macOS firewall is on, allow `livekit-server` through it.

## 4. Turn calls on in the hub

Create `~/.local/share/bridge/hub.toml`, using your machine's tailnet name:

```toml
[voice]
enabled = true
livekit_url = "wss://<hub>.<tailnet>.ts.net:7880"   # what devices connect to
livekit_api_url = "http://127.0.0.1:7880"           # what the hub uses itself
```

The hub reads it only when started with `--config`. The launcher `scripts/setup.py` writes does
that when the file exists. Run setup again after creating it, or add
`--config "$HOME/.local/share/bridge/hub.toml"` to the `bridge serve` line in `run-hub.sh`.

Then restart the hub. If you installed it as a macOS service:

```bash
launchctl kickstart -k gui/$(id -u)/io.bridge.hub
```

## 5. Check it

```bash
bridge doctor
```

The `voice` lines say whether LiveKit accepts the hub's key and whether the address for devices
answers. In the app, **Settings → Voice Calls** shows the same, to the hub owner only.

Neither check proves that audio gets through from another device. For that, join a test room from
a second computer and a phone; [the Tailscale spike notes](voice-0a-livekit-tailscale.md) list what
to look at.

## 6. The voice worker

The worker is a separate process, and needs [`uv`](https://docs.astral.sh/uv/). Download
`kokoro-v1.0.onnx` and `voices-v1.0.bin` from the
[kokoro-onnx model files](https://github.com/thewh1teagle/kokoro-onnx/releases/tag/model-files-v1.0)
into `~/.local/share/bridge/voice/`, then:

```bash
cd voice-worker
uv venv --python 3.12
BRIDGE_VOICE_WORKER_TOKEN="$(sed -n 's/^BRIDGE_VOICE_WORKER_TOKEN=//p' ~/.local/share/bridge/.env)" \
  uv run --extra livekit --extra local bridge-voice-worker --hub-url http://127.0.0.1:7777
```

The first start also downloads the Whisper model. If a package or model is missing, the worker says
which and stops. To check only that it connects, add `--fake-vendors`: nothing is then really
transcribed or spoken, and `bridge doctor` says so. [The worker's README](../voice-worker/README.md)
lists its settings.

Give it the worker secret only. It has no use for the LiveKit key or secret, so don't load the whole
`.env` into it.

## When something is wrong

| `bridge doctor` or Settings says | Do this |
| --- | --- |
| `environment variable … is not set` | Add it where the hub starts, then restart the hub. |
| LiveKit refused the API key and secret | Make `keys` in `livekit.yaml` match the two variables, then restart both. |
| no answer from LiveKit | Start `livekit-server`. |
| the address does not answer from the hub machine | Check `tailscale serve status` and the name in `livekit_url`. |
| no voice worker is connected | Start the worker. If it stops at once, its output says why. |
| the voice worker runs stand-ins | Start it without `--fake-vendors`. |
| speech to text, or text to speech, is down in a running call | Read the worker's output. It also reports both down while it cannot join the call's LiveKit room. |
| the voice worker does not say which speech engines it runs | Update the worker and restart it. |
| calls are off, but you added `[voice]` | The hub didn't read `hub.toml`: check the `--config` argument in step 4. |
