#!/usr/bin/env bash
# Publishes a draft release once its notes are written: the last step of a release.
# Usage: tools/release/publish.sh vX.Y.Z
# The draft (made by CI or by build.sh --upload) carries a placeholder latest.json. This script
# refuses unless the release is still a draft whose body holds real notes, rewrites latest.json
# with those notes from the draft's own .sig, uploads it, and publishes the release. From then
# on every installed Mezkaa offers the update.
set -euo pipefail

TAG="${1:-}"
if [ "$#" -ne 1 ] || ! [[ "$TAG" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "usage: $0 vX.Y.Z (no prerelease suffix)" >&2
  exit 2
fi
VERSION="${TAG#v}"

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
TOOLS="$ROOT/tools/release"
REPO="BugSquad/mezkaa.ai"
URL="https://github.com/BugSquad/mezkaa.ai/releases/download/$TAG/Mezkaa.app.tar.gz"
PLACEHOLDER="Release notes to come."

# 1. Only a draft is published here.
IS_DRAFT="$(gh release view "$TAG" --repo "$REPO" --json isDraft -q .isDraft)"
if [ "$IS_DRAFT" != "true" ]; then
  echo "Release $TAG is not a draft (already published?); nothing to do." >&2
  exit 1
fi
echo "Release $TAG is a draft."

# 2. The draft's body is the release notes; refuse until they are written.
BODY="$(gh release view "$TAG" --json body -q .body --repo "$REPO")"
if [ -z "${BODY//[[:space:]]/}" ]; then
  echo "Release $TAG has no release notes. Write them in the draft's body first." >&2
  exit 1
fi
if [[ "$BODY" == *"$PLACEHOLDER"* ]]; then
  echo "Release $TAG still says \"$PLACEHOLDER\". Write the release notes in the draft's body first." >&2
  exit 1
fi
echo "Release notes found ($(printf '%s\n' "$BODY" | wc -l | tr -d ' ') lines)."

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

# 3. The draft's own updater signature.
gh release download "$TAG" --repo "$REPO" --pattern "Mezkaa.app.tar.gz.sig" --dir "$WORK"
[ -s "$WORK/Mezkaa.app.tar.gz.sig" ] || { echo "Release $TAG has no Mezkaa.app.tar.gz.sig." >&2; exit 1; }
echo "Downloaded the draft's Mezkaa.app.tar.gz.sig."

# 4. latest.json with the real notes.
printf '%s\n' "$BODY" > "$WORK/notes.txt"
python3 "$TOOLS/versions.py" latest-json --version "$VERSION" --notes-file "$WORK/notes.txt" \
  --sig-file "$WORK/Mezkaa.app.tar.gz.sig" --url "$URL" > "$WORK/latest.json"
echo "Wrote latest.json for $VERSION ($URL)."

# 5. Replace the placeholder latest.json.
gh release upload "$TAG" "$WORK/latest.json" --clobber --repo "$REPO"
echo "Uploaded latest.json to $TAG."

# 6. Publish.
gh release edit "$TAG" --draft=false --repo "$REPO"
echo "Published $TAG. Installed copies of Mezkaa will offer $VERSION at their next check."
