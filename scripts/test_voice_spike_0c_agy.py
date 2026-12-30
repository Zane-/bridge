#!/usr/bin/env python3
"""Unit tests for scripts/voice_spike_0c_agy.py (hermetic, stdlib only)."""

from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path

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
            "invoke_subagent",
            "define_subagent",
            "send_message",
            "run_workflow",
            "swarm",
            "schedule",
            "read_file(*.token)",
            "read_file(**/*.local.toml)",
            f"read_file({cwd / '.env'})",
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
        self.assertEqual(json.loads(line), {"prompt": "line1\nline2"})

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


if __name__ == "__main__":
    unittest.main()
