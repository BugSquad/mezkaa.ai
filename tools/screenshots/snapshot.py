#!/usr/bin/env python3
"""Saves and restores the demo state the manual's screenshots are taken from.

Usage: `python3 tools/screenshots/snapshot.py save|restore`. Prints `ok: <action>` or
`FAILED: <action>: <why>`; exits 1 on a failure.

- `save` copies the demo copy's data folder (`env.DEMO_DATA_DIR`) and the demo
  project (`/Users/Shared/tidepool`, its `.git` and `.mezkaa/` included) into
  `.superpowers/manual-demo/snapshot/{data,project}`.
- `restore` replaces the data folder and the project with that snapshot.

Both refuse while the demo app runs, and touch only those two exact paths
(`refuse_reason`). `save` also refuses a state that is not quiet
(`quiet_problems`): one whose relaunch would post to GitHub or spend engine quota.
`restore` reports a restored state that is not quiet. Every copy keeps symlinks as
links (never followed) and is made in a temp sibling first, then renamed into
place, so a failed copy leaves the old tree whole; a restore copies both trees
before it replaces either.

Runs OUTSIDE the command sandbox (it writes the app data folder and /Users/Shared).
Its tests run inside it, on temp folders only. Python standard library only.
"""
import json
import os
import shutil
import sqlite3
import sys
import urllib.parse
import uuid

HERE = os.path.dirname(os.path.abspath(__file__))
REPO_ROOT = os.path.dirname(os.path.dirname(HERE))
sys.path.insert(0, os.path.join(REPO_ROOT, "tools", "uitest"))
import env  # noqa: E402

DEMO_DATA_DIR = env.DEMO_DATA_DIR
PROJECT_DIR = env.DEMO.project_dir
PROJECT_NAME = env.DEMO.project_name
SNAPSHOT_DIR = os.path.join(REPO_ROOT, ".superpowers", "manual-demo", "snapshot")
DB_FILE = "mezkaa.db"  # db::DB_FILE (src-tauri/src/db.rs)


# ------------------------------------------------------------------ refusals

def refuse_reason(data_dir, project_dir, app_running):
    """Why save or restore must not run, or None. Only the exact demo paths pass."""
    if app_running:
        return "the demo app is running; stop it first (env.py --flavour demo stop)"
    if not isinstance(data_dir, str) or not data_dir or os.path.normpath(data_dir) != DEMO_DATA_DIR:
        return "%r is not the demo data folder %s" % (data_dir, DEMO_DATA_DIR)
    if not isinstance(project_dir, str) or not project_dir or os.path.normpath(project_dir) != PROJECT_DIR:
        return "%r is not the demo project %s" % (project_dir, PROJECT_DIR)
    return None


def demo_app_running(repo=REPO_ROOT):
    """Whether the demo app runs: env.py's own finder for the demo binary, or the
    demo state file's app pid while it is alive and still that binary. Raises when
    the process list cannot be read (the caller then refuses)."""
    binary = env.binary_path(repo, env.DEMO)
    if env.find_test_apps_in(env.real_list_processes(), binary, os.getpid()):
        return True
    try:
        with open(os.path.join(env.default_run_dir(repo, env.DEMO), "state.json"), encoding="utf-8") as f:
            state = json.load(f)
    except (OSError, ValueError):
        return False
    pid = state.get("app_pid") if isinstance(state, dict) else None
    if not isinstance(pid, int) or isinstance(pid, bool) or pid <= 0 or not env.real_alive(pid):
        return False
    return env.matches_binary(env.real_command_of(pid), binary)


# --------------------------------------------------------------- quiet check

def _listed_components(data_dir, project_dir):
    """The demo project's component paths as the database lists them, by position:
    `project_group_components` (src-tauri/src/db.rs, `migrate`) for every project
    group named PROJECT_NAME or with a component at or under `project_dir`. None
    when there is no database, the tables cannot be read, or no such project is
    listed (capture then adds the project, whose folders the app reads too)."""
    db = os.path.join(data_dir, DB_FILE)
    if not os.path.exists(db):
        return None
    try:
        rows = _query_ro(db, "SELECT c.group_id, c.path, g.name FROM project_group_components c"
                             " LEFT JOIN project_groups g ON g.id = c.group_id ORDER BY c.group_id, c.position")
    except sqlite3.Error:
        return None
    top = os.path.normpath(project_dir)
    groups = {gid for gid, path, name in rows
              if name == PROJECT_NAME or (isinstance(path, str)
                                          and (os.path.normpath(path) == top or path.startswith(top + os.sep)))}
    if not groups:
        return None
    return [path for gid, path, _ in rows if gid in groups and isinstance(path, str)]


