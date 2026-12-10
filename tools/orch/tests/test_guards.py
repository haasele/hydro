"""Tests for the diff guards."""

from __future__ import annotations

import sys
import tempfile
import unittest
from pathlib import Path

TESTS_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(TESTS_DIR.parent))
sys.path.insert(0, str(TESTS_DIR))

from helpers import git, init_repo

from orchlib.guards import (
    RULE_DELETED_TESTS,
    RULE_FORBIDDEN,
    RULE_MAX_FILES,
    RULE_OUTSIDE,
    RULE_SKIP_MARKERS,
    is_under,
    run_guards,
)
from orchlib.task import Task

LIB_RS = Path("crates") / "app" / "src" / "lib.rs"


def make_task(allowed=("crates/app/",), forbidden=(), max_files=400):
    """Build a Task for guard tests."""
    return Task(
        id="T1",
        title="T",
        harness="cmd",
        allowed_paths=list(allowed),
        forbidden_paths=list(forbidden),
        max_files=max_files,
    )


def rule_names(violations):
    """Return the set of rule names in a violation list."""
    return {violation["rule"] for violation in violations}


class GuardTests(unittest.TestCase):
    """Cover each guard rule in a temporary repository."""

    def test_clean_allowed_change(self):
        """Test clean allowed change."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            base = init_repo(root)
            (root / "crates" / "app" / "allowed.txt").write_text("changed\n", encoding="utf-8")
            self.assertEqual(run_guards(root, base, make_task()), [])

    def test_outside_allowed_paths(self):
        """Test outside allowed paths."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            base = init_repo(root)
            (root / "README.md").write_text("changed\n", encoding="utf-8")
            violations = run_guards(root, base, make_task())
            self.assertIn(RULE_OUTSIDE, rule_names(violations))
            outside = [v["path"] for v in violations if v["rule"] == RULE_OUTSIDE]
            self.assertEqual(outside, ["README.md"])

    def test_forbidden_path(self):
        """Test forbidden path."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            base = init_repo(root)
            (root / "AGENTS.md").write_text("changed\n", encoding="utf-8")
            violations = run_guards(root, base, make_task(allowed=("AGENTS.md",)))
            self.assertEqual(rule_names(violations), {RULE_FORBIDDEN})
            self.assertEqual(violations[0]["path"], "AGENTS.md")

    def test_cargo_lock_allowed_by_task(self):
        """Test cargo lock allowed by task."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            base = init_repo(root)
            (root / "Cargo.lock").write_text("# changed\n", encoding="utf-8")
            allowed = run_guards(root, base, make_task(allowed=("Cargo.lock",)))
            self.assertEqual(allowed, [])
            denied = run_guards(root, base, make_task(allowed=("crates/app/",)))
            self.assertIn(RULE_FORBIDDEN, rule_names(denied))

    def test_added_skip_marker(self):
        """Test added skip marker."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            base = init_repo(root)
            lib = root / LIB_RS
            lib.write_text(
                lib.read_text(encoding="utf-8") + "\n#[ignore]\nfn skipped() {}\n",
                encoding="utf-8",
            )
            violations = run_guards(root, base, make_task())
            self.assertIn(RULE_SKIP_MARKERS, rule_names(violations))
            self.assertTrue(any(v["path"] == str(LIB_RS) for v in violations))

    def test_skip_marker_in_untracked_file(self):
        """Test skip marker in untracked file."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            base = init_repo(root)
            test_file = root / "crates" / "app" / "test_new.py"
            test_file.write_text("@unittest.skip\nclass T:\n    pass\n", encoding="utf-8")
            violations = run_guards(root, base, make_task())
            self.assertIn(RULE_SKIP_MARKERS, rule_names(violations))

    def test_deleted_test_function(self):
        """Test deleted test function."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            base = init_repo(root)
            lib = root / LIB_RS
            lib.write_text(
                "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n", encoding="utf-8"
            )
            violations = run_guards(root, base, make_task())
            self.assertIn(RULE_DELETED_TESTS, rule_names(violations))
            deleted = [v for v in violations if v["rule"] == RULE_DELETED_TESTS]
            self.assertEqual(len(deleted), 1)
            self.assertIn("1 test marker(s) removed", deleted[0]["detail"])
            self.assertIn(str(LIB_RS), deleted[0]["detail"])
            lib.write_text(
                "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n\n"
                "#[test]\nfn adds_again() {\n    assert_eq!(add(2, 2), 4);\n}\n",
                encoding="utf-8",
            )
            replaced = run_guards(root, base, make_task())
            self.assertNotIn(RULE_DELETED_TESTS, rule_names(replaced))

    def test_moved_tests_between_files_are_not_a_violation(self):
        """A refactor that splits tests across files keeps the total count."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            base = init_repo(root)
            old = root / "crates" / "app" / "src" / "specs.rs"
            old.write_text(
                "".join(
                    f"#[test]\nfn t{index}() {{\n    assert!(true);\n}}\n"
                    for index in range(6)
                ),
                encoding="utf-8",
            )
            lib = root / LIB_RS
            lib.write_text(
                "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n", encoding="utf-8"
            )
            git(root, "add", "-A")
            git(root, "commit", "-m", "add specs")
            move_base = git(root, "rev-parse", "HEAD")
            old.unlink()
            for index in range(3):
                parts = root / "crates" / "app" / "src" / "specs"
                parts.mkdir(parents=True, exist_ok=True)
                (parts / f"part{index}.rs").write_text(
                    "".join(
                        f"#[test]\nfn t{index * 2 + offset}() {{\n    assert!(true);\n}}\n"
                        for offset in range(2)
                    ),
                    encoding="utf-8",
                )
            violations = run_guards(root, move_base, make_task())
            self.assertNotIn(RULE_DELETED_TESTS, rule_names(violations))

    def test_net_removal_reports_totals_and_net_files(self):
        """Fewer markers overall is a violation even when a file gains some."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            base = init_repo(root)
            old = root / "crates" / "app" / "src" / "specs.rs"
            old.write_text(
                "".join(
                    f"#[test]\nfn t{index}() {{\n    assert!(true);\n}}\n"
                    for index in range(4)
                ),
                encoding="utf-8",
            )
            git(root, "add", "-A")
            git(root, "commit", "-m", "add specs")
            loss_base = git(root, "rev-parse", "HEAD")
            old.unlink()
            (root / "crates" / "app" / "src" / "kept.rs").write_text(
                "#[test]\nfn only_one() {\n    assert!(true);\n}\n", encoding="utf-8"
            )
            violations = run_guards(root, loss_base, make_task())
            deleted = [v for v in violations if v["rule"] == RULE_DELETED_TESTS]
            self.assertEqual(len(deleted), 1)
            detail = deleted[0]["detail"]
            self.assertIn("4 test marker(s) removed, 1 added overall", detail)
            self.assertIn(str(old.relative_to(root)), detail)
            self.assertNotIn("kept.rs", detail)

    def test_too_many_files(self):
        """Test too many files."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            base = init_repo(root)
            (root / LIB_RS).write_text("pub fn other() {}\n", encoding="utf-8")
            (root / "crates" / "app" / "allowed.txt").write_text("changed\n", encoding="utf-8")
            violations = run_guards(root, base, make_task(max_files=1))
            self.assertIn(RULE_MAX_FILES, rule_names(violations))

    def test_untracked_file_outside_allowed(self):
        """Test untracked file outside allowed."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            base = init_repo(root)
            (root / "newfile.txt").write_text("new\n", encoding="utf-8")
            violations = run_guards(root, base, make_task())
            self.assertIn(RULE_OUTSIDE, rule_names(violations))

    def test_extra_task_forbidden_path(self):
        """Test a task-specific forbidden prefix."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            base = init_repo(root)
            lib = root / LIB_RS
            lib.write_text(
                lib.read_text(encoding="utf-8") + "\npub fn extra() {}\n", encoding="utf-8"
            )
            task = make_task(allowed=("crates/app/",), forbidden=("crates/app/src/",))
            violations = run_guards(root, base, task)
            self.assertEqual(rule_names(violations), {RULE_FORBIDDEN})

    def test_is_under_matches_on_segments(self):
        """Test is under matches on segments."""
        self.assertTrue(is_under("tools/orch/a.py", "tools/orch/"))
        self.assertTrue(is_under("tools/orch", "tools/orch/"))
        self.assertFalse(is_under("tools/orchestra/a.py", "tools/orch/"))


