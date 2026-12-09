"""Aggregate harness NDJSON events into short, meaningful activity lines.

Two wire formats are understood:

- ``omp --mode json``: top-level event types (``session``, ``turn_start``,
  ``message_start``/``message_end``, ``message_update`` carrying an
  ``assistantMessageEvent``, ``tool_execution_*``).
- ``cmd --output-format json``: ``{"type": "event", "event": {...}}``
  envelopes (unwrapped by ``sources.normalize_event``) plus a final
  ``{"type": "result", ...}`` line.

Streaming deltas are collapsed: one line per thinking block, one per assistant
text block and one per tool execution. Anything unknown is counted and
ignored, never raised.
"""

from __future__ import annotations

import datetime
import json
import re
from collections import Counter

TEXT_LIMIT = 140
THINK_LIMIT = 120
ARGS_LIMIT = 120
RESULT_LIMIT = 100
SUBAGENT_LIMIT = 200
# Tool output of these tools is command output, not a result worth showing;
# only the (already truncated) command itself belongs in the activity list.
NO_RESULT_PREVIEW = {"bash", "shell", "wait"}

EDIT_TOOLS = {"edit", "write", "edit_file", "write_file", "apply_patch", "multiedit"}
PATH_KEYS = ("file_path", "path", "filePath", "target_path", "targetPath")
SAY_RENDER_PREFIX = "says: "
THINK_RENDER_PREFIX = "thinking: "
CUSTOM_LABELS = {
    "orchestrate-notice": "orchestrate notice injected",
    "async-result": "async result delivered",
    "session_activation": "session activated",
}

_FIX_SUFFIX = re.compile(r"\.fix(\d+)\.out\.jsonl$")


def fix_round(name: str) -> int | None:
    """Return the fix round encoded in a harness output file name."""
    match = _FIX_SUFFIX.search(name)
    if match:
        return int(match.group(1))
    return 0 if ".out.jsonl" in name else None


def one_line(text: object, limit: int) -> str:
    """Collapse whitespace and truncate one line of untrusted text."""
    collapsed = " ".join(str(text).split())
    return collapsed[:limit]


def iso_epoch(value: object) -> float | None:
    """Parse an ISO 8601 timestamp into epoch seconds, or None."""
    if not isinstance(value, str) or not value:
        return None
    text = value.strip()
    if text.endswith("Z"):
        text = text[:-1] + "+00:00"
    try:
        stamp = datetime.datetime.fromisoformat(text)
        return stamp.timestamp()
    except ValueError:
        return None


def flatten_text(value: object, depth: int = 0) -> str:
    """Extract readable text from an arbitrary message payload."""
    if depth > 4 or value is None:
        return ""
    if isinstance(value, str):
        return value
    if isinstance(value, dict):
        if isinstance(value.get("text"), str):
            return value["text"]
        if isinstance(value.get("content"), str):
            return value["content"]
        for key in ("content", "delta", "message"):
            if key in value:
                text = flatten_text(value[key], depth + 1)
                if text:
                    return text
        return ""
    if isinstance(value, list):
        pieces = [flatten_text(item, depth + 1) for item in value]
        return " ".join(piece for piece in pieces if piece)
    return ""


def message_text(message: object) -> str:
    """Return the joined text blocks of a message object."""
    if not isinstance(message, dict):
        return ""
    content = message.get("content")
    if isinstance(content, str):
        return content
    if isinstance(content, list):
        pieces = []
        for block in content:
            if isinstance(block, dict) and block.get("type") == "text":
                text = flatten_text(block.get("text"))
                if text:
                    pieces.append(text)
        return " ".join(pieces)
    return flatten_text(content)


