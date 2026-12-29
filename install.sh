#!/usr/bin/env bash
# Bridge — Interactive End-to-End Setup Wizard
#
# Run from a local checkout:
#   ./install.sh
#
# Or run directly without cloning first:
#   curl -fsSL https://raw.githubusercontent.com/Zane-/bridge/main/install.sh | bash
set -euo pipefail

REPO_URL="${BRIDGE_REPO_URL:-https://github.com/Zane-/bridge.git}"
DEFAULT_CLONE_DIR="${BRIDGE_INSTALL_SRC:-$HOME/.local/src/bridge}"

say() { printf '\033[1;36m▸\033[0m %s\n' "$*"; }
err() { printf '\033[1;31m✗\033[0m %s\n' "$*" >&2; }

if ! command -v python3 >/dev/null 2>&1; then
  err "Python 3 is required to run the Bridge installer."
  err "Install Python 3 (e.g. 'brew install python' on macOS or 'apt install python3' on Linux) and try again."
  exit 1
fi

SCRIPT_DIR=""
if [[ -n "${BASH_SOURCE[0]:-}" ]] && [[ -f "${BASH_SOURCE[0]}" ]]; then
  SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
fi

if [[ -n "$SCRIPT_DIR" ]] && [[ -f "$SCRIPT_DIR/scripts/setup.py" ]] && [[ -f "$SCRIPT_DIR/Cargo.toml" ]]; then
  REPO_ROOT="$SCRIPT_DIR"
elif [[ -f "./scripts/setup.py" ]] && [[ -f "./Cargo.toml" ]]; then
  REPO_ROOT="$(pwd)"
else
  if ! command -v git >/dev/null 2>&1; then
    err "git is required to clone Bridge. Install git and re-run."
    exit 1
  fi
  if [[ -d "$DEFAULT_CLONE_DIR/.git" ]]; then
    say "Updating existing Bridge checkout at $DEFAULT_CLONE_DIR..."
    # app/dist used to be tracked. A local rebuild of it holds only build output, but would block the pull.
    if git -C "$DEFAULT_CLONE_DIR" ls-files --error-unmatch app/dist/index.html >/dev/null 2>&1; then
      git -C "$DEFAULT_CLONE_DIR" checkout -q HEAD -- app/dist || true
    fi
    if ! git -C "$DEFAULT_CLONE_DIR" pull --ff-only origin main; then
      err "Could not update $DEFAULT_CLONE_DIR, so setup will use the older copy already there."
      err "Fix the git error above (or move that folder aside) and re-run to install the latest version."
    fi
  else
    say "Cloning Bridge into $DEFAULT_CLONE_DIR..."
    mkdir -p "$(dirname "$DEFAULT_CLONE_DIR")"
    git clone --depth 1 "$REPO_URL" "$DEFAULT_CLONE_DIR"
  fi
  REPO_ROOT="$DEFAULT_CLONE_DIR"
fi

# When piped through `curl ... | bash`, re-attach /dev/tty so arrow-key menus work cleanly.
if [[ ! -t 0 ]] && [[ -r /dev/tty ]]; then
  exec python3 "$REPO_ROOT/scripts/setup.py" --repo "$REPO_ROOT" "$@" </dev/tty
else
  exec python3 "$REPO_ROOT/scripts/setup.py" --repo "$REPO_ROOT" "$@"
fi
