import contextlib
import io
import json
import os
import sys
import tempfile
import threading
import time
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))

import ui  # noqa: E402


def relay_thread(run, answer, seen, errors):
    """Plays the relay. `seen` holds only parsed requests (dicts); a request
    file that cannot be read whole goes to `errors` (it would mean a
    non-atomic write). A `.tmp` file is simply not looked at."""
    stop = threading.Event()

    def loop():
        req = os.path.join(run, "req")
        while not stop.is_set():
            try:
                names = sorted(os.listdir(req))
            except OSError:
                names = []
            for n in names:
                if not n.endswith(".json"):
                    continue
                try:
                    with open(os.path.join(req, n)) as f:
                        r = json.load(f)
                except FileNotFoundError:
                    continue
                except Exception as e:
                    errors.append((n, repr(e)))
                    continue
                try:
                    seen.append(r)
                    # Take the request before answering, as the real relay does,
                    # so req/ is already empty when ui.py sees the answer.
                    os.remove(os.path.join(req, n))
                    os.makedirs(os.path.join(run, "res"), exist_ok=True)
                    out = os.path.join(run, "res", r["id"] + ".json")
                    with open(out + ".tmp", "w") as f:
                        json.dump(dict(answer, id=r["id"]), f)
                    os.rename(out + ".tmp", out)
                except OSError:
                    continue
            time.sleep(0.01)

    t = threading.Thread(target=loop, daemon=True)
    t.start()
    return stop, t


def run_ui(argv):
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        code = ui.main(argv)
    return code, out.getvalue(), err.getvalue()


class UiTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.run = self.tmp.name

    def tearDown(self):
        for stop, t in getattr(self, "_threads", []):
            stop.set()
            t.join(5)
        self.tmp.cleanup()

    def play(self, answer):
        seen, self.errors = [], []
        self._threads = getattr(self, "_threads", [])
        self._threads.append(relay_thread(self.run, answer, seen, self.errors))
        return seen

    def test_ui_writes_an_atomic_request_and_prints_the_value(self):
        seen = self.play({"ok": True, "value": [{"index": 0, "text": "A"}]})
        code, out, _ = run_ui(["--run-dir", self.run, "list"])
        self.assertEqual(code, 0)
        self.assertEqual(json.loads(out), [{"index": 0, "text": "A"}])
        self.assertEqual(seen[0]["cmd"], "list")
        self.assertEqual(seen[0]["args"], {})
        self.assertEqual(self.errors, [])
        self.assertEqual(os.listdir(os.path.join(self.run, "req")), [])

    def test_a_string_value_prints_plain(self):
        self.play({"ok": True, "value": "hello مرحبا"})
        code, out, _ = run_ui(["--run-dir", self.run, "text", "h1"])
        self.assertEqual(code, 0)
        self.assertEqual(out, "hello مرحبا\n")

    def test_ui_exits_1_and_prints_the_error_on_ok_false(self):
        self.play({"ok": False, "error": "not found: Nope"})
        code, out, err = run_ui(["--run-dir", self.run, "tap", "Nope"])
        self.assertEqual(code, 1)
        self.assertIn("not found: Nope", out + err)

    def test_ui_times_out_with_exit_2_when_nothing_answers(self):
        t0 = time.monotonic()
        code, out, err = run_ui(["--run-dir", self.run, "--timeout", "0.3", "list"])
        self.assertEqual(code, 2)
        self.assertLess(time.monotonic() - t0, 5)
        self.assertTrue(err or out)

    def test_tap_flags_reach_the_request(self):
        seen = self.play({"ok": True, "value": None})
        code, _, _ = run_ui(["--run-dir", self.run, "tap", "Open", "--index", "2", "--contains"])
        self.assertEqual(code, 0)
        self.assertEqual(seen[0]["cmd"], "tap")
        self.assertEqual(seen[0]["args"], {"text": "Open", "index": 2, "contains": True})

    def test_wait_for_has_its_own_timeout_in_args(self):
        seen = self.play({"ok": True, "value": None})
        run_ui(["--run-dir", self.run, "--timeout", "5", "wait-for", "Hi", "--timeout", "7"])
        self.assertEqual(seen[0]["cmd"], "wait-for")
        self.assertEqual(seen[0]["args"], {"text": "Hi", "timeout": 7.0})

    def test_other_commands_build_their_args(self):
        seen = self.play({"ok": True, "value": None})
        base = ["--run-dir", self.run]
        run_ui(base + ["type", "textarea", "hi", "--clear"])
        run_ui(base + ["add-project"])
        run_ui(base + ["count", ".card"])
        run_ui(base + ["attr", "a.go", "href"])
        run_ui(base + ["shot", "x.png"])
        run_ui(base + ["tap-css", "#a"])
        run_ui(base + ["reload"])
        run_ui(base + ["close-window"])
        got = [(s["cmd"], s["args"]) for s in seen]
        self.assertEqual(got, [
            ("type", {"selector": "textarea", "text": "hi", "clear": True}),
            ("add-project", {}),
            ("count", {"selector": ".card"}),
            ("attr", {"selector": "a.go", "name": "href"}),
            ("shot", {"path": "x.png"}),
            ("tap-css", {"selector": "#a"}),
            ("reload", {}),
            ("close-window", {}),
        ])

    def test_count_prints_the_number(self):
        self.play({"ok": True, "value": 3})
        code, out, _ = run_ui(["--run-dir", self.run, "count", ".card"])
        self.assertEqual((code, out), (0, "3\n"))

    def test_count_of_zero_prints_0(self):
        self.play({"ok": True, "value": 0})
        code, out, _ = run_ui(["--run-dir", self.run, "count", ".card"])
        self.assertEqual((code, out), (0, "0\n"))

    def test_attr_prints_the_value_or_none(self):
        self.play({"ok": True, "value": "/x"})
        code, out, _ = run_ui(["--run-dir", self.run, "attr", "a", "href"])
        self.assertEqual((code, out), (0, "/x\n"))

    def test_an_absent_attr_prints_none_in_brackets(self):
        self.play({"ok": True, "value": None})
        code, out, _ = run_ui(["--run-dir", self.run, "attr", "a", "href"])
        self.assertEqual((code, out), (0, "(none)\n"))

    def usage_error(self, argv):
        err = io.StringIO()
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(err):
            with self.assertRaises(SystemExit) as cm:
                ui.main(["--run-dir", self.run] + argv)
        self.assertFalse(os.path.exists(os.path.join(self.run, "req")), argv)
        return cm.exception.code, err.getvalue()

    def test_usage_errors_exit_1_not_2_and_write_no_request(self):
        for argv in (["explode"], ["tap"], ["attr", "a"], ["tap", "X", "--index", "two"],
                     ["js", "return 1"], ["invoke", "create_project_group", "{}"], [],
                     ["--timeout", "soon", "list"]):
            code, err = self.usage_error(argv)
            self.assertEqual(code, 1, argv)
            self.assertIn("usage:", err, argv)

    def test_help_still_exits_0(self):
        code, _ = self.usage_error(["--help"])
        self.assertEqual(code, 0)
        code, _ = self.usage_error(["tap", "--help"])
        self.assertEqual(code, 0)

    def test_shot_prints_saved_with_the_path(self):
        self.play({"ok": True, "value": "/x/docs/superpowers/tests/a.png"})
        code, out, _ = run_ui(["--run-dir", self.run, "shot", "a.png"])
        self.assertEqual((code, out), (0, "saved /x/docs/superpowers/tests/a.png\n"))

    def test_a_null_value_prints_ok(self):
        self.play({"ok": True, "value": None})
        code, out, _ = run_ui(["--run-dir", self.run, "reload"])
        self.assertEqual((code, out), (0, "ok\n"))

    def test_scroll_to_sends_the_text(self):
        seen = self.play({"ok": True, "value": {"tag": "div", "text": "Done"}})
        code, out, _ = run_ui(["--run-dir", self.run, "scroll-to", "Done"])
        self.assertEqual(code, 0)
        self.assertEqual(seen[0]["cmd"], "scroll-to")
        self.assertEqual(seen[0]["args"], {"text": "Done"})

    def test_request_ids_sort_by_creation_and_do_not_collide(self):
        a, b = ui.new_request_id(), ui.new_request_id()
        self.assertLess(a, b)

    def test_no_arguments_exits_non_zero(self):
        with self.assertRaises(SystemExit) as cm:
            run_ui([])
        self.assertNotEqual(cm.exception.code, 0)


if __name__ == "__main__":
    unittest.main()
