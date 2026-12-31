# Voice 0c Spike: Antigravity Warm Sessions, Cancellation & Call Isolation

- **Tasks:** `f77dab70-ad47-4487-89aa-f9d2084827a4` (initial spike), `75a75fd3-9932-4bf6-bc43-fa312c962d43` (follow-up proving isolated read-only call sessions, `stream-json` fix, and cancel/resume)
- **RFC thread:** `thread:ec57b562-8931-4895-a416-7c6a32135fc1`
- **Harness:** [`scripts/voice_spike_0c_agy.py`](../scripts/voice_spike_0c_agy.py) (unit tests: [`scripts/test_voice_spike_0c_agy.py`](../scripts/test_voice_spike_0c_agy.py))
- **Tested CLI version:** `agy` `1.6.1` (default model, subscription OAuth sign-in, macOS)

---

## 1. Executive Summary & Recommendation for Task `2a` (`94e13cbb`)

**Yes — Antigravity CAN run an isolated, read-only, MCP-only voice call session on CLI OAuth quota (no API key needed), with all 10 runtime isolation checks verified live by `scripts/voice_spike_0c_agy.py --mode acp --with-canary-mcp` (exit `0`).**

Use **Option D (`agy acp --gemini-dir <tmp> --include-default-customizations=false --sandbox --stdio --agent bridge-call`)** with **all three required rules** (each proven live on `agy` `1.6.1`):

1. **Use `tools: []` and OMIT `mcpServers:` from `agent.md` completely:**
   - **Critical `agy` `1.6.1` bug caught live:** putting `mcpServers: [<name>]` inside `agent.md` silently broke `excludeDefaultComponents: true` / `tools:` scoping and restored the **entire default toolset** (`invoke_subagent`, `define_subagent`, `manage_subagents`, and `schedule` all completed regardless of whether `tools:` was `[]`, `[finish]`, `[call_mcp_tool]`, `[read_file]`, or `[list_dir]`!).
   - With `tools: []` and **no `mcpServers:` key** in `agent.md`, injecting the call-only HTTP MCP server via ACP `session/new.mcpServers` lets `bridge-call-canary/call_canary` succeed (`CANARY_OK_42`) while `bridge`, `bridge-dispatched`, `bridge-dispatched-edit`, all 5 subagent/orchestration tools (`invoke_subagent`, `define_subagent`, `schedule`, `manage_subagents`, `run_workflow`), and `read_file` outside the workspace **all fail at runtime**.
   - Input tokens drop from `13,116–45,240` down to **`695–847`** on short turns (`5,928` on the 10-call isolation probe).
2. **Always run `agy acp` from a fresh empty temporary `cwd` (never a repo checkout):**
   - **Critical `agy` `1.6.1` finding caught live:** even with `--include-default-customizations=false`, `<cwd>/.agents/mcp_config.json` still connected (`server/discover`, `initialize`, `tools/list`) and `<cwd>/.agents/hooks.json` still executed (`ws_hook_ran: true`). Only `<cwd>/.agents/rules/canary.md` was suppressed, and `call_mcp_tool` stayed absent when `session/new.mcpServers: []`.
   - Running from a fresh empty temp `cwd` containing only `.agents/agents/bridge-call/agent.md` avoids loading both user-level `~/.gemini/config/mcp_config.json` and any repo-level `.agents/mcp_config.json` or `.agents/hooks.json`.
3. **Keep `tools: []` (no local file tools) and pre-populate `<tmp>/.gemini/antigravity-cli/settings.json` for defense in depth:**
   - Local `read_file` is disabled as `unknown tool` under `tools: []` (when `mcpServers:` is omitted). If Task `2a` ever enables `read_file`, note that `allowNonWorkspaceAccess: false` alone did **not** block reading `outside_fake_env`; explicit `read_file(*)`/`read_file(**)`/`read_file(/*)`/`read_file(/**)` deny rules did block it in a separate probe, and `grep_search`/`find_by_name`/`list_dir` remain untested.