def args_preview(tool_name: str, args: object) -> str:
    """Render the first useful argument of a tool call as one short line."""
    if not isinstance(args, dict):
        return one_line(flatten_text(args), ARGS_LIMIT)
    for key in ("command", "cmd", "file_path", "path", "pattern", "query", "prompt"):
        value = args.get(key)
        if isinstance(value, str) and value.strip():
            return one_line(value, ARGS_LIMIT)
    description = args.get("description")
    if isinstance(description, str) and description.strip():
        return one_line(description, ARGS_LIMIT)
    for value in args.values():
        text = one_line(flatten_text(value), ARGS_LIMIT)
        if text:
            return text
    return ""


def result_preview(result: object) -> str:
    """Render the first text block of a tool result as one short line."""
    if isinstance(result, list):
        for block in result:
            if isinstance(block, dict):
                text = flatten_text(block.get("text"))
                if text:
                    return one_line(text, RESULT_LIMIT)
        return ""
    if isinstance(result, dict):
        for key in ("content", "text", "result", "output", "message"):
            text = flatten_text(result.get(key))
            if text:
                return one_line(text, RESULT_LIMIT)
    return one_line(flatten_text(result), RESULT_LIMIT)


def tool_result_preview(name: str, result: object) -> str:
    """Return the result preview to show for one tool call.

    ``bash`` output is arbitrarily long and noisy (the T010 stream carries
    tens of megabytes of tool output), so its command line is already the
    whole story: no result text is shown for it.
    """
    if name in NO_RESULT_PREVIEW:
        return ""
    if name == "task":
        return _task_result_preview(result)
    return result_preview(result)


def _task_result_preview(result: object) -> str:
    """Summarize a ``task`` tool result by its per-subagent outcome lines."""
    text = ""
    if isinstance(result, dict):
        text = flatten_text(result.get("content")) or flatten_text(result.get("text"))
    else:
        text = flatten_text(result)
    lines = [line.strip() for line in text.splitlines() if line.strip()]
    if not lines:
        return ""
    interesting = [
        line
        for line in lines
        if line.startswith(("Subagent", "subagent", "agent ", "done", "error", "failed"))
    ]
    chosen = interesting[:3] or lines[:2]
    return one_line(" | ".join(chosen), RESULT_LIMIT)


def edited_paths(name: str, args: object) -> list[str]:
    """Return file paths mentioned by an edit/write tool invocation."""
    if name not in EDIT_TOOLS or not isinstance(args, dict):
        return []
    found: list[str] = []
    for key in PATH_KEYS:
        value = args.get(key)
        if isinstance(value, str) and value:
            found.append(value)
    files = args.get("files")
    if isinstance(files, list):
        for item in files:
            if isinstance(item, dict):
                value = item.get("path") or item.get("file_path")
                if isinstance(value, str) and value:
                    found.append(value)
    return found


def subagent_labels(name: str, args: object) -> list[str]:
    """Return short labels for the subagents dispatched by one tool call."""
    if not isinstance(args, dict):
        return []
    labels: list[str] = []
    if name == "task":
        items = args.get("tasks")
        if isinstance(items, list):
            for item in items:
                if not isinstance(item, dict):
                    continue
                label = item.get("agent") or "agent"
                body = item.get("task")
                if body is None and isinstance(item.get("steps"), list):
                    body = " / ".join(str(step) for step in item["steps"][:2])
                name_part = item.get("name")
                text = one_line(f"{label}: {body}" if body else str(name_part or label), 60)
                labels.append(text)
        else:
            body = args.get("task") or args.get("name")
            if isinstance(body, str) and body:
                labels.append(one_line(f"{args.get('agent') or 'agent'}: {body}", 60))
    elif name == "agent":
        label = args.get("subagent_type") or "general"
        body = args.get("description") or args.get("prompt")
        labels.append(one_line(f"{label}: {body}" if body else str(label), 60))
    return labels


KNOWN_HARNESSES = {"omp", "cmd", "commandcode", "command-code", "opencode"}


