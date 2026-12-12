#!/usr/bin/env bash
# Notarize and staple a .dmg. Local: the notarytool keychain profile "bugsquad-notary".
# CI: set APPLE_API_KEY, APPLE_API_ISSUER and APPLE_API_KEY_PATH (a path to the .p8; never its contents).
# Usage: tools/release/notarize-dmg.sh <path/to/Mezkaa.dmg>
set -euo pipefail

if [ "$#" -ne 1 ]; then
  echo "usage: $0 <path/to/Mezkaa.dmg>" >&2
  exit 2
fi
DMG="$1"
[ -f "$DMG" ] || { echo "dmg not found: $DMG" >&2; exit 1; }

# notarytool can reject an unsigned dmg, so sign it first when it is not.
if ! codesign -v "$DMG" >/dev/null 2>&1; then
  : "${APPLE_SIGNING_IDENTITY:?the dmg is unsigned and APPLE_SIGNING_IDENTITY is not set}"
  echo "signing the dmg"
  codesign --sign "$APPLE_SIGNING_IDENTITY" --timestamp "$DMG"
fi

if [ -n "${APPLE_API_KEY:-}" ] && [ -n "${APPLE_API_ISSUER:-}" ] && [ -n "${APPLE_API_KEY_PATH:-}" ]; then
  echo "notarizing with the App Store Connect API key"
  xcrun notarytool submit "$DMG" \
    --key "$APPLE_API_KEY_PATH" --key-id "$APPLE_API_KEY" --issuer "$APPLE_API_ISSUER" --wait
else
  echo "notarizing with the keychain profile bugsquad-notary"
  xcrun notarytool submit "$DMG" --keychain-profile bugsquad-notary --wait
fi
xcrun stapler staple "$DMG"
xcrun stapler validate "$DMG"
