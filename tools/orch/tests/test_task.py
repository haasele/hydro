"""Tests for task file parsing."""

from __future__ import annotations

import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from orchlib.task import TaskError, load_task, parse_task_text


def make_text(**overrides):
    """Build a task file with optional overrides; None removes a key."""
    fields = {
        "id": '"T001"',
        "title": '"Example task"',
        "harness": '"cmd"',
        "allowed_paths": '["crates/app/"]',
    }
    fields.update(overrides)
    lines = ["+++"]
    for key, value in fields.items():
        if value is not None:
            lines.append(f"{key} = {value}")
    lines.extend(["+++", "", "# Body", "", "Do the thing.", ""])
    return "\n".join(lines)


class ParseTaskTests(unittest.TestCase):
    """Cover valid and invalid task documents."""

    def test_valid_task_with_defaults(self):
        """Test valid task with defaults."""
        task = parse_task_text(make_text())
        self.assertEqual(task.id, "T001")
        self.assertEqual(task.title, "Example task")
        self.assertEqual(task.harness, "cmd")
        self.assertEqual(task.allowed_paths, ["crates/app/"])
        self.assertEqual(task.forbidden_paths, [])
        self.assertEqual(task.gate, ["fmt", "clippy", "nextest"])
        self.assertEqual(task.crates, [])
        self.assertEqual(task.tests, [])
        self.assertEqual(task.max_fix_rounds, 2)
        self.assertEqual(task.max_minutes, 180.0)
        self.assertEqual(task.max_cost_usd, 30.0)
        self.assertEqual(task.max_files, 400)
        self.assertEqual(task.max_turns, 200)

    def test_optional_keys_are_read(self):
        """Test optional keys are read."""
        task = parse_task_text(
            make_text(
                gate='["fmt"]',
                crates='["hydro-ir", "hydro-runtime"]',
                tests='["test_os.py"]',
                forbidden_paths='["docs/private/"]',
                max_fix_rounds="1",
                max_minutes="5",
                max_cost_usd="2.5",
                max_files="7",
                max_turns="42",
            )
        )
        self.assertEqual(task.gate, ["fmt"])
        self.assertEqual(task.crates, ["hydro-ir", "hydro-runtime"])
        self.assertEqual(task.tests, ["test_os.py"])
        self.assertEqual(task.forbidden_paths, ["docs/private/"])
        self.assertEqual(task.max_fix_rounds, 1)
        self.assertEqual(task.max_minutes, 5.0)
        self.assertEqual(task.max_cost_usd, 2.5)
        self.assertEqual(task.max_files, 7)
        self.assertEqual(task.max_turns, 42)

    def test_max_turns_must_be_positive(self):
        """Test max turns must be positive."""
        with self.assertRaises(TaskError):
            parse_task_text(make_text(max_turns="0"))

    def test_body_is_preserved(self):
        """Test body is preserved."""
        task = parse_task_text(make_text())
        self.assertIn("# Body", task.body)
        self.assertIn("Do the thing.", task.body)

    def test_missing_required_keys(self):
        """Test missing required keys."""
        for key in ("id", "title", "harness", "allowed_paths"):
            with self.subTest(key=key):
                with self.assertRaises(TaskError):
                    parse_task_text(make_text(**{key: None}))

    def test_invalid_harness(self):
        """Test invalid harness."""
        with self.assertRaises(TaskError):
            parse_task_text(make_text(harness='"other"'))

    def test_invalid_task_id(self):
        """Test invalid task id."""
        with self.assertRaises(TaskError):
            parse_task_text(make_text(id='"../escape"'))

    def test_unknown_gate_stage(self):
        """Test unknown gate stage."""
        with self.assertRaises(TaskError):
            parse_task_text(make_text(gate='["lint"]'))

    def test_missing_front_matter(self):
        """Test missing front matter."""
        with self.assertRaises(TaskError):
            parse_task_text("# no front matter\n")

    def test_missing_closing_delimiter(self):
        """Test missing closing delimiter."""
        with self.assertRaises(TaskError):
            parse_task_text('+++\nid = "T1"\n')

    def test_empty_gate_list_is_allowed(self):
        """Test empty gate list is allowed."""
        task = parse_task_text(make_text(gate="[]"))
        self.assertEqual(task.gate, [])

    def test_load_task_reads_file(self):
        """Test load task reads file."""
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "task.md"
            path.write_text(make_text(), encoding="utf-8")
            task = load_task(path)
            self.assertEqual(task.id, "T001")
            self.assertEqual(task.path, str(path))

    def test_load_task_missing_file(self):
        """Test load task missing file."""
        with self.assertRaises(TaskError):
            load_task("/definitely/not/a/task.md")


if __name__ == "__main__":
    unittest.main()
