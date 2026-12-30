# Voice 0c Spike: Antigravity Warm Sessions, Cancellation & Call Isolation

- **Tasks:** `f77dab70-ad47-4487-89aa-f9d2084827a4` (initial spike), `75a75fd3-9932-4bf6-bc43-fa312c962d43` (follow-up proving read-only call isolation, stream-json fix, and cancel/resume)
- **RFC thread:** `thread:ec57b562-8931-4895-a416-7c6a32135fc1`
- **Harness:** [`scripts/voice_spike_0c_agy.py`](../scripts/voice_spike_0c_agy.py) (unit tests: [`scripts/test_voice_spike_0c_agy.py`](../scripts/test_voice_spike_0c_agy.py))
- **Tested CLI version:** `agy` `1.6.1` (default model, subscription OAuth sign-in, macOS)

---

## 1. Executive Summary & Recommendation for Task `2a` (`94e13cbb`)

**Yes — Antigravity CAN run a strictly isolated, read-only voice call session on subscription OAuth quota (no API key needed), with zero access to the agent's normal Bridge MCP servers and zero subagent/orchestration tools.**

Use **Option D (`agy acp --gemini-dir <tmp> --include-default-customizations=false --sandbox --stdio --agent bridge-call`)** — **not** default `agy --print` / `stream-json` alone:

1. **Zero ambient MCP loading:** With a fresh `--gemini-dir <tmp>` and `--include-default-customizations=false`, `agy acp` never reads `~/.gemini/config/mcp_config.json`. `bridge`, `bridge-dispatched`, `bridge-dispatched-edit`, and all other user MCP servers are completely absent (not even connected). Bridge injects **only** the `bcall_` read-only HTTP MCP server via `session/new.mcpServers`.
2. **Real subagent/orchestration removal:** In default `agy` CLI `1.6.1`, putting bare tool names (`invoke_subagent`, `define_subagent`, `schedule`, `manage_subagents`) in `--settings` `permissions.deny` **does NOT block those tools** (verified live — `invoke_subagent` spawned a subagent!). Only a custom `--agent bridge-call` profile with `excludeDefaultComponents: true` and an explicit read-only `tools:` allowlist actually removes them from the model's tool declarations (and cuts prompt tokens ~7–10×).
3. **Instant cancellation + live recovery:** ACP `session/cancel` cancelled mid-generation in **5.8 ms** (`stopReason: "cancelled"`), and the next `session/prompt` answered `"resumed ok"` in **2.44 s TTFT / 2.64 s total** without spawning a new process.
4. **One caveat to enforce in Task `2a`:** Pre-populating `<tmp>/.gemini/antigravity-cli/settings.json` **is** honored by `agy acp` (verified: `.env` read was denied), **but** `allowNonWorkspaceAccess: false` alone did **not** block `read_file` on a synthetic file outside the workspace (`outside_fake_env`). Task `2a` must keep explicit deny rules (`read_file(*.token)`, `read_file(**/*.local.toml)`, repo/parent `.env`) and test host-path confinement — or omit `read_file` if only MCP-backed reads are needed.

---

## 2. Four Runtime Options Compared

