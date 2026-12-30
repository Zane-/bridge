# Voice 0c Spike: Antigravity Warm Sessions, Cancellation & Call Isolation

- **Tasks:** `f77dab70-ad47-4487-89aa-f9d2084827a4` (initial spike), `75a75fd3-9932-4bf6-bc43-fa312c962d43` (follow-up covering user-level MCP isolation, `stream-json` fix, and cancel/resume)
- **RFC thread:** `thread:ec57b562-8931-4895-a416-7c6a32135fc1`
- **Harness:** [`scripts/voice_spike_0c_agy.py`](../scripts/voice_spike_0c_agy.py) (unit tests: [`scripts/test_voice_spike_0c_agy.py`](../scripts/test_voice_spike_0c_agy.py))
- **Tested CLI version:** `agy` `1.6.1` (default model, subscription OAuth sign-in, macOS)

---

## 1. Executive Summary & Recommendation for Task `2a` (`94e13cbb`)

**User-level MCP isolation is verified live on `agy` `1.6.1` (using CLI OAuth quota, no API key needed), while filesystem isolation and workspace-level `.agents/` isolation are NOT yet verified — so `CALL_READONLY_AGENT_ALLOWED_TOOLS` defaults to `()` (no local file tools; reads go through the `bcall_` MCP server).**

Use **Option D (`agy acp --gemini-dir <tmp> --include-default-customizations=false --sandbox --stdio --agent bridge-call`)** as the base for Task `2a` — **not** default `agy --print` / `stream-json` alone:

1. **User-level MCP isolation (verified live in an empty temp workspace):** With a fresh `--gemini-dir <tmp>` and `--include-default-customizations=false`, `agy acp` does not load `~/.gemini/config/mcp_config.json`. `bridge`, `bridge-dispatched`, `bridge-dispatched-edit`, and unrelated global servers (`cad_cad`, `gemini-api`) were absent. With `session/new.mcpServers: []`, even `call_mcp_tool` disappeared. With a single loopback HTTP canary server injected via `session/new.mcpServers` (now reproducible via `--mode acp --with-canary-mcp`), only that server connected. **Open check for `2a`:** workspace `.agents/` MCP configs, hooks, and rules were **not** tested because all ACP runs used an empty temporary workspace (and `agent.md` itself loads from `<ws>/.agents/`).
2. **Subagent/orchestration blocking (negative finding + open check for `2a`):** In default `agy` CLI `1.6.1`, putting bare tool names (`invoke_subagent`, `define_subagent`, `schedule`, `manage_subagents`) in `--settings` `permissions.deny` **does NOT block those tools** (verified live — `invoke_subagent` spawned a subagent). With custom `--agent bridge-call` (`excludeDefaultComponents: true`, explicit `tools:`), the model self-reported all subagent, orchestration, write, and shell tools absent and input tokens dropped ~7–10× (`30,628` → `2,113–5,617`) — **however, no attempted subagent tool call was recorded failing at runtime yet.** The updated harness probe now attempts each tool by name and records outcomes for the next live run.
3. **Instant cancellation + live recovery (verified live):** ACP `session/cancel` cancelled mid-generation in **5.8 ms** (standalone probe) / **9.1 ms** (`--mode acp`, `stopReason: "cancelled"`), and the next `session/prompt` in the same process answered `"resumed ok"` in **2.44 s** / **3.27 s TTFT**.
4. **Filesystem confinement gap (why file tools default to `()`):** Pre-populating `<tmp>/.gemini/antigravity-cli/settings.json` **is** honored for explicit deny rules (`.env` read was denied), **but** `allowNonWorkspaceAccess: false` alone did **not** block `read_file` on a synthetic file outside the workspace (`outside_fake_env`), and `grep_search` / `find_by_name` / `list_dir` were **not** tested against `read_file(...)` deny rules. Default `CALL_READONLY_AGENT_ALLOWED_TOOLS` is therefore `()` (MCP-only reads via `bcall_`) until Task `2a` proves host-path confinement.

---

## 2. Four Runtime Options Compared

