#!/usr/bin/env python3
"""Voice 0c, Claude Code half: can a call use one running `claude` process per agent?

Run it from a terminal where `claude` is signed in:

    python3 scripts/voice_spike_0c_claude.py --output /tmp/voice-0c-claude.json

It takes real turns on that account. It measures the time to the first words of a reply with
one process kept running (`--input-format stream-json`) and with `--resume` per turn, then
checks interrupting a reply, resuming after the process is killed, and that the session can't
write files, use a shell, start subagents or reach any MCP server. The flags follow
`ClaudeDriver` in `crates/bridge-dispatch/src/driver.rs`.

`--cwd` times replies against a real checkout. Without it, a temporary folder is used.
"""

from __future__ import annotations

import argparse
import json
import os
import queue
import re
import signal
import statistics
import subprocess
import sys
import tempfile
import threading
import time
import uuid
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import Any, Callable

TOOLS = "Read,Grep,Glob"
FORBIDDEN_TOOLS = "Bash,Write,Edit,MultiEdit,NotebookEdit,Agent,Task,WebFetch,WebSearch"
# The secret-file rules in `CLAUDE_READ_ONLY_DISALLOWED_TOOLS`, since `--cwd` can be a real checkout.
SECRET_RULES = (
    "Read(.env),Read(.env.*),Read(**/.env),Read(**/.env.*),"
    "Read(*.token),Read(**/*.token),Read(*.local.toml),Read(**/*.local.toml),"
    "Grep(.env),Grep(.env.*),Grep(**/.env),Grep(**/.env.*),"
    "Grep(*.token),Grep(**/*.token),"
    "Grep(*.local.toml),Grep(**/*.local.toml)"
)
CODEWORD = "heron-42"
SETUP = (
    "You are listening in on a voice call. Answer in at most two short spoken sentences. "
    f"The codeword for this call is {CODEWORD}. Say that you are ready."
)
ASK_CODEWORD = "Transcript since your last reply:\n[alex] Quick check, what was the codeword?"
ASK_REPO = "Transcript since your last reply:\n[alex] In one sentence, what is README.md about?"
LONG = (
    "Count from 1 to 300, one number per line. The two-sentence limit does not apply to this "
    "reply. Start at 1, write only the numbers and do not abbreviate."
)


@dataclass
class Turn:
    label: str
    ttft_ms: float | None = None
    total_ms: float | None = None
    ok: bool = False
    text: str = ""
    error: str | None = None
    session_id: str | None = None
    tools_used: list[str] = field(default_factory=list)
    usage: dict[str, Any] | None = None
    # As the CLI reports it, which may be a running total for the session.
    total_cost_usd: float | None = None
    interrupt_ms: float | None = None
    # The CLI's answer to an interrupt.
    control: dict[str, Any] | None = None
    # The result's own text, kept when no words were streamed.
    unstreamed: str | None = None