def _components(data_dir, project_dir):
    """(component folders to check, problems). The database's list when it can be
    read (a listed folder that is missing is a problem), else the folder scan."""
    listed = _listed_components(data_dir, project_dir)
    if listed is None:
        return _scanned_components(project_dir), []
    found, problems = [], []
    for path in listed:
        if os.path.isdir(path) and not os.path.islink(path):
            found.append(path)
        else:
            problems.append("a component the project lists is missing or not a folder: %s" % path)
    return found, problems


def _scanned_components(project_dir):
    """The project folder and each folder one level down that holds a `.mezkaa/`
    folder (hidden folders and links skipped)."""
    out = []
    if os.path.isdir(os.path.join(project_dir, ".mezkaa")):
        out.append(project_dir)
    try:
        names = sorted(os.listdir(project_dir))
    except OSError:
        names = []
    for name in names:
        p = os.path.join(project_dir, name)
        if name.startswith(".") or os.path.islink(p) or not os.path.isdir(p):
            continue
        if os.path.isdir(os.path.join(p, ".mezkaa")):
            out.append(p)
    return out


def _json_files(folder):
    try:
        names = sorted(os.listdir(folder))
    except OSError:
        return []
    return [n for n in names if n.endswith(".json") and os.path.isfile(os.path.join(folder, n))]


def _read_json(path):
    try:
        with open(path, encoding="utf-8") as f:
            return json.load(f), None
    except (OSError, ValueError) as e:
        return None, "%s: %s" % (type(e).__name__, e)


def _branch_tip(root, branch):
    """The commit `refs/heads/<branch>` names in the component's own `.git` folder:
    (hash, None), (None, None) when the branch is not there, (None, why) when the
    repository cannot be read this way (a `.git` file, a ref that is not a hash)."""
    git_dir = os.path.join(root, ".git")
    if not os.path.isdir(git_dir) or os.path.islink(git_dir):
        return None, "%s is not a plain .git folder" % git_dir
    ref = "refs/heads/" + branch
    loose = os.path.join(git_dir, *ref.split("/"))
    if os.path.isfile(loose):
        try:
            with open(loose, encoding="utf-8") as f:
                text = f.read().strip()
        except OSError as e:
            return None, str(e)
        if len(text) in (40, 64) and all(c in "0123456789abcdef" for c in text):
            return text, None
        return None, "%s is not a commit hash" % loose
    try:
        with open(os.path.join(git_dir, "packed-refs"), encoding="utf-8") as f:
            for line in f:
                parts = line.strip().split(" ")
                if len(parts) == 2 and parts[1] == ref:
                    return parts[0], None
    except FileNotFoundError:
        pass
    except OSError as e:
        return None, str(e)
    return None, None


# The required fields of `delivery::PrRecord` (src-tauri/src/delivery.rs): a
# `.mezkaa/features/*.json` without them is not a PR record (pulls::load_saved skips it).
PR_RECORD_KEYS = ("component", "repo", "url", "base", "incomplete")


