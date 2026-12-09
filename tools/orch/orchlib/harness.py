"""Prompt construction and harness execution."""

from __future__ import annotations

import hashlib
import json
import os
import signal
import subprocess
import time
from dataclasses import asdict, dataclass
from pathlib import Path

from . import gate, guards
from .task import Task

PROMPT_FILE_LIMIT = 100 * 1024
PROBE_CACHE = Path(".hydro/orch/probe.json")

ACCOUNTING_KEYS = {
    "cost_usd": ("total_cost_usd", "cost_usd", "total_cost", "cost"),
    "input_tokens": ("input_tokens", "prompt_tokens"),
    "output_tokens": ("output_tokens", "completion_tokens"),
    "total_tokens": ("total_tokens", "tokens"),
}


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
    error: str | None = None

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
        return "orchestrate\n\n" + body_part + note + footer
    return body_part + footer


def build_fix_prompt(
    task: Task,
    stage: str,
    log_tail: str,
    round_no: int,
    repo_root: Path | None = None,
) -> str:
    """Build a prompt asking the harness to fix a failed gate stage."""
    tail = log_tail.strip() or "(the stage log is empty)"
    head = (
        f"The gate stage '{stage}' failed during fix round {round_no} of task {task.id}.\n"
        "Continue from your previous changes and fix the failure. Do not hide it by\n"
        "disabling tests or weakening checks.\n\n"
        f"Last 120 lines of the {stage} log:\n{tail}\n\n"
    )
    prefix = "orchestrate\n\n" if task.harness == "omp" else ""
    return prefix + head + build_footer(task, repo_root)


def build_command(task: Task, prompt_arg: str, effort: str = "max") -> list[str]:
    """Build the harness argument vector for one invocation."""
    if task.harness == "omp":
        return [
            "omp",
            "-p",
            "--mode",
            "json",
            "--no-session",
            "--auto-approve",
            "--thinking",
            "max",
            "--max-time",
            f"{task.max_minutes:g}m",
            "--max-cost",
            f"{task.max_cost_usd:g}",
            prompt_arg,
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
    ]


def prepare_prompt_arg(task: Task, prompt: str, task_dir: Path, round_no: int) -> str:
    """Write the prompt to task_dir and return the harness argument."""
    name = "prompt.txt" if round_no == 0 else f"prompt-fix{round_no}.txt"
    path = Path(task_dir) / name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(prompt, encoding="utf-8")
    if task.harness == "omp" and len(prompt.encode("utf-8")) > PROMPT_FILE_LIMIT:
        return "@" + str(path.resolve())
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


def parse_harness_output(path: Path) -> dict[str, float | int | None]:
    """Extract cost and token numbers from JSON lines, best effort."""
    result: dict[str, float | int | None] = {key: None for key in ACCOUNTING_KEYS}
    try:
        lines = Path(path).read_text(encoding="utf-8", errors="replace").splitlines()
    except OSError:
        return result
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
        if all(result[key] is not None for key in result):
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


def run_harness(
    task: Task,
    prompt_arg: str,
    repo_root: Path,
    task_dir: Path,
    round_no: int,
    effort: str = "max",
    env: dict[str, str] | None = None,
) -> HarnessRun:
    """Run the harness once with a hard timeout and file-captured output."""
    command = build_command(task, prompt_arg, effort)
    suffix = "" if round_no == 0 else f".fix{round_no}"
    out_path = Path(task_dir) / f"{task.harness}{suffix}.out.jsonl"
    err_path = Path(task_dir) / f"{task.harness}{suffix}.err.log"
    out_path.parent.mkdir(parents=True, exist_ok=True)
    started = time.monotonic()
    exit_code: int | None = None
    timed_out = False
    error: str | None = None
    with out_path.open("w", encoding="utf-8") as out_handle:
        with err_path.open("w", encoding="utf-8") as err_handle:
            try:
                process = subprocess.Popen(
                    command,
                    cwd=repo_root,
                    stdout=out_handle,
                    stderr=err_handle,
                    text=True,
                    start_new_session=True,
                    env=env,
                )
            except OSError as exc:
                err_handle.write(f"cannot start harness: {exc}\n")
                error = f"cannot start harness '{command[0]}': {exc}"
            else:
                try:
                    exit_code = process.wait(timeout=task.max_minutes * 60)
                except subprocess.TimeoutExpired:
                    timed_out = True
                    kill_process_group(process)
                    exit_code = process.wait()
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
        error=error,
    )
