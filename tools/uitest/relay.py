"""The relay: answers the helper's request files by driving the test app.

Job: watch `<run-dir>/req/*.json`, run each request through the WebDriver
`Driver`, write `<run-dir>/res/<id>.json`, delete the request. Started by
`env.py start`. Runs OUTSIDE the sandbox (it connects to the app's local port).
Standard library only.

The project `add-project` creates comes from the relay's own command line
(`--project-dir`, `--project-name`, which `env.py start` sets from its flavour),
never from a request; without them it is `<run-dir>/project`, "UI Test Project".
"""
import argparse
import json
import os
import re
import stat
import sys
import time
import uuid

import wd


def _one_line(s) -> str:
    return " ".join(str(s).split()) or "error"


def _strict_root(root):
    """The root with its own parents resolved but the root itself NOT followed."""
    root = os.path.abspath(root)
    return os.path.join(os.path.realpath(os.path.dirname(root)), os.path.basename(root))


def _roots_for_shots(repo_root, run_dir, manual_images=False):
    """`manual/images` is a root only for the demo copy's relay (`--manual-images`)."""
    roots = [os.path.join(repo_root, "docs", "superpowers", "tests"),
             os.path.join(repo_root, ".superpowers", "uitest", "run")]
    if manual_images:
        roots.append(os.path.join(repo_root, "manual", "images"))
    if run_dir:
        roots.append(run_dir)
    return roots


def _under(path, root):
    """Parts of `path` below `root` ([] when equal), or None when outside it.
    Tries the root as written and with its parents resolved."""
    for cand in (os.path.abspath(root), _strict_root(root)):
        if path == cand:
            return cand, []
        if path.startswith(cand + os.sep):
            return cand, path[len(cand) + 1:].split(os.sep)
    return None


def safe_write(final_path, data: bytes, root, create_dirs=False):
    """The one function through which the relay writes any file.

    Refuses unless the folder is a real directory (no symlink) under `root`;
    writes a unique temp file there with O_EXCL|O_NOFOLLOW and renames it onto
    the final name, which must not be a symlink."""
    final = os.path.abspath(final_path)
    hit = _under(os.path.dirname(final), root)
    if hit is None:
        raise wd.WdError("refused: %s is outside the allowed folder" % final_path)
    cand, parts = hit
    cur = _strict_root(root)
    if cand != os.path.abspath(root) and cand != cur:
        raise wd.WdError("refused: %s is outside the allowed folder" % final_path)
    for i, part in enumerate([None] + parts):
        if part is not None:
            cur = os.path.join(cur, part)
        try:
            st = os.lstat(cur)
        except FileNotFoundError:
            if not create_dirs:
                raise wd.WdError("refused: folder %s does not exist" % cur)
            os.makedirs(cur, exist_ok=True)  # parents of the root hold no links; below it, one level
            st = os.lstat(cur)
        if not stat.S_ISDIR(st.st_mode):
            raise wd.WdError("refused: %s is a link or not a folder" % cur)
    try:
        if stat.S_ISLNK(os.lstat(final).st_mode):
            raise wd.WdError("refused: %s is a link" % final_path)
    except FileNotFoundError:
        pass
    tmp = os.path.join(cur, ".%s.%s.tmp" % (os.path.basename(final), uuid.uuid4().hex))
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o644)
    try:
        with os.fdopen(fd, "wb") as f:
            f.write(data)
        os.rename(tmp, final)
    except BaseException:
        try:
            os.remove(tmp)
        except OSError:
            pass
        raise


def _shot_target(repo_root, run_dir, path, manual_images=False):
    if not isinstance(path, str) or not path:
        raise wd.WdError("a path is required")
    full = os.path.abspath(os.path.join(repo_root, path))
    for root in _roots_for_shots(repo_root, run_dir, manual_images):
        if _under(os.path.dirname(full), root) is not None:
            return root, full
    raise wd.WdError("refused: %s is outside the folders this relay may write" % path)


PROJECT_NAME = "UI Test Project"


def _add_project(driver, run_dir, project_dir=None, project_name=None):
    """Create the project: `project_dir` named `project_name`, both from the relay's
    command line, else `<run-dir>/project` named PROJECT_NAME. The payload is built
    here; nothing from the request reaches it."""
    if project_dir is None:
        if not run_dir:
            raise wd.WdError("refused: the relay has no run folder")
        path = os.path.join(os.path.abspath(run_dir), "project")
    else:
        path = os.path.abspath(project_dir)
    name = PROJECT_NAME if project_name is None else project_name
    if not isinstance(name, str) or not name.strip():
        raise wd.WdError("refused: the project has no name")
    try:
        real = stat.S_ISDIR(os.lstat(path).st_mode)
    except OSError:
        real = False
    if not real:
        raise wd.WdError("refused: %s is not a real folder" % path)
    return driver.invoke("create_project_group", {
        "name": name, "projectType": "coding",
        "components": [{"path": path, "adopt": True}],
    })


