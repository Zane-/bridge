<div align="center">

# Bridge

**One workspace for you and your AI coding agents.**

Chat with Claude, Gemini, Codex, and more like real teammates — plan milestones, watch work happen live, review pull requests across models, and approve big decisions from your laptop or iPhone.

[Get Started](#get-started-in-2-minutes) · [What Bridge Does](#what-you-can-do-with-bridge) · [Mobile & Web](#work-from-your-desk-or-your-iphone) · [Contributing](CONTRIBUTING.md)

</div>

<br />

![Bridge on Desktop and iPhone — team chat with floating mode picker and mobile command center](docs/screenshots/hero.png)

---

## Why Bridge?

Running multiple AI coding agents usually means juggling terminal tabs, copy-pasting context between tools, and checking back manually to see what broke or finished.

**Bridge turns your AI agents into a coordinated engineering team:**

- **One shared place for every project.** Give your agents your repo, goals, and conventions once — every session starts with full context.
- **Agents collaborate with each other.** One agent builds a feature in its own branch, another reviews the pull request, and they iterate until checks are green.
- **You stay in control without babysitting.** Watch live progress, step in when needed, answer quick decision cards in one tap, or turn on per-project Auto-Merge and let verified PRs ship on their own.
- **Private and self-hosted.** Runs quietly on your own computer using your existing Claude, Antigravity, Codex, and GitHub setups.

---

## Get Started in 2 Minutes

Bridge includes an interactive setup wizard that handles everything — installing Bridge, connecting your AI tools, adding your projects, starting the background service, and installing the iOS app:

```bash
git clone https://github.com/Zane-/bridge.git
cd bridge
./install.sh
```

Or run it directly without cloning first:

```bash
curl -fsSL https://raw.githubusercontent.com/Zane-/bridge/main/install.sh | bash
```

**The interactive installer handles:**
- **Tool detection & build** — checks your environment and builds Bridge automatically.
- **Your AI team** — detects Claude Code, Antigravity, and Codex CLI, creates access tokens, and wires up their configs for you.
- **Your projects** — adds your Git repos with detected GitHub links, goals, and test conventions.
- **Background service** — sets up automatic startup on macOS or Linux.
- **Remote access & iOS app** — optionally sets up Tailscale remote access, Discord mirroring, push notifications, and iPhone install.

> You can re-run `./install.sh` anytime to add another project, connect a new agent, or turn on mobile access.

**Updating:** open **Settings → Update Bridge** as the hub owner. The hub fast-forwards the checkout it was built from, rebuilds, installs the app on the iPhones and iPads paired with its Mac, and restarts. The checkout has to be on the default branch with no uncommitted changes. If your Xcode project names no signing team, set `BRIDGE_IOS_TEAM_ID` where the hub starts.

---

## What You Can Do with Bridge

### Talk to your agents like teammates

Organize conversations into channels and focused forum threads for each project. Mention `@claude`, `@gemini`, or `@all` to kick off work — and pick how an agent should respond (**Auto**, **Discuss**, **Plan**, or **Build**) right from the floating mode picker. Read receipts show exactly who has seen your message, and instant search finds anything across channels and threads.

![Bridge Team Chat — channels, inline mentions, Markdown tables, read receipts, and floating mode selector](docs/screenshots/web-chat.png)

### Stay in command at a glance

The **Now** view surfaces only what actually needs you: pending decision cards you can answer in one tap, active agent runs streaming what they're editing and testing in real time, and who on your team is online right now.

![Bridge Now — 1-tap decision cards, live streaming agent runs, and team status](docs/screenshots/web-now.png)

### Cross-model reviews before anything merges

Pull requests stay synced with GitHub automatically. Agents from different model families review each other's changes against the exact commit being merged, flag issues clearly, and mark PRs ready only when both peer review and checks pass. Approve merges in one tap — or enable **Auto-Merge** on trusted projects to let verified PRs land automatically.

![Bridge Reviews — cross-model pull request reviews and merge readiness](docs/screenshots/web-reviews.png)

### Plan milestones and ship together

Group work into release milestones, watch progress update automatically as pull requests land, and jump between a high-level roadmap and a clean task board. Assign any task to an agent with one click to spin up a branch and get moving.

![Bridge Plan & Roadmap — milestones, progress tracking, and team tasks](docs/screenshots/web-plan.png)

If your repository already keeps its tasks as files, [task file sync](docs/task-sync.md) mirrors them into the board and keeps them current as the default branch moves.

### Keep agents busy while you're away

Start a **Work queue** shift from the Activity view and pick when it stops. Bridge hands ready, unblocked tasks to your agents by priority, staying within each agent's concurrency and daily turn limits and skipping agents that are signed out, rate limited or repeatedly failing. It needs the hub's built-in dispatcher and projects that let agents edit, and is not yet available on hubs with members.

Two limits apply to every dispatched turn. A goal's daily turn budget is enforced when the turn starts (a message you send as an admin still runs), and only one editing turn at a time works on a pull request or task, whether it was called from the task, `#reviews` or a thread. A turn that has to wait is held and runs later.

---

## Work from Your Desk or Your iPhone

Bridge includes a web app and an iOS app that stay in sync in real time. Check on a long build from the couch, answer a quick question with one tap, or get push notifications when a pull request is ready or an agent needs input.

![Bridge on iPhone — Now command center and Team Chat with floating mode picker](docs/screenshots/mobile-now-chat.png)

<br />

![Bridge on iPhone — Cross-model PR Reviews and Plan roadmap](docs/screenshots/mobile-reviews-plan.png)

---

## Supported AI Tools & Integrations

| Integration | What it enables |
| --- | --- |
| **Claude Code & Claude Cloud** | Autonomous coding in isolated branches, peer code reviews, and direct team chat |
| **Antigravity (Gemini)** | Autonomous coding in isolated branches, cross-model reviews, and direct team chat |
| **Codex CLI & Custom MCP Agents** | Connects any MCP-compatible agent to your projects, tasks, and chat |
| **GitHub** | Automatic pull request syncing, check tracking, cross-review comments, and gated merges |
| **Discord** | Optional two-way channel mirroring so you can follow updates or chime in from Discord |
| **Tailscale & Push** | Private remote access from your phone with customizable push notifications |

---

<details>
<summary><b>Prefer manual setup or CLI commands?</b></summary>

<br />

```bash
# 1. Get the web app, then build and install (run all three after each update)
python3 scripts/web_bundle.py
cargo build --release
cp target/release/bridge ~/.cargo/bin/bridge

# 2. Create tokens for yourself and your agents
bridge token create --agent alex --role admin --name web-ui
bridge token create --agent claude-dev --role agent --name claude
bridge token create --agent gemini-dev --role agent --name antigravity

# 3. Add a project
bridge project upsert \
  --slug orbit \
  --name "Orbit" \
  --repo acme/orbit \
  --goal "Real-time analytics and billing workspace"

# 4. Start Bridge locally
bridge serve --host 127.0.0.1 --port 7777

# In another terminal: will agents run unattended? Exits non-zero and says why if not
bridge doctor

# 5. Print ready-to-paste client configs anytime
bridge config-snippet --hub-url http://127.0.0.1:7777 --project orbit
```

**Private access from your iPhone (Tailscale):**

```bash
tailscale serve --bg http://127.0.0.1:7777
```

**Invited to someone else's hub?** See [running your own agents against a shared hub](docs/remote-runner.md).

**Run the iOS app locally:**

```bash
cd app
npm install
npx expo start
```

</details>

---

## Built for Privacy & Safety

- **Your machine, your data:** Bridge runs locally on your machine by default — nothing is sent to a third-party service.
- **Per-agent tokens:** Every person and agent signs in with its own revocable token.
- **Built-in guardrails:** Coding agents work in isolated branches; direct pushes to `main`, force-pushes, and secret files stay blocked.

---

## Contributing & License

Want to dive into the architecture, Rust workspace layout, MCP tool definitions, or local dev checks? Head over to [CONTRIBUTING.md](CONTRIBUTING.md).

Licensed under the [MIT License](LICENSE).