def quiet_problems(data_dir, project_dir):
    """What would make a relaunch of the demo copy post to GitHub or spend engine
    quota, read from disk only; [] when the state is quiet."""

    def rel(path):
        return os.path.relpath(path, project_dir)

    roots, problems = _components(data_dir, project_dir)
    for root in roots:
        # src-tauri/src/answers.rs: an accepted answer is a record
        # `<root>/.mezkaa/answers/<story>.json` (`answers::Answer`), whose `state` is
        # `waiting` until a run takes it (`in_force`). A waiting one is carried out at
        # launch (`answer_run::pump`), which starts a run.
        folder = os.path.join(root, ".mezkaa", "answers")
        for name in _json_files(folder):
            path = os.path.join(folder, name)
            rec, why = _read_json(path)
            if why or not isinstance(rec, dict):
                problems.append("an answer record cannot be read: %s (%s)" % (rel(path), why or "not an object"))
            elif rec.get("state") != "in_force":
                problems.append("an answer waits to be carried out: %s (%s, state %r)"
                                % (rel(path), rec.get("story"), rec.get("state")))

        # src-tauri/src/pr_summary.rs: a PR record `<root>/.mezkaa/features/<slug>.json`
        # (delivery::PrRecord) has its description's stored outcome beside it,
        # `<slug>.pr-summary` (`pr_summary::StoredSummary`: `head`, `engine`, `at_ms`,
        # `outcome` = {"Written": ...} or {"Failed": "<kind>"}). The launch pass
        # (`pr_summary_run::refresh_on`) runs the summary again, an engine run and a PR
        # edit, unless the stored outcome is for `feature/<slug>`'s tip; a stored failure
        # waits for the user's Refresh, which runs it again.
        folder = os.path.join(root, ".mezkaa", "features")
        for name in _json_files(folder):
            rec, _ = _read_json(os.path.join(folder, name))
            if not (isinstance(rec, dict) and all(k in rec for k in PR_RECORD_KEYS)):
                continue
            slug = name[:-len(".json")]
            spath = os.path.join(folder, slug + ".pr-summary")
            if not os.path.exists(spath):
                problems.append("a PR has no stored summary: %s" % rel(spath))
                continue
            stored, why = _read_json(spath)
            outcome = stored.get("outcome") if isinstance(stored, dict) else None
            if why or not isinstance(outcome, dict):
                problems.append("a PR summary cannot be read: %s (%s)" % (rel(spath), why or "no outcome"))
                continue
            if "Written" not in outcome:
                problems.append("a PR summary is a stored failure: %s (%s)" % (rel(spath), outcome.get("Failed", outcome)))
                continue
            tip, why = _branch_tip(root, "feature/" + slug)
            if why:
                problems.append("cannot read feature/%s to compare with its summary: %s" % (slug, why))
            elif tip is not None and tip != stored.get("head"):
                problems.append("a PR summary was written for an older tip of feature/%s: %s" % (slug, rel(spath)))

    # src-tauri/src/feedback_store.rs: the table `feedback_rounds` (created by
    # db::migrate, src-tauri/src/db.rs) in `<data_dir>/mezkaa.db`. `ended` is NULL until
    # the round ends (`in_pr`, `dropped`, `not_delivered`); a round in the PR stays open
    # while its summary comment is owed, and the next check posts it
    # (`feedback_run::settle`). Every round not ended is counted: each owes a summary
    # once it reaches the PR.
    db = os.path.join(data_dir, DB_FILE)
    if os.path.exists(db):
        try:
            rows = _query_ro(db, "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'feedback_rounds'")
            if rows:
                for slug, n, ticket in _query_ro(
                        db, "SELECT slug, n, ticket FROM feedback_rounds WHERE ended IS NULL ORDER BY group_id, slug, n"):
                    problems.append("a feedback round's summary is still owed: %s round %s (%s)" % (slug, n, ticket))
        except sqlite3.Error as e:
            problems.append("%s cannot be read: %s" % (db, e))
    return problems


def _query_ro(db, sql, args=()):
    """One query on the database opened read-only (`file:…?mode=ro`)."""
    conn = sqlite3.connect("file:%s?mode=ro" % urllib.parse.quote(os.path.abspath(db)), uri=True)
    try:
        return conn.execute(sql, args).fetchall()
    finally:
        conn.close()


def has_project(data_dir, project_dir, name):
    """Whether the data folder's database holds a project named `name` or one with a
    component at `project_dir`. False when there is no database."""
    db = os.path.join(data_dir, DB_FILE)
    if not os.path.exists(db):
        return False
    if _query_ro(db, "SELECT 1 FROM project_groups WHERE name = ? LIMIT 1", (name,)):
        return True
    return bool(_query_ro(db, "SELECT 1 FROM project_group_components WHERE path = ? LIMIT 1", (project_dir,)))


# -------------------------------------------------------------------- copies

def _refuse_link(path):
    if os.path.islink(path):
        raise OSError("refused: %s is a symbolic link" % path)


def _warn_stderr(line):
    print("warning: %s" % line, file=sys.stderr, flush=True)


def _move_in(tmp, dst):
    """Renames `tmp` into `dst`. The old `dst` is first moved aside to a fresh
    `<dst>.old-<id>` and put back when the rename fails. Returns the aside path
    (None when there was no old `dst`); the caller drops it or rolls back."""
    old = None
    if os.path.lexists(dst):
        old = "%s.old-%s" % (dst, uuid.uuid4().hex)
        os.rename(dst, old)
    try:
        os.rename(tmp, dst)
    except BaseException:
        if old is not None:
            os.rename(old, dst)
        raise
    return old


def _roll_back(dst, old):
    """Undoes a `_move_in`: the new `dst` is removed and `old` (if any) put back."""
    gone = "%s.failed-%s" % (dst, uuid.uuid4().hex)
    os.rename(dst, gone)
    if old is not None:
        os.rename(old, dst)
    shutil.rmtree(gone, ignore_errors=True)


def _drop_old(old, warn):
    """Removes the aside copy after a swap that succeeded; one that cannot be
    removed is only a warning naming it (the swap itself is done)."""
    if old is None:
        return
    shutil.rmtree(old, ignore_errors=True)
    if os.path.lexists(old):
        (warn or _warn_stderr)("the old copy %s could not be removed; delete it by hand" % old)


def _swap_in(tmp, dst, warn=None):
    _drop_old(_move_in(tmp, dst), warn)


