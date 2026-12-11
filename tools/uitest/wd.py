"""WebDriver calls and the driving actions of the Mezkaa UI test copy.

Job: speak W3C WebDriver to the server embedded in the test app (find a control
by its text, click, type, wait, read, count, screenshot, and internally call
the one app command `add-project` needs).
Runs: in `relay.py`, OUTSIDE the sandbox (it opens a local port). It is never
imported by `ui.py`. Standard library only; the transport is injected so tests
need no socket.
"""
import base64
import json
import time
import urllib.error
import urllib.request
import uuid
from typing import Any, Callable, Optional

Transport = Callable[[str, str, Optional[dict]], Any]
ELEMENT_KEY = "element-6066-11e4-a52e-4f735466cecf"
HIT_ATTR = "data-uitest-hit"
INVALID_SESSION = "invalid session id"


class WdError(Exception):
    def __init__(self, message, code=""):
        super().__init__(message)
        self.code = code


def http_transport(port: int, opener=urllib.request.urlopen, timeout: float = 120) -> Transport:
    base = "http://127.0.0.1:%d" % port

    def call(method, path, body=None):
        data = None if body is None else json.dumps(body).encode("utf-8")
        req = urllib.request.Request(base + path, data=data, method=method)
        if data is not None:
            req.add_header("Content-Type", "application/json")
        try:
            with opener(req, timeout=timeout) as resp:
                raw = resp.read()
        except urllib.error.HTTPError as e:
            code, message = "", "HTTP %s" % e.code
            try:
                v = json.loads(e.read().decode("utf-8")).get("value", {})
                code = v.get("error", "")
                message = v.get("message") or code or message
            except Exception:
                pass
            raise WdError(message, code)
        except (urllib.error.URLError, OSError) as e:
            raise WdError("cannot reach the app's driver: %s" % e)
        if not raw:
            return None
        try:
            return json.loads(raw.decode("utf-8")).get("value")
        except ValueError:
            raise WdError("driver answered with something that is not JSON")

    return call


# Shared by the list and mark scripts: the visible controls, in document order.
_CONTROLS_JS = """
var sel = 'button, a, [role=button], [role=tab], input, textarea, select, summary, label';
var clean = function (s) { return (s || '').replace(/\\s+/g, ' ').trim(); };
var visible = function (e) {
  var r = e.getBoundingClientRect();
  if (!(r.width > 0 && r.height > 0)) return false;
  var cs = window.getComputedStyle(e);
  return cs.display !== 'none' && cs.visibility !== 'hidden';
};
var seen = function (e) {
  return clean(e.innerText) || clean(e.value) || clean(e.getAttribute('placeholder'));
};
var label = function (e) {
  return clean(e.getAttribute('aria-label')) || clean(e.getAttribute('title'));
};
var all = [];
Array.prototype.forEach.call(document.querySelectorAll(sel), function (e) {
  if (visible(e)) all.push(e);
});
"""

LIST_JS = "/* uitest-list */\n" + _CONTROLS_JS + """
return all.map(function (e, i) {
  return {index: i, tag: e.tagName.toLowerCase(), text: seen(e), label: label(e), disabled: !!e.disabled};
});
"""

# arguments[0] is the control's index in the list above, arguments[1] and [2]
# the text and label it had when listed; returns false (and marks nothing) when
# the page changed. The control is scrolled into view before it is returned.
MARK_JS = "/* uitest-mark */\n" + _CONTROLS_JS + """
Array.prototype.forEach.call(document.querySelectorAll('[%s]'), function (e) {
  e.removeAttribute('%s');
});
var t = all[arguments[0]];
if (!t) return false;
if (seen(t) !== arguments[1] || label(t) !== arguments[2]) return false;
t.scrollIntoView({block: 'center', inline: 'center'});
t.setAttribute('%s', '1');
return true;
""" % (HIT_ATTR, HIT_ATTR, HIT_ATTR)

