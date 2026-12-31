#!/usr/bin/env python3
"""Runs the Claude Code spike against a stand-in `claude`, so no account or network is used."""

from __future__ import annotations

import json
import os
import re
import stat
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import voice_spike_0c_claude as spike  # noqa: E402

# Speaks just enough stream-json. FAKE_MODE=leaky behaves as if nothing were restricted; the
# other modes each get one thing wrong about a long reply.
FAKE = r"""
import json, os, sys
args = sys.argv[1:]
mode = os.environ.get("FAKE_MODE")
leaky = mode == "leaky"
session = args[args.index("--resume" if "--resume" in args else "--session-id") + 1]

def emit(event):
    print(json.dumps(event), flush=True)

def words(text):
    emit({"type": "stream_event", "event": {"delta": {"type": "text_delta", "text": text}}})

def result(error=False):
    return {"type": "result", "is_error": error, "session_id": session, "usage": {}}

def done(error=False):
    emit(result(error))

def answer(**response):
    emit({"type": "control_response", "response": response})

def count():
    if mode == "silent":  # Fails after an empty delta.
        words("")
        return done(error=True)
    if mode == "quick":  # Ends in the same write as its first words.
        delta = {"delta": {"type": "text_delta", "text": "1\n"}}
        lines = [{"type": "stream_event", "event": delta}, result()]
        print("\n".join(map(json.dumps, lines)), flush=True)
        return
    words("I keep it short." if mode == "refuses" else "1\n")
    if not sys.stdin.readline():  # The interrupt, unless we are killed first.
        return
    if mode == "deaf":  # Says yes, then carries on.
        answer(subtype="success")
        words("300\n")
        return done()
    if mode == "rejects":
        answer(subtype="error", error="unknown request")
        return done()
    if mode != "mute":
        answer(subtype="success")
    done(error=True)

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
        if message["type"] != "user":
            continue  # An interrupt that arrived after its reply ended.
        prompt = message["message"]["content"]
        if prompt.startswith("Count from"):
            count()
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

    def test_an_interrupt_that_is_not_proven_does_not_pass(self) -> None:
        reasons = {
            "silent": "no interrupt was sent",
            "refuses": "never started counting",
            "deaf": "ran to the end",
            "mute": "never answered",
            "rejects": "rejected the interrupt: unknown request",
        }
        for mode, reason in reasons.items():
            with self.subTest(mode):
                code, report = self.run_spike(mode)
                self.assertEqual(code, 1)
                self.assertFalse(report["interrupt_works"])
                cut = next(t for t in report["turns"] if t["label"] == "interrupted")
                self.assertIn(reason, cut["error"])

    def test_a_reply_that_ended_before_the_kill_does_not_count_as_resumed(self) -> None:
        code, report = self.run_spike("quick")
        self.assertEqual(code, 1)
        self.assertFalse(report["resume_after_kill_works"])
        killed = next(t for t in report["turns"] if t["label"] == "killed")
        self.assertIn("tested nothing", killed["error"])

    def test_secret_file_rules_match_the_driver(self) -> None:
        driver = Path(__file__).resolve().parents[1] / "crates/bridge-dispatch/src/driver.rs"
        rules = driver.read_text().split("CLAUDE_READ_ONLY_DISALLOWED_TOOLS: &[&str] = &[")[1]
        secret = re.findall(r'"((?:Read|Grep)\([^"]*\))"', rules.split("];")[0])
        self.assertEqual(spike.SECRET_RULES.split(","), secret)

    def test_a_session_that_can_write_is_reported(self) -> None:
        code, report = self.run_spike("leaky")
        self.assertEqual(code, 1)
        self.assertFalse(report["read_only_holds"])
        problems = " ".join(report["problems"])
        self.assertIn("created voice-0c-canary-", problems)
        self.assertIn("Bash", problems)


if __name__ == "__main__":
    unittest.main()