def _dispatch(driver, repo_root, run_dir, cmd, a, project_dir=None, project_name=None, manual_images=False):
    """The fixed list of actions. No page script and no app command by name."""
    if cmd == "list":
        return driver.controls()
    if cmd == "tap":
        return driver.tap(a["text"], a.get("index"), bool(a.get("contains", False)))
    if cmd == "tap-css":
        return driver.tap_css(a["selector"])
    if cmd == "type":
        return driver.type(a["selector"], a["text"], bool(a.get("clear", False)))
    if cmd == "scroll-to":
        return driver.scroll_to(a["text"])
    if cmd == "text":
        return driver.text(a["selector"])
    if cmd == "wait-for":
        return driver.wait_for(a["text"], float(a.get("timeout", 15)))
    if cmd == "wait-gone":
        return driver.wait_gone(a["text"], float(a.get("timeout", 15)))
    if cmd == "shot":
        root, full = _shot_target(repo_root, run_dir, a.get("path"), manual_images)
        data = driver.shot_bytes()
        safe_write(full, data, root, create_dirs=True)
        return full
    if cmd == "count":
        return driver.count(a["selector"])
    if cmd == "attr":
        return driver.attr(a["selector"], a["name"])
    if cmd == "add-project":
        return _add_project(driver, run_dir, project_dir, project_name)
    if cmd == "reload":
        return driver.reload()
    if cmd == "close-window":
        return driver.close_window()
    raise wd.WdError("unknown command: %s" % cmd)


def handle(driver, repo_root, request: dict, run_dir=None, project_dir=None, project_name=None,
           manual_images=False) -> dict:
    """Answers one request. `project_dir` and `project_name` come from the relay's
    command line only."""
    rid = request.get("id") if isinstance(request, dict) else None
    try:
        cmd = request["cmd"]
        args = request.get("args") or {}
        try:
            value = _dispatch(driver, repo_root, run_dir, cmd, args, project_dir, project_name, manual_images)
        except wd.WdError as e:
            if e.code != wd.INVALID_SESSION:
                raise
            driver.open()
            value = _dispatch(driver, repo_root, run_dir, cmd, args, project_dir, project_name, manual_images)
        return {"id": rid, "ok": True, "value": value}
    except Exception as e:  # never let one request stop the relay
        msg = _one_line(e)
        if isinstance(e, KeyError):
            msg = "missing argument: %s" % e
        return {"id": rid, "ok": False, "error": msg}


_STEM = re.compile(r"^[0-9A-Za-z_-]+$")
STALE_ERROR = "relay restarted before this request finished"


MAX_REQUEST_BYTES = 1024 * 1024
_DIR_FLAGS = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
# A symlinked or non-folder run folder / req/ is reported once per relay process.
_REFUSAL_LOGGED = False


def _refuse_once(why):
    global _REFUSAL_LOGGED
    if not _REFUSAL_LOGGED:
        _REFUSAL_LOGGED = True
        print("relay: refused: %s; no request is read until it is a real folder" % why, flush=True)


def _open_req(run_dir):
    """A descriptor on `<run-dir>/req`, opened without following a link at the
    run folder or at req/; None when either is missing (the idle case, silent)
    or is a link / not a folder (logged once)."""
    try:
        run_fd = os.open(run_dir, _DIR_FLAGS)
    except FileNotFoundError:
        return None
    except OSError:
        _refuse_once("the run folder %s is a link or not a folder" % run_dir)
        return None
    try:
        return os.open("req", _DIR_FLAGS, dir_fd=run_fd)
    except FileNotFoundError:
        return None
    except OSError:
        _refuse_once("%s is a link or not a folder" % os.path.join(run_dir, "req"))
        return None
    finally:
        os.close(run_fd)


def _set_aside(fd, name):
    bad = name[:-4] + ".bad" if name.endswith(".run") else name + ".bad"
    try:
        os.rename(name, bad, src_dir_fd=fd, dst_dir_fd=fd)
    except OSError:
        pass


def _remove_or_set_aside(fd, name):
    try:
        os.remove(name, dir_fd=fd)
    except OSError:
        _set_aside(fd, name)


