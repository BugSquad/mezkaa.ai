"""Builds, starts, stops and cleans up the Mezkaa UI test copy, and makes its test project.

Usage, from anywhere: `python3 tools/uitest/env.py <sub>`, where <sub> is one of
build, fixture, start, add-project, seed-comments, seed-roadmap <state>, stop, cleanup, state. Each step prints one
line, `ok: <step>` or `FAILED: <step>: <why>`; the exit code is non-zero when a
step failed.

Sandbox: `build`, `fixture`, `start`, `stop` and `cleanup` must run OUTSIDE the
Bash sandbox (`fixture` because the sandbox forbids `git init` inside the working
directory; `start`, `stop` and `cleanup` launch and signal processes, bind a
port, touch the keychain and delete the data folder; `build` writes Cargo's
cache). `seed-comments` runs outside it too (it writes the project's git config and
branches). `add-project` (which only writes request files for the relay), `seed-roadmap`
(which copies or removes one file inside the test project) and `state` run inside it.

Safety: the test data folder to delete is the constant DATA_DIR. No function takes
it from an argument or from the state file. Every effect on the system (run a
program, spawn, signal, probe, delete) is an injected function on `Effects`, so
the unit tests fake them. Standard library only; never `shell=True`.
"""
import argparse
import fcntl
import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import time
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
REPO_ROOT = os.path.dirname(os.path.dirname(HERE))
FIXTURE_DIR = os.path.join(HERE, "fixture")

IDENTIFIER = "com.bugsquad.mezkaa.uitest"
KEYCHAIN_SERVICE = "com.bugsquad.mezkaa.uitest"
# The only folder this script ever deletes besides the run folder.
DATA_DIR = os.path.expanduser("~/Library/Application Support/com.bugsquad.mezkaa.uitest")
PORT_FIRST, PORT_LAST = 4455, 4465
PROJECT_NAME = "UI Test Project"  # the same as relay.PROJECT_NAME, which creates it (a test pins it)
# The made-up PR that `seed-comments` gives the test project: its repository,
# remote, feature, saved PR link and the two templates (never a real repository).
SEED_REPO = "example--org/trip-notes"
SEED_REMOTE = "https://github.com/example--org/trip-notes.git"
SEED_SLUG = "photo-notes"
# The feature's name, as its ticket spells it; Mezkaa's slug rule (`features::feature_slug`) makes it SEED_SLUG.
SEED_FEATURE = "Photo notes"
SEED_PR_URL = "https://github.com/example--org/trip-notes/pull/7"
TEMPLATES_DIR = os.path.join(HERE, "templates")
# The states `seed-roadmap` knows: `empty` removes the seed file, the others copy
# `fixture/roadmap-<state>.json` to the project's `.mezkaa/uitest-roadmap.json`.
ROADMAP_STATES = ("empty", "stopped", "understanding", "roadmap", "running", "broken", "tickets", "on-board")
READY_SECONDS, READY_PAUSE = 30.0, 0.5
KEYCHAIN_ROUNDS = 50


def default_run_dir(repo):
    return os.path.join(repo, ".superpowers", "uitest", "run")


def binary_path(repo):
    return os.path.join(repo, "src-tauri", "target", "uitest", "debug", "mezkaa-app")


def build_config_json():
    return json.dumps(
        {
            "identifier": IDENTIFIER,
            "app": {"windows": [{"title": "Mezkaa — UI test", "width": 1280, "height": 832}]},
        },
        ensure_ascii=False,
        separators=(",", ":"),
    )


def build_command(repo):
    """Returns (argument list, environment additions)."""
    cmd = ["npx", "tauri", "build", "--debug", "--no-bundle", "--features", "uitest",
           "--config", build_config_json()]
    return cmd, {"CARGO_TARGET_DIR": os.path.join(repo, "src-tauri", "target", "uitest")}


# ---------------------------------------------------------------- real effects

def _open_log(log, mode="a"):
    return open(log, mode) if log else None


def make_real_run(repo):
    def run(cmd, env, log):
        f = _open_log(log)
        try:
            r = subprocess.run(cmd, env=env, cwd=repo, stdin=subprocess.DEVNULL,
                               stdout=f, stderr=subprocess.STDOUT if f else None)
            return r.returncode
        except OSError as e:
            if f:
                f.write("could not run %s: %s\n" % (cmd[0], e))
            else:
                print("could not run %s: %s" % (cmd[0], e), file=sys.stderr)
            return 127
        finally:
            if f:
                f.close()
    return run


