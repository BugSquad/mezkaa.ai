#!/usr/bin/env bash
# Verify a signed, notarized Mezkaa release bundle. Exits non-zero on the first failure, naming it.
# Usage: tools/release/verify.sh <path/to/Mezkaa.app> <path/to/Mezkaa.dmg>
set -euo pipefail

if [ "$#" -ne 2 ]; then
  echo "usage: $0 <path/to/Mezkaa.app> <path/to/Mezkaa.dmg>" >&2
  exit 2
fi
APP="$1"
DMG="$2"
IDENTITY_TEAM="Developer ID Application: BUGSQUAD SOFTWARE (47W34X3SXU)"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"

fail() {
  echo "VERIFY FAILED: $1" >&2
  exit 1
}

[ -d "$APP" ] || fail "app not found: $APP"
[ -f "$DMG" ] || fail "dmg not found: $DMG"

echo "check: codesign --verify --deep --strict"
codesign --verify --deep --strict "$APP" || fail "codesign --verify --deep --strict"

echo "check: signing identity and hardened runtime"
DETAILS="$(codesign -dvv "$APP" 2>&1)" || fail "codesign -dvv"
printf '%s\n' "$DETAILS" | grep -qF "Authority=$IDENTITY_TEAM" || fail "signing identity is not $IDENTITY_TEAM"
printf '%s\n' "$DETAILS" | grep -E '^CodeDirectory .*flags=0x[0-9a-f]+\(([a-z-]*,)*runtime(,[a-z-]*)*\)' >/dev/null || fail "hardened runtime flag missing"

echo "check: spctl (Gatekeeper)"
SPCTL="$(spctl -a -t exec -vv "$APP" 2>&1)" || fail "spctl rejected the app: $SPCTL"
printf '%s\n' "$SPCTL" | grep -qF "source=Notarized Developer ID" || fail "spctl source is not Notarized Developer ID: $SPCTL"

echo "check: stapler validate (app)"
xcrun stapler validate "$APP" || fail "stapler validate on the app"
echo "check: stapler validate (dmg)"
xcrun stapler validate "$DMG" || fail "stapler validate on the dmg"

echo "check: bundle identifier"
BID="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$APP/Contents/Info.plist")" || fail "cannot read CFBundleIdentifier"
[ "$BID" = "com.bugsquad.mezkaa" ] || fail "CFBundleIdentifier is $BID, expected com.bugsquad.mezkaa"

echo "check: architecture"
EXE="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$APP/Contents/Info.plist")" || fail "cannot read CFBundleExecutable"
ARCHS="$(lipo -archs "$APP/Contents/MacOS/$EXE")" || fail "lipo -archs"
[ "$ARCHS" = "arm64" ] || fail "architectures are '$ARCHS', expected arm64"

echo "check: no webdriver plugin in the default-feature build"
if [ -f "$HOME/.cargo/env" ]; then
  # shellcheck disable=SC1091
  . "$HOME/.cargo/env"
fi
# With default features cargo reports "did not match any packages"; with the feature it prints the plugin.
TREE="$(cargo tree --manifest-path "$ROOT/src-tauri/Cargo.toml" -i tauri-plugin-webdriver 2>&1 || true)"
if printf '%s\n' "$TREE" | grep -q '^tauri-plugin-webdriver v'; then
  fail "tauri-plugin-webdriver is in the default dependency graph"
fi
printf '%s\n' "$TREE" | grep -q 'did not match any packages' || fail "unexpected cargo tree output: $TREE"

echo "VERIFY OK"
