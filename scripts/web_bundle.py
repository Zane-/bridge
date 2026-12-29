#!/usr/bin/env python3
"""Puts the web app that matches this checkout in `app/dist`, ready to be compiled into Bridge.

CI builds the web app for each change to `app/` on main and publishes it on the repository's
`web-bundles` release, named after git's fingerprint of the `app` folder. This script reuses
`app/dist` if it already matches, downloads the matching bundle, or builds it with Node.

    python3 scripts/web_bundle.py           # reuse, download, or build if there is no other way
    python3 scripts/web_bundle.py --build   # always build with Node
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path, PurePosixPath

STAMP = "web-bundle.json"
WORKFLOW = ".github/workflows/web-bundle.yml"
WAIT_SECONDS = 300
POLL_SECONDS = 15
# A bundle for an older commit is either published already or was never going to be.
RECENT_SECONDS = 3600


class BundleError(Exception):
    """Something the person running this has to act on."""


class NotPublished(Exception):
    """GitHub has no bundle for this version of the app."""


def run(cmd: list[str], cwd: Path) -> subprocess.CompletedProcess[str]:
    return subprocess.run(cmd, cwd=cwd, text=True, capture_output=True, check=False)


def git(repo: Path, *args: str) -> str | None:
    """Output of a git command, or None if it failed (no git, or not a git checkout)."""
    try:
        proc = run(["git", *args], repo)
    except OSError:
        return None
    return proc.stdout.strip() if proc.returncode == 0 else None


def app_tree(repo: Path) -> str | None:
    """Git's fingerprint of the committed `app` folder, or None if the app has local changes."""
    tree = git(repo, "rev-parse", "HEAD:app")
    # node_modules can be a link in an agent's worktree, which .gitignore does not match.
    changes = git(
        repo, "status", "--porcelain", "--untracked-files=all", "--", "app", ":!app/node_modules"
    )
    return tree if tree and changes == "" else None


def github_slug(repo: Path) -> str | None:
    url = git(repo, "remote", "get-url", "origin") or ""
    match = re.fullmatch(
        r"(?:https?://(?:[^@/\s]+@)?|git@|ssh://git@)github\.com[:/]([\w.-]+/[\w.-]+?)(?:\.git)?/?",
        url,
    )
    return match.group(1) if match else None


