"""Prompt construction and harness execution."""

from __future__ import annotations

import hashlib
import json
import os
import signal
import subprocess
import threading
import time
from dataclasses import asdict, dataclass
from pathlib import Path

from . import control, coord, gate, guards, scope
from .task import Task

PROMPT_FILE_LIMIT = 100 * 1024
PROBE_CACHE = Path(".hydro/orch/probe.json")
RPC_SHUTDOWN_GRACE = 30.0
RPC_POLL_SECONDS = 0.2
CANCEL_UI_METHODS = frozenset({"select", "confirm", "input", "editor", "ask"})

ACCOUNTING_KEYS = {
    "cost_usd": ("total_cost_usd", "cost_usd", "total_cost"),
    "input_tokens": ("input_tokens", "prompt_tokens"),
    "output_tokens": ("output_tokens", "completion_tokens"),
    "total_tokens": ("total_tokens", "tokens"),
}
CMD_USAGE_KEYS = {
    "input_tokens": "inputTokens",
    "output_tokens": "outputTokens",
    "total_tokens": "totalTokens",
}
OMP_USAGE_KEYS = {
    "input_tokens": "input",
    "output_tokens": "output",
    "total_tokens": "totalTokens",
}
ASSISTANT_MESSAGE_EVENTS = ("message_end", "turn_end")
COORDINATION_SECTION = (
    "Coordination:\n"
    "- Cargo commands are queued machine-wide by a build-slot shim; a wait is\n"
    "  normal. Do not kill or retry queued commands, and do not start parallel\n"
    "  cargo runs yourself.\n"
    "- `uv run --python 3.14.9 tools/orch/orch.py board` shows recent notes and\n"
    "  current slot holders; `orch.py slots` shows holders and waiters.\n"
    "- Post notes others should know with `orch.py say \"text\"` (for example\n"
    "  \"changed shared crate X API\"); use `--kind warn` for warnings.\n"
)


@dataclass
class HarnessRun:
    """One harness invocation with captured output and accounting."""

    round: int
    exit_code: int | None
    timed_out: bool
    duration_seconds: float
    stdout: str
    stderr: str
    cost_usd: float | None = None
    input_tokens: int | None = None
    output_tokens: int | None = None
    total_tokens: int | None = None
    cache_read_tokens: int | None = None
    cache_write_tokens: int | None = None
    error: str | None = None
    oom_killed: bool | None = None

    def to_dict(self) -> dict:
        """Return a JSON-serializable representation."""
        return asdict(self)


def build_footer(task: Task, repo_root: Path | None = None) -> str:
    """Build the shared rules footer appended to every prompt."""
    allowed = ", ".join(task.allowed_paths) or "(none)"
    forbidden = ", ".join(guards.effective_forbidden(task)) or "(none)"
    commands = gate.render_gate_commands(task, repo_root)
    if task.harness == "omp":
        gate_rule = (
            "Subagents only edit (no cargo, no formatters); the orchestrator, the\n"
            "top-level agent, runs the gate commands once at the end of each phase\n"
            "and must not declare done on a red tree. Do not commit.\n"
        )
    else:
        gate_rule = (
            "Do not run formatters, clippy or the full test suite unless the task text\n"
            "explicitly says so; the dispatcher runs the gate. Do not commit.\n"
        )
    return (
        f"Rules: edit only files under: {allowed}. Never edit: {forbidden}.\n"
        "Do not weaken, delete, skip or ignore tests; do not add #[ignore], skips,\n"
        "expected failures or raise test manifests. Do not change IR/ABI contracts.\n"
        + gate_rule
        + "Done means: every acceptance criterion of the task is met and the gate\n"
        f"commands pass: {commands}.\n"
    )


def build_prompt(task: Task, repo_root: Path | None = None) -> str:
    """Build the full harness prompt for the task."""
    footer = build_footer(task, repo_root)
    body = task.body.strip()
    body_part = body + "\n\n" if body else ""
    if task.harness == "omp":
        note = "Subagents edit only; you run the gate once at the end of each phase.\n\n"
        prompt = "orchestrate\n\n" + body_part + note + footer
    else:
        prompt = body_part + footer
    return prompt + "\n" + COORDINATION_SECTION


