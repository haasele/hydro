"""Aggregated live activity, interactive agents and the "now" summary."""

from __future__ import annotations

import json
import tempfile
import unittest
from pathlib import Path

import monhelpers
import render
import sources
import streams


def omp_events() -> list[dict]:
    """A small omp excerpt with the real wire shapes."""
    thinking = "Let me read mod.rs and the structure of specs.rs. " * 6
    return [
        {
            "type": "session",
            "version": 3,
            "id": "01a25b2d-5c37-7107-8b5e-00f94a917852",
            "timestamp": "2026-12-09T14:20:29.111Z",
            "cwd": "/work/hydro",
        },
        {"type": "agent_start"},
        {"type": "turn_start"},
        {
            "type": "message_start",
            "message": {
                "role": "custom",
                "customType": "orchestrate-notice",
                "content": "<system-notice>orchestrate</system-notice>",
            },
        },
        {
            "type": "message_end",
            "message": {
                "role": "custom",
                "customType": "orchestrate-notice",
                "content": "<system-notice>orchestrate</system-notice>",
            },
        },
        {"type": "message_start", "message": {"role": "assistant", "content": []}},
        {
            "type": "message_update",
            "assistantMessageEvent": {"type": "thinking_start", "contentIndex": 0},
        },
        *[
            {
                "type": "message_update",
                "assistantMessageEvent": {
                    "type": "thinking_delta",
                    "contentIndex": 0,
                    "delta": thinking[index : index + 20],
                },
            }
            for index in range(0, min(len(thinking), 900), 20)
        ],
        {
            "type": "message_update",
            "assistantMessageEvent": {
                "type": "thinking_end",
                "contentIndex": 0,
                "content": thinking,
            },
        },
        {
            "type": "message_update",
            "assistantMessageEvent": {"type": "text_start", "contentIndex": 1},
        },
        {
            "type": "message_update",
            "assistantMessageEvent": {
                "type": "text_delta",
                "contentIndex": 1,
                "delta": "I'll start by reading the design doc.",
            },
        },
        {
            "type": "message_update",
            "assistantMessageEvent": {
                "type": "text_end",
                "contentIndex": 1,
                "content": "I'll start by reading the design doc.",
            },
        },
        {
            "type": "tool_execution_start",
            "toolCallId": "call_bash_1",
            "toolName": "bash",
            "args": {"command": "git status --short; git branch --show-current"},
        },
        {
            "type": "tool_execution_update",
            "toolCallId": "call_bash_1",
            "toolName": "bash",
            "args": {"command": "git status --short; git branch --show-current"},
            "partialResult": {"content": [{"type": "text", "text": " M x"}]},
        },
        {
            "type": "tool_execution_end",
            "toolCallId": "call_bash_1",
            "toolName": "bash",
            "result": {"content": [{"type": "text", "text": "## main"}]},
            "isError": False,
        },
        {"type": "turn_end", "message": {"role": "assistant", "content": []}},
        {"type": "turn_start"},
        {
            "type": "tool_execution_start",
            "toolCallId": "call_task_1",
            "toolName": "task",
            "args": {
                "context": "shared",
                "tasks": [
                    {"name": "A", "agent": "scout", "task": "map the stdlib imports"},
                    {"name": "B", "agent": "worker", "task": "split specs.rs"},
                    {"name": "C", "agent": "worker", "task": "update mod.rs"},
                ],
            },
        },
        {
            "type": "tool_execution_start",
            "toolCallId": "call_edit_1",
            "toolName": "edit",
            "args": {"file_path": "crates/hydro-ir/src/stdlib/mod.rs"},
        },
        {
            "type": "tool_execution_end",
            "toolCallId": "call_edit_1",
            "toolName": "edit",
            "result": {"content": [{"type": "text", "text": "Edited mod.rs"}]},
            "isError": False,
        },
        {
            "type": "tool_execution_end",
            "toolCallId": "call_task_1",
            "toolName": "task",
            "result": {"content": [{"type": "text", "text": "3 subagents done"}]},
            "isError": True,
        },
        {"type": "turn_end"},
    ]