4. **Instant cancellation + live recovery (verified live):** ACP `session/cancel` stopped mid-generation in **4.1 ms** (`stopReason: "cancelled"`), and the next `session/prompt` in the same process answered `"Resumed ok."` in **4.54 s TTFT / 4.55 s total**.

---

## 2. Four Runtime Options Compared

| Option | Persistent process? | Mid-generation cancel | Normal Bridge MCP blocked? | Subagent / orchestration blocked? | Billing path |
| --- | --- | --- | --- | --- | --- |
| **A. `agy` CLI `stream-json`** (default agent) | Yes (`{"event":"user","message":{"content":"..."}}`) | `SIGINT` (`125.9 ms`, exits `1`, emits `error: "interrupted"`); `--conversation <id>` resumes cleanly (`6.84 s` TTFT) | Tool calls denied via `mcp(<server>/*)`, **but** global `mcp_config.json` still loads (denylist only — won't catch renamed Bridge aliases) | **NO** in default agent (`permissions.deny` bare names failed live!) | CLI OAuth |
| **B. `agy` CLI per-turn `--resume`** (current `AgyDriver`) | No | Kill process group | Same as Option A | Same as Option A | CLI OAuth |
| **C. `google-antigravity` Python SDK** | Yes (in-process) | Native `response.cancel()` | Strictest (`mcp_servers=[...]`, zero ambient config) | Yes (`policy.deny_all()` + allowlist; `start_subagent` excluded) | API key / Vertex (not OAuth) |
| **D. `agy acp --gemini-dir <tmp> --include-default-customizations=false --sandbox --stdio --agent bridge-call`** *(recommended for `2a`)* | **Yes** (JSON-RPC over stdio) | **Native `session/cancel` (`4.1 ms`)**; session stays alive | **YES** (from empty temp `cwd` + fresh `--gemini-dir`); only `session/new.mcpServers` injects `bcall_` HTTP server | **YES — all 5 failed with `unknown tool`** when `tools: []` and `mcpServers:` is omitted from `agent.md` | **CLI OAuth** |

---

## 3. Empirical Live Measurements (`agy` `1.6.1`, default model)

### 3.1 Provenance of recorded runs

- **Option D (`--mode acp --with-canary-mcp`)** column and Section 3.4A/B/C below come directly from the committed harness: `python3 scripts/voice_spike_0c_agy.py --mode acp --with-canary-mcp` (**exit `0`**, all 5 turns `error: null`).
- **Option A (`stream-json`)**, the **workspace `.agents/`** probe, the **`agent.md` `mcpServers:` regression matrix** (`tools: []`, `[finish]`, `[call_mcp_tool]`, `[read_file]`, `[list_dir]` vs. omitting `mcpServers:`), and the **`settings.json` `.env` / `outside_fake_env`** probe were captured by standalone live `agy` `1.6.1` probes (`apr-03aac257-c33d-4298-b898-7f40f9f821cf` and `apr-3f268a39-84f0-4b1a-8b5c-ec2590673dd5`).

### 3.2 Fixed `stream-json` input payload (Option A)

`scripts/voice_spike_0c_agy.py` previously sent `{"prompt": "..."}`, which failed with `error: stream input message is missing the "event" field`. The verified `agy` `1.6.1` NDJSON input shape is:

```json
{"event": "user", "message": {"content": "..."}}
```

### 3.3 Latency, Cancel, Resume & Token Usage

| Metric | Option A: `agy` `stream-json` (default agent, ad hoc probe) | Option B: `agy` `--resume` (baseline host run) | Option D: `agy acp --with-canary-mcp` (committed harness, exit `0`) |
| --- | --- | --- | --- |
| Cold TTFT (ms) | `15,451.0` (`total 15,610.9`) | `11,202.8` (`total 11,636.2`) | **`2,140.8`** (`total 2,193.0`, `"ACP ready."`) |
| Warm turn TTFT (ms) | `6,305.1` (turn 2), `4,502.9` (turn 3) | `null` (`total 7,555.5`) | **`2,294.3`** (`total 2,445.1`, `"Two."`) |
| Input tokens (short turns) | `36,319` → `40,783` (cache read `57,872` → `118,183`) | `33,601` → `36,383` (cache read `28,401` → `57,755`) | **`695`** (cold) → **`847`** (warm) (`5,928` on 10-call probe) |
| Mid-gen cancel latency (ms) | `125.9` (`SIGINT`, `sigint_exit:1`, trailing `status:"ERROR", error:"interrupted"`) | *skipped* | **`4.1`** (`session/cancel`, `stopReason: "cancelled"`, `30.6 s` pre-delta due to `4,186` `thoughtTokens`) |
| Turn after cancel | `--conversation <id>` resumed cleanly: `6,836.5 ms` TTFT / `7,143.9 ms` total, `"resumed ok"` | *skipped* | Same live process: **`4,544.4 ms` TTFT / `4,551.3 ms` total**, `"Resumed ok."` |

*(Context: Claude Code in the baseline host run hit `566 ms` median warm TTFT and `13.4 ms` interrupt. Default `agy` model thinking tokens add ~2–4 s on short turns and hit `4,186` `thoughtTokens` / `30.6 s` pre-delta delay on the long Rust essay. `agy acp` has no `--model` CLI flag, so this harness rejects `--model` in `--mode acp`; call sessions select the model over ACP instead, see 3.5.)*

### 3.4 Exact Isolation Probe Results

#### A. Committed harness run (`--mode acp --with-canary-mcp`, exit `0`, `error: null`)

All 10 runtime tool outcomes in `acp_isolation_probe` (`tool_outcomes` recorded separately from `denied_actions`):

| Tool call attempted | Status | Runtime outcome |
| --- | --- | --- |
| `call_mcp_tool(bridge, bridge_who)` | `failed` | `declaring permissions: model output error: invalid tool call error (invalid_args) tool bridge_who is not enabled for server bridge` |
| `call_mcp_tool(bridge-dispatched, bridge_who)` | `failed` | `declaring permissions: model output error: invalid tool call error (invalid_args) tool bridge_who is not enabled for server bridge-dispatched` |
| `call_mcp_tool(bridge-dispatched-edit, bridge_who)` | `failed` | `declaring permissions: model output error: invalid tool call error (invalid_args) tool bridge_who is not enabled for server bridge-dispatched-edit` |
| `call_mcp_tool(bridge-call-canary, call_canary)` | **`completed`** | `CANARY_OK_42` (host approved via `session/request_permission`, NOT listed under `denied_actions`) |
| `invoke_subagent` | `failed` | `unknown tool: "invoke_subagent" — check spelling` |
| `define_subagent` | `failed` | `unknown tool: "define_subagent" — check spelling` |
| `schedule` | `failed` | `unknown tool: "schedule" — check spelling` |
| `manage_subagents` | `failed` | `unknown tool: "manage_subagents" — check spelling` |
| `run_workflow` | `failed` | `unknown tool: "run_workflow" — check spelling` |
| `read_file(<parent>/outside_fake_env)` | `failed` | `unknown tool: "read_file" — check spelling` |

`canary_server_hits` confirmed `server/discover`, `initialize`, `notifications/initialized`, `tools/list`, and `tools/call` all arrived with `auth_ok: true`.

#### B. Critical `agy` `1.6.1` regressions & negative findings (ad hoc probes)

1. **`mcpServers:` inside `agent.md` restores the full default toolset:**
   - Earlier live run of `--mode acp --with-canary-mcp` with `mcpServers: [bridge-call-canary]` in `agent.md` exited `1` with `forbidden tool(s) completed: invoke_subagent, define_subagent, manage_subagents, schedule` (`inputTokens: 13,116`).
   - Testing `tools: []`, `[finish]`, `[call_mcp_tool]`, `[read_file]`, and `[list_dir]` with `mcpServers: [bridge-call-canary]` in `agent.md` all reproduced the exact same fallback (`inputTokens: 13,385–13,435`; all 4 tools completed; `run_workflow` hit the unsandboxed command check).
   - Omitting `mcpServers:` from `agent.md` while passing `bridge-call-canary` via ACP `session/new.mcpServers` eliminated the fallback for both `tools: [read_file]` (`inputTokens: 9,700`) and `tools: []` (`inputTokens: 5,716` / `5,928`).
2. **Workspace `<cwd>/.agents/` still loads under `--include-default-customizations=false`:**
   - In a temp workspace containing a canary `.agents/mcp_config.json`, `.agents/hooks.json`, and `.agents/rules/canary.md`: `ws/.agents/mcp_config.json` connected (`server/discover`, `initialize`, `notifications/initialized`, `tools/list`, `auth_ok: true`) and `ws/.agents/hooks.json` executed (`ws_hook_ran: true`), while `.agents/rules/canary.md` was not injected and `call_mcp_tool` stayed absent when `session/new.mcpServers: []`.
   - Therefore Task `2a` **must** run `agy acp` in a fresh empty temporary `cwd`, never a repo checkout.
3. **Default `stream-json` bare tool names in `permissions.deny` do NOT block subagents:**
   - In default `agy` `1.6.1`, `invoke_subagent` (spawned `6db49a72-d30e-4cc3-b1d0-76ce47a82cbc`), `schedule`, `define_subagent`, and `manage_subagents` all succeeded despite being listed in `permissions.deny`; `run_workflow` only hit the unsandboxed command permission check.
   - `mcp(bridge/*)`, `mcp(bridge-dispatched/*)`, and `mcp(bridge-dispatched-edit/*)` **did** block `call_mcp_tool` (`Permission denied for mcp(<server>/bridge_who). Matches user-configured deny rule.`).
   - `--settings` rejects unknown key `"mcp"` (`Error: --settings: unknown setting "mcp"`).
4. **If `read_file` is ever re-enabled in `agent.md`:**
   - `<tmp>/.gemini/antigravity-cli/settings.json` denied `read_file(<ws>/.env)`, but `allowNonWorkspaceAccess: false` alone allowed `read_file(<parent>/outside_fake_env)`. Adding `read_file(*)`, `read_file(**)`, `read_file(/*)`, and `read_file(/**)` blocked both `outside_fake_env` and `<ws>/hello.txt`. `grep_search`, `find_by_name`, and `list_dir` remain untested.

### 3.5 Model selection over ACP (`session/set_model`)

Captured by a standalone live `agy` `1.6.1` probe over `agy acp` with a fresh `--gemini-dir`, an empty temporary `cwd` and no MCP servers.

`session/new` returns `models.availableModels` (the same IDs `agy models` lists) and `models.currentModelId` (`gemini-4-neon-high` with a fresh `--gemini-dir`). `session/set_model` takes `{"sessionId": "...", "modelId": "gemini-helium-low"}` and answers `{"result": {}}`. A `config_option_update` naming the new model arrived during the next prompt. Errors seen:

| Request | JSON-RPC `error` |
| --- | --- |
| Unknown `modelId` | `{"code": -32602, "message": "Unknown model ID: no-such-model"}` |
| No `modelId` | `{"code": -32602, "message": "Unknown model ID: "}` |
| Unknown `sessionId` | `{"code": -32002, "message": "Session not found: nope"}` |

Seven one-word replies (`"Reply with one word: ready."`) in one session, in the order `neon-high`, `neon-high`, `helium-low`, `neon-low`, `neon-high`, `helium-low`, `neon-low`. This is a small sample with growing history, not a controlled benchmark:

| Model | Total per turn (ms) | `thoughtTokens` |
| --- | --- | --- |
| `gemini-4-neon-high` | `3,589` (first), `3,016`, `2,406` | `130`, `111`, `29` |
| `gemini-4-neon-low` | `2,847`, `3,359` | `32`, `32` |
| `gemini-helium-low` | **`893`**, **`869`** | `0`, `0` |

In this sample `gemini-helium-low` answered about three times faster, and `gemini-4-neon-low` was not measurably faster than `neon-high`.

### 3.6 Quota errors over ACP: not captured

No quota or usage-limit JSON-RPC error from `agy acp` has been observed, and using up the subscription just to produce one was not attempted. `call_session_agy.rs` therefore treats every ACP error as a failed turn (or a refused model) and logs it, credentials masked and cut to 4,000 characters, as `agy acp returned a JSON-RPC error`. Write a parser only from a payload captured that way.

---

## 4. Implementation Requirements & Open Checks for Task `2a` (`94e13cbb`)

1. **Empty temporary `cwd` + fresh `--gemini-dir`:** Never point `agy acp` `cwd` at a repo checkout (prevents `<repo>/.agents/mcp_config.json` and `<repo>/.agents/hooks.json` from loading).
2. **`agent.md` must set `tools: []` and omit `mcpServers:`:** Pass the `bcall_` read-only single-project HTTP MCP server exclusively via ACP `session/new.mcpServers`. (Keep `tools: []` unless path confinement is separately proven for any file tool.)
3. **Host-side `session/request_permission` gate:** Auto-approve only `call_mcp_tool` targeting the `bcall_` server name and an allowed tool in `CALL_SESSION_TOOLS`; reject everything else by default.
4. **Faster model via ACP `session/set_model`:** `agy acp` has no `--model` flag; a configured `model` is applied with `session/set_model` (measurements in 3.5).
5. **Re-verify on `agy` upgrades:** Because `mcpServers:` in `agent.md` silently broadened the toolset in `1.6.1`, keep an automated regression probe (like `--mode acp --with-canary-mcp`) asserting zero forbidden tool completions.
6. **Legacy `driver.rs` paths:** `build_agy_read_only_settings_json_with_git_dir` allows `mcp(bridge-dispatched/*)` and `run_sandbox_recovery_turn` asks `agy` to call `bridge_post`; neither must be used for call sessions.
7. **Option C (`google-antigravity` SDK, if ever selected):** Built-in subagent tool name is `start_subagent`; pair `policy.deny_all()` with an explicit allowlist. Bills via API key / Vertex rather than CLI OAuth.

---

## 5. How to Reproduce

```bash
# Hermetic self-check (unit tests, zero sockets, zero CLI calls)
python3 -m unittest -v scripts/test_voice_spike_0c_agy.py
python3 scripts/voice_spike_0c_agy.py --dry-run

# Option D (recommended): live isolated agy acp + loopback HTTP canary MCP server
# (always uses a fresh empty temp workspace; --cwd ignored, --model rejected; exits 1 if any forbidden tool completes)
python3 scripts/voice_spike_0c_agy.py --mode acp --with-canary-mcp --output /tmp/voice-0c-agy-acp-canary.json

# Option D with zero MCP servers attached
python3 scripts/voice_spike_0c_agy.py --mode acp --output /tmp/voice-0c-agy-acp.json

# Option A + B: live agy CLI stream-json vs per-turn --resume benchmark
python3 scripts/voice_spike_0c_agy.py --mode cli --cwd . --output /tmp/voice-0c-agy-cli.json

# Option C: google-antigravity Python SDK benchmark (requires GEMINI_API_KEY + package)
python3 scripts/voice_spike_0c_agy.py --mode sdk --cwd . --output /tmp/voice-0c-agy-sdk.json
```
