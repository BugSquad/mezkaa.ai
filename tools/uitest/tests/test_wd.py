import base64
import json
import os
import sys
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))

import wd  # noqa: E402

EL = "element-6066-11e4-a52e-4f735466cecf"


class Clock:
    def __init__(self):
        self.t = 0.0
        self.slept = []

    def now(self):
        return self.t

    def sleep(self, s):
        self.slept.append(s)
        self.t += s if s else 0.01


class Fake:
    """Fake transport: records calls; `controls_value` answers the list script."""

    def __init__(self, controls_value=None):
        self.calls = []
        self.controls_value = controls_value or []
        self.js_results = []  # queue for non-list, non-mark scripts
        self.stale = False
        self.scroll_value = {"tag": "div", "text": "Done column"}

    def __call__(self, method, path, body):
        self.calls.append((method, path, body))
        if path == "/session" and method == "POST":
            return {"sessionId": "S1", "capabilities": {}}
        if path.endswith("/execute/sync"):
            script = body["script"]
            if "uitest-list" in script:
                return self.controls_value
            if "uitest-scroll" in script:
                return self.scroll_value
            if "uitest-mark" in script:
                return not self.stale
            if self.js_results:
                r = self.js_results.pop(0)
                if isinstance(r, Exception):
                    raise r
                return r
            return None
        if path.endswith("/element") and method == "POST":
            return {EL: "E9"}
        if path.endswith("/screenshot"):
            return base64.b64encode(b"\x89PNGdata").decode()
        return None


def ctl(i, text, tag="button", disabled=False, label=""):
    return {"index": i, "tag": tag, "text": text, "label": label, "disabled": disabled}


def driver(fake, clock=None):
    clock = clock or Clock()
    d = wd.Driver(fake, pace=1.2, sleep=clock.sleep, now=clock.now)
    d.open()
    return d, clock