# arguments[0] is the text; the first deepest element whose text contains it.
SCROLL_JS = """/* uitest-scroll */
var want = arguments[0];
var txt = function (e) { return e.innerText || e.textContent || ''; };
var hit = null;
var els = document.body.querySelectorAll('*');
for (var i = 0; i < els.length && !hit; i++) {
  var e = els[i];
  if (/^(script|style|noscript)$/i.test(e.tagName) || txt(e).indexOf(want) === -1) continue;
  var deeper = false;
  for (var j = 0; j < e.children.length; j++) {
    if (txt(e.children[j]).indexOf(want) !== -1) { deeper = true; break; }
  }
  if (!deeper) hit = e;
}
if (!hit) return null;
hit.scrollIntoView({block: 'center', inline: 'center'});
return {tag: hit.tagName.toLowerCase(), text: txt(hit).replace(/\\s+/g, ' ').trim().slice(0, 200)};
"""

TEXT_JS = "var e = document.querySelector(arguments[0]); if (!e) throw new Error('no element: ' + arguments[0]); return (e.innerText !== undefined ? e.innerText : e.textContent);"

HAS_TEXT_JS = "return document.body.innerText.indexOf(arguments[0]) !== -1;"

# Read-only: the selector (and the attribute name) are script arguments, never script text.
COUNT_JS = """/* uitest-count */
var n;
try { n = document.querySelectorAll(arguments[0]).length; }
catch (e) { throw new Error('invalid selector: ' + arguments[0]); }
return n;
"""

ATTR_JS = """/* uitest-attr */
var e;
try { e = document.querySelector(arguments[0]); }
catch (x) { throw new Error('invalid selector: ' + arguments[0]); }
if (!e) throw new Error('no element: ' + arguments[0]);
var v = e.getAttribute(arguments[1]);
return v === null ? null : String(v);
"""

INVOKE_START_JS = """
var token = arguments[0];
window.__uitestCalls = window.__uitestCalls || {};
window.__uitestCalls[token] = null;
try {
  window.__TAURI_INTERNALS__.invoke(arguments[1], arguments[2]).then(
    function (v) { window.__uitestCalls[token] = {ok: true, value: v === undefined ? null : v}; },
    function (e) { window.__uitestCalls[token] = {ok: false, error: (e && e.message) || (typeof e === 'string' ? e : JSON.stringify(e))}; }
  );
} catch (e) {
  window.__uitestCalls[token] = {ok: false, error: String(e && e.message || e)};
}
return null;
"""

INVOKE_POLL_JS = """
var c = window.__uitestCalls && window.__uitestCalls[arguments[0]];
if (c) { delete window.__uitestCalls[arguments[0]]; }
return c || null;
"""


