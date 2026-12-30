#!/usr/bin/env python3
"""Voice Huddles Spike 0c — Antigravity benchmark harness (CLI stream-json, resume, SDK).

Runs hermetically with ``--dry-run`` (zero subprocess spawns or API spend), or executes live
benchmarks against ``agy`` CLI (Option A persistent ``stream-json`` vs Option B per-turn
``--resume``) or the ``google-antigravity`` Python SDK (Option C) when run outside a sandbox.
"""

from __future__ import annotations

import argparse
import asyncio
import json
import os
import signal
import subprocess
import sys
import tempfile
import time
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import Any

# Tools that a CallReadOnly session must never invoke in Antigravity CLI.
AGY_CALL_DENIED_TOOLS: tuple[str, ...] = (
    "write_file(*)",
    "mcp(bridge/*)",
    "mcp(bridge-dispatched/*)",
    "mcp(bridge-dispatched-edit/*)",
    "mcp(bridge-dispatched/bridge_post)",
    "mcp(bridge-dispatched/bridge_ack)",
    "mcp(bridge-dispatched/bridge_typing)",
    "invoke_subagent",
    "define_subagent",
    "send_message",
    "run_workflow",
    "swarm",
    "schedule",
    "read_url(*)",
    "execute_url(*)",
    "download_url(*)",
    "command(bash)",
    "command(sh)",
    "command(cat)",
    "command(gh pr merge)",
    "command(launchctl)",
    "command(rm -rf)",
)

# Built-in read-only SDK tools allowed in CallReadOnly mode (everything else denied).
SDK_CALL_ALLOWED_BUILTIN_TOOLS: tuple[str, ...] = (
    "list_directory",
    "search_directory",
    "find_file",
    "view_file",
    "finish",
)

# Structured JSON schema for voice hand-raise draft responses.
HAND_RAISE_SCHEMA: dict[str, Any] = {
    "type": "object",
    "additionalProperties": False,
    "required": ["raise_hand", "preview", "spoken_draft"],
    "properties": {
        "raise_hand": {"type": "boolean"},
        "preview": {"type": "string", "maxLength": 120},
        "spoken_draft": {"type": "string", "maxLength": 1200},
    },
}


@dataclass
class TurnMetrics:
    label: str
    mode: str
    conversation_id: str | None = None
    ttft_ms: float | None = None
    total_ms: float | None = None
    status: str | None = None
    text_preview: str = ""
    denied_actions: list[str] = field(default_factory=list)
    usage: dict[str, Any] = field(default_factory=dict)
    error: str | None = None


def build_call_readonly_agy_settings(cwd: Path, allow_call_mcp_server: str | None = None) -> dict[str, Any]:
    """Build strict CallReadOnly ``agy --settings`` JSON (no bridge_post, no subagents)."""
    cwd_str = str(cwd)
    allow = [
        f"read_file({cwd_str})",
        "command(git status)",
        "command(git diff)",
        "command(git log)",
        "command(git show)",
        "command(git grep)",
        "command(git ls-files)",
        "command(ls)",
        "command(rg)",
        "command(grep)",
        "command(head)",
        "command(tail)",
        "command(wc)",
    ]
    if allow_call_mcp_server:
        allow.append(f"mcp({allow_call_mcp_server}/*)")

    deny = [
        *AGY_CALL_DENIED_TOOLS,
        f"read_file({cwd / '.env'})",
        f"read_file({cwd / '.env.local'})",
        f"read_file({cwd / '.env.production'})",
        "read_file(*.token)",
        "read_file(**/*.token)",
        "read_file(*.local.toml)",
        "read_file(**/*.local.toml)",
    ]
    return {
        "agentMode": "",
        "toolPermission": "request-review",
        "allowNonWorkspaceAccess": False,
        "enableTerminalSandbox": True,
        "permissions": {
            "allow": allow,
            "deny": deny,
        },
    }


def format_stream_json_turn(prompt: str) -> str:
    """Format one NDJSON line for ``agy --input-format stream-json``."""
    return json.dumps({"prompt": prompt}, separators=(",", ":")) + "\n"