def detect_harness(path: object, events: list[dict]) -> str:
    """Infer the harness from a stream file name, falling back to event shape."""
    name = getattr(path, "name", "")
    if not isinstance(name, str):
        name = str(path)
    head = name.split(".out.jsonl")[0].split(".")[0] if name else ""
    if head in KNOWN_HARNESSES:
        return "cmd" if head in ("commandcode", "command-code") else head
    for event in events:
        if isinstance(event.get("assistantMessageEvent"), dict):
            return "omp"
        if event.get("type") == "event" and isinstance(event.get("event"), dict):
            return "cmd"
        if event.get("type") in ("run_start", "run_end", "model_request_start"):
            return "cmd"
    return "n/a"


class StreamAggregator:
    """Fold one harness event list into a compact activity list."""

    def __init__(self) -> None:
        self.lines: list[dict] = []
        self.turns = 0
        self.turn = 0
        self.tool_ids: dict[str, dict] = {}
        self.anonymous_tools = 0
        self.tool_counts: Counter[str] = Counter()
        self.subagents_started = 0
        self.subagents_finished = 0
        self.files: set[str] = set()
        self.assistant_blocks: list[str] = []
        self.event_count = 0
        self.final = False
        self.duration_ms: float | None = None
        self.sample: list[dict] = []
        self._text: list[str] = []
        self._thinking: list[str] = []
        self._message_has_text = False
        self._message_texts: list[str] = []
        self._model = None
        self._custom_seen: set[str] = set()

    def emit(self, kind: str, text: str, status: dict | None = None) -> dict:
        """Append one aggregated line and return it."""
        line = {"index": len(self.lines) + 1, "kind": kind, "text": text}
        if status is not None:
            line.update(status)
        self.lines.append(line)
        return line

    def flush_thinking(self, final: object = None) -> None:
        """Emit one line for the current thinking block."""
        content = flatten_text(final) if final is not None else "".join(self._thinking)
        self._thinking = []
        text = one_line(content, THINK_LIMIT)
        if text:
            self.emit("thinking", THINK_RENDER_PREFIX + text)

    def flush_text(self, final: object = None) -> None:
        """Emit one line for the current assistant text block."""
        content = flatten_text(final) if final is not None else "".join(self._text)
        self._text = []
        stripped = " ".join(content.split())
        if not stripped:
            return
        self.emit("says", SAY_RENDER_PREFIX + one_line(stripped, TEXT_LIMIT))
        self.assistant_blocks.append(stripped)
        self._message_texts.append(stripped)
        self._message_has_text = True

    def feed(self, event: dict) -> None:
        """Consume one normalized event; tolerate every unknown shape."""
        if not isinstance(event, dict):
            return
        self.event_count += 1
        if len(self.sample) < 20:
            self.sample.append(event)
        etype = event.get("type")
        if not isinstance(etype, str):
            return
        handler = getattr(self, f"_on_{etype}", None)
        if handler is not None:
            handler(event)

    def _on_session(self, event: dict) -> None:
        identifier = str(event.get("id") or "")[:8]
        cwd = one_line(event.get("cwd") or "", 80)
        parts = ["session", identifier] if identifier else ["session"]
        if cwd:
            parts.append(f"({cwd})")
        self.emit("session", " ".join(parts))

    def _on_agent_start(self, event: dict) -> None:
        self.emit("agent", "agent started")

    def _on_agent_end(self, event: dict) -> None:
        self.final = True
        statement = one_line(event.get("stopReason") or "", 60)
        self.emit("agent", f"agent finished{': ' + statement if statement else ''}")

    def _on_run_start(self, event: dict) -> None:
        session = str(event.get("sessionId") or "")[:8]
        self.emit("session", f"run started ({session})" if session else "run started")

    def _record_duration(self, value: object) -> None:
        """Remember a millisecond duration when the harness reports one."""
        if isinstance(value, (int, float)) and not isinstance(value, bool):
            self.duration_ms = float(value)

    def _on_run_end(self, event: dict) -> None:
        result = event.get("result")
        final = ""
        if isinstance(result, dict):
            final = one_line(result.get("finalText") or "", TEXT_LIMIT)
            self._record_duration(result.get("durationMs"))
        self._record_duration(event.get("durationMs"))
        self.final = True
        self.emit("result", f"run finished {final}".strip())

    def _on_result(self, event: dict) -> None:
        subtype = one_line(event.get("subtype") or event.get("stopReason") or "", 40)
        final = one_line(event.get("finalText") or "", TEXT_LIMIT)
        self._record_duration(event.get("durationMs"))
        parts = ["result"]
        if subtype:
            parts.append(subtype)
        text = " ".join(parts) + (f": {final}" if final else "")
        if not self.final:
            self.final = True
            self.emit("result", text)

    def _on_turn_start(self, event: dict) -> None:
        number = event.get("turnNumber")
        if isinstance(number, int) and not isinstance(number, bool):
            self.turn = max(self.turn, number)
        else:
            self.turn += 1
        self.turns += 1
        self.flush_text()
        self.flush_thinking()
        self.emit("turn", f"turn {self.turn} started")

    def _on_turn_end(self, event: dict) -> None:
        number = event.get("turnNumber")
        if isinstance(number, int) and not isinstance(number, bool):
            self.turn = max(self.turn, number)
        self.flush_text()
        self.flush_thinking()
        if self.turn:
            self.emit("turn", f"turn {self.turn} ended")
        else:
            self.emit("turn", "turn ended (window starts mid-turn)")

    def _notice(self, message: dict) -> None:
        """Emit a custom message notice once per kind."""
        role = message.get("role")
        if role != "custom":
            return
        custom = message.get("customType")
        if not isinstance(custom, str) or not custom:
            return
        key = f"custom:{custom}"
        if key in self._custom_seen:
            return
        self._custom_seen.add(key)
        label = CUSTOM_LABELS.get(custom)
        self.emit("custom", label or f"custom message: {one_line(custom, 60)}")

    def _user_notice(self, message: dict) -> None:
        """Emit the first line of a user message once per message."""
        if message.get("role") != "user":
            return
        key = str(message.get("timestamp") or id(message))
        if f"user:{key}" in self._custom_seen:
            return
        self._custom_seen.add(f"user:{key}")
        text = one_line(message_text(message), TEXT_LIMIT)
        if text:
            self.emit("user", f"user: {text}")

    def _on_message_start(self, event: dict) -> None:
        self._message_has_text = False
        self._message_texts = []
        message = event.get("message")
        if isinstance(message, dict):
            self._notice(message)
            self._user_notice(message)

    def _on_message_end(self, event: dict) -> None:
        message = event.get("message")
        self.flush_thinking()
        assistant_text = ""
        if isinstance(message, dict) and message.get("role") == "assistant":
            assistant_text = message_text(message)
        elif message is None and isinstance(event.get("content"), list):
            assistant_text = message_text(event)
        if assistant_text.strip():
            full = " ".join(assistant_text.split())
            self._text = []
            already = " ".join(self._message_texts)
            if not already:
                self.flush_text(full)
            elif already != full:
                self.assistant_blocks.append(full)
        else:
            self.flush_text()
        if not isinstance(message, dict):
            return
        self._notice(message)
        self._user_notice(message)

    def _on_message_update(self, event: dict) -> None:
        update = event.get("assistantMessageEvent")
        if not isinstance(update, dict):
            return
        kind = update.get("type")
        if kind == "thinking_start":
            self.flush_text()
            self.flush_thinking()
        elif kind == "thinking_delta":
            delta = update.get("delta")
            if isinstance(delta, str):
                self._thinking.append(delta)
        elif kind == "thinking_end":
            content = update.get("content")
            if content is None:
                content = update.get("text")
            self.flush_thinking(content)
        elif kind == "text_start":
            self.flush_thinking()
            self.flush_text()
        elif kind == "text_delta":
            delta = update.get("delta")
            if isinstance(delta, str):
                self._text.append(delta)
        elif kind == "text_end":
            content = update.get("content")
            if content is None:
                content = update.get("text")
            self.flush_text(content)
        elif kind == "toolcall_end":
            call = update.get("toolCall")
            if isinstance(call, dict):
                self._start_tool(
                    str(call.get("id") or ""),
                    str(call.get("name") or "tool"),
                    call.get("arguments"),
                )

    def _on_thinking_start(self, event: dict) -> None:
        self.flush_text()
        self.flush_thinking()

    def _on_thinking_delta(self, event: dict) -> None:
        delta = event.get("delta")
        if isinstance(delta, str):
            self._thinking.append(delta)

    def _on_thinking_end(self, event: dict) -> None:
        content = event.get("text")
        if content is None:
            content = event.get("content")
        self.flush_thinking(content)

    def _on_text_delta(self, event: dict) -> None:
        delta = event.get("delta")
        if isinstance(delta, str):
            self._text.append(delta)

    def _start_tool(self, call_id: str, name: str, args: object) -> dict | None:
        """Register one tool execution and emit its running line."""
        if call_id:
            existing = self.tool_ids.get(call_id)
            if existing is not None:
                return existing
        line = self.emit(
            "tool",
            "",
            {"status": "running", "tool": name, "args": args_preview(name, args)},
        )
        entry = {"line": line, "tool": name, "subagents": 0, "call_id": call_id}
        labels = subagent_labels(name, args)
        if labels:
            entry["subagents"] = len(labels)
            self.subagents_started += len(labels)
            line["detail"] = (
                f"{len(labels)} subagent(s): " + one_line(" | ".join(labels), SUBAGENT_LIMIT)
            )
        for path in edited_paths(name, args):
            self.files.add(path)
        self.tool_counts[name] += 1
        if call_id:
            self.tool_ids[call_id] = entry
        else:
            self.anonymous_tools += 1
            self.tool_ids[f"anon:{self.anonymous_tools}"] = entry
        return entry

    def _finish_tool(self, call_id: str, name: str, result: object, failed: bool) -> None:
        """Mark a tool execution finished and attach a short result preview."""
        entry = None
        if call_id:
            entry = self.tool_ids.get(call_id)
        if entry is None:
            entry = self._last_running(name)
        if entry is None:
            entry = self._start_tool("", name, {})
        if entry is None:
            return
        line = entry["line"]
        if line.get("status") == "running":
            line["status"] = "error" if failed else "ok"
            if entry["subagents"]:
                self.subagents_finished += entry["subagents"]
        preview = tool_result_preview(entry["tool"], result)
        if preview and not line.get("result"):
            line["result"] = preview

    def _last_running(self, name: str) -> dict | None:
        """Return the most recent still-running entry for a tool name."""
        for entry in reversed(list(self.tool_ids.values())):
            if entry["tool"] == name and entry["line"].get("status") == "running":
                return entry
        return None

    def _on_tool_execution_start(self, event: dict) -> None:
        call_id = event.get("toolCallId")
        name = event.get("toolName")
        if isinstance(name, str) and name:
            self._start_tool(str(call_id or ""), name, event.get("args"))

    def _on_tool_execution_end(self, event: dict) -> None:
        call_id = str(event.get("toolCallId") or "")
        name = event.get("toolName")
        if not isinstance(name, str) or not name:
            name = "tool"
        failed = bool(event.get("isError")) or bool(event.get("error"))
        self._finish_tool(call_id, name, event.get("result"), failed)

    def _on_tool_queued(self, event: dict) -> None:
        name = event.get("toolName")
        if isinstance(name, str) and name:
            self._start_tool(
                str(event.get("toolCallId") or ""), name, event.get("input")
            )

    def _on_tool_running(self, event: dict) -> None:
        call_id = str(event.get("toolCallId") or "")
        name = event.get("toolName")
        if not isinstance(name, str) or not name:
            return
        entry = self.tool_ids.get(call_id) if call_id else None
        if entry is None:
            self._start_tool(call_id, name, {})
        elif entry["line"].get("status") != "running":
            entry["line"]["status"] = "running"

    def _on_tool_completed(self, event: dict) -> None:
        name = event.get("toolName")
        if not isinstance(name, str) or not name:
            name = "tool"
        failed = bool(event.get("isError")) or bool(event.get("error"))
        self._finish_tool(
            str(event.get("toolCallId") or ""), name, event.get("result"), failed
        )

    def _on_model_request_start(self, event: dict) -> None:
        model = event.get("model")
        if isinstance(model, str) and model and model != self._model:
            self._model = model
            self.emit("model", f"model: {one_line(model, 60)}")

    def _on_model_request_end(self, event: dict) -> None:
        call_id = event  # noqa: F841 - kept for symmetry; no extra line wanted

    def _on_tool_use(self, event: dict) -> None:
        call_id = event.get("toolCallId") or event.get("id")
        name = event.get("toolName") or event.get("name")
        if isinstance(name, str) and name:
            self._start_tool(str(call_id or ""), name, event.get("input") or event.get("args"))

    def _on_tool_call(self, event: dict) -> None:
        call_id = event.get("toolCallId") or event.get("id")
        name = event.get("toolName") or event.get("name")
        if isinstance(name, str) and name:
            self._start_tool(str(call_id or ""), name, event.get("args") or event.get("input"))

    def result(self) -> dict:
        """Return the counters and the rendered activity lines.

        The method is non-destructive: an incremental reader calls it after
        every poll, so pending streaming text is rendered as a preview but
        stays buffered until the stream's own end event flushes it.
        """
        rendered = [render_line(line) for line in self.lines]
        pending_blocks: list[str] = []
        if self._thinking:
            text = one_line("".join(self._thinking), THINK_LIMIT)
            if text:
                rendered.append(f"#{len(rendered) + 1} {THINK_RENDER_PREFIX}{text}")
        if self._text:
            text = " ".join("".join(self._text).split())
            if text:
                rendered.append(f"#{len(rendered) + 1} {SAY_RENDER_PREFIX}{one_line(text, TEXT_LIMIT)}")
                pending_blocks.append(text)
        tools = [
            {"name": name, "count": count}
            for name, count in self.tool_counts.most_common()
        ]
        blocks = (self.assistant_blocks + pending_blocks)[-3:]
        return {
            "turns": max(self.turns, self.turn),
            "tool_calls": sum(self.tool_counts.values()),
            "tools_by_name": tools,
            "subagents_started": self.subagents_started,
            "subagents_finished": self.subagents_finished,
            "files_edited": len(self.files),
            "events": rendered,
            "line_count": len(rendered),
            "assistant_blocks": blocks,
            "event_count": self.event_count,
            "duration_ms": self.duration_ms,
            "last_line": rendered[-1] if rendered else None,
            "final": self.final,
            "sample": self.sample,
        }


def render_line(line: dict) -> str:
    """Render one aggregated line dict as '#' index plus plain text."""
    kind = line.get("kind")
    if kind == "tool":
        status = line.get("status") or "running"
        text = f"tool {line.get('tool') or '?'} [{status}]"
        if line.get("args"):
            text += f": {line['args']}"
        if line.get("detail"):
            text += f" ({line['detail']})"
        if line.get("result"):
            text += f" -> {line['result']}"
    else:
        text = line.get("text") or ""
    return f"#{line.get('index')} {text}"


def aggregate(events: list[dict]) -> dict:
    """Aggregate normalized events into counters and one short line each."""
    folder = StreamAggregator()
    for event in events:
        folder.feed(event)
    folder.flush_text()
    folder.flush_thinking()
    return folder.result()
