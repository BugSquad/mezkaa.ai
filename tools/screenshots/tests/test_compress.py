"""Tests of compress.py. The runner is a fake: no tool runs."""
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import compress  # noqa: E402


def have_all(name):
    return "/opt/homebrew/bin/" + name


class Run:
    def __init__(self, codes=None):
        self.calls = []
        self.codes = codes or {}

    def __call__(self, argv):
        self.calls.append(argv)
        return self.codes.get(argv[0], 0)


class CompressTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.a = os.path.join(self.tmp.name, "a.png")
        self.b = os.path.join(self.tmp.name, "b.png")
        for p in (self.a, self.b):
            with open(p, "wb") as f:
                f.write(b"x" * 10)
        self.lines = []

    def tearDown(self):
        self.tmp.cleanup()

    def main(self, argv, run, which=have_all):
        return compress.main(argv, run=run, which=which, out=self.lines.append)

    def test_commands_run_pngquant_then_oxipng_in_place_with_files_after_double_dash(self):
        cmds = compress.commands(["x.png", "-y.png"])
        self.assertEqual([c[0] for c in cmds], ["pngquant", "oxipng"])
        q, o = cmds
        self.assertIn("--quality=80-95", q)
        self.assertIn("--skip-if-larger", q)
        self.assertEqual(q[q.index("--ext") + 1], ".png")
        self.assertIn("--force", q)
        self.assertEqual(q[-3:], ["--", "x.png", "-y.png"])
        self.assertEqual(o[-3:], ["--", "x.png", "-y.png"])
        self.assertNotIn("--out", o)

    def test_a_missing_tool_changes_nothing_and_exits_1(self):
        run = Run()
        code = self.main([self.a], run, which=lambda n: None if n == "oxipng" else "/bin/" + n)
        self.assertEqual(code, 1)
        self.assertEqual(run.calls, [])
        self.assertIn("missing: oxipng", self.lines[0])
        self.assertIn(compress.INSTALL, self.lines[0])

    def test_given_files_are_compressed(self):
        run = Run()
        self.assertEqual(self.main([self.a, self.b], run), 0)
        self.assertEqual(len(run.calls), 2)
        self.assertEqual(run.calls[0][-2:], [self.a, self.b])
        self.assertTrue(self.lines[-1].startswith("compressed 2 file(s)"))

    def test_no_files_means_every_png_in_the_images_folder(self):
        paths = compress.default_paths(self.tmp.name)
        self.assertEqual(paths, [self.a, self.b])

    def test_a_non_png_is_refused(self):
        run = Run()
        txt = os.path.join(self.tmp.name, "notes.txt")
        self.assertEqual(self.main([self.a, txt], run), 1)
        self.assertEqual(run.calls, [])
        self.assertIn("not a PNG", self.lines[0])

    def test_pngquant_keeping_a_file_is_not_a_failure(self):
        for code in (98, 99):
            run = Run({"pngquant": code})
            self.assertEqual(self.main([self.a], run), 0)
            self.assertEqual(len(run.calls), 2)

    def test_a_failing_tool_stops_and_exits_1(self):
        run = Run({"pngquant": 2})
        self.assertEqual(self.main([self.a], run), 1)
        self.assertEqual(len(run.calls), 1)
        run = Run({"oxipng": 1})
        self.assertEqual(self.main([self.a], run), 1)
        self.assertIn("FAILED: oxipng", self.lines[-1])


if __name__ == "__main__":
    unittest.main()
