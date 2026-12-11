import json
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import check_docs  # noqa: E402

# Forbidden words are built from parts so this file passes the repo's pre-commit hook.
DOGFOOD_A = "Mes" + "aha"
DOGFOOD_B = "mor" + "shed"
OLD_KEY = "ME" + "SA"

GOOD_SHOTS = {"window": {"width": 1280, "height": 832}, "shots": []}


def shot(name="01-a.png", page="01-install.md", steps=None):
    return {"name": name, "page": page, "steps": steps if steps is not None else [["tap", "Chat"]],
            "live": False, "hand": False, "note": ""}


class Repo:
    made = []

    def __init__(self, files=None, shots=GOOD_SHOTS, images=()):
        self.tmp = tempfile.TemporaryDirectory()
        self.cleanup = self.tmp.cleanup
        Repo.made.append(self)
        self.root = self.tmp.name
        files = {"README.md": "# Mezkaa\n", "manual/01-install.md": "# Install\n", **(files or {})}
        for rel, text in files.items():
            self.write(rel, text)
        os.makedirs(os.path.join(self.root, "manual/images"), exist_ok=True)
        for img in images:
            self.write("manual/images/" + img, "png")
        if shots is not None:
            self.write("tools/screenshots/shots.json", json.dumps(shots))

    def write(self, rel, text):
        path = os.path.join(self.root, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8") as f:
            f.write(text)

    def check(self, allow=False):
        return check_docs.check(self.root, allow)


class CheckDocsTests(unittest.TestCase):
    def setUp(self):
        pass

    def tearDown(self):
        for r in Repo.made:
            r.cleanup()
        Repo.made.clear()

    def test_clean_tree_has_no_problems(self):
        r = Repo({"README.md": "# Mezkaa\n[manual](manual/01-install.md) [web](https://example.com/x)\n"})
        self.assertEqual(r.check(), [])

    def test_broken_relative_link_is_reported(self):
        r = Repo({"README.md": "[x](manual/nope.md)\n"})
        problems = r.check()
        self.assertEqual(len(problems), 1)
        self.assertIn("README.md", problems[0])
        self.assertIn("manual/nope.md", problems[0])

    def test_anchor_links_are_checked_against_headings(self):
        r = Repo({"manual/02-concepts.md": "# Concepts\n## The Judge!\n",
                  "README.md": "[ok](manual/02-concepts.md#the-judge) [bad](manual/02-concepts.md#the-judges)\n"})
        problems = r.check()
        self.assertEqual(len(problems), 1)
        self.assertIn("the-judges", problems[0])

    def test_missing_image_reported_unless_allowed_and_listed(self):
        page = "![a](images/01-a.png)\n"
        r = Repo({"manual/01-install.md": "# Install\n" + page}, shots={**GOOD_SHOTS, "shots": [shot()]})
        self.assertEqual(len(r.check(allow=False)), 1)
        self.assertEqual(r.check(allow=True), [])
        r2 = Repo({"manual/01-install.md": "# Install\n" + page})
        self.assertEqual(len(r2.check(allow=False)), 1)
        self.assertEqual(len(r2.check(allow=True)), 1)

    def test_image_on_disk_but_not_in_shot_list_is_reported(self):
        r = Repo(images=["01-stray.png"])
        problems = r.check()
        self.assertEqual(len(problems), 1)
        self.assertIn("01-stray.png", problems[0])

    def test_local_only_links_are_refused(self):
        for target in ["docs/x.md", "CLAUDE.md", "tools/uitest/README.md", "tools/uitest/fixture/README.md",
                       "tools/dev-sign/README.md"]:
            r = Repo({"README.md": f"[x]({target})\n"})
            r.write(target, "# x\n")
            self.assertTrue(r.check(), target)

    def test_bare_docs_link_is_refused(self):
        for target in ["docs", "docs#x"]:
            r = Repo({"README.md": f"[x]({target})\n"})
            os.makedirs(os.path.join(r.root, "docs"), exist_ok=True)
            self.assertTrue(r.check(), target)

    def test_underscore_kept_in_anchor_slug(self):
        r = Repo({"manual/01-install.md": "# Install\n## snake_case\n", "README.md": "[x](manual/01-install.md#snake_case)\n"})
        self.assertEqual(r.check(), [])

    def test_malformed_shot_list_is_a_problem_not_a_crash(self):
        for bad in ([], {"window": {"width": 1, "height": 1}, "shots": ["x", {"name": 5}, {"name": "01-a.png", "page": 3, "steps": 4}]}):
            r = Repo(shots=bad)
            self.assertTrue(r.check(allow=True))

    def test_forbidden_words_are_refused(self):
        bad = [DOGFOOD_A, DOGFOOD_B, OLD_KEY + "-12", "/Users/someone/", "a@b.com"]
        for word in bad:
            r = Repo({"README.md": f"text {word} text\n"})
            self.assertEqual(len(r.check()), 1, word)
        r = Repo({"README.md": "MESSAGE at /Users/Shared/tidepool\n"})
        self.assertEqual(r.check(), [])

    def test_arabic_word_is_refused(self):
        word = "".join(chr(c) for c in (0x645, 0x633, 0x627, 0x62D, 0x629))
        r = Repo({"README.md": word + "\n"})
        self.assertEqual(len(r.check()), 1)

    def test_shot_list_rejects_unknown_verb_and_bad_name(self):
        r = Repo(shots={**GOOD_SHOTS, "shots": [shot(steps=[["eval", "x"]])]})
        self.assertEqual(len(r.check(allow=True)), 1)
        r = Repo(shots={**GOOD_SHOTS, "shots": [shot(name="Bad Name.png")]})
        self.assertTrue(r.check(allow=True))
        r = Repo(shots={**GOOD_SHOTS, "shots": [shot(page="99-none.md")]})
        self.assertEqual(len(r.check(allow=True)), 1)

    def test_type_step_needs_a_text_option(self):
        ok = [["type", "#name", {"text": "Tidepool", "clear": True}]]
        r = Repo(shots={**GOOD_SHOTS, "shots": [shot(steps=ok)]})
        self.assertEqual(r.check(allow=True), [])
        for bad in ([["type", "#name"]], [["type", "#name", {"clear": True}]],
                    [["type", "#name", {"text": 5}]]):
            r = Repo(shots={**GOOD_SHOTS, "shots": [shot(steps=bad)]})
            problems = r.check(allow=True)
            self.assertEqual(len(problems), 1, bad)
            self.assertIn("text", problems[0], bad)

    def test_text_option_only_on_type_steps(self):
        r = Repo(shots={**GOOD_SHOTS, "shots": [shot(steps=[["tap", "Chat", {"text": "x"}]])]})
        self.assertEqual(len(r.check(allow=True)), 1)

    def test_options_are_checked_per_verb_against_ui_py(self):
        good = [["tap", "Board", {"index": 1, "contains": True}], ["tap-css", ".a:nth-of-type(2)"],
                ["scroll-to", "Limits"], ["wait-for", "x", {"timeout": 30}], ["wait-gone", "x", {"timeout": 2.5}],
                ["type", "#n", {"text": "t", "clear": True}]]
        r = Repo(shots={**GOOD_SHOTS, "shots": [shot(steps=good)]})
        self.assertEqual(r.check(allow=True), [])
        bad = [["tap-css", ".settings-screen-seg", {"index": 1}], ["tap-css", ".a", {"index": 0}],
               ["scroll-to", "Send feedback", {"contains": True}], ["wait-for", "x", {"index": 1}],
               ["tap", "x", {"timeout": 3}], ["type", "#n", {"text": "t", "index": 1}],
               ["tap", "x", {"index": True}], ["tap", "x", {"index": "1"}], ["tap", "x", {"contains": 1}],
               ["wait-for", "x", {"timeout": 0}], ["wait-for", "x", {"timeout": "30"}],
               ["type", "#n", {"text": "t", "clear": "yes"}], ["tap", "-x"], ["tap", ""], ["tap", 5]]
        for step in bad:
            r = Repo(shots={**GOOD_SHOTS, "shots": [shot(steps=[step])]})
            self.assertEqual(len(r.check(allow=True)), 1, step)
            self.assertIsNotNone(check_docs.step_problem(step), step)
        for step in good:
            self.assertIsNone(check_docs.step_problem(step), step)

    def test_unhashable_verb_is_a_problem_not_a_crash(self):
        for bad in ([["x"], 1], [{"a": 1}, "b"], [None, "b"]):
            r = Repo(shots={**GOOD_SHOTS, "shots": [shot(steps=[bad])]})
            problems = r.check(allow=True)
            self.assertEqual(len(problems), 1, bad)
            self.assertIn("bad step", problems[0])

    def test_external_links_are_not_fetched(self):
        r = Repo({"README.md": "[x](http://localhost:1/none) ![y](https://example.invalid/a.png)\n"})
        self.assertEqual(r.check(), [])


if __name__ == "__main__":
    unittest.main()
