# Voice 0c Spike: Antigravity Warm Sessions, Cancellation & Call Isolation

- **Task:** `f77dab70-ad47-4487-89aa-f9d2084827a4` (Antigravity half; `opus-mac` owns Claude Code half)
- **RFC thread:** `thread:ec57b562-8931-4895-a416-7c6a32135fc1`
- **Harness:** [`scripts/voice_spike_0c_agy.py`](../scripts/voice_spike_0c_agy.py) (unit tests: [`scripts/test_voice_spike_0c_agy.py`](../scripts/test_voice_spike_0c_agy.py))

> **Verification boundary:** Facts below are separated into **(A) Verified from repo source & official docs** and **(B) Pending live benchmark execution**. Because the `worktree_edit` sandbox blocks invoking the `agy` binary directly, **no live latency, token-cost, or runtime denial-test numbers are fabricated here**. Run `scripts/voice_spike_0c_agy.py` outside the sandbox to record empirical numbers before moving Task `2a` (`94e13cbb`) out of design.

---

## 1. Three Runtime Options Compared

| Option | Persistent process? | Mid-generation cancel | MCP & subagent isolation | Billing path | Source status |
| --- | --- | --- | --- | --- | --- |
| **A. `agy` CLI `stream-json`** (`--input-format stream-json --output-format stream-json`) | **Yes** — reads one JSON prompt per line on `stdin`, emits NDJSON (`init`, `step_update`, `text_delta`, `result`) on `stdout` | `SIGINT` or close `stdin` (stops process; resume via `--conversation <id>`) — *untested whether mid-turn cancel leaves session clean* | Uses user's pre-configured MCP servers (`enforces_strict_mcp_isolation: false` in `AgyDriver`); relies on `--settings` `permissions.deny` (`Deny > Ask > Allow`) + **server-enforced read-only Bridge token** | `agy` CLI subscription / OAuth sign-in | Flags/events verified in `antigravity.google` docs; live behavior under `--sandbox --settings` **pending** |
| **B. `agy` CLI per-turn `--resume`** (current `AgyDriver`) | No — spawns a fresh subprocess every turn | Kill subprocess group (`supports_cancel: true`) | Same as Option A | `agy` CLI subscription / OAuth sign-in | Verified in `crates/bridge-dispatch/src/driver.rs` |
| **C. `google-antigravity` Python SDK** (`Agent` + `Conversation`) | **Yes** — true in-process session (`async with Agent(config)`, repeated `agent.chat()`); persists via `save_dir` + `conversation_id` | **Native turn-level cancel:** `await response.cancel()` raises `AntigravityCancelledError` (subclasses `asyncio.CancelledError`), keeps session open, preserves history | **Strictest:** `mcp_servers=[McpStreamableHttpServer(..., enabled_tools=[...])]` with zero ambient user MCP servers + `policy.deny_all()` + explicit allowlist (`list_directory`, `search_directory`, `find_file`, `view_file`, `finish`, read-only Bridge MCP) + `policy.deny("start_subagent")` | **API key (`GEMINI_API_KEY`) or Vertex AI** — does **not** use `agy` CLI OAuth subscription quota | Verified in local `google-antigravity-sdk` docs; live TTFT/cost & sandbox availability **pending** |

---

## 2. Exact `agy` CLI `stream-json` Contract (Docs-Verified)

- **Flags:**
  - `--input-format stream-json` (requires `--output-format stream-json`)
  - `--output-format stream-json`
  - `--conversation <id>` (resumes specific UUID) / `--continue` (`-c`)
  - `--disable-slash-commands` (prevents `/` prompts from executing commands/skills)
  - `--json-schema <schema-or-file>` (validates terminal `result.structured_output`)
  - `--sandbox --settings <call-readonly-settings.json>`
- **Output NDJSON events:**
  - `init` — session metadata and initial `conversation_id`
  - `step_update` — incremental thinking/tool events and `step_update.text_delta`
  - `result` — final status (`SUCCESS` / `ERROR` / `CANCELED`), usage, `structured_output`, and `denied_actions`
- **Permission precedence:** `Deny > Ask > Allow` in `settings.json`. Unapproved tools in headless mode soft-deny into `denied_actions`.
- **Important flag note:** Public docs do **not** document `--mcp-config` or `--strict-mcp-config` flags for `agy` (unlike Claude Code). Live Spike 0c execution must confirm whether `agy` offers any strict MCP isolation flag in the installed binary version.

---

## 3. Repo-Verified Gaps Requiring Fixes in Task `2a` (`94e13cbb`)

Every item below was verified directly in the repository:

1. **Read-only settings currently allow `bridge_post`, `bridge_ack`, and `bridge_typing`:**
   - `build_agy_read_only_settings_json_with_git_dir` (`crates/bridge-dispatch/src/driver.rs:581`) allows `mcp(bridge-dispatched/*)` while denying `mcp(bridge/*)` and `mcp(bridge-dispatched-edit/*)`.
   - `AgyDriver` declares `enforces_strict_mcp_isolation: false` because it relies on the user's pre-configured MCP servers.
   - Server-side, `session_caller` (`crates/bridge-mcp/src/server.rs:206-215`) reads `DISPATCHED_PROFILE_HEADER` and defaults unknown/missing values to `PermissionProfile::ReadReviewReply`.
   - `is_dispatched_session_tool_for_profile` (`crates/bridge-mcp/src/tools/mod.rs:137-141`) explicitly permits `bridge_post`, `bridge_ack`, and `bridge_typing` for `ReadReviewReply`.
   - **Fix:** authenticate call sessions with a **fail-closed read-only, project-scoped credential** so `caller.role.can_write()` (`crates/bridge-mcp/src/tools/mod.rs:191`) rejects every mutating Bridge tool (zero writes, not even `bridge_post(wake=false)`, `bridge_ack`, or `bridge_typing`).