def harness_env(
    task: Task, repo_root: Path, base: dict[str, str] | None = None
) -> dict[str, str]:
    """Return the harness child environment with coordination enabled.

    An explicit ``base`` is used verbatim (tests and callers keep control);
    without one the harness gets the cargo shim first on PATH plus the lane
    and task ids, so every cargo command it starts is queued machine-wide.
    """
    if base is not None:
        return dict(base)
    return coord.apply_child_env(
        None, task=task.id, lane=coord.lane_name(repo_root)
    )


FIX_LOG_CHAR_LIMIT = 20000
CMD_ARG_LIMIT = 60000


def build_fix_prompt(
    task: Task,
    stage: str,
    log_tail: str,
    round_no: int,
    repo_root: Path | None = None,
) -> str:
    """Build a prompt asking the harness to fix a failed gate stage."""
    tail = log_tail.strip() or "(the stage log is empty)"
    if len(tail) > FIX_LOG_CHAR_LIMIT:
        tail = "[...truncated...]\n" + tail[-FIX_LOG_CHAR_LIMIT:]
    head = (
        f"The gate stage '{stage}' failed during fix round {round_no} of task {task.id}.\n"
        "Continue from your previous changes and fix the failure. Do not hide it by\n"
        "disabling tests or weakening checks.\n\n"
        f"Last 120 lines of the {stage} log:\n{tail}\n\n"
    )
    prefix = "orchestrate\n\n" if task.harness == "omp" else ""
    return prefix + head + build_footer(task, repo_root)


def build_command(task: Task, prompt_arg: str, effort: str = "max") -> list[str]:
    """Build the harness argument vector for one invocation.

    omp runs in RPC mode: the prompt travels over stdin as a ``prompt``
    command, so no prompt argument is placed on the command line.  The
    ``--max-time``/``--max-cost`` flags still apply in RPC mode (omp arms the
    agent deadline and the session cost gate); the dispatcher's own wall-clock
    timeout remains the backstop.
    """
    if task.harness == "omp":
        return [
            "omp",
            "--mode",
            "rpc",
            "--no-session",
            "--auto-approve",
            "--thinking",
            "max",
            "--max-time",
            f"{task.max_minutes:g}m",
            "--max-cost",
            f"{task.max_cost_usd:g}",
        ]
    return [
        "cmd",
        "-p",
        prompt_arg,
        "--output-format",
        "json",
        "--yolo",
        "--skip-onboarding",
        "--no-session",
        "--max-turns",
        str(task.max_turns),
        "--effort",
        effort,
        *(["--model", task.model] if task.model else []),
    ]


def prepare_prompt_arg(task: Task, prompt: str, task_dir: Path, round_no: int) -> str:
    """Write the prompt to task_dir and return the harness argument."""
    name = "prompt.txt" if round_no == 0 else f"prompt-fix{round_no}.txt"
    path = Path(task_dir) / name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(prompt, encoding="utf-8")
    if task.harness == "omp" and len(prompt.encode("utf-8")) > PROMPT_FILE_LIMIT:
        return "@" + str(path.resolve())
    if task.harness == "cmd" and len(prompt.encode("utf-8")) > CMD_ARG_LIMIT:
        # argv entries are limited (~128 KiB on Linux): hand over by file.
        return (
            f"Read the file {path.resolve()} completely and carry out the "
            "instructions in it exactly; it is your full task prompt."
        )
    return prompt


