import fcntl
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))

import env  # noqa: E402


class Fake:
    """Fake effects that record calls. Nothing touches the system."""

    def __init__(self, run_code=0, status_ready=True, taken_ports=(), alive_pids=(),
                 commands=None, unrecorded=(), kill_works=True, kill_raises=None,
                 list_error=None, command_error=None, unrecorded_relays=()):
        self.run_code = run_code
        self.ready = status_ready
        self.taken = set(taken_ports)
        self.live = set(alive_pids)
        self.commands = dict(commands or {})
        self.unrecorded = list(unrecorded)
        self.kill_works = kill_works
        self.kill_raises = kill_raises
        self.list_error = list_error
        self.unrecorded_relays = list(unrecorded_relays)
        self.command_error = command_error
        self.runs = []
        self.asked = []  # (cmd, env) of every output() call
        self.answers = {}  # git args after `-C <dir>` -> (code, text)
        self.spawns = []
        self.kills = []
        self.rmtrees = []
        self.next_pid = 1000
        self.clock = 0.0

    def effects(self):
        return env.Effects(run=self._run, spawn=self._spawn, alive=self._alive, kill=self._kill,
                           port_free=lambda p: p not in self.taken,
                           status_ready=lambda p: self.ready,
                           rmtree=self.rmtrees.append, sleep=self._sleep,
                           command_of=self._command_of,
                           find_test_apps=self._find,
                           find_test_relays=self._find_relays,
                           output=self._output,
                           clock=lambda: self.clock)

    def _command_of(self, pid):
        if self.command_error:
            raise self.command_error
        return self.commands.get(pid, "") if pid in self.live else ""

    def _find(self):
        if self.list_error:
            raise self.list_error
        return [p for p in self.unrecorded if p in self.live]

    def _find_relays(self):
        if self.list_error:
            raise self.list_error
        return [p for p in self.unrecorded_relays if p in self.live]

    def _sleep(self, s):
        self.clock += s

    def _output(self, cmd, e):
        self.asked.append((cmd, e))
        key = tuple(cmd[3:])
        if key in self.answers:
            return self.answers[key]
        if key == ("rev-parse", "--show-toplevel"):
            return 0, cmd[2] + "\n"
        return 1, ""

    def _run(self, cmd, e, log):
        self.runs.append((cmd, e, log))
        return self.run_code

    def _spawn(self, cmd, e, log):
        self.next_pid += 1
        self.spawns.append((cmd, e, log, self.next_pid))
        self.live.add(self.next_pid)
        self.commands[self.next_pid] = " ".join(cmd)
        return self.next_pid

    def _alive(self, pid):
        return pid in self.live

    def _kill(self, pid, sig):
        self.kills.append((pid, sig))
        if self.kill_raises:
            raise self.kill_raises
        if self.kill_works:
            self.live.discard(pid)


