import contextlib
import io
import json
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))

import relay  # noqa: E402
import wd  # noqa: E402


class FakeDriver:
    def __init__(self):
        self.calls = []
        self.fail = None
        self.opens = 0

    def open(self):
        self.opens += 1
        return "S"

    def list_(self):
        return []

    def controls(self):
        self.calls.append(("controls",))
        if self.fail:
            e, self.fail = self.fail, None
            raise e
        return [{"index": 0, "tag": "button", "text": "A", "disabled": False}]

    def scroll_to(self, text):
        self.calls.append(("scroll_to", text))
        return {"tag": "div", "text": text}

    def tap(self, text, index=None, contains=False):
        self.calls.append(("tap", text, index, contains))
        return {"index": 0, "text": text}

    def shot_bytes(self):
        self.calls.append(("shot_bytes",))
        return b"png"

    def reload(self):
        self.calls.append(("reload",))
        if self.fail:
            e = self.fail
            raise e

    def invoke(self, command, args):
        self.calls.append(("invoke", command, args))
        return {"id": 7}

    def js(self, script, args=()):
        self.calls.append(("js", script, args))
        return 1

    def count(self, selector):
        self.calls.append(("count", selector))
        return 3

    def attr(self, selector, name):
        self.calls.append(("attr", selector, name))
        return None


def put(run, name, obj):
    os.makedirs(os.path.join(run, "req"), exist_ok=True)
    with open(os.path.join(run, "req", name), "w") as f:
        json.dump(obj, f)


def get(run, id_):
    with open(os.path.join(run, "res", id_ + ".json")) as f:
        return json.load(f)


class RelayTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = os.path.realpath(self.tmp.name)
        self.run = os.path.join(self.root, ".superpowers", "uitest", "run")
        os.makedirs(self.run)

    def tearDown(self):
        self.tmp.cleanup()

    def test_serve_once_answers_in_name_order_and_removes_requests(self):
        d = FakeDriver()
        put(self.run, "002.json", {"id": "002", "cmd": "tap", "args": {"text": "B", "index": 2, "contains": True}})
        put(self.run, "001.json", {"id": "001", "cmd": "list", "args": {}})
        n = relay.serve_once(self.run, d, self.root)
        self.assertEqual(n, 2)
        self.assertEqual([c[0] for c in d.calls], ["controls", "tap"])
        self.assertEqual(d.calls[1], ("tap", "B", 2, True))
        self.assertEqual(get(self.run, "001")["ok"], True)
        self.assertEqual(get(self.run, "001")["value"][0]["text"], "A")
        self.assertEqual(os.listdir(os.path.join(self.run, "req")), [])
        self.assertEqual(sorted(os.listdir(os.path.join(self.run, "res"))), ["001.json", "002.json"])

    def test_a_tmp_file_is_left_alone(self):
        put(self.run, "001.json.tmp", {"id": "001", "cmd": "list", "args": {}})
        self.assertEqual(relay.serve_once(self.run, FakeDriver(), self.root), 0)
        self.assertEqual(os.listdir(os.path.join(self.run, "req")), ["001.json.tmp"])

    def test_no_req_folder_is_fine(self):
        self.assertEqual(relay.serve_once(self.run, FakeDriver(), self.root), 0)

    def test_an_unknown_cmd_gets_ok_false(self):
        r = relay.handle(FakeDriver(), self.root, {"id": "1", "cmd": "explode", "args": {}})
        self.assertFalse(r["ok"])
        self.assertIn("explode", r["error"])

    def test_a_driver_error_becomes_ok_false_with_its_message(self):
        d = FakeDriver()
        d.fail = wd.WdError("boom\nsecond line")
        r = relay.handle(d, self.root, {"id": "1", "cmd": "list", "args": {}})
        self.assertEqual(r["ok"], False)
        self.assertEqual(r["error"], "boom second line")

    def test_a_bad_request_file_gets_an_answer_and_does_not_stop_the_relay(self):
        os.makedirs(os.path.join(self.run, "req"))
        with open(os.path.join(self.run, "req", "001.json"), "w") as f:
            f.write("{not json")
        put(self.run, "002.json", {"id": "002", "cmd": "list", "args": {}})
        self.assertEqual(relay.serve_once(self.run, FakeDriver(), self.root), 2)
        self.assertFalse(get(self.run, "001")["ok"])
        self.assertTrue(get(self.run, "002")["ok"])

    def test_shot_outside_the_allowed_folders_is_refused(self):
        d = FakeDriver()
        home = os.path.join(os.path.expanduser("~"), "x.png")
        for p in ["/etc/x.png", "../../x.png", home]:
            r = relay.handle(d, self.root, {"id": "1", "cmd": "shot", "args": {"path": p}})
            self.assertFalse(r["ok"], p)
        self.assertEqual(d.calls, [])

    def test_a_symlink_out_of_the_tests_folder_is_refused(self):
        tests = os.path.join(self.root, "docs", "superpowers", "tests")
        os.makedirs(tests)
        outside = os.path.join(self.root, "elsewhere")
        os.makedirs(outside)
        os.symlink(outside, os.path.join(tests, "link"))
        d = FakeDriver()
        r = relay.handle(d, self.root, {"id": "1", "cmd": "shot", "args": {"path": os.path.join(tests, "link", "x.png")}})
        self.assertFalse(r["ok"])
        self.assertEqual(os.listdir(outside), [])

    def test_an_id_field_cannot_move_the_answer_file(self):
        put(self.run, "001.json", {"id": "../x", "cmd": "list", "args": {}})
        relay.serve_once(self.run, FakeDriver(), self.root)
        self.assertEqual(get(self.run, "001")["id"], "001")
        self.assertEqual(os.listdir(os.path.join(self.run, "res")), ["001.json"])
        self.assertFalse(os.path.exists(os.path.join(self.run, "x.json")))

    def test_a_disallowed_stem_is_set_aside_and_not_run(self):
        d = FakeDriver()
        put(self.run, "a b.json", {"id": "1", "cmd": "list", "args": {}})
        put(self.run, "..x.json", {"id": "1", "cmd": "list", "args": {}})
        relay.serve_once(self.run, d, self.root)
        self.assertEqual(d.calls, [])
        self.assertEqual(sorted(os.listdir(os.path.join(self.run, "req"))), ["..x.json.bad", "a b.json.bad"])

    def test_a_non_string_id_does_not_stop_the_relay_or_run_twice(self):
        d = FakeDriver()
        put(self.run, "001.json", {"id": 5, "cmd": "list", "args": {}})
        put(self.run, "002.json", {"id": [], "cmd": "list", "args": {}})
        relay.serve_once(self.run, d, self.root)
        relay.serve_once(self.run, d, self.root)
        self.assertEqual(len(d.calls), 2)
        self.assertEqual(os.listdir(os.path.join(self.run, "req")), [])
        self.assertTrue(get(self.run, "001")["ok"])

    def test_an_answer_that_cannot_be_written_leaves_no_request_to_rerun(self):
        d = FakeDriver()
        os.makedirs(os.path.join(self.run, "res", "001.json"))  # a directory is in the way
        put(self.run, "001.json", {"id": "001", "cmd": "list", "args": {}})
        relay.serve_once(self.run, d, self.root)
        relay.serve_once(self.run, d, self.root)
        self.assertEqual(len(d.calls), 1)
        self.assertEqual(os.listdir(os.path.join(self.run, "req")), ["001.json.bad"])

    def test_a_directory_named_like_a_request_does_not_loop(self):
        d = FakeDriver()
        os.makedirs(os.path.join(self.run, "req", "x.json"))
        relay.serve_once(self.run, d, self.root)
        relay.serve_once(self.run, d, self.root)
        self.assertEqual(d.calls, [])

    def test_a_leftover_run_file_is_answered_failed_and_not_executed(self):
        d = FakeDriver()
        put(self.run, "001.json.run", {"id": "001", "cmd": "list", "args": {}})
        self.assertEqual(relay.recover_leftovers(self.run), 1)
        r = get(self.run, "001")
        self.assertFalse(r["ok"])
        self.assertEqual(r["error"], "relay restarted before this request finished")
        self.assertEqual(os.listdir(os.path.join(self.run, "req")), [])
        relay.serve_once(self.run, d, self.root)
        self.assertEqual(d.calls, [])

    def test_a_planted_tmp_symlink_is_not_followed(self):
        victim = os.path.join(self.root, "victim.txt")
        with open(victim, "w") as f:
            f.write("keep")
        os.makedirs(os.path.join(self.run, "res"))
        os.symlink(victim, os.path.join(self.run, "res", "001.json.tmp"))
        put(self.run, "001.json", {"id": "001", "cmd": "list", "args": {}})
        relay.serve_once(self.run, FakeDriver(), self.root)
        with open(victim) as f:
            self.assertEqual(f.read(), "keep")
        self.assertTrue(get(self.run, "001")["ok"])

    def test_res_replaced_by_a_symlink_is_not_written_through(self):
        outside = os.path.join(self.root, "outside")
        os.makedirs(outside)
        os.symlink(outside, os.path.join(self.run, "res"))
        d = FakeDriver()
        put(self.run, "001.json", {"id": "001", "cmd": "list", "args": {}})
        put(self.run, "002.json", {"id": "002", "cmd": "list", "args": {}})
        self.assertEqual(relay.serve_once(self.run, d, self.root), 2)
        self.assertEqual(os.listdir(outside), [])
        self.assertEqual(len(d.calls), 2)  # the relay carried on

    def test_a_final_answer_name_that_is_a_symlink_is_refused(self):
        victim = os.path.join(self.root, "victim.txt")
        with open(victim, "w") as f:
            f.write("keep")
        os.makedirs(os.path.join(self.run, "res"))
        os.symlink(victim, os.path.join(self.run, "res", "001.json"))
        put(self.run, "001.json", {"id": "001", "cmd": "list", "args": {}})
        relay.serve_once(self.run, FakeDriver(), self.root)
        with open(victim) as f:
            self.assertEqual(f.read(), "keep")

    def test_a_shot_whose_parent_became_a_symlink_writes_nothing_outside(self):
        tests = os.path.join(self.root, "docs", "superpowers", "tests")
        outside = os.path.join(self.root, "outside")
        os.makedirs(tests)
        os.makedirs(outside)
        os.symlink(outside, os.path.join(tests, "s"))
        r = relay.handle(FakeDriver(), self.root, {"id": "1", "cmd": "shot", "args": {"path": os.path.join(tests, "s", "a.png")}})
        self.assertFalse(r["ok"])
        self.assertEqual(os.listdir(outside), [])

    def test_scroll_to_is_dispatched(self):
        d = FakeDriver()
        r = relay.handle(d, self.root, {"id": "1", "cmd": "scroll-to", "args": {"text": "Done"}})
        self.assertEqual(r["value"], {"tag": "div", "text": "Done"})
        self.assertEqual(d.calls, [("scroll_to", "Done")])

    def test_shot_answers_with_the_resolved_path(self):
        p = "docs/superpowers/tests/z.png"
        r = relay.handle(FakeDriver(), self.root, {"id": "1", "cmd": "shot", "args": {"path": p}})
        self.assertEqual(r["value"], os.path.join(self.root, p))

    def test_a_normal_shot_writes_the_bytes_and_creates_folders(self):
        p = os.path.join(self.root, "docs", "superpowers", "tests", "run1", "a.png")
        r = relay.handle(FakeDriver(), self.root, {"id": "1", "cmd": "shot", "args": {"path": p}})
        self.assertTrue(r["ok"], r)
        with open(p, "rb") as f:
            self.assertEqual(f.read(), b"png")
        self.assertEqual(os.listdir(os.path.dirname(p)), ["a.png"])  # no temp left

    def test_shot_inside_the_allowed_folders_is_taken(self):
        d = FakeDriver()
        a = os.path.join(self.root, "docs", "superpowers", "tests", "s", "a.png")
        r = relay.handle(d, self.root, {"id": "1", "cmd": "shot", "args": {"path": a}})
        self.assertTrue(r["ok"], r)
        rel = "docs/superpowers/tests/b.png"
        r = relay.handle(d, self.root, {"id": "2", "cmd": "shot", "args": {"path": rel}}, run_dir=self.run)
        self.assertTrue(r["ok"], r)
        b = os.path.join(self.run, "c.png")
        r = relay.handle(d, self.root, {"id": "3", "cmd": "shot", "args": {"path": b}}, run_dir=self.run)
        self.assertTrue(r["ok"], r)
        sneaky = os.path.join(self.root, "docs", "superpowers", "tests", "..", "..", "x.png")
        r = relay.handle(d, self.root, {"id": "4", "cmd": "shot", "args": {"path": sneaky}})
        self.assertFalse(r["ok"])

    def test_an_invalid_session_error_reopens_the_session_and_retries_once(self):
        d = FakeDriver()
        d.fail = wd.WdError("gone", code="invalid session id")
        r = relay.handle(d, self.root, {"id": "1", "cmd": "list", "args": {}})
        self.assertTrue(r["ok"])
        self.assertEqual(d.opens, 1)
        self.assertEqual(len(d.calls), 2)

    def test_a_second_invalid_session_error_is_reported(self):
        d = FakeDriver()

        def always():
            raise wd.WdError("gone", code="invalid session id")

        d.controls = always
        r = relay.handle(d, self.root, {"id": "1", "cmd": "list", "args": {}})
        self.assertFalse(r["ok"])
        self.assertEqual(d.opens, 1)