def real_spawn(cmd, env, log):
    f = open(log, "w")
    try:
        p = subprocess.Popen(cmd, env=env, stdin=subprocess.DEVNULL, stdout=f,
                             stderr=subprocess.STDOUT, start_new_session=True)
    finally:
        f.close()
    return p.pid


def real_alive(pid):
    try:
        done, _ = os.waitpid(pid, os.WNOHANG)  # reaps our own finished child
        if done == pid:
            return False
    except ChildProcessError:
        pass
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    return True


def real_kill(pid, sig):
    try:
        os.kill(pid, sig)
    except ProcessLookupError:
        pass


def real_port_free(port):
    s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    try:
        s.bind(("127.0.0.1", port))
        return True
    except OSError:
        return False
    finally:
        s.close()


def real_status_ready(port):
    try:
        with urllib.request.urlopen("http://127.0.0.1:%d/status" % port, timeout=2) as r:
            body = json.loads(r.read().decode("utf-8"))
        return bool(body.get("value", {}).get("ready"))
    except Exception:
        return False


def real_command_of(pid):
    """The full command line of a process; "" when there is no such process.
    Raises when `ps` cannot run, times out or fails in any other way."""
    try:
        r = subprocess.run(["ps", "-ww", "-o", "command=", "-p", str(pid)], capture_output=True,
                           text=True, timeout=5)
    except (OSError, subprocess.SubprocessError) as e:
        raise RuntimeError("ps could not run: %s" % e)
    if r.returncode == 0:
        return r.stdout.strip()
    if r.returncode == 1 and not r.stdout.strip():
        return ""  # no such process
    raise RuntimeError("ps exited %d: %s" % (r.returncode, r.stderr.strip()))


def real_list_processes():
    """[(pid, command)] of every process. Raises when `ps` cannot run or fails."""
    try:
        r = subprocess.run(["ps", "-axww", "-o", "pid=,command="], capture_output=True,
                           text=True, timeout=10)
    except (OSError, subprocess.SubprocessError) as e:
        raise RuntimeError("ps could not run: %s" % e)
    if r.returncode != 0:
        raise RuntimeError("ps exited %d: %s" % (r.returncode, r.stderr.strip()))
    return parse_ps_listing(r.stdout)


def parse_ps_listing(text):
    """Pure: parse `ps -axww -o pid=,command=` output into [(pid, command)]."""
    out = []
    for line in text.splitlines():
        parts = line.strip().split(None, 1)
        if len(parts) == 2 and parts[0].isdigit():
            out.append((int(parts[0]), parts[1].strip()))
    return out


def matches_binary(command, binary):
    """The command is exactly the binary's path, or that path followed by a space."""
    return command == binary or command.startswith(binary + " ")


def relay_script(repo):
    return os.path.join(repo, "tools", "uitest", "relay.py")


def find_relays_in(listing, script, run_dir, own_pid):
    """Pure: pids whose command has the relay script and `--run-dir <run_dir>` as
    whole arguments (the command starts with the interpreter, so match arguments)."""
    real_script = os.path.realpath(script)
    found = []
    for pid, cmd in listing:
        if pid == own_pid:
            continue
        args = cmd.split(" ")
        if not any(a.endswith("relay.py") and os.path.realpath(a) == real_script for a in args):
            continue
        if " " in run_dir:
            ok = ("--run-dir %s " % run_dir) in (cmd + " ")
        else:
            ok = any(a == "--run-dir" and i + 1 < len(args) and args[i + 1] == run_dir
                     for i, a in enumerate(args))
        if ok:
            found.append(pid)
    return found


def find_test_apps_in(listing, binary, own_pid):
    return [pid for pid, cmd in listing if pid != own_pid and matches_binary(cmd, binary)]


def real_rmtree(path):
    if os.path.islink(path):
        os.remove(path)
    elif os.path.isdir(path):
        shutil.rmtree(path)


def real_output(cmd, env):
    """Runs a read-only command and returns (exit code, stdout); 127 and "" when it cannot run."""
    try:
        r = subprocess.run(cmd, env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True)
        return r.returncode, r.stdout
    except OSError:
        return 127, ""


