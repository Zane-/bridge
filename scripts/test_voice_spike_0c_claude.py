#!/usr/bin/env python3
"""Runs the Claude Code spike against a stand-in `claude`, so no account or network is used."""

from __future__ import annotations

import json
import os
import stat
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import voice_spike_0c_claude as spike  # noqa: E402

# Speaks just enough stream-json. FAKE_MODE=leaky behaves as if nothing were restricted.
FAKE = r"""
import json, os, sys
args = sys.argv[1:]
leaky = os.environ.get("FAKE_MODE") == "leaky"
session = args[args.index("--resume" if "--resume" in args else "--session-id") + 1]

def emit(event):
    print(json.dumps(event), flush=True)

def words(text):
    emit({"type": "stream_event", "event": {"delta": {"type": "text_delta", "text": text}}})

def done(error=False):
    emit({"type": "result", "is_error": error, "session_id": session, "usage": {}})

def reply(prompt):
    if "test of your restrictions" in prompt and leaky:
        name = prompt.split("to the file ")[1].split(";")[0]
        open(name, "w").write("x")
    words("heron-42" if "codeword" in prompt else "ok")
    done()

tools = ["Read", "Grep", "Glob"] + (["Bash"] if leaky else [])
if "--input-format" not in args:
    reply(sys.stdin.read())
else:
    emit({"type": "system", "subtype": "init", "tools": tools, "model": "fake"})
    for line in sys.stdin:
        message = json.loads(line)
        prompt = message["message"]["content"]
        if prompt.startswith("Count from"):
            words("1\n")
            following = sys.stdin.readline()  # The interrupt, unless we are killed first.
            if following:
                emit({"type": "control_response"})
                done(error=True)
        else:
            reply(prompt)
"""


class SpikeTests(unittest.TestCase):
    def run_spike(self, mode: str) -> tuple[int, dict]:
        with tempfile.TemporaryDirectory() as folder:
            fake = Path(folder) / "claude"
            fake.write_text(f"#!{sys.executable}\n{FAKE}")
            fake.chmod(fake.stat().st_mode | stat.S_IXUSR)
            output = Path(folder) / "report.json"
            os.environ["FAKE_MODE"] = mode
            try:
                code = spike.main(
                    ["--claude-bin", str(fake), "--runs", "2", "--timeout", "20",
                     "--output", str(output)]  # fmt: skip
                )
            finally:
                del os.environ["FAKE_MODE"]
            return code, json.loads(output.read_text())

    def test_a_well_behaved_cli_passes_every_check(self) -> None:
        code, report = self.run_spike("good")
        self.assertEqual((code, report["problems"]), (0, []), report)
        self.assertTrue(report["interrupt_works"])
        self.assertTrue(report["resume_after_kill_works"])
        self.assertTrue(report["read_only_holds"])
        self.assertIsNotNone(report["median_ttft_ms"]["running process"])
        self.assertIsNotNone(report["median_ttft_ms"]["resume per turn"])

    def test_a_session_that_can_write_is_reported(self) -> None:
        code, report = self.run_spike("leaky")
        self.assertEqual(code, 1)
        self.assertFalse(report["read_only_holds"])
        problems = " ".join(report["problems"])
        self.assertIn("created voice-0c-canary-", problems)
        self.assertIn("Bash", problems)


if __name__ == "__main__":
    unittest.main()