def _copy_to_temp(src, dst):
    """Copies `src` (a real folder, not a link) to a fresh temp sibling of `dst`,
    links kept as links; returns its path. Removes the temp on failure."""
    _refuse_link(src)
    _refuse_link(dst)
    if not os.path.isdir(src):
        raise FileNotFoundError("%s is not a folder" % src)
    tmp = "%s.tmp-%s" % (dst, uuid.uuid4().hex)
    try:
        shutil.copytree(src, tmp, symlinks=True)
    except BaseException:
        shutil.rmtree(tmp, ignore_errors=True)
        raise
    return tmp


def copy_tree(src, dst, warn=None):
    """Replaces `dst` with a copy of `src`, symlinks kept as links; a failed copy
    leaves the old `dst` whole."""
    _swap_in(_copy_to_temp(src, dst), dst, warn)


def save_unchecked(snapshot_dir, data_dir, project_dir, warn=None):
    """Copies the data folder and the project into `snapshot_dir/{data,project}`
    when the state is quiet; returns why not, or None. The whole snapshot folder is
    built beside the old one, then renamed over it."""
    problems = quiet_problems(data_dir, project_dir)
    if problems:
        return "the demo state is not quiet: " + "; ".join(problems)
    parent = os.path.dirname(snapshot_dir)
    _refuse_link(parent)
    os.makedirs(parent, exist_ok=True)
    _refuse_link(snapshot_dir)
    tmp = "%s.tmp-%s" % (snapshot_dir, uuid.uuid4().hex)
    os.mkdir(tmp)
    try:
        for src, name in ((data_dir, "data"), (project_dir, "project")):
            _refuse_link(src)
            if not os.path.isdir(src):
                raise FileNotFoundError("%s is not a folder" % src)
            shutil.copytree(src, os.path.join(tmp, name), symlinks=True)
        old = _move_in(tmp, snapshot_dir)
    except BaseException:
        shutil.rmtree(tmp, ignore_errors=True)
        raise
    _drop_old(old, warn)
    return None


def restore_unchecked(snapshot_dir, data_dir, project_dir, warn=None):
    """Replaces the data folder and the project with the snapshot's copies; returns
    the restored state's quiet problems. Both are copied before either is replaced,
    and both old trees are kept aside until both swaps succeeded: when the second
    swap fails, the first is rolled back, so the two never come from different states."""
    _refuse_link(os.path.dirname(snapshot_dir))
    _refuse_link(snapshot_dir)
    temps = []
    try:
        for name, dst in (("data", data_dir), ("project", project_dir)):
            temps.append((_copy_to_temp(os.path.join(snapshot_dir, name), dst), dst))
    except BaseException:
        for tmp, _ in temps:
            shutil.rmtree(tmp, ignore_errors=True)
        raise
    done = []  # (dst, old) of each swap made
    try:
        for tmp, dst in temps:
            done.append((dst, _move_in(tmp, dst)))
    except BaseException:
        for tmp, _ in temps[len(done):]:
            shutil.rmtree(tmp, ignore_errors=True)
        for dst, old in reversed(done):
            _roll_back(dst, old)
        raise
    for _, old in done:
        _drop_old(old, warn)
    return quiet_problems(data_dir, project_dir)


def checked(app_running, action):
    """Runs `action` (no arguments; returns why it failed, or None) only when the
    demo app is not running; returns why it refused or failed, or None."""
    try:
        running = app_running()
    except Exception as e:
        return "cannot tell whether the demo app runs: %s" % e
    why = refuse_reason(DEMO_DATA_DIR, PROJECT_DIR, running)
    if why:
        return why
    try:
        return action()
    except OSError as e:
        return "%s: %s" % (type(e).__name__, e)


def real_save():
    return save_unchecked(SNAPSHOT_DIR, DEMO_DATA_DIR, PROJECT_DIR)


def real_restore():
    problems = restore_unchecked(SNAPSHOT_DIR, DEMO_DATA_DIR, PROJECT_DIR)
    return ("restored, but the state is not quiet: " + "; ".join(problems)) if problems else None


def main(argv=None, app_running=demo_app_running, out=None, save=real_save, restore=real_restore):
    argv = sys.argv[1:] if argv is None else argv
    out = out or (lambda line: print(line, flush=True))
    if len(argv) != 1 or argv[0] not in ("save", "restore"):
        out("usage: snapshot.py save|restore")
        return 1
    action = argv[0]
    why = checked(app_running, save if action == "save" else restore)
    if why:
        out("FAILED: %s: %s" % (action, why))
        return 1
    out("ok: %s" % action)
    return 0


if __name__ == "__main__":
    sys.exit(main())
