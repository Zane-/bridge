"""Hermetic unit tests for the Bridge interactive E2E setup wizard (`scripts/setup.py`)."""

from __future__ import annotations

import json
import os
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import setup as bridge_setup


class SetupHelperTests(unittest.TestCase):
    def test_slugify(self) -> None:
        self.assertEqual(bridge_setup.slugify("My Cool App!"), "my-cool-app")
        self.assertEqual(bridge_setup.slugify("  Orbit_KV  "), "orbit_kv")
        self.assertEqual(bridge_setup.slugify("///"), "my-project")

    def test_parse_github_remote(self) -> None:
        self.assertEqual(
            bridge_setup.parse_github_remote("git@github.com:acme/orbit.git"),
            "acme/orbit",
        )
        self.assertEqual(
            bridge_setup.parse_github_remote("https://github.com/acme/orbit.git"),
            "acme/orbit",
        )
        self.assertEqual(
            bridge_setup.parse_github_remote("https://github.com/acme/orbit/"),
            "acme/orbit",
        )
        self.assertEqual(
            bridge_setup.parse_github_remote("ssh://git@github.com/acme/orbit.git"),
            "acme/orbit",
        )
        self.assertEqual(bridge_setup.parse_github_remote("https://gitlab.com/a/b"), "")

    def test_parse_token_from_cli_output(self) -> None:
        sample = (
            "Token created (save this secret now):\n"
            "  id:      tok_123\n"
            "  agent:   alex\n"
            "  token:   brg_secret_abc123\n"
        )
        self.assertEqual(bridge_setup.parse_token_from_cli_output(sample), "brg_secret_abc123")

    def test_render_dispatch_toml_and_validate_with_fields(self) -> None:
        projects = [
            bridge_setup.ProjectSetup(
                slug="orbit",
                name="Orbit",
                cwd=Path("/tmp/orbit"),
                dispatch_enabled=True,
                allow_agent_worktree_edit=True,
                allow_approval_gated_merge=True,
                lead_agent="claude-dev",
            )
        ]
        agents = [
            bridge_setup.AgentSetup(
                agent_id="claude-dev",
                display_name="Claude",
                harness_key="claude",
                runtime="claude",
                binary="/usr/local/bin/claude",
                token_file=Path("/tmp/claude.token"),
                token_value="brg_test_1",
                dispatch_enabled=True,
                permission_profile="worktree_edit",
            ),
            bridge_setup.AgentSetup(
                agent_id="codex-dev",
                display_name="Codex",
                harness_key="codex",
                runtime=None,  # MCP-only, should not emit [[agents]] block
                binary="/usr/local/bin/codex",
                token_file=Path("/tmp/codex.token"),
                token_value="brg_test_2",
                dispatch_enabled=False,
            ),
        ]
        rendered = bridge_setup.render_dispatch_toml(
            "http://127.0.0.1:7777",
            Path("/tmp/admin.token"),
            projects,
            agents,
        )
        self.assertIn("enabled = true", rendered)
        self.assertIn("[projects.orbit]", rendered)
        self.assertIn('lead_agent = "claude-dev"', rendered)
        self.assertIn('agent_id = "claude-dev"', rendered)
        self.assertIn('runtime = "claude"', rendered)
        self.assertNotIn("codex-dev", rendered)

    def test_patch_claude_mcp_json_preserves_existing_keys_and_backups(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            cfg = Path(tmp) / ".claude.json"
            cfg.write_text(json.dumps({"theme": "dark", "mcpServers": {"other": {"type": "http"}}}), encoding="utf-8")
            bak = bridge_setup.patch_claude_mcp_json(cfg, "http://127.0.0.1:7777/", "brg_tok")
            self.assertIsNotNone(bak)
            assert bak is not None
            self.assertTrue(bak.exists())
            parsed = json.loads(cfg.read_text(encoding="utf-8"))
            self.assertEqual(parsed["theme"], "dark")
            self.assertIn("other", parsed["mcpServers"])
            self.assertEqual(parsed["mcpServers"]["bridge"]["url"], "http://127.0.0.1:7777/mcp")
            self.assertEqual(
                parsed["mcpServers"]["bridge"]["headers"]["Authorization"],
                "Bearer brg_tok",
            )
            self.assertEqual(stat.S_IMODE(cfg.stat().st_mode), 0o600)

    def test_patch_antigravity_mcp_json(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            cfg = Path(tmp) / "mcp_config.json"
            bridge_setup.patch_antigravity_mcp_json(
                cfg, "/home/u/.cargo/bin/bridge", "http://127.0.0.1:7777", "brg_agy", "orbit"
            )
            parsed = json.loads(cfg.read_text(encoding="utf-8"))
            entry = parsed["mcpServers"]["bridge"]
            self.assertEqual(entry["command"], "/home/u/.cargo/bin/bridge")
            self.assertEqual(entry["args"], ["mcp-stdio", "--hub", "http://127.0.0.1:7777"])
            self.assertEqual(entry["env"]["BRIDGE_TOKEN"], "brg_agy")
            self.assertEqual(entry["env"]["BRIDGE_PROJECT"], "orbit")

    def test_patch_codex_config_toml_idempotent(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            cfg = Path(tmp) / "config.toml"
            cfg.write_text('model = "gpt-5"\n', encoding="utf-8")
            bridge_setup.patch_codex_config_toml(cfg, "bridge", "http://127.0.0.1:7777", "brg_1", "orbit")
            bridge_setup.patch_codex_config_toml(cfg, "bridge", "http://127.0.0.1:7777", "brg_2", "orbit")
            content = cfg.read_text(encoding="utf-8")
            self.assertIn('model = "gpt-5"', content)
            self.assertEqual(content.count("[mcp_servers.bridge]"), 1)
            self.assertIn('BRIDGE_TOKEN = "brg_2"', content)
            self.assertNotIn("brg_1", content)

    def test_update_env_file_merges_securely(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            env_path = Path(tmp) / ".env"
            env_path.write_text("EXISTING=keep\n", encoding="utf-8")
            bridge_setup.update_env_file(env_path, {"BRIDGE_APNS_KEY_ID": "ABC1234567"})
            text = env_path.read_text(encoding="utf-8")
            self.assertIn("EXISTING=keep", text)
            self.assertIn("BRIDGE_APNS_KEY_ID=ABC1234567", text)
            self.assertEqual(stat.S_IMODE(env_path.stat().st_mode), 0o600)

    def test_render_launch_artifacts(self) -> None:
        sh = bridge_setup.render_run_hub_sh(
            Path("/usr/local/bin/bridge"),
            Path("/tmp/bridge-data"),
            7777,
            "orbit",
            120,
            ["/opt/custom/bin"],
        )
        self.assertIn('exec "/usr/local/bin/bridge" serve', sh)
        self.assertIn('--default-project "orbit"', sh)
        self.assertNotIn("--config", sh)

        # A hand-written hub.toml (voice calls live there) survives running setup again.
        with tempfile.TemporaryDirectory() as tmp:
            (Path(tmp) / "hub.toml").write_text("[voice]\n", encoding="utf-8")
            sh = bridge_setup.render_run_hub_sh(Path("/usr/local/bin/bridge"), Path(tmp), 7777, "", 120, [])
            self.assertIn(f'--config "{Path(tmp) / "hub.toml"}"', sh)
        plist = bridge_setup.render_launchd_plist("io.bridge.hub", Path("/tmp/run-hub.sh"), Path("/tmp/bridge-data"))
        self.assertIn("<string>io.bridge.hub</string>", plist)
        unit = bridge_setup.render_systemd_unit(Path("/tmp/run-hub.sh"), Path("/tmp/bridge-data"))
        self.assertIn("ExecStart=/tmp/run-hub.sh", unit)

    def test_cli_help_and_dry_run(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            proc = subprocess.run(
                [
                    sys.executable,
                    str(SCRIPT_DIR / "setup.py"),
                    "--non-interactive",
                    "--dry-run",
                    "--skip-build",
                    "--data-dir",
                    str(Path(tmp) / "data"),
                    "--bin-dir",
                    str(Path(tmp) / "bin"),
                ],
                text=True,
                capture_output=True,
                check=False,
            )
            self.assertEqual(proc.returncode, 0, msg=proc.stderr + proc.stdout)
            self.assertIn("Bridge Setup Complete", proc.stdout)
            self.assertNotIn("brg_dry_run_admin_token", proc.stdout)


if __name__ == "__main__":
    unittest.main()
