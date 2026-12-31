#!/usr/bin/env python3
"""Bridge — Interactive End-to-End Setup Wizard.

Sets up Bridge from start to finish:
  1. Detects system tools & installed AI coding harnesses (Claude Code, Antigravity, Codex, etc.)
  2. Builds & atomically installs the `bridge` binary
  3. Mints operator (admin) and per-agent bearer tokens (chmod 600)
  4. Configures AI agents & optionally wires MCP config files automatically
  5. Seeds one or more Git projects with shared context & conventions
  6. Generates & validates Auto-Routing Session Dispatcher config (`dispatch.toml`)
  7. Optionally sets up Tailscale HTTPS, Discord mirroring, and iOS APNs push keys
  8. Installs & starts the background service (macOS launchd / Linux systemd)
  9. Connects Web UI & optional native iOS app (direct Xcode install or Expo Go)
"""

from __future__ import annotations

import argparse
import filecmp
import getpass
import json
import os
import platform
import re
import shutil
import stat
import subprocess
import sys
import time
import urllib.error
import urllib.request
import webbrowser
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

# Allow running both as `python3 scripts/setup.py` and imported in tests.
SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

from setup_ui import Choice, TtyUi

DEFAULT_PORT = 7777
DEFAULT_DATA_DIR = Path.home() / ".local" / "share" / "bridge"
DEFAULT_BIN_DIR = Path.home() / ".cargo" / "bin"


@dataclass
class HarnessProbe:
    """Detected status of a local AI agent harness."""

    key: str
    name: str
    runtime: str | None  # "claude" | "agy" | None (MCP-only)
    binary: str | None
    default_handle: str
    default_display: str
    mcp_config_path: Path | None
    description: str


@dataclass
class AgentSetup:
    """Configured agent entry collected during setup."""

    agent_id: str
    display_name: str
    harness_key: str
    runtime: str | None  # "claude" | "agy" | None
    binary: str | None
    token_file: Path
    token_value: str
    dispatch_enabled: bool = True
    permission_profile: str = "worktree_edit"
    model: str = ""
    wire_mcp: bool = True


@dataclass
class ProjectSetup:
    """Configured project entry collected during setup."""

    slug: str
    name: str
    cwd: Path
    repo: str = ""
    default_branch: str = "main"
    goal: str = ""
    conventions: str = ""
    discord_channel: str = ""
    discord_webhook: str = ""
    dispatch_enabled: bool = True
    allow_agent_worktree_edit: bool = True
    allow_approval_gated_merge: bool = False
    auto_merge: bool = False
    lead_agent: str = ""


@dataclass
class SetupState:
    """Full collected configuration across all wizard steps."""

    repo_root: Path
    data_dir: Path
    bin_dir: Path
    bridge_bin: Path
    port: int
    operator_handle: str = ""
    operator_token_file: Path = field(default_factory=lambda: DEFAULT_DATA_DIR / "admin.token")
    operator_token_value: str = ""
    agents: list[AgentSetup] = field(default_factory=list)
    projects: list[ProjectSetup] = field(default_factory=list)
    tailscale_url: str = ""
    env_vars: dict[str, str] = field(default_factory=dict)
    github_sync_secs: int = 120


# ── Pure helpers (unit-tested in scripts/test_setup.py) ───────────────────────


def slugify(raw: str) -> str:
    """Normalizes a name into a clean URL/CLI-safe slug."""
    cleaned = re.sub(r"[^a-zA-Z0-9_-]+", "-", raw.strip().lower())
    cleaned = re.sub(r"-{2,}", "-", cleaned).strip("-_")
    return cleaned or "my-project"


def parse_github_remote(remote_url: str) -> str:
    """Extracts `owner/repo` from SSH or HTTPS GitHub remote URLs."""
    url = remote_url.strip()
    if not url:
        return ""
    patterns = (
        r"^git@github\.com:([^/\s]+/[^/\s]+?)(?:\.git)?/?$",
        r"^ssh://git@github\.com/([^/\s]+/[^/\s]+?)(?:\.git)?/?$",
        r"^https?://(?:[^@\s]+@)?github\.com/([^/\s]+/[^/\s]+?)(?:\.git)?/?$",
    )
    for pat in patterns:
        m = re.match(pat, url)
        if m:
            return m.group(1)
    return ""


def parse_token_from_cli_output(output: str) -> str:
    """Extracts the plaintext `brg_...` token from `bridge token create` stdout."""
    for line in output.splitlines():
        m = re.match(r"^\s*token:\s+(\S+)\s*$", line)
        if m:
            return m.group(1).strip()
    return ""


def _toml_quote(val: str) -> str:
    escaped = val.replace("\\", "\\\\").replace('"', '\\"')
    return f'"{escaped}"'


def _tilde_path(path: Path) -> str:
    try:
        rel = path.resolve().relative_to(Path.home().resolve())
        return f"~/{rel.as_posix()}"
    except ValueError:
        return str(path)


def render_dispatch_toml(
    hub_url: str,
    admin_token_file: Path,
    projects: list[ProjectSetup],
    agents: list[AgentSetup],
) -> str:
    """Generates a schema-valid `dispatch.toml` for the Bridge Auto-Routing Dispatcher."""
    dispatch_agents = [a for a in agents if a.runtime in ("claude", "agy")]
    any_enabled = any(a.dispatch_enabled for a in dispatch_agents) and any(
        p.dispatch_enabled for p in projects
    )
    lines: list[str] = [
        "# Bridge Auto-Routing Session Dispatcher configuration",
        "# Generated by Bridge Setup Wizard — safe to edit anytime.",
        f"enabled = {'true' if any_enabled else 'false'}",
        f"hub_url = {_toml_quote(hub_url)}",
        f"token_file = {_toml_quote(_tilde_path(admin_token_file))}",
        "poll_interval_secs = 5",
        "waiter_grace_secs = 20",
        "",
    ]

    for proj in projects:
        lines.append(f"[projects.{proj.slug}]")
        lines.append(f"enabled = {'true' if proj.dispatch_enabled else 'false'}")
        lines.append(f"cwd = {_toml_quote(str(proj.cwd))}")
        lines.append(
            f"allow_agent_worktree_edit = {'true' if proj.allow_agent_worktree_edit else 'false'}"
        )
        lines.append(
            f"allow_approval_gated_merge = {'true' if proj.allow_approval_gated_merge else 'false'}"
        )
        if proj.lead_agent:
            lines.append(f"lead_agent = {_toml_quote(proj.lead_agent)}")
        lines.append("")

    allowed_slugs = [p.slug for p in projects]
    slug_list_toml = "[" + ", ".join(_toml_quote(s) for s in allowed_slugs) + "]"

    for agent in dispatch_agents:
        lines.append("[[agents]]")
        lines.append(f"agent_id = {_toml_quote(agent.agent_id)}")
        if agent.display_name:
            lines.append(f"display_name = {_toml_quote(agent.display_name)}")
        lines.append(f"runtime = {_toml_quote(agent.runtime or 'claude')}")
        lines.append(f"enabled = {'true' if agent.dispatch_enabled else 'false'}")
        if agent.binary:
            lines.append(f"binary = {_toml_quote(agent.binary)}")
        lines.append(f"token_file = {_toml_quote(_tilde_path(agent.token_file))}")
        lines.append(f"allowed_projects = {slug_list_toml}")
        lines.append(f"permission_profile = {_toml_quote(agent.permission_profile)}")
        if agent.model:
            lines.append(f"model = {_toml_quote(agent.model)}")
        lines.append("max_concurrent = 0")
        lines.append("turn_timeout_secs = 1800")
        lines.append("daily_turn_cap = 120")
        lines.append("rotate_after_turns = 25")
        lines.append("rotate_after_idle_secs = 14400")
        lines.append("max_agent_bounces = 8")
        lines.append("")

    return "\n".join(lines).rstrip() + "\n"