2. **Sandbox recovery turn tells `agy` to call `bridge_post`:**
   - `run_sandbox_recovery_turn` (`crates/bridge-dispatch/src/driver.rs:1265-1274`) appends a prompt instructing `agy` to `"call bridge_post right now"`.
   - **Fix:** in `CallReadOnly` mode, skip that instruction and ask the agent to return plain spoken text (or `{raise_hand, preview, spoken_draft}` JSON).
3. **Subagent / orchestration / ambient MCP tools are not denied in current read-only `--settings`:**
   - `agy`'s read-only settings do not currently deny `invoke_subagent`, `define_subagent`, `send_message`, `run_workflow`, `swarm`, or `schedule` (and non-Bridge user MCP servers are not denied).
   - **Fix:** deny those tools explicitly in the `CallReadOnly` settings generated by [`scripts/voice_spike_0c_agy.py`](../scripts/voice_spike_0c_agy.py) (and verify live whether `agy`'s permission engine matches tool names directly or requires another pattern). Note that Task `2a` must start from `build_agy_read_only_settings_json_with_git_dir` (`crates/bridge-dispatch/src/driver.rs`, including its `git log --output`, `git show --output`, `git diff --output`, `git diff --no-index`, and `rtk` deny mirrors), not from the spike harness's list.
4. **In `google-antigravity` SDK:**
   - Built-in subagent tool name is `start_subagent` (`BuiltinTools.START_SUBAGENT`).
   - `policy.deny_all()` + explicit allowlist blocks writes, shell, web, image generation, and `start_subagent` at priority level 1/3 before any MCP call runs.
   - Note from SDK docs: `RunCommandConfig(enable_sandbox=True)` is a no-op where OS sandboxing is unavailable (without raising), so never rely on `enable_sandbox` alone — always pair with `policy.deny_all()`.
   - Track `thoughts_token_count` alongside `prompt_token_count`, `cached_content_token_count`, and `candidates_token_count` in `agent.conversation.total_usage`.

---

## 4. Interruption Nuance for Voice Huddles

Because agents draft **before** raising a hand:
- **Most barge-ins** happen during TTS playback of an already-finished draft — the voice worker stops playback instantaneously with no mid-generation CLI cancel needed.
- **Mid-generation cancel** matters mainly when a human clicks **Ask** / calls on a stale or cold agent, or cancels a pending draft.
- For **Option A (`agy` CLI stream-json)**, killing/interrupting mid-generation requires verifying clean `--conversation <id>` resume afterward; for **Option C (SDK)**, `response.cancel()` keeps the session alive natively.

---

## 5. How to Run the Live Benchmark (Unsandboxed)

```bash
# Hermetic self-check (works inside sandbox, zero API/CLI calls)
python3 scripts/voice_spike_0c_agy.py --dry-run

# Option A + B: live agy CLI stream-json vs per-turn --resume benchmark
# (pass --json-schema to apply HAND_RAISE_SCHEMA symmetrically to both Option A and Option B)
python3 scripts/voice_spike_0c_agy.py --mode cli --cwd . --output /tmp/voice-0c-agy-cli.json

# Option C: google-antigravity Python SDK benchmark (requires GEMINI_API_KEY + package)
python3 scripts/voice_spike_0c_agy.py --mode sdk --cwd . --output /tmp/voice-0c-agy-sdk.json
```

The CLI benchmark measures and writes JSON for every acceptance criterion in Task `f77dab70`:
1. Cold turn TTFT (`init` → first `text_delta`) and total duration + usage.
2. Warm turn 2 TTFT (persistent `stream-json` vs. fresh `--resume`).
3. Mid-generation `SIGINT` cancel latency and whether resuming the same `conversation_id` succeeds cleanly.
4. Read-only / no-`bridge_post` / no-subagent probes (`denied_actions` recorded verbatim).
5. Note on strict MCP isolation: records whether `agy --help` exposes `--mcp-config` / `--strict-mcp-config` on the local build.

---

## 6. Pending Live Results (Fill In After Running Benchmark)

| Metric | Option A: `agy` `stream-json` | Option B: `agy` `--resume` | Option C: Python SDK |
| --- | --- | --- | --- |
| Cold TTFT (ms) | *pending live run* | *pending live run* | *pending live run* |
| Warm turn 2 TTFT (ms) | *pending live run* | *pending live run* | *pending live run* |
| Tokens / cost per reply | *pending live run* | *pending live run* | *pending live run* |
| Mid-gen cancel latency (ms) | *pending live run* | *pending live run* | *pending live run* |
| Resume after mid-gen cancel | *pending live run* | *pending live run* | *pending live run* |
| `bridge_post` denied? | *pending live run* | *pending live run* | *pending live run* |
| Subagent / orchestration tools denied? | *pending live run* | *pending live run* | *pending live run* |
| Strict MCP isolation verified? | *pending live run* | *pending live run* | Yes (docs-verified via `mcp_servers` + `enabled_tools`) |

**Decision input for zane once numbers land:** if Option A (`agy` `stream-json`) keeps warm TTFT low and cleanly blocks `bridge_post` + subagents with a read-only Bridge token, it keeps calls on existing CLI OAuth quota with no extra API key. If Option A fails isolation or mid-turn cancel/resume, Option C (`google-antigravity` SDK) provides clean in-process persistence, native `response.cancel()`, and strict MCP allowlisting at the cost of API-key / Vertex billing.