class EnvTestBase(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.repo = os.path.join(self.tmp, "repo")
        self.run_dir = os.path.join(self.repo, ".superpowers", "uitest", "run")
        os.makedirs(self.run_dir)
        self.lines = []

    def main(self, sub, fake):
        code = env.main([sub], fx=fake.effects(), repo=self.repo, run_dir=self.run_dir,
                        out=self.lines.append)
        return code

    def write_state(self, **kw):
        state = {"app_pid": None, "relay_pid": None, "port": 4455, "binary": "x", "started_at": "t"}
        state.update(kw)
        with open(os.path.join(self.run_dir, "state.json"), "w") as f:
            json.dump(state, f)

    def app_cmd(self):
        return env.binary_path(self.repo)

    def relay_cmd(self):
        return "python3 /x/relay.py --run-dir %s --port 4455 --repo-root %s" % (self.run_dir, self.repo)

    def make_binary(self):
        b = env.binary_path(self.repo)
        os.makedirs(os.path.dirname(b))
        open(b, "w").close()


class BuildTests(unittest.TestCase):
    def test_build_command_has_the_feature_the_identifier_the_title_and_the_build_folder(self):
        cmd, extra = env.build_command("/r")
        self.assertEqual(cmd[:5], ["npx", "tauri", "build", "--debug", "--no-bundle"])
        self.assertEqual(cmd[cmd.index("--features") + 1], "uitest")
        cfg = json.loads(cmd[cmd.index("--config") + 1])
        self.assertEqual(cfg["identifier"], "com.bugsquad.mezkaa.uitest")
        win = cfg["app"]["windows"][0]
        self.assertEqual((win["title"], win["width"], win["height"]), ("Mezkaa — UI test", 1280, 832))
        self.assertEqual(extra["CARGO_TARGET_DIR"], "/r/src-tauri/target/uitest")
        self.assertEqual(env.binary_path("/r"), "/r/src-tauri/target/uitest/debug/mezkaa-app")


class FixtureTests(EnvTestBase):
    def real_fixture(self):
        fx = env.Effects(run=env.make_real_run(self.repo), rmtree=env.real_rmtree)
        env.cmd_fixture(env.Ctx(self.repo, self.run_dir, fx, env.Reporter(self.lines.append)))

    def git(self, *args):
        return subprocess.run(["git", "-C", os.path.join(self.run_dir, "project")] + list(args),
                              capture_output=True, text=True).stdout

    def test_fixture_copies_the_seven_stories_and_makes_one_commit(self):
        self.real_fixture()
        self.assertFalse([l for l in self.lines if l.startswith("FAILED")], self.lines)
        stories = os.path.join(self.run_dir, "project", ".mezkaa", "stories")
        self.assertEqual(len(os.listdir(stories)), 7)
        self.assertTrue(os.path.isfile(os.path.join(self.run_dir, "project", ".mezkaa", "config.toml")))
        self.assertEqual(len(self.git("log", "--oneline").strip().splitlines()), 1)
        self.assertEqual(self.git("remote").strip(), "")

    def test_fixture_replaces_an_existing_project(self):
        old = os.path.join(self.run_dir, "project")
        os.makedirs(old)
        with open(os.path.join(old, "stale.txt"), "w") as f:
            f.write("x")
        self.real_fixture()
        self.assertFalse(os.path.exists(os.path.join(old, "stale.txt")))
        self.assertEqual(len(self.git("log", "--oneline").strip().splitlines()), 1)


class StartTests(EnvTestBase):
    def test_start_refuses_when_the_state_names_a_live_app(self):
        self.make_binary()
        self.write_state(app_pid=555)
        fake = Fake(alive_pids={555}, commands={555: self.app_cmd()})
        code = self.main("start", fake)
        self.assertNotEqual(code, 0)
        self.assertTrue(any(l.startswith("FAILED") and "555" in l for l in self.lines))
        self.assertEqual(fake.spawns, [])
        self.assertEqual(fake.rmtrees, [])

    def test_start_takes_the_next_port_when_4455_is_taken(self):
        self.make_binary()
        fake = Fake(taken_ports={4455})
        code = self.main("start", fake)
        self.assertEqual(code, 0, self.lines)
        app_cmd, app_env, app_log, app_pid = fake.spawns[0]
        self.assertEqual(app_env["TAURI_WEBDRIVER_PORT"], "4456")
        self.assertTrue(app_log.endswith("app.log"))
        relay_cmd, _, relay_log, relay_pid = fake.spawns[1]
        self.assertEqual(relay_cmd[relay_cmd.index("--port") + 1], "4456")
        self.assertEqual(relay_cmd[relay_cmd.index("--run-dir") + 1], self.run_dir)
        self.assertEqual(relay_cmd[relay_cmd.index("--repo-root") + 1], self.repo)
        self.assertTrue(relay_log.endswith("relay.log"))
        with open(os.path.join(self.run_dir, "state.json")) as f:
            state = json.load(f)
        self.assertEqual((state["app_pid"], state["relay_pid"], state["port"]), (app_pid, relay_pid, 4456))
        self.assertEqual(fake.rmtrees, [env.DATA_DIR])

    def test_start_fails_when_the_binary_is_missing(self):
        fake = Fake()
        self.assertNotEqual(self.main("start", fake), 0)
        self.assertTrue(any("build" in l for l in self.lines))
        self.assertEqual(fake.spawns, [])

    def test_start_fails_and_stops_the_app_when_status_never_becomes_ready(self):
        self.make_binary()
        fake = Fake(status_ready=False)
        code = self.main("start", fake)
        self.assertNotEqual(code, 0)
        self.assertEqual(len(fake.spawns), 1)  # no relay
        app_pid = fake.spawns[0][3]
        self.assertIn(app_pid, [k[0] for k in fake.kills])
        self.assertTrue(any(l.startswith("FAILED: app ready") for l in self.lines))
        self.assertFalse(os.path.exists(os.path.join(self.run_dir, "state.json")))


class CleanupTests(EnvTestBase):
    def test_cleanup_with_dead_pids_reports_every_step_ok(self):
        self.write_state(app_pid=111, relay_pid=222)
        fake = Fake(run_code=1)  # keychain: nothing to delete
        code = self.main("cleanup", fake)
        self.assertEqual(code, 0, self.lines)
        self.assertTrue(self.lines)
        self.assertTrue(all(l.startswith("ok:") for l in self.lines), self.lines)
        self.assertEqual(fake.kills, [])

    def test_cleanup_with_nothing_there_reports_every_step_ok(self):
        shutil.rmtree(self.run_dir)
        fake = Fake(run_code=1)
        code = self.main("cleanup", fake)
        self.assertEqual(code, 0, self.lines)
        self.assertTrue(all(l.startswith("ok:") for l in self.lines), self.lines)

    def test_cleanup_kills_live_processes_and_loops_over_keychain_entries(self):
        self.write_state(app_pid=111, relay_pid=222)
        fake = Fake(alive_pids={111, 222}, commands={111: self.app_cmd(), 222: self.relay_cmd()})
        codes = iter([0, 0, 1])
        fake._run = lambda cmd, e, log: (fake.runs.append((cmd, e, log)), next(codes))[1]
        self.assertEqual(self.main("cleanup", fake), 0, self.lines)
        self.assertEqual({k[0] for k in fake.kills}, {111, 222})
        self.assertEqual(len(fake.runs), 3)
        self.assertEqual(fake.runs[0][0],
                         ["security", "delete-generic-password", "-s", "com.bugsquad.mezkaa.uitest"])

    def test_cleanup_never_deletes_a_folder_other_than_the_test_data_dir(self):
        precious = os.path.join(self.tmp, "precious")
        os.makedirs(precious)
        self.write_state(data_dir=precious)
        fake = Fake(run_code=1)
        self.main("cleanup", fake)
        self.assertEqual(fake.rmtrees, [env.DATA_DIR, self.run_dir])
        self.assertTrue(os.path.isdir(precious))
        self.assertEqual(env.DATA_DIR,
                         os.path.expanduser("~/Library/Application Support/com.bugsquad.mezkaa.uitest"))


class ReportTests(EnvTestBase):
    def test_a_failed_step_is_reported_and_the_exit_code_is_non_zero(self):
        fake = Fake(run_code=3)  # git init fails
        code = self.main("fixture", fake)
        self.assertNotEqual(code, 0)
        self.assertTrue(any(l.startswith("FAILED: git init: ") for l in self.lines), self.lines)

    def test_state_prints_empty_braces_without_a_state_file(self):
        self.assertEqual(self.main("state", Fake()), 0)
        self.assertEqual(self.lines, ["{}"])

    def test_state_prints_the_state_file(self):
        self.write_state(port=4460)
        self.main("state", Fake())
        self.assertEqual(json.loads(self.lines[0])["port"], 4460)


class FixRoundTests(EnvTestBase):
    # 1. recycled pid
    def test_a_live_pid_that_is_not_ours_is_never_signalled_and_reported_as_left_alone(self):
        self.write_state(app_pid=555, relay_pid=556)
        fake = Fake(run_code=1, alive_pids={555, 556},
                    commands={555: "/Applications/Editor.app/editor", 556: "python3 other.py"})
        self.assertEqual(self.main("cleanup", fake), 0, self.lines)
        self.assertEqual(fake.kills, [])
        self.assertIn("ok: stop app (pid 555 is another process, left alone)", self.lines)
        self.assertIn("ok: stop relay (pid 556 is another process, left alone)", self.lines)

    def test_the_app_marker_is_the_computed_binary_not_the_state_files_path(self):
        self.write_state(app_pid=555, binary="/usr/bin/vim")
        fake = Fake(run_code=1, alive_pids={555}, commands={555: "/usr/bin/vim"})
        self.main("stop", fake)
        self.assertEqual(fake.kills, [])

    def test_the_relay_needs_relay_py_and_this_run_folder(self):
        self.write_state(relay_pid=556)
        fake = Fake(run_code=1, alive_pids={556}, commands={556: "python3 /x/relay.py --run-dir /elsewhere"})
        self.main("stop", fake)
        self.assertEqual(fake.kills, [])

    def test_a_pid_that_is_not_ours_does_not_make_start_refuse(self):
        self.make_binary()
        self.write_state(app_pid=555)
        fake = Fake(alive_pids={555}, commands={555: "/usr/bin/vim"})
        self.assertEqual(self.main("start", fake), 0, self.lines)
        self.assertEqual(len(fake.spawns), 2)
        self.assertEqual(fake.kills, [])

    # 2. errors and bad pids
    def test_a_kill_that_raises_permission_error_is_reported_and_cleanup_goes_on(self):
        self.write_state(app_pid=111)
        fake = Fake(run_code=1, alive_pids={111}, commands={111: self.app_cmd()},
                    kill_raises=PermissionError("no"))
        code = self.main("cleanup", fake)
        self.assertNotEqual(code, 0)
        self.assertTrue(any(l.startswith("FAILED: stop app") for l in self.lines), self.lines)
        self.assertTrue(any("keychain" in l for l in self.lines), self.lines)
        self.assertTrue(any(l.startswith("FAILED: delete run folder") for l in self.lines))

    def test_an_unexpected_exception_in_a_step_is_reported_not_raised(self):
        self.write_state(app_pid=111)
        fake = Fake(run_code=1)
        eff = fake.effects()

        def boom(pid):
            raise RuntimeError("ps broke")
        eff.alive = boom
        code = env.main(["cleanup"], fx=eff, repo=self.repo, run_dir=self.run_dir, out=self.lines.append)
        self.assertNotEqual(code, 0)
        self.assertTrue(any(l.startswith("FAILED: stop app") and "ps broke" in l for l in self.lines), self.lines)
        self.assertTrue(any("keychain" in l for l in self.lines))

    def test_boolean_zero_and_negative_pids_in_the_state_file_are_ignored(self):
        for bad in (True, 0, -5, "7", 1.0):
            self.lines.clear()
            self.write_state(app_pid=bad, relay_pid=bad)
            fake = Fake(run_code=1, alive_pids={1, 7})
            self.assertEqual(self.main("stop", fake), 0, (bad, self.lines))
            self.assertEqual(fake.kills, [], bad)

    # 3. lock
    def test_a_second_start_while_the_lock_is_held_fails_at_once_and_deletes_nothing(self):
        self.make_binary()
        fd = os.open(os.path.join(self.run_dir, "start.lock"), os.O_CREAT | os.O_RDWR)
        self.addCleanup(os.close, fd)
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        fake = Fake()
        self.assertNotEqual(self.main("start", fake), 0)
        self.assertIn("FAILED: start: another start is running", self.lines)
        self.assertEqual(fake.spawns, [])
        self.assertEqual(fake.rmtrees, [])

    def test_start_releases_the_lock_when_it_ends(self):
        self.make_binary()
        self.assertEqual(self.main("start", Fake()), 0, self.lines)
        fd = os.open(os.path.join(self.run_dir, "start.lock"), os.O_CREAT | os.O_RDWR)
        self.addCleanup(os.close, fd)
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)  # raises if still held

    # 4. data folder
    def test_start_with_an_unrecorded_running_test_app_fails_and_deletes_nothing(self):
        self.make_binary()
        fake = Fake(alive_pids={777}, unrecorded=[777])
        self.assertNotEqual(self.main("start", fake), 0)
        self.assertIn("FAILED: start: a test app is already running (pid 777); run cleanup", self.lines)
        self.assertEqual(fake.rmtrees, [])
        self.assertEqual(fake.spawns, [])

    def test_cleanup_stops_an_unrecorded_test_app(self):
        fake = Fake(run_code=1, alive_pids={777}, unrecorded=[777])
        self.assertEqual(self.main("cleanup", fake), 0, self.lines)
        self.assertIn(777, [k[0] for k in fake.kills])
        self.assertEqual(fake.rmtrees, [env.DATA_DIR, self.run_dir])

    def test_cleanup_whose_stop_failed_keeps_the_data_folder_but_runs_the_keychain_step(self):
        self.write_state(app_pid=111)
        fake = Fake(run_code=1, alive_pids={111}, commands={111: self.app_cmd()}, kill_works=False)
        code = self.main("cleanup", fake)
        self.assertNotEqual(code, 0)
        self.assertIn("FAILED: delete test data folder: the test app is still running", self.lines)
        self.assertEqual(fake.rmtrees, [])
        self.assertEqual(len(fake.runs), 1)  # the keychain call
        self.assertIn("ok: delete keychain entries", self.lines)

    def test_the_path_shape_guard_refuses_a_wrong_run_folder(self):
        wrong = os.path.join(self.tmp, "important")
        os.makedirs(wrong)
        fake = Fake(run_code=1)
        env.main(["cleanup"], fx=fake.effects(), repo=self.repo, run_dir=wrong, out=self.lines.append)
        self.assertNotIn(wrong, fake.rmtrees)
        self.assertTrue(any(l.startswith("FAILED: delete run folder") for l in self.lines), self.lines)

    def test_the_path_guard_is_an_equality_check_against_the_expected_paths(self):
        ctx = env.Ctx(self.repo, self.run_dir, Fake().effects(), env.Reporter(self.lines.append))
        self.assertTrue(env.safe_to_delete(ctx, env.DATA_DIR))
        self.assertTrue(env.safe_to_delete(ctx, self.run_dir))
        self.assertTrue(env.safe_to_delete(ctx, os.path.join(self.run_dir, "project")))
        self.assertFalse(env.safe_to_delete(ctx, os.path.expanduser("~/Library/Application Support")))
        self.assertFalse(env.safe_to_delete(ctx, self.repo))

    def test_the_equality_guard_refuses_a_look_alike_path_outside_the_repo(self):
        lookalike = os.path.join(self.tmp, "other", ".superpowers", "uitest", "run")
        os.makedirs(lookalike)
        fake = Fake(run_code=1)
        env.main(["cleanup"], fx=fake.effects(), repo=self.repo, run_dir=lookalike, out=self.lines.append)
        self.assertNotIn(lookalike, fake.rmtrees)
        self.assertTrue(any(l.startswith("FAILED: delete run folder") for l in self.lines), self.lines)

    # 5. readiness uses a monotonic deadline
    def test_the_readiness_wait_gives_up_after_30_seconds_of_the_clock(self):
        self.make_binary()
        fake = Fake(status_ready=False)
        self.main("start", fake)
        self.assertGreaterEqual(fake.clock, 30.0)
        self.assertLess(fake.clock, 40.0)


