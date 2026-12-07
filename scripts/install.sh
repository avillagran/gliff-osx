#!/usr/bin/env bash
set -euo pipefail

# Standard macOS installer for Gliff:
# - Installs GliffOSX.app (native macOS server, menu bar tray, app icon, LaunchAgent)
# - Installs Gliff.app (standalone cross-platform GTK4 client) + `gliff` CLI wrapper
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/avillagran/gliff-osx/main/scripts/install.sh | bash
#   curl -fsSL https://raw.githubusercontent.com/avillagran/gliff-osx/main/scripts/install.sh | bash -s -- --server-only
#   curl -fsSL https://raw.githubusercontent.com/avillagran/gliff-osx/main/scripts/install.sh | bash -s -- --full

fail() { printf 'gliff-osx install: %s\n' "$*" >&2; exit 1; }

[[ $(uname -s) == Darwin ]] || fail 'run this installer on macOS'

server_only=false
full_client=${GLIFF_FULL_CLIENT:-false}
install_args=(--install)

while (($# > 0)); do
    case "$1" in
        --server-only) server_only=true ;;
        --full|--full-client) full_client=true ;;
        *) install_args+=("$1") ;;
    esac
    shift
done

if [[ "$server_only" != true ]]; then
    install_args+=(--install-client)
    if [[ "$full_client" == true || "$full_client" == 1 ]]; then
        install_args+=(--full-client)
    fi
    # Close any running Gliff client so the upgraded bundle takes effect cleanly.
    pkill -x gliff-bin 2>/dev/null || true
fi

server_url=${GLIFF_OSX_URL:-"https://github.com/avillagran/gliff-osx/releases/latest/download/gliff-osx"}
stage=$(mktemp -d "${TMPDIR:-/tmp}/gliff-osx-install.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT

printf 'Downloading gliff-osx server...\n'
curl -fL --retry 3 "$server_url" -o "$stage/gliff-osx"
chmod +x "$stage/gliff-osx"
if command -v xattr >/dev/null 2>&1; then
    xattr -d com.apple.quarantine "$stage/gliff-osx" 2>/dev/null || true
fi

# Stop any previously running gliff-osx server cleanly so port 2222 is free
# before the upgraded LaunchAgent bootstraps.
launchctl bootout "gui/$(id -u)/com.avillagran.gliff-osx" 2>/dev/null || true
pkill -x gliff-osx 2>/dev/null || true
sleep 0.5

"$stage/gliff-osx" "${install_args[@]}"