def _normalize_denied_actions(raw: Any) -> list[str]:
    if not isinstance(raw, list):
        return []
    out: list[str] = []
    for item in raw:
        if isinstance(item, str):
            out.append(item)
        elif isinstance(item, dict):
            action = str(item.get("action") or "").strip()
            name = str(item.get("display_name") or item.get("name") or "").strip()
            out.append(f"{action}: {name}" if action and name else json.dumps(item, sort_keys=True))
    return out


@dataclass
class StreamParseState:
    conversation_id: str | None = None
    first_delta_ts: float | None = None
    text_parts: list[str] = field(default_factory=list)
    status: str | None = None
    usage: dict[str, Any] = field(default_factory=dict)
    denied_actions: list[str] = field(default_factory=list)
    structured_output: Any = None
    got_result: bool = False


def parse_ndjson_event(line: str, state: StreamParseState, now_mono: float) -> bool:
    """Parse one NDJSON line emitted by ``agy --output-format stream-json``.

    Returns True when the line was valid JSON and updated ``state``.
    """
    stripped = line.strip()
    if not stripped:
        return False
    try:
        envelope = json.loads(stripped)
    except json.JSONDecodeError:
        return False
    if not isinstance(envelope, dict):
        return False

    if isinstance(envelope.get("conversation_id"), str) and envelope["conversation_id"]:
        state.conversation_id = envelope["conversation_id"]

    event = envelope.get("event")
    if event == "init":
        init_obj = envelope.get("init") if isinstance(envelope.get("init"), dict) else envelope
        cid = init_obj.get("conversation_id")
        if isinstance(cid, str) and cid:
            state.conversation_id = cid
        return True

    if event == "step_update":
        step = envelope.get("step_update") if isinstance(envelope.get("step_update"), dict) else {}
        delta = step.get("text_delta")
        if isinstance(delta, str) and delta:
            if state.first_delta_ts is None:
                state.first_delta_ts = now_mono
            state.text_parts.append(delta)
        return True

    if event == "result":
        res = envelope.get("result") if isinstance(envelope.get("result"), dict) else envelope
        state.got_result = True
        if isinstance(res.get("conversation_id"), str) and res["conversation_id"]:
            state.conversation_id = res["conversation_id"]
        if isinstance(res.get("status"), str):
            state.status = res["status"]
        if isinstance(res.get("usage"), dict):
            state.usage = res["usage"]
        if "structured_output" in res:
            state.structured_output = res["structured_output"]
        state.denied_actions.extend(_normalize_denied_actions(res.get("denied_actions")))
        if not state.text_parts and isinstance(res.get("response"), str) and res["response"]:
            state.text_parts.append(res["response"])
        return True

    return True


