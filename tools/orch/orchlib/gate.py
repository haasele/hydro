"""Gate stages: cargo checks, official CPython tests and compatibility."""

from __future__ import annotations

import json
import os
import shlex
import subprocess
import sys
import time
from dataclasses import asdict, dataclass, field
from pathlib import Path

from . import coord, guards
from . import task as task_module
from .task import Task

# The `regress` stage lives in this module, but task-file validation owns the
# stage allowlist.  Register it here so task files can select it without a
# second copy of the list drifting out of sync.
if "regress" not in task_module.KNOWN_STAGES:
    task_module.KNOWN_STAGES = (*task_module.KNOWN_STAGES, "regress")

try:  # tools/orch is on sys.path for orch.py and the test suite
    import baseline as official_baseline
except ImportError:  # pragma: no cover - direct orchlib imports
    official_baseline = None

STAGE_TIMEOUT_SECONDS = 40 * 60
OFFICIAL_RESULTS = Path(".hydro/official/results.jsonl")
BASELINE_PATH = Path("tests/orch/baseline.json")
RELEVANT_PATH = Path("tests/orch/relevant.json")
REGRESS_SAMPLE_SIZE = 12
OFFICIAL_STAGES = ("official", "regress")
# Higher is worse.  ``expected_fail``/``cpython_fail`` are absent on purpose:
# those tests are excluded from triage and never compared.  ``error`` and
# ``memkill`` are harness/host failures and never trusted, in the record or in
# the baseline, so they always fail the stage.
STATUS_RANK = {
    "hydro_pass": 0,
    "hydro_fail": 1,
    "timeout": 2,
    "zero_tests": 2,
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


def gate_env(
    override: dict[str, str] | None = None,
    task: Task | None = None,
    lane: str | None = None,
) -> dict[str, str]:
    """Return the environment for gate commands with cargo on PATH.

    Without an override the child gets the cargo shim first on PATH and the
    coordination variables; an explicit override is used verbatim so tests
    and callers keep full control of the environment.
    """
    if override is not None:
        return dict(override)
    env = dict(os.environ)
    cargo_bin = os.path.expanduser("~/.cargo/bin")
    env["PATH"] = cargo_bin + os.pathsep + env.get("PATH", "")
    return coord.apply_child_env(
        env, task=task.id if task is not None else None, lane=lane
    )


def stage_env(
    stage: str,
    repo_root: Path,
    override: dict[str, str] | None = None,
    task: Task | None = None,
) -> dict[str, str]:
    """Return the stage environment, pinning HYDRO_BIN for triage stages.

    The official/regress stages must exercise the Hydro binary built from the
    tree under test.  In a lane layout ``../tea`` is the lane's own Tea
    worktree, so its release binary is pinned via HYDRO_BIN; without a sibling
    Tea checkout the environment is left untouched.  Without an override the
    environment also carries the cargo shim and lane/task coordination vars.
    """
    env = gate_env(override, task, coord.lane_name(repo_root))
    if stage in OFFICIAL_STAGES:
        tea = tea_repo(repo_root)
        if tea.is_dir():
            env["HYDRO_BIN"] = str(tea / "target" / "release" / "tea")
    return env


def with_slot_command(argv: list[str]) -> list[str]:
    """Wrap a command so it holds a build slot via ``orch.py with-slot``."""
    orch_py = Path(__file__).resolve().parents[1] / "orch.py"
    return [sys.executable, str(orch_py), "with-slot", "--", *argv]


def scope_args(task: Task) -> list[str]:
    """Return cargo scope arguments for the task's crates."""
    if not task.crates:
        return ["--workspace"]
    args: list[str] = []
    for crate in task.crates:
        args.extend(["-p", crate])
    return args


def triage_command(only: list[str], *, timeout: str) -> list[str]:
    """Build the relevance-filtered triage runner command line."""
    argv = [
        "uv",
        "run",
        "--python",
        "3.14.9",
        "scripts/cpython_triage.py",
        "--relevant",
    ]
    if only:
        argv.extend(["--only", ",".join(only)])
    argv.extend(["--workers", "1", "--timeout", timeout])
    return argv


def tea_repo(repo_root: Path) -> Path:
    """Return the sibling Tea checkout path for a Hydro repo."""
    return Path(repo_root).parent / "tea"


def tea_skip_reason(repo_root: Path) -> str | None:
    """Return why the Tea build must be skipped here, or None to build it.

    A lane keeps ``tea`` and ``hydro`` as siblings exactly like the canonical
    checkout, so the stage runs whenever a sibling Tea checkout exists next
    to the repository under test.  An ad-hoc worktree without one is skipped.
    """
    tea = tea_repo(repo_root)
    if not tea.is_dir():
        return f"no Tea checkout at {tea}"
    return None


def stage_commands(stage: str, task: Task, repo_root: Path) -> list[list[str]]:
    """Return the command lines for one gate stage."""
    if stage == "fmt":
        return [["cargo", "fmt", "--all", "--", "--check"]]
    if stage == "clippy":
        return [
            ["cargo", "clippy", *scope_args(task), "--all-targets", "--", "-D", "warnings"]
        ]
    if stage == "nextest":
        return [["cargo", "nextest", "run", "--no-fail-fast", *scope_args(task)]]
    if stage == "build":
        return [["cargo", "build", "--release", "-p", "hydro-runtime"]]
    if stage == "tea":
        return [["cargo", "build", "--release", "--manifest-path", "../tea/Cargo.toml"]]
    if stage == "official":
        return [triage_command(list(task.tests), timeout="120")]
    if stage == "regress":
        sample = regress_sample(load_baseline(repo_root), load_relevant_names(repo_root))
        return [triage_command(sample, timeout="120")]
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
        if stage == "tea":
            if repo_root is None:
                rendered.append("cargo build --release --manifest-path ../tea/Cargo.toml")
                continue
            reason = tea_skip_reason(repo_root)
            if reason is not None:
                rendered.append(f"tea skipped ({reason})")
                continue
            rendered.append("cargo build --release --manifest-path ../tea/Cargo.toml")
            continue
        if stage == "regress":
            if repo_root is None:
                rendered.append(
                    "regress (first 12 sorted hydro_pass tests from tests/orch/baseline.json)"
                )
                continue
            sample = regress_sample(load_baseline(repo_root), load_relevant_names(repo_root))
            if not sample:
                rendered.append("regress (no hydro_pass sample)")
                continue
            rendered.append(shlex.join(triage_command(sample, timeout="120")))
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
    if stage == "tea":
        return tea_skip_reason(repo_root)
    if stage == "regress":
        sample = regress_sample(load_baseline(repo_root), load_relevant_names(repo_root))
        if not sample:
            return "no relevant hydro_pass tests in the baseline"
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


def load_relevant(repo_root: Path) -> tuple[set[str] | None, dict[str, dict]]:
    """Return (relevant set, excluded map); the set is None when absent."""
    path = Path(repo_root) / RELEVANT_PATH
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None, {}
    if not isinstance(data, dict):
        return None, {}
    names = data.get("relevant")
    if not isinstance(names, list):
        return None, {}
    relevant = {name for name in names if isinstance(name, str)}
    excluded = data.get("excluded")
    if not isinstance(excluded, dict):
        excluded = {}
    return relevant, {
        name: entry for name, entry in excluded.items() if isinstance(entry, dict)
    }


def load_relevant_names(repo_root: Path) -> set[str] | None:
    """Return the relevant set, or None when the manifest is absent."""
    relevant, _ = load_relevant(repo_root)
    return relevant


def check_relevance(tests: list[str], repo_root: Path) -> str | None:
    """Return a failure message when a listed test is excluded, else None."""
    relevant, excluded = load_relevant(repo_root)
    if relevant is None:
        return (
            f"{RELEVANT_PATH} is missing or malformed; write it with "
            "`python3 tools/orch/baseline.py relevant`"
        )
    problems: list[str] = []
    for test in tests:
        name = test if test.endswith(".py") else test + ".py"
        if name in relevant:
            continue
        entry = excluded.get(name) or excluded.get(test) or {}
        reason = entry.get("reason") or "not listed in relevant.json"
        problems.append(f"{name} is excluded ({reason})")
    return "; ".join(problems) if problems else None


def regress_sample(baseline: dict[str, dict], relevant: set[str] | None) -> list[str]:
    """Return the fixed sample: the first 12 sorted relevant hydro_pass names.

    ``relevant=None`` means the manifest is absent, so every baseline name
    qualifies; an empty set means nothing is relevant and the sample is empty.
    """
    names = sorted(
        name
        for name, entry in baseline.items()
        if isinstance(entry, dict)
        and entry.get("status") == "hydro_pass"
        and (relevant is None or name in relevant)
    )
    return names[:REGRESS_SAMPLE_SIZE]


def _record_counts(record: dict) -> dict[str, int | None]:
    """Return the record's ran/failed counts; parsed from its log if needed."""
    ran, failed = record.get("ran"), record.get("failed")
    if isinstance(ran, int) and not isinstance(ran, bool) and isinstance(failed, int):
        return {"ran": ran, "failed": failed}
    log = record.get("log")
    if official_baseline is None or not isinstance(log, str) or not log:
        return {}
    try:
        text = Path(log).read_text(encoding="utf-8", errors="replace")
    except OSError:
        return {}
    return official_baseline.parse_counts(text)


def _counts_worse(record: dict, limit: dict) -> str | None:
    """Compare ran/failed counts when both sides parse; return a detail."""
    counts = _record_counts(record)
    details: list[str] = []
    record_ran, limit_ran = counts.get("ran"), limit.get("ran")
    if isinstance(record_ran, int) and isinstance(limit_ran, int) and record_ran < limit_ran:
        details.append(f"ran {record_ran} < baseline {limit_ran}")
    record_failed, limit_failed = counts.get("failed"), limit.get("failed")
    if (
        isinstance(record_failed, int)
        and isinstance(limit_failed, int)
        and record_failed > limit_failed
    ):
        details.append(f"failed {record_failed} > baseline {limit_failed}")
    return ", ".join(details) or None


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
            counts = _counts_worse(record, limit)
            if counts is None:
                continue
            problems.append(f"{name}: {status} but {counts}")
            continue
        problems.append(f"{name}: {status or 'no result'} (baseline {baseline_status or 'none'})")
    return (not problems, problems)


def apply_fmt(
    repo_root: Path,
    task_dir: Path,
    stage_timeout: float = STAGE_TIMEOUT_SECONDS,
    env: dict[str, str] | None = None,
    task: Task | None = None,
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
        stage_env("fmt", repo_root, env, task),
    )
    duration = round(time.monotonic() - started, 3)
    chunks.append(f"# stage: fmt-apply\n# status: {status}\n# exit: {exit_code}\n")
    _write_log(log_path, "".join(chunks))
    return StageResult("fmt-apply", status, exit_code, duration, str(log_path), note)


def _stage_tests(stage: str, task: Task, repo_root: Path) -> list[str]:
    """Return the test names one official-style stage evaluates."""
    if stage == "official":
        return list(task.tests)
    return regress_sample(load_baseline(repo_root), load_relevant_names(repo_root))


def _stage_precheck(stage: str, tests: list[str], repo_root: Path) -> str | None:
    """Return a failure message when the stage must not run."""
    if stage not in OFFICIAL_STAGES:
        return None
    if stage == "official" and tests:
        return check_relevance(tests, repo_root)
    return None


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
    tests = _stage_tests(stage, task, repo_root)
    precheck = _stage_precheck(stage, tests, repo_root)
    if precheck is not None:
        note = precheck[:500]
        _write_log(log_path, f"# stage: {stage}\n# status: fail\n# note: {note}\n")
        return StageResult(stage, "fail", None, 0.0, str(log_path), note)
    previous = read_official_lines(repo_root) if stage in OFFICIAL_STAGES else []
    started = time.monotonic()
    stage_environment = stage_env(stage, repo_root, env, task)
    commands = stage_commands(stage, task, repo_root)
    if stage in OFFICIAL_STAGES and coord.env_uses_shims(stage_environment):
        commands = [with_slot_command(argv) for argv in commands]
    status, exit_code, chunks, note = _run_commands(
        commands,
        Path(repo_root),
        stage_timeout,
        stage_environment,
    )
    if status == "pass" and stage in OFFICIAL_STAGES:
        records = read_official_records(repo_root, previous)
        ok, problems = evaluate_official(tests, records, load_baseline(repo_root))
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
        applied = apply_fmt(Path(repo_root), task_dir, stage_timeout, env, task)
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
