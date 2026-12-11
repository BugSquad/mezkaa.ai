#!/bin/sh
# Cargo's runner on macOS (`.cargo/config.toml`): `cargo run`, and so `npm run tauri dev`, and
# `cargo test` start every binary through this script as `run.sh <binary> <args...>`.
#
# Why: the Keychain remembers "Always Allow" by the app's code signature. A dev build is only
# ad-hoc signed, so every rebuild is a new app to macOS and asks for the password again. Signed
# with one fixed local certificate, every rebuild keeps the same identity and the permission
# holds (seen 2026-11-24: a rebuilt binary signed with the same certificate read the item with
# no prompt; an ad-hoc one was refused).
#
# Only the app's own binary (`mezkaa-app`) is signed; anything else (test binaries) runs as it
# is. With no certificate, or a failed signing, the app still runs, unsigned, after one line.
#
# The certificate: a self-signed "Code Signing" certificate named "Mezkaa Dev" in the login
# keychain (see `tools/dev-sign/README.md`), or another name in MEZKAA_DEV_SIGN_IDENTITY.

bin="$1"
case "$bin" in
  */mezkaa-app) ;;
  *) exec "$@" ;;
esac

identity="${MEZKAA_DEV_SIGN_IDENTITY:-Mezkaa Dev}"

if codesign -dvv "$bin" 2>&1 | grep -qx "Authority=$identity"; then
  exec "$@"
fi

if ! security find-identity -p codesigning 2>/dev/null | grep -qF "\"$identity\""; then
  echo "dev-sign: no \"$identity\" certificate, so the Keychain will ask again after each rebuild (tools/dev-sign/README.md)." >&2
  exec "$@"
fi

if out=$(codesign --force --sign "$identity" --identifier com.bugsquad.mezkaa.dev "$bin" 2>&1); then
  echo "dev-sign: signed with \"$identity\"." >&2
else
  echo "dev-sign: signing failed, running unsigned: $(printf '%s\n' "$out" | tail -n 1)" >&2
fi
exec "$@"