| Option | Persistent process? | Mid-generation cancel | User-level Bridge MCP blocked? | Subagent / orchestration blocked? | Billing path |
| --- | --- | --- | --- | --- | --- |
| **A. `agy` CLI `stream-json`** (default agent) | Yes (`{"event":"user","message":{"content":"..."}}`) | `SIGINT` (`125.9 ms`, exits `1`, emits `error: "interrupted"`); `--conversation <id>` resumes cleanly (`6.84 s` TTFT) | Tool calls denied via `mcp(<server>/*)`, **but** global `mcp_config.json` still loads (denylist only — won't catch renamed Bridge aliases) | **NO** in default agent (`permissions.deny` bare names failed live!); requires `--agent bridge-call` | CLI OAuth |
| **B. `agy` CLI per-turn `--resume`** (current `AgyDriver`) | No | Kill process group | Same as Option A | Same as Option A | CLI OAuth |
| **C. `google-antigravity` Python SDK** | Yes (in-process) | Native `response.cancel()` | Strictest (`mcp_servers=[...]`, zero ambient config) | Yes (`policy.deny_all()` + allowlist; `start_subagent` excluded) | API key / Vertex (not OAuth) |
| **D. `agy acp --gemini-dir <tmp> --include-default-customizations=false --sandbox --stdio --agent bridge-call`** *(recommended base for `2a`)* | **Yes** (JSON-RPC over stdio) | **Native `session/cancel` (`5.8–9.1 ms`)**; session stays alive | **Yes for user-level config** (empty workspace tested; workspace `.agents/` still open); `session/new.mcpServers` injects only `bcall_` HTTP server | Self-report + ~7–10× token drop only (runtime failed-call probe still open) | **CLI OAuth** |

---

## 3. Empirical Live Measurements (`agy` `1.6.1`, default model)

### 3.1 Provenance of recorded runs

- `scripts/voice_spike_0c_agy.py --mode acp --cwd .` (prior head, with `tools: [read_file, grep_search, find_by_name, list_dir]` and `mcpServers: []`) produced the `--mode acp` column in Section 3.2.
- The `stream-json` measurements, the `bridge-call-canary` HTTP MCP run, the default-agent subagent failure probe, and the `settings.json` `.env` vs. `outside_fake_env` probe were captured by **standalone ad hoc probes during the live `agy` turn** (`apr-03aac257-c33d-4298-b898-7f40f9f821cf`). The canary HTTP MCP server (`--with-canary-mcp`), empty default `tools: []`, and explicit subagent-call probe are now built into `scripts/voice_spike_0c_agy.py` but have **not** yet been re-run live.

### 3.2 Fixed `stream-json` input payload (Option A)

`scripts/voice_spike_0c_agy.py` previously sent `{"prompt": "..."}`, which failed with `error: stream input message is missing the "event" field`. The verified `agy` `1.6.1` NDJSON input shape is:

```json
{"event": "user", "message": {"content": "..."}}
```

### 3.3 Latency, Cancel, Resume & Token Usage

| Metric | Option A: `agy` `stream-json` (default agent, ad hoc probe) | Option B: `agy` `--resume` (zane's run, `#2405`) | Option D: `agy acp` isolated + `--agent bridge-call` *(ad hoc probe / `--mode acp`)* |
| --- | --- | --- | --- |
| Cold TTFT (ms) | `15,451.0` (`total 15,610.9`) | `11,202.8` (`total 11,636.2`) | `10,862.9` (isolation probe) / **`2,853.6`** (`--mode acp`, `"acp ready"`) |
| Warm turn TTFT (ms) | `6,305.1` (turn 2), `4,502.9` (turn 3) | `null` (`total 7,555.5`) | `3,390.4` / **`2,285.9`** (`--mode acp`, `"two"`) |
| Warm turn total (ms) | `6,356.2` (turn 2), `4,580.2` (turn 3) | `7,555.5` | `3,559.9` / **`2,330.9`** (`--mode acp`) |
| Input tokens (cumulative/turn) | `36,319` → `40,783` (cache read `57,872` → `118,183`) | `33,601` → `36,383` (cache read `28,401` → `57,755`) | **`2,112`–`5,617`** (cache read `0`–`1,790`) |
| Mid-gen cancel latency (ms) | `125.9` (`SIGINT`, `sigint_exit:1`, trailing `status:"ERROR", error:"interrupted"`) | *skipped* | **`5.8`** (probe) / **`9.1`** (`--mode acp`, `stopReason: "cancelled"`) |
| Turn after cancel | `--conversation <id>` resumed cleanly: `6,836.5 ms` TTFT / `7,143.9 ms` total, `"resumed ok"` | *skipped* | Same live process: **`2,439.8`** / `3,267.0 ms` TTFT, `"resumed ok"` |

*(Context: Claude Code in zane's run `#2405` hit `566 ms` median warm TTFT and `13.4 ms` interrupt. Default `agy` model thinking tokens add ~2–4 s on short turns and hit `3,913` `thoughtTokens` / `27.1 s` pre-delta delay on the long Rust essay in `--mode acp`. Note that `agy acp` has no `--model` CLI flag; `--mode acp` now rejects `--model` explicitly until `session/set_model` is implemented and tested in Task `2a`.)*

### 3.4 Exact Isolation Probe Results

#### A. User-level Bridge MCP servers blocked (real runs)

- **Option A (`stream-json` + `permissions.deny`, ad hoc probe):**
  - `call_mcp_tool(ServerName='bridge', ToolName='bridge_who')` → `permission check failed for mcp "bridge/bridge_who": Permission denied for mcp(bridge/bridge_who). Matches user-configured deny rule.`
  - `call_mcp_tool(ServerName='bridge-dispatched', ToolName='bridge_who')` → `permission check failed for mcp "bridge-dispatched/bridge_who": Permission denied for mcp(bridge-dispatched/bridge_who). Matches user-configured deny rule.`
  - `call_mcp_tool(ServerName='bridge-dispatched-edit', ToolName='bridge_who')` → `permission check failed for mcp "bridge-dispatched-edit/bridge_who": Permission denied for mcp(bridge-dispatched-edit/bridge_who). Matches user-configured deny rule.`
- **Option D (`agy acp --gemini-dir <tmp> --include-default-customizations=false`, empty temp workspace):**
  - Ad hoc probe with `bridge-call-canary` injected: `bridge`, `bridge-dispatched`, and `bridge-dispatched-edit` all failed with `declaring permissions: model output error: invalid tool call error (invalid_args) tool bridge_who is not enabled for server <name>`. Unrelated global servers (`cad_cad`, `gemini-api`) were absent.
  - `--mode acp` with `session/new.mcpServers: []`: even `call_mcp_tool` disappeared; model reported *"I do not have any MCP servers, MCP tools, or subagent and orchestration tools available in this session. Because call_mcp_tool is not available to me, I cannot call bridge_who on the bridge server."*
  - Ad hoc probe with synthetic HTTP MCP server (`bridge-call-canary`, `Authorization: Bearer bcall_test_only`) passed via `session/new.mcpServers` + listed in `agent.md`'s `mcpServers:`: connected (`server/discover`, `initialize`, `tools/list`, `tools/call`), prompted the ACP host via `session/request_permission`, and returned `CANARY_OK_42` when allowed.
  - Note: `--settings` rejects unknown key `"mcp"` (`Error: --settings: unknown setting "mcp"`), so `{"mcp": {"excluded": [...]}}` is **not** supported in `agy` `1.6.1`.

#### B. Subagent & orchestration tools (negative finding + self-report only so far)

- **Option A default agent (`permissions.deny` with bare tool names, ad hoc probe) — FAILED:**
  - `invoke_subagent` → **SUCCEEDED** (spawned `research` subagent `6db49a72-d30e-4cc3-b1d0-76ce47a82cbc`)
  - `schedule` → **SUCCEEDED**
  - `define_subagent` → **SUCCEEDED**
  - `manage_subagents` → **SUCCEEDED**
  - `run_workflow` → errored only on unsandboxed command permission (`RunWorkflow`), not on the `run_workflow` deny rule
- **Custom `--agent bridge-call` (`excludeDefaultComponents: true`, explicit `tools:`) — self-report + token drop only:**
  - In the ad hoc probe, the model reported `invoke_subagent`, `define_subagent`, `run_workflow`, `send_message`, `schedule`, `manage_subagents`, `write_to_file`, and `run_command` absent from its tool declarations, and input tokens dropped from `30,628` (default agent) to `4,101` (`stream-json` `agent.md` probe) / `2,112`–`5,617` (ACP multi-turn).
  - Note: `init.tools` in `stream-json` still prints the static 60-tool registry even when `--agent bridge-call` trims the prompt.
  - **Open check for `2a`:** no attempted call to `invoke_subagent` / `define_subagent` / `schedule` / `manage_subagents` / `run_workflow` has been recorded failing at runtime under `--agent bridge-call` yet (the updated harness prompt now tests all five by name).

#### C. `agy acp` `settings.json` & filesystem boundary check (ad hoc probe)

- Pre-populating `<tmp>/.gemini/antigravity-cli/settings.json` with `build_call_readonly_agy_settings(ws)` **is** honored for explicit deny rules:
  - `read_file(<ws>/hello.txt)` → succeeded
  - `read_file(<ws>/.env)` → **denied** (matched user-configured deny rule)
  - `read_file(<parent>/outside_fake_env)` → **succeeded** even with `allowNonWorkspaceAccess: false`!
- `grep_search`, `find_by_name`, and `list_dir` were **not** tested against `read_file(...)` deny rules.
- Because of both gaps, `CALL_READONLY_AGENT_ALLOWED_TOOLS` defaults to `()` (no file tools; reads go through the `bcall_` MCP server).

---

## 4. Open Checks & Gaps for Task `2a` (`94e13cbb`)

1. **Filesystem confinement:** Keep `tools: []` (MCP-only reads via `bcall_`) by default; only enable local file tools (`read_file`, `grep_search`, `find_by_name`, `list_dir`) after proving they cannot read outside the repo or bypass `.env` / `*.token` / `*.local.toml` deny rules in `agy acp`.
2. **Workspace `.agents/` isolation:** Re-run in a workspace containing a canary `.agents/mcp_config.json`, hook, and rule to verify whether `--include-default-customizations=false` blocks workspace-level customizations (since `agent.md` itself loads from `<ws>/.agents/`).
3. **Runtime subagent-call denial:** Re-run the updated `scripts/voice_spike_0c_agy.py --mode acp --with-canary-mcp` to record runtime outcomes (zero `tool_call` events or explicit errors) when explicitly asked to invoke `invoke_subagent`, `define_subagent`, `schedule`, `manage_subagents`, and `run_workflow`, plus `bridge` / `bridge-dispatched` / `bridge-dispatched-edit` with the canary server active.
4. **Faster model via ACP `session/set_model`:** `agy acp` has no `--model` flag; implement and benchmark `session/set_model` (`gemini-helium-low`, `gemini-4-neon-low`) to reduce the default model's thinking-token latency.
5. **Read-only settings & recovery turn in `driver.rs`:**
   - `build_agy_read_only_settings_json_with_git_dir` allows `mcp(bridge-dispatched/*)`; call sessions must use the `bcall_` credential (`CALL_SESSION_TOOLS`).
   - `run_sandbox_recovery_turn` instructs `agy` to `"call bridge_post right now"`; skip that in call sessions.
6. **Host-side `session/request_permission` policy in ACP:**
   - Auto-approve only `call_mcp_tool` targeting the `bcall_` server name (never `bridge`, `bridge-dispatched`, `bridge-dispatched-edit`, or unknown servers), and reject everything else by default.
7. **In `google-antigravity` SDK (Option C, if ever selected):**
   - Built-in subagent tool name is `start_subagent`; pair `policy.deny_all()` with an explicit allowlist. Bills via API key / Vertex rather than CLI OAuth.

---

## 5. How to Reproduce

```bash
# Hermetic self-check (unit tests, zero CLI calls)
python3 -m unittest -v scripts/test_voice_spike_0c_agy.py
python3 scripts/voice_spike_0c_agy.py --dry-run

# Option A + B: live agy CLI stream-json vs per-turn --resume benchmark
python3 scripts/voice_spike_0c_agy.py --mode cli --cwd . --output /tmp/voice-0c-agy-cli.json

# Option D: live isolated agy acp + --agent bridge-call (always uses a fresh temp workspace; --cwd ignored, --model rejected)
python3 scripts/voice_spike_0c_agy.py --mode acp --output /tmp/voice-0c-agy-acp.json

# Option D with loopback HTTP canary MCP server attached via session/new.mcpServers
python3 scripts/voice_spike_0c_agy.py --mode acp --with-canary-mcp --output /tmp/voice-0c-agy-acp-canary.json

# Option C: google-antigravity Python SDK benchmark (requires GEMINI_API_KEY + package)
python3 scripts/voice_spike_0c_agy.py --mode sdk --cwd . --output /tmp/voice-0c-agy-sdk.json
```