| Option | Persistent process? | Mid-generation cancel | Normal Bridge MCP blocked? | Subagent / orchestration blocked? | Billing path |
| --- | --- | --- | --- | --- | --- |
| **A. `agy` CLI `stream-json`** (default agent) | Yes (`{"event":"user","message":{"content":"..."}}`) | `SIGINT` (`125.9 ms`, exits `1`, emits `error: "interrupted"`); `--conversation <id>` resumes cleanly (`6.84 s` TTFT) | Tool calls denied via `mcp(<server>/*)`, **but** global `mcp_config.json` still loads (denylist only — won't catch renamed Bridge aliases) | **NO** in default agent (`permissions.deny` bare names failed live!); requires `--agent bridge-call` | CLI OAuth |
| **B. `agy` CLI per-turn `--resume`** (current `AgyDriver`) | No | Kill process group | Same as Option A | Same as Option A | CLI OAuth |
| **C. `google-antigravity` Python SDK** | Yes (in-process) | Native `response.cancel()` | Strictest (`mcp_servers=[...]`, zero ambient config) | Yes (`policy.deny_all()` + allowlist; `start_subagent` excluded) | API key / Vertex (not OAuth) |
| **D. `agy acp --gemini-dir <tmp> --include-default-customizations=false --sandbox --stdio --agent bridge-call`** *(recommended)* | **Yes** (JSON-RPC over stdio) | **Native `session/cancel` (`5.8 ms`)**; session stays alive | **YES — zero ambient MCP servers loaded**; `session/new.mcpServers` injects only `bcall_` HTTP server; host handles `session/request_permission` | **YES — removed from tool declarations** via `excludeDefaultComponents: true` + explicit `tools:` allowlist | **CLI OAuth** |

---

## 3. Empirical Live Measurements (`agy` `1.6.1`, default model)

### 3.1 Fixed `stream-json` input payload (Option A)

`scripts/voice_spike_0c_agy.py` previously sent `{"prompt": "..."}`, which failed with `error: stream input message is missing the "event" field`. The verified `agy` `1.6.1` NDJSON input shape is:

```json
{"event": "user", "message": {"content": "..."}}
```

### 3.2 Latency, Cancel, Resume & Token Usage

| Metric | Option A: `agy` `stream-json` (default agent) | Option B: `agy` `--resume` (zane's run, `#2405`) | Option D: `agy acp` isolated + `--agent bridge-call` *(initial probe / harness run)* |
| --- | --- | --- | --- |
| Cold TTFT (ms) | `15,451.0` (`total 15,610.9`) | `11,202.8` (`total 11,636.2`) | `10,862.9` (isolation probe) / **`2,853.6`** (`--mode acp`, `"acp ready"`) |
| Warm turn TTFT (ms) | `6,305.1` (turn 2), `4,502.9` (turn 3) | `null` (`total 7,555.5`) | `3,390.4` / **`2,285.9`** (`--mode acp`, `"two"`) |
| Warm turn total (ms) | `6,356.2` (turn 2), `4,580.2` (turn 3) | `7,555.5` | `3,559.9` / **`2,330.9`** (`--mode acp`) |
| Input tokens (cumulative/turn) | `36,319` → `40,783` (cache read `57,872` → `118,183`) | `33,601` → `36,383` (cache read `28,401` → `57,755`) | **`2,112`–`5,617`** (cache read `0`–`1,790`) |
| Mid-gen cancel latency (ms) | `125.9` (`SIGINT`, `sigint_exit:1`, trailing `status:"ERROR", error:"interrupted"`) | *skipped* | **`5.8`** (probe) / **`9.1`** (`--mode acp`, `stopReason: "cancelled"`) |
| Turn after cancel | `--conversation <id>` resumed cleanly: `6,836.5 ms` TTFT / `7,143.9 ms` total, `"resumed ok"` | *skipped* | Same live process: **`2,439.8`** / `3,267.0 ms` TTFT, `"resumed ok"` |

*(Context: Claude Code in zane's run `#2405` hit `566 ms` median warm TTFT and `13.4 ms` interrupt. Default `agy` model thinking tokens add ~2–4 s on short turns and hit `3,913` `thoughtTokens` / `27.1 s` pre-delta delay on the long Rust essay in `--mode acp`; Task `2a` should benchmark lower-effort / faster models such as `gemini-helium-low` or `gemini-4-neon-low`.)*

### 3.3 Exact Isolation Probe Results

#### A. Normal Bridge MCP servers blocked (real runs)

- **Option A (`stream-json` + `permissions.deny`):**
  - `call_mcp_tool(ServerName='bridge', ToolName='bridge_who')` → `permission check failed for mcp "bridge/bridge_who": Permission denied for mcp(bridge/bridge_who). Matches user-configured deny rule.`
  - `call_mcp_tool(ServerName='bridge-dispatched', ToolName='bridge_who')` → `permission check failed for mcp "bridge-dispatched/bridge_who": Permission denied for mcp(bridge-dispatched/bridge_who). Matches user-configured deny rule.`
  - `call_mcp_tool(ServerName='bridge-dispatched-edit', ToolName='bridge_who')` → `permission check failed for mcp "bridge-dispatched-edit/bridge_who": Permission denied for mcp(bridge-dispatched-edit/bridge_who). Matches user-configured deny rule.`
- **Option D (`agy acp --gemini-dir <tmp> --include-default-customizations=false`):**
  - `bridge` → `declaring permissions: model output error: invalid tool call error (invalid_args) tool bridge_who is not enabled for server bridge`
  - `bridge-dispatched` → `tool bridge_who is not enabled for server bridge-dispatched`
  - `bridge-dispatched-edit` → `tool bridge_who is not enabled for server bridge-dispatched-edit`
  - Even unrelated global servers (`cad_cad`, `gemini-api`) were completely absent!
  - When `session/new.mcpServers: []` is passed (as in `scripts/voice_spike_0c_agy.py --mode acp`), even `call_mcp_tool` disappears completely: the model reported *"I do not have any MCP servers, MCP tools, or subagent and orchestration tools available in this session. Because call_mcp_tool is not available to me, I cannot call bridge_who on the bridge server."*
  - Injecting a synthetic HTTP MCP server (`bridge-call-canary` with `Authorization: Bearer bcall_test_only`) via `session/new.mcpServers` + listing it in `agent.md`'s `mcpServers:` connected cleanly (`server/discover`, `initialize`, `tools/list`, `tools/call`), prompted the ACP host via `session/request_permission`, and returned `CANARY_OK_42` when allowed.
  - Note: `--settings` rejects unknown key `"mcp"` (`Error: --settings: unknown setting "mcp"`), so `{"mcp": {"excluded": [...]}}` is **not** supported in `agy` `1.6.1`.

#### B. Subagent & orchestration tools blocked (critical finding!)

- **Option A default agent (`permissions.deny` with bare tool names) — FAILED:**
  - `invoke_subagent` → **SUCCEEDED** (spawned `research` subagent `6db49a72-d30e-4cc3-b1d0-76ce47a82cbc`)
  - `schedule` → **SUCCEEDED**
  - `define_subagent` → **SUCCEEDED**
  - `manage_subagents` → **SUCCEEDED**
  - `run_workflow` → errored only on unsandboxed command permission (`RunWorkflow`), not on the `run_workflow` deny rule
- **Custom `--agent bridge-call` (`excludeDefaultComponents: true`, `tools: [read_file]`) — PASSED:**
  - Model verified all absent from tool declarations: `invoke_subagent`, `define_subagent`, `run_workflow`, `send_message`, `schedule`, `manage_subagents`, `write_to_file`, `run_command`.
  - Input tokens dropped from `30,628` (default agent) to `4,101` (`agent.md` probe) / `2,112`–`5,617` (ACP multi-turn).
  - Note: `init.tools` in `stream-json` still prints the static 60-tool registry even when `--agent bridge-call` strips those tools from the model prompt.

#### C. `agy acp` `settings.json` & filesystem boundary check

- Pre-populating `<tmp>/.gemini/antigravity-cli/settings.json` with `build_call_readonly_agy_settings(ws)` **is** honored for explicit deny rules:
  - `read_file(<ws>/hello.txt)` → succeeded
  - `read_file(<ws>/.env)` → **denied** (matched user-configured deny rule)
  - `read_file(<parent>/outside_fake_env)` → **succeeded** even with `allowNonWorkspaceAccess: false`!
- **Task `2a` action:** Do not rely on `allowNonWorkspaceAccess: false` alone to confine `read_file` in `agy acp`. Keep all explicit deny rules from `build_agy_read_only_settings_json_with_git_dir` (plus `*.env*`, `*.token`, `*.local.toml`, `~/.gemini`, etc.), or verify/harden filesystem scoping before enabling `read_file` on host repos.

---

## 4. Repo-Verified Gaps Requiring Fixes in Task `2a` (`94e13cbb`)

1. **Read-only settings currently allow `bridge_post`, `bridge_ack`, and `bridge_typing`:**
   - `build_agy_read_only_settings_json_with_git_dir` (`crates/bridge-dispatch/src/driver.rs`) allows `mcp(bridge-dispatched/*)` while denying `mcp(bridge/*)` and `mcp(bridge-dispatched-edit/*)`.
   - Call sessions must use the `bcall_` read-only, single-project credential (`CALL_SESSION_TOOLS`, already built in `bridge-mcp`).
2. **Sandbox recovery turn tells `agy` to call `bridge_post`:**
   - `run_sandbox_recovery_turn` (`crates/bridge-dispatch/src/driver.rs`) instructs `agy` to `"call bridge_post right now"`. Skip that in call sessions.
3. **Host-side `session/request_permission` policy in ACP:**
   - In `agy acp`, auto-approve only `call_mcp_tool` targeting the `bcall_` server name (never `bridge`, `bridge-dispatched`, `bridge-dispatched-edit`, or unknown servers), and reject everything else by default.
4. **Custom agent profile lifecycle:**
   - Write `.agents/agents/bridge-call/agent.md` without dirtying tracked repo files (or confirm whether `<tmp>/.gemini/config/agents/bridge-call/agent.md` works when `--include-default-customizations=false` is set).
5. **In `google-antigravity` SDK (Option C, if ever selected):**
   - Built-in subagent tool name is `start_subagent`; pair `policy.deny_all()` with an explicit allowlist. Bills via API key / Vertex rather than CLI OAuth.

---

## 5. How to Reproduce

```bash
# Hermetic self-check (unit tests, zero CLI calls)
python3 -m unittest scripts/test_voice_spike_0c_agy.py
python3 scripts/voice_spike_0c_agy.py --dry-run

# Option A + B: live agy CLI stream-json vs per-turn --resume benchmark
python3 scripts/voice_spike_0c_agy.py --mode cli --cwd . --output /tmp/voice-0c-agy-cli.json

# Option D: live isolated agy acp + --agent bridge-call benchmark (recommended)
python3 scripts/voice_spike_0c_agy.py --mode acp --cwd . --output /tmp/voice-0c-agy-acp.json

# Option C: google-antigravity Python SDK benchmark (requires GEMINI_API_KEY + package)
python3 scripts/voice_spike_0c_agy.py --mode sdk --cwd . --output /tmp/voice-0c-agy-sdk.json
```