def cached_cmd_effort(repo_root: Path) -> str | None:
    """Return the cached cmd --effort choice when present."""
    try:
        data = json.loads((Path(repo_root) / PROBE_CACHE).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    effort = data.get("cmd_effort") if isinstance(data, dict) else None
    return effort if effort in ("max", "high") else None


def resolve_cmd_effort(repo_root: Path) -> str:
    """Probe once and cache the cmd --effort value supported here."""
    cached = cached_cmd_effort(repo_root)
    if cached is not None:
        return cached
    effort = "max"
    help_text = ""
    try:
        proc = subprocess.run(["cmd", "--help"], capture_output=True, text=True, timeout=60)
        help_text = (proc.stdout or "") + (proc.stderr or "")
    except (OSError, subprocess.TimeoutExpired):
        help_text = ""
    if "--effort" in help_text:
        section = help_text.split("--effort", 1)[1].split("--", 1)[0]
        if "max" not in section:
            effort = "high"
    cache_path = Path(repo_root) / PROBE_CACHE
    cache_path.parent.mkdir(parents=True, exist_ok=True)
    digest = hashlib.sha256(help_text.encode("utf-8")).hexdigest()
    entry = {"cmd_effort": effort, "help_sha256": digest}
    try:
        cache_path.write_text(json.dumps(entry) + "\n", encoding="utf-8")
    except OSError:
        pass
    return effort


def collect_numbers(value: object, depth: int) -> dict[str, float | int]:
    """Walk a JSON value and collect the first accounting numbers found."""
    found: dict[str, float | int] = {}
    if depth > 6:
        return found
    if isinstance(value, dict):
        for key, item in value.items():
            for target, candidates in ACCOUNTING_KEYS.items():
                if key in candidates and target not in found and _is_number(item):
                    found[target] = item
            if isinstance(item, (dict, list)):
                for sub_key, sub_value in collect_numbers(item, depth + 1).items():
                    found.setdefault(sub_key, sub_value)
    elif isinstance(value, list):
        for item in value:
            for sub_key, sub_value in collect_numbers(item, depth + 1).items():
                found.setdefault(sub_key, sub_value)
    return found


def _is_number(value: object) -> bool:
    """Return True for non-boolean int or float values."""
    return isinstance(value, (int, float)) and not isinstance(value, bool)


def _int_value(value: object) -> int | None:
    """Return an integer for a non-boolean numeric value, else None."""
    if isinstance(value, bool):
        return None
    if isinstance(value, int):
        return value
    if isinstance(value, float) and value.is_integer():
        return int(value)
    return None


def empty_accounting() -> dict[str, float | int | None]:
    """Return the accounting record with every field unknown."""
    return {
        "cost_usd": None,
        "input_tokens": None,
        "output_tokens": None,
        "total_tokens": None,
        "cache_read_tokens": None,
        "cache_write_tokens": None,
    }


def omp_message_key(message: dict) -> str | None:
    """Return the de-duplication key of one assistant message."""
    for field_name in ("responseId", "timestamp", "id"):
        value = message.get(field_name)
        if isinstance(value, (str, int, float)) and not isinstance(value, bool):
            return f"{field_name}:{value}"
    return None


def omp_usage_totals(message: dict, totals: dict[str, float | int]) -> None:
    """Add one assistant message's usage onto the running totals."""
    usage = message.get("usage")
    if not isinstance(usage, dict):
        return
    for target, key in OMP_USAGE_KEYS.items():
        value = _int_value(usage.get(key))
        if value is not None:
            totals[target] = int(totals.get(target) or 0) + value
    cost = usage.get("cost")
    total_cost = cost.get("total") if isinstance(cost, dict) else None
    if _is_number(total_cost):
        totals["cost_usd"] = float(totals.get("cost_usd") or 0.0) + float(total_cost)
    for target, key in (
        ("cache_read_tokens", "cacheRead"),
        ("cache_write_tokens", "cacheWrite"),
    ):
        value = _int_value(usage.get(key))
        if value is not None:
            totals[target] = int(totals.get(target) or 0) + value


def parse_omp_accounting(lines: list[str]) -> dict[str, float | int | None] | None:
    """Sum usage of every assistant message an omp JSON stream reports.

    omp emits ``message_end`` and ``turn_end`` for the same assistant message
    and also repeats every message inside ``agent_end``, so messages are keyed
    by ``responseId`` (falling back to the timestamp) and counted once.  The
    cache fields that appear only in ``cost`` are summed from the token keys.
    """
    totals: dict[str, float | int] = {}
    seen: set[str] = set()
    found = False
    anonymous: list[dict] = []
    for line in lines:
        stripped = line.strip()
        if not stripped.startswith("{"):
            continue
        try:
            data = json.loads(stripped)
        except ValueError:
            continue
        if not isinstance(data, dict):
            continue
        if data.get("type") == "agent_end" and isinstance(data.get("messages"), list):
            candidates = [item for item in data["messages"] if isinstance(item, dict)]
        elif data.get("type") in ASSISTANT_MESSAGE_EVENTS and isinstance(
            data.get("message"), dict
        ):
            candidates = [data["message"]]
        else:
            continue
        for message in candidates:
            if message.get("role") != "assistant":
                continue
            key = omp_message_key(message)
            if key is not None:
                if key in seen:
                    continue
                seen.add(key)
            elif message in anonymous:
                continue
            else:
                anonymous.append(message)
            if isinstance(message.get("usage"), dict):
                found = True
            omp_usage_totals(message, totals)
    if not found:
        return None
    result = empty_accounting()
    result.update(totals)
    input_tokens = result["input_tokens"]
    output_tokens = result["output_tokens"]
    if result["total_tokens"] is None and input_tokens is not None and output_tokens is not None:
        result["total_tokens"] = int(input_tokens) + int(output_tokens)
    return result


def parse_cmd_accounting(lines: list[str]) -> dict[str, float | int | None] | None:
    """Read the token usage of the final cmd ``result`` line.

    cmd reports token counts only; the monetary cost is not in its output, so
    ``cost_usd`` stays None rather than pretending a zero cost is known.
    """
    for line in reversed(lines):
        stripped = line.strip()
        if not stripped.startswith("{"):
            continue
        try:
            data = json.loads(stripped)
        except ValueError:
            continue
        if not isinstance(data, dict) or data.get("type") != "result":
            continue
        result = empty_accounting()
        generic = collect_numbers(data, 0)
        cost = generic.get("cost_usd")
        if cost is not None:
            result["cost_usd"] = cost
        usage = data.get("usage")
        if isinstance(usage, dict):
            for target, key in CMD_USAGE_KEYS.items():
                value = _int_value(usage.get(key))
                if value is not None:
                    result[target] = value
            for target in ("cache_read_tokens", "cache_write_tokens"):
                result[target] = _int_value(usage.get(target))
            cache_read = _int_value(usage.get("cacheReadTokens"))
            cache_write = _int_value(usage.get("cacheWriteTokens"))
            if cache_read is not None or cache_write is not None:
                result["cache_read_tokens"] = cache_read
                result["cache_write_tokens"] = cache_write
        for target in ("cost_usd", "input_tokens", "output_tokens", "total_tokens"):
            if result[target] is None and target in generic:
                result[target] = generic[target]
        input_tokens = result["input_tokens"]
        output_tokens = result["output_tokens"]
        if (
            result["total_tokens"] is None
            and input_tokens is not None
            and output_tokens is not None
        ):
            result["total_tokens"] = int(input_tokens) + int(output_tokens)
        return result
    return None


def parse_harness_output(path: Path) -> dict[str, float | int | None]:
    """Extract cost and token numbers from a harness JSON-lines file."""
    try:
        lines = Path(path).read_text(encoding="utf-8", errors="replace").splitlines()
    except OSError:
        return empty_accounting()
    omp = parse_omp_accounting(lines)
    if omp is not None:
        return omp
    cmd = parse_cmd_accounting(lines)
    if cmd is not None:
        return cmd
    result = empty_accounting()
    for line in reversed(lines[-200:]):
        stripped = line.strip()
        if not stripped.startswith("{"):
            continue
        try:
            data = json.loads(stripped)
        except ValueError:
            continue
        for key, value in collect_numbers(data, 0).items():
            if result[key] is None:
                result[key] = value
        if all(result[key] is not None for key in ACCOUNTING_KEYS):
            break
    input_tokens = result["input_tokens"]
    output_tokens = result["output_tokens"]
    if result["total_tokens"] is None and input_tokens is not None and output_tokens is not None:
        result["total_tokens"] = input_tokens + output_tokens
    return result


def kill_process_group(process: subprocess.Popen) -> None:
    """Kill the harness process group after a timeout."""
    try:
        os.killpg(process.pid, signal.SIGKILL)
    except (ProcessLookupError, PermissionError):
        pass


def read_log_tail(path: Path, count: int = 120) -> str:
    """Return the last count lines of a log file."""
    try:
        text = Path(path).read_text(encoding="utf-8", errors="replace")
    except OSError:
        return ""
    return "\n".join(text.splitlines()[-count:])


def rpc_prompt_message(prompt_arg: str) -> str:
    """Return the prompt text to send as the RPC ``prompt`` command.

    Large prompts are passed to the process through an ``@file`` argument in
    print mode; in RPC mode the file is read back and sent in the command.
    """
    if prompt_arg.startswith("@"):
        try:
            return Path(prompt_arg[1:]).read_text(encoding="utf-8")
        except OSError:
            return prompt_arg
    return prompt_arg


class _RpcEventReader(threading.Thread):
    """Copy an omp RPC stdout stream to the output file and watch its events."""

    def __init__(
        self,
        stream,
        out_handle,
        prompt_id: str,
        send_json,
        err_handle,
    ) -> None:
        super().__init__(name="orch-omp-rpc", daemon=True)
        self.stream = stream
        self.out_handle = out_handle
        self.prompt_id = prompt_id
        self.send_json = send_json
        self.err_handle = err_handle
        self.finished = threading.Event()
        self.eof = threading.Event()
        self.prompt_status: str | None = None
        self.prompt_seen = False
        self.error: str | None = None

    def run(self) -> None:
        """Read lines until EOF, persisting every one before handling it."""
        try:
            for line in self.stream:
                self.out_handle.write(line)
                self.out_handle.flush()
                self._handle_line(line)
        except (OSError, ValueError) as exc:
            try:
                self.err_handle.write(f"rpc stream error: {exc}\n")
            except (OSError, ValueError):
                pass
        finally:
            self.eof.set()

    def _handle_line(self, line: str) -> None:
        """Track prompt completion and answer extension dialogs."""
        stripped = line.strip()
        if not stripped or not stripped.startswith("{"):
            return
        try:
            event = json.loads(stripped)
        except ValueError:
            return
        if not isinstance(event, dict):
            return
        etype = event.get("type")
        if etype == "prompt_result" and event.get("id") == self.prompt_id:
            self.prompt_seen = True
            self.prompt_status = str(event.get("status") or "")
            if event.get("sessionSettled") is False:
                return
            self.finished.set()
        elif etype == "session_settled" and self.prompt_seen:
            self.finished.set()
        elif (
            etype == "response"
            and event.get("command") == "prompt"
            and event.get("id") == self.prompt_id
            and event.get("success") is False
        ):
            self.prompt_seen = True
            self.prompt_status = "error"
            self.error = str(event.get("error") or "prompt command rejected")
            self.finished.set()
        elif etype == "extension_ui_request":
            self._cancel_dialog(event)

    def _cancel_dialog(self, event: dict) -> None:
        """Cancel extension dialogs a headless dispatcher cannot answer."""
        if event.get("method") not in CANCEL_UI_METHODS:
            return
        request_id = event.get("id")
        if not isinstance(request_id, str) or not request_id:
            return
        self.send_json(
            {"type": "extension_ui_response", "id": request_id, "cancelled": True}
        )


def control_handler(send_json, task_dir: Path, round_no: int):
    """Build the control-line handler for one RPC run."""

    def handle(line: str) -> str:
        kind, text = control.parse_request(line)
        if kind in ("steer", "followup"):
            if not text:
                return "err: empty message"
            command_type = "steer" if kind == "steer" else "follow_up"
            ok = send_json({"type": command_type, "message": text})
            reply = "ok" if ok else "err: run is finishing"
        elif kind == "abort":
            ok = send_json({"type": "abort"})
            reply = "ok" if ok else "err: run is finishing"
        else:
            return f"err: unknown command '{kind or '?'}' (use steer, followup or abort)"
        control.append_log(task_dir, kind, text, reply, round_no=round_no)
        return reply

    return handle


def _wait_after_kill(process: subprocess.Popen, timeout: float = 10.0) -> int | None:
    """Wait for a killed harness, escalating only when it still lingers."""
    try:
        return process.wait(timeout=timeout)
    except subprocess.TimeoutExpired:
        try:
            process.kill()
        except OSError:
            pass
        try:
            return process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            return None


def _run_plain(
    command: list[str],
    cwd: Path,
    out_handle,
    err_handle,
    env: dict[str, str],
    timeout_seconds: float,
    label: str,
) -> tuple[int | None, bool, str | None]:
    """Run a non-RPC harness with a hard wall-clock timeout."""
    try:
        process = subprocess.Popen(
            command,
            cwd=cwd,
            stdin=subprocess.DEVNULL,
            stdout=out_handle,
            stderr=err_handle,
            text=True,
            start_new_session=True,
            env=env,
        )
    except OSError as exc:
        err_handle.write(f"cannot start harness: {exc}\n")
        return None, False, f"cannot start harness '{label}': {exc}"
    try:
        return process.wait(timeout=timeout_seconds), False, None
    except subprocess.TimeoutExpired:
        kill_process_group(process)
        return process.wait(), True, None


def _run_rpc(
    task: Task,
    command: list[str],
    prompt_arg: str,
    cwd: Path,
    task_dir: Path,
    round_no: int,
    out_handle,
    err_handle,
    env: dict[str, str],
    timeout_seconds: float,
) -> tuple[int | None, bool, str | None]:
    """Run omp in RPC mode: prompt over stdin, end on ``prompt_result``."""
    try:
        process = subprocess.Popen(
            command,
            cwd=cwd,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=err_handle,
            text=True,
            bufsize=1,
            start_new_session=True,
            env=env,
        )
    except OSError as exc:
        err_handle.write(f"cannot start harness: {exc}\n")
        return None, False, f"cannot start harness '{task.harness}': {exc}"
    stdin_state = {"open": True}
    stdin_lock = threading.Lock()

    def send_json(payload: dict) -> bool:
        data = json.dumps(payload) + "\n"
        with stdin_lock:
            if not stdin_state["open"] or process.stdin is None:
                return False
            try:
                process.stdin.write(data)
                process.stdin.flush()
                return True
            except (OSError, ValueError):
                stdin_state["open"] = False
                return False

    def close_stdin() -> None:
        with stdin_lock:
            stdin_state["open"] = False
            if process.stdin is not None:
                try:
                    process.stdin.close()
                except (OSError, ValueError):
                    pass

    prompt_id = f"orch-prompt-{round_no}"
    reader = _RpcEventReader(process.stdout, out_handle, prompt_id, send_json, err_handle)
    reader.start()
    server: control.ControlServer | None = None
    exit_code: int | None = None
    timed_out = False
    try:
        server = control.ControlServer(
            control.control_path(task_dir), control_handler(send_json, task_dir, round_no)
        )
        try:
            server.start()
        except control.ControlError as exc:
            server = None
            err_handle.write(f"warning: steering unavailable: {exc}\n")
        send_json(
            {"id": prompt_id, "type": "prompt", "message": rpc_prompt_message(prompt_arg)}
        )
        deadline = time.monotonic() + timeout_seconds
        while True:
            if reader.finished.wait(timeout=RPC_POLL_SECONDS):
                break
            if reader.eof.is_set() or process.poll() is not None:
                break
            if time.monotonic() >= deadline:
                timed_out = True
                break
        if timed_out:
            kill_process_group(process)
            exit_code = _wait_after_kill(process)
        else:
            close_stdin()
            try:
                exit_code = process.wait(timeout=RPC_SHUTDOWN_GRACE)
            except subprocess.TimeoutExpired:
                kill_process_group(process)
                exit_code = _wait_after_kill(process)
    except BaseException:
        kill_process_group(process)
        raise
    finally:
        if server is not None:
            server.close()
        close_stdin()
    reader.join(timeout=5)
    if process.stdout is not None:
        try:
            process.stdout.close()
        except (OSError, ValueError):
            pass
    return exit_code, timed_out, reader.error


def run_harness(
    task: Task,
    prompt_arg: str,
    repo_root: Path,
    task_dir: Path,
    round_no: int,
    effort: str = "max",
    env: dict[str, str] | None = None,
    mem_max: str | None = None,
) -> HarnessRun:
    """Run the harness once with a hard timeout and file-captured output.

    omp runs in RPC mode with an open stdin and a steering socket; cmd is
    unchanged.  Both run inside a memory-limited systemd user scope when one
    is available (``HYDRO_AGENT_MEM_MAX``).
    """
    command = build_command(task, prompt_arg, effort)
    child_env = harness_env(task, repo_root, env)
    suffix = "" if round_no == 0 else f".fix{round_no}"
    out_path = Path(task_dir) / f"{task.harness}{suffix}.out.jsonl"
    err_path = Path(task_dir) / f"{task.harness}{suffix}.err.log"
    out_path.parent.mkdir(parents=True, exist_ok=True)
    unit = scope.unit_name(coord.lane_name(repo_root), task.id, round_no)
    started = time.monotonic()
    exit_code: int | None = None
    timed_out = False
    error: str | None = None
    oom_killed: bool | None = None
    wrapped = False
    with out_path.open("w", encoding="utf-8") as out_handle:
        with err_path.open("w", encoding="utf-8") as err_handle:
            launch = scope.wrap(command, unit, mem_max)
            if launch is None:
                err_handle.write(
                    "warning: systemd user scopes unavailable; running without a "
                    f"memory limit ({scope.MEM_ENV}={scope.mem_max(mem_max)} not enforced)\n"
                )
                err_handle.flush()
                launch = command
            else:
                wrapped = True
                scope.reset_unit(unit)
            if task.harness == "omp":
                exit_code, timed_out, error = _run_rpc(
                    task,
                    launch,
                    prompt_arg,
                    repo_root,
                    task_dir,
                    round_no,
                    out_handle,
                    err_handle,
                    child_env,
                    task.max_minutes * 60,
                )
            else:
                exit_code, timed_out, error = _run_plain(
                    launch,
                    repo_root,
                    out_handle,
                    err_handle,
                    child_env,
                    task.max_minutes * 60,
                    task.harness,
                )
            if wrapped:
                if timed_out:
                    scope.stop_unit(unit)
                    oom_killed = scope.oom_killed(unit)
                else:
                    oom_killed = scope.oom_killed(unit)
                    scope.stop_unit(unit)
    duration = round(time.monotonic() - started, 3)
    numbers = parse_harness_output(out_path)
    if all(value is None for value in numbers.values()):
        numbers = parse_harness_output(err_path)
    return HarnessRun(
        round=round_no,
        exit_code=exit_code,
        timed_out=timed_out,
        duration_seconds=duration,
        stdout=str(out_path),
        stderr=str(err_path),
        cost_usd=numbers["cost_usd"],
        input_tokens=numbers["input_tokens"],
        output_tokens=numbers["output_tokens"],
        total_tokens=numbers["total_tokens"],
        cache_read_tokens=numbers["cache_read_tokens"],
        cache_write_tokens=numbers["cache_write_tokens"],
        error=error,
        oom_killed=oom_killed,
    )