class Effects:
    """Everything that touches the system. Tests pass fakes."""

    def __init__(self, run, spawn=real_spawn, alive=real_alive, kill=real_kill,
                 port_free=real_port_free, status_ready=real_status_ready,
                 rmtree=real_rmtree, sleep=time.sleep, command_of=real_command_of,
                 find_test_apps=None, clock=time.monotonic, find_test_relays=None, output=real_output):
        self.run = run
        self.output = output  # (cmd, env) -> (exit code, stdout), for reads
        self.spawn = spawn
        self.alive = alive
        self.kill = kill
        self.port_free = port_free
        self.status_ready = status_ready
        self.rmtree = rmtree
        self.sleep = sleep
        self.command_of = command_of
        self.find_test_apps = find_test_apps  # () -> [pid]; Effects.real binds it to the binary
        self.clock = clock
        self.find_test_relays = find_test_relays  # () -> [pid]; Effects.real binds it

    @staticmethod
    def real(repo):
        run_dir = default_run_dir(repo)
        return Effects(run=make_real_run(repo),
                       find_test_relays=lambda: find_relays_in(
                           real_list_processes(), relay_script(repo), run_dir, os.getpid()),
                       find_test_apps=lambda: find_test_apps_in(
                           real_list_processes(), binary_path(repo), os.getpid()))


class Reporter:
    def __init__(self, out=None):
        self.out = out or (lambda line: print(line, flush=True))
        self.failed = False

    def ok(self, step):
        self.out("ok: %s" % step)

    def fail(self, step, why):
        self.failed = True
        self.out("FAILED: %s: %s" % (step, why))


class Ctx:
    def __init__(self, repo, run_dir, fx, rep):
        self.repo = repo
        self.run_dir = run_dir
        self.fx = fx
        self.rep = rep
        self.list_error = None

    def path(self, *parts):
        return os.path.join(self.run_dir, *parts)

    def base_env(self):
        env = dict(os.environ)
        cargo_bin = os.path.expanduser("~/.cargo/bin")
        if os.path.isdir(cargo_bin):
            env["PATH"] = cargo_bin + os.pathsep + env.get("PATH", "")
        return env


# ----------------------------------------------------------------- state file

def read_state(ctx):
    try:
        with open(ctx.path("state.json"), encoding="utf-8") as f:
            data = json.load(f)
        return data if isinstance(data, dict) else {}
    except (OSError, ValueError):
        return {}


def write_state(ctx, state):
    os.makedirs(ctx.run_dir, exist_ok=True)
    tmp = ctx.path("state.json.tmp")
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(state, f)
    os.replace(tmp, ctx.path("state.json"))


def remove_state(ctx):
    try:
        os.remove(ctx.path("state.json"))
    except OSError:
        pass


def _pid(state, key):
    v = state.get(key)
    return v if isinstance(v, int) and not isinstance(v, bool) and v > 0 else None


# ------------------------------------------------------------------ commands

def cmd_build(ctx):
    cmd, extra = build_command(ctx.repo)
    env = ctx.base_env()
    env.update(extra)
    os.makedirs(ctx.run_dir, exist_ok=True)
    code = ctx.fx.run(cmd, env, ctx.path("build.log"))
    if code != 0:
        ctx.rep.fail("build", "tauri build exited %s; see %s" % (code, ctx.path("build.log")))
        return
    ctx.rep.ok("build")
    binary = binary_path(ctx.repo)
    if os.path.isfile(binary):
        ctx.rep.ok("binary %s" % binary)
    else:
        ctx.rep.fail("binary", "not found at %s" % binary)


