"""Text and self-contained HTML rendering for the orchestration monitor."""

from __future__ import annotations

import html
import re

OK_STATES = {"pass", "green", "hydro_pass", "ok"}
BAD_STATES = {
    "fail",
    "red",
    "rejected",
    "error",
    "hydro_fail",
    "cpython_fail",
}
WARN_STATES = {"running", "skipped", "timeout", "expected_fail", "wip"}


def chip_kind(status: object) -> str:
    """Map a status string to a chip colour class."""
    text = str(status or "").lower()
    if text in OK_STATES:
        return "ok"
    if text in BAD_STATES:
        return "bad"
    if text in WARN_STATES:
        return "warn"
    return "muted"


def _text(value: object, default: str = "n/a") -> str:
    """Return a display string for an optional value."""
    if value is None or value == "":
        return default
    return str(value)


def _alerts_text(state: dict) -> list[str]:
    """Render the alert lines of the text view."""
    alerts = state.get("alerts") or []
    lines = [f"!! ALERTS ({len(alerts)})" if alerts else "== ALERTS", "  all clear"]
    if alerts:
        lines = [f"!! ALERTS ({len(alerts)})"]
        for alert in alerts:
            level = str(alert.get("level") or "warn").upper()
            lines.append(f"  [{level}] {alert.get('text', '')}")
    return lines


def _prompt_text(proc: dict) -> str:
    """Return the prompt cell for one agent row, best effort."""
    prompt = proc.get("prompt")
    if isinstance(prompt, str) and prompt:
        return prompt
    if proc.get("interactive"):
        transcript = proc.get("transcript_prompt")
        session = proc.get("session")
        if transcript:
            return f"last user message: {transcript}"
        if session:
            return f"{session}: no readable transcript"
        return "no recent transcript found"
    return "<no prompt>"


def _agents_text(state: dict) -> list[str]:
    """Render the agent process section of the text view."""
    agents = state.get("agents") or {}
    processes = agents.get("processes") or []
    lines = [f"== AGENTS ({len(processes)} running)"]
    if not agents.get("available"):
        lines.append("  n/a (no /proc and no ps)")
    for proc in processes:
        lines.append(
            f"  pid {proc.get('pid')}  {_text(proc.get('harness')):<18}  "
            f"{_text(proc.get('elapsed')):>8}  {_text(proc.get('cwd')):<24}  "
            f"{_prompt_text(proc)}"
        )
    tools = agents.get("tools") or {}
    if tools:
        parts = []
        for name in ("cargo", "rustc", "cpython_triage.py"):
            info = tools.get(name) or {}
            longest = _text(info.get("longest_text"))
            parts.append(f"{name}={info.get('count', 0)} (longest {longest})")
        lines.append("  tools: " + "  ".join(parts))
    else:
        lines.append("  tools: n/a")
    return lines


def _task_line(task: dict) -> str:
    """Render one result task as a text line."""
    stages = " ".join(
        f"{stage.get('stage')}:{stage.get('status')}" for stage in task.get("stages") or []
    )
    line = (
        f"  {task.get('id', '?'):<10} [{task.get('status', '?')}]  "
        f"rounds={_text(task.get('rounds'), '0')}  "
        f"{_text(task.get('duration')):>8}  {task.get('cost_text', 'n/a'):>10}"
    )
    if task.get("title"):
        line += f"  {task['title']}"
    if stages:
        line += f"\n    gate: {stages}"
    if task.get("error"):
        line += f"\n    error: {task['error']}"
    for record in task.get("steering") or []:
        line += (
            f"\n    steered [{record.get('kind', '?')}]: {record.get('text', '')}"
        )
    return line


def _tasks_text(state: dict) -> list[str]:
    """Render the dispatcher task section of the text view."""
    tasks = state.get("tasks") or {}
    results = tasks.get("results") or []
    running = tasks.get("running") or []
    ledger = tasks.get("ledger") or []
    lines = [f"== DISPATCHER TASKS ({len(results)} recorded, {len(running)} running)"]
    if not tasks.get("available"):
        lines.append("  n/a (.hydro/orch missing)")
        return lines
    for item in running:
        control = " steerable" if item.get("has_control") else ""
        lines.append(
            f"  running: {item.get('id')}  {_text(item.get('harness'))}"
            f"{control}  stream={item.get('stream')}"
        )
        for record in item.get("steering") or []:
            lines.append(
                f"    steered [{record.get('kind', '?')}]: {record.get('text', '')}"
            )
    if not results and not running:
        lines.append("  no tasks recorded")
    for task in results:
        lines.append(_task_line(task))
    lines.append(f"  ledger (last {len(ledger)}):")
    if not ledger:
        lines.append("    n/a")
    for entry in ledger:
        failed = ",".join(entry.get("gate_failed") or []) or "-"
        title = f"  {entry['title']}" if entry.get("title") else ""
        lines.append(
            f"    {_text(entry.get('ts'))}  {entry.get('task', '?'):<10}  "
            f"[{entry.get('status', '?')}]  rounds={_text(entry.get('rounds'), '0')}  "
            f"{_text(entry.get('duration')):>8}  {entry.get('cost_text', 'n/a'):>10}  "
            f"failed={failed}{title}"
        )
    return lines


def _coord_holder_text(holder: dict) -> str:
    """Render one slot holder or waiter as a single line."""
    lane = holder.get("lane") or "main"
    task = holder.get("task")
    who = lane + (f" task {task}" if task else "")
    command = holder.get("command") or "n/a"
    age = holder.get("age_text") or "n/a"
    pid = holder.get("pid")
    suffix = f"pid {pid}" if pid else "no pid"
    return f"{who}: {command} ({age}, {suffix})"


def _coord_text(state: dict) -> list[str]:
    """Render the build slots, waiters and board section of the text view."""
    coord = state.get("coord") or {}
    lines = ["== COORDINATION"]
    if not coord.get("available"):
        lines.append("  n/a (no build slots or board yet)")
        return lines
    for slot in coord.get("slots") or []:
        holder = slot.get("holder")
        if holder:
            lines.append(f"  slot {slot.get('index')}: {_coord_holder_text(holder)}")
        else:
            lines.append(f"  slot {slot.get('index')}: free")
    waiters = coord.get("waiters") or []
    for waiter in waiters:
        lines.append(f"  waiting: {_coord_holder_text(waiter)}")
    board = coord.get("board") or []
    lines.append(f"  board (last {len(board)}):")
    if not board:
        lines.append("    n/a")
    for entry in board:
        who = str(entry.get("lane") or "main")
        if entry.get("task"):
            who += f"/{entry['task']}"
        lines.append(
            f"    {entry.get('ts', '?')}  {who:<14} [{entry.get('kind', 'note')}] "
            f"{entry.get('text', '')}"
        )
    return lines


def _now_text(state: dict) -> list[str]:
    """Render the top "what is happening now" block of the text view."""
    items = state.get("now") or []
    if not items:
        return []
    lines = ["== NOW"]
    for item in items:
        lines.append(
            f"  {_text(item.get('task'))} ({_text(item.get('harness'))}, "
            f"{_text(item.get('round_text'))}, {_text(item.get('elapsed'))}): "
            f"{_text(item.get('line'))}"
        )
    return lines


def _tool_breakdown(stream: dict) -> str:
    """Return the 'tool calls by name' header fragment."""
    by_name = stream.get("tools_by_name") or []
    if not by_name:
        return ""
    joined = ", ".join(f"{item.get('name')}={item.get('count')}" for item in by_name)
    return f" ({joined})"


def _streams_text(state: dict) -> list[str]:
    """Render the live activity section of the text view."""
    streams = state.get("streams") or []
    lines = [f"== LIVE ACTIVITY ({len(streams)} stream)"]
    if not streams:
        lines.append("  n/a (no running tasks or --stream files)")
    for stream in streams:
        stale = "  ** SILENT > 10 MIN — possibly stuck **" if stream.get("stale") else ""
        lines.append(
            f"  {_text(stream.get('name'))}  {_text(stream.get('harness'))} "
            f"{_text(stream.get('round_text'))}  turns={stream.get('turns', 0)}  "
            f"tool calls={stream.get('tool_calls', 0)}{_tool_breakdown(stream)}  "
            f"subagents {stream.get('subagents_started', 0)} started/"
            f"{stream.get('subagents_finished', 0)} finished  "
            f"files edited={stream.get('files_edited', 0)}  "
            f"elapsed {_text(stream.get('elapsed'))}  "
            f"last event {_text(stream.get('silent_text'))} ago{stale}"
        )
        if stream.get("error"):
            lines.append(f"    error: {stream['error']}")
        for event in stream.get("events") or []:
            lines.append(f"    {event}")
        blocks = stream.get("assistant_blocks") or []
        if blocks:
            lines.append("    last assistant text:")
            for block in blocks:
                lines.append(f"      {block[:400]}")
    return lines


