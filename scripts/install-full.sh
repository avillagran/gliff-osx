#!/usr/bin/env bash
set -euo pipefail

# Full-fork macOS installer for Gliff:
# - Installs GliffOSX.app (native macOS server with menu bar tray, app icon,
#   `--control` edge-control receiver, and `use-as-screen` viewer relay)
# - Installs Gliff.app built from avillagran/gliff full fork (`v0.4.3-full`):
#   * Native macOS keyboard & mouse edge control (`CGEventTap` + header mouse/position buttons)
#   * `--stdio --fullscreen` (so Linux Hyprland can use this Mac as an additional monitor)
#   * Automatic SSH credential saving (Keychain / authorized_keys) & host-key update prompt
#   * Foreign desktops (RDP, RustDesk, VNC) & multi-monitor picker
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/avillagran/gliff-osx/main/scripts/install-full.sh | bash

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
