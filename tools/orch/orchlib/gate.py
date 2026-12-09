"""Gate stages: cargo checks, official CPython tests and compatibility."""

from __future__ import annotations

import json
import os
import shlex
import subprocess
import time
from dataclasses import asdict, dataclass, field
from pathlib import Path

from . import guards
from .task import Task

STAGE_TIMEOUT_SECONDS = 40 * 60
OFFICIAL_RESULTS = Path(".hydro/official/results.jsonl")
BASELINE_PATH = Path("tests/orch/baseline.json")
STATUS_RANK = {
    "hydro_pass": 0,
    "cpython_fail": 1,
    "expected_fail": 2,
    "timeout": 3,
    "hydro_fail": 4,
}


@dataclass
class StageResult:
    """One gate stage result."""

    stage: str
    status: str
    exit_code: int | None
    duration_seconds: float
    log: str
    note: str | None = None

    def to_dict(self) -> dict:
        """Return a JSON-serializable representation."""
        return asdict(self)


@dataclass
class GateOutcome:
    """Gate stage results plus violations found after the fmt pre-step."""

    results: list[StageResult] = field(default_factory=list)
    violations: list[dict] = field(default_factory=list)


def gate_env(override: dict[str, str] | None = None) -> dict[str, str]:
    """Return the environment for gate commands with cargo on PATH."""
    if override is not None:
        return dict(override)
    env = dict(os.environ)
    cargo_bin = os.path.expanduser("~/.cargo/bin")
    env["PATH"] = cargo_bin + os.pathsep + env.get("PATH", "")
    return env


def scope_args(task: Task) -> list[str]:
    """Return cargo scope arguments for the task's crates."""
    if not task.crates:
        return ["--workspace"]
    args: list[str] = []
    for crate in task.crates:
        args.extend(["-p", crate])
    return args


def stage_commands(stage: str, task: Task, repo_root: Path) -> list[list[str]]:
    """Return the command lines for one gate stage."""
    if stage == "fmt":
        return [["cargo", "fmt", "--all", "--", "--check"]]
    if stage == "clippy":
        return [
            ["cargo", "clippy", *scope_args(task), "--all-targets", "--", "-D", "warnings"]
        ]
    if stage == "nextest":
        return [["cargo", "nextest", "run", *scope_args(task)]]
    if stage == "build":
        commands = [["cargo", "build", "--release", "-p", "hydro-runtime"]]
        if (Path(repo_root).parent / "tea").is_dir():
            commands.append(
                ["cargo", "build", "--release", "--manifest-path", "../tea/Cargo.toml"]
            )
        return commands
    if stage == "official":
        return [
            [
                "uv",
                "run",
                "--python",
                "3.14.9",
                "scripts/cpython_triage.py",
                "--only",
                ",".join(task.tests),
                "--workers",
                "1",
                "--timeout",
                "120",
            ]
        ]
    if stage == "compat":
        return [["bash", "scripts/verify.sh", "--quick"]]
    raise ValueError(f"unknown gate stage: {stage}")


def render_gate_commands(task: Task, repo_root: Path | None = None) -> str:
    """Render the task gate stages as readable shell commands."""
    if not task.gate:
        return "none"
    rendered: list[str] = []
    for stage in task.gate:
        if stage == "official" and not task.tests:
            rendered.append("official (no tests listed)")
            continue
        if stage == "compat":
            rendered.append("scripts/verify.sh --quick")
            continue
        if stage == "build" and repo_root is None:
            rendered.append("cargo build --release -p hydro-runtime")
            continue
        for argv in stage_commands(stage, task, repo_root or Path.cwd()):
            rendered.append(shlex.join(argv))
    return "; ".join(rendered)


def _skip_note(stage: str, task: Task, repo_root: Path) -> str | None:
    """Return a skip reason for stages that are not applicable."""
    if stage == "compat" and not (Path(repo_root) / "scripts" / "verify.sh").is_file():
        return "scripts/verify.sh not present"
    if stage == "official" and not task.tests:
        return "no official tests listed"
    return None