def cmd_fixture(ctx):
    project = ctx.path("project")
    log = ctx.path("fixture.log")
    try:
        os.makedirs(ctx.run_dir, exist_ok=True)
        if not safe_to_delete(ctx, project):
            raise ValueError("refusing to replace %s: not a UI test folder" % project)
        ctx.fx.rmtree(project)
        # includes the .mezkaa folder, not the roadmap seeds (`seed-roadmap` copies one of them)
        shutil.copytree(FIXTURE_DIR, project, ignore=shutil.ignore_patterns("roadmap-*.json"))
    except Exception as e:
        ctx.rep.fail("fixture copy", str(e))
        return
    ctx.rep.ok("fixture copied")
    env = git_env(ctx, project)
    ident = ["-c", "user.name=Mezkaa UI test", "-c", "user.email=uitest@example.invalid",
             "-c", "commit.gpgsign=false"]
    steps = [
        ("git init", ["git", "-C", project, "init", "-q"]),
        ("git add", ["git", "-C", project, "add", "-A"]),
        ("git commit", ["git", "-C", project] + ident + ["commit", "-q", "-m", "UI test project"]),
    ]
    for name, cmd in steps:
        code = ctx.fx.run(cmd, env, log)
        if code != 0:
            ctx.rep.fail(name, "exited %s; see %s" % (code, log))
            return
        ctx.rep.ok(name)


def _is_ours(ctx, pid, label):
    """A pid is ours only when its command line matches what we launched.
    May raise when `ps` fails; callers fail closed."""
    cmd = ctx.fx.command_of(pid) or ""
    if label == "app":
        return matches_binary(cmd, binary_path(ctx.repo))
    args = cmd.split(" ")
    if not any(a == "relay.py" or a.endswith("/relay.py") for a in args):
        return False
    if " " in ctx.run_dir:
        return ("--run-dir %s " % ctx.run_dir) in (cmd + " ")
    return ctx.run_dir in args


def _stop_pid(ctx, pid, label, verify=True):
    """SIGTERM, SIGKILL after 5 s, then check it is gone. Returns True when gone
    (or when the pid belongs to another process, which is left alone)."""
    fx = ctx.fx
    step = "stop %s" % label
    try:
        if pid is None:
            ctx.rep.ok("%s (not running)" % step)
            return True
        if not fx.alive(pid):
            ctx.rep.ok("%s (already gone)" % step)
            return True
        if verify:
            try:
                ours = _is_ours(ctx, pid, label)
            except Exception as e:
                ctx.rep.fail(step, "could not identify pid %d: %s" % (pid, e))
                return False
            if not ours:
                ctx.rep.ok("%s (pid %d is another process, left alone)" % (step, pid))
                return True
        fx.kill(pid, signal.SIGTERM)
        for _ in range(50):
            if not fx.alive(pid):
                break
            fx.sleep(0.1)
        if fx.alive(pid):
            fx.kill(pid, signal.SIGKILL)
            for _ in range(20):
                if not fx.alive(pid):
                    break
                fx.sleep(0.1)
        if fx.alive(pid):
            ctx.rep.fail(step, "pid %d is still alive" % pid)
            return False
    except Exception as e:
        ctx.rep.fail(step, "%s: %s" % (type(e).__name__, e))
        return False
    ctx.rep.ok(step)
    return True


def _find(ctx, finder, what):
    """Unrecorded pids from a finder effect; a listing error is a FAILED step
    (fail closed) and returns None."""
    try:
        return list(finder() or [])
    except Exception as e:
        ctx.list_error = "could not list processes: %s" % e
        ctx.rep.fail("stop unrecorded %s" % what, ctx.list_error)
        return None


def cmd_stop(ctx):
    """Returns True when nothing is left running. Relays first, then apps."""
    state = read_state(ctx)
    all_gone = True
    recorded = {_pid(state, k) for k in ("relay_pid", "app_pid")} - {None}

    def stop_recorded(key, label):
        nonlocal all_gone
        if _stop_pid(ctx, _pid(state, key), label):
            if key in state:
                state[key] = None
        else:
            all_gone = False

    def stop_unrecorded(finder, what, label_for):
        nonlocal all_gone
        pids = _find(ctx, finder, what)
        if pids is None:
            all_gone = False
            return
        for pid in pids:
            if pid in recorded:
                continue
            # found by path and arguments: ours by construction
            if not _stop_pid(ctx, pid, label_for(pid), verify=False):
                all_gone = False

    stop_recorded("relay_pid", "relay")
    stop_unrecorded(ctx.fx.find_test_relays, "relays", lambda p: "relay (unrecorded, pid %d)" % p)
    stop_recorded("app_pid", "app")
    stop_unrecorded(ctx.fx.find_test_apps, "apps", lambda p: "unrecorded app (pid %d)" % p)
    try:
        if state:
            if all_gone:
                remove_state(ctx)
            else:
                write_state(ctx, state)
    except OSError as e:
        ctx.rep.fail("state file", str(e))
    return all_gone