LISTING = """\
    1 /sbin/launchd
  412 /R/src-tauri/target/uitest/debug/mezkaa-app
  413 /R/src-tauri/target/uitest/debug/mezkaa-app --flag value
  414 /R/src-tauri/target/uitest/debug/mezkaa-appX
  415 /R/src-tauri/target/uitest/debug/mezkaa-app-old
  416 vim /R/src-tauri/target/uitest/debug/mezkaa-app
  999 /R/src-tauri/target/uitest/debug/mezkaa-app
garbage line
"""
BIN = "/R/src-tauri/target/uitest/debug/mezkaa-app"


class ListingTests(unittest.TestCase):
    def test_parse_ps_listing_gives_pid_and_command_and_skips_garbage(self):
        got = env.parse_ps_listing(LISTING)
        self.assertEqual(got[0], (1, "/sbin/launchd"))
        self.assertEqual(got[2], (413, BIN + " --flag value"))
        self.assertEqual(len(got), 7)

    def test_find_test_apps_matches_the_exact_path_or_the_path_then_a_space_only(self):
        pids = env.find_test_apps_in(env.parse_ps_listing(LISTING), BIN, own_pid=999)
        self.assertEqual(pids, [412, 413])

    def test_matches_binary_rule(self):
        self.assertTrue(env.matches_binary(BIN, BIN))
        self.assertTrue(env.matches_binary(BIN + " x", BIN))
        self.assertFalse(env.matches_binary(BIN + "X", BIN))
        self.assertFalse(env.matches_binary("vim " + BIN, BIN))