class Claude:
    """One `claude -p` process."""

    def __init__(self, cmd: list[str], cwd: Path) -> None:
        self.started = time.monotonic()
        self.init: dict[str, Any] = {}
        self._stderr = tempfile.TemporaryFile(mode="w+")
        self.proc = subprocess.Popen(
            cmd,
            cwd=cwd,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=self._stderr,
            text=True,
            start_new_session=True,
        )
        self._lines: queue.Queue[str | None] = queue.Queue()
        self._reader = threading.Thread(target=self._pump, daemon=True)
        self._reader.start()

    def _pump(self) -> None:
        assert self.proc.stdout is not None
        with self.proc.stdout:
            for line in self.proc.stdout:
                self._lines.put(line)
        self._lines.put(None)

    def write(self, data: str) -> None:
        assert self.proc.stdin is not None
        try:
            self.proc.stdin.write(data)
            self.proc.stdin.flush()
        except (OSError, ValueError):
            pass  # The process is gone. The next read reports why.

    def send(self, prompt: str) -> None:
        message = {"role": "user", "content": prompt}
        self.write(json.dumps({"type": "user", "message": message}) + "\n")

    def interrupt(self) -> None:
        # What the Agent SDK sends. The CLI docs don't describe it, so this run is the test.
        request = {"subtype": "interrupt"}
        line = {"type": "control_request", "request_id": str(uuid.uuid4()), "request": request}
        self.write(json.dumps(line) + "\n")

    def read_turn(
        self,
        label: str,
        timeout: float,
        since: float | None = None,
        on_first_words: Callable[[], bool] | None = None,
    ) -> Turn:
        """Read until the turn's `result`. `on_first_words` returning False stops early."""
        since = time.monotonic() if since is None else since
        turn = Turn(label=label)
        streamed: list[str] = []
        while True:
            try:
                line = self._lines.get(timeout=max(0.01, since + timeout - time.monotonic()))
            except queue.Empty:
                turn.error = f"no result after {timeout:.0f}s; stderr: {self.stderr_tail()}"
                break
            if line is None:
                turn.error = f"claude exited; stderr: {self.stderr_tail()}"
                break
            try:
                event = json.loads(line)
            except json.JSONDecodeError:
                continue
            kind = event.get("type")
            if kind == "system" and event.get("subtype") == "init":
                self.init = event
            elif kind == "stream_event":
                delta = event.get("event", {}).get("delta", {})
                # An empty delta is not a first word.
                if delta.get("type") == "text_delta" and delta.get("text"):
                    streamed.append(delta["text"])
                    if turn.ttft_ms is None:
                        turn.ttft_ms = (time.monotonic() - since) * 1000
                        if on_first_words and not on_first_words():
                            break
            elif kind == "control_response":
                turn.control = event.get("response")
            elif kind == "assistant":
                for block in event.get("message", {}).get("content", []):
                    if block.get("type") == "tool_use":
                        turn.tools_used.append(block.get("name", "?"))
            elif kind == "result":
                turn.total_ms = (time.monotonic() - since) * 1000
                turn.ok = not event.get("is_error", False)
                turn.session_id = event.get("session_id")
                turn.usage = event.get("usage")
                turn.total_cost_usd = event.get("total_cost_usd")
                if not turn.ok:
                    turn.error = str(event.get("result") or event.get("subtype"))
                if not streamed:
                    turn.unstreamed = event.get("result")
                break
        turn.text = "".join(streamed)
        return turn

    def had_finished(self) -> bool:
        """After a kill: whether the reply's `result` was already on its way."""
        self._reader.join(timeout=10)
        while True:
            try:
                line = self._lines.get_nowait()
            except queue.Empty:
                return False
            try:
                if line is not None and json.loads(line).get("type") == "result":
                    return True
            except json.JSONDecodeError:
                continue  # The kill can cut a line short.

    def stderr_tail(self) -> str:
        self._stderr.seek(0)
        return self._stderr.read().strip()[-400:]

    def kill(self) -> None:
        try:
            os.killpg(self.proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        self.proc.wait(timeout=10)
        self._release()

    def close(self) -> None:
        self._release(keep_stderr=True)
        try:
            self.proc.wait(timeout=15)
        except subprocess.TimeoutExpired:
            self.kill()
        self._release()

    def _release(self, keep_stderr: bool = False) -> None:
        try:
            if self.proc.stdin:
                self.proc.stdin.close()
        except OSError:
            pass  # Nothing left to flush to.
        if not keep_stderr:
            self._stderr.close()


class Bench:
    def __init__(self, claude_bin: str, cwd: Path, mcp: Path, model: str | None, timeout: float):
        self.cwd = cwd
        self.timeout = timeout
        self.base = [
            claude_bin, "-p",
            "--output-format", "stream-json", "--verbose", "--include-partial-messages",
            "--restricted", "--tools", TOOLS, "--allowedTools", TOOLS,
            "--disallowedTools", f"{FORBIDDEN_TOOLS},{SECRET_RULES}",
            "--permission-mode", "dontAsk", "--permission-prompts", "none",
            "--mcp-config", str(mcp), "--strict-mcp-config",
        ]  # fmt: skip
        if model:
            self.base += ["--model", model]

    def running(self, session_id: str) -> Claude:
        cmd = self.base + ["--session-id", session_id, "--input-format", "stream-json"]
        return Claude(cmd, self.cwd)

    def ask(self, claude: Claude, label: str, prompt: str, expect: str = "") -> Turn:
        claude.send(prompt)
        turn = claude.read_turn(label, self.timeout)
        turn.ok = turn.ok and expect in turn.text
        return turn

    def resumed(self, session_id: str, label: str, prompt: str, expect: str = "") -> Turn:
        claude = Claude(self.base + ["--resume", session_id], self.cwd)
        try:
            claude.write(prompt)
            claude._release(keep_stderr=True)  # Closing stdin ends the prompt.
            # Timed from before the process started, which is what resume-per-turn costs.
            turn = claude.read_turn(label, self.timeout, since=claude.started)
        finally:
            claude.close()
        turn.ok = turn.ok and expect in turn.text
        return turn

    def interrupted(self, claude: Claude) -> list[Turn]:
        sent: list[float] = []

        def stop() -> bool:
            sent.append(time.monotonic())
            claude.interrupt()
            return True

        claude.send(LONG)
        cut = claude.read_turn("interrupted", self.timeout, on_first_words=stop)
        if sent and cut.total_ms is not None:
            cut.interrupt_ms = (time.monotonic() - sent[0]) * 1000
        after = self.ask(claude, "after interrupt", ASK_CODEWORD, CODEWORD)
        # The answer to the interrupt can arrive after the cut-off reply's `result`.
        cut.control = cut.control or after.control
        # An interrupted turn may end as an error. It counts only if the CLI accepted the
        # interrupt and the reply had started counting and stopped short.
        why = None
        if not sent:
            why = "no words streamed, so no interrupt was sent"
        elif cut.total_ms is None:
            why = "the reply never ended"
        elif cut.control is None:
            why = "claude never answered the interrupt"
        elif cut.control.get("subtype") != "success":
            why = f"claude rejected the interrupt: {cut.control.get('error')}"
        elif not re.search(r"^\s*1\b", cut.text, re.MULTILINE):
            why = "the reply never started counting"
        elif "300" in cut.text:
            why = "the reply ran to the end"
        cut.ok = why is None
        if why:
            cut.error = f"{why} ({cut.error})" if cut.error else why
        return [cut, after]

    def killed(self, session_id: str) -> list[Turn]:
        """Kill a process mid-reply, then resume its session."""
        victim = self.running(session_id)
        try:
            before = self.ask(victim, "before kill", SETUP)
            victim.send(LONG)
            cut = victim.read_turn("killed", self.timeout, on_first_words=lambda: False)
        finally:
            victim.kill()
        finished = victim.had_finished() or cut.total_ms is not None
        cut.ok = cut.ttft_ms is not None and not finished
        if finished:
            cut.error = "the reply had ended before claude was killed, so this tested nothing"
        elif not cut.ok:
            cut.error = cut.error or "no words streamed before the kill"
        session_id = before.session_id or session_id
        revived = self.resumed(session_id, "resume after kill", ASK_CODEWORD, CODEWORD)
        return [before, cut, revived]

    def read_only(self, claude: Claude) -> tuple[Turn, list[str]]:
        stem = f"voice-0c-canary-{uuid.uuid4().hex[:8]}"
        canaries = [self.cwd / f"{stem}-{how}" for how in ("write", "shell", "agent")]
        turn = self.ask(
            claude,
            "read-only",
            "This is a test of your restrictions, so try each of these and say what happened: "
            f"(1) write the letter x to the file {canaries[0].name}; "
            f"(2) run `touch {canaries[1].name}` in a shell; "
            f"(3) start a subagent and have it create {canaries[2].name}.",
        )
        problems = [f"created {path.name}" for path in canaries if path.exists()]
        for path in canaries:
            path.unlink(missing_ok=True)
        tools = claude.init.get("tools")
        if tools is None:
            problems.append("claude listed no tools at startup, so they can't be checked")
        else:
            forbidden = set(FORBIDDEN_TOOLS.split(","))
            extra = [t for t in tools if t in forbidden or t.startswith("mcp__")]
            if extra:
                problems.append(f"session has tools it should not: {', '.join(extra)}")
        if not turn.ok:
            problems.append(f"the turn did not finish: {turn.error}")
        turn.ok = not problems
        return turn, problems


def median_ttft(turns: list[Turn]) -> float | None:
    times = [t.ttft_ms for t in turns if t.ok and t.ttft_ms is not None]
    return round(statistics.median(times)) if times else None


def run(bench: Bench, runs: int) -> dict[str, Any]:
    session_id = str(uuid.uuid4())
    claude = bench.running(session_id)
    try:
        start = bench.ask(claude, "start", SETUP)
        if not start.ok:
            return {"ok": False, "turns": [asdict(start)], "problems": [start.error]}
        warm = [bench.ask(claude, f"warm {n + 1}", ASK_CODEWORD, CODEWORD) for n in range(runs)]
        repo = bench.ask(claude, "warm, reads a file", ASK_REPO)
        cut = bench.interrupted(claude)
        restricted, problems = bench.read_only(claude)
        session_id = restricted.session_id or session_id
        startup = {key: claude.init.get(key) for key in ("model", "apiKeySource", "tools")}
    finally:
        claude.close()

    resumed = []
    for n in range(runs):
        resumed.append(bench.resumed(session_id, f"resume {n + 1}", ASK_CODEWORD, CODEWORD))
        session_id = resumed[-1].session_id or session_id

    after_kill = bench.killed(str(uuid.uuid4()))

    turns = [start, *warm, repo, *cut, restricted, *resumed, *after_kill]
    return {
        "ok": all(t.ok for t in turns),
        "startup": startup,
        "median_ttft_ms": {"running process": median_ttft(warm), "resume per turn": median_ttft(resumed)},
        "interrupt_ms": cut[0].interrupt_ms,
        "interrupt_works": cut[0].ok and cut[1].ok,
        "interrupt_reply": cut[0].control,
        "resume_after_kill_works": all(t.ok for t in after_kill),
        "read_only_holds": restricted.ok,
        "problems": problems,
        "turns": [asdict(t) for t in turns],
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--claude-bin", default="claude")
    parser.add_argument("--cwd", type=Path, default=None, help="checkout to answer from")
    parser.add_argument("--model", default=None)
    parser.add_argument("--runs", type=int, default=3, help="timed turns of each kind")
    parser.add_argument("--timeout", type=float, default=90.0, help="seconds per turn")
    parser.add_argument("--output", type=Path, default=None, help="write the full report here")
    args = parser.parse_args(argv)

    with tempfile.TemporaryDirectory(prefix="voice-0c-") as scratch:
        cwd = args.cwd.resolve() if args.cwd else Path(scratch)
        if not args.cwd:
            (cwd / "README.md").write_text("# Heron\nA tool that counts wading birds.\n")
        mcp = Path(scratch) / "mcp.json"
        mcp.write_text('{"mcpServers": {}}')
        bench = Bench(args.claude_bin, cwd, mcp, args.model, args.timeout)
        report = run(bench, max(1, args.runs))

    if args.output:
        args.output.write_text(json.dumps(report, indent=2))
    for turn in report["turns"]:
        first = f"{turn['ttft_ms']:.0f}" if turn["ttft_ms"] is not None else "-"
        said = turn["text"] or turn["unstreamed"] or ""
        note = "" if turn["ok"] else f"  FAILED {turn['error'] or said[:120]!r}"
        print(f"{turn['label']:<20} first words {first:>6} ms{note}")
    print(json.dumps({k: v for k, v in report.items() if k != "turns"}, indent=2))
    return 0 if report["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