def _git_text(state: dict) -> list[str]:
    """Render the git section of the text view."""
    git = state.get("git") or {}
    lines = ["== GIT"]
    if not git.get("ok"):
        lines.append("  n/a (not a git repository)")
        return lines
    lines.append(
        f"  branch {git.get('branch')}  HEAD {_text(git.get('head'))}  "
        f"{_text(git.get('subject'), '')}"
    )
    lines.append(
        f"  modified={_text(git.get('modified'))}  "
        f"untracked={_text(git.get('untracked'))}  "
        f"diffstat: {_text(git.get('diffstat'))}"
    )
    branches = git.get("orch_branches") or []
    if branches:
        for branch in branches:
            lines.append(f"  {branch.get('name')}  {branch.get('subject', '')}")
    else:
        lines.append("  orch branches: none")
    lines.append("  last commits:")
    for commit in git.get("commits") or []:
        lines.append(f"    {commit}")
    if not git.get("commits"):
        lines.append("    n/a")
    return lines


def _official_test_line(test: dict) -> str:
    """Render one official test record as a text line."""
    extras = []
    if test.get("ran") is not None:
        extras.append(f"ran={test['ran']}")
    if test.get("failed") is not None:
        extras.append(f"failed={test['failed']}")
    if test.get("vs_baseline"):
        extras.append(f"vs baseline={test['vs_baseline']}")
    error = " ".join(str(test.get("error") or "").split())[:140]
    marker = "  (excluded)" if test.get("excluded") else ""
    line = f"    {test.get('name', '?')}  [{test.get('status', '?')}]{marker}"
    if extras:
        line += "  " + " ".join(extras)
    if error:
        line += f"  {error}"
    return line


def _official_text(state: dict, show_all: bool = False) -> list[str]:
    """Render the official triage section of the text view."""
    official = state.get("official") or {}
    lines = ["== OFFICIAL TRIAGE"]
    if not official.get("available"):
        lines.append("  n/a (.hydro/official/results.jsonl missing)")
        return lines
    lines.append(f"  records={official.get('records', 0)}")
    relevance_line = _relevance_text(official)
    if relevance_line:
        relevance = official.get("relevance") or {}
        lines.append(
            "  "
            + relevance_line
            + f"  (excluded {relevance.get('excluded_count', 0)} dimmed)"
        )
    else:
        lines.append("  relevant tests: n/a (tests/orch/relevant.json missing)")
    statuses = official.get("statuses") or {}
    if statuses:
        lines.append(
            "  statuses: " + "  ".join(f"{key}={value}" for key, value in statuses.items())
        )
    else:
        lines.append("  statuses: n/a")
    baseline = official.get("baseline") or {}
    if baseline.get("present"):
        lines.append(
            f"  baseline: better={baseline.get('better', 0)}  "
            f"worse={baseline.get('worse', 0)}  same={baseline.get('same', 0)}"
        )
    else:
        lines.append("  baseline: n/a (tests/orch/baseline.json missing)")
    tests = official.get("tests") or []
    if show_all:
        lines.append(f"  all tests ({len(tests)}):")
        for test in tests:
            lines.append(_official_test_line(test))
        if not tests:
            lines.append("    n/a")
        return lines
    lines.append("  most recent:")
    for record in official.get("recent") or []:
        error = f"  {record['error']}" if record.get("error") else ""
        lines.append(f"    {record.get('name')}  [{record.get('status')}]{error}")
    if not official.get("recent"):
        lines.append("    n/a")
    return lines


def _system_text(state: dict) -> list[str]:
    """Render the system section of the text view."""
    system = state.get("system") or {}
    return [
        "== SYSTEM",
        f"  load {_text(system.get('load_text'))}   "
        f"mem available {_text(system.get('mem_text'))}   "
        f"disk free {_text(system.get('disk_text'))}",
    ]


def render_text(state: dict, show_all: bool = False) -> str:
    """Render the whole monitor state as plain text."""
    lines = [
        f"hydro orch monitor — {state.get('generated', '?')}",
        f"repo: {_text(state.get('repo'))}",
        "",
    ]
    for section in (
        _now_text,
        _alerts_text,
        _coord_text,
        _agents_text,
        _tasks_text,
        _streams_text,
        _git_text,
    ):
        lines.extend(section(state))
        lines.append("")
    lines.extend(_official_text(state, show_all))
    lines.append("")
    lines.extend(_system_text(state))
    lines.append("")
    return "\n".join(lines)


def _esc(value: object) -> str:
    """Escape arbitrary text for insertion into HTML."""
    return html.escape(_text(value, ""), quote=True)


def _chip(status: object) -> str:
    """Render one escaped status chip."""
    return (
        f'<span class="chip {chip_kind(status)}">{_esc(status or "?")}</span>'
    )


def _html_alerts(state: dict) -> str:
    """Render the alert banner HTML."""
    alerts = state.get("alerts") or []
    if not alerts:
        return '<div class="all-clear">all clear</div>'
    parts = []
    for alert in alerts:
        level = "red" if alert.get("level") == "red" else "warn"
        parts.append(
            f'<div class="alert {level}">{_esc(alert.get("text"))}</div>'
        )
    return "".join(parts)


def _html_agents(state: dict) -> str:
    """Render the agent process table HTML."""
    agents = state.get("agents") or {}
    processes = agents.get("processes") or []
    parts = []
    if not agents.get("available"):
        parts.append('<p class="muted">n/a (no /proc and no ps)</p>')
    if processes:
        rows = []
        for proc in processes:
            age = proc.get("transcript_age")
            rows.append(
                "<tr>"
                f"<td>{_esc(proc.get('pid'))}</td>"
                f"<td>{_esc(proc.get('harness'))}</td>"
                f"<td>{_esc(proc.get('elapsed'))}</td>"
                f"<td>{_esc(proc.get('cwd'))}</td>"
                f"<td class=\"session\">{_esc(proc.get('session') or '–')}"
                + (
                    f'<div class="muted">updated {_esc(age)} ago</div>'
                    if age
                    else ""
                )
                + "</td>"
                f"<td class=\"prompt\">{_esc(_prompt_text(proc))}</td>"
                "</tr>"
            )
        parts.append(
            '<table><thead><tr><th>pid</th><th>harness</th>'
            "<th>elapsed</th><th>cwd</th><th>session</th><th>prompt</th>"
            "</tr></thead><tbody>" + "".join(rows) + "</tbody></table>"
        )
    tools = agents.get("tools") or {}
    if tools:
        pieces = []
        for name in ("cargo", "rustc", "cpython_triage.py"):
            info = tools.get(name) or {}
            pieces.append(
                f"<li>{_esc(name)}: {_esc(info.get('count', 0))} "
                f"(longest {_esc(info.get('longest_text'))})</li>"
            )
        parts.append("<ul class=\"tools\">" + "".join(pieces) + "</ul>")
    if not processes and not parts:
        parts.append('<p class="muted">n/a</p>')
    return "".join(parts)


def _html_steering(entry: dict) -> str:
    """Render one task's steering log (already recorded messages)."""
    records = entry.get("steering") or []
    if not records:
        return ""
    items = []
    for record in records:
        reply = str(record.get("reply") or "")
        suffix = f" ({reply})" if reply and reply != "ok" else ""
        items.append(
            f'<li>{_esc(record.get("ts"))} [{_esc(record.get("kind"))}] '
            f'{_esc(record.get("text"))}{_esc(suffix)}</li>'
        )
    return '<ul class="steering">' + "".join(items) + "</ul>"


def _steer_form(task_id: object) -> str:
    """Render the steering input of one live omp task."""
    return (
        f'<form class="steer" data-task="{_esc(task_id)}">'
        '<input type="text" name="message" placeholder="steer this agent" '
        'autocomplete="off">'
        '<button type="submit">steer</button>'
        '<span class="steer-result"></span>'
        "</form>"
    )


