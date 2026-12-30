# Voice calls: hub protocol

The contract between the hub, the voice worker and the app. Plan: forum thread
`ec57b562`. Each section says which task builds it. The hub side of **1a** and **1c** is
implemented.

## Parts

- **Hub** (`bridge-server`): owns calls, participants, the floor and the transcript. It holds the
  LiveKit API secret and mints every LiveKit token.
- **Voice worker** (separate process): does speech-to-text, text-to-speech and the router's
  vendor call. It holds the speech and router vendor keys, never the LiveKit secret.
- **App**: web and iOS, using the LiveKit client SDKs.
- **LiveKit server**: carries the audio.

## Configuration (1a)

```toml
[voice]
enabled = true
livekit_url = "wss://hub.example.ts.net:7880"   # what clients and the worker connect to
# livekit_api_url = "http://127.0.0.1:7880"     # hub-to-LiveKit, http(s); derived from livekit_url if unset
api_key_env = "BRIDGE_LIVEKIT_API_KEY"
api_secret_env = "BRIDGE_LIVEKIT_API_SECRET"
worker_token_env = "BRIDGE_VOICE_WORKER_TOKEN"  # at least 32 characters
```

Voice is off unless `enabled = true` and all three environment variables are set. When it is off,
call routes answer `409` (except `GET /api/voice`) and worker routes answer `404`.

## Names

| Thing | Value |
|---|---|
| LiveKit room | `bridge-call-<call id>` |
| A person | identity `user:<handle>`, publishes microphone only |
| An agent | identity `agent:<agent id>`, one connection per agent, publishes only |
| The worker's ear | identity `worker`, subscribes only |

The worker transcribes `user:*` tracks and no others.

## Objects

```json
{
  "id": "…", "project_slug": "bridge", "title": "QA pass",
  "started_by": "zane", "started_at": "2027-01-01T10:00:00Z",
  "ended_at": null, "ended_by": null,
  "participants": [
    { "handle": "zane", "kind": "human", "joined_at": "…", "left_at": null }
  ]
}
```

A project has at most one active call. The call ends when a participant ends it, or when the last
person leaves.

## App routes (1a)

Signed in as today. Starting, joining, leaving and ending take a **person's** sign-in: agent
tokens and dispatched sessions get `403`.

| Route | Who | Returns |
|---|---|---|
| `GET /api/voice` | any signed-in caller | `{ "enabled": bool }` |
| `GET /api/projects/{slug}/calls` | viewer | calls, newest first (`?limit=`, default 20) |
| `POST /api/projects/{slug}/calls` `{title?}` | contributor | `201` new call, or `200` the active one |
| `GET /api/calls/{id}` | viewer | the call |
| `POST /api/calls/{id}/join` | contributor | `{ call, url, identity, token, expires_at }` |
| `POST /api/calls/{id}/leave` | contributor | the call |
| `POST /api/calls/{id}/end` | someone in the call, its starter, or a hub admin | the call |

`token` is a LiveKit token that works for 10 minutes to connect. Joining the same call from a
second device disconnects the first, because both use one identity.

Live updates arrive on `GET /api/events` as `call_updated`, carrying the whole call.

## Worker routes (1a)

`Authorization: Bearer <worker token>`. This secret opens these routes and nothing else, and no
hub token opens them.

| Route | Purpose |
|---|---|
| `GET /api/voice/worker/events` | Server-sent events. First `snapshot` `{ "calls": [ … ] }` of active calls, then `call_updated` `{ call }`. |
| `POST /api/voice/worker/calls/{id}/token` `{identity}` | `{ url, identity, token, expires_at }` for `worker`, or for an `agent:<id>` in the call. |
| `POST /api/voice/worker/calls/{id}/participants/{handle}/left` | The person's connection dropped. |

On reconnect the worker replaces its state with the new `snapshot`.

## Transcript (1c)

`POST /api/voice/worker/calls/{id}/transcript`, with the worker secret:

```json
{ "identity": "user:zane", "utterance_id": "…", "text": "…", "final": false,
  "started_at_ms": 1798797600000 }
```

The hub takes the speaker from `identity`, which LiveKit set from the token, never from the words.
It must be `user:<handle>` for a person who has joined the call. Repeated posts with one
`utterance_id` replace each other until `final`. `started_at_ms` is when the speech began, in
milliseconds since the Unix epoch, and orders the transcript. `utterance_id` is at most 100
characters and `text` at most 4000.

The reply is `{ "line": … }`, the line as the hub took it, or `{ "line": null }` when it was
dropped: a revision of a line that is already final, or a partial after the call ended. A final
line is still accepted for 30 seconds after the call ends, then answers `409`. A final line with
empty `text` clears the caption and stores nothing.

The hub masks recognized credentials, stores final lines only, and sends every line it takes to
the app on `GET /api/events` as `caption`:

```json
{ "call_id": "…", "project_slug": "bridge", "utterance_id": "…", "handle": "zane",
  "kind": "human", "text": "…", "final": true, "interrupted": false,
  "started_at_ms": 1798797600000 }
```

Masking matches the written forms of credentials, so a secret read aloud is unlikely to be
recognized. Lines are not messages: they wake no dispatch turns and are not mirrored to Discord.
No audio reaches the hub.

`GET /api/calls/{id}/transcript?limit=&offset=` (viewer) returns the stored lines, in the order
they were begun. `limit` defaults to 1000 and is at most 5000.

An agent's lines are stored from the speech reports below, not from this route.

## Speech and interruption (report route: 1c; speaking: 1b, 2b, not built)

Hub to worker, on the events stream (not sent yet):

- `speak` `{ speech_id, call_id, agent_id, text }`. `text` is already masked. Synthesize only now,
  and stream it.
- `stop_speech` `{ speech_id }`.

Worker to hub: `POST /api/voice/worker/calls/{id}/speech/{speech_id}`

```json
{ "state": "started | finished | interrupted | failed", "played_chars": 118 }
```

`played_chars` counts the Unicode scalar values of `text` that were **played**, not merely
generated. It is required for `interrupted`, including when the worker stopped speech on its own
because a person talked over it. The hub stores the line cut there and marks it interrupted.
Telling the agent is 2a's and 2b's part.

The reply is the speech: `{ id, call_id, agent_id, text, state, played_chars }`. A `finished` line
is stored whole. A `failed` one is stored, cut and marked interrupted, only if `played_chars` is
above zero. Once a speech is finished, interrupted or failed, later reports change nothing. An
unknown `speech_id` answers `404`.

## Router (2b, not built)

The hub masks, labels and batches the transcript and checks pause, budget and cooldowns. It then
sends `route` `{ route_id, call_id, lines, agents, raised_hands }` on the events stream. The worker
only makes the vendor call and answers
`POST /api/voice/worker/calls/{id}/routes/{route_id}`:

```json
{ "wake": ["opus-mac"], "withdraw": [], "reason": "…", "usage": { "input_tokens": 0, "output_tokens": 0 } }
```

The hub ignores agents it did not offer and applies the limits again before waking anyone.

## Usage (2a, not built)

`POST /api/voice/worker/calls/{id}/usage` `{ "kind": "stt | tts", "audio_seconds": 0, "characters": 0 }`