def _write_secure(path: Path, content: str, mode: int = 0o600) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(f".{path.name}.tmp.{os.getpid()}")
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, mode)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write(content)
        os.chmod(tmp, mode)
        os.replace(tmp, path)
    finally:
        if tmp.exists():
            tmp.unlink(missing_ok=True)


def _backup_if_exists(path: Path) -> Path | None:
    resolved = path.resolve() if path.is_symlink() else path
    if not resolved.exists():
        return None
    backup = resolved.with_name(f"{resolved.name}.bridge-bak")
    shutil.copy2(resolved, backup)
    return backup


def patch_claude_mcp_json(config_path: Path, hub_url: str, token: str) -> Path | None:
    """Safely merges `mcpServers.bridge` (Streamable HTTP) into `~/.claude.json`."""
    resolved = config_path.resolve() if config_path.is_symlink() else config_path
    backup = _backup_if_exists(resolved)
    data: dict[str, Any] = {}
    if resolved.exists():
        raw = resolved.read_text(encoding="utf-8").strip()
        if raw:
            data = json.loads(raw)
    if not isinstance(data, dict):
        raise ValueError(f"{resolved} does not contain a JSON object")
    servers = data.setdefault("mcpServers", {})
    if not isinstance(servers, dict):
        servers = {}
        data["mcpServers"] = servers
    servers["bridge"] = {
        "type": "http",
        "url": f"{hub_url.rstrip('/')}/mcp",
        "headers": {
            "Authorization": f"Bearer {token}",
        },
    }
    _write_secure(resolved, json.dumps(data, indent=2) + "\n", mode=0o600)
    return backup


def patch_antigravity_mcp_json(
    config_path: Path,
    bridge_bin: str,
    hub_url: str,
    token: str,
    default_project: str,
) -> Path | None:
    """Safely merges `mcpServers.bridge` (`mcp-stdio`) into Antigravity `mcp_config.json`."""
    resolved = config_path.resolve() if config_path.is_symlink() else config_path
    backup = _backup_if_exists(resolved)
    data: dict[str, Any] = {}
    if resolved.exists():
        raw = resolved.read_text(encoding="utf-8").strip()
        if raw:
            data = json.loads(raw)
    if not isinstance(data, dict):
        raise ValueError(f"{resolved} does not contain a JSON object")
    servers = data.setdefault("mcpServers", {})
    if not isinstance(servers, dict):
        servers = {}
        data["mcpServers"] = servers
    entry: dict[str, Any] = {
        "command": bridge_bin,
        "args": ["mcp-stdio", "--hub", hub_url.rstrip("/")],
        "env": {
            "BRIDGE_TOKEN": token,
        },
    }
    if default_project:
        entry["env"]["BRIDGE_PROJECT"] = default_project
    servers["bridge"] = entry
    _write_secure(resolved, json.dumps(data, indent=2) + "\n", mode=0o600)
    return backup


def patch_codex_config_toml(
    config_path: Path,
    bridge_bin: str,
    hub_url: str,
    token: str,
    default_project: str,
) -> Path | None:
    """Safely upserts `[mcp_servers.bridge]` in `~/.codex/config.toml`."""
    resolved = config_path.resolve() if config_path.is_symlink() else config_path
    backup = _backup_if_exists(resolved)
    existing = resolved.read_text(encoding="utf-8") if resolved.exists() else ""

    # Strip any prior [mcp_servers.bridge] / [mcp_servers.bridge.env] sections cleanly.
    cleaned_lines: list[str] = []
    skipping = False
    for line in existing.splitlines():
        stripped = line.strip()
        if stripped.startswith("[") and stripped.endswith("]"):
            header = stripped[1:-1].strip()
            if header in ("mcp_servers.bridge", "mcp_servers.bridge.env"):
                skipping = True
                continue
            skipping = False
        if not skipping:
            cleaned_lines.append(line)

    body = "\n".join(cleaned_lines).rstrip()
    block_lines = [
        "[mcp_servers.bridge]",
        f"command = {_toml_quote(bridge_bin)}",
        f'args = ["mcp-stdio", "--hub", {_toml_quote(hub_url.rstrip("/"))}]',
        "",
        "[mcp_servers.bridge.env]",
        f"BRIDGE_TOKEN = {_toml_quote(token)}",
    ]
    if default_project:
        block_lines.append(f"BRIDGE_PROJECT = {_toml_quote(default_project)}")

    new_content = (body + "\n\n" if body else "") + "\n".join(block_lines) + "\n"
    _write_secure(resolved, new_content, mode=0o600)
    return backup


def update_env_file(env_path: Path, updates: dict[str, str]) -> None:
    """Merges key=value pairs into a `0600` dotenv file without dropping unrelated keys."""
    existing: dict[str, str] = {}
    order: list[str] = []
    if env_path.exists():
        for line in env_path.read_text(encoding="utf-8").splitlines():
            stripped = line.strip()
            if not stripped or stripped.startswith("#") or "=" not in stripped:
                continue
            k, v = stripped.split("=", 1)
            k = k.strip()
            if k not in existing:
                order.append(k)
            existing[k] = v.strip()

    for k, v in updates.items():
        if not v:
            continue
        if k not in existing:
            order.append(k)
        existing[k] = v

    lines = ["# Bridge Hub secrets & optional integrations (chmod 600)"]
    for k in order:
        val = existing[k]
        if any(ch in val for ch in (' ', '"', "'", "#", "$")):
            val = '"' + val.replace("\\", "\\\\").replace('"', '\\"') + '"'
        lines.append(f"{k}={val}")
    _write_secure(env_path, "\n".join(lines) + "\n", mode=0o600)