def _timeout_text(exc: subprocess.TimeoutExpired) -> str:
    """Return captured output from a timeout exception."""
    parts: list[str] = []
    for value in (exc.stdout, exc.stderr):
        if isinstance(value, bytes):
            parts.append(value.decode("utf-8", "replace"))
        elif isinstance(value, str):
            parts.append(value)
    return "".join(parts) + "\n"


def _run_commands(
    commands: list[list[str]],
    repo_root: Path,
    timeout_seconds: float,
    env: dict[str, str],
) -> tuple[str, int | None, list[str], str | None]:
    """Run stage commands in order and return status, exit code, log, note."""
    chunks: list[str] = []
    status = "pass"
    exit_code: int | None = 0
    note: str | None = None
    for argv in commands:
        chunks.append(f"$ {shlex.join(argv)}\n")
        try:
            proc = subprocess.run(
                argv,
                cwd=repo_root,
                capture_output=True,
                text=True,
                timeout=timeout_seconds,
                env=env,
            )
        except FileNotFoundError:
            status, exit_code = "error", None
            note = f"command not found: {argv[0]}"
            chunks.append(note + "\n")
            break
        except PermissionError:
            status, exit_code = "error", None
            note = f"command not executable: {argv[0]}"
            chunks.append(note + "\n")
            break
        except subprocess.TimeoutExpired as exc:
            status, exit_code = "fail", None
            note = f"timeout after {timeout_seconds}s"
            chunks.append(_timeout_text(exc))
            break
        chunks.append(proc.stdout or "")
        chunks.append(proc.stderr or "")
        exit_code = proc.returncode
        if proc.returncode != 0:
            status = "fail"
            note = f"{argv[0]} exited {proc.returncode}"
            break
    return status, exit_code, chunks, note


def _write_log(path: Path, text: str) -> None:
    """Write a gate stage log, ignoring write failures."""
    try:
        path.write_text(text, encoding="utf-8")
    except OSError:
        pass


def read_official_lines(repo_root: Path) -> list[str]:
    """Return the raw lines of the official triage checkpoint."""
    path = Path(repo_root) / OFFICIAL_RESULTS
    try:
        return path.read_text(encoding="utf-8", errors="replace").splitlines()
    except OSError:
        return []


def read_official_records(
    repo_root: Path, previous: list[str] | None = None
) -> dict[str, dict]:
    """Read records that were not present in the previous checkpoint snapshot."""
    remaining: dict[str, int] = {}
    for line in previous or []:
        stripped = line.strip()
        if stripped:
            remaining[stripped] = remaining.get(stripped, 0) + 1
    records: dict[str, dict] = {}
    for line in read_official_lines(repo_root):
        stripped = line.strip()
        if not stripped:
            continue
        if remaining.get(stripped, 0) > 0:
            remaining[stripped] -= 1
            continue
        try:
            record = json.loads(stripped)
        except ValueError:
            continue
        if isinstance(record, dict) and isinstance(record.get("name"), str):
            records[record["name"]] = record
    return records


def load_baseline(repo_root: Path) -> dict[str, dict]:
    """Load the optional official-test baseline file."""
    path = Path(repo_root) / BASELINE_PATH
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {}
    return data if isinstance(data, dict) else {}


def evaluate_official(
    tests: list[str],
    records: dict[str, dict],
    baseline: dict[str, dict],
) -> tuple[bool, list[str]]:
    """Check records against hydro_pass or the recorded baseline."""
    problems: list[str] = []
    for test in tests:
        name = test if test.endswith(".py") else test + ".py"
        record = records.get(name) or records.get(test)
        if not isinstance(record, dict):
            record = {}
        status = record.get("status")
        if status == "hydro_pass":
            continue
        limit = baseline.get(name) or baseline.get(test)
        if not isinstance(limit, dict):
            limit = {}
        baseline_status = limit.get("status")
        if (
            isinstance(status, str)
            and status in STATUS_RANK
            and isinstance(baseline_status, str)
            and baseline_status in STATUS_RANK
            and STATUS_RANK[status] <= STATUS_RANK[baseline_status]
        ):
            continue
        problems.append(f"{name}: {status or 'no result'} (baseline {baseline_status or 'none'})")
    return (not problems, problems)