class FixRound2Tests(EnvTestBase):
    def test_a_ps_failure_makes_start_fail_and_delete_nothing(self):
        self.make_binary()
        fake = Fake(list_error=RuntimeError("ps exited 2"))
        self.assertNotEqual(self.main("start", fake), 0)
        self.assertTrue(any(l.startswith("FAILED: start: could not list processes: ps exited 2")
                            for l in self.lines), self.lines)
        self.assertEqual(fake.rmtrees, [])
        self.assertEqual(fake.spawns, [])

    def test_a_ps_failure_makes_cleanups_data_folder_step_failed_and_leaves_the_folder(self):
        fake = Fake(run_code=1, list_error=RuntimeError("ps exited 2"))
        self.assertNotEqual(self.main("cleanup", fake), 0)
        self.assertTrue(any(l.startswith("FAILED: delete test data folder: could not list processes")
                            for l in self.lines), self.lines)
        self.assertNotIn(env.DATA_DIR, fake.rmtrees)
        self.assertTrue(any("keychain" in l for l in self.lines))

    def test_an_unidentifiable_pid_gives_failed_not_left_alone(self):
        self.write_state(app_pid=111)
        fake = Fake(run_code=1, alive_pids={111}, command_error=RuntimeError("ps timed out"))
        self.assertNotEqual(self.main("stop", fake), 0)
        self.assertIn("FAILED: stop app: could not identify pid 111: ps timed out", self.lines)
        self.assertEqual(fake.kills, [])
        self.assertFalse(any("left alone" in l for l in self.lines))

    def test_start_refuses_when_a_recorded_pid_cannot_be_identified(self):
        self.make_binary()
        self.write_state(app_pid=111)
        fake = Fake(alive_pids={111}, command_error=RuntimeError("boom"))
        self.assertNotEqual(self.main("start", fake), 0)
        self.assertEqual(fake.spawns, [])
        self.assertEqual(fake.rmtrees, [])

    def test_starts_failure_path_stops_its_own_app_even_when_command_of_raises(self):
        self.make_binary()
        fake = Fake(status_ready=False, command_error=RuntimeError("ps broke"))
        self.assertNotEqual(self.main("start", fake), 0)
        self.assertIn(fake.spawns[0][3], [k[0] for k in fake.kills])
        self.assertFalse(os.path.exists(os.path.join(self.run_dir, "state.json")))

    def test_cleanup_while_the_start_lock_is_held_fails_at_once(self):
        fd = os.open(os.path.join(self.run_dir, "start.lock"), os.O_CREAT | os.O_RDWR)
        self.addCleanup(os.close, fd)
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        fake = Fake(run_code=1)
        self.assertNotEqual(self.main("cleanup", fake), 0)
        self.assertIn("FAILED: cleanup: a start is running", self.lines)
        self.assertEqual(fake.rmtrees, [])
        self.assertEqual(fake.runs, [])

    def test_cleanup_leaves_no_lock_file_when_the_run_folder_is_deleted(self):
        fake = Fake(run_code=1)
        eff = fake.effects()
        eff.rmtree = lambda path: shutil.rmtree(path) if path == self.run_dir else None
        env.main(["cleanup"], fx=eff, repo=self.repo, run_dir=self.run_dir, out=self.lines.append)
        self.assertFalse(os.path.exists(self.run_dir))
        self.assertFalse([l for l in self.lines if l.startswith("FAILED")], self.lines)

    def test_the_relay_check_compares_whole_arguments(self):
        self.write_state(relay_pid=556)
        cmd = "python3 /x/relay.py --run-dir %sX --port 4455" % self.run_dir
        fake = Fake(run_code=1, alive_pids={556}, commands={556: cmd})
        self.main("stop", fake)
        self.assertEqual(fake.kills, [])


RELAY_LINE = ("/opt/Python /R/tools/uitest/relay.py --run-dir /R/.superpowers/uitest/run "
              "--port 4457 --repo-root /R")
SCRIPT = "/R/tools/uitest/relay.py"
RUN = "/R/.superpowers/uitest/run"
RELAY_LISTING = "\n".join([
    "  500 " + RELAY_LINE,
    "  501 /opt/Python /R/tools/uitest/relay.py --run-dir /OTHER/run --port 4457 --repo-root /OTHER",
    "  502 vim /R/tools/uitest/relay.py",
    "  503 python3 relay.py",
    "  504 /opt/Python /R/tools/uitest/relay.py --run-dir /R/.superpowers/uitest/runX",
    "  505 /opt/Python /R/tools/uitest/relay.py --port 1 --run-dir /R/.superpowers/uitest/run",
    "  999 " + RELAY_LINE,
])