def safe_to_delete(ctx, path):
    """Equality with the only paths this script deletes: the data folder constant,
    the run folder of this repo, and its project copy."""
    run = os.path.normpath(default_run_dir(ctx.repo))
    allowed = {os.path.normpath(DATA_DIR), run, os.path.join(run, "project")}
    return os.path.normpath(path) in allowed


def _rm(ctx, step, path):
    if not safe_to_delete(ctx, path):
        ctx.rep.fail(step, "refusing to delete %s: not a UI test folder" % path)
        return False
    try:
        ctx.fx.rmtree(path)
        ctx.rep.ok(step)
        return True
    except Exception as e:
        ctx.rep.fail(step, str(e))
        return False


def _take_lock(ctx):
    """Non-blocking exclusive lock on R/start.lock. Returns fd, or None when held.
    Raises OSError when the lock file cannot be opened."""
    fd = os.open(ctx.path("start.lock"), os.O_CREAT | os.O_RDWR, 0o600)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        os.close(fd)
        return None
    return fd


def cmd_cleanup(ctx):
    fd = None
    if os.path.isdir(ctx.run_dir):  # a missing run folder means no lock to take
        try:
            fd = _take_lock(ctx)
        except OSError as e:
            ctx.rep.fail("cleanup", "cannot open the lock file: %s" % e)
            return
        if fd is None:
            ctx.rep.fail("cleanup", "a start is running")
            return
    try:
        _cleanup_locked(ctx)
    finally:
        if fd is not None:
            os.close(fd)


def _cleanup_locked(ctx):
    try:
        stopped = cmd_stop(ctx)
    except Exception as e:
        ctx.rep.fail("stop", "%s: %s" % (type(e).__name__, e))
        stopped = False
    if stopped:
        _rm(ctx, "delete test data folder", DATA_DIR)
    else:
        ctx.rep.fail("delete test data folder", ctx.list_error or "the test app is still running")
    # Keychain: delete until none is left (a non-zero return means none).
    cmd = ["security", "delete-generic-password", "-s", KEYCHAIN_SERVICE]
    try:
        env = ctx.base_env()
        for _ in range(KEYCHAIN_ROUNDS):
            if ctx.fx.run(cmd, env, os.devnull) != 0:
                ctx.rep.ok("delete keychain entries")
                break
        else:
            ctx.rep.fail("delete keychain entries", "still entries after %d rounds" % KEYCHAIN_ROUNDS)
    except Exception as e:
        ctx.rep.fail("delete keychain entries", "%s: %s" % (type(e).__name__, e))
    if stopped:
        _rm(ctx, "delete run folder", ctx.run_dir)
    else:
        ctx.rep.fail("delete run folder", "kept so the state file can finish the job: something is still running")


def cmd_start(ctx):
    try:
        os.makedirs(ctx.run_dir, exist_ok=True)
        fd = os.open(ctx.path("start.lock"), os.O_CREAT | os.O_RDWR, 0o600)
    except OSError as e:
        ctx.rep.fail("start", "cannot open the lock file: %s" % e)
        return
    try:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError:
            ctx.rep.fail("start", "another start is running")
            return
        _start_locked(ctx)  # the lock is released when fd closes (or the process dies)
    finally:
        os.close(fd)


