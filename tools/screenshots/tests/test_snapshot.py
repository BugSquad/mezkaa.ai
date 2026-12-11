"""Tests of snapshot.py. Everything runs in temp folders: nothing here touches the
real app data folders or /Users/Shared."""
import json
import os
import shutil
import sqlite3
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
import snapshot  # noqa: E402

# The tables as `db::migrate` (src-tauri/src/db.rs) creates them; `feedback_store.rs`
# reads and writes `feedback_rounds`.
SCHEMA = """
CREATE TABLE project_groups (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    type TEXT NOT NULL DEFAULT 'coding',
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    last_opened_at TEXT
);
CREATE TABLE project_group_components (
    group_id INTEGER NOT NULL,
    path TEXT NOT NULL,
    position INTEGER NOT NULL,
    PRIMARY KEY (group_id, path)
);
CREATE TABLE feedback_rounds (
    group_id INTEGER NOT NULL,
    slug TEXT NOT NULL,
    n INTEGER NOT NULL,
    ticket TEXT NOT NULL,
    ticket_file TEXT NOT NULL,
    sent_ms INTEGER NOT NULL,
    waiting INTEGER NOT NULL DEFAULT 0,
    not_started TEXT,
    ended TEXT,
    summaries TEXT NOT NULL DEFAULT '[]',
    PRIMARY KEY (group_id, slug, n)
);
"""

HOME = os.path.expanduser("~")
HEAD = "0123456789abcdef0123456789abcdef01234567"


def write(path, text):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        f.write(text)


def pr_record():
    # The required fields of `delivery::PrRecord` (src-tauri/src/delivery.rs).
    return {"component": "web", "repo": "example--org/tidepool", "url": "https://github.com/example--org/tidepool/pull/3",
            "base": "main", "incomplete": False, "tickets": [], "title": "Tide charts"}


def summary(outcome, head=HEAD):
    # `pr_summary::StoredSummary` (src-tauri/src/pr_summary.rs), serde's default enum form.
    return {"head": head, "engine": "codex", "at_ms": 5, "outcome": outcome}


WRITTEN = {"Written": {"changed": ["Adds charts"], "why": "Asked for", "test": [{"do": "Open", "see": "Charts"}], "not_done": []}}