def _html_tasks(state: dict) -> str:
    """Render the dispatcher task list HTML."""
    tasks = state.get("tasks") or {}
    parts = []
    if not tasks.get("available"):
        return '<p class="muted">n/a (.hydro/orch missing)</p>'
    for item in tasks.get("running") or []:
        parts.append(
            f'<div class="task running"><span class="tid">{_esc(item.get("id"))}</span> '
            f'{_chip("running")} '
            f'<span class="muted">{_esc(item.get("harness"))} · '
            f'{_esc(item.get("stream"))}</span>'
            + _html_steering(item)
            + (_steer_form(item.get("id")) if item.get("has_control") else "")
            + "</div>"
        )
    for task in tasks.get("results") or []:
        stages = " ".join(
            f'{_esc(stage.get("stage"))}:{_chip(stage.get("status"))}'
            f'<span class="muted"> {_esc(stage.get("duration_text"))}</span>'
            for stage in task.get("stages") or []
        )
        parts.append(
            '<div class="task">'
            f'<span class="tid">{_esc(task.get("id"))}</span> '
            f'{_chip(task.get("status"))} '
            f'<span class="title">{_esc(task.get("title"))}</span> '
            f'<span class="muted">rounds={_esc(task.get("rounds"))} · '
            f'{_esc(task.get("duration"))} · cost {_esc(task.get("cost_text"))}</span>'
            + (f'<div class="stages">{stages}</div>' if stages else "")
            + _html_steering(task)
            + (
                f'<div class="error">{_esc(task.get("error"))}</div>'
                if task.get("error")
                else ""
            )
            + "</div>"
        )
    ledger = tasks.get("ledger") or []
    rows = []
    for entry in ledger:
        failed = ", ".join(entry.get("gate_failed") or []) or "-"
        rows.append(
            "<tr>"
            f"<td>{_esc(entry.get('ts'))}</td>"
            f"<td>{_esc(entry.get('task'))}</td>"
            f"<td>{_esc(entry.get('title'))}</td>"
            f"<td>{_chip(entry.get('status'))}</td>"
            f"<td>{_esc(entry.get('rounds'))}</td>"
            f"<td>{_esc(entry.get('duration'))}</td>"
            f"<td>{_esc(entry.get('cost_text'))}</td>"
            f"<td>{_esc(failed)}</td>"
            "</tr>"
        )
    parts.append("<h3>ledger</h3>")
    if rows:
        parts.append(
            '<table class="ledger"><thead><tr><th>ts</th><th>task</th><th>title</th>'
            "<th>status</th><th>rounds</th><th>duration</th><th>cost</th>"
            "<th>failed</th></tr></thead><tbody>" + "".join(rows) + "</tbody></table>"
        )
    else:
        parts.append('<p class="muted">no ledger entries</p>')
    return "".join(parts)


def _html_coord(state: dict) -> str:
    """Render the build slots, waiters and board panel HTML."""
    coord = state.get("coord") or {}
    if not coord.get("available"):
        return '<p class="muted">n/a (no build slots or board yet)</p>'
    parts = ['<ul class="slots">']
    for slot in coord.get("slots") or []:
        holder = slot.get("holder")
        if holder:
            parts.append(
                f'<li><b>slot {_esc(slot.get("index"))}</b> held by '
                f'{_esc(_coord_holder_text(holder))}</li>'
            )
        else:
            parts.append(f'<li><b>slot {_esc(slot.get("index"))}</b> free</li>')
    parts.append("</ul>")
    waiters = coord.get("waiters") or []
    if waiters:
        parts.append(
            '<p class="muted">waiting: '
            + "; ".join(_esc(_coord_holder_text(waiter)) for waiter in waiters)
            + "</p>"
        )
    board = coord.get("board") or []
    parts.append(f'<h3>board (last {len(board)})</h3>')
    if not board:
        parts.append('<p class="muted">n/a</p>')
        return "".join(parts)
    rows = []
    for entry in board:
        who = str(entry.get("lane") or "main")
        if entry.get("task"):
            who += f"/{entry['task']}"
        rows.append(
            "<tr>"
            f"<td>{_esc(entry.get('ts'))}</td>"
            f"<td>{_esc(who)}</td>"
            f"<td>{_esc(entry.get('kind'))}</td>"
            f"<td>{_esc(entry.get('text'))}</td>"
            "</tr>"
        )
    parts.append(
        '<table class="board"><thead><tr><th>ts</th><th>lane/task</th>'
        "<th>kind</th><th>note</th></tr></thead><tbody>"
        + "".join(rows)
        + "</tbody></table>"
    )
    return "".join(parts)


def _html_now(state: dict) -> str:
    """Render the top "what is happening now" banner HTML."""
    items = state.get("now") or []
    if not items:
        return '<p class="muted">nothing running</p>'
    rows = []
    for item in items:
        rows.append(
            '<div class="now">'
            f'<span class="tid">{_esc(item.get("task"))}</span> '
            f'<span class="muted">({_esc(item.get("harness"))}, '
            f'{_esc(item.get("round_text"))}, {_esc(item.get("elapsed"))})</span> '
            f'<span class="now-line">{_esc(item.get("line"))}</span>'
            "</div>"
        )
    return "".join(rows)


def _html_stream_head(stream: dict) -> str:
    """Render the statistics header of one stream card."""
    stale = " stale" if stream.get("stale") else ""
    by_name = stream.get("tools_by_name") or []
    breakdown = " · ".join(
        f"{item.get('name')} {item.get('count')}" for item in by_name
    )
    tool_text = f"tool calls {stream.get('tool_calls', 0)}"
    if breakdown:
        tool_text += f" ({breakdown})"
    started = stream.get("subagents_started", 0)
    finished = stream.get("subagents_finished", 0)
    return (
        f'<div class="stream-head"><b>{_esc(stream.get("name"))}</b>'
        f'<span class="chip muted">{_esc(stream.get("harness"))}</span>'
        f'<span class="chip muted">{_esc(stream.get("round_text"))}</span>'
        f'<span class="muted">{_esc(tool_text)}</span>'
        f'<span class="muted">turns {_esc(stream.get("turns", 0))}</span>'
        f'<span class="muted">subagents {_esc(started)} started / '
        f'{_esc(finished)} finished</span>'
        f'<span class="muted">files edited {_esc(stream.get("files_edited", 0))}</span>'
        f'<span class="muted">elapsed {_esc(stream.get("elapsed"))}</span>'
        f'<span class="muted">last event '
        f'<span class="age{stale}">{_esc(stream.get("silent_text"))} ago</span></span>'
        "</div>"
    )


def _html_assistant_blocks(stream: dict) -> str:
    """Render the last assistant text blocks, escaped and collapsible."""
    blocks = stream.get("assistant_blocks") or []
    if not blocks:
        return ""
    parts = ['<details class="blocks"><summary>last assistant text</summary>']
    for block in blocks:
        parts.append(f"<pre>{_esc(block)}</pre>")
    parts.append("</details>")
    return "".join(parts)


def _html_streams(state: dict) -> str:
    """Render the live activity HTML."""
    streams = state.get("streams") or []
    if not streams:
        return '<p class="muted">n/a (no running tasks or --stream files)</p>'
    parts = []
    for stream in streams:
        parts.append('<div class="stream">')
        parts.append(_html_stream_head(stream))
        if stream.get("error"):
            parts.append(f'<div class="error">{_esc(stream["error"])}</div>')
        parts.append(_html_assistant_blocks(stream))
        parts.append('<ol class="events">')
        for event in stream.get("events") or []:
            parts.append(f"<li>{_esc(event)}</li>")
        parts.append("</ol></div>")
    return "".join(parts)


def _html_git(state: dict) -> str:
    """Render the git section HTML."""
    git = state.get("git") or {}
    if not git.get("ok"):
        return '<p class="muted">n/a (not a git repository)</p>'
    parts = [
        f'<p><b>{_esc(git.get("branch"))}</b> '
        f'<span class="muted">{_esc(git.get("head"))} {_esc(git.get("subject"))}</span></p>',
        f'<p class="muted">modified {_esc(git.get("modified"))} · '
        f'untracked {_esc(git.get("untracked"))} · {_esc(git.get("diffstat"))}</p>',
    ]
    branches = git.get("orch_branches") or []
    if branches:
        parts.append(
            "<ul>"
            + "".join(
                f"<li>{_esc(branch.get('name'))} — {_esc(branch.get('subject'))}</li>"
                for branch in branches
            )
            + "</ul>"
        )
    else:
        parts.append('<p class="muted">orch branches: none</p>')
    commits = git.get("commits") or []
    if commits:
        parts.append(
            "<ul class=\"commits\">"
            + "".join(f"<li>{_esc(commit)}</li>" for commit in commits)
            + "</ul>"
        )
    else:
        parts.append('<p class="muted">no commits</p>')
    return "".join(parts)


