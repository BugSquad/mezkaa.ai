#!/usr/bin/env bash
# Local signed, notarized release build for Apple Silicon.
# Usage: tools/release/build.sh [--upload]
# Needs ~/.bugsquad-release/mezkaa/release.env (see tools/release/README.md), the updater key at
# ~/.bugsquad-release/mezkaa/updater.key and the notarytool profile "bugsquad-notary".
# The updater signature is checked against ~/.bugsquad-release/mezkaa/updater.key.pub
# (or $UPDATER_PUBKEY_FILE) before anything is notarized or uploaded.
# --upload needs a clean tree whose HEAD is the tag vX.Y.Z, already pushed to origin.
# Run it only when no live Mezkaa run is going: it builds under src-tauri/target.
set -euo pipefail

UPLOAD=0
case "${1:-}" in
  "") ;;
  --upload) UPLOAD=1 ;;
  *) echo "usage: $0 [--upload]" >&2; exit 2 ;;
esac

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
TOOLS="$ROOT/tools/release"
SECRETS="$HOME/.bugsquad-release/mezkaa"
TARGET="aarch64-apple-darwin"
BUNDLE="$ROOT/src-tauri/target/$TARGET/release/bundle"
REPO="BugSquad/mezkaa.ai"
PUBKEY_FILE="${UPDATER_PUBKEY_FILE:-$SECRETS/updater.key.pub}"

if [ -f "$HOME/.cargo/env" ]; then
  # shellcheck disable=SC1091
  . "$HOME/.cargo/env"
fi
cd "$ROOT"

# 1. The version must agree everywhere.
VERSION="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["version"])' "$ROOT/src-tauri/tauri.conf.json")"
python3 "$TOOLS/versions.py" check "v$VERSION"

# An upload ships exactly the pushed tag: a clean tree, HEAD at v$VERSION, the tag on origin.
# Checked before the build and again before the upload.
upload_ready() {
  if [ -n "$(git status --porcelain)" ]; then
    echo "The working tree has changes. Commit them (or set them aside), tag v$VERSION and push the tag first." >&2
    return 1
  fi
  local tag_commit
  if ! tag_commit="$(git rev-parse --verify --quiet "v$VERSION^{commit}")"; then
    echo "There is no tag v$VERSION. Commit and push the tag v$VERSION first." >&2
    return 1
  fi
  if [ "$tag_commit" != "$(git rev-parse HEAD)" ]; then
    echo "The tag v$VERSION is not HEAD. Check out v$VERSION, or commit and push the tag v$VERSION first." >&2
    return 1
  fi
  if ! git ls-remote --exit-code --tags origin "refs/tags/v$VERSION" >/dev/null; then
    echo "The tag v$VERSION is not on origin. Push the tag v$VERSION first: git push origin v$VERSION" >&2
    return 1
  fi
}
if [ "$UPLOAD" -eq 1 ]; then
  upload_ready
fi
[ -f "$PUBKEY_FILE" ] || { echo "missing the updater public key $PUBKEY_FILE (set UPDATER_PUBKEY_FILE)" >&2; exit 1; }

# 2. Non-secret signing settings: key id, issuer and the .p8's path.
[ -f "$SECRETS/release.env" ] || { echo "missing $SECRETS/release.env (see tools/release/README.md)" >&2; exit 1; }
set -a
# shellcheck disable=SC1091
. "$SECRETS/release.env"
set +a
export APPLE_SIGNING_IDENTITY="${APPLE_SIGNING_IDENTITY:-Developer ID Application: BUGSQUAD SOFTWARE (47W34X3SXU)}"
: "${APPLE_API_KEY:?release.env must set APPLE_API_KEY}"
: "${APPLE_API_ISSUER:?release.env must set APPLE_API_ISSUER}"
: "${APPLE_API_KEY_PATH:?release.env must set APPLE_API_KEY_PATH}"

