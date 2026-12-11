"""Tests of capture.py. The runners are fakes: no app starts, no file is restored."""
import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import capture  # noqa: E402


def shot(name, steps=None, live=False, hand=False, note=""):
    return {"name": name, "page": "01-install.md", "steps": steps or [], "live": live, "hand": hand, "note": note}


SHOTS = {"window": {"width": 1280, "height": 832}, "shots": [
    shot("01-a.png", [["tap", "Settings"]]),
    shot("01-b.png", [["tap", "Missing"]]),
    shot("01-c.png", [["tap", "Board"]]),
    shot("02-live.png", live=True),
    shot("02-hand.png", hand=True, note="By hand: open the picker."),
]}


class Fake:
    """Records every call; `ui_fail` maps a ui argv's first two items to an exit code or an exception."""

    def __init__(self, quiet=(), restore=None, has_project=True, env_codes=None, ui_fail=None):
        self.calls = []
        self.lines = []
        self._quiet = list(quiet)
        self._restore = restore
        self._has = has_project
        self.env_codes = env_codes or {}
        self.ui_fail = ui_fail or {}

    def deps(self):
        return capture.Deps(restore=self.restore, quiet=self.quiet, has_project=self.has_project,
                            env=self.env, ui=self.ui, out=self.lines.append)

    def restore(self):
        self.calls.append(("restore",))
        return self._restore

    def quiet(self):
        self.calls.append(("quiet",))
        return self._quiet

    def has_project(self):
        self.calls.append(("has_project",))
        return self._has

    def env(self, sub):
        self.calls.append(("env", sub))
        return self.env_codes.get(sub, 0)

    def ui(self, argv):
        self.calls.append(("ui",) + tuple(argv))
        hit = self.ui_fail.get(tuple(argv[:2]))
        if isinstance(hit, BaseException):
            raise hit
        if hit:
            return hit, "not found: no visible control with text %r" % argv[1]
        return 0, "ok"

    def envs(self):
        return [c[1] for c in self.calls if c[0] == "env"]


class PlanTests(unittest.TestCase):
    def test_plan_skips_live_and_hand_shots(self):
        names = [s["name"] for s in capture.plan(SHOTS, [])]
        self.assertEqual(names, ["01-a.png", "01-b.png", "01-c.png"])

    def test_only_filters_by_name_and_unknown_name_fails(self):
        self.assertEqual([s["name"] for s in capture.plan(SHOTS, ["01-c.png", "01-a.png"])], ["01-a.png", "01-c.png"])
        self.assertEqual(capture.plan(SHOTS, ["02-hand.png"]), [])
        with self.assertRaises(ValueError) as cm:
            capture.plan(SHOTS, ["01-a.png", "99-nope.png"])
        self.assertIn("99-nope.png", str(cm.exception))

    def test_step_argv_for_each_verb(self):
        cases = [
            (["tap", "Board", {"index": 1}], ["tap", "Board", "--index", "1"]),
            (["tap", "New chat", {"contains": True}], ["tap", "New chat", "--contains"]),
            (["tap", "New chat", {"contains": False}], ["tap", "New chat"]),
            (["tap", "Settings"], ["tap", "Settings"]),
            (["tap-css", ".a .b"], ["tap-css", ".a .b"]),
            (["scroll-to", "Limits"], ["scroll-to", "Limits"]),
            (["wait-for", "found", {"timeout": 30}], ["wait-for", "found", "--timeout", "30"]),
            (["wait-gone", "Stop", {"timeout": 2.5}], ["wait-gone", "Stop", "--timeout", "2.5"]),
            (["wait-for", "found"], ["wait-for", "found"]),
            (["type", "#name", {"text": "Tidepool", "clear": True}], ["type", "#name", "Tidepool", "--clear"]),
            (["type", "#name", {"text": "x"}], ["type", "#name", "x"]),
        ]
        for step, argv in cases:
            self.assertEqual(capture.step_argv(step), argv, step)

    def test_step_argv_and_check_docs_agree_on_the_real_shot_list(self):
        import json
        import check_docs
        with open(capture.SHOTS_PATH, encoding="utf-8") as f:
            shots = json.load(f)
        for s in shots["shots"]:
            for step in s["steps"]:
                self.assertIsNone(check_docs.step_problem(step), (s["name"], step))
                capture.step_argv(step)

    def test_step_argv_refuses_what_ui_py_cannot_take(self):
        for bad in (["eval", "x"], ["tap"], "tap", ["type", "#n"], ["type", "#n", {"clear": True}],
                    ["tap", "x", {"bogus": 1}], ["wait-for", "x", {"index": 1}], ["tap", "x", {"index": True}],
                    ["tap-css", ".a", {"index": 1}], ["tap-css", ".a", {"index": 0}], ["tap", "-x"], ["tap", 5],
                    [["x"], 1], ["wait-for", "x", {"timeout": "soon"}], ["scroll-to", "x", {"contains": True}],
                    ["tap", "x", {"contains": 1}]):
            with self.assertRaises(ValueError, msg=repr(bad)):
                capture.step_argv(bad)


