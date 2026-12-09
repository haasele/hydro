"""Real-shape omp excerpt: the trimming and aggregation regression tests."""

from __future__ import annotations

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import monhelpers
import sources

FIXTURE = Path(__file__).resolve().parent / "fixtures" / "omp_excerpt.jsonl"
MONITOR = monhelpers.MONITOR_DIR / "monitor.py"


class OmpExcerptTests(unittest.TestCase):
    """The real T010 stream excerpt aggregates the same way as the live file."""

    def setUp(self) -> None:
        holder = tempfile.TemporaryDirectory(prefix="monitor-excerpt-")
        self.addCleanup(holder.cleanup)
        self.repo = Path(holder.name)
        monhelpers.init_repo(self.repo)
        target = self.repo / ".hydro" / "orch" / "T010" / "omp.out.jsonl"
        target.parent.mkdir(parents=True)
        target.write_text(FIXTURE.read_text(encoding="utf-8"), encoding="utf-8")
        self.stream = target

    def test_fixture_carries_every_event_type(self) -> None:
        """The excerpt must stay representative of the real event shapes."""
        types = set()
        for line in FIXTURE.read_text(encoding="utf-8").splitlines():
            if line.strip():
                types.add(json.loads(line).get("type"))
        for expected in (
            "session",
            "agent_start",
            "agent_end",
            "turn_start",
            "turn_end",
            "message_start",
            "message_end",
            "message_update",
            "tool_execution_start",
            "tool_execution_end",
            "tool_execution_update",
            "tool_stream_update",
            "irc_message",
        ):
            self.assertIn(expected, types)
        tools = {
            json.loads(line).get("toolName")
            for line in FIXTURE.read_text(encoding="utf-8").splitlines()
            if line.strip()
        }
        for name in ("bash", "wait", "todo", "write", "edit", "task"):
            self.assertIn(name, tools)

    def test_aggregate_counts_are_non_zero(self) -> None:
        info = sources.analyze_stream("T010", self.stream)
        self.assertIsNone(info["error"])
        self.assertEqual(info["harness"], "omp")
        self.assertGreater(info["turns"], 0)
        self.assertGreater(info["tool_calls"], 0)
        self.assertEqual(info["tool_calls"], 7)
        self.assertGreater(info["subagents_started"], 0)
        self.assertEqual(info["subagents_started"], info["subagents_finished"])
        self.assertGreater(info["files_edited"], 0)
        self.assertTrue(info["final"])

    def test_events_are_short_and_omit_bash_output(self) -> None:
        info = sources.analyze_stream("T010", self.stream)
        lines = info["events"]
        self.assertTrue(lines)
        self.assertLessEqual(max(len(line) for line in lines), 500)
        bash = [line for line in lines if "tool bash" in line]
        self.assertTrue(bash)
        for line in bash:
            self.assertNotIn("-> ", line)
        self.assertNotIn("message_update", "\n".join(lines))

    def test_tool_lines_carry_status(self) -> None:
        info = sources.analyze_stream("T010", self.stream)
        joined = "\n".join(info["events"])
        for marker in ("tool bash [ok]", "tool wait [ok]", "tool todo [ok]"):
            self.assertIn(marker, joined)
        edit = next(line for line in info["events"] if "tool edit" in line)
        self.assertIn("[ok]", edit)
        self.assertIn("mod.rs", edit)

    def test_task_tool_reports_subagent_labels(self) -> None:
        info = sources.analyze_stream("T010", self.stream)
        line = next(line for line in info["events"] if "tool task" in line)
        self.assertIn("subagent(s)", line)
        self.assertIn("T010Batch1", line)

    def test_once_prints_aggregated_activity(self) -> None:
        proc = subprocess.run(
            [
                sys.executable,
                str(MONITOR),
                "--once",
                "--repo",
                str(self.repo),
                "--stream",
                str(self.stream),
            ],
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertNotIn("turns=0", proc.stdout)
        self.assertNotIn("tool calls=0", proc.stdout)
        self.assertNotIn("files edited=0", proc.stdout)
        self.assertIn("tool bash [ok]", proc.stdout)
        self.assertIn("subagents", proc.stdout)


class TruncatedTailTests(unittest.TestCase):
    """A stream ending in one huge event is still read completely."""

    def setUp(self) -> None:
        holder = tempfile.TemporaryDirectory(prefix="monitor-huge-")
        self.addCleanup(holder.cleanup)
        self.dir = Path(holder.name)

    def test_huge_trailing_event_does_not_erase_the_stream(self) -> None:
        events = [
            {"type": "session", "id": "abc", "timestamp": "2026-12-09T14:20:29.111Z"},
            {"type": "agent_start"},
            {"type": "turn_start"},
            {
                "type": "tool_execution_start",
                "toolCallId": "c1",
                "toolName": "bash",
                "args": {"command": "cargo fmt --all"},
            },
            {
                "type": "tool_execution_end",
                "toolCallId": "c1",
                "toolName": "bash",
                "result": {"content": [{"type": "text", "text": "ok"}]},
                "isError": False,
            },
            {"type": "turn_end"},
            {"type": "agent_end", "messages": [{"role": "custom", "content": "x" * 600000}]},
        ]
        path = monhelpers.write_ndjson(self.dir / "omp.out.jsonl", events)
        info = sources.analyze_stream("T010", path)
        self.assertIsNone(info["error"])
        self.assertEqual(info["turns"], 1)
        self.assertEqual(info["tool_calls"], 1)
        self.assertTrue(info["final"])
        self.assertIn("tool bash [ok]", "\n".join(info["events"]))

    def test_incremental_reads_pick_up_appended_events(self) -> None:
        path = self.dir / "omp.out.jsonl"
        base = [
            {"type": "turn_start"},
            {
                "type": "tool_execution_start",
                "toolCallId": "c1",
                "toolName": "bash",
                "args": {"command": "echo one"},
            },
        ]
        monhelpers.write_ndjson(path, base)
        first = sources.analyze_stream("inc", path)
        self.assertEqual(first["tool_calls"], 1)
        with path.open("a", encoding="utf-8") as handle:
            handle.write(
                json.dumps(
                    {
                        "type": "tool_execution_start",
                        "toolCallId": "c2",
                        "toolName": "edit",
                        "args": {"path": "a.rs"},
                    }
                )
                + "\n"
            )
        second = sources.analyze_stream("inc", path)
        self.assertEqual(second["tool_calls"], 2)
        self.assertEqual(second["files_edited"], 1)

    def test_tail_text_skips_oversize_lines(self) -> None:
        path = self.dir / "tail.jsonl"
        path.write_text(
            '{"type": "keep"}\n' + json.dumps({"type": "huge", "text": "x" * 5000}) + "\n",
            encoding="utf-8",
        )
        text = sources.tail_text(path, limit=200, line_limit=1000, scan_limit=10000)
        self.assertIn('"keep"', text)
        self.assertNotIn("huge", text)


if __name__ == "__main__":
    unittest.main()