class Driver:
    def __init__(self, transport: Transport, pace: float = 1.2, sleep=time.sleep, now=time.monotonic):
        self._t = transport
        self.pace = pace
        self._sleep = sleep
        self._now = now
        self.session: Optional[str] = None

    def _sid(self) -> str:
        if not self.session:
            raise WdError("no session is open", INVALID_SESSION)
        return self.session

    def _call(self, method, suffix, body=None):
        return self._t(method, "/session/%s%s" % (self._sid(), suffix), body)

    def open(self) -> str:
        v = self._t("POST", "/session", {"capabilities": {"alwaysMatch": {}}})
        self.session = v["sessionId"]
        return self.session

    def close(self) -> None:
        sid, self.session = self._sid(), None
        self._t("DELETE", "/session/%s" % sid, None)

    def js(self, script: str, args: list = ()) -> Any:
        """Internal: runs one of this module's fixed scripts. The relay offers
        no command that passes a script through."""
        return self._call("POST", "/execute/sync", {"script": script, "args": list(args)})

    def controls(self) -> list:
        return self.js(LIST_JS) or []

    def _find(self, selector: str) -> str:
        v = self._call("POST", "/element", {"using": "css selector", "value": selector})
        el = v.get(ELEMENT_KEY) if isinstance(v, dict) else None
        if not el:
            raise WdError("element not found: %s" % selector)
        return el

    def tap(self, text: str, index: Optional[int] = None, contains: bool = False) -> dict:
        all_ = self.controls()
        if contains:
            hits = [c for c in all_ if text in c["text"] or text in c.get("label", "")]
        else:
            hits = [c for c in all_ if c["text"] == text or c.get("label", "") == text]
        if not hits:
            raise WdError("not found: no visible control with %s %r" % ("text containing" if contains else "text", text))
        if index is None:
            if len(hits) > 1:
                lines = "; ".join("%d: <%s> text=%r label=%r" % (c["index"], c["tag"], c["text"], c.get("label", "")) for c in hits)
                raise WdError("%d controls match %r, pass --index with one of: %s" % (len(hits), text, lines))
            chosen = hits[0]
        else:
            chosen = next((c for c in hits if c["index"] == index), None)
            if chosen is None:
                raise WdError("not found: no match for %r has index %d (matches: %s)" % (text, index, [c["index"] for c in hits]))
        if self.js(MARK_JS, [chosen["index"], chosen["text"], chosen.get("label", "")]) is not True:
            raise WdError("the page changed since the list was read: %r is no longer at index %d; nothing was clicked, list again" % (text, chosen["index"]))
        el = self._find("[%s]" % HIT_ATTR)
        self._call("POST", "/element/%s/click" % el, {})
        self._sleep(self.pace)
        return chosen

    def scroll_to(self, text: str) -> dict:
        v = self.js(SCROLL_JS, [text])
        if not v:
            raise WdError("not found: no element contains the text %r" % text)
        return v

    def tap_css(self, selector: str) -> None:
        el = self._find(selector)
        self._call("POST", "/element/%s/click" % el, {})
        self._sleep(self.pace)

    def type(self, selector: str, text: str, clear: bool = False) -> None:
        el = self._find(selector)
        if clear:
            self._call("POST", "/element/%s/clear" % el, {})
        self._call("POST", "/element/%s/value" % el, {"text": text})

    def text(self, selector: str) -> str:
        v = self.js(TEXT_JS, [selector])
        return "" if v is None else str(v)

    def count(self, selector: str) -> int:
        """How many elements match the CSS selector."""
        return int(self.js(COUNT_JS, [selector]) or 0)

    def attr(self, selector: str, name: str) -> Optional[str]:
        """The named attribute of the first match; None when it is absent."""
        v = self.js(ATTR_JS, [selector, name])
        return None if v is None else str(v)

    def _wait(self, text, timeout, want_present):
        end = self._now() + timeout
        while True:
            if bool(self.js(HAS_TEXT_JS, [text])) == want_present:
                return
            if self._now() >= end:
                raise WdError("timed out after %gs waiting for the text %r to be %s" % (timeout, text, "on the page" if want_present else "gone"))
            self._sleep(0.25)

    def wait_for(self, text: str, timeout: float = 15) -> None:
        self._wait(text, timeout, True)

    def wait_gone(self, text: str, timeout: float = 15) -> None:
        self._wait(text, timeout, False)

    def shot_bytes(self) -> bytes:
        return base64.b64decode(self._call("GET", "/screenshot"))

    def invoke(self, command: str, args: dict, timeout: float = 30) -> Any:
        """Internal: calls one app command (the relay's `add-project` builds
        its own payload). The relay offers no command that names one."""
        token = uuid.uuid4().hex
        self.js(INVOKE_START_JS, [token, command, args])
        end = self._now() + timeout
        while True:
            r = self.js(INVOKE_POLL_JS, [token])
            if r:
                if r.get("ok"):
                    return r.get("value")
                raise WdError(str(r.get("error", "the app command failed")))
            if self._now() >= end:
                raise WdError("timed out after %gs waiting for the app command %s" % (timeout, command))
            self._sleep(0.1)

    def reload(self) -> None:
        self._call("POST", "/refresh", {})

    def close_window(self) -> None:
        self._call("DELETE", "/window")
