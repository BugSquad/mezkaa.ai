#!/usr/bin/env python3
"""Shrinks the manual's screenshots before they are committed.

Usage: `python3 tools/screenshots/compress.py [FILE ...]`. With no file it
compresses every `.png` in `manual/images/`.

Two passes, in place:
1. `pngquant` reduces each image to a palette (quality 80-95, slowest and best
   speed). It keeps the original when the result would be larger or worse than
   80, so running it again on a compressed image changes little.
2. `oxipng` then recompresses each file without loss and strips metadata.

The two together take a 1280x832 screen from about 1 MB to about 150 KB.
Install them with `brew install pngquant oxipng`. If either is missing, nothing
is changed and the script exits 1.

Python standard library only; never `shell=True`.
"""
import argparse
import glob
import os
import shutil
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
REPO_ROOT = os.path.dirname(os.path.dirname(HERE))
IMAGES_DIR = os.path.join(REPO_ROOT, "manual", "images")
TOOLS = ("pngquant", "oxipng")
INSTALL = "brew install pngquant oxipng"


def missing_tools(which=shutil.which):
    """The names of TOOLS not found on PATH, in order."""
    return [t for t in TOOLS if not which(t)]


def commands(paths):
    """The argv lists to run, in order, on `paths` (non-empty)."""
    files = list(paths)
    return [
        ["pngquant", "--quality=80-95", "--speed", "1", "--skip-if-larger",
         "--strip", "--force", "--ext", ".png", "--"] + files,
        ["oxipng", "-q", "-o", "4", "--strip", "safe", "--"] + files,
    ]


def default_paths(images_dir=IMAGES_DIR):
    return sorted(glob.glob(os.path.join(images_dir, "*.png")))


def _size(paths):
    return sum(os.path.getsize(p) for p in paths if os.path.isfile(p))


def main(argv=None, run=None, which=shutil.which, out=None):
    p = argparse.ArgumentParser(prog="compress.py", description="Compress the manual's PNG screenshots in place.")
    p.add_argument("files", nargs="*", metavar="FILE", help="PNG files (default: every manual/images/*.png)")
    a = p.parse_args(argv)
    out = out or (lambda line: print(line, flush=True))
    run = run or (lambda argv: subprocess.run(argv).returncode)
    gone = missing_tools(which)
    if gone:
        out("missing: %s (install with: %s)" % (", ".join(gone), INSTALL))
        return 1
    paths = a.files or default_paths()
    if not paths:
        out("no PNG files to compress")
        return 0
    not_png = [f for f in paths if not f.lower().endswith(".png")]
    if not_png:
        out("not a PNG: %s" % ", ".join(not_png))
        return 1
    before = _size(paths)
    for argv in commands(paths):
        code = run(argv)
        # pngquant exits 98/99 when it kept a file (larger, or under quality 80): not a failure.
        ok = (0, 98, 99) if argv[0] == "pngquant" else (0,)
        if code not in ok:
            out("FAILED: %s exited %d" % (argv[0], code))
            return 1
    after = _size(paths)
    out("compressed %d file(s): %.1f MB -> %.1f MB" % (len(paths), before / 1e6, after / 1e6))
    return 0


if __name__ == "__main__":
    sys.exit(main())