def apply_fmt(
    repo_root: Path,
    task_dir: Path,
    stage_timeout: float = STAGE_TIMEOUT_SECONDS,
    env: dict[str, str] | None = None,
) -> StageResult:
    """Run cargo fmt --all so agents are not penalised for formatting."""
    task_dir = Path(task_dir)
    task_dir.mkdir(parents=True, exist_ok=True)
    log_path = task_dir / "gate-fmt-apply.log"
    started = time.monotonic()
    status, exit_code, chunks, note = _run_commands(
        [["cargo", "fmt", "--all"]],
        Path(repo_root),
        stage_timeout,
        gate_env(env),
    )
    duration = round(time.monotonic() - started, 3)
    chunks.append(f"# stage: fmt-apply\n# status: {status}\n# exit: {exit_code}\n")
    _write_log(log_path, "".join(chunks))
    return StageResult("fmt-apply", status, exit_code, duration, str(log_path), note)


def run_stage(
    stage: str,
    task: Task,
    repo_root: Path,
    task_dir: Path,
    stage_timeout: float = STAGE_TIMEOUT_SECONDS,
    env: dict[str, str] | None = None,
) -> StageResult:
    """Run one gate stage, write its log and return the result."""
    task_dir = Path(task_dir)
    task_dir.mkdir(parents=True, exist_ok=True)
    log_path = task_dir / f"gate-{stage}.log"
    skip_note = _skip_note(stage, task, repo_root)
    if skip_note is not None:
        _write_log(log_path, f"# stage: {stage}\n# status: skipped\n# note: {skip_note}\n")
        return StageResult(stage, "skipped", None, 0.0, str(log_path), skip_note)
    previous = read_official_lines(repo_root) if stage == "official" else []
    started = time.monotonic()
    status, exit_code, chunks, note = _run_commands(
        stage_commands(stage, task, repo_root),
        Path(repo_root),
        stage_timeout,
        gate_env(env),
    )
    if status == "pass" and stage == "official":
        records = read_official_records(repo_root, previous)
        ok, problems = evaluate_official(task.tests, records, load_baseline(repo_root))
        if not ok:
            status, note = "fail", "; ".join(problems)[:500]
    duration = round(time.monotonic() - started, 3)
    chunks.append(f"# stage: {stage}\n# status: {status}\n# exit: {exit_code}\n")
    _write_log(log_path, "".join(chunks))
    return StageResult(stage, status, exit_code, duration, str(log_path), note)


def run_gate(
    task: Task,
    repo_root: Path,
    task_dir: Path,
    stop_on_failure: bool = True,
    stage_timeout: float = STAGE_TIMEOUT_SECONDS,
    env: dict[str, str] | None = None,
    base: str | None = None,
) -> GateOutcome:
    """Run the task's gate stages and return results plus guard violations."""
    outcome = GateOutcome()
    if "fmt" in task.gate:
        applied = apply_fmt(Path(repo_root), task_dir, stage_timeout, env)
        outcome.results.append(applied)
        if applied.status in ("fail", "error"):
            return outcome
        if base is not None:
            outcome.violations = guards.run_guards(Path(repo_root), base, task)
            if outcome.violations:
                return outcome
    for stage in task.gate:
        result = run_stage(stage, task, repo_root, task_dir, stage_timeout, env)
        outcome.results.append(result)
        if stop_on_failure and result.status in ("fail", "error"):
            break
    return outcome
