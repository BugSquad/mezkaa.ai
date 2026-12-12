#!/usr/bin/env bash
# Updater end-to-end on a local feed: builds a 0.1.0 and a 0.1.1 test bundle, writes latest.json and
# serves the feed on 127.0.0.1:8765, so a person can watch an update arrive, be refused while work runs, and install.
# Usage: tools/release/test-update.sh [--no-serve | --clean]
#   (no flag)   build both bundles, write the feed, serve it (Ctrl-C stops the server)
#   --no-serve  build and write the feed, print the steps, do not serve
#   --clean     delete the work folder (bundles, feed, test key) and exit
# Isolation: both bundles use their own identifier and product name, so they never touch the real Mezkaa's data,
# and use a throwaway passwordless key made here, never the real updater key. The repo's version files are not
# changed: the versions are passed to the build as --config overrides. Run it only when no live Mezkaa run is going
# (it builds under src-tauri/target).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
TOOLS="$ROOT/tools/release"
TARGET="aarch64-apple-darwin"
TMP="${TMPDIR:-/tmp}"
TMP="${TMP%/}"
# The real path: macOS's $TMPDIR is under /var, a symlink to /private/var, and Tauri refuses to update an
# app whose executable path holds a symlink ("could not set up the check: StartingBinary … contains a symlink").
TMP="$(cd -P "$TMP" && pwd)"
WORK="$TMP/mezkaa-update-test"
KEY="$WORK/test-update.key"
FEED_DIR="$WORK/feed"
OLD_DIR="$WORK/old"
PRISTINE_DIR="$WORK/old-pristine"
PORT=8765
FEED_URL="http://127.0.0.1:$PORT/latest.json"
IDENT="com.bugsquad.mezkaa.updatetest"
NAME="Mezkaa Update Test"
BUNDLE="$ROOT/src-tauri/target/$TARGET/debug/bundle/macos"
OVERRIDE="{\"identifier\":\"$IDENT\",\"productName\":\"$NAME\"}"

case "${1:-}" in
  "" | --no-serve) ;;
  --clean)
    rm -rf "$WORK"
    echo "removed $WORK"
    exit 0
    ;;
  *) echo "usage: $0 [--no-serve | --clean]" >&2; exit 2 ;;
esac

if [ -f "$HOME/.cargo/env" ]; then
  # shellcheck disable=SC1091
  . "$HOME/.cargo/env"
fi
cd "$ROOT"

# The feed's port must be free before the long builds, not after.
if ! python3 -I -c 'import socket, sys
s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
try:
    s.bind(("127.0.0.1", int(sys.argv[1])))
except OSError as e:
    sys.exit(e.strerror)' "$PORT"; then
  echo "Port $PORT on 127.0.0.1 is not free: stop whatever holds it (an earlier feed server?) and run this again." >&2
  exit 1
fi

rm -rf "$WORK"
mkdir -p "$FEED_DIR" "$OLD_DIR" "$PRISTINE_DIR"

# 1. A throwaway key pair, no password.
npm run tauri signer generate -- --ci -p "" -w "$KEY" >/dev/null
[ -f "$KEY" ] && [ -f "$KEY.pub" ] || { echo "the test key was not made" >&2; exit 1; }
PUBKEY="$(cat "$KEY.pub")"

# 2. 0.1.0 (the version in tauri.conf.json), debug, no updater artifacts. Copy the app out before the next
#    build: one copy to run, one kept pristine for the offline case. Only this script's own files are removed
#    from the shared bundle folder.
rm -rf "${BUNDLE:?}/${NAME:?}.app"*
npm run tauri build -- --debug --bundles app --target "$TARGET" --config "$OVERRIDE"
cp -R "$BUNDLE/$NAME.app" "$OLD_DIR/"
cp -R "$BUNDLE/$NAME.app" "$PRISTINE_DIR/"

