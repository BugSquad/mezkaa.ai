#!/usr/bin/env python3
"""Re-shoots the manual's screenshots from the saved demo state with one command.

Usage: `python3 tools/screenshots/capture.py [--only NAME ...]` or `capture.py --list-hand`.

The run: restore the snapshot (`snapshot.py`), check the restored state is quiet
(a relaunch posts nothing to GitHub and spends no engine quota), start the demo
copy (`env.py --flavour demo start`), add the Tidepool project only when the
restored data has none, then for each shot of `shots.json` that is neither `live`
nor `hand`: reload, wait for the Chat screen, run its steps through `ui.py`
against the demo run folder, and save `manual/images/<name>`. The demo copy is
always stopped at the end (`env.py --flavour demo stop`, in `finally`), once a start
was tried. Prints `shot: <name>` or `FAILED: <name>: <why>` per shot, then the
skipped `live` and `hand` lists. Exits 1 when anything failed.

`--list-hand` prints each `hand` shot's name and note, and starts nothing.

After a capture, run `compress.py` on the new images before committing them.

Runs OUTSIDE the command sandbox (it starts the app and restores the data folder
and /Users/Shared/tidepool). Its tests run inside it with fake runners only.
Python standard library only; never `shell=True`.
"""
import argparse
import json
import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import check_docs  # noqa: E402
import snapshot  # noqa: E402  (puts tools/uitest on the path)
import env  # noqa: E402

REPO_ROOT = snapshot.REPO_ROOT
SHOTS_PATH = os.path.join(HERE, "shots.json")
UI_SCRIPT = os.path.join(REPO_ROOT, "tools", "uitest", "ui.py")
ENV_SCRIPT = os.path.join(REPO_ROOT, "tools", "uitest", "env.py")
DEMO_RUN_DIR = env.default_run_dir(REPO_ROOT, env.DEMO)
IMAGES = "manual/images"  # relative to the repo root, as `ui.py shot` takes it
# The first text of the Chat screen (its Chats / Notifications switch,
# src/chat/ChatScreen.tsx), where the app opens after every reload.
CHAT_FIRST_TEXT = "Chats"
CHAT_WAIT = 30


class Deps:
    """Everything capture does to the system. Tests pass fakes.

    restore() -> why it failed, or None; quiet() -> [problem]; has_project() -> bool;
    env(sub) -> exit code of `env.py --flavour demo <sub>`; ui(argv) -> (exit code,
    output) of `ui.py --run-dir <demo run folder> <argv>`; out(line)."""

    def __init__(self, restore, quiet, has_project, env, ui, out):
        self.restore = restore
        self.quiet = quiet
        self.has_project = has_project
        self.env = env
        self.ui = ui
        self.out = out


def plan(shots, only):
    """The shots to take, in the list's order: neither `live` nor `hand`, and only
    those named in `only` when it is not empty. Raises ValueError on a name the
    list does not have."""
    items = [s for s in shots.get("shots", []) if isinstance(s, dict)]
    known = {s.get("name") for s in items}
    unknown = [n for n in only if n not in known]
    if unknown:
        raise ValueError("not in the shot list: %s" % ", ".join(unknown))
    return [s for s in items if not s.get("live") and not s.get("hand") and (not only or s.get("name") in only)]


def skipped(shots, only):
    """(live names, hand names) among the shots `only` selects (all when empty)."""
    items = [s for s in shots.get("shots", []) if isinstance(s, dict) and (not only or s.get("name") in only)]
    return ([s["name"] for s in items if s.get("live")], [s["name"] for s in items if s.get("hand")])


def step_argv(step):
    """The `ui.py` argv of one step `[verb, arg]` or `[verb, arg, {options}]`.
    Raises ValueError on anything `ui.py` cannot take: the rule is check_docs's
    `step_problem`, so a step the checker passes is one capture can run."""
    why = check_docs.step_problem(step)
    if why:
        raise ValueError(why)
    verb, arg = step[0], step[1]
    opts = step[2] if len(step) == 3 else {}
    argv = [verb, arg]
    if verb == "type":
        argv.append(opts["text"])
        if opts.get("clear"):
            argv.append("--clear")
    elif verb == "tap":
        if "index" in opts:
            argv += ["--index", str(opts["index"])]
        if opts.get("contains"):
            argv.append("--contains")
    elif verb in ("wait-for", "wait-gone") and "timeout" in opts:
        argv += ["--timeout", str(opts["timeout"])]
    return argv


class _ShotFailed(Exception):
    pass