def cmd_events() -> list[dict]:
    """A small cmd excerpt with the real envelope shapes."""
    return [
        {"type": "event", "event": {"type": "run_start", "sessionId": "5e5bd4dc"}},
        {"type": "event", "event": {"type": "turn_start", "turnNumber": 1}},
        {"type": "event", "event": {"type": "message_start"}},
        {
            "type": "event",
            "event": {"type": "model_request_start", "model": "deepseek/deepseek-v4.1-flash"},
        },
        {"type": "event", "event": {"type": "thinking_start"}},
        *[
            {"type": "event", "event": {"type": "thinking_delta", "delta": "think "}}
            for _ in range(300)
        ],
        {
            "type": "event",
            "event": {
                "type": "thinking_end",
                "text": "Let me start by exploring the design doc and the existing implementation.",
            },
        },
        {"type": "event", "event": {"type": "text_delta", "delta": "I'll start by reading. "}},
        {
            "type": "event",
            "event": {
                "type": "message_end",
                "content": [
                    {"type": "thinking", "thinking": "Let me start..."},
                    {"type": "text", "text": "I'll start by reading the design doc."},
                ],
            },
        },
        {
            "type": "event",
            "event": {
                "type": "tool_queued",
                "toolCallId": "call_01",
                "toolName": "read_file",
                "input": {"file_path": "/work/docs/DESIGN.md"},
            },
        },
        {
            "type": "event",
            "event": {
                "type": "tool_running",
                "toolCallId": "call_01",
                "toolName": "read_file",
            },
        },
        {
            "type": "event",
            "event": {
                "type": "tool_completed",
                "toolCallId": "call_01",
                "toolName": "read_file",
                "result": [{"type": "text", "text": "Read 198 lines"}],
            },
        },
        {
            "type": "event",
            "event": {
                "type": "tool_queued",
                "toolCallId": "call_02",
                "toolName": "edit_file",
                "input": {"file_path": "/work/tools/x.py"},
            },
        },
        {
            "type": "event",
            "event": {
                "type": "tool_update",
                "toolCallId": "call_02",
                "toolName": "edit_file",
                "partial": [{"type": "text", "text": "working"}],
            },
        },
        {
            "type": "event",
            "event": {
                "type": "tool_completed",
                "toolCallId": "call_02",
                "toolName": "edit_file",
                "result": [{"type": "text", "text": "Edited x.py"}],
            },
        },
        {"type": "event", "event": {"type": "turn_end", "turnNumber": 1}},
        {"type": "event", "event": {"type": "run_end", "result": {"finalText": "All done."}}},
        {"type": "result", "subtype": "success", "durationMs": 311948, "finalText": "All done."},
    ]


