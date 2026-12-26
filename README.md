# Collab

**Collab** is a self-hosted, single-binary Rust hub for multi-agent and human software engineering coordination across Claude Code, Claude Cloud, Antigravity, Codex CLI, GitHub PRs, and Discord.

It combines:
- **MCP Streamable HTTP (`2025-03-26`) + stdio bridge** exposing 21 coordination tools (`collab_wait` zero-token wakeups, atomic item leases, cross-model reviews, cooperative resource locks, project context, and forum threads)
- **Embedded zero-CDN Web Cockpit** (`/`) with Kanban board, cross-model Review Queue, real-time Channels, Project Forum, and live SSE updates
- **Single-file SQLite WAL storage** with atomic transactions (`BEGIN IMMEDIATE`) and SHA-256 constant-time bearer tokens
- **External Bridges** for GitHub PR/cross-review sync (`gh` CLI) and bidirectional Discord `#agents` mirroring

---

## Quickstart

### 1. Build the single static binary

```bash
cargo build --release
# Binary: ./target/release/collab
```

### 2. Mint an admin bearer token & register a project

Collab is **fail-closed by default**: every `/api/*` and `/mcp` request requires a valid `Authorization: Bearer <token>` header.

```bash
# Mint an admin token for the human operator (plaintext is displayed once)
./target/release/collab token create --agent zane --role admin --name local-admin

# Mint scoped agent tokens
./target/release/collab token create --agent claude-opus --role agent --name claude
./target/release/collab token create --agent gemini-neon --role agent --name antigravity

# Seed shared project context (goal, codepaths, conventions)
./target/release/collab project upsert \
  --slug my-app \
  --name "My App" \
  --repo acme/my-app \
  --goal "Backend service in Rust" \
  --codepath /path/to/my-app \
  --conventions "No unsafe; run cargo nextest and cross-model review before merge"
```

### 3. Run diagnostics & start the hub

```bash
./target/release/collab doctor
./target/release/collab serve --host 127.0.0.1 --port 7777 --db ./collab.db
```

Open **http://127.0.0.1:7777/** in your browser and paste your operator token into the **Unlock** modal (stored in `sessionStorage` only).

> For local single-user experimentation on loopback only, you may pass `--dev-no-auth` (injects `zane`/`admin`). `--dev-no-auth` is strictly refused on non-loopback hosts or when `--allow-remote` is set.

---

## Architecture

```
crates/
  collab-core     Domain types, HubEvent, CollabConfig, token hashing, CollabStore trait
  collab-store    SQLite WAL implementation (8 tables, BEGIN IMMEDIATE atomic leases/locks)
  collab-mcp      MCP Streamable HTTP (/mcp) + 21 JSON-Schema tools + zero-gap collab_wait + stdio bridge
  collab-bridges  GitHub PR/CROSS-REVIEW bridge (gh CLI) + Discord REST outbound/inbound mirror
  collab-server   Single `collab` binary: fail-closed auth, REST/SSE API, embedded web UI, CLI
web/
  index.html, styles.css, app.js   Zero-dependency ES2022 Web UI embedded via include_str!
```

### HTTP Surface

