"""Zero-dependency ANSI & interactive raw-TTY UI helpers for Bridge setup."""

from __future__ import annotations

import getpass
import os
import subprocess
import sys
import threading
import time
from dataclasses import dataclass
from typing import Callable, Sequence

try:
    import termios
    import tty
except ImportError:  # pragma: no cover - non-POSIX fallback
    termios = None  # type: ignore[assignment]
    tty = None  # type: ignore[assignment]


class Ansi:
    """ANSI escape helpers respecting NO_COLOR and non-TTY streams."""

    def __init__(self, enabled: bool | None = None) -> None:
        if enabled is None:
            enabled = (
                sys.stdout.isatty()
                and os.environ.get("NO_COLOR", "") == ""
                and os.environ.get("TERM", "") != "dumb"
            )
        self.enabled = enabled

    def wrap(self, code: str, text: str) -> str:
        if not self.enabled:
            return text
        return f"\033[{code}m{text}\033[0m"

    def bold(self, text: str) -> str:
        return self.wrap("1", text)

    def dim(self, text: str) -> str:
        return self.wrap("2", text)

    def cyan(self, text: str) -> str:
        return self.wrap("36", text)

    def bright_cyan(self, text: str) -> str:
        return self.wrap("1;36", text)

    def green(self, text: str) -> str:
        return self.wrap("32", text)

    def bright_green(self, text: str) -> str:
        return self.wrap("1;32", text)

    def yellow(self, text: str) -> str:
        return self.wrap("33", text)

    def red(self, text: str) -> str:
        return self.wrap("1;31", text)

    def blue(self, text: str) -> str:
        return self.wrap("34", text)


@dataclass(frozen=True)
class Choice:
    """One selectable option in a TTY menu."""

    value: str
    label: str
    hint: str = ""
    checked: bool = False