class OmpAggregationTests(unittest.TestCase):
    """omp streams collapse into meaningful one-liners."""

    def setUp(self) -> None:
        holder = tempfile.TemporaryDirectory(prefix="monitor-omp-")
        self.addCleanup(holder.cleanup)
        self.dir = Path(holder.name)

    def write(self, events: list[dict], name: str = "omp.out.jsonl") -> Path:
        """Write an NDJSON file and return it."""
        return monhelpers.write_ndjson(self.dir / name, events)

    def test_lines_are_aggregated_not_raw_streaming(self) -> None:
        path = self.write(omp_events())
        info = sources.analyze_stream("T010", path)
        joined = "\n".join(info["events"])
        self.assertNotIn("message_update", joined)
        self.assertNotIn("thinking_delta", joined)
        self.assertNotIn("text_delta", joined)
        self.assertEqual(info["harness"], "omp")
        self.assertEqual(info["round"], 0)
        self.assertEqual(info["round_text"], "round 1")
        thinking = [line for line in info["events"] if "thinking:" in line]
        says = [line for line in info["events"] if "says:" in line]
        self.assertEqual(len(thinking), 1)
        self.assertEqual(len(says), 1)
        self.assertIn("I'll start by reading the design doc.", says[0])
        self.assertNotIn("orchestrate notice injected\n", "")
        notices = [line for line in info["events"] if "orchestrate notice" in line]
        self.assertEqual(len(notices), 1)

    def test_thinking_uses_final_content_and_truncates(self) -> None:
        path = self.write(omp_events())
        info = sources.analyze_stream("T010", path)
        line = next(line for line in info["events"] if "thinking:" in line)
        self.assertIn("Let me read mod.rs", line)
        body = line.split("thinking: ", 1)[1]
        self.assertLessEqual(len(body), streams.THINK_LIMIT)
        self.assertNotIn("\n", line)

    def test_tool_lines_have_status_markers(self) -> None:
        path = self.write(omp_events())
        info = sources.analyze_stream("T010", path)
        tools = [line for line in info["events"] if line.split(" ", 1)[1].startswith("tool ")]
        self.assertEqual(len(tools), 3)
        bash = next(line for line in tools if "tool bash" in line)
        self.assertIn("tool bash [ok]", bash)
        self.assertIn("git status --short", bash)
        edit = next(line for line in tools if "tool edit" in line)
        self.assertIn("[ok]", edit)
        task = next(line for line in tools if "tool task" in line)
        self.assertIn("[error]", task)

    def test_header_counters(self) -> None:
        path = self.write(omp_events())
        info = sources.analyze_stream("T010", path)
        self.assertEqual(info["turns"], 2)
        self.assertEqual(info["tool_calls"], 3)
        self.assertEqual(
            info["tools_by_name"],
            [{"name": "bash", "count": 1}, {"name": "task", "count": 1}, {"name": "edit", "count": 1}],
        )
        self.assertEqual(info["subagents_started"], 3)
        self.assertEqual(info["subagents_finished"], 3)
        self.assertEqual(info["files_edited"], 1)
        self.assertFalse(info["stale"])
        self.assertEqual(info["assistant_blocks"], ["I'll start by reading the design doc."])

    def test_task_line_lists_subagents(self) -> None:
        path = self.write(omp_events())
        info = sources.analyze_stream("T010", path)
        line = next(line for line in info["events"] if "tool task" in line)
        self.assertIn("3 subagent(s)", line)
        self.assertIn("scout: map the stdlib imports", line)
        self.assertIn("worker: split specs.rs", line)

    def test_unknown_events_never_crash(self) -> None:
        events = [
            {"type": "mystery", "payload": {"nested": [1, {"text": "deep"}]}},
            {"type": "message_update", "assistantMessageEvent": "not a dict"},
            {"type": "message_update", "assistantMessageEvent": {"type": "odd_delta"}},
            {"type": "tool_execution_end", "toolCallId": "ghost", "toolName": "read"},
            {"type": 7},
            "not a dict",
        ]
        path = self.write(events, "odd.out.jsonl")
        info = sources.analyze_stream("odd", path)
        self.assertIsNone(info["error"])
        self.assertIsInstance(info["events"], list)

    def test_huge_stream_collapses(self) -> None:
        """A 2000-event omp file with thousands of deltas stays short."""
        events: list[dict] = [
            {"type": "session", "id": "abc"},
            {"type": "agent_start"},
        ]
        for block in range(4):
            events.append({"type": "turn_start"})
            events.append(
                {
                    "type": "message_update",
                    "assistantMessageEvent": {"type": "thinking_start"},
                }
            )
            for _ in range(400):
                events.append(
                    {
                        "type": "message_update",
                        "assistantMessageEvent": {
                            "type": "thinking_delta",
                            "delta": "more thinking ",
                        },
                    }
                )
            events.append(
                {
                    "type": "message_update",
                    "assistantMessageEvent": {
                        "type": "thinking_end",
                        "content": "final thought " * 20,
                    },
                }
            )
            events.append(
                {
                    "type": "tool_execution_start",
                    "toolCallId": f"call_{block}",
                    "toolName": "bash",
                    "args": {"command": "cargo fmt --all"},
                }
            )
            events.append(
                {
                    "type": "tool_execution_end",
                    "toolCallId": f"call_{block}",
                    "toolName": "bash",
                    "isError": False,
                }
            )
            events.append({"type": "turn_end"})
        self.assertGreater(len(events), 1600)
        path = self.write(events)
        info = sources.analyze_stream("big", path)
        self.assertLess(len(info["events"]), 20)
        joined = "\n".join(info["events"])
        self.assertNotIn("thinking_delta", joined)
        self.assertNotIn("message_update", joined)
        self.assertLessEqual(
            max(len(line) for line in info["events"]),
            streams.ARGS_LIMIT + 260,
        )

    def test_tail_window_aggregation_drops_partial_first_line(self) -> None:
        filler = json.dumps({"type": "tool_execution_update", "toolName": "bash"})
        lines = [{"type": "session", "id": "old"}]
        for _ in range(2):
            lines.append({"type": "turn_start"})
            lines.append({"type": "turn_end"})
        early = "\n".join(json.dumps(event) for event in lines) + "\n"
        late = "\n".join(
            [
                json.dumps(
                    {
                        "type": "tool_execution_start",
                        "toolCallId": "late",
                        "toolName": "bash",
                        "args": {"command": "echo late"},
                    }
                ),
                json.dumps(
                    {
                        "type": "tool_execution_end",
                        "toolCallId": "late",
                        "toolName": "bash",
                        "isError": False,
                    }
                ),
                json.dumps({"type": "turn_end"}),
            ]
        ) + "\n"
        path = self.dir / "omp.out.jsonl"
        path.write_text(filler * 60000 + early + late, encoding="utf-8")
        info = sources.analyze_stream("big", path)
        self.assertIsNone(info["error"])
        joined = "\n".join(info["events"])
        self.assertIn("echo late", joined)
        self.assertNotIn("thinking_delta", joined)