OFFICIAL_COLUMNS = {
    "name": "name",
    "status": "status",
    "error": "first error",
    "ran": "tests run",
    "failed": "failed",
    "vs_baseline": "vs baseline",
}


def _official_columns(tests: list[dict], baseline_present: bool) -> list[str]:
    """Return the visible official table columns."""
    columns = ["name", "status", "error"]
    if any(
        test.get("ran") is not None or test.get("failed") is not None
        for test in tests
    ):
        columns.extend(["ran", "failed"])
    if baseline_present:
        columns.append("vs_baseline")
    return columns


def _official_status_counts(official: dict, tests: list[dict]) -> dict:
    """Return status counts of the relevant tests, falling back to counting.

    Excluded tests (oracle failures in this environment) are dimmed in the
    table and do not contribute to the filter chip totals.
    """
    statuses = official.get("statuses")
    if isinstance(statuses, dict) and statuses:
        return {
            str(key): value
            for key, value in statuses.items()
        }
    counts: dict[str, int] = {}
    for test in tests:
        if test.get("excluded"):
            continue
        status = str(test.get("status") or "unknown")
        counts[status] = counts.get(status, 0) + 1
    return counts


def _official_row(test: dict, columns: list[str]) -> str:
    """Render one server-side official test table row."""
    error = " ".join(str(test.get("error") or "").split())
    row_class = ' class="excluded"' if test.get("excluded") else ""
    cells = [
        f"<td>{_esc(test.get('name'))}</td>",
        f"<td>{_chip(test.get('status'))}</td>",
        f'<td class="error-cell" title="{_esc(error)}">{_esc(error[:140])}</td>',
    ]
    if "ran" in columns:
        cells.append(f'<td class="num">{_esc(_text(test.get("ran"), "–"))}</td>')
    if "failed" in columns:
        cells.append(f'<td class="num">{_esc(_text(test.get("failed"), "–"))}</td>')
    if "vs_baseline" in columns:
        relation = test.get("vs_baseline")
        cells.append(
            f'<td><span class="vs {_esc(relation)}">{_esc(relation)}</span></td>'
            if relation
            else "<td>–</td>"
        )
    return f"<tr{row_class}>" + "".join(cells) + "</tr>"


def _html_official(state: dict) -> str:
    """Render the official triage HTML, including every recorded test."""
    official = state.get("official") or {}
    available = bool(official.get("available"))
    tests = [test for test in official.get("tests") or [] if isinstance(test, dict)]
    baseline = official.get("baseline") or {}
    baseline_present = bool(baseline.get("present"))
    statuses = _official_status_counts(official, tests)
    columns = _official_columns(tests, baseline_present)
    relevance = official.get("relevance") or {}
    parts = [
        f'<p id="official-na" class="muted"{" hidden" if available else ""}>'
        "n/a (.hydro/official/results.jsonl missing)</p>",
        f'<div id="official-live"{" hidden" if not available else ""}>',
        '<div id="official-summary">',
        f'<p>records <b>{_esc(official.get("records", 0))}</b>'
        f'<span class="muted"> · {len(tests)} tests recorded</span></p>',
    ]
    if relevance.get("present"):
        parts.append(
            f'<p class="muted" id="official-relevant">relevant tests: '
            f'<b>{_esc(relevance.get("passes", 0))}</b>/'
            f'{_esc(relevance.get("relevant_total", 0))}'
            f' · {_esc(relevance.get("excluded_count", 0))} excluded (dimmed)</p>'
        )
    else:
        parts.append(
            '<p class="muted" id="official-relevant">relevant tests: n/a '
            "(tests/orch/relevant.json missing)</p>"
        )
    if baseline_present:
        parts.append(
            f'<p class="muted">baseline: better {_esc(baseline.get("better", 0))} · '
            f'worse {_esc(baseline.get("worse", 0))} · '
            f'same {_esc(baseline.get("same", 0))}</p>'
        )
    else:
        parts.append('<p class="muted">baseline: tests/orch/baseline.json missing</p>')
    parts.append("</div>")
    parts.append('<div id="official-controls" class="toolbar">')
    parts.append('<span id="official-filters" class="chips">')
    for status, count in sorted(statuses.items()):
        parts.append(
            f'<button type="button" class="chip {chip_kind(status)}" '
            f'data-status="{_esc(status)}">{_esc(status)} <b>{_esc(count)}</b></button>'
        )
    parts.append("</span>")
    parts.append(
        '<input id="official-search" type="search" '
        'placeholder="search name or error" autocomplete="off">'
    )
    parts.append(
        '<button id="official-group-toggle" type="button">grouped by first error</button>'
    )
    parts.append("</div>")
    parts.append('<div id="official-table-wrap">')
    parts.append('<table id="official-table"><thead><tr>')
    for column in columns:
        parts.append(f'<th data-key="{column}">{OFFICIAL_COLUMNS[column]}</th>')
    parts.append('</tr></thead><tbody id="official-rows">')
    ordered = sorted(tests, key=lambda test: str(test.get("name") or ""))
    for test in ordered:
        parts.append(_official_row(test, columns))
    parts.append("</tbody></table>")
    parts.append(
        f'<p id="official-empty" class="muted"{" hidden" if ordered else ""}>'
        "no tests match</p>"
    )
    parts.append("</div>")
    parts.append('<div id="official-groups" hidden></div>')
    parts.append("</div>")
    return "".join(parts)


def _html_system(state: dict) -> str:
    """Render the system section HTML."""
    system = state.get("system") or {}
    mem = system.get("mem_available_mb")
    mem_class = ' class="bad"' if isinstance(mem, (int, float)) and mem < 4000 else ""
    return (
        f'<p>load <b>{_esc(system.get("load_text"))}</b> · '
        f'mem available <b{mem_class}>{_esc(system.get("mem_text"))}</b> · '
        f'disk free <b>{_esc(system.get("disk_text"))}</b></p>'
    )


