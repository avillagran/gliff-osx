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
#   curl -fsSL https://raw.githubusercontent.com/avillagran/gliff-osx/main/scripts/install.sh | bash -s -- --with-cua --allow-cua
#
# CUA agent control (remote agents driving this Mac via `gliff mcp <host>`) starts enabled
# by default in `standard` mode (toggle or stop anytime from the Gliff menu bar icon):
#   --with-cua                    pre-install the checksum-verified `cua-driver` during setup
#   --disable-cua                 turn CUA agent control off during setup (opt-out)
#   --allow-cua                   explicitly re-enable CUA agent control in cua.json
#   --cua-permission-mode MODE    `standard` (default) or `unrestricted`
# Environment equivalents: GLIFF_WITH_CUA=1, GLIFF_DISABLE_CUA=1, GLIFF_ALLOW_CUA=1, GLIFF_CUA_PERMISSION_MODE=MODE.

fail() { printf 'gliff-osx install: %s\n' "$*" >&2; exit 1; }

[[ $(uname -s) == Darwin ]] || fail 'run this installer on macOS'

is_true() { [[ "${1:-}" =~ ^(1|true|yes|on)$ ]]; }

server_only=false
full_client=${GLIFF_FULL_CLIENT:-false}
with_cua=${GLIFF_WITH_CUA:-false}
allow_cua=${GLIFF_ALLOW_CUA:-false}
disable_cua=${GLIFF_DISABLE_CUA:-false}
cua_mode=${GLIFF_CUA_PERMISSION_MODE:-}
install_args=(--install)

while (($# > 0)); do
    case "$1" in
        --server-only) server_only=true ;;
        --full|--full-client) full_client=true ;;
        --with-cua|--install-cua) with_cua=true ;;
        --allow-cua) allow_cua=true ;;
        --disable-cua|--no-cua) disable_cua=true ;;
        --cua-permission-mode)
            (($# > 1)) || fail '--cua-permission-mode needs a value (standard or unrestricted)'
            cua_mode=$2
            shift
            ;;
        --cua-permission-mode=*) cua_mode=${1#*=} ;;
        *) install_args+=("$1") ;;
    esac
    shift
done

case "$cua_mode" in
    ''|standard|unrestricted) ;;
    *) fail "unknown CUA permission mode: $cua_mode (expected standard or unrestricted)" ;;
esac
if is_true "$allow_cua" && is_true "$disable_cua"; then
    fail 'cannot combine --allow-cua and --disable-cua'
fi
if is_true "$with_cua"; then
    install_args+=(--install-cua)
fi
if is_true "$allow_cua"; then
    install_args+=(--allow-cua)
fi
if is_true "$disable_cua"; then
    install_args+=(--disable-cua)
fi
if [[ -n "$cua_mode" ]]; then
    install_args+=(--cua-permission-mode "$cua_mode")
fi

if [[ "$server_only" != true ]]; then
    install_args+=(--install-client)
    if is_true "$full_client"; then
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

if is_true "$disable_cua"; then
    printf 'CUA agent control is disabled. Re-enable it anytime from the Gliff menu bar icon (or with `gliff-osx --allow-cua`).\n'
elif is_true "$allow_cua"; then
    printf 'CUA agent control is enabled. Connect an agent with `gliff mcp <this-mac>`; disable or stop it anytime from the Gliff menu bar icon.\n'
elif is_true "$with_cua"; then
    printf 'cua-driver is installed. Connect an agent with `gliff mcp <this-mac>` (if CUA was previously disabled, re-enable it from the Gliff menu bar icon or with `gliff-osx --allow-cua`).\n'
fi