if __name__ == "__main__":
    unittest.main()


class VendoredPathsTest(unittest.TestCase):
    def test_vendored_prefix_is_exempt_from_skip_and_file_count(self):
        from orchlib import guards
        from orchlib.task import Task

        task = Task(
            id="X", title="x", harness="omp", allowed_paths=["stdlib/"],
            vendored_paths=["stdlib/py/"], max_files=1,
        )
        changes = {
            "stdlib/py/a.py": {"added": ["@unittest.skip('x')"], "removed": []},
            "stdlib/ours.py": {"added": ["x = 1"], "removed": []},
        }
        own = {
            p: l for p, l in changes.items()
            if not any(guards.is_under(p, v) for v in task.vendored_paths)
        }
        self.assertEqual(guards.check_skip_markers(own), [])
        self.assertTrue(guards.check_skip_markers(changes))


class NoChangesTest(unittest.TestCase):
    def test_empty_diff_is_a_violation(self):
        from unittest import mock
        from orchlib import guards
        from orchlib.task import Task

        task = Task(id="X", title="x", harness="cmd", allowed_paths=["a/"])
        with mock.patch.object(guards, "changed_files", return_value=[]), mock.patch.object(
            guards, "collect_changes", return_value={}
        ):
            rules = [v["rule"] for v in guards.run_guards(Path("."), "HEAD", task)]
        self.assertIn("no_changes", rules)
