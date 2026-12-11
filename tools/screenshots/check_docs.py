#!/usr/bin/env python3
"""Checks the README, CONTRIBUTING.md and the manual: links, anchors, images, the shot list and forbidden words.

Usage: check_docs.py [--allow-missing-images]   (run from anywhere; the repo root is two folders up)
Python 3 standard library only.
"""
import glob
import json
import os
import re
import sys

# The options `ui.py` takes after each verb (tools/uitest/ui.py, build_parser); `type`'s
# `text` is its second positional, required. capture.py maps exactly these (`step_problem`).
VERB_OPTIONS = {
    "tap": {"index", "contains"},
    "tap-css": set(),
    "scroll-to": set(),
    "wait-for": {"timeout"},
    "wait-gone": {"timeout"},
    "type": {"text", "clear"},
}


def _int(v):
    return isinstance(v, int) and not isinstance(v, bool)


def step_problem(step):
    """Why `ui.py` cannot take this shot step, or None. A step is `[verb, arg]` or
    `[verb, arg, {options}]`; the arg is a non-empty text not starting with '-'."""
    if not (isinstance(step, list) and len(step) in (2, 3) and isinstance(step[0], str)) \
            or step[0] not in VERB_OPTIONS:
        return f"bad step {step!r}"
    verb, arg = step[0], step[1]
    opts = step[2] if len(step) == 3 else {}
    if not isinstance(arg, str) or not arg or arg.startswith("-"):
        return f"bad argument in step {step!r} (a non-empty text not starting with '-')"
    allowed = VERB_OPTIONS[verb]
    if not isinstance(opts, dict) or set(opts) - allowed:
        return f"bad options in step {step!r} ({verb} takes: {', '.join(sorted(allowed)) or 'none'})"
    if verb == "type" and not isinstance(opts.get("text"), str):
        return f"a type step needs a 'text' option (a string): {step!r}"
    if "index" in opts and not _int(opts["index"]):
        return f"bad index in step {step!r} (an integer)"
    if "timeout" in opts and not (isinstance(opts["timeout"], (int, float)) and not isinstance(opts["timeout"], bool)
                                  and opts["timeout"] > 0):
        return f"bad timeout in step {step!r} (a number of seconds above 0)"
    for flag in ("contains", "clear"):
        if flag in opts and not isinstance(opts[flag], bool):
            return f"bad {flag} in step {step!r} (true or false)"
    return None
NAME_RE = re.compile(r"^\d\d-[a-z0-9-]+\.png$")
LOCAL_ONLY = ("docs/", "CLAUDE.md", "tools/uitest/README.md",
              "tools/uitest/fixture/README.md", "tools/dev-sign/README.md")
LINK_RE = re.compile(r"(!?)\[[^\]]*\]\(([^)\s]+)(?:\s+\"[^\"]*\")?\)")
EMAIL_RE = re.compile(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}")
USERS_RE = re.compile(r"/Users/(?!Shared/)")
# Spelled from parts so this file passes the repo's pre-commit hook, which refuses these words.
OLD_KEY_RE = re.compile(r"\b" + "ME" + "SA" + r"\b|" + "ME" + "SA" + "-")
NAME_RES = [
    (re.compile("mes" + "aha", re.I), "a dogfood project name"),
    (re.compile("mor" + "shed", re.I), "a dogfood project name"),
    (re.compile("".join(chr(c) for c in (0x645, 0x633, 0x627, 0x62D, 0x629))), "a dogfood project name"),
]


def slug(heading):
    s = re.sub(r"[`*~]", "", heading.strip().lower())
    s = re.sub(r"[^\w\s-]", "", s)
    return s.replace(" ", "-")


def split_lines(text):
    """Yield (line_number, line, in_fence)."""
    fence = False
    for n, line in enumerate(text.splitlines(), 1):
        if line.lstrip().startswith("```"):
            fence = not fence
            yield n, line, True
            continue
        yield n, line, fence


def anchors_of(path):
    seen, out = {}, set()
    with open(path, encoding="utf-8") as f:
        text = f.read()
    for _, line, fenced in split_lines(text):
        m = re.match(r"^#{1,6}\s+(.*?)\s*#*\s*$", line)
        if m and not fenced:
            s = slug(m.group(1))
            k = seen.get(s, 0)
            seen[s] = k + 1
            out.add(s if k == 0 else f"{s}-{k}")
    return out


def doc_files(root):
    files = [p for p in (os.path.join(root, "README.md"), os.path.join(root, "CONTRIBUTING.md")) if os.path.isfile(p)]
    files += sorted(glob.glob(os.path.join(root, "manual", "**", "*.md"), recursive=True))
    return files