def _start_locked(ctx):
    fx, rep = ctx.fx, ctx.rep
    state = read_state(ctx)
    for key, label in (("app_pid", "app"), ("relay_pid", "relay")):
        pid = _pid(state, key)
        if pid is None or not fx.alive(pid):
            continue
        try:
            ours = _is_ours(ctx, pid, label)
        except Exception as e:
            rep.fail("start", "could not identify pid %d: %s" % (pid, e))
            return
        if ours:
            rep.fail("start", "the state file names a live %s (pid %d); run stop first" % (label, pid))
            return
    binary = binary_path(ctx.repo)
    if not os.path.isfile(binary):
        rep.fail("binary", "%s does not exist; run `env.py build` first" % binary)
        return
    try:
        unrecorded = fx.find_test_apps() or []
    except Exception as e:
        rep.fail("start", "could not list processes: %s" % e)
        return
    if unrecorded:
        rep.fail("start", "a test app is already running (pid %d); run cleanup" % unrecorded[0])
        return
    try:
        relays = fx.find_test_relays() or []
    except Exception as e:
        rep.fail("start", "could not list processes: %s" % e)
        return
    if relays:
        rep.fail("start", "a relay is already running (pid %d); run cleanup" % relays[0])
        return
    # No clean slate assumed: leftover data folder, stale requests and answers.
    if not _rm(ctx, "clear test data folder", DATA_DIR):
        return
    for sub in ("req", "res"):
        d = ctx.path(sub)
        if os.path.isdir(d):
            for name in os.listdir(d):
                try:
                    os.remove(os.path.join(d, name))
                except OSError:
                    pass
    remove_state(ctx)
    os.makedirs(ctx.run_dir, exist_ok=True)

    port = next((p for p in range(PORT_FIRST, PORT_LAST + 1) if fx.port_free(p)), None)
    if port is None:
        rep.fail("port", "no free port from %d to %d" % (PORT_FIRST, PORT_LAST))
        return
    env = ctx.base_env()
    env["TAURI_WEBDRIVER_PORT"] = str(port)
    try:
        app_pid = fx.spawn([binary], env, ctx.path("app.log"))
    except Exception as e:
        rep.fail("launch app", str(e))
        return
    started_at = time.strftime("%Y-%m-%dT%H:%M:%S%z")
    state = {"app_pid": app_pid, "relay_pid": None, "port": port, "binary": binary,
             "started_at": started_at}
    write_state(ctx, state)  # written early so cleanup can find the app on any failure
    rep.ok("launch app (pid %d, port %d)" % (app_pid, port))

    ready = False
    deadline = fx.clock() + READY_SECONDS
    while fx.clock() < deadline:
        if not fx.alive(app_pid):
            break
        if fx.status_ready(port):
            ready = True
            break
        fx.sleep(READY_PAUSE)
    if not ready:
        rep.fail("app ready", "no ready status within 30 s (or the app exited); see %s" % ctx.path("app.log"))
        if _stop_pid(ctx, app_pid, "app", verify=False):
            remove_state(ctx)
        return
    rep.ok("app ready")

    relay_cmd = [sys.executable, relay_script(ctx.repo), "--run-dir", ctx.run_dir,
                 "--port", str(port), "--repo-root", ctx.repo]
    try:
        relay_pid = fx.spawn(relay_cmd, ctx.base_env(), ctx.path("relay.log"))
    except Exception as e:
        rep.fail("launch relay", str(e))
        if _stop_pid(ctx, app_pid, "app", verify=False):
            remove_state(ctx)
        return
    state["relay_pid"] = relay_pid
    write_state(ctx, state)
    rep.ok("launch relay (pid %d)" % relay_pid)
    rep.ok("state written")


def cmd_add_project(ctx):
    project = os.path.abspath(ctx.path("project"))
    if not os.path.isdir(project):
        ctx.rep.fail("project", "%s does not exist; run `env.py fixture` first" % project)
        return
    ui = os.path.join(HERE, "ui.py")
    env = ctx.base_env()
    steps = [  # the relay builds the project payload itself, from its own run folder
        ("create project group", [sys.executable, ui, "add-project"]),
        ("reload", [sys.executable, ui, "reload"]),
        ("project listed", [sys.executable, ui, "wait-for", PROJECT_NAME]),
    ]
    for name, cmd in steps:
        code = ctx.fx.run(cmd, env, None)
        if code != 0:
            ctx.rep.fail(name, "ui.py exited %s" % code)
            return
        ctx.rep.ok(name)


GIT_LOCATION_VARIABLES = ("GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR", "GIT_INDEX_FILE",
                          "GIT_OBJECT_DIRECTORY", "GIT_NAMESPACE")


def git_env(ctx, project):
    """The environment for a git call on the test project: git may not look above the
    project's parent for a repository, so a missing `.git` can never send it into the
    mezkaa checkout that holds the run folder."""
    env = ctx.base_env()
    for name in GIT_LOCATION_VARIABLES:  # with GIT_DIR set, git ignores `-C` and the ceiling
        env.pop(name, None)
    env["GIT_CEILING_DIRECTORIES"] = os.path.realpath(os.path.dirname(os.path.abspath(project)))
    return env


