#!/usr/bin/env python3
"""Release version tool: check, bump, the updater's latest.json and its key check.

Standard library only. Never runs cargo (no `cargo update`): Cargo.lock's
`mezkaa-app` entry is edited in place. `bump` changes only the four version
lines, and writes nothing unless all four were found.

  versions.py check <tag>
  versions.py bump <X.Y.Z>
  versions.py latest-json --version X.Y.Z --notes-file F --sig-file F --url U
  versions.py sig-key-check --sig-file F --pubkey-file F
"""
import argparse
import base64
import datetime
import json
import re
import sys
from pathlib import Path

# ASCII digits only, matched whole (re.fullmatch): no trailing newline, no other digits.
SEMVER = re.compile(r"[0-9]+\.[0-9]+\.[0-9]+")
TAG = re.compile(r"v([0-9]+\.[0-9]+\.[0-9]+)")
PLATFORM = "darwin-aarch64"

FILES = {
    "tauri.conf.json": "src-tauri/tauri.conf.json",
    "package.json": "package.json",
    "Cargo.toml": "src-tauri/Cargo.toml",
    "Cargo.lock": "src-tauri/Cargo.lock",
}

# [package] section's version line (first `version =` after `[package]`, before the next table).
TOML_RE = re.compile(r'(\A|\n)(\[package\]\n(?:(?!\[)[^\n]*\n)*?version = ")([^"\n]*)(")')
# the mezkaa-app [[package]] entry in Cargo.lock: name line directly followed by version line.
LOCK_RE = re.compile(r'(\nname = "mezkaa-app"\nversion = ")([^"\n]*)(")')
# A JSON file's top-level "version" line (two-space indent, as both files are written).
JSON_RE = re.compile(r'^(  "version"\s*:\s*")([^"\n]*)(")', re.M)


def _path(root: Path, key: str) -> Path:
    return Path(root) / FILES[key]


def _json_version(key: str, text: str) -> str:
    data = json.loads(text)
    if not isinstance(data, dict) or not isinstance(data.get("version"), str):
        raise ValueError(f"no top-level version in {key}")
    return data["version"]


def read_versions(root: Path) -> dict:
    out = {}
    for key in ("tauri.conf.json", "package.json"):
        out[key] = _json_version(key, _path(root, key).read_text())
    m = TOML_RE.search(_path(root, "Cargo.toml").read_text())
    if not m:
        raise ValueError("no [package] version in Cargo.toml")
    out["Cargo.toml"] = m.group(3)
    m = LOCK_RE.search(_path(root, "Cargo.lock").read_text())
    if not m:
        raise ValueError("no mezkaa-app entry in Cargo.lock")
    out["Cargo.lock"] = m.group(2)
    return out


def check(root: Path, tag: str) -> list:
    m = TAG.fullmatch(tag)
    if not m:
        return [f"tag {tag!r} must be vX.Y.Z (no prerelease suffix)"]
    want = m.group(1)
    return [
        f"{name} holds {have}, tag wants {want}"
        for name, have in read_versions(root).items()
        if have != want
    ]


def bump(root: Path, version: str) -> None:
    """Sets the version in all four files. Each file's version line alone changes; all four
    new texts are made first, so a file that lacks its version leaves every file untouched."""
    if not SEMVER.fullmatch(version):
        raise ValueError(f"version {version!r} must be X.Y.Z")
    new = {}
    for key in ("tauri.conf.json", "package.json"):
        old = _path(root, key).read_text()
        _json_version(key, old)
        text, n = JSON_RE.subn(lambda m: m.group(1) + version + m.group(3), old, count=1)
        if n != 1 or _json_version(key, text) != version:
            raise ValueError(f"no top-level version line in {key}")
        new[key] = text
    text, n = TOML_RE.subn(
        lambda m: m.group(1) + m.group(2) + version + m.group(4), _path(root, "Cargo.toml").read_text(), count=1
    )
    if n != 1:
        raise ValueError("no [package] version in Cargo.toml")
    new["Cargo.toml"] = text
    text, n = LOCK_RE.subn(lambda m: m.group(1) + version + m.group(3), _path(root, "Cargo.lock").read_text(), count=1)
    if n != 1:
        raise ValueError("no mezkaa-app entry in Cargo.lock")
    new["Cargo.lock"] = text
    for key, text in new.items():
        _path(root, key).write_text(text)


def latest_json(version: str, notes: str, signature: str, url: str, pub_date: str) -> dict:
    return {
        "version": version,
        "notes": notes,
        "pub_date": pub_date,
        "platforms": {PLATFORM: {"signature": signature, "url": url}},
    }


def _minisign_key_id(text: str, what: str) -> bytes:
    """A Tauri key or signature file is base64 of a minisign text: a comment line, then a
    base64 line whose bytes [2:10] are the key id."""
    try:
        inner = base64.b64decode("".join(text.split()), validate=True).decode("utf-8")
        lines = inner.splitlines()
        if len(lines) < 2:
            raise ValueError("it has no key line")
        raw = base64.b64decode(lines[1].strip(), validate=True)
    except ValueError as e:  # binascii.Error and UnicodeDecodeError are ValueErrors too
        raise ValueError(f"{what} is not a Tauri {what}: {e}") from None
    if len(raw) < 10:
        raise ValueError(f"{what} is not a Tauri {what}: its key line is too short")
    return raw[2:10]


def key_id_of_sig(sig_text: str) -> bytes:
    return _minisign_key_id(sig_text, "signature")


def key_id_of_pubkey(pub_text: str) -> bytes:
    return _minisign_key_id(pub_text, "public key")


def shown_key_id(key_id: bytes) -> str:
    """The id as minisign prints it in a key's comment (little-endian, upper-case hex)."""
    return key_id[::-1].hex().upper()


def sig_key_check(sig_text: str, pub_text: str) -> list:
    sig_id, pub_id = key_id_of_sig(sig_text), key_id_of_pubkey(pub_text)
    if sig_id == pub_id:
        return []
    return [
        f"the updater archive is signed with key {shown_key_id(sig_id)}, "
        f"but the app trusts key {shown_key_id(pub_id)}: no installed Mezkaa would accept this update"
    ]


def main(argv=None, root=None) -> int:
    root = Path(root) if root is not None else Path(__file__).resolve().parent.parent.parent
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("check").add_argument("tag")
    sub.add_parser("bump").add_argument("version")
    lj = sub.add_parser("latest-json")
    lj.add_argument("--version", required=True)
    lj.add_argument("--notes-file", required=True)
    lj.add_argument("--sig-file", required=True)
    lj.add_argument("--url", required=True)
    kc = sub.add_parser("sig-key-check")
    kc.add_argument("--sig-file", required=True)
    kc.add_argument("--pubkey-file", required=True)
    args = ap.parse_args(argv)
    try:
        if args.cmd == "check":
            problems = check(root, args.tag)
            for p in problems:
                print(p, file=sys.stderr)
            return 1 if problems else 0
        if args.cmd == "bump":
            bump(root, args.version)
            return 0
        if args.cmd == "sig-key-check":
            problems = sig_key_check(Path(args.sig_file).read_text(), Path(args.pubkey_file).read_text())
            for p in problems:
                print(f"error: {p}", file=sys.stderr)
            if not problems:
                print("the updater signature's key matches the public key")
            return 1 if problems else 0
        notes = Path(args.notes_file).read_text().strip()
        sig = Path(args.sig_file).read_text().strip()
        now = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
        print(json.dumps(latest_json(args.version, notes, sig, args.url, now), indent=2))
        return 0
    except (ValueError, OSError) as e:
        print(f"error: {e}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
