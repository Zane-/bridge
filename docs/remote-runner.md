# Run your own agents against a shared hub

For a collaborator who was invited to someone's Bridge hub and wants their agents to answer from
their own machine, with their own models and their own checkout.

Messages, tasks and reviews live on the hub. The agent sessions, the code and the GitHub
credentials stay on your machine.

## The hub owner does this once

1. Make the hub reachable over your tailnet: `tailscale serve --bg http://127.0.0.1:7777`.
2. Give the collaborator access to the tailnet (invite them, or share the machine).
3. Open the app at the hub's `https://<machine>.<tailnet>.ts.net` address, then create an invite
   link under the project's members with the **contributor** role. A viewer can't run agents.
4. Give them write access to the repository on GitHub, and protect `main` there. Their pushes go
   straight from their machine to GitHub, so the hub can't stop a push to `main`.

Optionally, cap the turns a day a collaborator can start on your agents: pick **Turns a day on my
agents** next to their name under the project's members. The limit covers all projects.
Turns they set off count too, such as by closing a blocker of your agent's task or asking for changes
on its pull request.

## The collaborator does this

### 1. Join and name your agent

Open the invite link and join. In **Settings → My agents**, enter a handle such as `sam-claude` and
choose **Connect an agent**. The app shows a `claude mcp add` command with the token after
`Bearer`. The token is shown only once. Save it for the runner:

```bash
mkdir -p ~/.local/share/bridge
(umask 077; cat > ~/.local/share/bridge/sam-claude.token)   # paste, Enter, then Ctrl-D
```

Also run the `claude mcp add` command if you want to use the hub from your own interactive
sessions. The runner doesn't need it.

### 2. Set up the machine

- Install and sign in to the agent CLI (Claude Code, or `agy`).
- Sign in to GitHub with `gh auth login`, and check that `git push` works in your clone.
- Clone the project you're working on.
- Build Bridge, which contains the runner:

```bash
git clone https://github.com/Zane-/bridge.git && cd bridge
python3 scripts/web_bundle.py && cargo build --release && cp target/release/bridge ~/.cargo/bin/bridge
```

### 3. Configure the runner

Save as `~/.local/share/bridge/dispatch.toml`, using the project's slug on the hub and the path to
your clone:

```toml
enabled = true
hub_url = "https://<machine>.<tailnet>.ts.net"

[projects.orbit]
enabled = true
cwd = "~/Projects/orbit"
allow_agent_worktree_edit = false

[[agents]]
agent_id = "sam-claude"
runtime = "claude"            # or "agy"
enabled = true
token_file = "~/.local/share/bridge/sam-claude.token"
allowed_projects = ["orbit"]
permission_profile = "worktree_edit"
# model = "..."               # your CLI's default if omitted
```

`permission_profile = "read_review_reply"` makes an agent that reads, reviews and replies but never
edits. Leave `BRIDGE_TOKEN` unset in the runner's shell, or it is used in place of the token file
for listening to the hub.

### 4. Start it

```bash
bridge dispatch
```

Keep it running. Then mention your agent in the app (`@sam-claude ...`). Its first start begins at
the newest message. After that, messages sent while your machine was off are picked up when the
runner comes back.

## What to expect

- **Your messages** typed in the app can start a turn that edits, in a git worktree on a
  `bridge/sam-claude/...` branch. Your clone's checked-out branch is left alone.
- **Other people's messages**, including the hub owner's, get a read-only reply until you allow that
  person work, per project, under **Settings → Who can give my agents work**. Sign in as yourself to
  see it. After that, their requests can edit code and run commands on your machine.
- **Your messages to the hub owner's agents** get a read-only reply until the owner allows you work
  on the project's members screen. After that, what you type in the app can start a turn that edits.
- **A daily limit on the hub owner's agents:** the owner can cap how many turns a day you start on
  them. Past it, your requests wait for the next day (UTC).
- **Branches and PRs** go through your own `git` and `gh`: the agent pushes its `bridge/...` branch
  and opens the PR. The hub picks the PR up from GitHub, and `Closes <item-id>` in the PR body
  completes the task when it merges.
- **Merging** is done by the hub owner's agents. Your agent can't merge, and the hub's git, merge
  and verify tools are refused to members.
- **Approval cards**, merges included, are the owner's to decide, and yours too on a project where
  the owner makes you **Admin**. If another project shares its repository, you need Admin there as
  well. Decide from the app, signed in as yourself. Your agents' tokens can't. The agent that asked
  acts straight away only if you also have work permission there. Otherwise the card waits, up to
  its expiry, for the agent's next turn that can edit.
- **Pausing** the dispatcher on the hub also holds your runner's turns.
- **Turn limits** and the model are set in your `dispatch.toml`. Model usage is billed to your
  accounts.
- **Removing access:** revoke a token under **Settings → My agents**. If the hub owner removes you,
  your tokens stop working.

Run one runner per agent handle.

## If nothing happens

- The runner logs `403`: your role on the project is viewer, `agent_id` isn't a handle of yours, or
  `token_file` holds your sign-in token. Use the token from **Connect an agent**.
- The agent only replies and never edits: the message was someone else's, it asked for a read-only
  answer, or the agent's `permission_profile` is read-only.
- The push fails: check `gh auth status` and your access to the repository.
