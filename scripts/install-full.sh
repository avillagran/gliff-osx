#!/usr/bin/env bash
set -euo pipefail

# Full-fork macOS installer for Gliff:
# - Installs ONE unified Developer-ID-signed `/Applications/Gliff.app` containing:
#   * Native macOS server (`gliff-osx`) with menu bar tray, LaunchAgent, `--control`
#     edge-control receiver, and `use-as-screen` viewer relay
#   * Full-fork GTK4 client (`gliff`) with native macOS edge control (`CGEventTap`),
#     hide-to-tray menu, Cmd+Space/system shortcut capture, `--stdio --fullscreen`,
#     automatic SSH credential saving, and multi-monitor picker
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/avillagran/gliff-osx/main/scripts/install-full.sh | bash
#   curl -fsSL https://raw.githubusercontent.com/avillagran/gliff-osx/main/scripts/install-full.sh | bash -s -- --with-cua --allow-cua
#
# Every argument (including the CUA options --with-cua, --allow-cua and
# --cua-permission-mode MODE) is passed through to install.sh.

SCRIPT_DIR=$(CDPATH= cd -P -- "$(dirname -- "${BASH_SOURCE[0]:-$0}")" 2>/dev/null && pwd || true)
if (($# > 0)); then
    if [[ -n "$SCRIPT_DIR" && -f "$SCRIPT_DIR/install.sh" ]]; then
        exec bash "$SCRIPT_DIR/install.sh" --full "$@"
    fi
    curl -fsSL https://raw.githubusercontent.com/avillagran/gliff-osx/main/scripts/install.sh | bash -s -- --full "$@"
else
    if [[ -n "$SCRIPT_DIR" && -f "$SCRIPT_DIR/install.sh" ]]; then
        exec bash "$SCRIPT_DIR/install.sh" --full
    fi
    curl -fsSL https://raw.githubusercontent.com/avillagran/gliff-osx/main/scripts/install.sh | bash -s -- --full
fi