class WdTests(unittest.TestCase):
    def test_open_sends_the_capabilities_and_keeps_the_session_id(self):
        f = Fake()
        d = wd.Driver(f, sleep=lambda s: None)
        self.assertEqual(d.open(), "S1")
        self.assertEqual(f.calls[0], ("POST", "/session", {"capabilities": {"alwaysMatch": {}}}))
        d.reload()
        self.assertEqual(f.calls[1][1], "/session/S1/refresh")

    def test_tap_marks_then_finds_then_clicks_and_pauses(self):
        f = Fake([ctl(0, "Chat"), ctl(1, "Board")])
        d, clock = driver(f)
        got = d.tap("Board")
        self.assertEqual(got["text"], "Board")
        paths = [(m, p) for m, p, _ in f.calls[1:]]
        self.assertEqual(paths[0][1], "/session/S1/execute/sync")
        self.assertEqual(paths[1][1], "/session/S1/execute/sync")
        self.assertIn("uitest-mark", f.calls[2][2]["script"])
        self.assertEqual(f.calls[2][2]["args"], [1, "Board", ""])
        self.assertEqual(
            f.calls[3],
            ("POST", "/session/S1/element", {"using": "css selector", "value": "[data-uitest-hit]"}),
        )
        self.assertEqual(f.calls[4], ("POST", "/session/S1/element/E9/click", {}))
        self.assertEqual(clock.slept, [1.2])

    def test_tap_with_two_exact_matches_fails_and_lists_indexes(self):
        f = Fake([ctl(0, "Open"), ctl(3, "Open"), ctl(4, "Open it")])
        d, clock = driver(f)
        with self.assertRaises(wd.WdError) as cm:
            d.tap("Open")
        msg = str(cm.exception)
        self.assertIn("2 controls", msg)
        self.assertIn("0:", msg)
        self.assertIn("3:", msg)
        self.assertNotIn("Open it", msg)
        self.assertEqual(clock.slept, [])
        self.assertFalse(any(p.endswith("/click") for _, p, _ in f.calls))

    def test_tap_with_an_index_clicks_that_match(self):
        f = Fake([ctl(0, "Open"), ctl(3, "Open")])
        d, _ = driver(f)
        got = d.tap("Open", index=3)
        self.assertEqual(got["index"], 3)
        self.assertEqual(f.calls[2][2]["args"], [3, "Open", ""])
        with self.assertRaises(wd.WdError):
            d.tap("Open", index=1)

    def test_a_stale_index_raises_and_clicks_nothing(self):
        f = Fake([ctl(0, "Chat"), ctl(1, "Board")])
        f.stale = True
        d, clock = driver(f)
        with self.assertRaises(wd.WdError) as cm:
            d.tap("Board")
        self.assertIn("page changed", str(cm.exception))
        self.assertFalse(any(p.endswith("/click") or p.endswith("/element") for _, p, _ in f.calls))
        self.assertEqual(clock.slept, [])
        for _, _, b in f.calls:
            if b and "script" in b:
                self.assertNotIn("Board", b["script"])

    def test_list_returns_text_and_label(self):
        f = Fake([ctl(0, "▶ Run", label="Play: start all ready tickets")])
        d, _ = driver(f)
        self.assertEqual(d.controls()[0]["label"], "Play: start all ready tickets")
        self.assertEqual(d.controls()[0]["text"], "▶ Run")
        self.assertIn("aria-label", wd.LIST_JS)
        self.assertIn("title", wd.LIST_JS)

    def test_tap_matches_by_visible_text_when_a_title_is_present(self):
        f = Fake([ctl(0, "▶ Run", label="Play: start all ready tickets")])
        d, _ = driver(f)
        self.assertEqual(d.tap("▶ Run")["index"], 0)
        self.assertEqual(f.calls[2][2]["args"], [0, "▶ Run", "Play: start all ready tickets"])

    def test_tap_matches_by_label(self):
        f = Fake([ctl(0, "▶ Run", label="Play: start all ready tickets")])
        d, _ = driver(f)
        self.assertEqual(d.tap("Play: start all ready tickets")["index"], 0)
        self.assertEqual(d.tap("start all", contains=True)["index"], 0)

    def test_a_control_matching_on_text_and_label_counts_once(self):
        f = Fake([ctl(0, "Send", label="Send")])
        d, _ = driver(f)
        self.assertEqual(d.tap("Send")["index"], 0)

    def test_controls_with_one_label_and_different_texts_are_told_apart_by_text(self):
        f = Fake([ctl(0, "What's the status?", label="Send this question"),
                  ctl(1, "What needs me?", label="Send this question"),
                  ctl(2, "What did the last run finish?", label="Send this question")])
        d, _ = driver(f)
        self.assertEqual(d.tap("What needs me?")["index"], 1)
        with self.assertRaises(wd.WdError):
            d.tap("Send this question")

    def test_the_ambiguity_error_shows_both_strings(self):
        f = Fake([ctl(0, "A", label="Send this question"), ctl(1, "B", label="Send this question")])
        d, _ = driver(f)
        with self.assertRaises(wd.WdError) as cm:
            d.tap("Send this question")
        msg = str(cm.exception)
        for s in ("0:", "1:", "text='A'", "text='B'", "label='Send this question'"):
            self.assertIn(s, msg)

    def test_tap_scrolls_the_target_into_view_before_the_click(self):
        f = Fake([ctl(0, "Far right")])
        d, _ = driver(f)
        d.tap("Far right")
        scripts = [i for i, (_, p, b) in enumerate(f.calls) if b and "scrollIntoView" in b.get("script", "")]
        click = [i for i, (_, p, _) in enumerate(f.calls) if p.endswith("/click")][0]
        self.assertTrue(scripts and scripts[0] < click)

    def test_scroll_to_sends_the_text_as_an_argument(self):
        f = Fake()
        d, _ = driver(f)
        s = 'Done "x"\nمرحبا'
        self.assertEqual(d.scroll_to(s)["tag"], "div")
        body = f.calls[-1][2]
        self.assertEqual(body["args"], [s])
        self.assertIn("scrollIntoView", body["script"])
        self.assertNotIn(s, body["script"])

    def test_scroll_to_errors_on_no_match(self):
        f = Fake()
        f.scroll_value = None
        d, _ = driver(f)
        with self.assertRaises(wd.WdError) as cm:
            d.scroll_to("Nope")
        self.assertIn("not found", str(cm.exception))

    def test_tap_contains_matches_substrings(self):
        f = Fake([ctl(0, "Open it"), ctl(1, "Close")])
        d, _ = driver(f)
        self.assertEqual(d.tap("pen", contains=True)["index"], 0)
        with self.assertRaises(wd.WdError):
            d.tap("pen")

    def test_tap_with_no_match_fails_with_not_found(self):
        f = Fake([ctl(0, "Chat")])
        d, _ = driver(f)
        with self.assertRaises(wd.WdError) as cm:
            d.tap("Nope")
        self.assertIn("not found", str(cm.exception).lower())

    def test_type_with_clear_clears_first(self):
        f = Fake()
        d, _ = driver(f)
        d.type("textarea", "hello", clear=True)
        tail = [(m, p, b) for m, p, b in f.calls if "/element/E9/" in p]
        self.assertEqual(tail[0][1], "/session/S1/element/E9/clear")
        self.assertEqual(tail[1], ("POST", "/session/S1/element/E9/value", {"text": "hello"}))
        self.assertEqual(f.calls[1][2], {"using": "css selector", "value": "textarea"})

    def test_type_without_clear_does_not_clear(self):
        f = Fake()
        d, _ = driver(f)
        d.type("textarea", "x")
        self.assertFalse(any(p.endswith("/clear") for _, p, _ in f.calls))

    def test_text_with_quotes_newline_and_arabic_reaches_the_driver_unchanged(self):
        s = 'He said "hi"\nمرحبا 🙂'
        f = Fake()
        d, _ = driver(f)
        d.type("textarea", s)
        f.js_results = [True]
        d.wait_for(s, timeout=1)
        value_body = [b for m, p, b in f.calls if p.endswith("/value")][0]
        self.assertEqual(value_body["text"], s)
        wait_call = [b for m, p, b in f.calls if p.endswith("/execute/sync")][-1]
        self.assertIn(s, wait_call["args"])
        for _, _, b in f.calls:
            if b and "script" in b:
                self.assertNotIn(s, b["script"])

    def test_text_returns_the_element_text(self):
        f = Fake()
        f.js_results = ["hello"]
        d, _ = driver(f)
        self.assertEqual(d.text("h1"), "hello")
        self.assertEqual(f.calls[-1][2]["args"], ["h1"])

    def test_wait_for_times_out_with_the_text_in_the_error(self):
        f = Fake()
        f.js_results = [False] * 1000
        d, clock = driver(f)
        with self.assertRaises(wd.WdError) as cm:
            d.wait_for("Ready now", timeout=1)
        self.assertIn("Ready now", str(cm.exception))
        self.assertGreaterEqual(clock.t, 1)

    def test_wait_for_returns_when_present_and_wait_gone_when_absent(self):
        f = Fake()
        f.js_results = [False, True]
        d, _ = driver(f)
        d.wait_for("x", timeout=5)
        f.js_results = [True, False]
        d.wait_gone("x", timeout=5)

    def test_invoke_returns_the_value_when_the_slot_fills(self):
        f = Fake()
        f.js_results = [None, None, {"ok": True, "value": {"a": 1}}]
        d, _ = driver(f)
        self.assertEqual(d.invoke("cmd", {"k": "v"}), {"a": 1})
        start = f.calls[1][2]
        self.assertIn("__TAURI_INTERNALS__", start["script"])
        self.assertIn("__uitestCalls", start["script"])
        self.assertEqual(start["args"][1:], ["cmd", {"k": "v"}])

    def test_invoke_raises_the_apps_error_message(self):
        f = Fake()
        f.js_results = [None, {"ok": False, "error": "no such project"}]
        d, _ = driver(f)
        with self.assertRaises(wd.WdError) as cm:
            d.invoke("cmd", {})
        self.assertIn("no such project", str(cm.exception))

    def test_invoke_times_out(self):
        f = Fake()
        f.js_results = [None] + [None] * 1000
        d, _ = driver(f)
        with self.assertRaises(wd.WdError):
            d.invoke("cmd", {}, timeout=1)

    def test_shot_bytes_returns_the_decoded_png(self):
        f = Fake()
        d, _ = driver(f)
        self.assertEqual(d.shot_bytes(), b"\x89PNGdata")
        self.assertEqual(f.calls[-1][:2], ("GET", "/session/S1/screenshot"))

    def test_the_file_writing_shot_is_gone(self):
        self.assertFalse(hasattr(wd.Driver, "shot"))

    def test_js_and_invoke_say_they_are_internal(self):
        self.assertIn("internal", wd.Driver.js.__doc__.lower())
        self.assertIn("internal", wd.Driver.invoke.__doc__.lower())

    def test_count_returns_the_number_with_the_selector_as_an_argument(self):
        sel = 'div[data-x="a\'b"] > .card'
        f = Fake()
        f.js_results = [3]
        d, _ = driver(f)
        self.assertEqual(d.count(sel), 3)
        body = f.calls[-1][2]
        self.assertEqual(body["args"], [sel])
        self.assertNotIn(sel, body["script"])
        self.assertIn("querySelectorAll(arguments[0])", body["script"])
        self.assertIs(body["script"], wd.COUNT_JS)

    def test_count_with_an_invalid_selector_raises(self):
        f = Fake()
        f.js_results = [wd.WdError("javascript error: invalid selector: ##")]
        d, _ = driver(f)
        with self.assertRaises(wd.WdError) as cm:
            d.count("##")
        self.assertIn("invalid selector", str(cm.exception))
        self.assertIn("invalid selector: ", wd.COUNT_JS)

    def test_attr_returns_the_value_as_a_string_and_none_when_absent(self):
        f = Fake()
        f.js_results = ["/x", None]
        d, _ = driver(f)
        self.assertEqual(d.attr("a.go", "href"), "/x")
        body = f.calls[-1][2]
        self.assertEqual(body["args"], ["a.go", "href"])
        self.assertIs(body["script"], wd.ATTR_JS)
        self.assertNotIn("a.go", body["script"])
        self.assertNotIn("href", body["script"])
        self.assertIsNone(d.attr("a.go", "data-missing"))

    def test_attr_with_no_match_gives_the_same_error_as_text(self):
        self.assertIn("throw new Error('no element: ' + arguments[0])", wd.ATTR_JS)
        self.assertIn("throw new Error('no element: ' + arguments[0])", wd.TEXT_JS)
        f = Fake()
        f.js_results = [wd.WdError("javascript error: no element: .nope")]
        d, _ = driver(f)
        with self.assertRaises(wd.WdError) as cm:
            d.attr(".nope", "href")
        self.assertIn("no element: .nope", str(cm.exception))

    def test_close_window_and_close(self):
        f = Fake()
        d, _ = driver(f)
        d.close_window()
        self.assertEqual(f.calls[-1][:2], ("DELETE", "/session/S1/window"))
        d.close()
        self.assertEqual(f.calls[-1][:2], ("DELETE", "/session/S1"))

    def test_calls_without_a_session_raise_invalid_session(self):
        d = wd.Driver(Fake(), sleep=lambda s: None)
        with self.assertRaises(wd.WdError) as cm:
            d.reload()
        self.assertEqual(cm.exception.code, "invalid session id")