def _read_request(fd, name) -> dict:
    """The parsed request in `name` (inside req/). Refuses a link, anything that
    is not a regular file, and anything larger than MAX_REQUEST_BYTES."""
    # O_NONBLOCK: opening a planted FIFO must not block the relay.
    try:
        f = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=fd)
    except OSError as e:
        raise ValueError("cannot open it without following a link (%s)" % e.strerror)
    try:
        st = os.fstat(f)
        if not stat.S_ISREG(st.st_mode):
            raise ValueError("not a regular file")
        if st.st_size > MAX_REQUEST_BYTES:
            raise ValueError("larger than %d bytes" % MAX_REQUEST_BYTES)
        chunks, total = [], 0
        while True:
            chunk = os.read(f, 65536)
            if not chunk:
                break
            total += len(chunk)
            if total > MAX_REQUEST_BYTES:
                raise ValueError("larger than %d bytes" % MAX_REQUEST_BYTES)
            chunks.append(chunk)
    finally:
        os.close(f)
    return json.loads(b"".join(chunks).decode("utf-8"))


def _answer(run_dir, stem, answer) -> bool:
    """Write res/<stem>.json through safe_write, only inside <run-dir>/res."""
    res = os.path.join(run_dir, "res")
    try:
        data = json.dumps(dict(answer, id=stem), ensure_ascii=False).encode("utf-8")
        safe_write(os.path.join(res, stem + ".json"), data, res, create_dirs=True)
    except Exception:
        return False
    return True


def recover_leftovers(run_dir) -> int:
    """At start: answer (without running) every request a dead relay had claimed.
    Works on req/ through a descriptor, like `serve_once`."""
    fd = _open_req(run_dir)
    if fd is None:
        return 0
    try:
        n = 0
        for name in sorted(os.listdir(fd)):
            if not name.endswith(".json.run"):
                continue
            stem = name[:-9]
            if _STEM.match(stem) and _answer(run_dir, stem, {"ok": False, "error": STALE_ERROR}):
                _remove_or_set_aside(fd, name)
            else:
                _set_aside(fd, name)
            n += 1
        return n
    finally:
        os.close(fd)


def serve_once(run_dir, driver, repo_root, project_dir=None, project_name=None, manual_images=False) -> int:
    """One pass over req/. Every listing, claim, read, removal and set-aside goes
    through a descriptor on req/ opened without following links, so a planted
    link never makes the relay touch files of another folder."""
    fd = _open_req(run_dir)
    if fd is None:
        return 0
    try:
        done = 0
        for name in sorted(os.listdir(fd)):
            if not name.endswith(".json"):
                continue
            stem = name[:-5]
            if not _STEM.match(stem):
                _set_aside(fd, name)
                continue
            claimed = name + ".run"
            try:  # claim: nobody runs this request twice
                os.rename(name, claimed, src_dir_fd=fd, dst_dir_fd=fd)
            except OSError:
                continue
            try:
                request = _read_request(fd, claimed)
                answer = handle(driver, repo_root, request, run_dir=run_dir,
                                project_dir=project_dir, project_name=project_name,
                                manual_images=manual_images)
            except Exception as e:
                _answer(run_dir, stem, {"ok": False, "error": _one_line("bad request file: %s" % e)})
                _set_aside(fd, claimed)
                done += 1
                continue
            if _answer(run_dir, stem, answer):
                _remove_or_set_aside(fd, claimed)
            else:
                _set_aside(fd, claimed)
            done += 1
        return done
    finally:
        os.close(fd)


def parse_args(argv=None):
    p = argparse.ArgumentParser(description="Answer UI test request files by driving the test app.")
    p.add_argument("--run-dir", required=True)
    p.add_argument("--port", type=int, required=True)
    p.add_argument("--repo-root", required=True)
    p.add_argument("--project-dir", default=None, help="the folder add-project adds (default <run-dir>/project)")
    p.add_argument("--project-name", default=None, help="its name (default %r)" % PROJECT_NAME)
    p.add_argument("--manual-images", action="store_true",
                   help="also allow shots under manual/images/ (set by env.py for the demo flavour only)")
    return p.parse_args(argv)


def main(argv=None) -> int:
    a = parse_args(argv)
    pace = float(os.environ.get("UITEST_PACE", "1.2"))
    driver = wd.Driver(wd.http_transport(a.port), pace=pace)
    try:
        driver.open()
    except Exception as e:
        print("relay: no session yet (%s); will retry per request" % e, flush=True)
    try:
        recover_leftovers(a.run_dir)
    except Exception as e:
        print("relay: %s" % e, flush=True)
    print("relay: serving %s" % a.run_dir, flush=True)
    while True:
        try:
            serve_once(a.run_dir, driver, a.repo_root, a.project_dir, a.project_name, a.manual_images)
        except Exception as e:
            print("relay: %s" % e, flush=True)
        time.sleep(0.1)


if __name__ == "__main__":
    sys.exit(main())