# 3. The updater key is a path; its password is read silently when not already in the environment.
export TAURI_SIGNING_PRIVATE_KEY="$SECRETS/updater.key"
if [ -z "${TAURI_SIGNING_PRIVATE_KEY_PASSWORD+x}" ]; then
  if [ ! -t 0 ]; then
    echo "No terminal to ask for the updater key password. Run this in Terminal, or set TAURI_SIGNING_PRIVATE_KEY_PASSWORD." >&2
    exit 1
  fi
  read -r -s -p "Updater key password: " TAURI_SIGNING_PRIVATE_KEY_PASSWORD
  echo
fi
export TAURI_SIGNING_PRIVATE_KEY_PASSWORD

# 4. Build, signed, with the updater artifacts. Clear old bundle output first so no stale artifact is picked up.
rm -rf "$BUNDLE"
npm run tauri build -- --target "$TARGET" --config src-tauri/tauri.release.conf.json

APP="$BUNDLE/macos/Mezkaa.app"
DMG="$BUNDLE/dmg/Mezkaa_${VERSION}_aarch64.dmg"
TARBALL="$BUNDLE/macos/Mezkaa.app.tar.gz"
SIG="$TARBALL.sig"
[ -d "$APP" ] || { echo "app not found: $APP" >&2; exit 1; }
[ -f "$DMG" ] || { echo "dmg not found: $DMG" >&2; exit 1; }
[ -f "$TARBALL" ] && [ -f "$SIG" ] || { echo "updater archive or signature missing" >&2; exit 1; }

# 4b. The updater archive must be signed by the key the app trusts, or no installed copy accepts it.
python3 "$TOOLS/versions.py" sig-key-check --sig-file "$SIG" --pubkey-file "$PUBKEY_FILE"

# 5. Notarize and staple the dmg only if Tauri did not.
if ! xcrun stapler validate "$DMG" >/dev/null 2>&1; then
  echo "the dmg is not stapled; notarizing it"
  # without the API-key variables, so the local run uses the keychain profile bugsquad-notary
  env -u APPLE_API_KEY -u APPLE_API_ISSUER -u APPLE_API_KEY_PATH "$TOOLS/notarize-dmg.sh" "$DMG"
fi

# 6. Verify.
"$TOOLS/verify.sh" "$APP" "$DMG"

# 7. Artifacts.
echo
echo "Artifacts:"
echo "  $DMG"
echo "  $TARBALL"
echo "  $SIG"

# 8. Upload as a draft release.
if [ "$UPLOAD" -eq 1 ]; then
  upload_ready
  WORK="$(mktemp -d)"
  trap 'rm -rf "$WORK"' EXIT
  # Placeholders: publish.sh rewrites latest.json from the release notes written in the draft.
  NOTES="$WORK/notes.txt"
  printf 'Mezkaa %s\n' "$VERSION" > "$NOTES"
  printf 'Release notes to come.\n' > "$WORK/body.txt"
  python3 "$TOOLS/versions.py" latest-json --version "$VERSION" --notes-file "$NOTES" --sig-file "$SIG" \
    --url "https://github.com/$REPO/releases/download/v$VERSION/Mezkaa.app.tar.gz" > "$WORK/latest.json"
  if gh release view "v$VERSION" --repo "$REPO" >/dev/null 2>&1; then
    IS_DRAFT="$(gh release view "v$VERSION" --repo "$REPO" --json isDraft -q .isDraft)"
    [ "$IS_DRAFT" = "true" ] || { echo "release v$VERSION is already published; refusing to overwrite its assets" >&2; exit 1; }
    gh release upload "v$VERSION" "$DMG" "$TARBALL" "$SIG" "$WORK/latest.json" --repo "$REPO" --clobber
  else
    gh release create "v$VERSION" "$DMG" "$TARBALL" "$SIG" "$WORK/latest.json" \
      --repo "$REPO" --draft --title "Mezkaa $VERSION" --notes-file "$WORK/body.txt"
  fi
  echo "Draft release v$VERSION is on $REPO. Write its release notes, then run tools/release/publish.sh v$VERSION."
fi
