#!/usr/bin/env bash
set -euo pipefail

# Locally sign (and optionally notarize) Gliff.app with your macOS Keychain
# "Developer ID Application" certificate and upload the signed archive to
# GitHub Releases. Your private key never leaves your Mac's Keychain and no
# signing secrets are stored in GitHub.
#
# Usage:
#   ./scripts/sign-macos-release.sh [--app /Applications/Gliff.app] [--bundle-server ./gliff-osx]
#       [--bundle-cua ./cua-driver] [--tag v0.4.3-full] [--repo avillagran/gliff] [--no-upload]
#
#   --bundle-cua PATH  copy a (verified) cua-driver into Gliff.app/Contents/MacOS/cua-driver;
#                      gliff-osx finds it next to its own binary and signs it with the bundle.
#
# Optional environment variables:
#   DEVELOPER_ID     Codesign identity hash or name (auto-detected if omitted)
#   NOTARY_PROFILE   xcrun notarytool keychain profile name (skips notarization if unset)

fail() { printf 'sign-macos-release: %s\n' "$*" >&2; exit 1; }

[[ $(uname -s) == Darwin ]] || fail 'run this script on macOS'

app_src="/Applications/Gliff.app"
server_bin=""
cua_bin=""
tag="v0.4.3-full"
repo="avillagran/gliff"
upload=true

while (($# > 0)); do
    case "$1" in
        --app) app_src="${2:?missing --app value}"; shift 2 ;;
        --bundle-server) server_bin="${2:?missing --bundle-server value}"; shift 2 ;;
        --bundle-cua) cua_bin="${2:?missing --bundle-cua value}"; shift 2 ;;
        --tag) tag="${2:?missing --tag value}"; shift 2 ;;
        --repo) repo="${2:?missing --repo value}"; shift 2 ;;
        --no-upload) upload=false; shift ;;
        *) fail "unknown argument: $1" ;;
    esac
done

[[ -d "$app_src" ]] || fail "app bundle not found: $app_src"

identity="${DEVELOPER_ID:-}"
if [[ -z "$identity" ]]; then
    identity=$(security find-identity -v -p codesigning | awk -F'"' '/Developer ID Application:/ { print $2; exit }')
fi
[[ -n "$identity" ]] || fail 'no "Developer ID Application" signing identity found in Keychain (set DEVELOPER_ID)'

printf 'Using signing identity: %s\n' "$identity"

stage=$(mktemp -d "${TMPDIR:-/tmp}/gliff-sign.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT

app="$stage/Gliff.app"
ditto "$app_src" "$app"
if [[ -n "$server_bin" ]]; then
    [[ -f "$server_bin" ]] || fail "server binary not found: $server_bin"
    install -m 755 "$server_bin" "$app/Contents/MacOS/gliff-osx"
fi
if [[ -n "$cua_bin" ]]; then
    [[ -f "$cua_bin" ]] || fail "cua-driver binary not found: $cua_bin"
    install -m 755 "$cua_bin" "$app/Contents/MacOS/cua-driver"
fi
xattr -cr "$app" 2>/dev/null || true

sign_one() {
    codesign --force --options runtime --timestamp --sign "$identity" "$1"
}

printf 'Signing bundled GdkPixbuf loaders...\n'
while IFS= read -r -d '' loader; do
    sign_one "$loader"
done < <(find "$app/Contents/Resources/lib" -type f \( -name '*.so' -o -name '*.dylib' \) -print0 2>/dev/null || true)

printf 'Signing bundled Frameworks dylibs...\n'
while IFS= read -r -d '' dylib; do
    sign_one "$dylib"
done < <(find "$app/Contents/Frameworks" -type f -name '*.dylib' -print0 2>/dev/null || true)

if [[ -f "$app/Contents/MacOS/gliff-bin" ]]; then
    printf 'Signing gliff-bin...\n'
    sign_one "$app/Contents/MacOS/gliff-bin"
fi

if [[ -f "$app/Contents/MacOS/gliff-osx" ]]; then
    printf 'Signing gliff-osx...\n'
    sign_one "$app/Contents/MacOS/gliff-osx"
fi

if [[ -f "$app/Contents/MacOS/cua-driver" ]]; then
    printf 'Signing cua-driver...\n'
    sign_one "$app/Contents/MacOS/cua-driver"
fi

printf 'Signing Gliff.app bundle...\n'
sign_one "$app"

printf 'Verifying signature...\n'
codesign --verify --deep --strict --verbose=2 "$app"
codesign -dvv --requirements - "$app" 2>&1 | grep -E '^(Identifier|Authority|TeamIdentifier|Signature|designated|# designated)' || true

if [[ -n "${NOTARY_PROFILE:-}" ]]; then
    printf 'Submitting to Apple notarization (profile: %s)...\n' "$NOTARY_PROFILE"
    notary_zip="$stage/Gliff-notary.zip"
    ditto -c -k --keepParent "$app" "$notary_zip"
    xcrun notarytool submit "$notary_zip" --keychain-profile "$NOTARY_PROFILE" --wait
    xcrun stapler staple "$app"
    xcrun stapler validate "$app"
else
    printf 'Skipping Apple notarization (set NOTARY_PROFILE to enable).\n'
fi

arch=$(uname -m)
archive="$stage/Gliff-macos-${arch}.tar.gz"
tar -czf "$archive" -C "$stage" Gliff.app
printf 'Created signed archive: %s (%s)\n' "$archive" "$(du -h "$archive" | awk '{print $1}')"

if [[ "$app_src" == "/Applications/Gliff.app" ]]; then
    printf 'Updating local /Applications/Gliff.app with signed bundle...\n'
    pkill -x gliff-bin 2>/dev/null || true
    pkill -x gliff-osx 2>/dev/null || true
    sleep 0.5
    rm -rf /Applications/Gliff.app /Applications/GliffOSX.app
    ditto "$app" /Applications/Gliff.app
fi

if [[ "$upload" == true ]]; then
    command -v gh >/dev/null 2>&1 || fail 'gh CLI is required for upload (or pass --no-upload)'
    printf 'Uploading %s to %s release %s...\n' "$(basename "$archive")" "$repo" "$tag"
    gh release upload "$tag" "$archive" --clobber -R "$repo"
    printf 'Uploaded successfully.\n'
fi