class CaptureTests(unittest.TestCase):
    def run_capture(self, fake, only=()):
        return capture.capture(SHOTS, list(only), fake.deps())

    def test_each_shot_reloads_waits_runs_its_steps_and_shoots(self):
        f = Fake()
        self.assertEqual(self.run_capture(f, ["01-a.png"]), 0)
        self.assertEqual(f.calls, [
            ("restore",), ("quiet",), ("env", "start"), ("has_project",),
            ("ui", "reload"), ("ui", "wait-for", capture.CHAT_FIRST_TEXT, "--timeout", str(capture.CHAT_WAIT)),
            ("ui", "tap", "Settings"), ("ui", "shot", "manual/images/01-a.png"),
            ("env", "stop"),
        ])
        self.assertIn("shot: 01-a.png", f.lines)

    def test_a_failed_shot_does_not_stop_the_rest(self):
        f = Fake(ui_fail={("tap", "Missing"): 1})
        self.assertEqual(self.run_capture(f), 1)
        self.assertIn("shot: 01-a.png", f.lines)
        self.assertIn("shot: 01-c.png", f.lines)
        failed = [x for x in f.lines if x.startswith("FAILED: 01-b.png: ")]
        self.assertEqual(len(failed), 1, f.lines)
        self.assertIn("Missing", failed[0])
        self.assertNotIn(("ui", "shot", "manual/images/01-b.png"), f.calls)
        self.assertEqual(f.envs(), ["start", "stop"])

    def test_app_is_stopped_even_when_a_step_raises(self):
        f = Fake(ui_fail={("tap", "Missing"): RuntimeError("relay gone")})
        self.assertEqual(self.run_capture(f), 1)
        self.assertTrue(any(x.startswith("FAILED: 01-b.png: ") and "relay gone" in x for x in f.lines), f.lines)
        self.assertIn("shot: 01-c.png", f.lines)
        self.assertEqual(f.envs(), ["start", "stop"])
        f = Fake(ui_fail={("tap", "Missing"): KeyboardInterrupt()})
        with self.assertRaises(KeyboardInterrupt):
            self.run_capture(f)
        self.assertEqual(f.envs(), ["start", "stop"])

    def test_app_is_stopped_when_start_fails(self):
        f = Fake(env_codes={"start": 1})
        self.assertEqual(self.run_capture(f), 1)
        self.assertEqual(f.envs(), ["start", "stop"])
        self.assertFalse([c for c in f.calls if c[0] == "ui"])

    def test_add_project_only_when_the_restored_data_has_none(self):
        f = Fake(has_project=False)
        self.assertEqual(self.run_capture(f, ["01-a.png"]), 0)
        self.assertEqual(f.envs(), ["start", "add-project", "stop"])
        f = Fake(has_project=False, env_codes={"add-project": 1})
        self.assertEqual(self.run_capture(f, ["01-a.png"]), 1)
        self.assertEqual(f.envs(), ["start", "add-project", "stop"])
        self.assertFalse([c for c in f.calls if c[0] == "ui"])

    def test_a_failed_project_check_stops_the_app(self):
        import sqlite3

        class Broken(Fake):
            def has_project(self):
                self.calls.append(("has_project",))
                raise sqlite3.OperationalError("database is locked")
        f = Broken()
        self.assertEqual(self.run_capture(f), 1)
        self.assertEqual(f.envs(), ["start", "stop"])
        self.assertFalse([c for c in f.calls if c[0] == "ui"])
        self.assertTrue(any(x.startswith("FAILED: add-project check: ") and "locked" in x for x in f.lines), f.lines)

    def test_nothing_to_shoot_restores_and_starts_nothing(self):
        f = Fake()
        self.assertEqual(self.run_capture(f, ["02-hand.png", "02-live.png"]), 0)
        self.assertEqual(f.calls, [])
        self.assertIn("skipped (hand): 02-hand.png", f.lines)

    def test_not_quiet_starts_nothing(self):
        f = Fake(quiet=["an answer waits: web/.mezkaa/answers/TIDE-2.json"])
        self.assertEqual(self.run_capture(f), 1)
        self.assertEqual(f.envs(), [])
        self.assertTrue(any("TIDE-2" in x for x in f.lines))

    def test_failed_restore_starts_nothing_and_skips_the_quiet_check(self):
        f = Fake(restore="the demo app is running")
        self.assertEqual(self.run_capture(f), 1)
        self.assertEqual(f.calls, [("restore",)])
        self.assertTrue(any("running" in x for x in f.lines))

    def test_unknown_only_name_starts_nothing(self):
        f = Fake()
        self.assertEqual(self.run_capture(f, ["99-nope.png"]), 1)
        self.assertEqual(f.calls, [])

    def test_bad_step_fails_that_shot_only(self):
        shots = {"shots": [shot("01-a.png", [["tap-css", ".x", {"index": 1}]]), shot("01-c.png")]}
        f = Fake()
        self.assertEqual(capture.capture(shots, [], f.deps()), 1)
        self.assertTrue(any(x.startswith("FAILED: 01-a.png: ") for x in f.lines))
        self.assertIn("shot: 01-c.png", f.lines)

    def test_skipped_live_and_hand_lists_are_printed_last(self):
        f = Fake()
        self.run_capture(f)
        self.assertEqual(f.lines[-2:], ["skipped (live): 02-live.png", "skipped (hand): 02-hand.png"])

    def test_list_hand_prints_names_and_notes_and_starts_nothing(self):
        f = Fake()
        lines = []
        self.assertEqual(capture.main(["--list-hand"], deps=f.deps(), shots=SHOTS, out=lines.append), 0)
        self.assertEqual(lines, ["02-hand.png: By hand: open the picker."])
        self.assertEqual(f.calls, [])

    def test_main_passes_only_names(self):
        f = Fake()
        self.assertEqual(capture.main(["--only", "01-c.png"], deps=f.deps(), shots=SHOTS), 0)
        self.assertIn("shot: 01-c.png", f.lines)
        self.assertNotIn("shot: 01-a.png", f.lines)

    def test_real_restore_refuses_while_the_demo_app_runs(self):
        from unittest import mock
        with mock.patch.object(capture.snapshot, "demo_app_running", return_value=True), \
                mock.patch.object(capture.snapshot, "restore_unchecked", side_effect=AssertionError("restored")):
            why = capture.real_restore()
        self.assertIn("running", why)

    def test_ui_runs_against_the_demo_run_folder(self):
        import env
        argv = capture.ui_command(["reload"])
        i = argv.index("--run-dir")
        self.assertEqual(argv[i + 1], env.default_run_dir(capture.REPO_ROOT, env.DEMO))
        self.assertTrue(argv[1].endswith(os.path.join("tools", "uitest", "ui.py")))
        self.assertEqual(argv[-1], "reload")
        self.assertEqual(capture.env_command("stop")[-3:], ["--flavour", "demo", "stop"])


if __name__ == "__main__":
    unittest.main()