class CmdAggregationTests(unittest.TestCase):
    """cmd envelopes aggregate the same way."""

    def setUp(self) -> None:
        holder = tempfile.TemporaryDirectory(prefix="monitor-cmd-")
        self.addCleanup(holder.cleanup)
        self.dir = Path(holder.name)

    def write(self, events: list[dict]) -> Path:
        """Write an NDJSON file and return it."""
        return monhelpers.write_ndjson(self.dir / "cmd.out.jsonl", events)

    def test_cmd_events_aggregate(self) -> None:
        path = self.write(cmd_events())
        info = sources.analyze_stream("T003", path)
        joined = "\n".join(info["events"])
        self.assertNotIn("thinking_delta", joined)
        self.assertNotIn("text_delta", joined)
        self.assertNotIn("tool_queued", joined)
        self.assertEqual(info["harness"], "cmd")
        self.assertEqual(info["turns"], 1)
        self.assertEqual(info["tool_calls"], 2)
        self.assertEqual(info["files_edited"], 1)
        self.assertEqual(info["subagents_started"], 0)
        self.assertIn("model: deepseek/deepseek-v4.1-flash", joined)
        self.assertIn("tool read_file [ok]", joined)
        self.assertIn("Read 198 lines", joined)
        self.assertIn("tool edit_file [ok]", joined)
        self.assertIn("says: I'll start by reading the design doc.", joined)
        self.assertIn("run finished", joined)
        self.assertEqual(info["assistant_blocks"], ["I'll start by reading the design doc."])

    def test_cmd_final_result_line(self) -> None:
        path = self.write([{"type": "result", "subtype": "success", "durationMs": 1000, "finalText": "Done."}])
        info = sources.analyze_stream("r", path)
        self.assertTrue(info["final"])
        self.assertIn("result success: Done.", info["events"][-1])

    def test_duplicate_envelope_start_is_not_double_counted(self) -> None:
        events = [
            {
                "type": "event",
                "event": {
                    "type": "tool_queued",
                    "toolCallId": "c1",
                    "toolName": "read_file",
                    "input": {"file_path": "a"},
                },
            },
            {
                "type": "event",
                "event": {
                    "type": "tool_running",
                    "toolCallId": "c1",
                    "toolName": "read_file",
                },
            },
        ]
        info = sources.analyze_stream("d", self.write(events))
        self.assertEqual(info["tool_calls"], 1)


