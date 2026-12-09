"""Tests for prompt construction and harness command building."""

from __future__ import annotations

import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from orchlib.harness import (
    PROMPT_FILE_LIMIT,
    build_command,
    build_fix_prompt,
    build_footer,
    build_prompt,
    parse_harness_output,
    prepare_prompt_arg,
)
from orchlib.task import Task


def make_task(harness="omp", gate=None, crates=None, tests=None):
    """Build a Task for prompt tests."""
    return Task(
        id="T1",
        title="Title",
        harness=harness,
        allowed_paths=["crates/"],
        forbidden_paths=["docs/private/"],
        gate=["fmt", "clippy", "nextest"] if gate is None else gate,
        crates=crates or [],
        tests=tests or [],
        body="# Body\n\nDo work.",
    )


class PromptTests(unittest.TestCase):
    """Cover keyword, footer and fix-prompt rules."""

    def test_omp_prompt_starts_with_orchestrate_word(self):
        """Test omp prompt starts with orchestrate word."""
        prompt = build_prompt(make_task("omp"))
        self.assertTrue(prompt.startswith("orchestrate"))
        self.assertEqual(prompt.split()[0], "orchestrate")
        self.assertIn("# Body", prompt)
        self.assertIn("Do work.", prompt)

    def test_cmd_prompt_has_no_keyword(self):
        """Test cmd prompt has no keyword."""
        prompt = build_prompt(make_task("cmd"))
        self.assertNotIn("orchestrate", prompt.lower())
        self.assertIn("# Body", prompt)

    def test_omp_prompt_mentions_subagents(self):
        """Test omp prompt mentions subagents."""
        prompt = build_prompt(make_task("omp"))
        self.assertIn("Subagents edit only", prompt)

    def test_omp_footer_delegates_gate_to_orchestrator(self):
        """Test omp footer keeps subagents out of cargo and the gate."""
        footer = build_footer(make_task("omp"))
        self.assertIn("Subagents only edit (no cargo, no formatters)", footer)
        self.assertIn("orchestrator", footer)
        self.assertIn("top-level agent", footer)
        self.assertIn("once at the end of each phase", footer)
        self.assertIn("must not declare done on a red tree", footer)
        self.assertNotIn("the dispatcher runs the gate", footer)

    def test_cmd_footer_leaves_the_gate_to_the_dispatcher(self):
        """Test cmd footer keeps the dispatcher gate wording."""
        footer = build_footer(make_task("cmd"))
        self.assertIn("the dispatcher runs the gate", footer)
        self.assertNotIn("orchestrator", footer)

    def test_footer_rules_present(self):
        """Test footer rules present."""
        footer = build_footer(make_task("cmd"))
        expected = [
            "Rules: edit only files under: crates/",
            "Never edit:",
            "AGENTS.md",
            "docs/private/",
            "Do not weaken, delete, skip or ignore tests",
            "#[ignore]",
            "Do not change IR/ABI contracts",
            "Do not commit.",
            "Done means:",
            "cargo fmt --all -- --check",
            "cargo clippy --workspace --all-targets -- -D warnings",
            "cargo nextest run --workspace",
        ]
        for text in expected:
            with self.subTest(text=text):
                self.assertIn(text, footer)

    def test_footer_renders_crate_scope(self):
        """Test footer renders crate scope."""
        task = make_task("cmd", gate=["clippy", "nextest"], crates=["a", "b"])
        footer = build_footer(task)
        self.assertIn("cargo clippy -p a -p b --all-targets -- -D warnings", footer)
        self.assertIn("cargo nextest run -p a -p b", footer)

    def test_footer_renders_empty_gate(self):
        """Test footer renders empty gate."""
        footer = build_footer(make_task("cmd", gate=[]))
        self.assertIn("commands pass: none.", footer)

    def test_fix_prompt_contains_stage_and_log(self):
        """Test fix prompt contains stage and log."""
        prompt = build_fix_prompt(make_task("omp"), "clippy", "error: bad\nline two", 2)
        self.assertTrue(prompt.startswith("orchestrate"))
        self.assertIn("'clippy'", prompt)
        self.assertIn("error: bad", prompt)
        self.assertIn("line two", prompt)
        self.assertIn("Last 120 lines", prompt)
        self.assertIn("must not declare done on a red tree", prompt)

    def test_cmd_fix_prompt_has_no_keyword(self):
        """Test cmd fix prompt has no keyword."""
        prompt = build_fix_prompt(make_task("cmd"), "fmt", "diff", 1)
        self.assertNotIn("orchestrate", prompt.lower())

    def test_build_command_omp(self):
        """Test build command omp."""
        task = make_task("omp")
        command = build_command(task, "the prompt")
        self.assertEqual(command[0], "omp")
        self.assertIn("--max-time", command)
        self.assertEqual(command[command.index("--max-time") + 1], "180m")
        self.assertEqual(command[command.index("--max-cost") + 1], "30")
        self.assertEqual(command[-1], "the prompt")

    def test_build_command_cmd(self):
        """Test build command cmd."""
        task = make_task("cmd")
        command = build_command(task, "the prompt", effort="high")
        self.assertEqual(command[0], "cmd")
        self.assertEqual(command[command.index("--effort") + 1], "high")
        self.assertIn("--output-format", command)

    def test_build_command_cmd_max_turns(self):
        """Test cmd max turns default and task override."""
        task = make_task("cmd")
        command = build_command(task, "the prompt")
        self.assertEqual(task.max_turns, 200)
        self.assertEqual(command[command.index("--max-turns") + 1], "200")
        task.max_turns = 55
        command = build_command(task, "the prompt")
        self.assertEqual(command[command.index("--max-turns") + 1], "55")

    def test_prepare_prompt_arg_inline_and_file(self):
        """Test prepare prompt arg inline and file."""
        with tempfile.TemporaryDirectory() as tmp:
            task_dir = Path(tmp)
            small = prepare_prompt_arg(make_task("omp"), "small prompt", task_dir, 0)
            self.assertEqual(small, "small prompt")
            self.assertTrue((task_dir / "prompt.txt").is_file())
            large_text = "x" * (PROMPT_FILE_LIMIT + 1)
            large = prepare_prompt_arg(make_task("omp"), large_text, task_dir, 1)
            self.assertTrue(large.startswith("@"))
            self.assertTrue((task_dir / "prompt-fix1.txt").is_file())
            cmd_large = prepare_prompt_arg(make_task("cmd"), large_text, task_dir, 0)
            self.assertEqual(cmd_large, large_text)


class HarnessOutputTests(unittest.TestCase):
    """Cover best-effort JSON accounting parsing."""

    def test_parses_cost_and_tokens(self):
        """Test parses cost and tokens."""
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "out.jsonl"
            path.write_text(
                "not json\n"
                '{"type":"assistant","usage":{"input_tokens":7,"output_tokens":3}}\n'
                '{"type":"result","total_cost_usd":0.25,"usage":{"input_tokens":10,"output_tokens":5}}\n',
                encoding="utf-8",
            )
            numbers = parse_harness_output(path)
            self.assertEqual(numbers["cost_usd"], 0.25)
            self.assertEqual(numbers["input_tokens"], 10)
            self.assertEqual(numbers["output_tokens"], 5)
            self.assertEqual(numbers["total_tokens"], 15)

    def test_missing_file_returns_nones(self):
        """Test missing file returns nones."""
        numbers = parse_harness_output(Path("/definitely/not/here.jsonl"))
        self.assertTrue(all(value is None for value in numbers.values()))


if __name__ == "__main__":
    unittest.main()