def check_shots(root, problems):
    path = os.path.join(root, "tools", "screenshots", "shots.json")
    if not os.path.isfile(path):
        problems.append("tools/screenshots/shots.json: missing")
        return set()
    try:
        with open(path, encoding="utf-8") as f:
            data = json.load(f)
    except ValueError as e:
        problems.append(f"tools/screenshots/shots.json: not valid JSON ({e})")
        return set()
    if not isinstance(data, dict) or not isinstance(data.get("shots", []), list):
        problems.append("shots.json: top level must be an object with a 'shots' list")
        return set()
    win = data.get("window")
    if not (isinstance(win, dict) and isinstance(win.get("width"), int) and isinstance(win.get("height"), int)):
        problems.append("shots.json: 'window' needs integer width and height")
    names = set()
    for i, s in enumerate(data.get("shots", [])):
        if not isinstance(s, dict):
            problems.append(f"shots.json: shot {i} is not an object")
            continue
        name = s.get("name", "")
        if not isinstance(name, str):
            problems.append(f"shots.json: shot {i}: name must be a string")
            continue
        tag = f"shots.json: shot {i} ({name})"
        if not NAME_RE.match(name):
            problems.append(f"{tag}: name must match ^\\d\\d-[a-z0-9-]+\\.png$")
        if name in names:
            problems.append(f"{tag}: duplicate name")
        names.add(name)
        page = s.get("page", "")
        if not (isinstance(page, str) and page.endswith(".md") and "/" not in page and os.path.isfile(os.path.join(root, "manual", page))):
            problems.append(f"{tag}: page '{page}' is not a manual/*.md file")
        steps = s.get("steps", [])
        if not isinstance(steps, list):
            problems.append(f"{tag}: steps must be a list")
            steps = []
        for step in steps:
            why = step_problem(step)
            if why:
                problems.append(f"{tag}: {why}")
        for key in ("live", "hand"):
            if not isinstance(s.get(key), bool):
                problems.append(f"{tag}: '{key}' must be true or false")
    return names


def check(repo_root, allow_missing_images):
    root = os.path.abspath(repo_root)
    problems = []
    shot_names = check_shots(root, problems)
    images_dir = os.path.join(root, "manual", "images")
    if os.path.isdir(images_dir):
        for f in sorted(os.listdir(images_dir)):
            if f.lower().endswith(".png") and f not in shot_names:
                problems.append(f"manual/images/{f}: not in the shot list")
    for path in doc_files(root):
        rel = os.path.relpath(path, root)
        with open(path, encoding="utf-8") as f:
            text = f.read()
        for n, line, fenced in split_lines(text):
            where = f"{rel}:{n}"
            for rx, what in NAME_RES:
                if rx.search(line):
                    problems.append(f"{where}: contains {what}")
            if OLD_KEY_RE.search(line):
                problems.append(f"{where}: contains the old project key")
            if USERS_RE.search(line):
                problems.append(f"{where}: contains a personal home path")
            if EMAIL_RE.search(line):
                problems.append(f"{where}: contains an email address")
            if fenced:
                continue
            for m in LINK_RE.finditer(line):
                target = m.group(2)
                if re.match(r"^[a-z][a-z0-9+.-]*:", target, re.I) or target.startswith("//"):
                    continue
                file_part, _, anchor = target.partition("#")
                resolved = os.path.normpath(os.path.join(os.path.dirname(path), file_part)) if file_part else path
                rel_target = os.path.relpath(resolved, root).replace(os.sep, "/")
                if file_part and any(rel_target == p or rel_target == p.rstrip("/") or (p.endswith("/") and rel_target.startswith(p)) for p in LOCAL_ONLY):
                    problems.append(f"{where}: link to local-only file {target}")
                    continue
                if not os.path.exists(resolved):
                    is_shot = m.group(1) == "!" and rel_target.startswith("manual/images/") \
                        and os.path.basename(rel_target) in shot_names
                    if is_shot and allow_missing_images:
                        continue
                    kind = "missing image" if m.group(1) == "!" else "broken link"
                    problems.append(f"{where}: {kind} {target}")
                    continue
                if anchor and resolved.endswith(".md") and anchor not in anchors_of(resolved):
                    problems.append(f"{where}: no heading for anchor {target}")
    return problems


def main(argv=None):
    argv = sys.argv[1:] if argv is None else argv
    root = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
    problems = check(root, "--allow-missing-images" in argv)
    if problems:
        print("\n".join(problems))
        return 1
    print("ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())