class NowSummaryTests(unittest.TestCase):
    """The top-of-page one-liner describes every running dispatcher task."""

    def test_build_now_uses_last_aggregated_line(self) -> None:
        running = [{"id": "T010", "status": "running", "stream": "/x/omp.out.jsonl"}]
        records = [
            {
                "task": "T010",
                "harness": "omp",
                "round_text": "round 1",
                "elapsed": "12m00s",
                "last_line": "#7 tool bash [ok]: cargo fmt",
            }
        ]
        now = sources.build_now(running, records)
        self.assertEqual(len(now), 1)
        self.assertEqual(now[0]["task"], "T010")
        self.assertEqual(now[0]["harness"], "omp")
        self.assertEqual(now[0]["round_text"], "round 1")
        self.assertEqual(now[0]["elapsed"], "12m00s")
        self.assertEqual(now[0]["line"], "#7 tool bash [ok]: cargo fmt")

    def test_build_now_without_stream(self) -> None:
        now = sources.build_now([{"id": "T020", "status": "running"}], [])
        self.assertEqual(now[0]["line"], "no harness output yet")

    def test_render_text_has_now_section(self) -> None:
        state = {
            "repo": "/repo",
            "generated": "now",
            "now": [
                {
                    "task": "T010",
                    "harness": "omp",
                    "round_text": "round 1",
                    "elapsed": "12m00s",
                    "line": "#7 tool bash [ok]: cargo fmt",
                }
            ],
            "alerts": [],
            "agents": {"available": True, "processes": [], "tools": {}},
            "tasks": {"available": True, "results": [], "running": [], "ledger": []},
            "streams": [],
            "git": {"ok": False},
            "official": {"available": False},
            "system": {},
        }
        text = render.render_text(state)
        self.assertIn("== NOW", text)
        self.assertIn("T010 (omp, round 1, 12m00s): #7 tool bash [ok]: cargo fmt", text)
        page = render.render_page(state)
        self.assertIn('id="now"', page)
        self.assertIn("T010", page)
        self.assertIn("tool bash [ok]: cargo fmt", page)


