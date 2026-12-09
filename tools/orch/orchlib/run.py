"""The run, gate, guards and ledger commands."""

from __future__ import annotations

import json
import shlex
import shutil
import sys
import time
from dataclasses import dataclass, field
from pathlib import Path

from . import gate, git, guards, harness, ledger, lock
from .task import Task, TaskError, load_task

EXIT_CODES = {"green": 0, "red": 1, "rejected": 1, "error": 2}


class OrchError(RuntimeError):
    """Raised for dispatcher preconditions and harness failures."""


def resolve_repo(override: str | None) -> Path | None:
    """Return the repository root for a --repo override or the current directory."""
    start = Path(override).expanduser() if override else Path.cwd()
    if not start.is_dir():
        return None
    return git.repo_root(start.resolve())


@dataclass
class RunContext:
    """Mutable state for one dispatcher run."""

    task: Task
    repo_root: Path
    base: str
    original_branch: str
    branch: str
    task_dir: Path
    effort: str = "max"
    status: str = "error"
    error: str | None = None
    rounds: int = 0
    head: str = ""
    stages: list[gate.StageResult] = field(default_factory=list)
    violations: list[dict] = field(default_factory=list)
    harness_runs: list[harness.HarnessRun] = field(default_factory=list)
    branch_created: bool = False
    started: float = field(default_factory=time.monotonic)


def cmd_run(
    task_file: str, merge: bool, dry_run: bool, repo: str | None = None
) -> int:
    """Run one task through the dispatcher."""
    root = resolve_repo(repo)
    if root is None:
        print("orch: error: not inside a git repository", file=sys.stderr)
        return 2
    try:
        task = load_task(task_file)
    except TaskError as exc:
        print(f"orch: error: {exc}", file=sys.stderr)
        return 2
    if dry_run:
        return _dry_run(task, root)
    try:
        return _execute_run(task, root, merge)
    except git.GitError as exc:
        print(f"orch: error: {exc}", file=sys.stderr)
        return 2


def cmd_gate(
    task_file: str | None, base: str | None, repo: str | None = None
) -> int:
    """Run the gate stages against the current tree."""
    root = resolve_repo(repo)
    if root is None:
        print("orch: error: not inside a git repository", file=sys.stderr)
        return 2
    if base:
        print(f"gate: base {base}")
    if task_file:
        try:
            task = load_task(task_file)
        except TaskError as exc:
            print(f"orch: error: {exc}", file=sys.stderr)
            return 2
    else:
        task = Task(id="gate", title="Gate", harness="cmd", allowed_paths=[])
    if not task.gate:
        print("gate: no stages configured")
        return 0
    task_dir = root / ".hydro" / "orch" / task.id
    outcome = gate.run_gate(task, root, task_dir, stop_on_failure=False, base=base)
    for violation in outcome.violations:
        print(f"{violation['rule']}\t{violation['path']}\t{violation['detail']}")
    for result in outcome.results:
        note = f" ({result.note})" if result.note else ""
        print(
            f"{result.stage}: {result.status} in {result.duration_seconds:.1f}s"
            f"{note} log={result.log}"
        )
    ok = not outcome.violations and all(
        result.status in ("pass", "skipped") for result in outcome.results
    )
    return 0 if ok else 1


def cmd_guards(task_file: str, base: str, repo: str | None = None) -> int:
    """Print guard violations for the current diff."""
    root = resolve_repo(repo)
    if root is None:
        print("orch: error: not inside a git repository", file=sys.stderr)
        return 2
    try:
        task = load_task(task_file)
    except TaskError as exc:
        print(f"orch: error: {exc}", file=sys.stderr)
        return 2
    try:
        violations = guards.run_guards(root, base, task)
    except git.GitError as exc:
        print(f"orch: error: {exc}", file=sys.stderr)
        return 2
    for violation in violations:
        print(f"{violation['rule']}\t{violation['path']}\t{violation['detail']}")
    if not violations:
        print("guards: clean")
        return 0
    print(f"guards: {len(violations)} violation(s)")
    return 1


def cmd_ledger(last: int, repo: str | None = None) -> int:
    """Print the most recent ledger entries."""
    root = resolve_repo(repo)
    if root is None:
        print("orch: error: not inside a git repository", file=sys.stderr)
        return 2
    if last < 1:
        print("orch: error: --last must be at least 1", file=sys.stderr)
        return 2
    entries = ledger.read_last(root, last)
    if not entries:
        print("ledger: no entries")
        return 0
    for entry in entries:
        print(ledger.format_entry(entry))
    return 0


def _utc_now() -> str:
    """Return the current UTC timestamp in ISO form."""
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())