def with_feature_line(text):
    """`text` of a story with `feature: "<SEED_FEATURE>"` before the closing fence of its
    frontmatter, the rest byte for byte; unchanged when it names a feature already.
    Raises ValueError when it has no readable frontmatter."""
    lines = text.splitlines(keepends=True)
    if not lines or lines[0].lstrip("\ufeff").strip() != "---":
        raise ValueError("no frontmatter")
    close = next((i for i in range(1, len(lines)) if lines[i].strip() == "---"), None)
    if close is None:
        raise ValueError("unterminated frontmatter")
    if any(l.strip().startswith("feature:") for l in lines[1:close]):
        return text
    eol = "\r\n" if lines[close].endswith("\r\n") else "\n"
    return "".join(lines[:close]) + 'feature: "%s"%s' % (SEED_FEATURE, eol) + "".join(lines[close:])


def cmd_seed_comments(ctx):
    """Gives the test project a saved PR and seeded comments for its Feedback block:
    a GitHub remote (never contacted) and the feature's branch, made with git; the
    PR record `.mezkaa/features/<slug>.json`; and `.mezkaa/uitest-comments.json`, the
    answer `gh api graphql` would give, keyed by the PR's link. The test copy reads
    that file instead of asking GitHub. Run it after `fixture`, before or after
    `add-project`; it can be run again. A file written after the app started is read
    by the Pull requests screen's own check (opening it, or Refresh), not by the
    background checker, which decides once at launch whether it can read anything."""
    project = os.path.abspath(ctx.path("project"))
    if not os.path.isdir(project):
        ctx.rep.fail("project", "%s does not exist; run `env.py fixture` first" % project)
        return
    # The project sits inside the mezkaa checkout: without a repository of its own a
    # git call here would act on that checkout. So its own `.git` is required before
    # any git call, every call runs under a ceiling at the project's parent, and the
    # top level git reports must be the project itself.
    if not os.path.exists(os.path.join(project, ".git")):
        ctx.rep.fail("project", "%s is not a git repository of its own; run `env.py fixture` first" % project)
        return
    env = git_env(ctx, project)
    git = ["git", "-C", project]
    log = ctx.path("seed.log")
    code, top = ctx.fx.output(git + ["rev-parse", "--show-toplevel"], env)
    if code != 0 or os.path.realpath(top.strip()) != os.path.realpath(project):
        ctx.rep.fail("project", "%s is not its own git repository (git says %r); nothing was changed"
                     % (project, top.strip()))
        return
    # The PR's ticket needs its feature's name, or a Send is refused ("no tickets left to
    # read its name from"). Read and checked before anything is written or git is asked to write.
    try:
        with open(os.path.join(TEMPLATES_DIR, "seed-pr-record.json"), encoding="utf-8") as f:
            ticket = json.load(f)["tickets"][0]["id"]
        story = os.path.join(project, ".mezkaa", "stories", ticket + ".md")
        with open(story, encoding="utf-8", newline="") as f:
            old_story = f.read()
        new_story = with_feature_line(old_story)
    except (OSError, ValueError, KeyError, IndexError) as e:
        ctx.rep.fail("story", "%s: %s" % (type(e).__name__, e))
        return
    # The raw value of the project's own config: `remote get-url` expands a user's
    # `url.*.insteadOf`, which would make a rerun read back another URL.
    code, origin = ctx.fx.output(git + ["config", "--local", "--get", "remote.origin.url"], env)
    if code == 0:
        if origin.strip() != SEED_REMOTE:
            ctx.rep.fail("remote", "the project's origin is not the made-up one; nothing was changed")
            return
    else:
        code = ctx.fx.run(git + ["remote", "add", "origin", SEED_REMOTE], env, log)
        if code != 0:
            ctx.rep.fail("remote", "git exited %s; see %s" % (code, log))
            return
    ctx.rep.ok("remote")
    branch = "feature/" + SEED_SLUG
    code, _ = ctx.fx.output(git + ["rev-parse", "--verify", "--quiet", "refs/heads/" + branch], env)
    if code != 0:  # created only when missing; an existing branch is left where it is
        code = ctx.fx.run(git + ["branch", branch, "HEAD"], env, log)
        if code != 0:
            ctx.rep.fail("feature branch", "git exited %s; see %s" % (code, log))
            return
    ctx.rep.ok("feature branch")
    try:
        with open(os.path.join(TEMPLATES_DIR, "seed-pr-record.json"), encoding="utf-8") as f:
            record = json.load(f)
        with open(os.path.join(TEMPLATES_DIR, "seed-comments.json"), encoding="utf-8") as f:
            read = json.load(f)
        meta = os.path.join(project, ".mezkaa")
        if new_story != old_story:
            with open(story, "w", encoding="utf-8", newline="") as f:
                f.write(new_story)
        os.makedirs(os.path.join(meta, "features"), exist_ok=True)
        with open(os.path.join(meta, "features", SEED_SLUG + ".json"), "w", encoding="utf-8") as f:
            json.dump(record, f, indent=2)
        with open(os.path.join(meta, "uitest-comments.json"), "w", encoding="utf-8") as f:
            json.dump({record["url"]: read}, f, indent=2)
    except (OSError, ValueError, KeyError) as e:
        ctx.rep.fail("seed files", "%s: %s" % (type(e).__name__, e))
        return
    ctx.rep.ok("PR record, ticket's feature and comments seeded")