class StreamCardTests(unittest.TestCase):
    """Stream cards carry the header statistics and escaped assistant text."""

    def make_state(self, blocks: list[str]) -> dict:
        """Build a state with one fully populated stream."""
        return {
            "repo": "/repo",
            "generated": "now",
            "now": [],
            "alerts": [],
            "agents": {"available": True, "processes": [], "tools": {}},
            "tasks": {"available": True, "results": [], "running": [], "ledger": []},
            "streams": [
                {
                    "name": "T010",
                    "task": "T010",
                    "harness": "omp",
                    "round_text": "round 1",
                    "turns": 4,
                    "tool_calls": 7,
                    "tools_by_name": [
                        {"name": "bash", "count": 5},
                        {"name": "edit", "count": 2},
                    ],
                    "subagents_started": 3,
                    "subagents_finished": 1,
                    "files_edited": 2,
                    "elapsed": "12m00s",
                    "silent_text": "3s",
                    "silent_seconds": 3,
                    "stale": False,
                    "events": ["#1 tool bash [ok]: git status", "#2 says: hello"],
                    "assistant_blocks": blocks,
                    "error": None,
                }
            ],
            "git": {"ok": False},
            "official": {"available": False},
            "system": {},
        }

    def test_header_shows_all_counters(self) -> None:
        page = render.render_page(self.make_state(["hello"]))
        self.assertIn("tool calls 7 (bash 5 · edit 2)", page)
        self.assertIn("subagents 3 started / 1 finished", page)
        self.assertIn("files edited 2", page)
        self.assertIn("elapsed 12m00s", page)
        self.assertIn("turns 4", page)
        self.assertIn("round 1", page)

    def test_assistant_blocks_are_collapsible_and_escaped(self) -> None:
        page = render.render_page(self.make_state([monhelpers.MALICIOUS]))
        self.assertIn("<details class=\"blocks\">", page)
        self.assertNotIn(monhelpers.MALICIOUS, page)
        self.assertIn("&lt;script&gt;alert(1)&lt;/script&gt;", page)

    def test_last_three_blocks_are_kept(self) -> None:
        info = streams.aggregate(
            [
                {"type": "message_update", "assistantMessageEvent": {"type": "text_start"}},
                {"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "delta": "one"}},
                {"type": "message_update", "assistantMessageEvent": {"type": "text_end", "content": "one"}},
                {"type": "message_update", "assistantMessageEvent": {"type": "text_start"}},
                {"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "delta": "two"}},
                {"type": "message_update", "assistantMessageEvent": {"type": "text_end", "content": "two"}},
                {"type": "message_update", "assistantMessageEvent": {"type": "text_start"}},
                {"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "delta": "three"}},
                {"type": "message_update", "assistantMessageEvent": {"type": "text_end", "content": "three"}},
                {"type": "message_update", "assistantMessageEvent": {"type": "text_start"}},
                {"type": "message_update", "assistantMessageEvent": {"type": "text_delta", "delta": "four"}},
                {"type": "message_update", "assistantMessageEvent": {"type": "text_end", "content": "four"}},
            ]
        )
        self.assertEqual(info["assistant_blocks"], ["two", "three", "four"])

    def test_stale_stream_is_red(self) -> None:
        state = self.make_state([])
        state["streams"][0]["stale"] = True
        state["streams"][0]["silent_text"] = "11m00s"
        page = render.render_page(state)
        self.assertIn("age stale", page)
        text = render.render_text(state)
        self.assertIn("SILENT > 10 MIN", text)


class InteractiveAgentTests(unittest.TestCase):
    """Interactive harness processes show transcripts instead of <no prompt>."""

    def setUp(self) -> None:
        self.repo = monhelpers.make_repo(self)
        holder = tempfile.TemporaryDirectory(prefix="monitor-home-")
        self.addCleanup(holder.cleanup)
        self.home = Path(holder.name)
        self.projects = self.home / ".commandcode" / "projects"
        self.sessions = self.home / ".commandcode" / "session-messages"
        self.omp_base = self.home / ".omp" / "agent" / "sessions"
        self.projects.mkdir(parents=True)
        self.sessions.mkdir(parents=True)
        self.omp_base.mkdir(parents=True)
        self.old_projects = sources.COMMANDCODE_PROJECTS
        self.old_sessions = sources.COMMANDCODE_SESSIONS
        self.old_omp = sources.OMP_SESSIONS
        sources.COMMANDCODE_PROJECTS = self.projects
        sources.COMMANDCODE_SESSIONS = self.sessions
        sources.OMP_SESSIONS = self.omp_base
        self.addCleanup(self._restore)

    def _restore(self) -> None:
        sources.COMMANDCODE_PROJECTS = self.old_projects
        sources.COMMANDCODE_SESSIONS = self.old_sessions
        sources.OMP_SESSIONS = self.old_omp

    def project_dir(self) -> Path:
        """Create and return the Command Code project directory."""
        slug = str(self.repo.resolve()).replace("/", "-").lstrip("-").lower()
        path = self.projects / slug
        path.mkdir(parents=True)
        return path

    def test_interactive_cmd_uses_session_transcript(self) -> None:
        directory = self.project_dir()
        session_id = "a4fd9102-5ad1-4405-8fa9-dece06d19188"
        monhelpers.write_json(directory / f"{session_id}.meta.json", {"model": "x"})
        monhelpers.write_ndjson(
            directory / f"{session_id}.checkpoints.jsonl",
            [
                {
                    "id": "1",
                    "messageId": "1",
                    "turnNumber": 1,
                    "createdAt": "2026-12-09T14:22:11.560Z",
                    "prompt": "Improve tools/orch/monitor/ (spec: tools/orch/tasks/T001-monitor.md)",
                    "messageCount": 0,
                    "files": [],
                }
            ],
        )
        monhelpers.write_json(
            self.sessions / "endpoint.json",
            {
                "pid": 4242,
                "sessionId": session_id,
                "name": "hydro-ef4c",
                "state": "idle",
            },
        )
        processes: list[dict] = []
        sources._record_process(
            ["command-code"],
            4242,
            120.0,
            processes,
            {"cargo": {"count": 0, "longest": None}},
            [self.repo.resolve()],
            self.repo,
            str(self.repo),
        )
        self.assertEqual(len(processes), 1)
        record = processes[0]
        self.assertEqual(record["harness"], "cmd (interactive)")
        self.assertIsNone(record["prompt"])
        self.assertEqual(record["session"], "hydro-ef4c")
        self.assertIn("Improve tools/orch/monitor/", record["transcript_prompt"])
        self.assertIsNotNone(record["transcript_age"])

    def test_print_session_keeps_prompt(self) -> None:
        processes: list[dict] = []
        sources._record_process(
            ["command-code", "-p", "fix the parser"],
            4243,
            10.0,
            processes,
            {"cargo": {"count": 0, "longest": None}},
            [self.repo.resolve()],
            self.repo,
            str(self.repo),
        )
        self.assertEqual(processes[0]["harness"], "cmd")
        self.assertFalse(processes[0]["interactive"])
        self.assertEqual(processes[0]["prompt"], "fix the parser")

    def test_omp_interactive_uses_session_title_and_user_message(self) -> None:
        slug = str(self.repo.resolve()).replace("/", "-")
        directory = self.omp_base / slug
        directory.mkdir(parents=True)
        monhelpers.write_ndjson(
            directory / "2026-12-09T09-34-12-384Z_01a25a27.jsonl",
            [
                {"type": "title", "v": 1, "title": "AOT: Fix build errors"},
                {"type": "session", "version": 3, "id": "01a25a27"},
                {
                    "type": "message",
                    "message": {
                        "role": "user",
                        "content": [{"type": "text", "text": "commit and push the changes"}],
                    },
                },
            ],
        )
        processes: list[dict] = []
        sources._record_process(
            ["omp"],
            4244,
            60.0,
            processes,
            {"cargo": {"count": 0, "longest": None}},
            [self.repo.resolve()],
            self.repo,
            str(self.repo),
        )
        self.assertEqual(processes[0]["harness"], "omp (interactive)")
        self.assertEqual(processes[0]["session"], "AOT: Fix build errors")
        self.assertEqual(processes[0]["transcript_prompt"], "commit and push the changes")

    def test_interactive_rows_render_transcript_text(self) -> None:
        state = {
            "repo": str(self.repo),
            "generated": "now",
            "now": [],
            "alerts": [],
            "agents": {
                "available": True,
                "processes": [
                    {
                        "pid": 4242,
                        "harness": "cmd (interactive)",
                        "interactive": True,
                        "elapsed": "2m00s",
                        "cwd": ".",
                        "prompt": None,
                        "session": "hydro-ef4c",
                        "transcript_prompt": "Improve the monitor",
                        "transcript_age": "2m00s",
                    }
                ],
                "tools": {},
            },
            "tasks": {"available": False},
            "streams": [],
            "git": {"ok": False},
            "official": {"available": False},
            "system": {},
        }
        text = render.render_text(state)
        self.assertIn("cmd (interactive)", text)
        self.assertIn("last user message: Improve the monitor", text)
        self.assertIn("2m00s", text)
        page = render.render_page(state)
        self.assertIn("cmd (interactive)", page)
        self.assertIn("last user message: Improve the monitor", page)
        self.assertIn("session", page)

    def test_prompt_text_falls_back_to_session_name(self) -> None:
        text = render._prompt_text(
            {
                "interactive": True,
                "prompt": None,
                "session": "hydro-ef4c",
                "transcript_prompt": None,
                "transcript_age": "3h00m",
            }
        )
        self.assertIn("hydro-ef4c", text)
        self.assertIn("no readable transcript", text)


class StateCollectionTests(unittest.TestCase):
    """collect() carries the new 'now' list and aggregated streams."""

    def test_collect_includes_now(self) -> None:
        repo = monhelpers.make_repo(self)
        monhelpers.build_fake_tree(repo)
        state = sources.collect(repo, [])
        self.assertIn("now", state)
        self.assertEqual(len(state["now"]), 1)
        self.assertEqual(state["now"][0]["task"], "T003")
        self.assertEqual(state["now"][0]["harness"], "cmd")
        self.assertTrue(state["now"][0]["line"])
        self.assertNotIn("message_update", state["now"][0]["line"])
        stream = state["streams"][0]
        self.assertIn("tool bash [ok]", "\n".join(stream["events"]))
        self.assertEqual(stream["turns"], 1)
        self.assertEqual(stream["tool_calls"], 2)


if __name__ == "__main__":
    unittest.main()