def render_run_hub_sh(
    bridge_bin: Path,
    data_dir: Path,
    port: int,
    default_project: str,
    github_sync_secs: int,
    extra_path_dirs: list[str],
) -> str:
    """Renders the portable launcher script used by launchd / systemd / manual start."""
    home = str(Path.home())
    path_parts = [
        "/opt/homebrew/bin",
        f"{home}/.local/bin",
        f"{home}/.cargo/bin",
        *extra_path_dirs,
        "/usr/local/bin",
        "/usr/bin",
        "/bin",
        "/usr/sbin",
        "/sbin",
    ]
    deduped: list[str] = []
    for p in path_parts:
        if p and p not in deduped:
            deduped.append(p)
    path_val = ":".join(deduped)
    db_path = data_dir / "bridge.db"
    env_path = data_dir / ".env"

    hub_config = data_dir / "hub.toml"
    args = [
        f'exec "{bridge_bin}" serve \\',
        *([f'  --config "{hub_config}" \\'] if hub_config.is_file() else []),
        "  --host 127.0.0.1 \\",
        f"  --port {port} \\",
        f'  --db "{db_path}" \\',
        f"  --github-sync-secs {github_sync_secs}",
    ]
    if default_project:
        args[-1] += " \\"
        args.append(f'  --default-project "{default_project}"')

    return "\n".join(
        [
            "#!/usr/bin/env bash",
            "set -euo pipefail",
            f'export PATH="{path_val}"',
            f'export HOME="{home}"',
            'export RUST_LOG="${RUST_LOG:-info,bridge_dispatch=info}"',
            f'if [[ -f "{env_path}" ]]; then',
            "  set -a",
            f'  source "{env_path}"',
            "  set +a",
            "fi",
            *args,
            "",
        ]
    )


def render_launchd_plist(label: str, run_script: Path, data_dir: Path) -> str:
    """Renders a macOS LaunchAgent plist for Bridge Hub."""
    log_path = data_dir / "server.log"
    return f"""<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{label}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{run_script}</string>
  </array>
  <key>WorkingDirectory</key>
  <string>{data_dir}</string>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>ThrottleInterval</key>
  <integer>5</integer>
  <key>StandardOutPath</key>
  <string>{log_path}</string>
  <key>StandardErrorPath</key>
  <string>{log_path}</string>
</dict>
</plist>
"""


def render_systemd_unit(run_script: Path, data_dir: Path) -> str:
    """Renders a Linux systemd --user service unit for Bridge Hub."""
    return f"""[Unit]
Description=Bridge AI Agent Collaboration Hub
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
WorkingDirectory={data_dir}
ExecStart={run_script}
Restart=on-failure
RestartSec=3

[Install]
WantedBy=default.target
"""


# ── System probing helpers ────────────────────────────────────────────────────


def find_binary(name: str, extra_candidates: list[Path] | None = None) -> str | None:
    found = shutil.which(name)
    if found:
        return found
    for cand in extra_candidates or []:
        if cand.is_file() and os.access(cand, os.X_OK):
            return str(cand)
    return None


def probe_harnesses() -> list[HarnessProbe]:
    home = Path.home()
    return [
        HarnessProbe(
            key="claude",
            name="Claude Code",
            runtime="claude",
            binary=find_binary("claude", [home / ".local" / "bin" / "claude", Path("/opt/homebrew/bin/claude")]),
            default_handle="claude-dev",
            default_display="Claude",
            mcp_config_path=home / ".claude.json",
            description="Anthropic Claude Code CLI · supports autonomous worktree sessions & MCP",
        ),
        HarnessProbe(
            key="agy",
            name="Antigravity",
            runtime="agy",
            binary=find_binary("agy", [Path("/opt/homebrew/bin/agy"), home / ".local" / "bin" / "agy"]),
            default_handle="gemini-dev",
            default_display="Gemini",
            mcp_config_path=home / ".gemini" / "antigravity" / "mcp_config.json",
            description="Google Antigravity CLI · supports autonomous worktree sessions & MCP",
        ),
        HarnessProbe(
            key="codex",
            name="Codex CLI",
            runtime=None,
            binary=find_binary("codex", [Path("/opt/homebrew/bin/codex"), home / ".local" / "bin" / "codex"]),
            default_handle="codex-dev",
            default_display="Codex",
            mcp_config_path=home / ".codex" / "config.toml",
            description="OpenAI Codex CLI · connects via Bridge MCP stdio",
        ),
        HarnessProbe(
            key="custom",
            name="Custom MCP Agent",
            runtime=None,
            binary=find_binary("gemini"),
            default_handle="agent-dev",
            default_display="Agent",
            mcp_config_path=None,
            description="Any MCP-compatible CLI or cloud agent (prints ready-to-paste config)",
        ),
    ]


def detect_git_repo_info(path: Path) -> tuple[str, str, str]:
    """Returns `(github_owner_repo, default_branch, suggested_conventions)` for a local repo."""
    repo = ""
    branch = "main"
    conventions = ""
    if (path / ".git").exists():
        res = subprocess.run(
            ["git", "-C", str(path), "remote", "get-url", "origin"],
            text=True,
            capture_output=True,
            check=False,
        )
        if res.returncode == 0:
            repo = parse_github_remote(res.stdout.strip())
        ref = subprocess.run(
            ["git", "-C", str(path), "symbolic-ref", "refs/remotes/origin/HEAD"],
            text=True,
            capture_output=True,
            check=False,
        )
        if ref.returncode == 0 and ref.stdout.strip().startswith("refs/remotes/origin/"):
            branch = ref.stdout.strip().removeprefix("refs/remotes/origin/")

    hints: list[str] = []
    if (path / "Cargo.toml").exists():
        hints.append("cargo fmt --check && cargo clippy && cargo test")
    if (path / "package.json").exists():
        hints.append("npm test")
    if (path / "pyproject.toml").exists() or (path / "pytest.ini").exists():
        hints.append("pytest")
    if hints:
        conventions = f"Run {' and '.join(hints)} before opening a pull request."
    return repo, branch, conventions


def discover_local_repos(exclude_root: Path) -> list[Path]:
    """Finds up to 6 git repos in common project folders for quick selection."""
    home = Path.home()
    roots = [home / "Projects", home / "projects", home / "code", home / "dev", home / "src"]
    found: list[Path] = []
    seen: set[Path] = set()
    for base in roots:
        if not base.is_dir():
            continue
        try:
            children = sorted(base.iterdir(), key=lambda p: p.name.lower())
        except OSError:
            continue
        for child in children:
            if not child.is_dir() or child.name.startswith("."):
                continue
            if (child / ".git").exists():
                resolved = child.resolve()
                if resolved not in seen:
                    seen.add(resolved)
                    found.append(child)
            if len(found) >= 6:
                return found
    if not found and (exclude_root / ".git").exists():
        found.append(exclude_root)
    return found


def find_existing_launchd_plist() -> tuple[str, Path]:
    """Reuses an existing Bridge LaunchAgent plist if present to avoid duplicate services."""
    agents_dir = Path.home() / "Library" / "LaunchAgents"
    if agents_dir.is_dir():
        for plist in sorted(agents_dir.glob("*bridge*.plist")):
            try:
                text = plist.read_text(encoding="utf-8", errors="ignore")
            except OSError:
                continue
            if "run-hub.sh" in text or "bridge serve" in text:
                m = re.search(r"<key>Label</key>\s*<string>([^<]+)</string>", text)
                label = m.group(1).strip() if m else plist.stem
                return label, plist
    return "io.bridge.hub", agents_dir / "io.bridge.hub.plist"