class RelayFinderTests(unittest.TestCase):
    def find(self, own=999):
        return env.find_relays_in(env.parse_ps_listing(RELAY_LISTING), SCRIPT, RUN, own)

    def test_the_real_relay_line_matches_and_a_later_run_dir_flag_matches_too(self):
        self.assertEqual(self.find(), [500, 505])

    def test_a_relay_of_another_run_folder_an_editor_line_and_a_bare_relay_do_not_match(self):
        got = self.find()
        for pid in (501, 502, 503, 504):
            self.assertNotIn(pid, got)

    def test_our_own_pid_is_excluded(self):
        self.assertNotIn(999, self.find())
        self.assertIn(999, self.find(own=0))


class FixRound3Tests(EnvTestBase):
    def test_cleanup_with_no_state_file_stops_an_unrecorded_relay(self):
        fake = Fake(run_code=1, alive_pids={888}, unrecorded_relays=[888])
        self.assertEqual(self.main("cleanup", fake), 0, self.lines)
        self.assertIn(888, [k[0] for k in fake.kills])
        self.assertIn("ok: stop relay (unrecorded, pid 888)", self.lines)

    def test_unrecorded_relays_are_stopped_before_unrecorded_apps(self):
        fake = Fake(run_code=1, alive_pids={777, 888}, unrecorded=[777], unrecorded_relays=[888])
        self.main("stop", fake)
        pids = [k[0] for k in fake.kills]
        self.assertLess(pids.index(888), pids.index(777))

    def test_start_refuses_on_an_unrecorded_relay_and_deletes_nothing(self):
        self.make_binary()
        fake = Fake(alive_pids={888}, unrecorded_relays=[888])
        self.assertNotEqual(self.main("start", fake), 0)
        self.assertIn("FAILED: start: a relay is already running (pid 888); run cleanup", self.lines)
        self.assertEqual(fake.rmtrees, [])
        self.assertEqual(fake.spawns, [])


class AddProjectTests(EnvTestBase):
    def test_add_project_asks_the_relay_by_name_with_no_json_on_the_command_line(self):
        os.makedirs(os.path.join(self.run_dir, "project"))
        fake = Fake()
        self.assertEqual(self.main("add-project", fake), 0, self.lines)
        ui = os.path.join(env.HERE, "ui.py")
        self.assertEqual([r[0] for r in fake.runs], [
            [sys.executable, ui, "add-project"],
            [sys.executable, ui, "reload"],
            [sys.executable, ui, "wait-for", "UI Test Project"],
        ])
        self.assertEqual(self.lines, ["ok: create project group", "ok: reload", "ok: project listed"])

    def test_add_project_without_the_folder_runs_nothing(self):
        fake = Fake()
        self.assertNotEqual(self.main("add-project", fake), 0)
        self.assertEqual(fake.runs, [])
        self.assertTrue(self.lines[0].startswith("FAILED: project: "), self.lines)

    def test_a_failed_step_stops_the_rest(self):
        os.makedirs(os.path.join(self.run_dir, "project"))
        fake = Fake(run_code=1)
        self.assertNotEqual(self.main("add-project", fake), 0)
        self.assertEqual(len(fake.runs), 1)
        self.assertEqual(self.lines, ["FAILED: create project group: ui.py exited 1"])

    def test_the_project_name_is_the_relays(self):
        import relay
        self.assertEqual(env.PROJECT_NAME, relay.PROJECT_NAME)