class CommandSurfaceTests(unittest.TestCase):
    """C1: no arbitrary page script or app command reaches the relay."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = os.path.realpath(self.tmp.name)
        self.run = os.path.join(self.root, ".superpowers", "uitest", "run")
        os.makedirs(self.run)

    def tearDown(self):
        self.tmp.cleanup()

    def test_js_is_an_unknown_command(self):
        d = FakeDriver()
        r = relay.handle(d, self.root, {"id": "1", "cmd": "js", "args": {"script": "return 1", "args": []}})
        self.assertEqual(r, {"id": "1", "ok": False, "error": "unknown command: js"})
        self.assertEqual(d.calls, [])

    def test_invoke_is_an_unknown_command(self):
        d = FakeDriver()
        r = relay.handle(d, self.root, {"id": "1", "cmd": "invoke", "args": {"command": "delete_everything", "args": {}}})
        self.assertEqual(r, {"id": "1", "ok": False, "error": "unknown command: invoke"})
        self.assertEqual(d.calls, [])

    def test_add_project_builds_the_payload_itself(self):
        os.makedirs(os.path.join(self.run, "project"))
        d = FakeDriver()
        sneaky = {"name": "Other", "projectType": "x", "components": [{"path": "/", "adopt": True}],
                  "command": "delete_everything", "path": "/"}
        r = relay.handle(d, self.root, {"id": "1", "cmd": "add-project", "args": sneaky}, run_dir=self.run)
        self.assertTrue(r["ok"], r)
        self.assertEqual(r["value"], {"id": 7})
        self.assertEqual(d.calls, [("invoke", "create_project_group", {
            "name": "UI Test Project", "projectType": "coding",
            "components": [{"path": os.path.join(os.path.abspath(self.run), "project"), "adopt": True}],
        })])
        self.assertEqual(relay.PROJECT_NAME, "UI Test Project")

    def test_add_project_uses_the_absolute_run_folder(self):
        os.makedirs(os.path.join(self.run, "project"))
        d = FakeDriver()
        cwd = os.getcwd()
        os.chdir(self.root)
        try:
            r = relay.handle(d, self.root, {"id": "1", "cmd": "add-project", "args": {}},
                             run_dir=os.path.join(".superpowers", "uitest", "run"))
        finally:
            os.chdir(cwd)
        self.assertTrue(r["ok"], r)
        self.assertEqual(d.calls[0][2]["components"][0]["path"], os.path.join(self.run, "project"))

    def test_add_project_refuses_a_missing_folder(self):
        d = FakeDriver()
        r = relay.handle(d, self.root, {"id": "1", "cmd": "add-project", "args": {}}, run_dir=self.run)
        self.assertEqual(r["error"], "refused: %s is not a real folder" % os.path.join(self.run, "project"))
        self.assertEqual(d.calls, [])

    def test_add_project_refuses_a_symlinked_folder(self):
        outside = os.path.join(self.root, "outside")
        os.makedirs(outside)
        os.symlink(outside, os.path.join(self.run, "project"))
        d = FakeDriver()
        r = relay.handle(d, self.root, {"id": "1", "cmd": "add-project", "args": {}}, run_dir=self.run)
        self.assertEqual(r["error"], "refused: %s is not a real folder" % os.path.join(self.run, "project"))
        self.assertEqual(d.calls, [])

    def test_add_project_refuses_a_file(self):
        open(os.path.join(self.run, "project"), "w").close()
        d = FakeDriver()
        r = relay.handle(d, self.root, {"id": "1", "cmd": "add-project", "args": {}}, run_dir=self.run)
        self.assertFalse(r["ok"])
        self.assertIn("is not a real folder", r["error"])
        self.assertEqual(d.calls, [])

    def test_add_project_without_a_run_folder_is_refused(self):
        d = FakeDriver()
        r = relay.handle(d, self.root, {"id": "1", "cmd": "add-project", "args": {}})
        self.assertFalse(r["ok"])
        self.assertTrue(r["error"].startswith("refused: "), r)
        self.assertEqual(d.calls, [])

    def test_count_and_attr_are_dispatched(self):
        d = FakeDriver()
        r = relay.handle(d, self.root, {"id": "1", "cmd": "count", "args": {"selector": ".card"}})
        self.assertEqual(r["value"], 3)
        r = relay.handle(d, self.root, {"id": "2", "cmd": "attr", "args": {"selector": "a", "name": "href"}})
        self.assertTrue(r["ok"])
        self.assertIsNone(r["value"])
        self.assertEqual(d.calls, [("count", ".card"), ("attr", "a", "href")])

    def test_an_invalid_count_selector_is_answered_on_one_line(self):
        d = FakeDriver()

        def bad(selector):
            raise wd.WdError("javascript error: invalid selector: ##\n  at <anonymous>:3:5")

        d.count = bad
        r = relay.handle(d, self.root, {"id": "1", "cmd": "count", "args": {"selector": "##"}})
        self.assertEqual(r["error"], "javascript error: invalid selector: ## at <anonymous>:3:5")

    def test_attr_without_a_name_reports_the_missing_argument(self):
        r = relay.handle(FakeDriver(), self.root, {"id": "1", "cmd": "attr", "args": {"selector": "a"}})
        self.assertEqual(r["error"], "missing argument: 'name'")


class RequestFolderTests(unittest.TestCase):
    """I1: a symlinked run folder, req/ or request file never moves the relay elsewhere."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = os.path.realpath(self.tmp.name)
        self.run = os.path.join(self.root, ".superpowers", "uitest", "run")
        os.makedirs(self.run)
        self.other = os.path.join(self.root, "other")
        os.makedirs(self.other)
        self.victim = os.path.join(self.other, "x.json")
        self.victim_bytes = json.dumps({"id": "x", "cmd": "list", "args": {}}).encode()
        with open(self.victim, "wb") as f:
            f.write(self.victim_bytes)
        relay._REFUSAL_LOGGED = False

    def tearDown(self):
        self.tmp.cleanup()

    def assert_victim_untouched(self):
        self.assertEqual(os.listdir(self.other), ["x.json"])
        with open(self.victim, "rb") as f:
            self.assertEqual(f.read(), self.victim_bytes)

    def quiet(self, fn, *a):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            r = fn(*a)
        return r, out.getvalue()

    def test_a_symlinked_req_folder_is_not_touched(self):
        os.symlink(self.other, os.path.join(self.run, "req"))
        d = FakeDriver()
        n, _ = self.quiet(relay.serve_once, self.run, d, self.root)
        self.assertEqual(n, 0)
        self.assertEqual(d.calls, [])
        self.assert_victim_untouched()
        self.assertFalse(os.path.exists(os.path.join(self.run, "res")))

    def test_a_symlinked_run_folder_is_not_touched(self):
        os.makedirs(os.path.join(self.root, "real", "req"))
        real_req = os.path.join(self.root, "real", "req")
        os.rename(self.victim, os.path.join(real_req, "x.json"))
        self.other, self.victim = real_req, os.path.join(real_req, "x.json")
        link = os.path.join(self.root, "linkrun")
        os.symlink(os.path.join(self.root, "real"), link)
        d = FakeDriver()
        n, _ = self.quiet(relay.serve_once, link, d, self.root)
        self.assertEqual(n, 0)
        self.assertEqual(d.calls, [])
        self.assert_victim_untouched()
        self.assertEqual(sorted(os.listdir(os.path.join(self.root, "real"))), ["req"])

    def test_a_refusal_is_logged_once_per_process_and_a_missing_req_not_at_all(self):
        _, out = self.quiet(relay.serve_once, self.run, FakeDriver(), self.root)
        self.assertEqual(out, "")
        os.symlink(self.other, os.path.join(self.run, "req"))
        _, out1 = self.quiet(relay.serve_once, self.run, FakeDriver(), self.root)
        _, out2 = self.quiet(relay.serve_once, self.run, FakeDriver(), self.root)
        _, out3 = self.quiet(relay.recover_leftovers, self.run)
        self.assertEqual(out1.count("\n"), 1)
        self.assertIn("refused", out1)
        self.assertEqual(out2 + out3, "")

    def test_a_request_file_that_is_a_symlink_is_not_run(self):
        os.makedirs(os.path.join(self.run, "req"))
        os.symlink(self.victim, os.path.join(self.run, "req", "001.json"))
        d = FakeDriver()
        relay.serve_once(self.run, d, self.root)
        self.assertEqual(d.calls, [])
        self.assertEqual(os.listdir(os.path.join(self.run, "req")), ["001.json.bad"])
        self.assertTrue(os.path.islink(os.path.join(self.run, "req", "001.json.bad")))
        self.assert_victim_untouched()
        r = get(self.run, "001")
        self.assertFalse(r["ok"])
        self.assertTrue(r["error"].startswith("bad request file: "), r)

    def test_an_oversized_request_is_not_run(self):
        os.makedirs(os.path.join(self.run, "req"))
        big = {"id": "001", "cmd": "list", "args": {"pad": "x" * (1024 * 1024)}}
        with open(os.path.join(self.run, "req", "001.json"), "w") as f:
            json.dump(big, f)
        d = FakeDriver()
        self.assertEqual(relay.serve_once(self.run, d, self.root), 1)
        self.assertEqual(d.calls, [])
        self.assertEqual(os.listdir(os.path.join(self.run, "req")), ["001.json.bad"])
        r = get(self.run, "001")
        self.assertFalse(r["ok"])
        self.assertTrue(r["error"].startswith("bad request file: "), r)

    def test_a_request_just_under_the_limit_is_run(self):
        os.makedirs(os.path.join(self.run, "req"))
        body = json.dumps({"id": "001", "cmd": "list", "args": {}})
        body = body[:-1] + " " * (1024 * 1024 - len(body)) + "}"
        with open(os.path.join(self.run, "req", "001.json"), "w") as f:
            f.write(body)
        d = FakeDriver()
        relay.serve_once(self.run, d, self.root)
        self.assertEqual(d.calls, [("controls",)])
        self.assertTrue(get(self.run, "001")["ok"])

    def test_a_fifo_named_like_a_request_does_not_hang_the_relay(self):
        os.makedirs(os.path.join(self.run, "req"))
        os.mkfifo(os.path.join(self.run, "req", "001.json"))
        d = FakeDriver()
        relay.serve_once(self.run, d, self.root)
        self.assertEqual(d.calls, [])
        self.assertEqual(os.listdir(os.path.join(self.run, "req")), ["001.json.bad"])

    def test_recover_leftovers_with_a_symlinked_req_leaves_the_other_folder_alone(self):
        os.rename(self.victim, os.path.join(self.other, "x.json.run"))
        self.victim = os.path.join(self.other, "x.json.run")
        os.symlink(self.other, os.path.join(self.run, "req"))
        n, _ = self.quiet(relay.recover_leftovers, self.run)
        self.assertEqual(n, 0)
        self.assertEqual(os.listdir(self.other), ["x.json.run"])
        with open(self.victim, "rb") as f:
            self.assertEqual(f.read(), self.victim_bytes)
        self.assertFalse(os.path.exists(os.path.join(self.run, "res")))

    def test_recover_leftovers_with_a_symlinked_run_folder_does_nothing(self):
        link = os.path.join(self.root, "linkrun")
        os.makedirs(os.path.join(self.other, "req"))
        open(os.path.join(self.other, "req", "001.json.run"), "w").close()
        os.symlink(self.other, link)
        n, _ = self.quiet(relay.recover_leftovers, link)
        self.assertEqual(n, 0)
        self.assertEqual(os.listdir(os.path.join(self.other, "req")), ["001.json.run"])