class Tree:
    """A quiet demo state in a temp folder: a project with a top component and one
    component a level down, and a data folder with `mezkaa.db`."""

    def __init__(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = self.tmp.name
        self.data = os.path.join(self.root, "data")
        self.project = os.path.join(self.root, "tidepool")
        os.makedirs(os.path.join(self.project, ".mezkaa", "stories"))
        os.makedirs(os.path.join(self.data))
        self.web = os.path.join(self.project, "web")
        # An answer already carried out (in force), not waiting.
        self.answer(self.web, "TIDE-1", "in_force")
        # A PR record with a written summary for the branch's tip.
        write(os.path.join(self.web, ".mezkaa", "features", "charts.json"), json.dumps(pr_record()))
        write(os.path.join(self.web, ".mezkaa", "features", "charts.pr-summary"), json.dumps(summary(WRITTEN)))
        write(os.path.join(self.web, ".git", "refs", "heads", "feature", "charts"), HEAD + "\n")
        # A file in features/ that is not a PR record (pulls::load_saved skips it).
        write(os.path.join(self.web, ".mezkaa", "features", "notes.json"), json.dumps({"slug": "notes"}))
        conn = sqlite3.connect(os.path.join(self.data, "mezkaa.db"))
        conn.executescript(SCHEMA)
        conn.execute("INSERT INTO project_groups (id, name) VALUES (1, 'Tidepool')")
        conn.execute("INSERT INTO project_group_components VALUES (1, ?, 0)", (self.web,))
        conn.execute("INSERT INTO feedback_rounds (group_id, slug, n, ticket, ticket_file, sent_ms, ended, summaries)"
                     " VALUES (1, 'charts', 1, 'TIDE-4', '/x', 1, 'in_pr', '[[\"web\",\"https://x\"]]')")
        conn.commit()
        conn.close()

    def answer(self, root, story, state):
        # `answers::Answer` (src-tauri/src/answers.rs), at `<root>/.mezkaa/answers/<story>.json`.
        rec = {"story": story, "notice_id": "n1", "kind": {"kind": "retry"}, "note": None, "allow_path": None,
               "from": "app", "ts_ms": 1, "state": state, "with": []}
        write(os.path.join(root, ".mezkaa", "answers", story + ".json"), json.dumps(rec))

    def problems(self):
        return snapshot.quiet_problems(self.data, self.project)


class RefuseTests(unittest.TestCase):
    def test_accepts_the_demo_paths_when_the_app_is_stopped(self):
        self.assertIsNone(snapshot.refuse_reason(snapshot.DEMO_DATA_DIR, snapshot.PROJECT_DIR, False))

    def test_refuses_while_app_runs(self):
        why = snapshot.refuse_reason(snapshot.DEMO_DATA_DIR, snapshot.PROJECT_DIR, True)
        self.assertIsNotNone(why)
        self.assertIn("running", why)

    def test_refuses_a_data_dir_that_is_not_the_demo_one(self):
        for d in (os.path.join(HOME, "Library", "Application Support", "com.bugsquad.mezkaa"),
                  os.path.join(HOME, "Library", "Application Support", "com.bugsquad.mezkaa.uitest"),
                  snapshot.DEMO_DATA_DIR + ".other", os.path.dirname(snapshot.DEMO_DATA_DIR), "", "/"):
            self.assertIsNotNone(snapshot.refuse_reason(d, snapshot.PROJECT_DIR, False), d)

    def test_refuses_other_project_dir(self):
        for p in ("/Users/Shared", "/Users/Shared/tidepool/web", "/Users/Shared/other", "/Users/Shared/tidepool2", "", "/"):
            self.assertIsNotNone(snapshot.refuse_reason(snapshot.DEMO_DATA_DIR, p, False), p)

    def test_demo_app_running_uses_envs_finder_and_the_state_pid(self):
        import env
        from unittest import mock
        with tempfile.TemporaryDirectory() as repo:
            binary = env.binary_path(repo, env.DEMO)
            uitest_binary = env.binary_path(repo, env.UITEST)
            run_dir = env.default_run_dir(repo, env.DEMO)
            with mock.patch.object(env, "real_list_processes", return_value=[(4242, binary + " --x")]):
                self.assertTrue(snapshot.demo_app_running(repo))
            with mock.patch.object(env, "real_list_processes", return_value=[(4242, uitest_binary)]):
                self.assertFalse(snapshot.demo_app_running(repo), "the UI test copy is not the demo app")
                write(os.path.join(run_dir, "state.json"), json.dumps({"app_pid": 4343}))
                with mock.patch.object(env, "real_alive", return_value=True), \
                        mock.patch.object(env, "real_command_of", return_value=binary):
                    self.assertTrue(snapshot.demo_app_running(repo))
                with mock.patch.object(env, "real_alive", return_value=True), \
                        mock.patch.object(env, "real_command_of", return_value="/bin/other"):
                    self.assertFalse(snapshot.demo_app_running(repo), "a reused pid")
                with mock.patch.object(env, "real_alive", return_value=False):
                    self.assertFalse(snapshot.demo_app_running(repo))
            with mock.patch.object(env, "real_list_processes", side_effect=RuntimeError("ps could not run")):
                with self.assertRaises(RuntimeError):
                    snapshot.demo_app_running(repo)

    def test_demo_paths_come_from_env(self):
        import env
        self.assertEqual(snapshot.DEMO_DATA_DIR, env.DEMO_DATA_DIR)
        self.assertEqual(snapshot.PROJECT_DIR, env.DEMO.project_dir)
        self.assertEqual(snapshot.PROJECT_NAME, env.DEMO.project_name)


class QuietTests(unittest.TestCase):
    def setUp(self):
        self.t = Tree()
        self.addCleanup(self.t.tmp.cleanup)

    def test_quiet_when_nothing_waits(self):
        self.assertEqual(self.t.problems(), [])

    def test_quiet_without_a_database(self):
        os.remove(os.path.join(self.t.data, "mezkaa.db"))
        self.assertEqual(self.t.problems(), [])

    def test_waiting_answer_is_reported(self):
        self.t.answer(self.t.web, "TIDE-2", "waiting")
        problems = self.t.problems()
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("TIDE-2", problems[0])

    def db(self, sql, args=()):
        conn = sqlite3.connect(os.path.join(self.t.data, "mezkaa.db"))
        conn.execute(sql, args)
        conn.commit()
        conn.close()

    def test_waiting_answer_in_the_top_component_is_reported(self):
        self.db("INSERT INTO project_group_components VALUES (1, ?, 1)", (self.t.project,))
        self.t.answer(self.t.project, "TIDE-9", "waiting")
        problems = self.t.problems()
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("TIDE-9", problems[0])

    def test_components_come_from_the_database(self):
        # A folder with `.mezkaa/` that the project does not list is not one of its components ...
        self.t.answer(self.t.project, "TIDE-9", "waiting")
        self.assertEqual(self.t.problems(), [])
        # ... and a listed component outside the project folder is checked.
        outside = os.path.join(self.t.root, "api")
        self.t.answer(outside, "TIDE-8", "waiting")
        self.db("INSERT INTO project_group_components VALUES (1, ?, 1)", (outside,))
        problems = self.t.problems()
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("TIDE-8", problems[0])

    def test_a_listed_component_that_is_missing_is_reported(self):
        gone = os.path.join(self.t.project, "gone")
        self.db("INSERT INTO project_group_components VALUES (1, ?, 1)", (gone,))
        problems = self.t.problems()
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("gone", problems[0])

    def test_folder_scan_when_the_components_cannot_be_read_from_the_database(self):
        self.t.answer(self.t.project, "TIDE-9", "waiting")
        db = os.path.join(self.t.data, "mezkaa.db")
        # No such table.
        self.db("DROP TABLE project_group_components")
        self.assertIn("TIDE-9", " ".join(self.t.problems()))
        # No database at all.
        os.remove(db)
        self.assertIn("TIDE-9", " ".join(self.t.problems()))

    def test_folder_scan_when_the_database_has_no_such_project(self):
        self.db("DELETE FROM project_group_components")
        self.db("UPDATE project_groups SET name = 'Other'")
        self.t.answer(self.t.project, "TIDE-9", "waiting")
        self.assertIn("TIDE-9", " ".join(self.t.problems()))

    def test_project_found_by_a_component_under_its_folder(self):
        self.db("UPDATE project_groups SET name = 'Renamed'")
        self.t.answer(self.t.web, "TIDE-2", "waiting")
        self.t.answer(self.t.project, "TIDE-9", "waiting")
        problems = " ".join(self.t.problems())
        self.assertIn("TIDE-2", problems)
        self.assertNotIn("TIDE-9", problems, "the database lists only web/")

    def test_unreadable_answer_is_reported(self):
        write(os.path.join(self.t.web, ".mezkaa", "answers", "TIDE-3.json"), "{not json")
        self.assertEqual(len(self.t.problems()), 1)

    def test_missing_pr_summary_is_reported(self):
        os.remove(os.path.join(self.t.web, ".mezkaa", "features", "charts.pr-summary"))
        problems = self.t.problems()
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("charts", problems[0])

    def test_failed_pr_summary_is_reported(self):
        write(os.path.join(self.t.web, ".mezkaa", "features", "charts.pr-summary"),
              json.dumps(summary({"Failed": "timed out"})))
        problems = self.t.problems()
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("failure", problems[0])

    def test_summary_of_an_older_branch_tip_is_reported(self):
        # pr_summary_run::refresh_on runs the summary again when its head is not the branch's tip.
        write(os.path.join(self.t.web, ".git", "refs", "heads", "feature", "charts"), "f" * 40 + "\n")
        problems = self.t.problems()
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("tip", problems[0])

    def test_branch_tip_is_read_from_packed_refs(self):
        os.remove(os.path.join(self.t.web, ".git", "refs", "heads", "feature", "charts"))
        write(os.path.join(self.t.web, ".git", "packed-refs"),
              "# pack-refs with: peeled fully-peeled sorted\n%s refs/heads/feature/charts\n" % HEAD)
        self.assertEqual(self.t.problems(), [])
        write(os.path.join(self.t.web, ".git", "packed-refs"), "%s refs/heads/feature/charts\n" % ("e" * 40))
        self.assertEqual(len(self.t.problems()), 1)

    def test_owed_round_summary_is_reported(self):
        conn = sqlite3.connect(os.path.join(self.t.data, "mezkaa.db"))
        conn.execute("INSERT INTO feedback_rounds (group_id, slug, n, ticket, ticket_file, sent_ms)"
                     " VALUES (1, 'charts', 2, 'TIDE-7', '/y', 2)")
        conn.commit()
        conn.close()
        problems = self.t.problems()
        self.assertEqual(len(problems), 1, problems)
        self.assertIn("TIDE-7", problems[0])

    def test_database_is_opened_read_only(self):
        db = os.path.join(self.t.data, "mezkaa.db")
        before = os.stat(db).st_mtime_ns
        names = sorted(os.listdir(self.t.data))
        self.t.problems()
        self.assertEqual(os.stat(db).st_mtime_ns, before)
        self.assertEqual(sorted(os.listdir(self.t.data)), names)

    def test_has_project_reads_the_restored_database(self):
        self.assertTrue(snapshot.has_project(self.t.data, "/nowhere", "Tidepool"))
        self.assertTrue(snapshot.has_project(self.t.data, self.t.web, "Other"))
        self.assertFalse(snapshot.has_project(self.t.data, "/nowhere", "Other"))
        os.remove(os.path.join(self.t.data, "mezkaa.db"))
        self.assertFalse(snapshot.has_project(self.t.data, self.t.web, "Tidepool"))


class CopyTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = tmp.name

    def p(self, *parts):
        return os.path.join(self.root, *parts)

    def test_copy_keeps_symlinks_as_links(self):
        write(self.p("secret", "key"), "s")
        write(self.p("src", "a.txt"), "a")
        os.symlink(self.p("secret"), self.p("src", "out-dir"))
        os.symlink(self.p("secret", "key"), self.p("src", "out-file"))
        os.symlink("a.txt", self.p("src", "rel"))
        snapshot.copy_tree(self.p("src"), self.p("dst"))
        self.assertTrue(os.path.islink(self.p("dst", "out-dir")))
        self.assertTrue(os.path.islink(self.p("dst", "out-file")))
        self.assertEqual(os.readlink(self.p("dst", "rel")), "a.txt")
        self.assertEqual(os.readlink(self.p("dst", "out-dir")), self.p("secret"))
        with open(self.p("dst", "a.txt")) as f:
            self.assertEqual(f.read(), "a")

    def test_copy_replaces_the_old_tree_and_leaves_no_temp(self):
        write(self.p("src", "new.txt"), "n")
        write(self.p("dst", "old.txt"), "o")
        snapshot.copy_tree(self.p("src"), self.p("dst"))
        self.assertEqual(os.listdir(self.p("dst")), ["new.txt"])
        self.assertEqual(sorted(os.listdir(self.root)), ["dst", "src"])

    def test_failed_copy_leaves_the_old_tree_whole(self):
        write(self.p("dst", "old.txt"), "o")
        with self.assertRaises(OSError):
            snapshot.copy_tree(self.p("missing"), self.p("dst"))
        self.assertEqual(os.listdir(self.p("dst")), ["old.txt"])
        self.assertEqual(sorted(os.listdir(self.root)), ["dst"])

    def test_old_tree_left_behind_is_a_warning_not_a_failure(self):
        from unittest import mock
        write(self.p("src", "new.txt"), "n")
        write(self.p("dst", "old.txt"), "o")
        real = shutil.rmtree

        def keep_old(path, *a, **k):
            if ".old-" not in os.path.basename(path):
                real(path, *a, **k)
        warnings = []
        with mock.patch.object(snapshot.shutil, "rmtree", side_effect=keep_old):
            snapshot.copy_tree(self.p("src"), self.p("dst"), warn=warnings.append)
        self.assertEqual(os.listdir(self.p("dst")), ["new.txt"])
        left = [n for n in os.listdir(self.root) if n.startswith("dst.old-")]
        self.assertEqual(len(left), 1)
        self.assertEqual(len(warnings), 1)
        self.assertIn(self.p(left[0]), warnings[0])

    def test_copy_refuses_a_link_at_either_end(self):
        write(self.p("real", "x"), "x")
        os.symlink(self.p("real"), self.p("link"))
        with self.assertRaises(OSError):
            snapshot.copy_tree(self.p("link"), self.p("dst"))
        write(self.p("src", "y"), "y")
        with self.assertRaises(OSError):
            snapshot.copy_tree(self.p("src"), self.p("link"))
        self.assertEqual(os.listdir(self.p("real")), ["x"])


class SaveRestoreTests(unittest.TestCase):
    def setUp(self):
        self.t = Tree()
        self.addCleanup(self.t.tmp.cleanup)
        self.snap = os.path.join(self.t.root, "manual-demo", "snapshot")
        write(os.path.join(self.t.project, "README.md"), "v1")

    def test_save_then_restore_round_trips(self):
        self.assertIsNone(snapshot.save_unchecked(self.snap, self.t.data, self.t.project))
        self.assertTrue(os.path.isfile(os.path.join(self.snap, "data", "mezkaa.db")))
        self.assertTrue(os.path.isfile(os.path.join(self.snap, "project", "web", ".git", "refs", "heads", "feature", "charts")))
        write(os.path.join(self.t.project, "README.md"), "v2")
        write(os.path.join(self.t.data, "later.txt"), "x")
        self.assertEqual(snapshot.restore_unchecked(self.snap, self.t.data, self.t.project), [])
        with open(os.path.join(self.t.project, "README.md")) as f:
            self.assertEqual(f.read(), "v1")
        self.assertFalse(os.path.exists(os.path.join(self.t.data, "later.txt")))
        self.assertEqual(sorted(os.listdir(self.t.root)), ["data", "manual-demo", "tidepool"])

    def test_save_refuses_unless_quiet(self):
        self.t.answer(self.t.web, "TIDE-2", "waiting")
        why = snapshot.save_unchecked(self.snap, self.t.data, self.t.project)
        self.assertIn("TIDE-2", why)
        self.assertFalse(os.path.exists(self.snap))

    def test_restore_copies_both_before_replacing_either(self):
        snapshot.save_unchecked(self.snap, self.t.data, self.t.project)
        import shutil
        shutil.rmtree(os.path.join(self.snap, "project"))
        write(os.path.join(self.t.data, "later.txt"), "x")
        with self.assertRaises(OSError):
            snapshot.restore_unchecked(self.snap, self.t.data, self.t.project)
        self.assertTrue(os.path.exists(os.path.join(self.t.data, "later.txt")), "the data folder was replaced")
        self.assertEqual(sorted(os.listdir(self.t.root)), ["data", "manual-demo", "tidepool"])

    def test_restore_rolls_the_data_back_when_the_project_swap_fails(self):
        from unittest import mock
        snapshot.save_unchecked(self.snap, self.t.data, self.t.project)
        write(os.path.join(self.t.data, "later.txt"), "x")
        write(os.path.join(self.t.project, "README.md"), "v2")
        real = os.rename

        def fail_project_in(src, dst, *a, **k):
            if os.path.basename(src).startswith("tidepool.tmp-"):
                raise OSError("disk full")
            return real(src, dst, *a, **k)
        with mock.patch.object(snapshot.os, "rename", side_effect=fail_project_in):
            with self.assertRaises(OSError):
                snapshot.restore_unchecked(self.snap, self.t.data, self.t.project)
        self.assertTrue(os.path.exists(os.path.join(self.t.data, "later.txt")), "the data folder was not rolled back")
        with open(os.path.join(self.t.project, "README.md")) as f:
            self.assertEqual(f.read(), "v2")
        self.assertEqual(sorted(os.listdir(self.t.root)), ["data", "manual-demo", "tidepool"])

    def test_restore_refuses_a_link_in_the_snapshot(self):
        snapshot.save_unchecked(self.snap, self.t.data, self.t.project)
        import shutil
        shutil.rmtree(os.path.join(self.snap, "data"))
        other = os.path.join(self.t.root, "elsewhere")
        write(os.path.join(other, "planted"), "p")
        os.symlink(other, os.path.join(self.snap, "data"))
        with self.assertRaises(OSError):
            snapshot.restore_unchecked(self.snap, self.t.data, self.t.project)
        self.assertFalse(os.path.exists(os.path.join(self.t.data, "planted")))

    def test_save_refuses_a_link_at_the_snapshot_folder_or_its_parent(self):
        elsewhere = os.path.join(self.t.root, "elsewhere")
        os.makedirs(elsewhere)
        os.symlink(elsewhere, os.path.join(self.t.root, "manual-demo"))
        with self.assertRaises(OSError):
            snapshot.save_unchecked(self.snap, self.t.data, self.t.project)
        os.remove(os.path.join(self.t.root, "manual-demo"))
        os.makedirs(os.path.join(self.t.root, "manual-demo"))
        os.symlink(elsewhere, self.snap)
        with self.assertRaises(OSError):
            snapshot.save_unchecked(self.snap, self.t.data, self.t.project)
        self.assertEqual(os.listdir(elsewhere), [])

    def test_restore_returns_the_restored_states_problems(self):
        self.t.answer(self.t.web, "TIDE-2", "waiting")
        os.makedirs(os.path.join(self.snap, "data"))
        import shutil
        shutil.copytree(self.t.project, os.path.join(self.snap, "project"), symlinks=True)
        problems = snapshot.restore_unchecked(self.snap, self.t.data, self.t.project)
        self.assertEqual(len(problems), 1)

    def test_main_refuses_while_the_app_runs_and_touches_nothing(self):
        lines = []
        code = snapshot.main(["restore"], app_running=lambda: True, out=lines.append,
                             restore=lambda: self.fail("restore ran"))
        self.assertEqual(code, 1)
        self.assertIn("running", lines[-1])

    def test_main_refuses_when_the_process_list_cannot_be_read(self):
        def broken():
            raise RuntimeError("ps could not run")
        lines = []
        code = snapshot.main(["save"], app_running=broken, out=lines.append,
                             save=lambda: self.fail("save ran"))
        self.assertEqual(code, 1)
        self.assertIn("ps could not run", lines[-1])


if __name__ == "__main__":
    unittest.main()