class HttpTests(unittest.TestCase):
    def test_http_error_body_becomes_wderror(self):
        import io
        import urllib.error

        def opener(req, timeout=None):
            raise urllib.error.HTTPError(
                req.full_url, 404, "nf", {},
                io.BytesIO(json.dumps({"value": {"error": "invalid session id", "message": "gone"}}).encode()),
            )

        t = wd.http_transport(4455, opener=opener)
        with self.assertRaises(wd.WdError) as cm:
            t("GET", "/x", None)
        self.assertEqual(str(cm.exception), "gone")
        self.assertEqual(cm.exception.code, "invalid session id")

    def test_request_is_built_and_value_unwrapped(self):
        seen = {}

        class Resp:
            def read(self):
                return b'{"value": {"a": 1}}'

            def __enter__(self):
                return self

            def __exit__(self, *a):
                return False

        def opener(req, timeout=None):
            seen["url"] = req.full_url
            seen["method"] = req.get_method()
            seen["data"] = req.data
            return Resp()

        t = wd.http_transport(4455, opener=opener)
        self.assertEqual(t("POST", "/session", {"x": 1}), {"a": 1})
        self.assertEqual(seen["url"], "http://127.0.0.1:4455/session")
        self.assertEqual(seen["method"], "POST")
        self.assertEqual(json.loads(seen["data"]), {"x": 1})


if __name__ == "__main__":
    unittest.main()
