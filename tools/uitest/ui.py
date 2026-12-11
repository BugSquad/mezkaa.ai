"""The helper a driving agent calls: `python3 tools/uitest/ui.py <command>`.

Job: write one request file under `<run-dir>/req/`, wait for the relay's answer
file under `<run-dir>/res/`, print the value. Exit 0 ok, 1 the command failed
(error printed) or the command line was wrong (usage printed), 2 only when the
relay gave no answer. Runs INSIDE the sandbox: it only
touches files, never a socket. Standard library only.
"""
import argparse
import json
import os
import sys
import time

_COUNTER = [0]
REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
DEFAULT_RUN_DIR = os.path.join(REPO_ROOT, ".superpowers", "uitest", "run")


def new_request_id() -> str:
    _COUNTER[0] += 1
    return "%020d-%d-%04d" % (time.time_ns(), os.getpid(), _COUNTER[0])


class _Parser(argparse.ArgumentParser):
    """Usage errors exit 1: exit 2 is kept for "the relay did not answer".
    Subparsers inherit this class, so their errors exit 1 too."""

    def error(self, message):
        self.print_usage(sys.stderr)
        self.exit(1, "%s: error: %s\n" % (self.prog, message))


def build_parser() -> argparse.ArgumentParser:
    p = _Parser(prog="ui.py", description="Drive the Mezkaa UI test copy through the relay.")
    p.add_argument("--run-dir", default=DEFAULT_RUN_DIR)
    p.add_argument("--timeout", type=float, default=60.0, dest="timeout",
                   help="seconds to wait for the relay's answer (default 60)")
    sub = p.add_subparsers(dest="cmd", required=True, metavar="<command>")
    sub.add_parser("list", help="visible controls with their text")
    s = sub.add_parser("tap", help="click the control with this text")
    s.add_argument("text")
    s.add_argument("--index", type=int)
    s.add_argument("--contains", action="store_true")
    s = sub.add_parser("tap-css", help="click by CSS selector")
    s.add_argument("selector")
    s = sub.add_parser("type", help="type into a field")
    s.add_argument("selector")
    s.add_argument("text")
    s.add_argument("--clear", action="store_true")
    s = sub.add_parser("scroll-to", help="scroll the first element containing this text into view")
    s.add_argument("text")
    s = sub.add_parser("text", help="print an element's text")
    s.add_argument("selector")
    for name in ("wait-for", "wait-gone"):
        s = sub.add_parser(name, help="wait for a text to be on the page" if name == "wait-for" else "wait for a text to leave the page")
        s.add_argument("text")
        s.add_argument("--timeout", type=float, default=15.0, dest="wait_timeout",
                       help="seconds to wait inside the app (default 15)")
    s = sub.add_parser("shot", help="save a screenshot")
    s.add_argument("path")
    s = sub.add_parser("count", help="print how many elements match a CSS selector")
    s.add_argument("selector")
    s = sub.add_parser("attr", help="print an attribute of the first match, (none) when absent")
    s.add_argument("selector")
    s.add_argument("name")
    sub.add_parser("add-project", help="create the test project from <run-dir>/project")
    sub.add_parser("reload", help="reload the page")
    sub.add_parser("close-window", help="close the window")
    return p


def build_args(a) -> dict:
    c = a.cmd
    if c == "tap":
        args = {"text": a.text}
        if a.index is not None:
            args["index"] = a.index
        if a.contains:
            args["contains"] = True
        return args
    if c == "tap-css":
        return {"selector": a.selector}
    if c == "type":
        args = {"selector": a.selector, "text": a.text}
        if a.clear:
            args["clear"] = True
        return args
    if c == "text":
        return {"selector": a.selector}
    if c == "scroll-to":
        return {"text": a.text}
    if c in ("wait-for", "wait-gone"):
        return {"text": a.text, "timeout": a.wait_timeout}
    if c == "shot":
        return {"path": a.path}
    if c == "count":
        return {"selector": a.selector}
    if c == "attr":
        return {"selector": a.selector, "name": a.name}
    return {}


def _write_atomic(path, obj):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    tmp = path + ".tmp"
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(obj, f, ensure_ascii=False)
    os.rename(tmp, path)


def _show(value) -> str:
    if value is None:
        return "ok"
    if isinstance(value, str):
        return value
    return json.dumps(value, ensure_ascii=False)


def main(argv=None) -> int:
    parser = build_parser()
    a = parser.parse_args(argv)
    args = build_args(a)
    rid = new_request_id()
    _write_atomic(os.path.join(a.run_dir, "req", rid + ".json"), {"id": rid, "cmd": a.cmd, "args": args})
    wait = a.timeout + (args.get("timeout", 0) if a.cmd in ("wait-for", "wait-gone") else 0)
    res_path = os.path.join(a.run_dir, "res", rid + ".json")
    end = time.monotonic() + wait
    while True:
        if os.path.exists(res_path):
            try:
                with open(res_path, encoding="utf-8") as f:
                    answer = json.load(f)
                break
            except ValueError:
                pass
        if time.monotonic() >= end:
            try:
                os.remove(os.path.join(a.run_dir, "req", rid + ".json"))
            except OSError:
                pass
            print("no answer from the relay after %gs (is the test app running? ask the controller to check `env.py state`)" % wait, file=sys.stderr)
            return 2
        time.sleep(0.05)
    try:
        os.remove(res_path)
    except OSError:
        pass
    if answer.get("ok"):
        value = answer.get("value")
        if a.cmd == "shot" and isinstance(value, str):
            print("saved %s" % value)
        elif a.cmd == "attr" and value is None:
            print("(none)")
        else:
            print(_show(value))
        return 0
    print(answer.get("error", "failed"))
    return 1


if __name__ == "__main__":
    sys.exit(main())
