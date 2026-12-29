"""Tests for `scripts/web_bundle.py`, with stand-ins for curl, gh, node and npm and no network."""

from __future__ import annotations

import io
import json
import os
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest import mock

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import web_bundle

CURL = """#!/bin/sh
while [ $# -gt 0 ]; do
  [ "$1" = "-o" ] && out="$2"
  url="$1"
  shift
done
file="$FAKE_RELEASE/$(basename "$url")"
if [ -f "$file" ]; then cp "$file" "$out"; printf 200; else printf 404; exit 22; fi
"""
GH = """#!/bin/sh
case "$*" in
  *--help*) echo "--source-ref" ;;
  "auth status"*) exit "${FAKE_GH_AUTH:-0}" ;;
  "attestation verify"*) echo "$*" >> "$FAKE_RELEASE/gh.log"; exit "${FAKE_GH_VERIFY:-0}" ;;
esac
"""
NODE = "#!/bin/sh\necho ${FAKE_NODE:-v24.5.0}\n"
NPM = """#!/bin/sh
if [ "$1" = ci ]; then mkdir -p node_modules && touch node_modules/.package-lock.json
else mkdir -p dist && echo built > dist/index.html; fi
"""


class WebBundleTests(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        self.repo, self.release, self.bin = root / "repo", root / "release", root / "bin"
        self.dist = self.repo / "app" / "dist"
        for folder in (self.repo / "app", self.release, self.bin):
            folder.mkdir(parents=True)
        for name in ("git", "sh", "cp", "basename", "mkdir", "touch"):
            os.symlink(shutil.which(name) or name, self.bin / name)
        self.tool("curl", CURL)
        env = mock.patch.dict(
            os.environ,
            {
                "PATH": str(self.bin),
                "FAKE_RELEASE": str(self.release),
                "GIT_CONFIG_GLOBAL": os.devnull,
                "GIT_CONFIG_SYSTEM": os.devnull,
            },
        )
        env.start()
        self.addCleanup(env.stop)
        (self.repo / ".gitignore").write_text("/app/dist/\n/app/.dist-*\n/app/node_modules/\n")
        (self.repo / "app" / "package-lock.json").write_text("{}")
        self.git("init", "-q", "-b", "main")
        self.git("remote", "add", "origin", "https://github.com/acme/web.git")
        self.commit()
        self.tree = self.git("rev-parse", "HEAD:app")

    def tool(self, name: str, script: str) -> None:
        path = self.bin / name
        path.write_text(script)
        path.chmod(0o755)

    def with_node(self) -> None:
        self.tool("node", NODE)
        self.tool("npm", NPM)

    def git(self, *args: str) -> str:
        cmd = ["git", "-c", "user.name=t", "-c", "user.email=t@example.com", *args]
        return subprocess.run(cmd, cwd=self.repo, check=True, capture_output=True, text=True).stdout.strip()

    def commit(self) -> None:
        self.git("add", "-A")
        self.git("commit", "-qm", "change")
        self.git("update-ref", "refs/remotes/origin/main", "HEAD")

    def publish(self, stamp_tree: str | None = None, extra: str | None = None) -> None:
        files = {
            "./index.html": "published",
            "./web-bundle.json": json.dumps({"app_tree": stamp_tree or self.tree}),
        }
        if extra:
            files[extra] = "x"
        with tarfile.open(self.release / f"web-{self.tree}.tar.gz", "w:gz") as tar:
            for name, text in files.items():
                info = tarfile.TarInfo(name)
                info.size = len(text)
                info.mtime = 1
                tar.addfile(info, io.BytesIO(text.encode()))

    def index(self) -> str:
        return (self.dist / "index.html").read_text().strip()

    def test_downloads_without_node_and_reuses_it(self) -> None:
        self.publish()
        self.dist.mkdir()
        (self.dist / "stale.js").write_text("old")
        self.assertIn("not checked", web_bundle.prepare(self.repo))
        self.assertEqual(self.index(), "published")
        self.assertFalse((self.dist / "stale.js").exists())
        # Old dates would hide the change from cargo.
        self.assertGreater((self.dist / "index.html").stat().st_mtime, 1000)
        self.assertEqual(self.git("status", "--porcelain"), "")
        (self.release / f"web-{self.tree}.tar.gz").unlink()
        self.assertIn("up to date", web_bundle.prepare(self.repo))

    def test_checks_who_built_it_when_gh_is_signed_in(self) -> None:
        self.publish()
        self.tool("gh", GH)
        self.assertIn("verified", web_bundle.prepare(self.repo))
        log = (self.release / "gh.log").read_text()
        self.assertIn("--signer-workflow acme/web/.github/workflows/web-bundle.yml", log)
        self.assertIn("--source-ref refs/heads/main", log)

    def test_refuses_a_bundle_that_fails_the_check(self) -> None:
        self.publish()
        self.tool("gh", GH)
        with mock.patch.dict(os.environ, {"FAKE_GH_VERIFY": "1"}):
            with self.assertRaisesRegex(web_bundle.BundleError, "signature check"):
                web_bundle.prepare(self.repo)
        self.assertFalse(self.dist.exists())

    def test_refuses_a_bundle_of_other_code_or_with_unsafe_paths(self) -> None:
        self.publish(stamp_tree="0" * 40)
        with self.assertRaisesRegex(web_bundle.BundleError, "different app code"):
            web_bundle.prepare(self.repo)
        for bad in ("../escape", "/tmp/escape"):
            self.publish(extra=bad)
            with self.assertRaisesRegex(web_bundle.BundleError, "unexpected entry"):
                web_bundle.prepare(self.repo)
        self.assertFalse((self.repo / "app" / "escape").exists())
        self.assertFalse(self.dist.exists())

    def test_builds_with_node_when_nothing_is_published(self) -> None:
        self.with_node()
        self.assertIn("Built", web_bundle.prepare(self.repo))
        self.assertTrue(web_bundle.is_current(self.dist, self.tree))

    def test_local_app_changes_need_node(self) -> None:
        self.publish()
        web_bundle.prepare(self.repo)
        (self.repo / "app" / "new.ts").write_text("x")
        with self.assertRaisesRegex(web_bundle.BundleError, "Node.js is not installed"):
            web_bundle.prepare(self.repo)
        self.with_node()
        web_bundle.prepare(self.repo)
        self.assertEqual(self.index(), "built")
        # A build of uncommitted code must not pass for the committed version later.
        self.assertFalse((self.dist / web_bundle.STAMP).exists())

    def test_waits_for_a_recent_main_commit_only(self) -> None:
        def publish_late(_seconds: float) -> None:
            self.publish()

        with mock.patch.object(web_bundle.time, "sleep", side_effect=publish_late) as sleep:
            web_bundle.prepare(self.repo)
        self.assertEqual(sleep.call_count, 1)

        (self.repo / "app" / "new.ts").write_text("x")
        self.git("add", "-A")
        self.git("commit", "-qm", "not on main")
        with mock.patch.object(web_bundle.time, "sleep") as sleep:
            with self.assertRaisesRegex(web_bundle.BundleError, "Install Node.js 24"):
                web_bundle.prepare(self.repo)
        sleep.assert_not_called()

    def test_stops_waiting(self) -> None:
        with (
            mock.patch.object(web_bundle, "WAIT_SECONDS", 0),
            self.assertRaisesRegex(web_bundle.BundleError, "still building"),
        ):
            web_bundle.prepare(self.repo)

    def test_unsupported_node_is_named(self) -> None:
        self.with_node()
        with mock.patch.dict(os.environ, {"FAKE_NODE": "v18.0.0"}):
            with self.assertRaisesRegex(web_bundle.BundleError, "v18.0.0"):
                web_bundle.prepare(self.repo, force_build=True)

    def test_github_slug(self) -> None:
        for url, slug in {
            "git@github.com:acme/web.git": "acme/web",
            "ssh://git@github.com/acme/web": "acme/web",
            "https://github.com/acme/web/": "acme/web",
            "https://gitlab.com/acme/web": None,
            "https://github.com.evil.test/acme/web": None,
        }.items():
            self.git("remote", "set-url", "origin", url)
            self.assertEqual(web_bundle.github_slug(self.repo), slug, url)


if __name__ == "__main__":
    unittest.main()