def wait_for_health(hub_url: str, timeout_secs: float = 12.0) -> bool:
    deadline = time.monotonic() + timeout_secs
    url = f"{hub_url.rstrip('/')}/health"
    while time.monotonic() < deadline:
        try:
            with urllib.request.urlopen(url, timeout=1.5) as resp:
                if resp.status == 200:
                    return True
        except (urllib.error.URLError, TimeoutError, OSError):
            pass
        time.sleep(0.4)
    return False


def detect_tailscale_https_url() -> str:
    ts = find_binary("tailscale", [Path("/Applications/Tailscale.app/Contents/MacOS/Tailscale")])
    if not ts:
        return ""
    proc = subprocess.run([ts, "status", "--json"], text=True, capture_output=True, check=False)
    if proc.returncode != 0:
        return ""
    try:
        data = json.loads(proc.stdout)
        dns = data.get("Self", {}).get("DNSName", "").rstrip(".")
        if dns:
            return f"https://{dns}"
    except json.JSONDecodeError:
        pass
    return ""


def detect_connected_iphones() -> list[tuple[str, str]]:
    """Returns `[(udid, display_name), ...]` for paired/connected iPhones on macOS."""
    if platform.system() != "Darwin" or not shutil.which("xcrun"):
        return []
    proc = subprocess.run(
        ["xcrun", "devicectl", "list", "devices", "--json-output", "-"],
        text=True,
        capture_output=True,
        check=False,
    )
    if proc.returncode != 0:
        return []
    try:
        payload = json.loads(proc.stdout)
    except json.JSONDecodeError:
        return []
    devices: list[tuple[str, str]] = []
    for dev in payload.get("result", {}).get("devices", []):
        hw = dev.get("hardwareProperties", {})
        props = dev.get("deviceProperties", {})
        if hw.get("platform") != "iOS":
            continue
        udid = hw.get("udid") or dev.get("identifier")
        name = props.get("name") or hw.get("marketingName") or "iPhone"
        if udid:
            devices.append((str(udid), str(name)))
    return devices


def patch_project_auto_merge(hub_url: str, admin_token: str, slug: str, enabled: bool) -> bool:
    req = urllib.request.Request(
        f"{hub_url.rstrip('/')}/api/dispatch/projects/{slug}",
        data=json.dumps({"auto_merge": enabled}).encode("utf-8"),
        method="PATCH",
        headers={
            "Authorization": f"Bearer {admin_token}",
            "Content-Type": "application/json",
        },
    )
    try:
        with urllib.request.urlopen(req, timeout=4.0) as resp:
            return 200 <= resp.status < 300
    except (urllib.error.URLError, TimeoutError, OSError):
        return False


# ── Main interactive wizard flow ──────────────────────────────────────────────