def _dry_run(task: Task, repo_root: Path) -> int:
    """Print the harness command and prompt without touching the repo."""
    prompt = harness.build_prompt(task, repo_root)
    effort = harness.cached_cmd_effort(repo_root) or "max"
    prompt_arg = prompt
    if task.harness == "omp" and len(prompt.encode("utf-8")) > harness.PROMPT_FILE_LIMIT:
        prompt_path = (repo_root / ".hydro" / "orch" / task.id / "prompt.txt").resolve()
        prompt_arg = "@" + str(prompt_path)
    command = harness.build_command(task, prompt_arg, effort)
    print(f"task: {task.id} - {task.title}")
    print(f"harness: {task.harness}")
    print(f"branch: orch/{task.id} (not created)")
    print(f"cwd: {repo_root}")
    print(f"command: {shlex.join(command)}")
    print("prompt:")
    print(prompt)
    return 0


def _execute_run(task: Task, repo_root: Path, merge: bool) -> int:
    """Execute the full run algorithm under the run lock and record a result."""
    try:
        with lock.RunLock(repo_root, task.id):
            return _execute_locked(task, repo_root, merge)
    except lock.LockError as exc:
        print(f"orch: error: {exc}", file=sys.stderr)
        return 2


def _execute_locked(task: Task, repo_root: Path, merge: bool) -> int:
    """Execute the full run algorithm and always record a result."""
    try:
        base = git.head_rev(repo_root)
        original = git.current_branch(repo_root)
    except git.GitError as exc:
        print(f"orch: error: {exc}", file=sys.stderr)
        return 2
    task_dir = repo_root / ".hydro" / "orch" / task.id
    ctx = RunContext(
        task=task,
        repo_root=repo_root,
        base=base,
        original_branch=original,
        branch=f"orch/{task.id}",
        task_dir=task_dir,
    )
    task_dir.mkdir(parents=True, exist_ok=True)
    try:
        _start_branch(ctx)
        _run_rounds(ctx)
    except (OrchError, git.GitError, OSError) as exc:
        ctx.status = "error"
        ctx.error = str(exc)
    except Exception as exc:
        ctx.status = "error"
        ctx.error = f"unexpected error: {exc}"
    try:
        _finalize(ctx, merge)
    except Exception as exc:
        ctx.status = "error"
        ctx.error = f"cannot restore repository state: {exc}"
        _best_effort_checkout(ctx)
    ctx.head = _final_head(ctx)
    _write_result(ctx)
    _append_ledger(ctx)
    _print_summary(ctx)
    return EXIT_CODES[ctx.status]


def _start_branch(ctx: RunContext) -> None:
    """Check preconditions, resolve the harness and create the branch."""
    if ctx.original_branch == "HEAD":
        raise OrchError("detached HEAD; check out a branch before running")
    dirty = git.status_tracked(ctx.repo_root)
    if dirty.strip():
        raise OrchError(
            "tracked modifications present; commit or stash them first:\n" + dirty.strip()
        )
    if git.branch_exists(ctx.repo_root, ctx.branch):
        raise OrchError(f"branch {ctx.branch} already exists")
    if shutil.which(ctx.task.harness) is None:
        raise OrchError(f"harness binary '{ctx.task.harness}' not found on PATH")
    if ctx.task.harness == "cmd":
        ctx.effort = harness.resolve_cmd_effort(ctx.repo_root)
    git.create_branch(ctx.repo_root, ctx.branch)
    ctx.branch_created = True


def _run_harness_round(ctx: RunContext, prompt: str, round_no: int) -> None:
    """Invoke the harness once and record the result."""
    prompt_arg = harness.prepare_prompt_arg(ctx.task, prompt, ctx.task_dir, round_no)
    run = harness.run_harness(
        ctx.task, prompt_arg, ctx.repo_root, ctx.task_dir, round_no, ctx.effort
    )
    ctx.harness_runs.append(run)
    if run.error is not None:
        raise OrchError(run.error)


def _run_rounds(ctx: RunContext) -> None:
    """Run harness, guards and gate until a verdict is reached."""
    prompt = harness.build_prompt(ctx.task, ctx.repo_root)
    _run_harness_round(ctx, prompt, 0)
    while True:
        ctx.violations = guards.run_guards(ctx.repo_root, ctx.base, ctx.task)
        if ctx.violations:
            ctx.status = "rejected"
            return
        outcome = gate.run_gate(ctx.task, ctx.repo_root, ctx.task_dir, base=ctx.base)
        ctx.stages = outcome.results
        if outcome.violations:
            ctx.violations = outcome.violations
            ctx.status = "rejected"
            return
        failed = next(
            (result for result in ctx.stages if result.status in ("fail", "error")), None
        )
        if failed is None:
            ctx.status = "green"
            return
        if failed.status == "error":
            ctx.status = "error"
            ctx.error = (
                f"gate stage '{failed.stage}' could not start: "
                f"{failed.note or 'unknown error'}"
            )
            return
        if ctx.rounds >= ctx.task.max_fix_rounds:
            ctx.status = "red"
            return
        ctx.rounds += 1
        tail = harness.read_log_tail(Path(failed.log), 120)
        fix = harness.build_fix_prompt(
            ctx.task, failed.stage, tail, ctx.rounds, ctx.repo_root
        )
        _run_harness_round(ctx, fix, ctx.rounds)