class DemoFlavourRelayTests(unittest.TestCase):
    """Task 9: screenshots under manual/images/, and the project from the relay's command line."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = os.path.realpath(self.tmp.name)
        self.run = os.path.join(self.root, ".superpowers", "manual-demo", "run")
        os.makedirs(self.run)

    def tearDown(self):
        self.tmp.cleanup()

    def shot(self, path, run_dir=None, manual_images=True):
        return relay.handle(FakeDriver(), self.root, {"id": "1", "cmd": "shot", "args": {"path": path}},
                            run_dir=run_dir, manual_images=manual_images)

    def test_the_uitest_relay_cannot_write_manual_images(self):
        r = self.shot("manual/images/x.png", run_dir=self.run, manual_images=False)
        self.assertFalse(r["ok"])
        self.assertFalse(os.path.exists(os.path.join(self.root, "manual")))

    def test_the_demo_relay_may_write_manual_images(self):
        r = self.shot("manual/images/x.png", run_dir=self.run, manual_images=True)
        self.assertTrue(r["ok"], r)

    def test_the_relay_flag_defaults_off(self):
        self.assertFalse(relay.parse_args(["--run-dir", "r", "--port", "1", "--repo-root", "x"]).manual_images)
        self.assertTrue(relay.parse_args(["--run-dir", "r", "--port", "1", "--repo-root", "x",
                                          "--manual-images"]).manual_images)

    def test_shot_under_manual_images_is_allowed(self):
        r = self.shot("manual/images/07-runs-strip.png", run_dir=self.run)
        self.assertTrue(r["ok"], r)
        p = os.path.join(self.root, "manual", "images", "07-runs-strip.png")
        self.assertEqual(r["value"], p)
        with open(p, "rb") as f:
            self.assertEqual(f.read(), b"png")
        nested = os.path.join(self.root, "manual", "images", "sub", "a.png")
        r = self.shot(nested)
        self.assertTrue(r["ok"], r)
        self.assertTrue(os.path.isfile(nested))

    def test_shot_escaping_manual_images_is_refused(self):
        r = self.shot("manual/images/../x.png", run_dir=self.run)
        self.assertFalse(r["ok"])
        self.assertFalse(os.path.exists(os.path.join(self.root, "manual", "x.png")))
        images = os.path.join(self.root, "manual", "images")
        os.makedirs(images)
        outside = os.path.join(self.root, "outside")
        os.makedirs(outside)
        os.symlink(outside, os.path.join(images, "sub"))
        r = self.shot("manual/images/sub/x.png", run_dir=self.run)
        self.assertFalse(r["ok"])
        self.assertEqual(os.listdir(outside), [])

    def test_a_symlinked_manual_images_folder_is_refused(self):
        outside = os.path.join(self.root, "outside")
        os.makedirs(outside)
        os.makedirs(os.path.join(self.root, "manual"))
        os.symlink(outside, os.path.join(self.root, "manual", "images"))
        r = self.shot("manual/images/x.png", run_dir=self.run)
        self.assertFalse(r["ok"])
        self.assertEqual(os.listdir(outside), [])

    def test_add_project_uses_given_dir_and_name(self):
        tidepool = os.path.join(self.root, "tidepool")
        os.makedirs(tidepool)
        d = FakeDriver()
        sneaky = {"name": "Other", "components": [{"path": "/", "adopt": True}], "path": "/",
                  "project_dir": "/", "project_name": "Other"}
        r = relay.handle(d, self.root, {"id": "1", "cmd": "add-project", "args": sneaky}, run_dir=self.run,
                         project_dir=tidepool, project_name="Tidepool")
        self.assertTrue(r["ok"], r)
        self.assertEqual(d.calls, [("invoke", "create_project_group", {
            "name": "Tidepool", "projectType": "coding",
            "components": [{"path": tidepool, "adopt": True}],
        })])
        # through a request file, as the running relay gets it
        d = FakeDriver()
        put(self.run, "001.json", {"id": "001", "cmd": "add-project", "args": sneaky})
        relay.serve_once(self.run, d, self.root, project_dir=tidepool, project_name="Tidepool")
        self.assertTrue(get(self.run, "001")["ok"])
        self.assertEqual(d.calls[0][2]["components"][0]["path"], tidepool)
        self.assertEqual(d.calls[0][2]["name"], "Tidepool")

    def test_a_given_project_dir_that_is_a_link_is_refused(self):
        real = os.path.join(self.root, "real")
        os.makedirs(real)
        link = os.path.join(self.root, "tidepool")
        os.symlink(real, link)
        d = FakeDriver()
        r = relay.handle(d, self.root, {"id": "1", "cmd": "add-project", "args": {}}, run_dir=self.run,
                         project_dir=link, project_name="Tidepool")
        self.assertEqual(r["error"], "refused: %s is not a real folder" % link)
        self.assertEqual(d.calls, [])

    def test_add_project_defaults_unchanged(self):
        os.makedirs(os.path.join(self.run, "project"))
        d = FakeDriver()
        r = relay.handle(d, self.root, {"id": "1", "cmd": "add-project", "args": {}}, run_dir=self.run)
        self.assertTrue(r["ok"], r)
        self.assertEqual(d.calls, [("invoke", "create_project_group", {
            "name": "UI Test Project", "projectType": "coding",
            "components": [{"path": os.path.join(self.run, "project"), "adopt": True}],
        })])
        a = relay.parse_args(["--run-dir", self.run, "--port", "4455", "--repo-root", self.root])
        self.assertEqual((a.project_dir, a.project_name), (None, None))
        a = relay.parse_args(["--run-dir", self.run, "--port", "4455", "--repo-root", self.root,
                              "--project-dir", "/Users/Shared/tidepool", "--project-name", "Tidepool"])
        self.assertEqual((a.project_dir, a.project_name), ("/Users/Shared/tidepool", "Tidepool"))


if __name__ == "__main__":
    unittest.main()