class SeedCommentsTests(EnvTestBase):
    def project(self, git=True, story=True):
        path = os.path.join(self.run_dir, "project")
        os.makedirs(os.path.join(path, ".mezkaa", "stories"))
        if git:
            os.makedirs(os.path.join(path, ".git"))
        if story:  # the fixture's own copy of the PR's ticket
            shutil.copy(os.path.join(env.FIXTURE_DIR, ".mezkaa", "stories", "UIT-4.md"), self.story_path(path))
        return path

    def story_path(self, project):
        return os.path.join(project, ".mezkaa", "stories", "UIT-4.md")

    def story_text(self, project):
        with open(self.story_path(project), encoding="utf-8") as f:
            return f.read()

    def seed(self, fake=None):
        fake = fake or Fake()
        return self.main("seed-comments", fake), fake

    def seed_file(self, project):
        return os.path.join(project, ".mezkaa", "uitest-comments.json")

    def nothing_touched(self, fake, project):
        self.assertEqual(fake.runs, [], "no git call that writes")
        self.assertFalse(os.path.exists(self.seed_file(project)))
        self.assertFalse(os.path.exists(os.path.join(project, ".mezkaa", "features")))

    def test_seed_comments_writes_the_file(self):
        project = self.project()
        code, fake = self.seed()
        self.assertEqual(code, 0, self.lines)
        with open(self.seed_file(project), encoding="utf-8") as f:
            seeded = json.load(f)
        # One read per saved PR link, keyed by the link of the PR record the card shows.
        self.assertEqual(list(seeded), [env.SEED_PR_URL])
        with open(os.path.join(project, ".mezkaa", "features", env.SEED_SLUG + ".json"), encoding="utf-8") as f:
            record = json.load(f)
        self.assertEqual(record["url"], env.SEED_PR_URL)
        self.assertTrue(env.SEED_PR_URL.startswith("https://github.com/" + env.SEED_REPO + "/pull/"))
        self.assertTrue(env.SEED_REMOTE.startswith("https://github.com/" + env.SEED_REPO))
        # The answer's shape: the parser refuses a read without these.
        data = seeded[env.SEED_PR_URL]["data"]
        pr = data["repository"]["pullRequest"]
        self.assertTrue(data["viewer"]["login"])
        self.assertEqual((pr["state"], pr["isDraft"]), ("OPEN", False))
        for key in ("comments", "reviews", "reviewThreads"):
            self.assertIn("pageInfo", pr[key])
        for t in pr["reviewThreads"]["nodes"]:
            self.assertIn("pageInfo", t["comments"])
        comments = pr["comments"]["nodes"]
        self.assertTrue([c for c in comments if c["author"]["__typename"] == "User"])
        self.assertTrue([c for c in comments if c["author"]["__typename"] == "Bot"])
        self.assertTrue([c for c in comments if len(c["body"]) > 300 and "\n" in c["body"]], "one that needs cutting")
        self.assertTrue([r for r in pr["reviews"]["nodes"] if r["body"].strip()])
        threads = pr["reviewThreads"]["nodes"]
        self.assertTrue([t for t in threads if t["path"] and isinstance(t["line"], int)])
        self.assertTrue([t for t in threads if t["path"] and t["line"] is None], "an outdated thread")
        # What the card needs: a GitHub remote and the feature's branch, made with git.
        git = [r[0] for r in fake.runs]
        project_git = ["git", "-C", project]
        self.assertEqual(git, [project_git + ["remote", "add", "origin", env.SEED_REMOTE],
                               project_git + ["branch", "feature/" + env.SEED_SLUG, "HEAD"]])

    def test_every_git_call_has_the_projects_parent_as_ceiling(self):
        project = self.project()
        code, fake = self.seed()
        self.assertEqual(code, 0, self.lines)
        calls = [(c, e) for c, e, _ in fake.runs] + fake.asked
        self.assertTrue(calls)
        for cmd, e in calls:
            self.assertEqual(e.get("GIT_CEILING_DIRECTORIES"), os.path.realpath(os.path.dirname(project)), cmd)

    def test_a_project_without_dot_git_is_refused_before_any_git_call(self):
        project = self.project(git=False)
        code, fake = self.seed()
        self.assertNotEqual(code, 0)
        self.nothing_touched(fake, project)
        self.assertEqual(fake.asked, [], "not even a read: git would look in the parent")
        self.assertTrue(self.lines[-1].startswith("FAILED: project: "), self.lines)

    def test_a_project_whose_top_level_is_a_parent_folder_is_refused(self):
        project = self.project()
        fake = Fake()
        fake.answers[("rev-parse", "--show-toplevel")] = (0, os.path.dirname(project) + "\n")
        code, _ = self.seed(fake)
        self.assertNotEqual(code, 0)
        self.nothing_touched(fake, project)
        self.assertTrue(self.lines[-1].startswith("FAILED: project: "), self.lines)

    def test_a_top_level_that_cannot_be_read_is_refused(self):
        project = self.project()
        fake = Fake()
        fake.answers[("rev-parse", "--show-toplevel")] = (128, "")
        code, _ = self.seed(fake)
        self.assertNotEqual(code, 0)
        self.nothing_touched(fake, project)

    def test_a_different_origin_is_refused_and_nothing_changes(self):
        project = self.project()
        fake = Fake()
        fake.answers[("config", "--local", "--get", "remote.origin.url")] = (0, "git@github.com:someone/real.git\n")
        code, _ = self.seed(fake)
        self.assertNotEqual(code, 0)
        self.nothing_touched(fake, project)
        self.assertTrue(self.lines[-1].startswith("FAILED: remote: "), self.lines)

    def test_the_made_up_origin_is_left_as_it_is_and_an_existing_branch_is_kept(self):
        project = self.project()
        fake = Fake()
        fake.answers[("config", "--local", "--get", "remote.origin.url")] = (0, env.SEED_REMOTE + "\n")
        fake.answers[("rev-parse", "--verify", "--quiet", "refs/heads/feature/" + env.SEED_SLUG)] = (0, "abc\n")
        code, _ = self.seed(fake)
        self.assertEqual(code, 0, self.lines)
        self.assertEqual(fake.runs, [], "no remote add, no set-url, no branch")
        self.assertTrue(os.path.isfile(self.seed_file(project)))

    def test_the_origin_is_read_raw_from_the_projects_own_config(self):
        # `git remote get-url` expands a user's `url.*.insteadOf`; the raw local value does not.
        self.project()
        code, fake = self.seed()
        self.assertEqual(code, 0, self.lines)
        reads = [c[3:] for c, _ in fake.asked]
        self.assertIn(["config", "--local", "--get", "remote.origin.url"], reads)
        self.assertFalse([r for r in reads if "get-url" in r], reads)

    def test_the_ceiling_is_the_real_path_of_the_projects_parent(self):
        real = os.path.join(self.tmp, "real")
        os.makedirs(os.path.join(real, "run", "project", ".git"))
        os.makedirs(os.path.join(real, "run", "project", ".mezkaa", "stories"))
        shutil.copy(os.path.join(env.FIXTURE_DIR, ".mezkaa", "stories", "UIT-4.md"),
                    os.path.join(real, "run", "project", ".mezkaa", "stories", "UIT-4.md"))
        os.symlink(real, os.path.join(self.tmp, "link"))
        self.run_dir = os.path.join(self.tmp, "link", "run")
        code, fake = self.seed()
        self.assertEqual(code, 0, self.lines)
        calls = [(c, e) for c, e, _ in fake.runs] + fake.asked
        self.assertTrue(calls)
        for cmd, e in calls:
            self.assertEqual(e.get("GIT_CEILING_DIRECTORIES"), os.path.realpath(os.path.join(real, "run")), cmd)

    def test_git_location_variables_never_reach_a_git_call(self):
        project = self.project()
        names = ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR", "GIT_INDEX_FILE", "GIT_OBJECT_DIRECTORY", "GIT_NAMESPACE"]
        with mock.patch.dict(os.environ, {n: "/elsewhere" for n in names}):
            code, fake = self.seed()
        self.assertEqual(code, 0, self.lines)
        calls = [(c, e) for c, e, _ in fake.runs] + fake.asked
        self.assertTrue(calls)
        for cmd, e in calls:
            self.assertEqual([n for n in names if n in e], [], cmd)

    def test_git_location_variables_never_reach_the_fixtures_git_calls(self):
        names = ["GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR", "GIT_INDEX_FILE", "GIT_OBJECT_DIRECTORY", "GIT_NAMESPACE"]
        fake = Fake()
        with mock.patch.dict(os.environ, {n: "/elsewhere" for n in names}):
            self.assertEqual(self.main("fixture", fake), 0, self.lines)
        self.assertTrue(fake.runs)
        for cmd, e, _ in fake.runs:
            self.assertEqual([n for n in names if n in e], [], cmd)

    def test_the_seeded_prs_ticket_gets_the_features_name_once(self):
        project = self.project()
        before = self.story_text(project)
        code, _ = self.seed()
        self.assertEqual(code, 0, self.lines)
        after = self.story_text(project)
        self.assertEqual(after, before.replace("status: in_review\n", 'status: in_review\nfeature: "Photo notes"\n', 1))
        self.assertEqual(after.count("feature:"), 1)
        # Mezkaa's slug rule (`features::slugify`): ASCII letters and digits lowercased, other runs one `-`.
        slug = "-".join("".join(c if c.isascii() and c.isalnum() else " " for c in env.SEED_FEATURE.lower()).split())
        self.assertEqual(slug, env.SEED_SLUG)
        code, _ = self.seed()  # again: nothing more
        self.assertEqual(code, 0, self.lines)
        self.assertEqual(self.story_text(project), after)

    def test_the_ticket_the_record_lists_is_the_one_that_is_named(self):
        with open(os.path.join(env.TEMPLATES_DIR, "seed-pr-record.json"), encoding="utf-8") as f:
            self.assertEqual([t["id"] for t in json.load(f)["tickets"]], ["UIT-4"])

    def test_a_story_that_already_names_a_feature_is_left_alone(self):
        project = self.project()
        text = self.story_text(project).replace("status: in_review\n", "status: in_review\nfeature: \"Other\"\n", 1)
        with open(self.story_path(project), "w", encoding="utf-8") as f:
            f.write(text)
        code, _ = self.seed()
        self.assertEqual(code, 0, self.lines)
        self.assertEqual(self.story_text(project), text)

    def test_a_missing_story_fails_cleanly_and_writes_nothing(self):
        project = self.project(story=False)
        code, fake = self.seed()
        self.assertNotEqual(code, 0)
        self.assertTrue(self.lines[-1].startswith("FAILED: story: "), self.lines)
        self.assertEqual(fake.runs, [], "no git write either")
        self.assertFalse(os.path.exists(self.seed_file(project)))
        self.assertFalse(os.path.exists(os.path.join(project, ".mezkaa", "features")))

    def test_a_story_without_readable_frontmatter_fails_and_is_not_changed(self):
        project = self.project()
        with open(self.story_path(project), "w", encoding="utf-8") as f:
            f.write("no frontmatter here\n")
        code, fake = self.seed()
        self.assertNotEqual(code, 0)
        self.assertTrue(self.lines[-1].startswith("FAILED: story: "), self.lines)
        self.assertEqual(self.story_text(project), "no frontmatter here\n")
        self.assertEqual(fake.runs, [])
        self.assertFalse(os.path.exists(self.seed_file(project)))

    def test_a_failed_git_step_writes_nothing(self):
        project = self.project()
        code, _ = self.seed(Fake(run_code=1))
        self.assertNotEqual(code, 0)
        self.assertFalse(os.path.exists(self.seed_file(project)))
        self.assertTrue(self.lines[-1].startswith("FAILED"), self.lines)

    def test_seed_comments_without_the_project_runs_nothing(self):
        code, fake = self.seed()
        self.assertNotEqual(code, 0)
        self.assertEqual((fake.runs, fake.asked), ([], []))
        self.assertTrue(self.lines[0].startswith("FAILED: project: "), self.lines)

    def test_the_fixture_runs_git_under_the_same_ceiling(self):
        fake = Fake()
        self.assertEqual(self.main("fixture", fake), 0, self.lines)
        ceiling = os.path.realpath(os.path.dirname(os.path.join(self.run_dir, "project")))
        for cmd, e, _ in fake.runs:
            self.assertEqual(e.get("GIT_CEILING_DIRECTORIES"), ceiling, cmd)