def _green_message(task: Task) -> str:
    """Return the commit message for a green run."""
    return (
        f"orch({task.id}): {task.title}\n\n"
        "Co-Authored-By: Claude Sonnet 5.5 <noreply@anthropic.com>\n"
    )


def _wip_message(task: Task, status: str) -> str:
    """Return the wip commit message for a non-green run."""
    return f"wip({task.id}): {status}\n"


def _finalize(ctx: RunContext, merge: bool) -> None:
    """Commit work, restore the original branch and optionally merge."""
    if not ctx.branch_created:
        return
    git.add_all(ctx.repo_root)
    if ctx.status == "green":
        git.commit(ctx.repo_root, _green_message(ctx.task), allow_empty=True)
        git.checkout(ctx.repo_root, ctx.original_branch)
        if merge:
            git.merge_ff_only(ctx.repo_root, ctx.branch)
        return
    git.commit(
        ctx.repo_root,
        _wip_message(ctx.task, ctx.status),
        no_verify=True,
        allow_empty=True,
    )
    git.checkout(ctx.repo_root, ctx.original_branch)


def _best_effort_checkout(ctx: RunContext) -> None:
    """Try to return to the original branch after a failure."""
    try:
        git.checkout(ctx.repo_root, ctx.original_branch)
    except git.GitError:
        pass


def _final_head(ctx: RunContext) -> str:
    """Return the branch head, or the base when no branch was created."""
    if ctx.branch_created and git.branch_exists(ctx.repo_root, ctx.branch):
        return git.rev_parse(ctx.repo_root, ctx.branch)
    return ctx.base


def _last_harness_run(ctx: RunContext) -> harness.HarnessRun | None:
    """Return the most recent harness run, if any."""
    return ctx.harness_runs[-1] if ctx.harness_runs else None


def _result_data(ctx: RunContext, duration: float) -> dict:
    """Build the result.json payload for a run."""
    last = _last_harness_run(ctx)
    return {
        "task": ctx.task.id,
        "title": ctx.task.title,
        "harness": ctx.task.harness,
        "status": ctx.status,
        "error": ctx.error,
        "base": ctx.base,
        "head": ctx.head,
        "branch": ctx.branch,
        "original_branch": ctx.original_branch,
        "rounds": ctx.rounds,
        "stages": [result.to_dict() for result in ctx.stages],
        "guard_violations": ctx.violations,
        "harness_runs": [run.to_dict() for run in ctx.harness_runs],
        "duration_seconds": round(duration, 3),
        "harness_exit": last.exit_code if last else None,
        "cost_usd": last.cost_usd if last else None,
        "tokens": {
            "input": last.input_tokens if last else None,
            "output": last.output_tokens if last else None,
            "total": last.total_tokens if last else None,
        },
        "created_at": _utc_now(),
    }


def _write_result(ctx: RunContext) -> None:
    """Write result.json for the run."""
    path = ctx.task_dir / "result.json"
    path.write_text(
        json.dumps(_result_data(ctx, time.monotonic() - ctx.started), indent=2, sort_keys=True)
        + "\n",
        encoding="utf-8",
    )


def _ledger_entry(ctx: RunContext, duration: float) -> dict:
    """Build the ledger entry for a run."""
    last = _last_harness_run(ctx)
    failed = [result.stage for result in ctx.stages if result.status in ("fail", "error")]
    return {
        "ts": _utc_now(),
        "task": ctx.task.id,
        "title": ctx.task.title,
        "status": ctx.status,
        "base": ctx.base,
        "head": ctx.head,
        "branch": ctx.branch,
        "original_branch": ctx.original_branch,
        "rounds": ctx.rounds,
        "duration_seconds": round(duration, 3),
        "harness_exit": last.exit_code if last else None,
        "cost_usd": last.cost_usd if last else None,
        "tokens_total": last.total_tokens if last else None,
        "gate_failed": failed,
        "violations": len(ctx.violations),
        "error": ctx.error,
    }


def _append_ledger(ctx: RunContext) -> None:
    """Append one ledger line for the run."""
    entry = _ledger_entry(ctx, time.monotonic() - ctx.started)
    ledger.append_entry(ctx.repo_root, entry)


def _print_summary(ctx: RunContext) -> None:
    """Print a one-line summary of the run."""
    details: list[str] = []
    if ctx.violations:
        details.append(f"{len(ctx.violations)} guard violation(s)")
    failed = [result.stage for result in ctx.stages if result.status in ("fail", "error")]
    if failed:
        details.append("gate failed: " + ", ".join(failed))
    if ctx.rounds:
        details.append(f"rounds={ctx.rounds}")
    if ctx.error:
        details.append(ctx.error.replace("\n", " ")[:200])
    suffix = "; " + "; ".join(details) if details else ""
    duration = time.monotonic() - ctx.started
    print(
        f"orch: {ctx.task.id} {ctx.status} in {duration:.1f}s "
        f"branch={ctx.branch} head={ctx.head[:7]}{suffix}"
    )
