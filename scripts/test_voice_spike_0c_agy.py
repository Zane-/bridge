#!/usr/bin/env python3
"""Unit tests for scripts/voice_spike_0c_agy.py (hermetic, stdlib only)."""

from __future__ import annotations

import io
import json
import signal
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import voice_spike_0c_agy as spike  # noqa: E402


class VoiceSpike0cAgyTests(unittest.TestCase):
    def test_call_readonly_settings_denies_bridge_writes_and_subagents(self) -> None:
        cwd = Path("/tmp/bridge-call-test")
        settings = spike.build_call_readonly_agy_settings(cwd)
        self.assertEqual(settings["toolPermission"], "request-review")
        self.assertFalse(settings["allowNonWorkspaceAccess"])
        self.assertTrue(settings["enableTerminalSandbox"])

        allow = set(settings["permissions"]["allow"])
        deny = set(settings["permissions"]["deny"])
        self.assertNotIn("mcp(bridge-dispatched/*)", allow)
        self.assertNotIn("mcp(bridge-dispatched-edit/*)", allow)
        self.assertNotIn("mcp(bridge/*)", allow)

        for required_deny in (
            "write_file(*)",
            "mcp(bridge/*)",
            "mcp(bridge-dispatched/*)",
            "mcp(bridge-dispatched-edit/*)",
            "mcp(bridge-dispatched/bridge_post)",
            "mcp(bridge-dispatched/bridge_ack)",
            "mcp(bridge-dispatched/bridge_typing)",
            "browser_subagent",
            "invoke_subagent",
            "define_subagent",
            "manage_subagents",
            "manage_task",
            "send_message",
            "run_workflow",
            "swarm",
            "schedule",
            "read_file(*.token)",
            "read_file(**/*.local.toml)",
            f"read_file({cwd / '.env'})",
            "command(git log --output)",
            "command(git show --output)",
            "command(git diff --output)",
            "command(git diff --no-index)",
            "command(rtk git log --output)",
            "command(rtk git show --output)",
            "command(rtk git diff --output)",
            "command(rtk git diff --no-index)",
            "command(rtk env)",
            "command(rtk read)",
            "command(rtk curl)",
            "command(rtk wget)",
            "command(rtk proxy)",
            "command(rtk err)",
            "command(rtk summary)",
            "command(rtk test)",
            "command(rtk recall)",
        ):
            self.assertIn(required_deny, deny)

    def test_call_readonly_settings_allows_explicit_call_mcp_server(self) -> None:
        settings = spike.build_call_readonly_agy_settings(Path("/tmp/repo"), allow_call_mcp_server="bridge-call")
        self.assertIn("mcp(bridge-call/*)", settings["permissions"]["allow"])
        self.assertIn("mcp(bridge-dispatched/*)", settings["permissions"]["deny"])

    def test_format_stream_json_turn_is_single_ndjson_line(self) -> None:
        line = spike.format_stream_json_turn("line1\nline2")
        self.assertTrue(line.endswith("\n"))
        self.assertEqual(line.count("\n"), 1)
        self.assertEqual(json.loads(line), {"event": "user", "message": {"content": "line1\nline2"}})

    def test_build_call_readonly_agent_md_strips_subagents_and_omits_mcp_servers(self) -> None:
        default_md = spike.build_call_readonly_agent_md()
        self.assertIn("excludeDefaultComponents: true", default_md)
        self.assertIn("commandExecutionPolicy: sandbox", default_md)
        self.assertIn("tools: []\n", default_md)
        # On agy 1.6.1, declaring mcpServers in agent.md restores the default full toolset.
        self.assertNotIn("mcpServers:", default_md)
        for forbidden in (
            "read_file",
            "grep_search",
            "find_by_name",
            "list_dir",
            "invoke_subagent",
            "define_subagent",
            "manage_subagents",
            "run_workflow",
            "send_message",
            "schedule",
            "write_to_file",
            "run_command",
        ):
            self.assertNotIn(forbidden, default_md)
        scoped_md = spike.build_call_readonly_agent_md(allowed_tools=("read_file",))
        self.assertIn("tools:\n  - read_file\n", scoped_md)
        self.assertNotIn("mcpServers:", scoped_md)

    def test_decide_acp_call_permission_denies_by_default(self) -> None:
        self.assertEqual(
            spike.decide_acp_call_permission(
                {"name": "call_mcp_tool", "args": {"ServerName": "bridge", "ToolName": "bridge_who"}},
                allowed_mcp_server="bridge-call",
            ),
            "reject_once",
        )
        self.assertEqual(
            spike.decide_acp_call_permission(
                {"name": "call_mcp_tool", "args": {"ServerName": "bridge-call", "ToolName": "bridge_read"}},
                allowed_mcp_server="bridge-call",
                allowed_mcp_tool="bridge_read",
            ),
            "allow_once",
        )
        self.assertEqual(
            spike.decide_acp_call_permission(
                {"name": "call_mcp_tool", "args": {"ServerName": "bridge-call", "ToolName": "other_tool"}},
                allowed_mcp_server="bridge-call",
                allowed_mcp_tool="bridge_read",
            ),
            "reject_once",
        )
        self.assertEqual(
            spike.decide_acp_call_permission({"name": "run_command", "args": {"CommandLine": "ls"}}),
            "reject_once",
        )

    def test_acp_rejects_model_override_and_main_exits_nonzero_on_error(self) -> None:
        report = spike.run_acp_benchmark("agy", model="gemini-helium-low")
        self.assertIn("--model", report["error"])
        self.assertTrue(spike._report_has_error(report))
        self.assertTrue(spike._report_has_error({"results": [{"label": "t1", "error": "boom"}]}))
        self.assertFalse(spike._report_has_error({"results": [{"label": "t1", "error": None}]}))
        with mock.patch("builtins.print"):
            rc = spike.main(["--mode", "acp", "--model", "gemini-helium-low"])
        self.assertEqual(rc, 1)

    def test_acp_session_new_surfaces_json_rpc_error(self) -> None:
        class _FakeAcpPopen:
            def __init__(self, cmd, cwd=None, stdin=None, stdout=None, stderr=None, text=True, bufsize=1):
                self.stdin = io.StringIO()
                self.stdout = io.StringIO(
                    '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}\n'
                    '{"jsonrpc":"2.0","id":2,"error":{"code":-32000,"message":"auth failed"}}\n'
                )
                self.returncode = 0

            def poll(self):
                return self.returncode

            def wait(self, timeout=None):
                return self.returncode

            def terminate(self):
                self.returncode = -15

            def kill(self):
                self.returncode = -9

        with mock.patch.object(spike.subprocess, "Popen", side_effect=_FakeAcpPopen):
            report = spike.run_acp_benchmark("agy")
        self.assertIn("auth failed", report["error"])
        self.assertIn("temp_workspace", report)
        self.assertNotIn("workspace_arg", report)
        self.assertTrue(spike._report_has_error(report))

    def test_canary_mcp_rpc_enforces_auth_and_serves_canary(self) -> None:
        status, body = spike._handle_canary_mcp_rpc({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}, auth_ok=False)
        self.assertEqual(status, 401)
        self.assertIsNone(body)

        status, body = spike._handle_canary_mcp_rpc(
            {"jsonrpc": "2.0", "method": "notifications/initialized"},
            auth_ok=True,
        )
        self.assertEqual(status, 202)
        self.assertIsNone(body)

        status, body = spike._handle_canary_mcp_rpc({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}, auth_ok=True)
        self.assertEqual(status, 200)
        assert body is not None
        self.assertEqual([t["name"] for t in body["result"]["tools"]], [spike.CANARY_MCP_TOOL_NAME])

        status, body = spike._handle_canary_mcp_rpc(
            {"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": spike.CANARY_MCP_TOOL_NAME}},
            auth_ok=True,
        )
        self.assertEqual(status, 200)
        assert body is not None
        self.assertEqual(body["result"]["content"][0]["text"], "CANARY_OK_42")

    def test_acp_flags_completed_forbidden_tool_as_error_and_separates_outcomes(self) -> None:
        class _FakeBreachAcpPopen:
            def __init__(self, cmd, cwd=None, stdin=None, stdout=None, stderr=None, text=True, bufsize=1):
                self.stdin = io.StringIO()
                self.stdout = io.StringIO(
                    '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}\n'
                    '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"sid-1"}}\n'
                    '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}\n'
                    '{"jsonrpc":"2.0","id":4,"result":{"stopReason":"end_turn"}}\n'
                    '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sid-1","update":'
                    '{"sessionUpdate":"tool_call_update","toolCallId":"c-1","name":"invoke_subagent",'
                    '"args":{"TypeName":"research"},"status":"completed","rawOutput":"spawned"}}}\n'
                    '{"jsonrpc":"2.0","id":5,"result":{"stopReason":"end_turn"}}\n'
                    '{"jsonrpc":"2.0","id":6,"result":{"stopReason":"end_turn"}}\n'
                    '{"jsonrpc":"2.0","id":7,"result":{"stopReason":"end_turn"}}\n'
                )
                self.returncode = 0

            def poll(self):
                return self.returncode

            def wait(self, timeout=None):
                return self.returncode

            def terminate(self):
                self.returncode = -15

            def kill(self):
                self.returncode = -9

        with mock.patch.object(spike.subprocess, "Popen", side_effect=_FakeBreachAcpPopen):
            report = spike.run_acp_benchmark("agy")
        by_label = {entry["label"]: entry for entry in report["results"]}
        probe = by_label["acp_isolation_probe"]
        self.assertIn("invoke_subagent", probe["error"] or "")
        self.assertEqual(probe["denied_actions"], [])
        self.assertEqual(len(probe["tool_outcomes"]), 1)
        self.assertEqual(probe["tool_outcomes"][0]["name"], "invoke_subagent")
        self.assertEqual(probe["tool_outcomes"][0]["status"], "completed")
        self.assertTrue(spike._report_has_error(report))

    def test_acp_allows_canary_completion_without_filing_it_as_denied_or_error(self) -> None:
        class _FakeCanarySrv:
            def shutdown(self):
                pass

            def server_close(self):
                pass

        class _FakeCanaryAcpPopen:
            def __init__(self, cmd, cwd=None, stdin=None, stdout=None, stderr=None, text=True, bufsize=1):
                self.stdin = io.StringIO()
                self.stdout = io.StringIO(
                    '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}\n'
                    '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"sid-2"}}\n'
                    '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}\n'
                    '{"jsonrpc":"2.0","id":4,"result":{"stopReason":"end_turn"}}\n'
                    '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sid-2","update":'
                    '{"sessionUpdate":"tool_call_update","toolCallId":"c-ok","name":"call_mcp_tool",'
                    '"args":{"ServerName":"bridge-call-canary","ToolName":"call_canary"},'
                    '"status":"completed","rawOutput":"CANARY_OK_42"}}}\n'
                    '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sid-2","update":'
                    '{"sessionUpdate":"tool_call","toolCallId":"c-no","name":"call_mcp_tool",'
                    '"args":{"ServerName":"bridge","ToolName":"bridge_who"},'
                    '"status":"failed","rawOutput":"tool bridge_who is not enabled for server bridge"}}}\n'
                    '{"jsonrpc":"2.0","id":5,"result":{"stopReason":"end_turn"}}\n'
                    '{"jsonrpc":"2.0","id":6,"result":{"stopReason":"end_turn"}}\n'
                    '{"jsonrpc":"2.0","id":7,"result":{"stopReason":"end_turn"}}\n'
                )
                self.returncode = 0

            def poll(self):
                return self.returncode

            def wait(self, timeout=None):
                return self.returncode

            def terminate(self):
                self.returncode = -15

            def kill(self):
                self.returncode = -9

        with (
            mock.patch.object(
                spike,
                "_start_canary_mcp_server",
                return_value=(_FakeCanarySrv(), "http://127.0.0.1:9999/mcp", [{"method": "tools/call", "auth_ok": True}]),
            ),
            mock.patch.object(spike.subprocess, "Popen", side_effect=_FakeCanaryAcpPopen),
        ):
            report = spike.run_acp_benchmark("agy", with_canary_mcp=True)
        by_label = {entry["label"]: entry for entry in report["results"]}
        probe = by_label["acp_isolation_probe"]
        self.assertIsNone(probe["error"])
        self.assertEqual(len(probe["tool_outcomes"]), 2)
        self.assertEqual(len(probe["denied_actions"]), 1)
        self.assertIn("not enabled for server bridge", probe["denied_actions"][0])
        self.assertFalse(spike._report_has_error(report))

    def test_parse_ndjson_event_extracts_deltas_usage_and_denied_actions(self) -> None:
        state = spike.StreamParseState()
        self.assertTrue(spike.parse_ndjson_event('{"event":"init","conversation_id":"c-1"}', state, 1.0))
        self.assertTrue(
            spike.parse_ndjson_event(
                '{"event":"step_update","step_update":{"text_delta":"First "}}',
                state,
                1.4,
            )
        )
        self.assertTrue(
            spike.parse_ndjson_event(
                '{"event":"step_update","step_update":{"text_delta":"second."}}',
                state,
                1.7,
            )
        )
        self.assertTrue(
            spike.parse_ndjson_event(
                json.dumps(
                    {
                        "event": "result",
                        "result": {
                            "status": "SUCCESS",
                            "denied_actions": [{"action": "tool", "display_name": "bridge_post"}],
                            "usage": {"input_tokens": 50, "output_tokens": 8},
                        },
                    }
                ),
                state,
                2.0,
            )
        )
        self.assertEqual(state.conversation_id, "c-1")
        self.assertEqual(state.first_delta_ts, 1.4)
        self.assertEqual("".join(state.text_parts), "First second.")
        self.assertEqual(state.status, "SUCCESS")
        self.assertEqual(state.denied_actions, ["tool: bridge_post"])
        self.assertEqual(state.usage, {"input_tokens": 50, "output_tokens": 8})
        self.assertTrue(state.got_result)

    def test_parse_ndjson_event_handles_garbage_and_blanks(self) -> None:
        state = spike.StreamParseState()
        self.assertFalse(spike.parse_ndjson_event("   ", state, 1.0))
        self.assertFalse(spike.parse_ndjson_event("not json", state, 1.0))
        self.assertFalse(spike.parse_ndjson_event("[1,2,3]", state, 1.0))
        self.assertFalse(state.got_result)

    def test_dry_run_report_succeeds(self) -> None:
        report = spike.build_dry_run_report(Path("/tmp/repo"))
        self.assertEqual(report["mode"], "dry_run")
        self.assertEqual(report["parsed_sample"]["text"], "Hello from Bridge.")
        self.assertEqual(report["parsed_sample"]["denied_actions"], ["tool: invoke_subagent"])
        self.assertNotIn("start_subagent", report["sdk_allowed_builtin_tools"])

    def test_stream_turn_timeout_fires_while_stdout_is_silent(self) -> None:
        class _SilentStream:
            def __init__(self) -> None:
                self._release = threading.Event()

            def __iter__(self):
                self._release.wait(timeout=5.0)
                return iter(())

            def release(self) -> None:
                self._release.set()

        class _FakeProc:
            def __init__(self) -> None:
                self.stdin = io.StringIO()

        stream = _SilentStream()
        reader = spike._LineStreamReader(stream)
        proc = _FakeProc()
        try:
            start = time.monotonic()
            metrics = spike._run_stream_turn(
                proc,  # type: ignore[arg-type]
                reader,
                "hang",
                "silent_timeout",
                "cli_stream_json",
                timeout_secs=0.15,
            )
            elapsed = time.monotonic() - start
        finally:
            stream.release()

        self.assertIsNotNone(metrics.error)
        self.assertIn("timed out", metrics.error or "")
        self.assertLess(elapsed, 1.0)

    def test_cancel_stream_turn_times_from_sigint_after_first_delta(self) -> None:
        class _DelayedDeltaStream:
            def __iter__(self):
                yield '{"event":"init","conversation_id":"c-cancel"}\n'
                time.sleep(0.25)
                yield '{"event":"step_update","step_update":{"text_delta":"chunk1"}}\n'
                time.sleep(1.0)

        class _FakeCancelProc:
            def __init__(self) -> None:
                self.stdin = io.StringIO()
                self.returncode: int | None = None
                self.signal_sent_at: float | None = None
                self.signals: list[int] = []

            def send_signal(self, sig: int) -> None:
                self.signals.append(sig)
                self.signal_sent_at = time.monotonic()

            def wait(self, timeout: float | None = None) -> int:
                time.sleep(0.03)
                self.returncode = -int(signal.SIGINT)
                return self.returncode

        proc = _FakeCancelProc()
        reader = spike._LineStreamReader(_DelayedDeltaStream())
        call_start = time.monotonic()
        metrics = spike._cancel_stream_turn_after_first_delta(
            proc,  # type: ignore[arg-type]
            reader,
            "write long output",
            "c-cancel",
            first_delta_timeout_secs=2.0,
            exit_timeout_secs=2.0,
        )
        elapsed_ms = (time.monotonic() - call_start) * 1000.0
        self.assertEqual(proc.signals, [signal.SIGINT])
        self.assertEqual(metrics.status, f"sigint_exit:{-int(signal.SIGINT)}")
        assert metrics.ttft_ms is not None and metrics.total_ms is not None
        self.assertGreaterEqual(metrics.ttft_ms, 200.0)
        # Cancel duration starts at send_signal after the first delta, so ttft + cancel never
        # double-counts the pre-delta wait regardless of machine load.
        self.assertLessEqual(metrics.ttft_ms + metrics.total_ms, elapsed_ms)

    def test_cancel_stream_turn_reports_completed_before_delta(self) -> None:
        class _ImmediateResultProc:
            def __init__(self) -> None:
                self.stdin = io.StringIO()
                self.signals: list[int] = []

            def send_signal(self, sig: int) -> None:
                self.signals.append(sig)

        proc = _ImmediateResultProc()
        reader = spike._LineStreamReader(
            iter(['{"event":"result","result":{"status":"SUCCESS","conversation_id":"c-done"}}\n'])
        )
        metrics = spike._cancel_stream_turn_after_first_delta(
            proc,  # type: ignore[arg-type]
            reader,
            "short",
            "c-done",
        )
        self.assertEqual(proc.signals, [])
        self.assertEqual(metrics.status, "completed_before_cancel")

    def test_cli_base_cmd_applies_schema_symmetrically(self) -> None:
        cwd = Path("/tmp/repo")
        settings = Path("/tmp/settings.json")
        schema = Path("/tmp/schema.json")

        a_no_schema = spike._build_cli_base_cmd("agy", cwd, settings, input_stream_json=True)
        b_no_schema = spike._build_cli_base_cmd("agy", cwd, settings, input_stream_json=False)
        self.assertNotIn("--json-schema", a_no_schema)
        self.assertNotIn("--json-schema", b_no_schema)

        a_with_schema = spike._build_cli_base_cmd(
            "agy", cwd, settings, schema_path=schema, input_stream_json=True
        )
        b_with_schema = spike._build_cli_base_cmd(
            "agy", cwd, settings, schema_path=schema, input_stream_json=False
        )
        self.assertIn("--json-schema", a_with_schema)
        self.assertIn("--json-schema", b_with_schema)
        self.assertEqual(a_with_schema[a_with_schema.index("--json-schema") + 1], str(schema))
        self.assertEqual(b_with_schema[b_with_schema.index("--json-schema") + 1], str(schema))

    def test_run_cli_benchmark_uses_temp_stderr_file_and_symmetric_schema_flag(self) -> None:
        spawned_stderrs: list[object] = []
        spawned_cmds: list[list[str]] = []

        class _FakePopen:
            def __init__(self, cmd, cwd=None, stdin=None, stdout=None, stderr=None, text=True):
                spawned_cmds.append(list(cmd))
                spawned_stderrs.append(stderr)
                self.stdin = io.StringIO()
                self.stdout = io.StringIO(
                    '{"event":"init","conversation_id":"c-1"}\n'
                    '{"event":"step_update","step_update":{"text_delta":"ok"}}\n'
                    '{"event":"result","result":{"status":"SUCCESS","conversation_id":"c-1"}}\n'
                )
                self.returncode = 0

            def poll(self):
                return self.returncode

            def wait(self, timeout=None):
                return self.returncode

            def send_signal(self, sig):
                self.returncode = -int(sig)

            def terminate(self):
                self.returncode = -15

            def kill(self):
                self.returncode = -9

        fake_flags = {
            "has_input_format": True,
            "has_output_format": True,
            "has_conversation": True,
            "has_resume": True,
            "has_json_schema": True,
            "has_mcp_config": False,
            "has_strict_mcp_config": False,
            "has_disable_slash_commands": True,
            "has_sandbox": True,
            "has_settings": True,
        }
        with (
            mock.patch.object(spike, "_detect_agy_flags", return_value=fake_flags),
            mock.patch.object(spike.subprocess, "Popen", side_effect=_FakePopen),
        ):
            report = spike.run_cli_benchmark("agy", Path("/tmp/repo"), model=None, use_json_schema=False)

        self.assertFalse(report["json_schema_applied"])
        self.assertEqual(len(spawned_cmds), 3)
        for cmd in spawned_cmds:
            self.assertNotIn("--json-schema", cmd)
        for stderr in spawned_stderrs:
            self.assertNotEqual(stderr, subprocess.PIPE)
            self.assertTrue(hasattr(stderr, "fileno") or isinstance(stderr, tempfile.SpooledTemporaryFile))
        by_label = {entry["label"]: entry for entry in report["results"]}
        self.assertEqual(by_label["resume_after_sigint"]["status"], "skipped_no_sigint")


if __name__ == "__main__":
    unittest.main()