@unittest.skipUnless(shutil.which("git"), "git is not installed")
class SeedCommentsRealGitTests(unittest.TestCase):
    """Real git in folders made under the system temp dir (never under this repo)."""

    def setUp(self):
        self.tmp = os.path.realpath(tempfile.mkdtemp(prefix="mezkaa-seed-test-"))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        empty = os.path.join(self.tmp, "empty-gitconfig")
        open(empty, "w").close()
        home = os.path.join(self.tmp, "home")
        os.makedirs(home)
        patch = mock.patch.dict(os.environ, {"HOME": home, "GIT_CONFIG_GLOBAL": empty, "GIT_CONFIG_NOSYSTEM": "1"})
        patch.start()
        self.addCleanup(patch.stop)
        for n in ("GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR", "GIT_INDEX_FILE", "GIT_OBJECT_DIRECTORY", "GIT_NAMESPACE"):
            p = mock.patch.dict(os.environ)
            p.start()
            self.addCleanup(p.stop)
            os.environ.pop(n, None)
        self.outer = os.path.join(self.tmp, "outer")
        self.run_dir = os.path.join(self.outer, "run")
        self.project = os.path.join(self.run_dir, "project")
        os.makedirs(os.path.join(self.project, ".mezkaa"))
        self.git(self.outer, "init", "-q")
        self.git(self.outer, "remote", "add", "origin", "https://example.invalid/real/outer.git")
        self.git(self.outer, "config", "user.name", "t")
        self.git(self.outer, "config", "user.email", "t@example.invalid")
        self.git(self.outer, "config", "commit.gpgsign", "false")
        self.git(self.outer, "commit", "-q", "--allow-empty", "-m", "outer")

    def git(self, where, *args):
        r = subprocess.run(["git", "-C", where] + list(args), capture_output=True, text=True)
        return r.stdout.strip()

    def outer_state(self):
        return (self.git(self.outer, "remote", "-v"), self.git(self.outer, "branch", "--list"),
                self.git(self.outer, "config", "--local", "--list"))

    def seed(self):
        lines = []
        fx = env.Effects(run=env.make_real_run(self.outer), rmtree=env.real_rmtree)
        env.cmd_seed_comments(env.Ctx(self.outer, self.run_dir, fx, env.Reporter(lines.append)))
        return lines

    def refused(self):
        before = self.outer_state()
        lines = self.seed()
        self.assertTrue(lines[-1].startswith("FAILED: project: "), lines)
        self.assertEqual(self.outer_state(), before, "the outer repository is untouched")
        self.assertFalse(os.path.exists(os.path.join(self.project, ".mezkaa", "uitest-comments.json")))

    def test_a_project_without_dot_git_never_reaches_the_outer_repository(self):
        self.refused()

    def test_a_project_with_an_empty_dot_git_folder_never_reaches_the_outer_repository(self):
        os.makedirs(os.path.join(self.project, ".git"))
        self.refused()

    def test_a_project_that_is_its_own_repository_gets_the_remote_and_the_branch_and_can_run_again(self):
        os.makedirs(os.path.join(self.project, ".mezkaa", "stories"), exist_ok=True)
        shutil.copy(os.path.join(env.FIXTURE_DIR, ".mezkaa", "stories", "UIT-4.md"),
                    os.path.join(self.project, ".mezkaa", "stories", "UIT-4.md"))
        self.git(self.project, "init", "-q")
        self.git(self.project, "config", "user.name", "t")
        self.git(self.project, "config", "user.email", "t@example.invalid")
        self.git(self.project, "config", "commit.gpgsign", "false")
        self.git(self.project, "commit", "-q", "--allow-empty", "-m", "inner")
        before = self.outer_state()
        # A user's insteadOf rewrite must not make the rerun fail (a global one, here the project's own is not it).
        self.git(self.project, "config", "--global", "url.git@github.com:.insteadOf", "https://github.com/")
        for _ in range(2):
            lines = self.seed()
            self.assertFalse([l for l in lines if l.startswith("FAILED")], lines)
        self.assertEqual(self.git(self.project, "config", "--local", "--get", "remote.origin.url"), env.SEED_REMOTE)
        self.assertIn("feature/" + env.SEED_SLUG, self.git(self.project, "branch", "--list"))
        self.assertTrue(os.path.isfile(os.path.join(self.project, ".mezkaa", "uitest-comments.json")))
        self.assertEqual(self.outer_state(), before, "the outer repository is untouched")


