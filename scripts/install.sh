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
    # Ensure brand-new macOS users have an SSH keypair so connecting to
    # gliff-win / gliff-osx (public-key auth with 1-click desktop Allow) works
    # out of the box with zero manual ssh-keygen setup.
    if [[ ! -f "$HOME/.ssh/id_ed25519" && ! -f "$HOME/.ssh/id_ecdsa" && ! -f "$HOME/.ssh/id_rsa" ]] && command -v ssh-keygen >/dev/null 2>&1; then
        mkdir -p "$HOME/.ssh"
        chmod 700 "$HOME/.ssh"
        ssh-keygen -q -t ed25519 -N "" -f "$HOME/.ssh/id_ed25519" -C "gliff@$(hostname -s 2>/dev/null || echo mac)" || true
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

old_gliff_cdhash=""
if [[ "$server_only" != true && -d /Applications/Gliff.app ]]; then
    old_gliff_cdhash=$(codesign -dvv /Applications/Gliff.app 2>&1 | awk -F= '/^CDHash=/{print $2; exit}' || true)
fi

# Stop any previously running gliff-osx server cleanly so port 2222 is free
# before the upgraded LaunchAgent bootstraps.
launchctl bootout "gui/$(id -u)/com.avillagran.gliff-osx" 2>/dev/null || true
pkill -x gliff-osx 2>/dev/null || true
sleep 0.5

"$stage/gliff-osx" "${install_args[@]}"

if [[ "$server_only" != true && -d /Applications/Gliff.app ]]; then
    if [[ -n "${GLIFF_CODESIGN_IDENTITY:-}" ]]; then
        codesign --force --deep --sign "$GLIFF_CODESIGN_IDENTITY" /Applications/Gliff.app
    fi
    new_gliff_info=$(codesign -dvv /Applications/Gliff.app 2>&1 || true)
    new_gliff_cdhash=$(printf '%s\n' "$new_gliff_info" | awk -F= '/^CDHash=/{print $2; exit}')
    if printf '%s\n' "$new_gliff_info" | grep -q 'Signature=adhoc' &&
        [[ -n "$old_gliff_cdhash" && -n "$new_gliff_cdhash" && "$old_gliff_cdhash" != "$new_gliff_cdhash" ]]; then
        # Ad-hoc upgrades change CDHash; macOS keeps the toggle visually ON while
        # rejecting the new binary (-67050) unless the stale TCC row is cleared.
        tccutil reset Accessibility com.omacom.gliff 2>/dev/null || true
        printf 'Note: Gliff.app was upgraded (ad-hoc signature changed). Re-enable Gliff once in System Settings -> Privacy & Security -> Accessibility.\n'
    fi
fi