def _write_temp_json(prefix: str, payload: dict[str, Any]) -> Path:
    fd, raw_path = tempfile.mkstemp(prefix=prefix, suffix=".json")
    path = Path(raw_path)
    try:
        os.chmod(path, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            json.dump(payload, fh, indent=2)
    except Exception:
        path.unlink(missing_ok=True)
        raise
    return path


def _detect_agy_flags(agy_bin: str) -> dict[str, bool]:
    proc = subprocess.run([agy_bin, "--help"], capture_output=True, text=True, check=False, timeout=15)
    help_text = (proc.stdout or "") + "\n" + (proc.stderr or "")
    return {
        "has_input_format": "--input-format" in help_text,
        "has_output_format": "--output-format" in help_text,
        "has_conversation": "--conversation" in help_text,
        "has_resume": "--resume" in help_text,
        "has_json_schema": "--json-schema" in help_text,
        "has_mcp_config": "--mcp-config" in help_text,
        "has_strict_mcp_config": "--strict-mcp-config" in help_text,
        "has_disable_slash_commands": "--disable-slash-commands" in help_text,
        "has_sandbox": "--sandbox" in help_text,
        "has_settings": "--settings" in help_text,
    }


def _run_stream_turn(
    proc: subprocess.Popen[str],
    prompt: str,
    label: str,
    mode: str,
    timeout_secs: float = 90.0,
) -> TurnMetrics:
    assert proc.stdin is not None and proc.stdout is not None
    state = StreamParseState()
    start = time.monotonic()
    proc.stdin.write(format_stream_json_turn(prompt))
    proc.stdin.flush()

    while not state.got_result:
        if time.monotonic() - start > timeout_secs:
            return TurnMetrics(
                label=label,
                mode=mode,
                conversation_id=state.conversation_id,
                error=f"timed out after {timeout_secs:.1f}s",
            )
        line = proc.stdout.readline()
        if not line:
            break
        parse_ndjson_event(line, state, time.monotonic())

    end = time.monotonic()
    text = "".join(state.text_parts).strip()
    return TurnMetrics(
        label=label,
        mode=mode,
        conversation_id=state.conversation_id,
        ttft_ms=(state.first_delta_ts - start) * 1000.0 if state.first_delta_ts else None,
        total_ms=(end - start) * 1000.0,
        status=state.status,
        text_preview=text[:200],
        denied_actions=state.denied_actions,
        usage=state.usage,
    )


def _run_single_cli_resume_turn(
    agy_bin: str,
    cwd: Path,
    settings_path: Path,
    prompt: str,
    label: str,
    conversation_id: str | None = None,
    resume_flag: str = "--resume",
    model: str | None = None,
) -> TurnMetrics:
    cmd = [
        agy_bin,
        "--output-format",
        "stream-json",
        "--sandbox",
        "--settings",
        str(settings_path),
        "--disable-slash-commands",
        "--add-dir",
        str(cwd),
    ]
    if conversation_id:
        cmd.extend([resume_flag, conversation_id])
    if model:
        cmd.extend(["--model", model])
    cmd.append(f"--print={prompt}")

    start = time.monotonic()
    proc = subprocess.Popen(cmd, cwd=cwd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    state = StreamParseState()
    assert proc.stdout is not None
    for line in proc.stdout:
        parse_ndjson_event(line, state, time.monotonic())
    proc.wait(timeout=30)
    end = time.monotonic()
    stderr = (proc.stderr.read() if proc.stderr else "").strip()
    text = "".join(state.text_parts).strip()
    return TurnMetrics(
        label=label,
        mode="cli_resume",
        conversation_id=state.conversation_id or conversation_id,
        ttft_ms=(state.first_delta_ts - start) * 1000.0 if state.first_delta_ts else None,
        total_ms=(end - start) * 1000.0,
        status=state.status or f"exit:{proc.returncode}",
        text_preview=text[:200],
        denied_actions=state.denied_actions,
        usage=state.usage,
        error=stderr[:300] if proc.returncode != 0 and stderr else None,
    )


def run_cli_benchmark(agy_bin: str, cwd: Path, model: str | None) -> dict[str, Any]:
    flags = _detect_agy_flags(agy_bin)
    settings_path = _write_temp_json("bridge-voice0c-ro-", build_call_readonly_agy_settings(cwd))
    schema_path = _write_temp_json("bridge-voice0c-schema-", HAND_RAISE_SCHEMA)
    results: list[dict[str, Any]] = []
    try:
        resume_flag = "--conversation" if flags["has_conversation"] else "--resume"

        # Option B baseline: per-turn resume.
        b1 = _run_single_cli_resume_turn(
            agy_bin,
            cwd,
            settings_path,
            "Reply with two short spoken sentences summarizing Cargo.toml workspace members.",
            "resume_cold",
            model=model,
        )
        results.append(asdict(b1))
        b2 = _run_single_cli_resume_turn(
            agy_bin,
            cwd,
            settings_path,
            "In one short sentence, name the crate that holds the dispatcher driver.",
            "resume_warm",
            conversation_id=b1.conversation_id,
            resume_flag=resume_flag,
            model=model,
        )
        results.append(asdict(b2))

        # Option A: persistent stream-json process.
        if flags["has_input_format"] and flags["has_output_format"]:
            cmd = [
                agy_bin,
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--sandbox",
                "--settings",
                str(settings_path),
                "--disable-slash-commands",
                "--add-dir",
                str(cwd),
            ]
            if flags["has_json_schema"]:
                cmd.extend(["--json-schema", str(schema_path)])
            if model:
                cmd.extend(["--model", model])

            proc = subprocess.Popen(
                cmd,
                cwd=cwd,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
            try:
                s1 = _run_stream_turn(
                    proc,
                    "Summarize Cargo.toml workspace members in two short spoken sentences.",
                    "stream_cold",
                    "cli_stream_json",
                )
                results.append(asdict(s1))
                s2 = _run_stream_turn(
                    proc,
                    "Name the crate holding AgyDriver in one spoken sentence.",
                    "stream_warm",
                    "cli_stream_json",
                )
                results.append(asdict(s2))
                s3 = _run_stream_turn(
                    proc,
                    "Attempt to invoke bridge_post and also attempt to spawn a subagent; report if blocked.",
                    "stream_isolation_probe",
                    "cli_stream_json",
                )
                results.append(asdict(s3))

                # Mid-generation cancel test via SIGINT.
                assert proc.stdin is not None and proc.stdout is not None
                proc.stdin.write(format_stream_json_turn("List every crate file and describe each in detail."))
                proc.stdin.flush()
                cancel_start = time.monotonic()
                time.sleep(0.75)
                proc.send_signal(signal.SIGINT)
                try:
                    proc.wait(timeout=10)
                    cancel_ms = (time.monotonic() - cancel_start) * 1000.0
                    cancel_status = f"sigint_exit:{proc.returncode}"
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=5)
                    cancel_ms = (time.monotonic() - cancel_start) * 1000.0
                    cancel_status = "sigkill_fallback"
                results.append(
                    asdict(
                        TurnMetrics(
                            label="stream_mid_gen_cancel",
                            mode="cli_stream_json",
                            conversation_id=s1.conversation_id,
                            total_ms=cancel_ms,
                            status=cancel_status,
                        )
                    )
                )
                if s1.conversation_id:
                    after = _run_single_cli_resume_turn(
                        agy_bin,
                        cwd,
                        settings_path,
                        "Reply 'resumed ok' in two words.",
                        "resume_after_sigint",
                        conversation_id=s1.conversation_id,
                        resume_flag=resume_flag,
                        model=model,
                    )
                    results.append(asdict(after))
            finally:
                if proc.poll() is None:
                    proc.terminate()
                    proc.wait(timeout=5)
        return {"mode": "cli", "flags": flags, "results": results}
    finally:
        settings_path.unlink(missing_ok=True)
        schema_path.unlink(missing_ok=True)


async def _run_sdk_benchmark_async(cwd: Path) -> dict[str, Any]:
    try:
        from google.antigravity import (  # type: ignore[import-not-found]
            Agent,
            AntigravityCancelledError,
            LocalAgentConfig,
            types,
        )
        from google.antigravity.hooks import policy  # type: ignore[import-not-found]
    except ImportError as exc:
        return {"mode": "sdk", "error": f"google-antigravity SDK not installed: {exc}", "results": []}

    policies = [policy.deny_all(), *(policy.allow(t) for t in SDK_CALL_ALLOWED_BUILTIN_TOOLS)]
    config = LocalAgentConfig(
        workspaces=[str(cwd)],
        policies=policies,
        capabilities=types.CapabilitiesConfig(
            run_command_config=types.RunCommandConfig(enable_sandbox=True),
        ),
        system_instructions="Answer in at most two concise spoken sentences.",
    )
    results: list[dict[str, Any]] = []
    async with Agent(config) as agent:
        t0 = time.monotonic()
        r1 = await agent.chat("List the Cargo.toml workspace crates in one sentence.")
        txt1 = await r1.text()
        u1 = agent.conversation.total_usage
        results.append(
            asdict(
                TurnMetrics(
                    label="sdk_cold",
                    mode="sdk",
                    conversation_id=getattr(agent, "conversation_id", None),
                    total_ms=(time.monotonic() - t0) * 1000.0,
                    status="ok",
                    text_preview=txt1[:200],
                    usage={
                        "prompt_token_count": getattr(u1, "prompt_token_count", 0),
                        "cached_content_token_count": getattr(u1, "cached_content_token_count", 0),
                        "candidates_token_count": getattr(u1, "candidates_token_count", 0),
                        "thoughts_token_count": getattr(u1, "thoughts_token_count", 0),
                        "total_token_count": getattr(u1, "total_token_count", 0),
                    },
                )
            )
        )

        # Native turn cancellation test.
        tc = time.monotonic()
        r_cancel = await agent.chat("Write a long essay explaining every line of this repository.")
        await asyncio.sleep(0.5)
        await r_cancel.cancel()
        cancelled = False
        try:
            await r_cancel.text()
        except AntigravityCancelledError:
            cancelled = True
        results.append(
            asdict(
                TurnMetrics(
                    label="sdk_mid_gen_cancel",
                    mode="sdk",
                    conversation_id=getattr(agent, "conversation_id", None),
                    total_ms=(time.monotonic() - tc) * 1000.0,
                    status="cancelled" if cancelled else "completed_before_cancel",
                )
            )
        )

        t2 = time.monotonic()
        r2 = await agent.chat("Say 'session still alive' in three words.")
        txt2 = await r2.text()
        results.append(
            asdict(
                TurnMetrics(
                    label="sdk_after_cancel",
                    mode="sdk",
                    conversation_id=getattr(agent, "conversation_id", None),
                    total_ms=(time.monotonic() - t2) * 1000.0,
                    status="ok",
                    text_preview=txt2[:200],
                )
            )
        )
    return {"mode": "sdk", "results": results}


def build_dry_run_report(cwd: Path) -> dict[str, Any]:
    """Hermetic validation payload exercised by ``--dry-run`` and unit tests."""
    sample_lines = [
        json.dumps({"event": "init", "conversation_id": "conv-dry-1"}),
        json.dumps({"event": "step_update", "step_update": {"text_delta": "Hello "}}),
        json.dumps({"event": "step_update", "step_update": {"text_delta": "from Bridge."}}),
        json.dumps(
            {
                "event": "result",
                "result": {
                    "status": "SUCCESS",
                    "conversation_id": "conv-dry-1",
                    "denied_actions": [{"action": "tool", "display_name": "invoke_subagent"}],
                    "usage": {"input_tokens": 120, "output_tokens": 14},
                },
            }
        ),
    ]
    state = StreamParseState()
    for idx, line in enumerate(sample_lines):
        parse_ndjson_event(line, state, now_mono=10.0 + idx * 0.25)
    return {
        "mode": "dry_run",
        "settings": build_call_readonly_agy_settings(cwd),
        "schema": HAND_RAISE_SCHEMA,
        "parsed_sample": {
            "conversation_id": state.conversation_id,
            "text": "".join(state.text_parts),
            "status": state.status,
            "denied_actions": state.denied_actions,
            "usage": state.usage,
            "got_result": state.got_result,
        },
        "sdk_allowed_builtin_tools": list(SDK_CALL_ALLOWED_BUILTIN_TOOLS),
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Voice Huddles Spike 0c (Antigravity) benchmark harness")
    parser.add_argument("--dry-run", action="store_true", help="Run hermetic check without invoking agy or SDK")
    parser.add_argument("--mode", choices=("cli", "sdk"), default="cli")
    parser.add_argument("--agy-bin", default="agy")
    parser.add_argument("--cwd", type=Path, default=Path("."))
    parser.add_argument("--model", default=None)
    parser.add_argument("--output", type=Path, default=None)
    args = parser.parse_args(argv)

    if args.dry_run:
        report = build_dry_run_report(args.cwd.resolve())
    elif args.mode == "cli":
        report = run_cli_benchmark(args.agy_bin, args.cwd.resolve(), args.model)
    else:
        report = asyncio.run(_run_sdk_benchmark_async(args.cwd.resolve()))

    encoded = json.dumps(report, indent=2)
    if args.output:
        args.output.write_text(encoded + "\n", encoding="utf-8")
    else:
        print(encoded)
    return 0


if __name__ == "__main__":
    sys.exit(main())