class TtyUi:
    """Interactive terminal prompt engine with clean raw-key and fallback modes."""

    def __init__(self, non_interactive: bool = False) -> None:
        self.non_interactive = non_interactive
        self.ansi = Ansi()
        self.raw_tty = (
            not non_interactive
            and sys.stdin.isatty()
            and sys.stdout.isatty()
            and termios is not None
            and tty is not None
        )

    def banner(self, title: str, subtitle: str) -> None:
        a = self.ansi
        width = 62
        top = "╭" + "─" * width + "╮"
        bot = "╰" + "─" * width + "╯"
        print()
        print(a.cyan(top))
        print(a.cyan("│") + f"  {a.bright_cyan(title)}".ljust(width + (len(a.bright_cyan(title)) - len(title))) + a.cyan("│"))
        print(a.cyan("│") + f"  {a.dim(subtitle)}".ljust(width + (len(a.dim(subtitle)) - len(subtitle))) + a.cyan("│"))
        print(a.cyan(bot))
        print()

    def step(self, num: int, total: int, title: str, detail: str = "") -> None:
        a = self.ansi
        tag = a.bright_cyan(f"[{num}/{total}]")
        print()
        print(f"{tag} {a.bold(title)}")
        if detail:
            print(f"      {a.dim(detail)}")
        print(a.dim("─" * 64))

    def info(self, msg: str) -> None:
        print(f"  {self.ansi.cyan('▸')} {msg}")

    def ok(self, msg: str) -> None:
        print(f"  {self.ansi.bright_green('✓')} {msg}")

    def warn(self, msg: str) -> None:
        print(f"  {self.ansi.yellow('!')} {msg}")

    def fail(self, msg: str) -> None:
        print(f"  {self.ansi.red('✗')} {msg}", file=sys.stderr)

    def note(self, msg: str) -> None:
        print(f"    {self.ansi.dim(msg)}")

    def card(self, title: str, lines: Sequence[str]) -> None:
        a = self.ansi
        print()
        print(a.bright_cyan(f"── {title} " + "─" * max(4, 58 - len(title))))
        for line in lines:
            print(f"  {line}")
        print(a.dim("─" * 64))
        print()

    def ask_text(
        self,
        prompt: str,
        default: str = "",
        help_text: str = "",
        validator: Callable[[str], str | None] | None = None,
    ) -> str:
        if help_text:
            self.note(help_text)
        if self.non_interactive:
            return default
        a = self.ansi
        suffix = f" {a.dim(f'[{default}]')}" if default else ""
        while True:
            try:
                raw = input(f"  {a.bright_cyan('?')} {a.bold(prompt)}{suffix}: ").strip()
            except (EOFError, KeyboardInterrupt):
                print()
                raise SystemExit(130)
            val = raw if raw else default
            if validator:
                problem = validator(val)
                if problem:
                    self.warn(problem)
                    continue
            return val

    def ask_confirm(self, prompt: str, default: bool = True, help_text: str = "") -> bool:
        if help_text:
            self.note(help_text)
        if self.non_interactive:
            return default
        a = self.ansi
        hint = "Y/n" if default else "y/N"
        while True:
            try:
                raw = input(f"  {a.bright_cyan('?')} {a.bold(prompt)} {a.dim(f'[{hint}]')}: ").strip().lower()
            except (EOFError, KeyboardInterrupt):
                print()
                raise SystemExit(130)
            if not raw:
                return default
            if raw in ("y", "yes"):
                return True
            if raw in ("n", "no"):
                return False
            self.warn("Please answer y or n.")

    def ask_secret(self, prompt: str, help_text: str = "") -> str:
        if help_text:
            self.note(help_text)
        if self.non_interactive:
            return ""
        a = self.ansi
        try:
            return getpass.getpass(f"  {a.bright_cyan('?')} {a.bold(prompt)} {a.dim('(hidden, leave blank to skip)')}: ").strip()
        except (EOFError, KeyboardInterrupt):
            print()
            raise SystemExit(130)

    def _read_key(self) -> str:
        assert termios is not None and tty is not None
        fd = sys.stdin.fileno()
        old = termios.tcgetattr(fd)
        try:
            tty.setraw(fd)
            ch = sys.stdin.read(1)
            if ch == "\x03":
                raise KeyboardInterrupt
            if ch == "\x1b":
                seq = sys.stdin.read(2)
                if seq == "[A":
                    return "UP"
                if seq == "[B":
                    return "DOWN"
                return "ESC"
            if ch in ("\r", "\n"):
                return "ENTER"
            if ch == " ":
                return "SPACE"
            return ch
        finally:
            termios.tcsetattr(fd, termios.TCSADRAIN, old)

    def select_one(self, prompt: str, choices: Sequence[Choice], default_index: int = 0) -> str:
        if not choices:
            raise ValueError("select_one requires at least one choice")
        idx = max(0, min(default_index, len(choices) - 1))
        if self.non_interactive:
            return choices[idx].value

        a = self.ansi
        if not self.raw_tty:
            print(f"  {a.bright_cyan('?')} {a.bold(prompt)}")
            for i, c in enumerate(choices, 1):
                mark = "*" if i - 1 == idx else " "
                hint = f" — {a.dim(c.hint)}" if c.hint else ""
                print(f"    {mark} {i}) {c.label}{hint}")
            while True:
                raw = self.ask_text("Choose number", default=str(idx + 1))
                if raw.isdigit() and 1 <= int(raw) <= len(choices):
                    return choices[int(raw) - 1].value
                self.warn(f"Enter a number between 1 and {len(choices)}.")

        print(f"  {a.bright_cyan('?')} {a.bold(prompt)} {a.dim('(↑/↓ move · Enter select)')}")
        rendered = 0

        def render(cursor: int) -> None:
            nonlocal rendered
            if rendered > 0:
                sys.stdout.write(f"\033[{rendered}A")
            for i, c in enumerate(choices):
                sys.stdout.write("\033[2K")
                active = i == cursor
                arrow = a.bright_cyan("❯") if active else " "
                bullet = a.bright_cyan("●") if active else a.dim("○")
                label = a.bold(c.label) if active else c.label
                hint = f"  {a.dim(c.hint)}" if c.hint else ""
                sys.stdout.write(f"    {arrow} {bullet} {label}{hint}\n")
            sys.stdout.flush()
            rendered = len(choices)

        render(idx)
        try:
            while True:
                key = self._read_key()
                if key in ("UP", "k"):
                    idx = (idx - 1) % len(choices)
                    render(idx)
                elif key in ("DOWN", "j"):
                    idx = (idx + 1) % len(choices)
                    render(idx)
                elif key == "ENTER":
                    return choices[idx].value
                elif key in ("q", "ESC"):
                    raise KeyboardInterrupt
        except KeyboardInterrupt:
            print()
            raise SystemExit(130)

    def select_many(self, prompt: str, choices: Sequence[Choice]) -> list[str]:
        if not choices:
            return []
        selected = [c.checked for c in choices]
        if self.non_interactive:
            return [c.value for c, on in zip(choices, selected) if on]

        a = self.ansi
        if not self.raw_tty:
            print(f"  {a.bright_cyan('?')} {a.bold(prompt)}")
            for i, c in enumerate(choices, 1):
                mark = "x" if c.checked else " "
                hint = f" — {a.dim(c.hint)}" if c.hint else ""
                print(f"    [{mark}] {i}) {c.label}{hint}")
            default_nums = ",".join(str(i) for i, on in enumerate(selected, 1) if on)
            raw = self.ask_text("Enter comma-separated numbers (or 'none')", default=default_nums or "none")
            if raw.lower() in ("none", "-"):
                return []
            picked: list[str] = []
            for part in raw.split(","):
                part = part.strip()
                if part.isdigit() and 1 <= int(part) <= len(choices):
                    val = choices[int(part) - 1].value
                    if val not in picked:
                        picked.append(val)
            return picked

        print(f"  {a.bright_cyan('?')} {a.bold(prompt)} {a.dim('(↑/↓ move · Space toggle · a all · Enter confirm)')}")
        idx = 0
        rendered = 0

        def render(cursor: int) -> None:
            nonlocal rendered
            if rendered > 0:
                sys.stdout.write(f"\033[{rendered}A")
            for i, c in enumerate(choices):
                sys.stdout.write("\033[2K")
                active = i == cursor
                arrow = a.bright_cyan("❯") if active else " "
                box = a.bright_green("◉") if selected[i] else a.dim("◯")
                label = a.bold(c.label) if active else c.label
                hint = f"  {a.dim(c.hint)}" if c.hint else ""
                sys.stdout.write(f"    {arrow} {box} {label}{hint}\n")
            sys.stdout.flush()
            rendered = len(choices)

        render(idx)
        try:
            while True:
                key = self._read_key()
                if key in ("UP", "k"):
                    idx = (idx - 1) % len(choices)
                    render(idx)
                elif key in ("DOWN", "j"):
                    idx = (idx + 1) % len(choices)
                    render(idx)
                elif key == "SPACE":
                    selected[idx] = not selected[idx]
                    render(idx)
                elif key == "a":
                    toggle_to = not all(selected)
                    selected = [toggle_to] * len(choices)
                    render(idx)
                elif key == "ENTER":
                    return [c.value for c, on in zip(choices, selected) if on]
                elif key in ("q", "ESC"):
                    raise KeyboardInterrupt
        except KeyboardInterrupt:
            print()
            raise SystemExit(130)

    def run_step(
        self,
        label: str,
        cmd: Sequence[str],
        cwd: str | os.PathLike[str] | None = None,
        env: dict[str, str] | None = None,
        dry_run: bool = False,
    ) -> subprocess.CompletedProcess[str]:
        if dry_run:
            self.info(f"[dry-run] {label}: {' '.join(cmd)}")
            return subprocess.CompletedProcess(list(cmd), 0, stdout="", stderr="")

        start = time.monotonic()
        done = threading.Event()
        frames = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"]

        def spin() -> None:
            i = 0
            while not done.is_set():
                elapsed = int(time.monotonic() - start)
                if sys.stdout.isatty():
                    sys.stdout.write(
                        f"\r  {self.ansi.cyan(frames[i % len(frames)])} {label} {self.ansi.dim(f'({elapsed}s)')}   "
                    )
                    sys.stdout.flush()
                i += 1
                done.wait(0.1)

        thread = threading.Thread(target=spin, daemon=True)
        if sys.stdout.isatty():
            thread.start()
        else:
            self.info(f"{label}...")

        try:
            proc = subprocess.run(
                list(cmd),
                cwd=str(cwd) if cwd else None,
                env=env,
                text=True,
                capture_output=True,
                check=False,
            )
        finally:
            done.set()
            if sys.stdout.isatty():
                thread.join(timeout=0.5)
                sys.stdout.write("\r\033[2K")
                sys.stdout.flush()

        elapsed = time.monotonic() - start
        if proc.returncode == 0:
            self.ok(f"{label} {self.ansi.dim(f'({elapsed:.1f}s)')}")
            return proc

        self.fail(f"{label} failed (exit {proc.returncode})")
        combined = "\n".join(part for part in (proc.stdout, proc.stderr) if part).strip()
        if combined:
            tail = combined.splitlines()[-25:]
            for line in tail:
                print(f"    {self.ansi.dim(line)}", file=sys.stderr)
        return proc
