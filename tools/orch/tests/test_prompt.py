"""Tests for prompt construction and harness command building."""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from orchlib.harness import (
    COORDINATION_SECTION,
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
            "cargo nextest run --no-fail-fast --workspace",
        ]
        for text in expected:
            with self.subTest(text=text):
                self.assertIn(text, footer)

    def test_footer_renders_crate_scope(self):
        """Test footer renders crate scope."""
        task = make_task("cmd", gate=["clippy", "nextest"], crates=["a", "b"])
        footer = build_footer(task)
        self.assertIn("cargo clippy -p a -p b --all-targets -- -D warnings", footer)
        self.assertIn("cargo nextest run --no-fail-fast -p a -p b", footer)

    def test_footer_renders_empty_gate(self):
        """Test footer renders empty gate."""
        footer = build_footer(make_task("cmd", gate=[]))
        self.assertIn("commands pass: none.", footer)

    def test_prompt_appends_coordination_section(self):
        """Both harness prompts explain the machine-wide cargo slots."""
        for harness_name in ("omp", "cmd"):
            with self.subTest(harness=harness_name):
                prompt = build_prompt(make_task(harness_name))
                self.assertIn("Coordination:", prompt)
                self.assertIn(COORDINATION_SECTION.strip(), prompt)
                self.assertIn("build-slot shim", prompt)
                self.assertIn("Do not kill or retry", prompt)
                self.assertIn("parallel", prompt)
                self.assertIn("orch.py board", prompt)
                self.assertIn("orch.py slots", prompt)
                self.assertIn("orch.py say", prompt)

    def test_coordination_section_stays_short(self):
        """The coordination block stays under twelve lines."""
        lines = COORDINATION_SECTION.strip().splitlines()
        self.assertLessEqual(len(lines), 11)
        self.assertGreaterEqual(len(lines), 3)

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
        """Test build command omp runs RPC mode with the prompt on stdin."""
        task = make_task("omp")
        command = build_command(task, "the prompt")
        self.assertEqual(command[0], "omp")
        self.assertEqual(command[command.index("--mode") + 1], "rpc")
        self.assertIn("--no-session", command)
        self.assertIn("--auto-approve", command)
        self.assertEqual(command[command.index("--thinking") + 1], "max")
        self.assertNotIn("-p", command)
        self.assertNotIn("the prompt", command)
        self.assertIn("--max-time", command)
        self.assertEqual(command[command.index("--max-time") + 1], "180m")
        self.assertEqual(command[command.index("--max-cost") + 1], "30")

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
            self.assertNotEqual(cmd_large, large_text)
            self.assertIn("prompt.txt", cmd_large)
            self.assertLess(len(cmd_large), 500)
            cmd_small = prepare_prompt_arg(make_task("cmd"), "tiny", task_dir, 2)
            self.assertEqual(cmd_small, "tiny")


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

    def test_omp_sums_assistant_usage_once_per_message(self):
        """omp totals come from message_end/turn_end/agent_end, de-duplicated."""
        usage_a = {
            "input": 100,
            "output": 10,
            "cacheRead": 40,
            "cacheWrite": 5,
            "totalTokens": 110,
            "cost": {
                "input": 0.01,
                "output": 0.02,
                "cacheRead": 0.003,
                "cacheWrite": 0.004,
                "total": 0.033,
            },
        }
        usage_b = {
            "input": 20,
            "output": 5,
            "cacheRead": 10,
            "cacheWrite": 0,
            "totalTokens": 25,
            "cost": {"input": 0.001, "output": 0.002, "cacheRead": 0, "cacheWrite": 0, "total": 0.003},
        }
        message_a = {"role": "assistant", "responseId": "gw-a", "usage": usage_a}
        message_b = {"role": "assistant", "responseId": "gw-b", "usage": usage_b}
        events = [
            {"type": "session", "id": "s"},
            {"type": "message_end", "message": message_a},
            {"type": "turn_end", "message": message_a},
            {"type": "message_end", "message": {"role": "toolResult", "content": "x"}},
            {"type": "message_end", "message": message_b},
            {"type": "turn_end", "message": message_b},
            {"type": "agent_end", "messages": [message_a, message_b]},
        ]
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "omp.out.jsonl"
            path.write_text(
                "\n".join(json.dumps(event) for event in events) + "\n", encoding="utf-8"
            )
            numbers = parse_harness_output(path)
        self.assertAlmostEqual(numbers["cost_usd"], 0.036)
        self.assertEqual(numbers["input_tokens"], 120)
        self.assertEqual(numbers["output_tokens"], 15)
        self.assertEqual(numbers["total_tokens"], 135)
        self.assertEqual(numbers["cache_read_tokens"], 50)
        self.assertEqual(numbers["cache_write_tokens"], 5)

    def test_omp_messages_without_ids_are_still_summed(self):
        """A repeated id-less message is counted once, distinct ones add up."""
        first = {
            "role": "assistant",
            "usage": {"input": 1, "output": 1, "totalTokens": 2, "cost": {"total": 0.5}},
        }
        second = {
            "role": "assistant",
            "usage": {"input": 2, "output": 2, "totalTokens": 4, "cost": {"total": 1.5}},
        }
        events = [
            {"type": "message_end", "message": first},
            {"type": "message_end", "message": first},
            {"type": "message_end", "message": second},
        ]
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "omp.out.jsonl"
            path.write_text(
                "\n".join(json.dumps(event) for event in events) + "\n", encoding="utf-8"
            )
            numbers = parse_harness_output(path)
        self.assertAlmostEqual(numbers["cost_usd"], 2.0)
        self.assertEqual(numbers["total_tokens"], 6)

    def test_cmd_records_tokens_and_leaves_cost_unknown(self):
        """cmd's result line has tokens but no cost: None, never zero."""
        events = [
            {"type": "event", "event": {"type": "turn_start", "turnNumber": 1}},
            {
                "type": "result",
                "subtype": "success",
                "usage": {
                    "inputTokens": 1000,
                    "outputTokens": 200,
                    "cacheReadTokens": 300,
                    "cacheWriteTokens": 0,
                },
                "finalText": "done",
            },
        ]
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "cmd.out.jsonl"
            path.write_text(
                "\n".join(json.dumps(event) for event in events) + "\n", encoding="utf-8"
            )
            numbers = parse_harness_output(path)
        self.assertIsNone(numbers["cost_usd"])
        self.assertEqual(numbers["input_tokens"], 1000)
        self.assertEqual(numbers["output_tokens"], 200)
        self.assertEqual(numbers["total_tokens"], 1200)
        self.assertEqual(numbers["cache_read_tokens"], 300)
        self.assertEqual(numbers["cache_write_tokens"], 0)

    def test_unknown_output_keeps_every_field_none(self):
        """An unrecognized stream reports unknown numbers, not zeros."""
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "odd.out.jsonl"
            path.write_text('{"type": "turn_start"}\n', encoding="utf-8")
            numbers = parse_harness_output(path)
        self.assertTrue(all(value is None for value in numbers.values()))

    def test_missing_file_returns_nones(self):
        """Test missing file returns nones."""
        numbers = parse_harness_output(Path("/definitely/not/here.jsonl"))
        self.assertTrue(all(value is None for value in numbers.values()))


if __name__ == "__main__":
    unittest.main()


class ModelFieldTest(unittest.TestCase):
    def test_cmd_model_flag_only_when_set(self):
        from orchlib.harness import build_command

        base = dict(id="X", title="x", harness="cmd", allowed_paths=["a/"])
        self.assertNotIn("--model", build_command(Task(**base), "p"))
        command = build_command(Task(model="meta/muse-ember-1.1:free", **base), "p")
        self.assertEqual(command[command.index("--model") + 1], "meta/muse-ember-1.1:free")


class FixPromptLimitsTest(unittest.TestCase):
    """The fix prompt must stay small even when a gate log has huge lines."""

    def test_fix_prompt_log_is_capped(self):
        from orchlib.harness import build_fix_prompt
        out = build_fix_prompt(make_task("cmd"), "nextest", "x" * 500000, 1)
        self.assertLess(len(out), 60000)
        self.assertIn("truncated", out)