def is_current(dist: Path, tree: str) -> bool:
    try:
        stamp = json.loads((dist / STAMP).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return False
    return (
        isinstance(stamp, dict)
        and stamp.get("app_tree") == tree
        and (dist / "index.html").is_file()
    )


def fetch(url: str, dest: Path) -> None:
    """Downloads `url`. Prefers curl: some macOS Pythons come without any trusted certificates."""
    if shutil.which("curl"):
        proc = run(
            ["curl", "-sSL", "--fail", "--proto", "=https", "--retry", "2", "--max-time", "120",
             "-o", str(dest), "-w", "%{http_code}", url],
            dest.parent,
        )
        if proc.returncode == 0:
            return
        if proc.stdout.strip() == "404":
            raise NotPublished
        raise BundleError(f"Could not download the web app from GitHub: {proc.stderr.strip()}")
    try:
        with urllib.request.urlopen(url, timeout=60) as resp, dest.open("wb") as out:
            shutil.copyfileobj(resp, out)
    except urllib.error.HTTPError as err:
        if err.code == 404:
            raise NotPublished from err
        raise BundleError(f"Could not download the web app from GitHub: {err}") from err
    except OSError as err:
        raise BundleError(f"Could not download the web app from GitHub: {err}") from err


def verify(archive: Path, slug: str) -> bool:
    """Checks that this repository's workflow built the file on main.

    Anyone with write access can replace a release file, so a checksum next to it proves
    nothing. Returns False when the GitHub CLI can't check, and raises when the check fails.
    """
    if not shutil.which("gh"):
        return False
    cwd = archive.parent
    if "--source-ref" not in run(["gh", "attestation", "verify", "--help"], cwd).stdout:
        return False
    if run(["gh", "auth", "status", "--hostname", "github.com"], cwd).returncode != 0:
        return False
    proc = run(
        ["gh", "attestation", "verify", str(archive), "--repo", slug,
         "--signer-workflow", f"{slug}/{WORKFLOW}", "--source-ref", "refs/heads/main"],
        cwd,
    )
    if proc.returncode != 0:
        detail = (proc.stderr or proc.stdout).strip()
        raise BundleError(
            "The signature check on the downloaded web app did not pass, so it was not used. "
            f"To build it with Node instead, run: python3 scripts/web_bundle.py --build\n{detail}"
        )
    return True


def unpack(archive: Path, dest: Path, tree: str) -> None:
    """Unpacks regular files only, so a bad archive can't write outside `dest`."""
    try:
        with tarfile.open(archive, "r:gz") as tar:
            for member in tar:
                path = PurePosixPath(member.name)
                if member.isdir():
                    continue
                source = tar.extractfile(member) if member.isfile() else None
                if source is None or path.is_absolute() or ".." in path.parts:
                    raise BundleError(f"The downloaded web app has an unexpected entry: {member.name}")
                target = dest / path
                target.parent.mkdir(parents=True, exist_ok=True)
                # Written fresh, not with the archive's old dates, so cargo sees that it changed.
                with target.open("wb") as out:
                    shutil.copyfileobj(source, out)
    except (tarfile.TarError, EOFError, OSError) as err:
        raise BundleError(f"The downloaded web app could not be unpacked: {err}") from err
    if not is_current(dest, tree):
        raise BundleError("The downloaded web app was built from different app code, so it was not used.")


def download(repo: Path, slug: str, tree: str) -> str:
    app = repo / "app"
    name = f"web-{tree}.tar.gz"
    with tempfile.TemporaryDirectory(prefix=".dist-", dir=app) as tmp:
        archive = Path(tmp) / name
        fetch(f"https://github.com/{slug}/releases/download/web-bundles/{name}", archive)
        verified = verify(archive, slug)
        fresh = Path(tmp) / "dist"
        fresh.mkdir()
        unpack(archive, fresh, tree)
        dist = app / "dist"
        if dist.exists():
            dist.rename(Path(tmp) / "old")
        fresh.rename(dist)
    if verified:
        return "Downloaded the web app and verified who built it."
    return "Downloaded the web app. Its signature was not checked: that needs a signed-in GitHub CLI (gh)."


def node_problem() -> str | None:
    """Why Node can't build the app here, or None if it can."""
    if not shutil.which("node") or not shutil.which("npm"):
        return "Node.js is not installed"
    version = run(["node", "--version"], Path.cwd()).stdout.strip()
    match = re.match(r"v(\d+)\.(\d+)", version)
    major, minor = (int(match.group(1)), int(match.group(2))) if match else (0, 0)
    # What Expo and React Native accept, from their package.json files.
    if major >= 26 or (major == 24 and minor >= 3) or (major == 22 and minor >= 13):
        return None
    return f"Node.js {version} can't build the app (use 24.3 or newer in the 24 series)"


def build(repo: Path) -> str:
    problem = node_problem()
    if problem:
        raise BundleError(f"The web app has to be built here, but {problem}.")
    app = repo / "app"
    modules = app / "node_modules"
    installed = modules / ".package-lock.json"
    lock = app / "package-lock.json"
    # A linked node_modules belongs to another checkout, so leave it as it is.
    if not modules.is_symlink() and not (
        installed.is_file() and installed.stat().st_mtime >= lock.stat().st_mtime
    ):
        proc = run(["npm", "ci", "--no-audit", "--no-fund"], app)
        if proc.returncode != 0:
            raise BundleError(f"npm ci failed:\n{(proc.stderr or proc.stdout).strip()}")
    proc = run(["npm", "run", "export:web"], app)
    dist = app / "dist"
    if proc.returncode != 0 or not (dist / "index.html").is_file():
        raise BundleError(f"Building the web app failed:\n{(proc.stderr or proc.stdout).strip()}")
    tree = app_tree(repo)
    if tree:
        (dist / STAMP).write_text(json.dumps({"app_tree": tree}) + "\n", encoding="utf-8")
    else:
        (dist / STAMP).unlink(missing_ok=True)
    return "Built the web app with Node."


def may_be_publishing(repo: Path) -> bool:
    """Whether CI could still be building this commit: it is on main, and recent."""
    if git(repo, "merge-base", "--is-ancestor", "HEAD", "origin/main") is None:
        return False
    committed = git(repo, "log", "-1", "--format=%ct") or ""
    return committed.isdigit() and time.time() - int(committed) < RECENT_SECONDS


def prepare(repo: Path, force_build: bool = False) -> str:
    if force_build:
        return build(repo)
    tree = app_tree(repo)
    if tree is None:
        # Local changes to the app, or not a git checkout: no published bundle can match.
        return build(repo)
    if is_current(repo / "app" / "dist", tree):
        return "The web app is already up to date."

    slug = github_slug(repo)
    reason = "this repository is not on GitHub, so there is no web app to download"
    if slug:
        deadline = time.monotonic() + WAIT_SECONDS
        waiting = False
        while True:
            try:
                return download(repo, slug, tree)
            except NotPublished:
                reason = f"{slug} has not published a web app for this version"
                if node_problem() is None or not may_be_publishing(repo):
                    break
                if time.monotonic() >= deadline:
                    raise BundleError(
                        "GitHub is still building the web app for this version. "
                        "Try again in a few minutes, or install Node.js 24 to build it here."
                    ) from None
                if not waiting:
                    print("Waiting for GitHub to finish building the web app...", file=sys.stderr)
                    waiting = True
                time.sleep(POLL_SECONDS)
    if node_problem() is None:
        return build(repo)
    raise BundleError(f"{reason[0].upper()}{reason[1:]}. Install Node.js 24 to build it here, then try again.")


def main() -> int:
    parser = argparse.ArgumentParser(description="Get the web app that matches this checkout.")
    parser.add_argument("--build", action="store_true", help="always build it with Node")
    args = parser.parse_args()
    try:
        print(prepare(Path(__file__).resolve().parent.parent, args.build))
    except BundleError as err:
        print(err, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