class SeedRoadmapTests(EnvTestBase):
    """`seed-roadmap <state>` copies one fixture into the test project, or removes the file."""

    def project(self):
        path = os.path.join(self.run_dir, "project")
        os.makedirs(os.path.join(path, ".mezkaa"))
        return path

    def seed_file(self, project):
        return os.path.join(project, ".mezkaa", "uitest-roadmap.json")

    def seed(self, state, fake=None):
        fake = fake or Fake()
        self.lines.clear()
        code = env.main(["seed-roadmap"] + ([state] if state else []), fx=fake.effects(), repo=self.repo,
                        run_dir=self.run_dir, out=self.lines.append)
        return code, fake

    def fixture_text(self, state):
        with open(os.path.join(env.FIXTURE_DIR, "roadmap-%s.json" % state), encoding="utf-8") as f:
            return f.read()

    def test_each_state_with_a_fixture_copies_it_byte_for_byte(self):
        project = self.project()
        for state in ("stopped", "understanding", "roadmap", "running", "broken", "tickets", "on-board"):
            code, fake = self.seed(state)
            self.assertEqual(code, 0, self.lines)
            self.assertEqual(self.lines, ["ok: roadmap seeded: %s" % state])
            with open(self.seed_file(project), encoding="utf-8") as f:
                self.assertEqual(f.read(), self.fixture_text(state), state)
            self.assertEqual(fake.runs, [], "no process, no git")

    def test_the_known_states_are_the_eight(self):
        self.assertEqual(env.ROADMAP_STATES, ("empty", "stopped", "understanding", "roadmap", "running", "broken",
                                              "tickets", "on-board"))

    def test_the_ticket_fixtures_carry_drafts_and_a_feature_on_the_board(self):
        def feats(state):
            return json.loads(self.fixture_text(state))["roadmap"]["features"]
        t = feats("tickets")
        self.assertTrue(any(d.get("large") for f in t for d in f["tickets"]), "a Large draft")
        self.assertTrue(any(f["tickets_unchallenged"] and f["tickets"] for f in t), "unchallenged drafts")
        self.assertTrue(any(f["tickets_note"] and f["tickets_left_out"] for f in t), "a note and a left-out draft")
        self.assertTrue(any(f["tickets_failed"] and not f["tickets"] for f in t), "a failed feature")
        self.assertTrue(any(f["decision"] == "kept" and not f["tickets"] and not f["tickets_failed"] for f in t), "kept, no drafts")
        self.assertFalse(any(f["placed"] for f in t))
        o = feats("on-board")
        placed = [p for f in o for p in f["placed"]]
        self.assertEqual(sorted(p["id"] for p in placed), ["UIT-2", "UIT-3", "UIT-9"])
        self.assertTrue(any(f["tickets"] and not f["placed"] for f in o), "drafts waiting")

    def test_every_fixture_state_has_its_file_and_only_those(self):
        names = sorted(n for n in os.listdir(env.FIXTURE_DIR) if n.startswith("roadmap-"))
        want = sorted("roadmap-%s.json" % s for s in env.ROADMAP_STATES if s != "empty")
        self.assertEqual(names, want)

    def test_empty_removes_the_file_and_can_run_with_none(self):
        project = self.project()
        self.assertEqual(self.seed("roadmap")[0], 0)
        self.assertTrue(os.path.exists(self.seed_file(project)))
        code, _ = self.seed("empty")
        self.assertEqual(code, 0, self.lines)
        self.assertFalse(os.path.exists(self.seed_file(project)))
        self.assertEqual(self.lines, ["ok: roadmap seed removed"])
        code, _ = self.seed("empty")
        self.assertEqual(code, 0, "no file is not a failure")

    def test_an_unknown_or_missing_state_fails_with_the_list_and_changes_nothing(self):
        project = self.project()
        for state in ("nope", "../../x", None):
            code, _ = self.seed(state)
            self.assertNotEqual(code, 0)
            self.assertTrue(self.lines[0].startswith("FAILED: state: "), self.lines)
            for s in env.ROADMAP_STATES:
                self.assertIn(s, self.lines[0])
            self.assertFalse(os.path.exists(self.seed_file(project)))

    def test_without_the_project_it_fails_and_writes_nothing(self):
        code, _ = self.seed("roadmap")
        self.assertNotEqual(code, 0)
        self.assertTrue(self.lines[0].startswith("FAILED: project: "), self.lines)
        self.assertFalse(os.path.exists(os.path.join(self.run_dir, "project")))

    def test_the_fixture_step_leaves_the_roadmap_fixtures_out_of_the_project(self):
        fx = env.Effects(run=lambda *a: 0, rmtree=env.real_rmtree)
        env.cmd_fixture(env.Ctx(self.repo, self.run_dir, fx, env.Reporter(self.lines.append)))
        left = [n for n in os.listdir(os.path.join(self.run_dir, "project")) if n.startswith("roadmap-")]
        self.assertEqual(left, [])


if __name__ == "__main__":
    unittest.main()