def _js_renderers() -> str:
    """Return the client-side JavaScript renderer source."""
    return r"""
const REFRESH_MS = 3000;
let lastState = null;
const lastSections = {};
const officialUI = {
  search: '',
  excluded: new Set(),
  sortKey: 'name',
  sortDir: 1,
  grouped: false,
  columns: '',
  lastBody: '',
  lastChips: '',
  bound: false,
};

function localStamp(date) {
  const pad = (n) => String(n).padStart(2, '0');
  const offset = -date.getTimezoneOffset();
  const sign = offset >= 0 ? '+' : '-';
  const abs = Math.abs(offset);
  return date.getFullYear() + '-' + pad(date.getMonth() + 1) + '-' + pad(date.getDate())
    + ' ' + pad(date.getHours()) + ':' + pad(date.getMinutes()) + ':' + pad(date.getSeconds())
    + ' ' + sign + pad(Math.floor(abs / 60)) + ':' + pad(abs % 60);
}

function add(parent, tag, cls, text) {
  const node = document.createElement(tag);
  if (cls) node.className = cls;
  if (text !== undefined && text !== null) node.textContent = String(text);
  parent.appendChild(node);
  return node;
}

function kind(status) {
  const text = String(status === undefined || status === null ? '' : status).toLowerCase();
  if (['pass','green','hydro_pass','ok'].includes(text)) return 'ok';
  if (['fail','red','rejected','error','hydro_fail','cpython_fail'].includes(text)) return 'bad';
  if (['running','skipped','timeout','expected_fail','wip'].includes(text)) return 'warn';
  return 'muted';
}

function chip(parent, status) {
  const node = add(parent, 'span', 'chip ' + kind(status), status === undefined || status === null ? '?' : status);
  return node;
}

function value(v, fallback) {
  if (v === undefined || v === null || v === '') return fallback === undefined ? 'n/a' : fallback;
  return String(v);
}

function relevanceText(official) {
  const relevance = official.relevance || {};
  if (!relevance.present) return '';
  return 'relevant tests: ' + value(relevance.passes, '0') + '/' + value(relevance.relevant_total, '0');
}

function renderAlerts(root, state) {
  const alerts = state.alerts || [];
  if (!alerts.length) { add(root, 'div', 'all-clear', 'all clear'); return; }
  for (const alert of alerts) {
    add(root, 'div', 'alert ' + (alert.level === 'red' ? 'red' : 'warn'), alert.text || '');
  }
}

function renderNow(root, state) {
  const items = state.now || [];
  if (!items.length) { add(root, 'p', 'muted', 'nothing running'); return; }
  for (const item of items) {
    const box = add(root, 'div', 'now');
    add(box, 'span', 'tid', value(item.task));
    add(box, 'span', 'muted', ' (' + value(item.harness) + ', ' + value(item.round_text) + ', ' + value(item.elapsed) + ') ');
    add(box, 'span', 'now-line', value(item.line));
  }
}

function promptText(proc) {
  if (proc.prompt) return proc.prompt;
  if (proc.interactive) {
    if (proc.transcript_prompt) return 'last user message: ' + proc.transcript_prompt;
    if (proc.session) return proc.session + ': no readable transcript';
    return 'no recent transcript found';
  }
  return '<no prompt>';
}

function renderAgents(root, state) {
  const agents = state.agents || {};
  const processes = agents.processes || [];
  if (!agents.available) add(root, 'p', 'muted', 'n/a (no /proc and no ps)');
  if (processes.length) {
    const table = add(root, 'table');
    const head = add(table, 'thead');
    const row = add(head, 'tr');
    for (const name of ['pid', 'harness', 'elapsed', 'cwd', 'session', 'prompt']) add(row, 'th', null, name);
    const body = add(table, 'tbody');
    for (const proc of processes) {
      const tr = add(body, 'tr');
      add(tr, 'td', null, value(proc.pid));
      add(tr, 'td', null, value(proc.harness));
      add(tr, 'td', null, value(proc.elapsed));
      add(tr, 'td', null, value(proc.cwd));
      const sessionCell = add(tr, 'td', 'session', proc.session || '–');
      if (proc.transcript_age) add(sessionCell, 'div', 'muted', 'updated ' + proc.transcript_age + ' ago');
      add(tr, 'td', 'prompt', promptText(proc));
    }
  }
  const tools = agents.tools || {};
  const names = Object.keys(tools);
  if (names.length) {
    const list = add(root, 'ul', 'tools');
    for (const name of names) {
      const info = tools[name] || {};
      add(list, 'li', null, name + ': ' + value(info.count, '0') + ' (longest ' + value(info.longest_text) + ')');
    }
  } else {
    add(root, 'p', 'muted', 'tools: n/a');
  }
}

const steerDrafts = new Map();

function renderSteering(parent, records) {
  if (!records || !records.length) return;
  const list = add(parent, 'ul', 'steering');
  for (const record of records) {
    const reply = value(record.reply, '');
    const suffix = reply && reply !== 'ok' ? ' (' + reply + ')' : '';
    add(list, 'li', null, value(record.ts) + ' [' + value(record.kind) + '] ' + value(record.text) + suffix);
  }
}

function addSteerForm(parent, taskId) {
  const form = add(parent, 'form', 'steer');
  form.dataset.task = taskId;
  const input = add(form, 'input', null);
  input.type = 'text';
  input.name = 'message';
  input.placeholder = 'steer this agent';
  input.autocomplete = 'off';
  input.value = steerDrafts.get(taskId) || '';
  input.addEventListener('input', () => steerDrafts.set(taskId, input.value));
  const button = add(form, 'button', null, 'steer');
  button.type = 'submit';
  add(form, 'span', 'steer-result');
}

async function submitSteer(form) {
  const task = form.dataset.task;
  const input = form.querySelector('input[name="message"]');
  const status = form.querySelector('.steer-result');
  const message = (input && input.value ? input.value : '').trim();
  if (!message) { if (status) status.textContent = 'empty message'; return; }
  if (status) status.textContent = 'sending…';
  try {
    const response = await fetch('/api/steer', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ task: task, message: message }),
    });
    const data = await response.json().catch(() => ({}));
    if (!response.ok || !data.ok) throw new Error(data.error || ('HTTP ' + response.status));
    if (status) status.textContent = 'steered';
    if (input) input.value = '';
    steerDrafts.delete(task);
  } catch (err) {
    if (status) status.textContent = 'error: ' + (err && err.message ? err.message : err);
  }
}

document.addEventListener('submit', (event) => {
  const form = event.target.closest('form.steer');
  if (!form) return;
  event.preventDefault();
  submitSteer(form);
});

function renderTasks(root, state) {
  const tasks = state.tasks || {};
  if (!tasks.available) { add(root, 'p', 'muted', 'n/a (.hydro/orch missing)'); return; }
  for (const item of tasks.running || []) {
    const div = add(root, 'div', 'task running');
    add(div, 'span', 'tid', value(item.id));
    chip(div, 'running');
    add(div, 'span', 'muted', ' ' + value(item.harness) + ' · ' + value(item.stream));
    renderSteering(div, item.steering);
    if (item.has_control) addSteerForm(div, item.id);
  }
  for (const task of tasks.results || []) {
    const div = add(root, 'div', 'task');
    add(div, 'span', 'tid', value(task.id));
    chip(div, task.status);
    add(div, 'span', 'title', ' ' + value(task.title, ''));
    add(div, 'span', 'muted', ' rounds=' + value(task.rounds, '0') + ' · ' + value(task.duration) + ' · cost ' + value(task.cost_text));
    const stages = task.stages || [];
    if (stages.length) {
      const row = add(div, 'div', 'stages');
      for (const stage of stages) {
        add(row, 'span', null, value(stage.stage) + ':');
        chip(row, stage.status);
        add(row, 'span', 'muted', ' ' + value(stage.duration_text) + '  ');
      }
    }
    renderSteering(div, task.steering);
    if (task.error) add(div, 'div', 'error', task.error);
  }
  add(root, 'h3', null, 'ledger');
  const ledger = tasks.ledger || [];
  if (!ledger.length) { add(root, 'p', 'muted', 'no ledger entries'); return; }
  const table = add(root, 'table', 'ledger');
  const head = add(table, 'thead');
  const row = add(head, 'tr');
  for (const name of ['ts', 'task', 'title', 'status', 'rounds', 'duration', 'cost', 'failed']) add(row, 'th', null, name);
  const body = add(table, 'tbody');
  for (const entry of ledger) {
    const tr = add(body, 'tr');
    add(tr, 'td', null, value(entry.ts));
    add(tr, 'td', null, value(entry.task));
    add(tr, 'td', null, value(entry.title, ''));
    const cell = add(tr, 'td');
    chip(cell, entry.status);
    add(tr, 'td', null, value(entry.rounds, '0'));
    add(tr, 'td', null, value(entry.duration));
    add(tr, 'td', null, value(entry.cost_text));
    add(tr, 'td', null, (entry.gate_failed || []).join(', ') || '-');
  }
}

function renderStreams(root, state) {
  const streams = state.streams || [];
  if (!streams.length) { add(root, 'p', 'muted', 'n/a (no running tasks or --stream files)'); return; }
  for (const stream of streams) {
    const box = add(root, 'div', 'stream');
    const head = add(box, 'div', 'stream-head');
    add(head, 'b', null, value(stream.name));
    add(head, 'span', 'chip muted', value(stream.harness));
    add(head, 'span', 'chip muted', value(stream.round_text));
    const byName = (stream.tools_by_name || []).map((item) => item.name + ' ' + item.count).join(' · ');
    add(head, 'span', 'muted', 'tool calls ' + value(stream.tool_calls, '0') + (byName ? ' (' + byName + ')' : ''));
    add(head, 'span', 'muted', 'turns ' + value(stream.turns, '0'));
    add(head, 'span', 'muted', 'subagents ' + value(stream.subagents_started, '0') + ' started / ' + value(stream.subagents_finished, '0') + ' finished');
    add(head, 'span', 'muted', 'files edited ' + value(stream.files_edited, '0'));
    add(head, 'span', 'muted', 'elapsed ' + value(stream.elapsed));
    const meta = add(head, 'span', 'muted', 'last event ');
    add(meta, 'span', 'age' + (stream.stale ? ' stale' : ''), value(stream.silent_text) + ' ago');
    if (stream.error) add(box, 'div', 'error', stream.error);
    const blocks = stream.assistant_blocks || [];
    if (blocks.length) {
      const details = add(box, 'details', 'blocks');
      add(details, 'summary', null, 'last assistant text');
      for (const block of blocks) add(details, 'pre', null, block);
    }
    const list = add(box, 'ol', 'events');
    for (const event of stream.events || []) add(list, 'li', null, event);
  }
}

function renderGit(root, state) {
  const git = state.git || {};
  if (!git.ok) { add(root, 'p', 'muted', 'n/a (not a git repository)'); return; }
  const line = add(root, 'p');
  add(line, 'b', null, value(git.branch));
  add(line, 'span', 'muted', ' ' + value(git.head) + ' ' + value(git.subject, ''));
  add(root, 'p', 'muted', 'modified ' + value(git.modified) + ' · untracked ' + value(git.untracked) + ' · ' + value(git.diffstat));
  const branches = git.orch_branches || [];
  if (branches.length) {
    const list = add(root, 'ul');
    for (const branch of branches) add(list, 'li', null, value(branch.name) + ' — ' + value(branch.subject, ''));
  } else {
    add(root, 'p', 'muted', 'orch branches: none');
  }
  const commits = git.commits || [];
  if (commits.length) {
    const list = add(root, 'ul', 'commits');
    for (const commit of commits) add(list, 'li', null, commit);
  } else {
    add(root, 'p', 'muted', 'no commits');
  }
}

const OFFICIAL_LABELS = {
  name: 'name',
  status: 'status',
  error: 'first error',
  ran: 'tests run',
  failed: 'failed',
  vs_baseline: 'vs baseline',
};

function officialColumns(tests, baselinePresent) {
  const columns = ['name', 'status', 'error'];
  const hasCounts = tests.some((test) =>
    (test.ran !== undefined && test.ran !== null)
    || (test.failed !== undefined && test.failed !== null));
  if (hasCounts) columns.push('ran', 'failed');
  if (baselinePresent) columns.push('vs_baseline');
  return columns;
}

function officialStatusCounts(official, tests) {
  const statuses = official.statuses || {};
  if (Object.keys(statuses).length) return statuses;
  const counts = {};
  for (const test of tests) {
    const status = String(test.status || 'unknown');
    counts[status] = (counts[status] || 0) + 1;
  }
  return counts;
}

function renderOfficialHead(tests, baselinePresent) {
  const head = document.querySelector('#official-table thead');
  if (!head) return;
  const columns = officialColumns(tests, baselinePresent);
  const signature = JSON.stringify(columns) + '|' + officialUI.sortKey + '|' + officialUI.sortDir;
  if (signature === officialUI.columns) return;
  officialUI.columns = signature;
  officialUI.lastBody = '';
  head.replaceChildren();
  const row = document.createElement('tr');
  for (const key of columns) {
    const th = document.createElement('th');
    th.dataset.key = key;
    th.textContent = OFFICIAL_LABELS[key] || key;
    if (officialUI.sortKey === key) {
      th.classList.add('sorted');
      th.textContent += officialUI.sortDir > 0 ? ' ▲' : ' ▼';
    }
    row.appendChild(th);
  }
  head.appendChild(row);
}

function compareOfficial(a, b) {
  const key = officialUI.sortKey;
  const dir = officialUI.sortDir;
  let left;
  let right;
  if (key === 'ran' || key === 'failed') {
    left = a[key] === undefined || a[key] === null ? Infinity : a[key];
    right = b[key] === undefined || b[key] === null ? Infinity : b[key];
  } else if (key === 'vs_baseline') {
    const order = { better: 0, same: 1, worse: 2 };
    left = order[a.vs_baseline] === undefined ? 3 : order[a.vs_baseline];
    right = order[b.vs_baseline] === undefined ? 3 : order[b.vs_baseline];
  } else {
    left = String(a[key] === undefined || a[key] === null ? '' : a[key]).toLowerCase();
    right = String(b[key] === undefined || b[key] === null ? '' : b[key]).toLowerCase();
  }
  if (left < right) return -dir;
  if (left > right) return dir;
  return 0;
}

function filterOfficial(tests) {
  const query = officialUI.search.trim().toLowerCase();
  return tests.filter((test) => {
    const status = String(test.status || 'unknown');
    if (officialUI.excluded.has(status)) return false;
    if (!query) return true;
    const name = String(test.name || '').toLowerCase();
    const error = String(test.error || '').toLowerCase();
    return name.includes(query) || error.includes(query);
  }).sort(compareOfficial);
}

function renderOfficialChips(statuses) {
  const box = document.getElementById('official-filters');
  if (!box) return;
  const signature = JSON.stringify(statuses);
  if (signature === officialUI.lastChips) return;
  officialUI.lastChips = signature;
  box.replaceChildren();
  for (const status of Object.keys(statuses).sort()) {
    const button = document.createElement('button');
    button.type = 'button';
    button.dataset.status = status;
    button.className = 'chip ' + kind(status) + (officialUI.excluded.has(status) ? ' off' : '');
    button.textContent = status + ' ' + statuses[status];
    box.appendChild(button);
  }
}

function renderOfficialSummary(official, tests, shown) {
  const box = document.getElementById('official-summary');
  if (!box) return;
  box.replaceChildren();
  const total = add(box, 'p');
  add(total, 'span', null, 'records ');
  add(total, 'b', null, value(official.records, '0'));
  add(total, 'span', 'muted', ' · ' + shown + ' of ' + tests.length + ' tests shown');
  const relevance = official.relevance || {};
  if (relevance.present) {
    const line = add(box, 'p', 'muted');
    line.id = 'official-relevant';
    add(line, 'span', null, 'relevant tests: ');
    add(line, 'b', null, value(relevance.passes, '0'));
    add(line, 'span', null, '/' + value(relevance.relevant_total, '0'));
    add(line, 'span', 'muted', ' · ' + value(relevance.excluded_count, '0') + ' excluded (dimmed)');
  } else {
    const line = add(box, 'p', 'muted', 'relevant tests: n/a (tests/orch/relevant.json missing)');
    line.id = 'official-relevant';
  }
  const baseline = official.baseline || {};
  if (baseline.present) {
    add(box, 'p', 'muted', 'baseline: better ' + value(baseline.better, '0') + ' · worse ' + value(baseline.worse, '0') + ' · same ' + value(baseline.same, '0'));
  } else {
    add(box, 'p', 'muted', 'baseline: tests/orch/baseline.json missing');
  }
}

function renderOfficialRows(tests, baselinePresent) {
  const body = document.getElementById('official-rows');
  if (!body) return;
  body.replaceChildren();
  const columns = officialColumns(tests, baselinePresent);
  for (const test of tests) {
    const tr = document.createElement('tr');
    if (test.excluded) tr.className = 'excluded';
    add(tr, 'td', null, value(test.name));
    const statusCell = add(tr, 'td');
    chip(statusCell, test.status);
    const errorCell = add(tr, 'td', 'error-cell');
    const full = String(test.error || '');
    errorCell.textContent = full.slice(0, 140);
    if (full) errorCell.title = full;
    if (columns.includes('ran')) {
      add(tr, 'td', 'num', test.ran === undefined || test.ran === null ? '–' : String(test.ran));
    }
    if (columns.includes('failed')) {
      add(tr, 'td', 'num', test.failed === undefined || test.failed === null ? '–' : String(test.failed));
    }
    if (columns.includes('vs_baseline')) {
      const cell = add(tr, 'td');
      if (test.vs_baseline) add(cell, 'span', 'vs ' + test.vs_baseline, test.vs_baseline);
      else cell.textContent = '–';
    }
    body.appendChild(tr);
  }
}

function renderOfficialGroups(tests) {
  const box = document.getElementById('official-groups');
  if (!box) return;
  box.replaceChildren();
  if (!tests.length) { add(box, 'p', 'muted', 'no tests match'); return; }
  const groups = new Map();
  for (const test of tests) {
    const error = String(test.error || '(no error)');
    let group = groups.get(error);
    if (!group) {
      group = { error: error, count: 0, statuses: {}, names: [] };
      groups.set(error, group);
    }
    group.count += 1;
    const status = String(test.status || 'unknown');
    group.statuses[status] = (group.statuses[status] || 0) + 1;
    group.names.push(String(test.name || '?'));
  }
  const rows = Array.from(groups.values()).sort((a, b) => b.count - a.count || a.error.localeCompare(b.error));
  const table = add(box, 'table', 'groups');
  const headRow = add(add(table, 'thead'), 'tr');
  for (const name of ['count', 'statuses', 'first error', 'tests']) add(headRow, 'th', null, name);
  const body = add(table, 'tbody');
  for (const group of rows) {
    const tr = add(body, 'tr');
    add(tr, 'td', 'num', String(group.count));
    const statusCell = add(tr, 'td', 'chips');
    for (const status of Object.keys(group.statuses).sort()) {
      add(statusCell, 'span', 'chip ' + kind(status), status + ' ' + group.statuses[status]);
      statusCell.appendChild(document.createTextNode(' '));
    }
    const errorCell = add(tr, 'td', 'error-cell');
    errorCell.textContent = group.error.slice(0, 140);
    errorCell.title = group.error;
    const namesCell = add(tr, 'td', 'names');
    namesCell.textContent = group.names.slice(0, 8).join(', ')
      + (group.names.length > 8 ? ' +' + (group.names.length - 8) + ' more' : '');
    namesCell.title = group.names.join('\n');
  }
}

function renderOfficialBody(official) {
  const tests = official.tests || [];
  const baselinePresent = !!(official.baseline && official.baseline.present);
  const filtered = filterOfficial(tests);
  renderOfficialSummary(official, tests, filtered.length);
  const signature = JSON.stringify(filtered.map((test) => [
    test.name, test.status, test.error, test.ran, test.failed, test.vs_baseline,
  ])) + '|' + officialUI.grouped + '|' + officialUI.sortKey + '|' + officialUI.sortDir
    + '|' + baselinePresent;
  if (signature === officialUI.lastBody) return;
  officialUI.lastBody = signature;
  const tableWrap = document.getElementById('official-table-wrap');
  const groupsBox = document.getElementById('official-groups');
  const empty = document.getElementById('official-empty');
  if (officialUI.grouped) {
    if (tableWrap) tableWrap.hidden = true;
    if (groupsBox) groupsBox.hidden = false;
    renderOfficialGroups(filtered);
    return;
  }
  if (tableWrap) tableWrap.hidden = false;
  if (groupsBox) groupsBox.hidden = true;
  renderOfficialRows(filtered, baselinePresent);
  if (empty) empty.hidden = filtered.length > 0;
}

function bindOfficialControls() {
  if (officialUI.bound) return;
  const filters = document.getElementById('official-filters');
  const search = document.getElementById('official-search');
  const toggle = document.getElementById('official-group-toggle');
  const table = document.getElementById('official-table');
  if (!filters || !search || !toggle || !table) return;
  officialUI.bound = true;
  filters.addEventListener('click', (event) => {
    const button = event.target.closest('button[data-status]');
    if (!button) return;
    const status = button.dataset.status;
    if (officialUI.excluded.has(status)) officialUI.excluded.delete(status);
    else officialUI.excluded.add(status);
    button.classList.toggle('off', officialUI.excluded.has(status));
    if (lastState) renderOfficialBody(lastState.official || {});
  });
  search.addEventListener('input', () => {
    officialUI.search = search.value;
    if (lastState) renderOfficialBody(lastState.official || {});
  });
  toggle.addEventListener('click', () => {
    officialUI.grouped = !officialUI.grouped;
    toggle.textContent = officialUI.grouped ? 'back to table' : 'grouped by first error';
    if (lastState) renderOfficialBody(lastState.official || {});
  });
  table.addEventListener('click', (event) => {
    const th = event.target.closest('th[data-key]');
    if (!th) return;
    const key = th.dataset.key;
    if (officialUI.sortKey === key) officialUI.sortDir = -officialUI.sortDir;
    else { officialUI.sortKey = key; officialUI.sortDir = 1; }
    if (lastState) {
      const official = lastState.official || {};
      renderOfficialHead(official.tests || [], !!(official.baseline && official.baseline.present));
      renderOfficialBody(official);
    }
  });
}

function updateOfficial(state) {
  const official = state.official || {};
  const na = document.getElementById('official-na');
  const live = document.getElementById('official-live');
  if (!na || !live) return;
  if (!official.available) {
    na.hidden = false;
    live.hidden = true;
    return;
  }
  na.hidden = true;
  live.hidden = false;
  const tests = official.tests || [];
  renderOfficialChips(officialStatusCounts(official, tests));
  renderOfficialHead(tests, !!(official.baseline && official.baseline.present));
  renderOfficialBody(official);
  bindOfficialControls();
}

function renderSystem(root, state) {
  const system = state.system || {};
  const line = add(root, 'p');
  add(line, 'span', null, 'load ');
  add(line, 'b', null, value(system.load_text));
  add(line, 'span', null, ' · mem available ');
  const mem = add(line, 'b', null, value(system.mem_text));
  if (typeof system.mem_available_mb === 'number' && system.mem_available_mb < 4000) mem.className = 'bad';
  add(line, 'span', null, ' · disk free ');
  add(line, 'b', null, value(system.disk_text));
}

function coordHolderText(holder) {
  const who = value(holder.lane) + (holder.task ? ' task ' + holder.task : '');
  return who + ': ' + value(holder.command) + ' (' + value(holder.age_text) + ')';
}

function renderCoord(root, state) {
  const coord = state.coord || {};
  if (!coord.available) { add(root, 'p', 'muted', 'n/a (no build slots or board yet)'); return; }
  for (const slot of coord.slots || []) {
    if (slot.holder) {
      const line = add(root, 'p');
      add(line, 'b', null, 'slot ' + value(slot.index));
      add(line, 'span', null, ' held by ' + coordHolderText(slot.holder));
    } else {
      add(root, 'p', 'muted', 'slot ' + value(slot.index) + ': free');
    }
  }
  for (const waiter of coord.waiters || []) {
    add(root, 'p', 'muted', 'waiting: ' + coordHolderText(waiter));
  }
  const board = coord.board || [];
  add(root, 'h3', null, 'board (last ' + board.length + ')');
  if (!board.length) { add(root, 'p', 'muted', 'n/a'); return; }
  const table = add(root, 'table', 'board');
  const head = add(table, 'thead');
  const row = add(head, 'tr');
  for (const name of ['ts', 'lane/task', 'kind', 'note']) add(row, 'th', null, name);
  const body = add(table, 'tbody');
  for (const entry of board) {
    const tr = add(body, 'tr');
    add(tr, 'td', null, value(entry.ts));
    add(tr, 'td', null, value(entry.lane) + (entry.task ? '/' + entry.task : ''));
    add(tr, 'td', null, value(entry.kind));
    add(tr, 'td', null, value(entry.text));
  }
}

const SECTIONS = {
  now: renderNow,
  coord: renderCoord,
  agents: renderAgents,
  tasks: renderTasks,
  streams: renderStreams,
  git: renderGit,
  system: renderSystem,
};

function apply(state) {
  lastState = state;
  const y = window.scrollY;
  const banner = document.getElementById('banner');
  const bannerSignature = JSON.stringify(state.alerts || []);
  if (bannerSignature !== lastSections.banner) {
    lastSections.banner = bannerSignature;
    banner.replaceChildren();
    renderAlerts(banner, state);
  }
  for (const key of Object.keys(SECTIONS)) {
    const root = document.getElementById(key);
    if (!root) continue;
    const signature = JSON.stringify(state[key] || {});
    if (signature === lastSections[key]) continue;
    lastSections[key] = signature;
    root.replaceChildren();
    SECTIONS[key](root, state);
  }
  updateOfficial(state);
  const relevant = document.getElementById('relevant');
  if (relevant) relevant.textContent = relevanceText(state.official || {});
  window.scrollTo(0, y);
  const updated = document.getElementById('updated');
  updated.textContent = 'last updated ' + localStamp(new Date()) + ' (data ' + (state.generated || '?') + ')';
  const conn = document.getElementById('conn');
  conn.className = 'chip ok';
  conn.textContent = 'live';
  document.body.classList.remove('disconnected');
}

function markDisconnected(reason) {
  const conn = document.getElementById('conn');
  conn.className = 'chip bad';
  conn.textContent = 'disconnected';
  document.body.classList.add('disconnected');
  const note = document.getElementById('updated');
  note.textContent = 'disconnected — showing last data from ' + (lastState && lastState.generated ? lastState.generated : 'never') + ' (' + reason + ')';
}

async function refresh() {
  try {
    const response = await fetch('/api/state', { cache: 'no-store' });
    if (!response.ok) throw new Error('HTTP ' + response.status);
    const state = await response.json();
    apply(state);
  } catch (err) {
    markDisconnected(String(err && err.message ? err.message : err));
  }
}

refresh();
setInterval(refresh, REFRESH_MS);
"""


