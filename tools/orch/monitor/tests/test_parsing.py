"""Parse-tolerance tests: truncated, empty and unknown NDJSON input."""

from __future__ import annotations

import json
import tempfile
import unittest
from pathlib import Path

import monhelpers
import sources


class JsonlToleranceTests(unittest.TestCase):
    """NDJSON parsing survives truncation and odd shapes."""

    def setUp(self) -> None:
        holder = tempfile.TemporaryDirectory(prefix="monitor-jsonl-")
        self.addCleanup(holder.cleanup)
        self.dir = Path(holder.name)

    def test_empty_file(self) -> None:
        path = self.dir / "empty.jsonl"
        path.write_text("", encoding="utf-8")
        self.assertEqual(sources.read_jsonl(path), [])

    def test_whitespace_and_blank_lines(self) -> None:
        path = self.dir / "blank.jsonl"
        path.write_text("\n\n   \n", encoding="utf-8")
        self.assertEqual(sources.read_jsonl(path), [])

    def test_truncated_last_line_is_skipped(self) -> None:
        path = self.dir / "trunc.jsonl"
        path.write_text(
            '{"type": "ok"}\n{"type": "partial", "text": "unterminated',
            encoding="utf-8",
        )
        records = sources.read_jsonl(path)
        self.assertEqual(records, [{"type": "ok"}])

    def test_non_object_lines_are_skipped(self) -> None:
        path = self.dir / "odd.jsonl"
        path.write_text(
            '{"type": "ok"}\n[1, 2, 3]\n"just a string"\n42\n', encoding="utf-8"
        )
        self.assertEqual(sources.read_jsonl(path), [{"type": "ok"}])

    def test_missing_file(self) -> None:
        self.assertEqual(sources.read_jsonl(self.dir / "absent.jsonl"), [])

    def test_event_summary_tolerates_unknown_shapes(self) -> None:
        cases = [
            {},
            {"type": "mystery", "payload": {"nested": [1, 2, {"text": "deep"}]}},
            {"type": "tool_execution_start", "toolName": "read", "args": {"path": "a"}},
            {"type": "event", "event": {"type": "turn_start", "turnNumber": 3}},
            {"type": "message_end", "message": {"role": "assistant", "content": "hi"}},
            {"type": 7},
        ]
        for case in cases:
            line = sources.summarize_event(case)
            self.assertIsInstance(line, str)
            self.assertNotIn("\n", line)

    def test_normalize_event_unwraps_envelope(self) -> None:
        inner = {"type": "turn_start", "turnNumber": 2}
        wrapped = {"type": "event", "event": inner}
        self.assertEqual(sources.normalize_event(wrapped), inner)
        plain = {"type": "turn_start"}
        self.assertEqual(sources.normalize_event(plain), plain)
        self.assertEqual(
            sources.normalize_event({"type": "event", "event": "not a dict"}),
            {"type": "event", "event": "not a dict"},
        )

    def test_analyze_stream_counts_and_events(self) -> None:
        path = self.dir / "stream.out.jsonl"
        events = [
            {"type": "event", "event": {"type": "turn_start", "turnNumber": 1}},
            {
                "type": "event",
                "event": {"type": "tool_queued", "toolName": "bash", "input": {"command": "ls"}},
            },
            {"type": "event", "event": {"type": "turn_start", "turnNumber": 2}},
            {
                "type": "event",
                "event": {"type": "tool_execution_start", "toolName": "edit", "args": {"path": "x"}},
            },
            "this is not json",
        ]
        monhelpers.write_ndjson(path, events)
        info = sources.analyze_stream("stream", path)
        self.assertEqual(info["turns"], 2)
        self.assertEqual(info["tools"], 2)
        self.assertEqual(len(info["events"]), 4)
        self.assertIsNone(info["error"])
        self.assertFalse(info["stale"])

    def test_analyze_stream_missing_file(self) -> None:
        info = sources.analyze_stream("gone", self.dir / "gone.jsonl")
        self.assertIsNotNone(info["error"])
        self.assertEqual(info["events"], [])

    def test_tail_drops_partial_first_line(self) -> None:
        path = self.dir / "large.jsonl"
        filler = json.dumps({"type": "turn_start", "turnNumber": 1}) + "\n"
        with path.open("wb") as handle:
            handle.write(b"x" * 1000)
            handle.write(b"\n")
            handle.write(filler.encode("utf-8"))
        text = sources.tail_text(path, 100)
        self.assertTrue(text.startswith('{"type"'))
        self.assertEqual(sources.read_jsonl_text(text), [{"type": "turn_start", "turnNumber": 1}])


if __name__ == "__main__":
    unittest.main()