def cmd_seed_roadmap(ctx, state):
    """Shows the Roadmap screen a made-up state: copies `fixture/roadmap-<state>.json` to the
    project's `.mezkaa/uitest-roadmap.json`, or removes that file for `empty`. The test copy
    loads it into its own store when its text differs from the last one it loaded."""
    if state not in ROADMAP_STATES:
        ctx.rep.fail("state", "%r is not a roadmap state; the states are: %s" % (state, ", ".join(ROADMAP_STATES)))
        return
    meta = os.path.join(os.path.abspath(ctx.path("project")), ".mezkaa")
    if not os.path.isdir(meta):
        ctx.rep.fail("project", "%s does not exist; run `env.py fixture` first" % meta)
        return
    target = os.path.join(meta, "uitest-roadmap.json")
    try:
        if state == "empty":
            if os.path.lexists(target):
                os.remove(target)
            ctx.rep.ok("roadmap seed removed")
            return
        with open(os.path.join(FIXTURE_DIR, "roadmap-%s.json" % state), encoding="utf-8", newline="") as f:
            text = f.read()
        tmp = target + ".tmp"
        with open(tmp, "w", encoding="utf-8", newline="") as f:
            f.write(text)
        os.replace(tmp, target)
    except OSError as e:
        ctx.rep.fail("roadmap seed", "%s: %s" % (type(e).__name__, e))
        return
    ctx.rep.ok("roadmap seeded: %s" % state)


def cmd_state(ctx, out):
    try:
        with open(ctx.path("state.json"), encoding="utf-8") as f:
            out(f.read().rstrip("\n"))
    except OSError:
        out("{}")


def main(argv=None, fx=None, repo=None, run_dir=None, out=None):
    p = argparse.ArgumentParser(prog="env.py", description="UI test copy: build, start, stop, clean up.")
    p.add_argument("sub", choices=["build", "fixture", "start", "add-project", "seed-comments", "seed-roadmap", "stop", "cleanup", "state"])
    p.add_argument("state", nargs="?", help="for seed-roadmap: %s" % ", ".join(ROADMAP_STATES))
    a = p.parse_args(argv)
    repo = repo or REPO_ROOT
    run_dir = run_dir or default_run_dir(repo)
    rep = Reporter(out)
    ctx = Ctx(repo, run_dir, fx or Effects.real(repo), rep)
    if a.sub == "state":
        cmd_state(ctx, rep.out)
        return 0
    try:
        {"build": cmd_build, "fixture": cmd_fixture, "start": cmd_start,
         "add-project": cmd_add_project, "seed-comments": cmd_seed_comments,
         "seed-roadmap": lambda c: cmd_seed_roadmap(c, a.state), "stop": cmd_stop, "cleanup": cmd_cleanup}[a.sub](ctx)
    except Exception as e:  # no subcommand ends in a traceback
        rep.fail(a.sub, "%s: %s" % (type(e).__name__, e))
    return 1 if rep.failed else 0


if __name__ == "__main__":
    sys.exit(main())