HTML_PAGE = """<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>hydro orch monitor</title>
<meta name="viewport" content="width=device-width, initial-scale=1">
<style>
:root {
  color-scheme: dark;
  --bg: #0d1117; --panel: #161b22; --border: #30363d; --text: #c9d1d9;
  --muted: #8b949e; --ok: #3fb950; --bad: #f85149; --warn: #d29922; --accent: #58a6ff;
}
* { box-sizing: border-box; }
body {
  margin: 0; padding: 16px 24px 48px; background: var(--bg); color: var(--text);
  font: 14px/1.5 ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
}
body.disconnected { border-top: 4px solid var(--bad); }
header { display: flex; justify-content: space-between; align-items: baseline; gap: 16px; flex-wrap: wrap; }
h1 { font-size: 18px; margin: 0 0 4px; color: var(--accent); }
h2 { font-size: 14px; margin: 0 0 8px; color: var(--accent); text-transform: uppercase; letter-spacing: .08em; }
h3 { font-size: 13px; margin: 12px 0 6px; color: var(--muted); }
#meta { color: var(--muted); }
section { background: var(--panel); border: 1px solid var(--border); border-radius: 8px; padding: 12px 16px; margin: 14px 0; }
#banner { margin: 14px 0 0; }
#banner:empty { display: none; }
.alert { padding: 8px 12px; border-radius: 6px; margin: 6px 0; border: 1px solid; }
.alert.red { border-color: var(--bad); background: rgba(248, 81, 73, .12); color: #ffb3ad; }
.alert.warn { border-color: var(--warn); background: rgba(210, 153, 34, .12); color: #e8c46a; }
.all-clear { padding: 6px 12px; border-radius: 6px; border: 1px solid var(--border); color: var(--ok); }
.chip { display: inline-block; padding: 0 7px; border-radius: 999px; font-size: 12px; border: 1px solid; line-height: 18px; }
.chip.ok { color: var(--ok); border-color: var(--ok); }
.chip.bad { color: var(--bad); border-color: var(--bad); }
.chip.warn { color: var(--warn); border-color: var(--warn); }
.chip.muted { color: var(--muted); border-color: var(--muted); }
button.chip { cursor: pointer; background: transparent; font: inherit; }
button.chip.off { opacity: .35; text-decoration: line-through; }
.toolbar { display: flex; gap: 10px; align-items: center; flex-wrap: wrap; margin: 8px 0; }
.toolbar input[type="search"] {
  background: var(--bg); color: var(--text); border: 1px solid var(--border);
  border-radius: 6px; padding: 3px 8px; min-width: 260px; font: inherit;
}
.toolbar button:not(.chip) {
  background: var(--bg); color: var(--text); border: 1px solid var(--border);
  border-radius: 6px; padding: 3px 10px; font: inherit; cursor: pointer;
}
th[data-key] { cursor: pointer; user-select: none; }
th.sorted { color: var(--text); }
td.error-cell { max-width: 560px; word-break: break-word; }
td.num { text-align: right; font-variant-numeric: tabular-nums; }
tr.excluded td { opacity: .4; }
tr.excluded td:first-child { text-decoration: line-through; }
#relevant:empty { display: none; }
#relevant { margin-right: 12px; color: var(--accent); }
td.names { max-width: 520px; word-break: break-word; color: var(--muted); }
.vs.better { color: var(--ok); }
.vs.worse { color: var(--bad); }
.vs.same { color: var(--muted); }
[hidden] { display: none !important; }
.muted { color: var(--muted); }
.bad { color: var(--bad); }
.error { color: var(--bad); white-space: pre-wrap; }
table { border-collapse: collapse; width: 100%; margin: 6px 0; }
th, td { text-align: left; padding: 3px 10px 3px 0; border-bottom: 1px solid var(--border); vertical-align: top; }
th { color: var(--muted); font-weight: 600; }
td.prompt { color: var(--text); word-break: break-word; }
ul { margin: 6px 0; padding-left: 20px; }
ul.tools { color: var(--muted); }
.task { padding: 4px 0; border-bottom: 1px dashed var(--border); }
.task .tid { font-weight: 700; color: var(--accent); }
.task .title { color: var(--text); }
.stream { border: 1px solid var(--border); border-radius: 6px; padding: 8px 12px; margin: 8px 0; }
.stream-head { display: flex; gap: 12px; flex-wrap: wrap; margin-bottom: 4px; }
.age { color: var(--ok); }
.age.stale { color: var(--bad); font-weight: 700; }
ol.events { margin: 4px 0; padding-left: 24px; color: var(--text); }
ol.events li { white-space: pre-wrap; word-break: break-word; }
#now { margin: 14px 0 0; }
#now:empty { display: none; }
.now { padding: 8px 12px; border-radius: 6px; margin: 6px 0; border: 1px solid var(--accent); background: rgba(88, 166, 255, .08); }
.now .tid { font-weight: 700; color: var(--accent); }
.now .now-line { color: var(--text); word-break: break-word; }
td.session { color: var(--muted); }
details.blocks { margin: 6px 0; }
details.blocks summary { color: var(--muted); cursor: pointer; }
details.blocks pre { margin: 4px 0 4px 16px; white-space: pre-wrap; word-break: break-word; color: var(--text); }
ul.steering { margin: 4px 0 4px 16px; color: var(--muted); }
ul.steering li { list-style: none; }
form.steer { display: flex; gap: 6px; align-items: center; margin: 6px 0 2px; }
form.steer input {
  background: var(--bg); color: var(--text); border: 1px solid var(--border);
  border-radius: 6px; padding: 3px 8px; min-width: 280px; font: inherit;
}
form.steer button {
  background: var(--bg); color: var(--accent); border: 1px solid var(--accent);
  border-radius: 6px; padding: 3px 10px; font: inherit; cursor: pointer;
}
form.steer .steer-result { color: var(--muted); }
#conn { margin-left: 8px; }
#conn.bad { animation: pulse 1.6s infinite; }
@keyframes pulse { 50% { opacity: .45; } }
</style>
</head>
<body>
<header>
  <div><h1>hydro orch monitor</h1><div class="muted">__REPO__</div></div>
  <div id="meta"><span id="relevant">__RELEVANT__</span><span id="updated">last updated __UPDATED__</span> <span id="conn" class="chip ok">live</span></div>
</header>
<div id="now">__NOW__</div>
<div id="banner">__BANNER__</div>
<section><h2>Coordination</h2><div id="coord">__COORD__</div></section>
<section><h2>Agents</h2><div id="agents">__AGENTS__</div></section>
<section><h2>Dispatcher tasks</h2><div id="tasks">__TASKS__</div></section>
<section><h2>Live activity</h2><div id="streams">__STREAMS__</div></section>
<section><h2>Git</h2><div id="git">__GIT__</div></section>
<section><h2>Official triage</h2><div id="official">__OFFICIAL__</div></section>
<section><h2>System</h2><div id="system">__SYSTEM__</div></section>
<script>
__SCRIPT__
</script>
</body>
</html>
"""