# 3. 0.1.1, the same identifier, signed with the test key, with the updater artifacts.
rm -rf "${BUNDLE:?}/${NAME:?}.app"*
TAURI_SIGNING_PRIVATE_KEY="$KEY" TAURI_SIGNING_PRIVATE_KEY_PASSWORD="" \
  npm run tauri build -- --debug --bundles app --target "$TARGET" \
  --config src-tauri/tauri.release.conf.json --config "$OVERRIDE" --config '{"version":"0.1.1"}'
TARBALL="$BUNDLE/$NAME.app.tar.gz"
[ -f "$TARBALL" ] && [ -f "$TARBALL.sig" ] || { echo "no updater artifacts in $BUNDLE" >&2; exit 1; }
cp "$TARBALL" "$FEED_DIR/Mezkaa.app.tar.gz"
cp "$TARBALL.sig" "$FEED_DIR/Mezkaa.app.tar.gz.sig"
rm -rf "${BUNDLE:?}/${NAME:?}.app"*

# 4. latest.json for 0.1.1.
printf 'Update test build 0.1.1\n' >"$WORK/notes.txt"
python3 "$TOOLS/versions.py" latest-json --version 0.1.1 --notes-file "$WORK/notes.txt" \
  --sig-file "$FEED_DIR/Mezkaa.app.tar.gz.sig" --url "http://127.0.0.1:$PORT/Mezkaa.app.tar.gz" \
  >"$FEED_DIR/latest.json"

# For the record: the signature's trusted comment (does it carry a version?).
echo "Trusted comment of the signature:"
python3 -I -c 'import base64,sys; t=base64.b64decode(open(sys.argv[1]).read().strip()).decode(); print("\n".join(l for l in t.splitlines() if l.startswith("trusted comment")))' \
  "$FEED_DIR/Mezkaa.app.tar.gz.sig"

OLD_EXE="$OLD_DIR/$NAME.app/Contents/MacOS/mezkaa-app"
PRISTINE_EXE="$PRISTINE_DIR/$NAME.app/Contents/MacOS/mezkaa-app"
cat <<EOF

Test bundles are ready in $WORK
  0.1.0 app:  $OLD_DIR/$NAME.app
  pristine:   $PRISTINE_DIR/$NAME.app  (an untouched 0.1.0, for the offline case)
  feed:       $FEED_DIR  ($FEED_URL)

The test copy uses the same Keychain entries as your real Mezkaa: don't add projects or tokens in it.

Hand check:
  1. Quit the dev Mezkaa (tauri dev) and any other copy.
  2. Start the feed (this script does it unless --no-serve):
       python3 -m http.server $PORT --bind 127.0.0.1 --directory "$FEED_DIR"
  3. Launch 0.1.0 from a terminal:
       MEZKAA_UPDATE_FEED=$FEED_URL MEZKAA_UPDATE_PUBKEY="$PUBKEY" "$OLD_EXE"
     The ad-hoc-signed 0.1.0 copy may ask for Keychain access once.
  4. Within about 15 s the "Update ready" pill shows.
  5. Start a turn in a General chat (the chat step needs a signed-in engine); while the reply
     streams, "Restart to update" is disabled with "Waits for the current work to finish".
  6. Let the turn finish, click "Restart to update": the app relaunches and About shows 0.1.1.
  7. Offline case: stop the feed, quit, and launch the pristine 0.1.0 (no rebuild):
       MEZKAA_UPDATE_FEED=$FEED_URL MEZKAA_UPDATE_PUBKEY="$PUBKEY" "$PRISTINE_EXE"
     No pill and no dialog.
  8. Clean up: tools/release/test-update.sh --clean
EOF

if [ "${1:-}" = "--no-serve" ]; then
  exit 0
fi
echo
echo "Serving $FEED_DIR on 127.0.0.1:$PORT (Ctrl-C to stop)"
exec python3 -m http.server "$PORT" --bind 127.0.0.1 --directory "$FEED_DIR"