def _ui(deps, argv):
    code, output = deps.ui(argv)
    if code != 0:
        last = (output or "").strip().splitlines()
        raise _ShotFailed("%s: %s" % (" ".join(argv), last[-1] if last else "ui.py exited %s" % code))


def _shoot(deps, shot):
    _ui(deps, ["reload"])
    _ui(deps, ["wait-for", CHAT_FIRST_TEXT, "--timeout", str(CHAT_WAIT)])
    for step in shot.get("steps") or []:
        _ui(deps, step_argv(step))
    _ui(deps, ["shot", "%s/%s" % (IMAGES, shot["name"])])


def capture(shots, only, deps):
    """The whole run; returns the exit code."""
    out = deps.out
    try:
        todo = plan(shots, only)
    except ValueError as e:
        out("FAILED: --only: %s" % e)
        return 1
    live, hand = skipped(shots, only)
    if not todo:  # nothing to shoot: restore nothing, start nothing
        out("nothing to shoot")
        out("skipped (live): %s" % (", ".join(live) or "none"))
        out("skipped (hand): %s" % (", ".join(hand) or "none"))
        return 0
    why = deps.restore()
    if why:
        out("FAILED: restore: %s" % why)
        return 1
    problems = deps.quiet()
    if problems:
        for p in problems:
            out("FAILED: quiet: %s" % p)
        return 1
    failed = False
    try:
        code = deps.env("start")
        if code != 0:
            out("FAILED: start: env.py exited %s" % code)
            return 1
        try:
            present = deps.has_project()
        except Exception as e:  # sqlite3.Error, OSError: the app is still stopped below
            out("FAILED: add-project check: %s: %s" % (type(e).__name__, e))
            return 1
        if not present:
            code = deps.env("add-project")
            if code != 0:
                out("FAILED: add-project: env.py exited %s" % code)
                return 1
        for shot in todo:
            try:
                _shoot(deps, shot)
                out("shot: %s" % shot["name"])
            except Exception as e:  # one shot's failure never stops the rest
                failed = True
                out("FAILED: %s: %s" % (shot["name"], e))
    finally:
        code = deps.env("stop")
        if code != 0:
            failed = True
            out("FAILED: stop: env.py exited %s; run `env.py --flavour demo cleanup`" % code)
    out("skipped (live): %s" % (", ".join(live) or "none"))
    out("skipped (hand): %s" % (", ".join(hand) or "none"))
    return 1 if failed else 0


# ---------------------------------------------------------------- real runners

def ui_command(argv):
    return [sys.executable, UI_SCRIPT, "--run-dir", DEMO_RUN_DIR] + list(argv)


def env_command(sub):
    return [sys.executable, ENV_SCRIPT, "--flavour", "demo", sub]


def real_ui(argv):
    r = subprocess.run(ui_command(argv), stdin=subprocess.DEVNULL, capture_output=True, text=True)
    return r.returncode, (r.stdout or "") + (r.stderr or "")


def real_env(sub):
    return subprocess.run(env_command(sub), stdin=subprocess.DEVNULL).returncode


def _restore_only():
    # The restored state's problems are not returned here: capture runs the quiet check itself next.
    snapshot.restore_unchecked(snapshot.SNAPSHOT_DIR, snapshot.DEMO_DATA_DIR, snapshot.PROJECT_DIR)
    return None


def real_restore():
    return snapshot.checked(snapshot.demo_app_running, _restore_only)


def real_deps(out):
    return Deps(
        restore=real_restore,
        quiet=lambda: snapshot.quiet_problems(snapshot.DEMO_DATA_DIR, snapshot.PROJECT_DIR),
        has_project=lambda: snapshot.has_project(snapshot.DEMO_DATA_DIR, snapshot.PROJECT_DIR, snapshot.PROJECT_NAME),
        env=real_env, ui=real_ui, out=out)


def main(argv=None, deps=None, shots=None, out=None):
    p = argparse.ArgumentParser(prog="capture.py", description="Re-shoot the manual's screenshots from the demo snapshot.")
    p.add_argument("--only", nargs="+", default=[], metavar="NAME", help="take only these shots")
    p.add_argument("--list-hand", action="store_true", help="print the hand shots and their notes, start nothing")
    a = p.parse_args(argv)
    out = out or (lambda line: print(line, flush=True))
    if shots is None:
        with open(SHOTS_PATH, encoding="utf-8") as f:
            shots = json.load(f)
    if a.list_hand:
        for s in shots.get("shots", []):
            if isinstance(s, dict) and s.get("hand"):
                out("%s: %s" % (s.get("name"), s.get("note", "")))
        return 0
    return capture(shots, a.only, deps or real_deps(out))


if __name__ == "__main__":
    sys.exit(main())