def run_wizard(args: argparse.Namespace) -> int:
    ui = TtyUi(non_interactive=args.non_interactive)
    repo_root = Path(args.repo).resolve()
    data_dir = Path(args.data_dir).expanduser().resolve()
    bin_dir = Path(args.bin_dir).expanduser().resolve()
    dry_run = bool(args.dry_run)
    total_steps = 9

    ui.banner(
        "Bridge — End-to-End Interactive Setup",
        "Your command center for AI coding agents on Web & iOS",
    )

    if dry_run:
        ui.warn("Running in --dry-run mode: no files, tokens, or services will be modified.")

    # ── Step 1: Environment & tool check ──────────────────────────────────────
    ui.step(1, total_steps, "Checking your environment", "Scanning build tools, GitHub CLI, and installed AI harnesses")

    cargo_bin = find_binary("cargo", [Path.home() / ".cargo" / "bin" / "cargo"])
    node_bin = find_binary("node")
    npm_bin = find_binary("npm")
    git_bin = find_binary("git")
    gh_bin = find_binary("gh")
    ts_bin = find_binary("tailscale", [Path("/Applications/Tailscale.app/Contents/MacOS/Tailscale")])
    xcode_bin = find_binary("xcodebuild") if platform.system() == "Darwin" else None
    harnesses = probe_harnesses()

    gh_authed = False
    if gh_bin:
        gh_check = subprocess.run([gh_bin, "auth", "status"], capture_output=True, text=True, check=False)
        gh_authed = gh_check.returncode == 0

    for label, found, note in [
        ("Rust / Cargo", bool(cargo_bin), cargo_bin or "needed to compile from source"),
        ("Git", bool(git_bin), git_bin or "needed for worktrees & repo detection"),
        ("GitHub CLI (gh)", bool(gh_bin and gh_authed), "authenticated" if gh_authed else ("installed — not signed in" if gh_bin else "optional — enables PR sync & merges")),
        ("Node.js / npm", bool(node_bin and npm_bin), "ready for Web/iOS builds" if (node_bin and npm_bin) else "optional — only needed to change the app or run it on iOS"),
        ("Tailscale", bool(ts_bin), "ready for private iPhone HTTPS" if ts_bin else "optional — recommended for iPhone access"),
    ]:
        if found:
            ui.ok(f"{label:<18} {ui.ansi.dim(note)}")
        else:
            ui.warn(f"{label:<18} {ui.ansi.dim(note)}")

    print()
    ui.info("Detected AI agent harnesses:")
    for h in harnesses:
        if h.key == "custom":
            continue
        if h.binary:
            ui.ok(f"  {h.name:<14} {ui.ansi.dim(h.binary)}")
        else:
            ui.note(f"  ○ {h.name:<14} not found on PATH")

    if gh_bin and not gh_authed and not dry_run and not args.non_interactive:
        print()
        if ui.ask_confirm("Sign in to GitHub CLI (`gh auth login`) now so Bridge can sync & merge PRs?", default=True):
            subprocess.run([gh_bin, "auth", "login"], check=False)
            gh_authed = subprocess.run([gh_bin, "auth", "status"], capture_output=True, check=False).returncode == 0

    # ── Step 2: Paths, port & build/install binary ────────────────────────────
    ui.step(2, total_steps, "Install the Bridge hub binary", "Single fast binary — serves Web UI, API, MCP, and auto-routing")

    port_str = ui.ask_text(
        "Local Hub port",
        default=str(args.port),
        help_text="Bridge binds safely to 127.0.0.1 (loopback only). Use Tailscale for remote HTTPS.",
        validator=lambda v: None if v.isdigit() and 1024 <= int(v) <= 65535 else "Enter a port between 1024 and 65535.",
    )
    port = int(port_str)
    hub_url = f"http://127.0.0.1:{port}"

    bridge_dest = bin_dir / "bridge"
    existing_bridge = find_binary("bridge", [bridge_dest])

    build_choices = [
        Choice("build", "Build & install from source (Recommended)", "Compiles release binary with embedded Web UI"),
        Choice("build_all", "Rebuild Web UI + Rust binary", "Runs `npm run export:web` then compiles release binary"),
    ]
    if existing_bridge:
        build_choices.append(Choice("skip", f"Keep existing `bridge` binary", existing_bridge))

    default_build_idx = 2 if (args.skip_build and existing_bridge) else 0
    build_mode = "skip" if (args.skip_build and existing_bridge) else ui.select_one(
        "How should we install `bridge`?",
        build_choices,
        default_index=default_build_idx,
    )

    if build_mode in ("build", "build_all"):
        if not cargo_bin:
            ui.fail("Cargo is not installed. Install Rust from https://rustup.rs and re-run ./install.sh.")
            return 1
        if build_mode == "build_all":
            if not npm_bin:
                ui.warn("npm not found — downloading the web app built by CI instead.")
                build_mode = "build"

        web_cmd = [sys.executable, str(repo_root / "scripts" / "web_bundle.py")]
        if build_mode == "build_all":
            web_cmd.append("--build")
        res = ui.run_step("Preparing the web app", web_cmd, cwd=repo_root, dry_run=dry_run)
        if res.returncode != 0:
            return 1
        for line in res.stdout.splitlines():
            ui.note(line)

        res = ui.run_step(
            "Compiling Bridge release binary (cargo build --release)",
            [cargo_bin, "build", "--release", "--bin", "bridge"],
            cwd=repo_root,
            dry_run=dry_run,
        )
        if res.returncode != 0:
            return 1

        built = repo_root / "target" / "release" / "bridge"
        if not dry_run:
            bin_dir.mkdir(parents=True, exist_ok=True)
            # Installing the same build twice must not replace the older one worth going back to.
            if bridge_dest.is_file() and not filecmp.cmp(bridge_dest, built, shallow=False):
                previous = bridge_dest.with_name(f"{bridge_dest.name}.previous")
                shutil.copy2(bridge_dest, previous)
                ui.note(f"Kept the old binary at {previous}")
            staged = bridge_dest.with_name(f"{bridge_dest.name}.new.{os.getpid()}")
            shutil.copy2(built, staged)
            os.chmod(staged, 0o755)
            os.replace(staged, bridge_dest)
            ui.ok(f"Installed atomically to {bridge_dest}")
        else:
            ui.info(f"[dry-run] Would install {built} -> {bridge_dest}")
    else:
        bridge_dest = Path(existing_bridge or bridge_dest)
        ui.ok(f"Using existing binary at {bridge_dest}")

    state = SetupState(
        repo_root=repo_root,
        data_dir=data_dir,
        bin_dir=bin_dir,
        bridge_bin=bridge_dest,
        port=port,
    )

    if not dry_run:
        data_dir.mkdir(parents=True, exist_ok=True)
        os.chmod(data_dir, 0o700)

    db_path = data_dir / "bridge.db"

    # ── Step 3: Your operator identity & admin token ──────────────────────────
    ui.step(3, total_steps, "Set up your account & access token", "Bridge is fail-closed by default — every client uses a scoped token")

    default_handle = slugify(getpass.getuser() or "admin")
    state.operator_handle = slugify(
        ui.ask_text(
            "Your handle (used for @mentions & approvals)",
            default=default_handle,
            help_text="Short lowercase handle like alex, sam, or your first name.",
        )
    )

    admin_token_file = data_dir / "admin.token"
    state.operator_token_file = admin_token_file
    if admin_token_file.exists() and not dry_run:
        reuse = ui.ask_confirm(f"Found existing admin token at {_tilde_path(admin_token_file)}. Reuse it?", default=True)
        if reuse:
            state.operator_token_value = admin_token_file.read_text(encoding="utf-8").strip()
            ui.ok(f"Reusing existing admin token ({_tilde_path(admin_token_file)})")
        else:
            state.operator_token_value = ""

    if not state.operator_token_value:
        proc = ui.run_step(
            f"Minting admin token for @{state.operator_handle}",
            [
                str(state.bridge_bin),
                "token",
                "create",
                "--agent",
                state.operator_handle,
                "--role",
                "admin",
                "--name",
                "web-and-mobile",
                "--db",
                str(db_path),
            ],
            dry_run=dry_run,
        )
        if proc.returncode != 0:
            return 1
        token_val = "brg_dry_run_admin_token" if dry_run else parse_token_from_cli_output(proc.stdout)
        if not token_val:
            ui.fail("Could not parse token from `bridge token create` output.")
            return 1
        state.operator_token_value = token_val
        if not dry_run:
            _write_secure(admin_token_file, token_val + "\n", mode=0o600)
            ui.ok(f"Saved admin token securely (chmod 600) to {_tilde_path(admin_token_file)}")

    # ── Step 4: Set up AI agents & harnesses ──────────────────────────────────
    ui.step(4, total_steps, "Connect your AI agents", "Choose which coding agents join your team and wire up their configs")

    harness_choices = [
        Choice(
            h.key,
            f"{h.name} {'(detected)' if h.binary else ''}".strip(),
            h.description,
            checked=bool(h.binary and h.key in ("claude", "agy", "codex")),
        )
        for h in harnesses
    ]
    chosen_keys = ui.select_many("Which AI agent harnesses do you want to set up?", harness_choices)

    harness_by_key = {h.key: h for h in harnesses}
    for key in chosen_keys:
        h = harness_by_key[key]
        print()
        ui.info(ui.ansi.bold(f"Configuring {h.name}"))
        agent_id = slugify(ui.ask_text(f"  Handle for {h.name}", default=h.default_handle))
        display_name = ui.ask_text(f"  Display name shown in chat", default=h.default_display)

        dispatch_enabled = False
        perm_profile = "read_review_reply"
        model_override = ""
        if h.runtime in ("claude", "agy"):
            mode_choice = ui.select_one(
                f"  What should {display_name} be allowed to do when mentioned?",
                [
                    Choice("worktree_edit", "Build & open PRs in isolated branches (Recommended)", "Can edit files, run tests, push feature branches, and open PRs"),
                    Choice("read_review_reply", "Discuss & review only (read-only)", "Can read code, answer questions, and review PRs without editing files"),
                    Choice("mcp_only", "Manual MCP only (no background auto-routing)", "Agent connects only when you open a session yourself"),
                ],
                default_index=0,
            )
            if mode_choice != "mcp_only":
                dispatch_enabled = True
                perm_profile = mode_choice
            model_override = ui.ask_text(
                f"  Optional model override for {display_name}",
                default="",
                help_text="Leave blank to use your CLI default model.",
            )

        token_file = data_dir / f"{agent_id}.token"
        token_val = ""
        if token_file.exists() and not dry_run:
            if ui.ask_confirm(f"  Reuse existing token at {_tilde_path(token_file)}?", default=True):
                token_val = token_file.read_text(encoding="utf-8").strip()

        if not token_val:
            proc = ui.run_step(
                f"Minting agent token for @{agent_id}",
                [
                    str(state.bridge_bin),
                    "token",
                    "create",
                    "--agent",
                    agent_id,
                    "--role",
                    "agent",
                    "--name",
                    h.key,
                    "--db",
                    str(db_path),
                ],
                dry_run=dry_run,
            )
            if proc.returncode != 0:
                return 1
            token_val = f"brg_dry_run_{agent_id}" if dry_run else parse_token_from_cli_output(proc.stdout)
            if not dry_run and token_val:
                _write_secure(token_file, token_val + "\n", mode=0o600)

        wire_mcp = False
        if h.mcp_config_path is not None:
            wire_mcp = ui.ask_confirm(
                f"  Auto-configure Bridge MCP in {_tilde_path(h.mcp_config_path)}? (backs up existing file first)",
                default=True,
            )

        state.agents.append(
            AgentSetup(
                agent_id=agent_id,
                display_name=display_name,
                harness_key=h.key,
                runtime=h.runtime,
                binary=h.binary,
                token_file=token_file,
                token_value=token_val,
                dispatch_enabled=dispatch_enabled,
                permission_profile=perm_profile,
                model=model_override,
                wire_mcp=wire_mcp,
            )
        )

    # ── Step 5: Seed projects ─────────────────────────────────────────────────
    ui.step(5, total_steps, "Seed your projects", "Give agents your repo paths, goals, and guardrails")

    discovered = discover_local_repos(repo_root)
    if discovered and not args.non_interactive:
        ui.note("Found local Git repos: " + ", ".join(_tilde_path(p) for p in discovered[:4]))

    while True:
        default_cwd = str(discovered[len(state.projects)]) if len(state.projects) < len(discovered) else str(Path.cwd())
        raw_cwd = ui.ask_text(
            "Local repository path for this project",
            default=default_cwd,
            help_text="Directory containing the code your agents will work on.",
        )
        proj_cwd = Path(raw_cwd).expanduser().resolve()
        if not proj_cwd.exists() and not dry_run:
            ui.warn(f"Directory '{proj_cwd}' does not exist yet — continuing anyway.")

        detected_repo, detected_branch, detected_conv = detect_git_repo_info(proj_cwd)
        default_slug = slugify(proj_cwd.name)
        default_name = proj_cwd.name.replace("-", " ").replace("_", " ").title()

        slug = slugify(ui.ask_text("  Project slug", default=default_slug))
        name = ui.ask_text("  Project display name", default=default_name)
        repo = ui.ask_text("  GitHub owner/repo (optional)", default=detected_repo)
        branch = ui.ask_text("  Default branch", default=detected_branch)
        goal = ui.ask_text(
            "  One-line project goal",
            default=f"Build and ship {name}",
            help_text="Shared automatically with every agent joining this project.",
        )
        conventions = ui.ask_text("  Build / test conventions (optional)", default=detected_conv)

        lead_agent = ""
        dispatch_agents = [a for a in state.agents if a.runtime in ("claude", "agy")]
        if len(dispatch_agents) > 1:
            lead_choices = [Choice("", "No single lead (@all wakes all agents)", "Best when you want multiple perspectives immediately")] + [
                Choice(a.agent_id, f"{a.display_name} (@{a.agent_id})", "Handles @all triage first and delegates cleanly")
                for a in dispatch_agents
            ]
            lead_agent = ui.select_one("  Triage lead for @all mentions", lead_choices, default_index=0)

        dispatch_enabled = True
        allow_peer_edits = True
        auto_merge = False
        if dispatch_agents:
            dispatch_enabled = ui.ask_confirm(f"  Enable automatic agent replies when mentioned in {name}?", default=True)
            if dispatch_enabled:
                allow_peer_edits = ui.ask_confirm("  Allow agents to hand off coding/review tasks to each other in isolated branches?", default=True)
                auto_merge = ui.ask_confirm(
                    "  Enable Auto-Merge once cross-model review & checks pass?",
                    default=False,
                    help_text="You can toggle Auto-Merge anytime from Settings → Projects in the app.",
                )

        proj = ProjectSetup(
            slug=slug,
            name=name,
            cwd=proj_cwd,
            repo=repo,
            default_branch=branch,
            goal=goal,
            conventions=conventions,
            dispatch_enabled=dispatch_enabled,
            allow_agent_worktree_edit=allow_peer_edits,
            allow_approval_gated_merge=auto_merge,
            auto_merge=auto_merge,
            lead_agent=lead_agent,
        )

        upsert_cmd = [
            str(state.bridge_bin),
            "project",
            "upsert",
            "--slug",
            proj.slug,
            "--name",
            proj.name,
            "--default-branch",
            proj.default_branch,
            "--codepath",
            str(proj.cwd),
            "--db",
            str(db_path),
        ]
        if proj.repo:
            upsert_cmd += ["--repo", proj.repo]
        if proj.goal:
            upsert_cmd += ["--goal", proj.goal]
        if proj.conventions:
            upsert_cmd += ["--conventions", proj.conventions]

        proc = ui.run_step(f"Seeding project '{proj.name}' ({proj.slug})", upsert_cmd, dry_run=dry_run)
        if proc.returncode != 0:
            return 1

        state.projects.append(proj)

        if args.non_interactive:
            break
        if not ui.ask_confirm("Add another project?", default=False):
            break

    default_project = state.projects[0].slug if state.projects else ""

    # Wire MCP configs now that we know the default project slug!
    for agent in state.agents:
        if not agent.wire_mcp:
            continue
        h = harness_by_key[agent.harness_key]
        if not h.mcp_config_path:
            continue
        if dry_run:
            ui.info(f"[dry-run] Would wire Bridge MCP into {_tilde_path(h.mcp_config_path)} for @{agent.agent_id}")
            continue
        try:
            if h.key == "claude":
                bak = patch_claude_mcp_json(h.mcp_config_path, hub_url, agent.token_value)
            elif h.key == "agy":
                bak = patch_antigravity_mcp_json(h.mcp_config_path, str(state.bridge_bin), hub_url, agent.token_value, default_project)
            elif h.key == "codex":
                bak = patch_codex_config_toml(h.mcp_config_path, str(state.bridge_bin), hub_url, agent.token_value, default_project)
            else:
                bak = None
            bak_note = f" (backup: {bak.name})" if bak else ""
            ui.ok(f"Wired {h.name} MCP config at {_tilde_path(h.mcp_config_path)}{bak_note}")
        except Exception as exc:  # noqa: BLE001
            ui.warn(f"Could not auto-patch {h.mcp_config_path}: {exc} — you can copy the snippet from Settings → Connect MCP.")

    # ── Step 6: Write & validate dispatch.toml ────────────────────────────────
    ui.step(6, total_steps, "Write Auto-Routing Dispatcher config", "Maps projects and agents to isolated worktree sessions")

    dispatch_path = data_dir / "dispatch.toml"
    dispatch_toml = render_dispatch_toml(hub_url, state.operator_token_file, state.projects, state.agents)
    if dry_run:
        ui.info(f"[dry-run] Would write {_tilde_path(dispatch_path)} ({len(dispatch_toml.splitlines())} lines)")
    else:
        bak = _backup_if_exists(dispatch_path)
        _write_secure(dispatch_path, dispatch_toml, mode=0o600)
        ui.ok(f"Wrote {_tilde_path(dispatch_path)}" + (f" (backed up previous to {bak.name})" if bak else ""))
        val_proc = ui.run_step(
            "Validating dispatch.toml",
            [str(state.bridge_bin), "dispatch", "--config", str(dispatch_path), "--dry-run", "--once"],
            dry_run=dry_run,
        )
        if val_proc.returncode != 0:
            ui.warn("dispatch.toml dry-run note: once the Hub starts in Step 8, auto-routing will connect automatically.")

    # ── Step 7: Optional integrations (Tailscale, Discord, iOS Push) ──────────
    ui.step(7, total_steps, "Optional extras & remote access", "Skip anything you don't need — you can always add these later")

    extras = ui.select_many(
        "Which optional integrations would you like to configure now?",
        [
            Choice("tailscale", "Remote HTTPS via Tailscale", "Access Bridge securely from your iPhone or laptop anywhere", checked=bool(ts_bin and not args.non_interactive)),
            Choice("discord", "Discord Channel Mirroring", "Mirror chat & reviews with a Discord server", checked=False),
            Choice("apns", "iOS Lock-Screen Push Notifications (APNs)", "Requires an Apple Developer .p8 key", checked=False),
        ],
    )

    if "tailscale" in extras:
        if not ts_bin:
            ui.warn("Tailscale CLI not found. Install from https://tailscale.com and run: tailscale serve --bg " + hub_url)
        else:
            proc = ui.run_step(
                f"Exposing {hub_url} privately on your tailnet (tailscale serve)",
                [ts_bin, "serve", "--bg", hub_url],
                dry_run=dry_run,
            )
            if proc.returncode == 0 and not dry_run:
                state.tailscale_url = detect_tailscale_https_url()
                if state.tailscale_url:
                    ui.ok(f"Private HTTPS URL ready: {state.tailscale_url}")

    if "discord" in extras:
        token = ui.ask_secret("Discord Bot Token", help_text="Stored strictly in ~/.local/share/bridge/.env (chmod 600).")
        if token:
            state.env_vars["BRIDGE_DISCORD_BOT_TOKEN"] = token
            ui.ok("Saved Discord Bot Token to .env")

    if "apns" in extras:
        p8_raw = ui.ask_text("Path to Apple APNs .p8 key file", default=str(data_dir / "apns.p8"))
        key_id = ui.ask_text("10-character Apple APNs Key ID", default="")
        team_id = ui.ask_text("10-character Apple Developer Team ID", default="")
        if p8_raw and key_id and team_id:
            p8_path = Path(p8_raw).expanduser().resolve()
            state.env_vars["BRIDGE_APNS_KEY_PATH"] = str(p8_path)
            state.env_vars["BRIDGE_APNS_KEY_ID"] = key_id
            state.env_vars["BRIDGE_APNS_TEAM_ID"] = team_id
            ui.ok("Configured APNs lock-screen push notifications in .env")

    if state.env_vars and not dry_run:
        update_env_file(data_dir / ".env", state.env_vars)

    # ── Step 8: Background service & start Hub ────────────────────────────────
    ui.step(8, total_steps, "Start Bridge in the background", "Runs quietly on localhost and stays ready whenever you are")

    extra_path_dirs = [str(Path(a.binary).parent) for a in state.agents if a.binary]
    extra_path_dirs.append(str(state.bin_dir))
    run_script = data_dir / "run-hub.sh"
    script_body = render_run_hub_sh(
        state.bridge_bin,
        data_dir,
        state.port,
        default_project,
        state.github_sync_secs,
        extra_path_dirs,
    )
    if not dry_run:
        _write_secure(run_script, script_body, mode=0o700)
        ui.ok(f"Generated launcher script {_tilde_path(run_script)}")

    sys_os = platform.system()
    if sys_os == "Darwin":
        svc_choices = [
            Choice("service", "Install macOS LaunchAgent (Recommended)", "Starts Bridge automatically when you log in"),
            Choice("bg", "Start for this session only", "Runs in background without LaunchAgent"),
            Choice("skip", "Don't start yet", "Run manually later via ~/.local/share/bridge/run-hub.sh"),
        ]
    elif sys_os == "Linux":
        svc_choices = [
            Choice("service", "Install systemd user service (Recommended)", "Starts Bridge automatically on boot/login"),
            Choice("bg", "Start for this session only", "Runs in background without systemd"),
            Choice("skip", "Don't start yet", "Run manually later via ~/.local/share/bridge/run-hub.sh"),
        ]
    else:
        svc_choices = [
            Choice("bg", "Start for this session", "Runs Bridge Hub in background"),
            Choice("skip", "Don't start yet", ""),
        ]

    start_mode = "skip" if args.non_interactive else ui.select_one("How would you like to run Bridge Hub?", svc_choices, default_index=0)

    hub_healthy = False
    if start_mode == "service" and sys_os == "Darwin":
        label, plist_path = find_existing_launchd_plist()
        plist_xml = render_launchd_plist(label, run_script, data_dir)
        if not dry_run:
            _write_secure(plist_path, plist_xml, mode=0o644)
            uid = os.getuid()
            subprocess.run(["launchctl", "bootout", f"gui/{uid}/{label}"], capture_output=True, check=False)
            boot = subprocess.run(["launchctl", "bootstrap", f"gui/{uid}", str(plist_path)], capture_output=True, text=True, check=False)
            if boot.returncode != 0:
                subprocess.run(["launchctl", "kickstart", "-k", f"gui/{uid}/{label}"], capture_output=True, check=False)
            hub_healthy = wait_for_health(hub_url)
            if hub_healthy:
                ui.ok(f"Bridge LaunchAgent ({label}) is live at {hub_url}")
            else:
                ui.warn(f"Hub is starting — check logs at {_tilde_path(data_dir / 'server.log')}")
        else:
            ui.info(f"[dry-run] Would install LaunchAgent {label} at {plist_path}")
    elif start_mode == "service" and sys_os == "Linux":
        unit_path = Path.home() / ".config" / "systemd" / "user" / "bridge-hub.service"
        if not dry_run:
            _write_secure(unit_path, render_systemd_unit(run_script, data_dir), mode=0o644)
            ui.run_step("Reloading systemd user daemon", ["systemctl", "--user", "daemon-reload"])
            ui.run_step("Enabling & starting bridge-hub.service", ["systemctl", "--user", "enable", "--now", "bridge-hub.service"])
            hub_healthy = wait_for_health(hub_url)
            if hub_healthy:
                ui.ok(f"Bridge systemd service is live at {hub_url}")
        else:
            ui.info(f"[dry-run] Would install systemd unit at {unit_path}")
    elif start_mode == "bg" and not dry_run:
        log_f = open(data_dir / "server.log", "a", encoding="utf-8")
        subprocess.Popen([str(run_script)], stdout=log_f, stderr=log_f, start_new_session=True)
        hub_healthy = wait_for_health(hub_url)
        if hub_healthy:
            ui.ok(f"Bridge Hub is live at {hub_url}")
        else:
            ui.warn(f"Hub did not respond yet — check {_tilde_path(data_dir / 'server.log')}")

    if hub_healthy and not dry_run:
        for proj in state.projects:
            if proj.auto_merge:
                if patch_project_auto_merge(hub_url, state.operator_token_value, proj.slug, True):
                    ui.ok(f"Enabled Auto-Merge on project '{proj.slug}'")
        ui.run_step("Running `bridge doctor` health check", [str(state.bridge_bin), "doctor", "--db", str(db_path)])

    # ── Step 9: Web & Native iOS App ──────────────────────────────────────────
    ui.step(9, total_steps, "Open the Web & iOS App", "Monitor runs, approve decisions, and chat from anywhere")

    if hub_healthy and not dry_run and not args.non_interactive:
        if ui.ask_confirm(f"Open Bridge Web ({hub_url}) in your browser now?", default=True):
            webbrowser.open(hub_url)

    app_dir = repo_root / "app"
    if not args.non_interactive and app_dir.is_dir():
        mobile_choices = [
            Choice("skip", "I'll set up mobile later (use Web for now)", "You can re-run ./install.sh anytime"),
            Choice("expo", "Launch Expo Go dev server", "Scan a QR code with the Expo Go app on iPhone or Android"),
        ]
        if sys_os == "Darwin" and xcode_bin and (app_dir / "ios" / "Bridge.xcworkspace").exists():
            mobile_choices.insert(
                0,
                Choice("ios_device", "Build & install native iOS app directly to a connected iPhone", "Requires Xcode + iPhone plugged in via USB or local Wi-Fi"),
            )

        mobile_mode = ui.select_one("Want to set up the mobile app right now?", mobile_choices, default_index=len(mobile_choices) - 1)
        if mobile_mode == "ios_device" and not dry_run:
            iphones = detect_connected_iphones()
            if not iphones:
                ui.warn("No connected iPhone detected. Plug in your iPhone, unlock it, and run:")
                ui.note(f"  cd {app_dir} && npx expo run:ios --device --configuration Release")
            else:
                if len(iphones) == 1:
                    udid, dev_name = iphones[0]
                    ui.info(f"Found iPhone: {dev_name} ({udid})")
                else:
                    udid = ui.select_one(
                        "Select target iPhone",
                        [Choice(u, n, u) for u, n in iphones],
                        default_index=0,
                    )
                    dev_name = next(n for u, n in iphones if u == udid)
                if not (app_dir / "node_modules").exists() and npm_bin:
                    ui.run_step("Installing app dependencies (npm install)", [npm_bin, "install"], cwd=app_dir)
                build_res = ui.run_step(
                    f"Building native iOS Release app for {dev_name}",
                    [
                        "xcodebuild",
                        "-workspace",
                        "ios/Bridge.xcworkspace",
                        "-scheme",
                        "Bridge",
                        "-configuration",
                        "Release",
                        "-destination",
                        f"id={udid}",
                        "-derivedDataPath",
                        "ios/build",
                        "-allowProvisioningUpdates",
                        "build",
                    ],
                    cwd=app_dir,
                )
                if build_res.returncode == 0:
                    ui.run_step(
                        f"Installing Bridge onto {dev_name}",
                        [
                            "xcrun",
                            "devicectl",
                            "device",
                            "install",
                            "app",
                            "--device",
                            udid,
                            "ios/build/Build/Products/Release-iphoneos/Bridge.app",
                        ],
                        cwd=app_dir,
                    )
        elif mobile_mode == "expo" and not dry_run:
            ui.info("Run these two commands in a terminal to scan the QR code in Expo Go:")
            ui.note(f"  cd {app_dir}")
            ui.note("  npm install && npx expo start")

    # ── Final summary card ────────────────────────────────────────────────────
    a = ui.ansi
    server_log = _tilde_path(data_dir / "server.log")
    copy_cmd = f"pbcopy < {_tilde_path(state.operator_token_file)}" if sys_os == "Darwin" else f"cat {_tilde_path(state.operator_token_file)}"
    summary = [
        f"{a.bold('Local Web UI:')}    {a.bright_cyan(hub_url)}",
    ]
    if state.tailscale_url:
        summary.append(f"{a.bold('Private HTTPS:')}   {a.bright_cyan(state.tailscale_url)}  {a.dim('(use this URL on iPhone)')}")
    summary.extend(
        [
            f"{a.bold('Projects:')}        {', '.join(f'{p.name} ({p.slug})' for p in state.projects) or 'none'}",
            f"{a.bold('Agents:')}          {', '.join(f'{ag.display_name} (@{ag.agent_id})' for ag in state.agents) or 'none'}",
            f"{a.bold('Sign-in token:')}   {a.dim(_tilde_path(state.operator_token_file))}  {a.dim('(chmod 600, never printed)')}",
            "",
            f"{a.bold('Quick sign-in:')}   Copy your token without showing it on screen:",
            f"                   {a.cyan(copy_cmd)}",
            f"{a.bold('Health & logs:')}   {a.dim('bridge doctor')}   ·   {a.dim(f'tail -f {server_log}')}",
            f"{a.bold('Re-run anytime:')}  {a.dim('./install.sh')} to add more projects, agents, or mobile push",
        ]
    )
    ui.card("Bridge Setup Complete", summary)
    return 0


def build_arg_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="install.sh",
        description="Bridge — Interactive End-to-End Setup Wizard",
    )
    p.add_argument("--repo", default=str(SCRIPT_DIR.parent), help="Path to Bridge repository checkout")
    p.add_argument("--data-dir", default=str(DEFAULT_DATA_DIR), help="Directory for SQLite DB, tokens, and dispatch.toml")
    p.add_argument("--bin-dir", default=str(DEFAULT_BIN_DIR), help="Directory to install the `bridge` binary")
    p.add_argument("--port", type=int, default=DEFAULT_PORT, help="Local Hub port (default: 7777)")
    p.add_argument("--skip-build", action="store_true", help="Reuse an already-installed `bridge` binary")
    p.add_argument("--non-interactive", action="store_true", help="Accept defaults without prompting (great for CI / scripts)")
    p.add_argument("--dry-run", action="store_true", help="Show every planned step without modifying files, tokens, or services")
    return p


def main(argv: list[str] | None = None) -> int:
    parser = build_arg_parser()
    args = parser.parse_args(argv)
    try:
        return run_wizard(args)
    except KeyboardInterrupt:
        print("\nSetup cancelled.")
        return 130


if __name__ == "__main__":
    raise SystemExit(main())