def _relevance_counts(official: dict) -> tuple[int, int, bool] | None:
    """Return (passes, total, present) of the relevant-test manifest."""
    relevance = official.get("relevance") or {}
    if not relevance.get("present"):
        return None
    return (
        int(relevance.get("passes") or 0),
        int(relevance.get("relevant_total") or 0),
        True,
    )


def _relevance_text(official: dict) -> str:
    """Return the header fragment with the relevant-test counts."""
    counts = _relevance_counts(official)
    if counts is None:
        return ""
    passes, total, _ = counts
    return f"relevant tests: {passes}/{total}"


def render_page(state: dict) -> str:
    """Render the complete self-contained HTML page for a state."""
    official = state.get("official") or {}
    replacements = {
        "__REPO__": _esc(state.get("repo")),
        "__RELEVANT__": _esc(_relevance_text(official)),
        "__UPDATED__": _esc(state.get("generated")),
        "__NOW__": _html_now(state),
        "__BANNER__": _html_alerts(state),
        "__COORD__": _html_coord(state),
        "__AGENTS__": _html_agents(state),
        "__TASKS__": _html_tasks(state),
        "__STREAMS__": _html_streams(state),
        "__GIT__": _html_git(state),
        "__OFFICIAL__": _html_official(state),
        "__SYSTEM__": _html_system(state),
        "__SCRIPT__": _js_renderers(),
    }
    return re.sub(
        r"__[A-Z]+__",
        lambda match: replacements.get(match.group(0), match.group(0)),
        HTML_PAGE,
    )