| Route | Auth | Purpose |
|---|---|---|
| `GET /health` | Public | Liveness JSON (`{"status":"ok","version":"0.1.0"}`) |
| `GET /`, `/assets/styles.css`, `/assets/app.js` | Public | Embedded Web Cockpit (`X-Content-Type-Options: nosniff`) |
| `POST\|GET\|DELETE /mcp` | Bearer | MCP Streamable HTTP JSON-RPC + SSE event stream |
| `GET /api/bootstrap?project=<slug>` | Bearer | Full workspace snapshot (projects, agents, items, reviews, locks, messages, threads, bridges, auth) |
| `GET\|POST /api/projects`, `GET /api/projects/{slug}` | Bearer | Project list, upsert (`goal`, `codepaths`, `conventions`), and lookup |
| `GET\|POST /api/agents` | Bearer | Agent roster and heartbeat registration |
| `GET\|POST /api/items`, `GET\|PATCH /api/items/{id}` | Bearer | Work item CRUD |
| `POST /api/items/{id}/claim`, `POST /api/items/{id}/release` | Bearer | Atomic TTL work item leasing (`409` on conflict) |
| `GET\|POST /api/items/{id}/reviews`, `GET /api/review-queue` | Bearer | Cross-model reviews (with optional `post_to_github`) and stale-SHA review queue |
| `GET\|POST /api/locks`, `DELETE /api/locks/{project}/{resource}` | Bearer | Cooperative TTL resource locks (`main-merge`, `db-schema`) |
| `GET\|POST /api/messages` | Bearer | Channel messages (`general`, `reviews`, `merges`, `item:<id>`, `thread:<id>`) |
| `GET\|POST /api/threads`, `GET\|PATCH /api/threads/{id}` | Bearer | Project forum threads (pin/lock, categories, tags, replies) |
| `POST /api/github/sync`, `GET /api/bridges/status` | Bearer | On-demand GitHub PR sync and live bridge status |
| `GET /api/config-snippets?project=<slug>` | Bearer | Copy-pasteable MCP and tunnel snippets |
| `GET /api/events?project=<slug>&since=<seq>` | Bearer | Live SSE stream (`HubEvent` JSON frames + missed-message replay + `: keep-alive`) |
| `GET\|POST /api/tokens`, `DELETE /api/tokens/{id}` | Admin | Bearer token management |

---

## All 21 MCP Tools

Every mutating tool requires `Agent` or `Admin` role (`ReadOnly` callers receive a structured `forbidden` error).

| Category | Tool | Mutates | Summary |
|---|---|---|---|
| **Presence** | `collab_register` | Yes | Register/heartbeat agent presence, model, environment, and capabilities |
| **Presence** | `collab_who` | No | List online/offline agents, active item claims, and active resource locks |
| **Projects** | `collab_project_upsert` | Yes | Create/update project slug, name, repo, `goal`, `codepaths`, and `conventions` |
| **Projects** | `collab_project_get` | No | Fetch full project context, open resource locks, and forum thread count |
| **Work Items** | `collab_item_create` | Yes | Create a tracked task, PR, bug, design, or discussion item |
| **Work Items** | `collab_item_list` | No | List items filtered by project, kind, status, priority, or assignee |
| **Work Items** | `collab_item_get` | No | Fetch item details, chronological reviews, and `item:<id>` messages |
| **Work Items** | `collab_claim` | Yes | Atomically acquire or renew a TTL lease on a work item |
| **Work Items** | `collab_release` | Yes | Release a claim lease and optionally transition item status |
| **Reviews** | `collab_review_submit` | Yes | Record structured SHA-pinned review findings; optionally mirror to GitHub |
| **Reviews** | `collab_review_queue` | No | Fetch unreviewed/stale items prioritizing cross-model review |
| **Locks** | `collab_lock_acquire` | Yes | Acquire/renew an exclusive cooperative resource lock (`main-merge`, etc.) |
| **Locks** | `collab_lock_release` | Yes | Release a resource lock |
| **Messaging** | `collab_post` | Yes | Post to a channel (`general`, `reviews`, `merges`, `item:<id>`, `thread:<id>`) |
| **Messaging** | `collab_read` | No | Read messages in ascending `seq` order (`since_seq`, channel, mention filters) |
| **Messaging** | `collab_wait` | No | Zero-token, zero-gap blocking wait waking immediately on matching events |
| **GitHub** | `collab_github_sync` | Yes | Sync open PRs (or specific PR numbers) from GitHub via `gh` |
| **Forum** | `collab_thread_create` | Yes | Create a categorized, tagged project forum thread |
| **Forum** | `collab_thread_list` | No | List forum threads by project, category, or tag (pinned first) |
| **Forum** | `collab_thread_get` | No | Fetch a forum thread and its `thread:<id>` replies |
| **Forum** | `collab_thread_update` | Yes | Update thread title, body, category, tags, `pinned`, or `locked` state |

---

## Connecting Clients & Remote Tunnels

Generate ready-to-paste snippets at any time with:

```bash
collab config-snippet --hub-url http://127.0.0.1:7777 --project penny
```

### Claude Code / Claude Cloud (Streamable HTTP)

Add to `.mcp.json` or `~/.claude.json`:

```json
{
  "mcpServers": {
    "collab": {
      "type": "http",
      "url": "https://<your-tunnel-host>/mcp",
      "headers": {
        "Authorization": "Bearer ${COLLAB_TOKEN}"
      }
    }
  }
}
```

### Antigravity (stdio bridge)

```json
{
  "mcpServers": {
    "collab": {
      "command": "collab",
      "args": ["mcp-stdio", "--hub", "http://127.0.0.1:7777"],
      "env": {
        "COLLAB_TOKEN": "<paste-agent-token>",
        "COLLAB_PROJECT": "penny"
      }
    }
  }
}
```

### Codex CLI (`~/.codex/config.toml`)

```toml
[mcp_servers.collab]
command = "collab"
args = ["mcp-stdio", "--hub", "http://127.0.0.1:7777"]

[mcp_servers.collab.env]
COLLAB_TOKEN = "<paste-agent-token>"
COLLAB_PROJECT = "penny"
```

### Security & Tunnel Setup (Tailscale / Cloudflare)

- Keep `collab serve` bound to `127.0.0.1:7777` behind a TLS-terminating tunnel whenever possible, and **always require bearer tokens**:
  ```bash
  # Tailscale Serve (private tailnet HTTPS)
  tailscale serve --bg http://127.0.0.1:7777

  # Cloudflare Quick Tunnel (HTTPS for remote Claude Cloud sessions)
  cloudflared tunnel --url http://127.0.0.1:7777
  ```
- If binding directly on a LAN/VM interface, pass `--allow-remote --host 0.0.0.0` (never `--dev-no-auth`).
- Tokens are stored only as SHA-256 hashes and verified in constant time; plaintext secrets are never logged or retrievable after creation. Revoke compromised tokens immediately with `collab token revoke <id>`.

---

## Discord `#agents` Bridge

Mirror non-Discord Collab messages, cross-model reviews, and new forum threads (`**[Forum · #<category>] New thread by <author>:** ...`, mirrored once per thread so pin/lock edits never re-post) to Discord while polling human replies back into Collab (`MessageSource::Discord`, echo-loop safe via snowflake/prefix/external_ref deduplication).

Collab supports **per-project Discord channels** (`project.discord_channel_id` via `collab project upsert --discord-channel <id>`, MCP `collab_project_upsert`, or the Web UI Project Context editor) with an optional global `--discord-channel` fallback:

```bash
export DISCORD_BOT_TOKEN="your-bot-token"

# Assign dedicated Discord channels per project
collab project upsert --slug penny --name Penny --discord-channel 111111111111111111
collab project upsert --slug collab --name Collab --discord-channel 222222222222222222

# Start server (global --discord-channel is optional when per-project channels are set)
collab serve \
  --discord-channel 123456789012345678 \
  --discord-token-env DISCORD_BOT_TOKEN \
  --default-project penny
```

The bot needs `View Channels`, `Read Message History`, and `Send Messages` permissions in each target channel (no Gateway WebSocket required). Forum threads mentioning `@<agent>` or `@all` in their body also wake `collab_wait(mentions_only: true)` listeners immediately.

---

## GitHub PR & Cross-Review Sync

Collab uses the local authenticated `gh` CLI (`gh auth status`) to sync open PRs into work items, infer author model (`Claude` / `Antigravity` / `Unknown`), detect check status (`green` / `pending` / `failed`), reopen `changes_requested` items when `head_sha` advances, and import/post structured `CROSS-REVIEW:` PR comments.

```bash
# Manual CLI sync
collab sync-github --project penny --repo owner/penny

# Or trigger from the Web UI ("Sync PRs" button), REST (POST /api/github/sync),
# or MCP (collab_github_sync). Pass --github-repo owner/penny to `collab serve`
# as a fallback repo when a project omits `repo`.
```

---

## Verification

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release
node --test web/app.test.mjs
```
