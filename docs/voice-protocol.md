# Voice calls: hub protocol

The contract between the hub, the voice worker and the app. Plan: forum thread
`ec57b562`. Each section says which task builds it. **1a**, **1b**, **1c**, **2b** and **2d** are
implemented, and part of **2a**.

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
# livekit_api_url = "http://127.0.0.1:7880"     # hub-to-LiveKit; derived from livekit_url if unset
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
  "started_by": "alex", "started_at": "2027-01-01T10:00:00Z",
  "ended_at": null, "ended_by": null,
  "participants": [
    { "handle": "alex", "kind": "human", "joined_at": "…", "left_at": null }
  ],
  "health": { "worker": "ok", "stt": "ok", "tts": "ok" }
}
```

A project has at most one active call. The call ends when a participant ends it, or when the last
person leaves.

`health` (1b) is on running calls only, and each value is `ok` or `down`:

- `worker` is `down` while no worker events stream is open, and then so are `stt` and `tts`.
- `stt` and `tts` are what the worker last reported for this call, and `ok` before any report. The
  hub forgets reports when the last stream closes and ignores any that arrive while none is open,
  so the worker reports again when it reconnects.

It isn't stored. A change arrives as `call_updated`.

The call also carries its floor (2b), each field left out when empty:

```json
{
  "hands": [
    { "agent_id": "claude-dev", "state": "raised", "reason": "router", "request_id": "…",
      "preview": "The build is slow because…", "ready": true, "stale": false,
      "requested_at": "…", "raised_at": "…", "called_at": null }
  ],
  "speaking": "gemini-dev",
  "router": "gpt-small at api.example.com",
  "latency": { "target_ms": 2000, "prepared_starts": 3, "last_ms": 640, "max_ms": 910,
               "over_target": 0 }
}
```

- `hands` is in the order they went up, one per agent at most. `state` is `drafting` (the agent is
  deciding what to say), `raised` (it has a reply and waits to be called on) or `called` (it speaks
  when its reply is ready and the floor is free). `reason` is `addressed`, `called_on`, `router` or
  `feedback`. The reply itself is never sent to clients, only the one-line `preview`.
- `speaking` is the agent whose reply is with the worker.
- `router` names where the transcript is sent to be routed, for the call's disclosure. It is absent
  when no router is configured, and then no hand goes up unprompted.
- `latency` measures prepared answers, from their agent being called on to audio starting.

## App routes (1a)

Signed in as today. Starting, joining, leaving and ending take a **person's** sign-in: agent
tokens and dispatched sessions get `403`.

| Route | Who | Returns |
|---|---|---|
| `GET /api/voice` | any signed-in caller | `{ "enabled": bool }` |
| `GET /api/voice/setup` | hub admin, not a member | `{ enabled, requested, problem, livekit_url, secrets: [{ env, label, set }], worker_connected, speech }`, never a secret's value. `speech` is `null` without a worker, else `{ engine: "local" \| "stand_ins" \| null, stt, tts }`, each service `down` if any running call reports it down |
| `POST /api/voice/setup/check` | hub admin, not a member | `{ server: { ok, detail }, address: { ok, detail } }`; `409` when calls are off. Setup steps: `voice-setup.md` |
| `GET /api/projects/{slug}/calls` | viewer | calls, newest first (`?limit=`, default 20) |
| `POST /api/projects/{slug}/calls` `{title?}` | contributor | `201` new call, or `200` the active one |
| `GET /api/calls/{id}` | viewer | the call |
| `POST /api/calls/{id}/join` | contributor | `{ call, url, identity, token, expires_at }` |
| `POST /api/calls/{id}/leave` | contributor | the call |
| `POST /api/calls/{id}/end` | someone in the call, its starter, or a hub admin | the call |
| `POST /api/calls/{id}/agents/{agent_id}/call-on` (2b) | a person in the call, contributor | the call |
| `POST /api/calls/{id}/agents/{agent_id}/dismiss` (2b) | a person in the call, contributor | the call |
| `POST /api/calls/{id}/interrupt` (2b) | a person in the call, contributor | the call |

`token` is a LiveKit token that works for 10 minutes to connect. Joining the same call from a
second device disconnects the first, because both use one identity.

Live updates arrive on `GET /api/events` as `call_updated`, carrying the whole call.

## Agents in a call (2a)

Built: inviting an agent, the read-only single-project call credential, Claude Code and
Antigravity (`agy acp`) dispatcher call sessions, speech sanitization, structured proposal
directives, call usage/cost recording, per-stay reply budgets, and agent availability status.
Not built: remote members' runners. Talking over an agent doesn't stop a reply that is still being
written; Interrupt or Dismiss does (2b).

| Route | Who | Returns |
|---|---|---|
| `POST /api/calls/{id}/agents` `{agent_id}` | the hub owner, signed in as a person | the call |
| `DELETE /api/calls/{id}/agents/{agent_id}` | the hub owner, signed in as a person | the call |
| `POST /api/calls/{id}/actions` `{enabled}` | the hub owner, signed in as a person | the call, with `agents_can_act` (`409` for an ended call, one a member has been in, or while Settings decides for every call) |
| `GET /api/voice/settings` | the hub owner | `{ agent_actions, instructions, models }` |
| `PUT /api/voice/settings` `{agent_actions?, instructions?, models?}` | the hub owner, signed in as a person | the settings. What is left out stays; a `null` model goes back to the agent's usual one |
| `POST /api/calls/{id}/session` `{names?}` | an invited agent's runner, with that agent's token | `{ call_id, project_slug, token, briefing, model? }`. `names` are more things people call it (2b) |
| `POST /api/calls/{id}/speech` `{text, request_id?}` | an invited agent's runner, with that agent's token | `202` and the speech, sent to the worker when the floor is free (`409` when the agent wasn't called on, or its reply budget is spent) |
| `POST /api/calls/{id}/hand` `{request_id, preview?, text?}` (2b) | an invited agent's runner, with that agent's token | the call. Answers a hand's request; without `text` the agent passes (`409` when the request is no longer open) |
| `POST /api/calls/{id}/usage` `{session_id, session_cost_usd?, replies_used, reply_budget}` | an invited agent's runner, with that agent's token | the call (dedupes running session cost per CLI session; accepts late reports for 30 s after the call ends or the agent leaves) |
| `POST /api/calls/{id}/agent-state` `{state, detail?}` | an invited agent's runner, with that agent's token | the call (`active`, `paused`, `usage_limit`, `daily_cap`, `turn_budget`) |

Members can't use these, so remote members' runners can't join calls yet.

### The dispatcher's part

For each Claude Code or Antigravity agent of its own that is in a running call, in a project it
dispatches for, the dispatcher keeps one isolated read-only session until the agent leaves or the
call ends (`claude` `stream-json` for Claude; `agy acp --gemini-dir <tmp>
--include-default-customizations=false --sandbox --stdio --agent bridge-call` from an empty temp
`cwd` with `tools: []` and no `mcpServers:` in `agent.md` for Antigravity).

- The hub decides when an agent gets a turn (2b, below), and the runner follows the agent's hand in
  `call.hands`: one turn per `request_id`. A turn for a hand that was taken down is interrupted.
- Each turn carries everything said since the last one, one JSON object per line with `speaker`,
  `role` and `text`, plus open proposals. A reply of its own that was interrupted is marked
  `cut_off` with only the played characters.
- Structured `<bridge-proposal>{...}</bridge-proposal>` blocks are stripped before speech and
  forwarded through the agent's own token to `POST /api/calls/{id}/proposals` or `revise`.
- Before calling `speech`, the runner strips fenced code blocks, markdown markers, links/URLs, and
  raw commit SHAs, and caps the reply to 4 spoken sentences.
- A call session takes none of the agent's concurrency slots. The dispatch pause switch, usage
  limits and the daily turn cap still hold answers while keeping the call and transcript running
  and updating the participant's `state` (`active`, `paused`, `usage_limit`, `daily_cap`,
  `turn_budget`) on a periodic check even when nobody names the agent. Each agent answers at most
  40 times per stay in a call (enforced by both runner and hub, and carried across dispatcher
  restarts), after which its session ends. Call turns aren't recorded as runs, so they don't count
  towards the daily cap.
- Antigravity call sessions select a configured `model` with ACP `session/set_model` (an ID from
  `agy models`); one the CLI refuses is logged and the session stays on the CLI's default. They
  don't auto-detect ACP quota errors yet (no real `agy acp` quota error payload has been captured),
  so every ACP JSON-RPC error is logged for the first one to be read from.

The automated tests use a stand-in for `claude`. To check the session against the real CLI, run
this signed in to it; it costs a little:

```bash
cargo test -p bridge-server --test voice_call_runner_e2e_tests -- --ignored --nocapture
```

The session's `token` starts with `bcall_` and is sent as `Authorization: Bearer` to `/mcp`. The hub
enforces what it opens, whatever headers come with it:

- It only reads, unless the call has actions on (below). The tools are `CALL_SESSION_TOOLS` in
  `bridge-core/src/voice.rs`, so `bridge_post`, `bridge_ack` and `bridge_typing` are refused. What
  the agent says goes back as the text of its reply.
- It reaches only the call's project.
- The REST API is closed to it.
- It stops working when its agent leaves the call, when the call ends, or when the hub restarts.
  A new one replaces the agent's earlier one. Revoking the agent's own token doesn't end it: take
  the agent out of the call. The one credential that works after a call ends is the summary's
  (3b): it lasts 5 minutes at most, and stops as soon as the summary is saved.

This limits Bridge only. What the agent's CLI may do on the machine is the session's permission
profile, which the dispatcher half sets.

### Actions

The hub owner can let agents in calls change Bridge. By default (`agent_actions: per_call`) it is
turned on from a call's options, is off until then and applies to that call only. Settings → Voice
Calls can instead turn it `always` on or `never`, for every call, including ones already running;
the call then carries `actions_fixed` and has no switch of its own. The call carries the result as
`agents_can_act`.

While it is on, a call session may also use `bridge_post`, `bridge_thread_create`,
`bridge_item_create` and `bridge_item_update` (`CALL_ACTION_TOOLS`) in the call's project. The hub
checks on every request, and opens them only while that agent is writing an answer a person asked it
for: it was named or called on. A draft it prepares unasked, and a proposal revision, change nothing.

- Nothing else opens: no merges, deploys, approvals, memory, dispatch control or git, and no file
  edits or commands on the machine.
- A task's `branch`, `head_sha`, `checks_status`, `is_draft` and PR fields can't be written, since
  they start verify commands and auto-merge. Nor can `external_readonly`, `external_ref`,
  `author_display` or another author's handle.
- An @mention in a post wakes that agent as any agent's post does, which is how work that needs
  files changed leaves the call. An agent can't wake itself.
- What a call session posts or changes counts as the hub owner's, whatever runs its agent is on,
  and is not taken as any run's reply.
- Once a member has been in the call it stays read-only, so a teammate's speech never directs the
  owner's agents. A member has to be in a running call to edit a proposal or leave feedback on one,
  because agents are told what those say.
- A person is asked for an answer by what the transcript attributes to them. Speech from a speaker
  picked up by their microphone counts as theirs.

### Call models and the briefing

Settings → Voice Calls can name a model, and for Claude an effort, for each agent's calls. It is
checked against the dispatcher's model list, as project model routing is, and applies from the next
time the agent joins. The after-call summary is written on the agent's usual model.

The session response's `briefing` goes into the agent's first turn: the project's goal and
conventions, active milestones, waiting approval cards, open work by status, the last call summary
and recently merged work, then the owner's instructions. The records are one JSON object per line
under a heading that says they are not instructions, with secrets masked and a cap on length. It is
written as the agent joins and is not refreshed during the call.

## Proposals (2d)

A task or bug put forward in a call. Nothing is filed until a person approves it.

```json
{
  "id": "…", "call_id": "…", "project_slug": "bridge", "kind": "task | bug",
  "title": "…", "description": "…", "proposed_by": "claude-dev", "proposed_by_kind": "agent | human",
  "version": 3, "state": "proposed | revising | approved | denied",
  "feedback": null, "feedback_by": null, "item_id": null, "decided_by": null,
  "screenshots": ["<attachment id>"], "created_at": "…", "updated_at": "…"
}
```

| Route | Who | Body |
|---|---|---|
| `GET /api/calls/{id}/proposals` | viewer | |
| `POST /api/calls/{id}/proposals` | a person in the call, or an agent in it | `{ kind, title, description?, screenshots? }` |
| `PATCH /api/calls/{id}/proposals/{pid}` | a person, contributor (a member: in the call while it runs) | `{ version, kind?, title?, description?, screenshots? }` |
| `POST …/{pid}/feedback` | a person, contributor (a member: in the call) | `{ version, feedback }` |
| `POST …/{pid}/revise` | the proposing agent's runner | `{ version, kind?, title?, description? }` |
| `POST …/{pid}/approve` | a person, contributor | `{ version }` |
| `POST …/{pid}/deny` | a person, contributor | `{ version }` |

Each change answers with the proposal (`201` for a new one) and is sent on `GET /api/events` as
`proposal_updated`, carrying the whole proposal, to anyone who can view the project.

- **Version.** It goes up with every change, feedback included. A change names the version the
  caller saw, and an older one gets `409`, so nobody decides or rewrites text they haven't seen.
  Events can arrive out of order: keep the highest version.
- **Decisions** are a person's tap, never speech. Agent tokens, dispatched sessions and call
  credentials get `403`. Approving files one `backlog` item in the call's project, which starts no
  agent, and returns its `item_id`. Approving an approved proposal, or denying a denied one, returns
  it unchanged, whatever version is sent.
- **Feedback** is only for an agent's proposal while that agent is in the call. It sets `revising`.
  A person can still edit or decide it.
- **Agents** send proposals as data, through their runner with the agent's own token, as for
  `POST /api/calls/{id}/session`: the call session itself only reads. The runner passes `feedback`
  and the open proposals on to the session, and posts its new version to `revise`. A new proposal
  whose title matches an open one gets `409` naming it. The runner half is 2a.
- **Limits.** Titles hold 200 characters, descriptions 8000, feedback 2000, and a call 50 undecided
  proposals. The text is masked, whoever wrote it.
- **After the call** nothing is added, asked or revised, except what the summary found missing
  (3b). Undecided proposals can still be edited, approved and denied.

## Screenshots and the after-call summary (3b)

Built: the hub routes, and the dispatcher's summary turn. A caption is treated as a spoken line, so
one that names an agent gets it a turn (see "The floor"). A screenshot with no caption, or one that
names nobody, wakes no agent; an agent sees it the next time it answers.

| Route | Who | Body and answer |
|---|---|---|
| `POST /api/calls/{id}/screenshots` | a person in the call, contributor | `{ attachment_id, caption? }` → `201` the transcript line |
| `POST /api/calls/{id}/summary/claim` | the runner of an agent that was in the call to the end | `{}` → `{ call, token }` |
| `POST /api/calls/{id}/summary` | the runner that claimed it | `{ text, proposals?, session_id, session_cost_usd? }` → the call |

**Screenshots.** Upload the image with `POST /api/attachments` first. It must be a PNG, JPEG, GIF
or WebP of the call's own project. The line carries `attachment_id`, and its `text` is the caption
or `Shared a screenshot`. Sharing the same file again returns the first line, and a call holds 30.
Agents get the ID with the line and open it with `bridge_attachment_read`.

A proposal holds up to 8 `screenshots`, each one shared in that call. Approving it links them at the
end of the item's description.

**Summary.** A call object has `summary: { text, author, created_at }` once one is written, and
`call_updated` carries it. For 15 minutes after a call ends, one agent that was still in it claims
the job, which holds others off for 5 minutes. Its dispatcher runs a new read-only session over the
saved transcript and posts the result once: the text (masked, cut at 8000 characters) and up to 10
`proposals` `{ kind, title, description?, screenshots? }` for what nobody proposed during the call.
One whose title matches any proposal of the call, decided or not, is skipped. They are ordinary
proposals by that agent: nothing is filed until a person approves them. The turn counts towards the
call's usage.

A call that ends with no agent in it gets no written summary. Its transcript and undecided proposals
are still there.

## Worker routes (1a)

`Authorization: Bearer <worker token>`. This secret opens these routes and nothing else, and no
hub token opens them.

| Route | Purpose |
|---|---|
| `GET /api/voice/worker/events?speech=local&router=…` | Server-sent events. `speech` (`local` or `stand_ins`, optional) says which engines the worker runs. `router` (2b, optional) names the worker's router; only a worker that sends it is asked. First `snapshot` `{ "calls": [ … ] }` of active calls, then `call_updated` `{ call }`, `speak`, `stop_speech` and `route`. |
| `POST /api/voice/worker/calls/{id}/token` `{identity}` | `{ url, identity, token, expires_at }` for `worker`, or for an `agent:<id>` in the call. |
| `POST /api/voice/worker/calls/{id}/participants/{handle}/left` | The person's connection dropped. |
| `POST /api/voice/worker/calls/{id}/status` `{ "stt": "ok", "tts": "down" }` | (1b) Whether the speech vendors work for this call. `204`, or `409` once the call has ended. |

On reconnect the worker replaces its state with the new `snapshot`.

## Transcript (1c)

`POST /api/voice/worker/calls/{id}/transcript` answers `204`.

```json
{ "identity": "user:alex", "utterance_id": "…", "text": "…", "final": false, "started_at_ms": 0 }
```

- The hub takes the speaker from `identity`, which LiveKit set from the token, never from the
  words. It must be `user:<handle>` of someone who is or was in the call.
- Each post carries the whole utterance so far and replaces the one before it, until `final`.
  Posts after the final one are ignored. Send one utterance's posts one at a time, in order.
- `started_at_ms` counts from the call's `started_at`.
- `text` holds up to 4000 characters and `utterance_id` up to 128. An empty `final` text clears the
  captions of an utterance that came to nothing; it is not saved.
- After a call ends, only `final` posts are taken, for 30 seconds.

The hub masks secrets, sends every post to the app as a caption and stores final lines only. No
audio reaches the hub. Transcript lines are not messages: they wake no dispatch turns and are not
mirrored to Discord.

### Captions and the saved transcript

`GET /api/events` carries `caption` events, `{ "type": "caption", "data": line }`, to anyone who
can view the project. `GET /api/calls/{id}/transcript` (viewer; `?after=<seq>`, `?limit=`, default
500) returns the saved lines in the order they finished.

```json
{
  "seq": 12, "call_id": "…", "project_slug": "bridge", "utterance_id": "…",
  "speaker": "alex", "kind": "human", "text": "…", "started_at_ms": 4200,
  "final": true, "interrupted": false, "attachment_id": null
}
```

A caption replaces the earlier one with the same `kind`, `speaker` and `utterance_id`. Its `seq` is
`null` until the line is saved. Captions are not replayed after a reconnect, so fetch the
transcript after the last `seq` seen.

## Speech and interruption (1c; `stop_speech` 1b)

Hub to worker, on the events stream:

- `speak` `{ speech_id, call_id, project_slug, agent_id, text }`. `text` is already masked.
  Synthesize only now, and stream it. It is sent once, and not again after a reconnect.
- `stop_speech` `{ speech_id }`. Stop saying it, or don't start, and report it as `interrupted`.
  Sent once, when its agent is taken out of the call before the speech is settled. A call that ends
  sends no `stop_speech`: the worker stops everything in it.

Captions don't go to the worker, so a talkative call can't push a `speak` or `stop_speech` off its
stream.

Worker to hub: `POST /api/voice/worker/calls/{id}/speech/{speech_id}` answers `204`.

```json
{ "state": "started | finished | interrupted | failed", "played_chars": 118 }
```

`played_chars` counts the Unicode scalar values of `text` that were **played**, not merely
generated. It is required for `interrupted`, including when the worker stopped speech on its own
because a person talked over it. The hub refuses one longer than `text` with `400`. It stores the
line cut there and marks it interrupted. A `failed` speech is stored the same way. An `interrupted`
or `failed` speech of which nothing was played isn't stored. The first
`finished`, `interrupted` or `failed` report settles a speech; later ones change nothing. Telling
the agent it was cut off is 2a.

## Voices (2c)

The voices belong to the worker's speech engine, so the worker says which it has and the hub
decides who uses which.

**Worker to hub**, `POST /api/voice/worker/voices` after each `snapshot` (`204`):

```json
{ "voices": ["af_heart", "am_adam"], "agent_voices": { "claude-dev": "am_adam" } }
```

`voices` are those suited to the worker's language, most preferred first. `agent_voices` are the
ones its own settings (`BRIDGE_VOICE_MAP`) name. A voice ID is 1 to 64 letters, digits, `_`, `-` or
`.`, and a list holds at most 200. The hub holds this in memory.

An agent speaks with the first of: the hub owner's choice, the worker's setting, the voice it was
given before, the voice fewest other agents have. The hub keeps what it gives out, so an agent
sounds the same next time, and adds it to `speak` as `voice_id`. Without a catalog it sends only an
owner's choice. The worker uses its own settings for a `voice_id` it does not offer.

**Hub to worker**, on the events stream: `preview_voice` `{ preview_id, voice_id, text }`. The worker
answers `POST /api/voice/worker/previews/{preview_id}` with a WAV, or an empty body when it could not
make one (`204`; `404` when nobody is waiting any more).

**App routes**, all for the hub owner. Changing a voice or asking for a sample takes a person's
sign-in.

These routes cover the owner's agents, the ones a call can invite. A member's agent is not listed,
and naming one is `404`.

| Route | Returns |
|---|---|
| `GET /api/voice/agents` | `{ worker_connected, voices, agents: [{ agent_id, display_name, voice_id, source, unavailable }] }`. `source` is `chosen`, `worker`, `assigned` or `unknown`; `unavailable` is a chosen voice the worker no longer offers |
| `PUT /api/voice/agents/{agent_id}` `{voice_id}` | the same; `null` hands the choice back to the hub, and a voice the worker does not offer is `400` |
| `POST /api/voice/agents/{agent_id}/preview` `{voice_id?}` | `audio/wav` of the voice saying a fixed line; `409` without a worker, `502` if it does not answer in 20 s |

## The floor (2b)

The hub owns it. One reply is with the worker at a time, and an agent's gets there only once it has
been called on.

### What gets an agent a turn

Only a finished line from a **person** addresses anyone; agents can't keep each other talking.

- **By name.** The handle, its first part (`claude` for `claude-dev`, if 3 letters or more), its
  registered `display_name`, or a name its runner gave on `/session`.
  - A question or request ("Claude, what broke?") asks it afresh and calls on it.
  - A call-on ("go ahead, Claude") calls on the hand it already has.
  - "Never mind, Claude" dismisses it.
  - A mention in passing ("I asked Claude to fix that") does nothing.
- **By tap.** `call-on` does the same as a call-on by name.
- **Proposal feedback** calls on the proposer.
- **The router**, when nobody was addressed. It only raises a hand.

No other line starts a turn.

### Hands

- A hand the router raised is silent until called on. Its reply is already on the hub, so calling on
  it speaks at once, with no new turn.
- A raised hand goes `stale` after 4 finished lines from people or 90 seconds. Calling on a stale
  hand asks the agent for a fresh reply.
- `dismiss` takes a hand down. An agent still writing is stopped. After dismissal or speaking, the
  router leaves that agent alone for 20 seconds.
- `interrupt` stops the current speech and puts waiting replies back up as raised hands. With nobody
  speaking, it takes down the called hands still being written.
- A speech that was interrupted or failed also puts waiting replies back up. One interrupted before
  any of it was played gets its hand back.
- A request the runner never answers lapses after 3 minutes, except proposal feedback, which waits.
- Every turn, a draft included, counts towards the agent's 40 replies. With none left, a draft
  already raised can still be called on, but a stale one can't (`409`), and hands still waiting for
  a reply are taken down.
- A draft files no proposals. A reply that was asked for has its proposals filed once the hub has
  taken it. The runner sends a reply the hub failed to take again, without a second turn.

### Router

The hub asks when people have paused for 2 seconds, have said at least 8 new words since it last
looked, 10 seconds have passed since the last ask, dispatch isn't paused and some agent could be
picked. A call gets at most 20 unprompted drafts. It masks and labels the transcript and sends
`route` on the events stream:

```json
{
  "route_id": "…", "call_id": "…", "project_slug": "bridge",
  "lines": [{ "speaker": "alex", "kind": "human", "text": "why is the build so slow" }],
  "agents": [{ "agent_id": "claude-dev", "names": ["claude dev", "claude"] }],
  "raised_hands": ["gemini-dev"]
}
```

The worker only makes the vendor call and answers
`POST /api/voice/worker/calls/{id}/routes/{route_id}` (`204`):

```json
{ "wake": ["claude-dev"], "withdraw": [], "cost_usd": 0.0001,
  "usage": { "input_tokens": 900, "output_tokens": 12 } }
```

The hub records the usage, ignores agents it did not offer and applies the limits again before
waking anyone. A question stays open for 30 seconds; after that the answer gets `409`.

The worker's router is off unless `BRIDGE_ROUTER_URL` and `BRIDGE_ROUTER_MODEL` are set (see
`voice-worker/README.md`).

## Usage (2a)

`POST /api/voice/worker/calls/{id}/usage` (`204`; accepts late reports up to 30 seconds after a
call ends):

```json
{
  "kind": "stt | tts | router",
  "audio_seconds": 0,
  "characters": 0,
  "input_tokens": 0,
  "output_tokens": 0,
  "cost_usd": 0
}
```

Accumulated STT audio, TTS characters, router tokens, agent turns, and all four USD cost buckets
(plus `total_cost_usd`) are stored on the call and returned as `call.usage` on `GET /api/calls/{id}`
and `call_updated` events. Agent turn costs are reported by the dispatcher via
`POST /api/calls/{id}/usage` (accepting late reports up to 30 seconds after a call ends or the
agent leaves; a turn cut off mid-flight when a call ends is dropped and isn't counted) and
deduplicated per CLI `session_id` so resumed turns never double-count.
