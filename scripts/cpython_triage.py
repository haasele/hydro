#!/usr/bin/env python3
"""Resumable, chunked triage of CPython's official ``Lib/test`` suite against Hydro.

Unlike ``scripts/cpython_compat.py`` (the release-gate report), this harness is
built for long, interruptible triage sessions:

* every selected ``test_*.py`` is run twice -- once by the pinned CPython
  oracle and once by Hydro (``tea infuse``) -- with a per-run timeout and
  SIGTERM/SIGKILL escalation on the whole process group;
* at most two tests run concurrently, and a watchdog reads ``/proc/meminfo``
  and kills the running process group when ``MemAvailable`` drops below
  ``--min-avail-mb`` (default ``$HYDRO_MIN_AVAIL_MB`` or 1500);
* each Hydro run is liveness-monitored separately from the fixed timeout: a
  poller (about once a second) sums ``utime+stime`` over the process group in
  ``/proc/<pid>/stat`` and watches the sizes of the streamed output files.  A
  run with no CPU progress and no new output for ``--idle-seconds`` (default
  15) is killed as *idle*; a run that prints unittest verbose progress but
  stops advancing the last test line and produces no output for
  ``--stuck-seconds`` (default 45) while still burning CPU is killed as
  *stuck*.  Both keep the ``timeout`` status and record ``timeout_reason`` and
  ``last_test`` in the checkpoint/report.  ``--timeout`` remains the absolute
  hard cap, so a healthy long runner keeps its full budget;
* the *complete* stdout/stderr of both interpreters is preserved per test in
  ``.hydro/official/<test>.log`` (streamed to disk, never truncated);
* each finished test is appended to ``.hydro/official/results.jsonl`` with
  ``fsync``, so ``--resume`` skips tests already recorded for the same pin,
  source tree, timeout and memory threshold;
* the final JSON plus Markdown backlog groups Hydro-attributable failures by
  first error and by implicated module, sorted by the number of affected tests.

Oracle cache
------------

The CPython oracle run of a test only depends on the oracle build and the test
file, so its result is cached per ``(oracle version, test name, sha256 of the
test file)`` in ``.hydro/official/oracle-cache.json``.  This applies to every
invocation, including the historical flags: a test whose oracle run is cached
skips the CPython process and reuses its exit code, duration and derived first
error.  ``--no-oracle-cache`` forces fresh oracle runs and disables storing
new ones.  Timeouts, memory-watchdog kills and harness errors are never
cached, and a corrupt cache file degrades to a cold cache.  The cache lives
outside the checkpoint: ``--resume`` and checkpoint rotation do not affect it.

Relevance manifest
------------------

``--relevant`` reads ``tests/orch/relevant.json`` (written by
``orch/baseline.py relevant`` of the standalone orch repository) and runs only the listed tests.  Every
other selected test is skipped without running either interpreter, so the
oracle and Hydro time spent on tests the oracle already fails in this
environment drops to zero.  Without ``--relevant`` all discovered tests are
triage subjects as before.

Source/oracle pinning, test discovery, differential classification and the
error regexes are imported from ``cpython_compat.py``; this script only adds
the session-isolated execution, checkpointing, oracle caching and triage
reports.  The pure cache/relevance helpers live in ``triage_cache.py``.

Hydro resolves its standard library from the repository's vendored
``stdlib/py`` tree; CPython 3.14.9 is only the differential oracle and the
source of the official test files/helpers.  The old CPython-``Lib``
environment override no longer exists.
The CPython run gets ``PYTHONPATH=<source>/Lib`` and the Hydro run gets the
temporary test-helper root from ``cpython_compat.test_helper_root`` so
``test.test_<x>`` modules resolve from the source tree while ``test.support``
and ``test.libregrtest`` resolve from Hydro's vendored tree.

Smoke test (documented for Main):

    python3 scripts/cpython_triage.py --limit 1

That runs one test, prints its status, and writes:

    .hydro/official/<test>.log          full stdout/stderr for both runs
    .hydro/official/results.jsonl       checkpoint (one JSON object per test)
    .hydro/official/triage.json         machine-readable report
    .hydro/official/triage.md           grouped Markdown backlog

Then continue the same run after an interruption with:

    python3 scripts/cpython_triage.py --limit 20 --resume

Exit codes: 0 = report written (failures are data, not a harness error),
1 = invalid usage or no selected tests, 2 = missing/unusable Hydro, CPython
oracle, or source tree, 130 = interrupted (partial report and checkpoint kept).
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import sysconfig
import tempfile
import threading
import time
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor, as_completed
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

import cpython_compat as compat  # noqa: E402  (same directory, shared pinning)
import triage_cache  # noqa: E402  (pure cache/relevance helpers)

ROOT = compat.ROOT
OUT_ROOT = ROOT / ".hydro" / "official"
DEFAULT_JSON = OUT_ROOT / "triage.json"
DEFAULT_MD = OUT_ROOT / "triage.md"
DEFAULT_CHECKPOINT = OUT_ROOT / "results.jsonl"
DEFAULT_ORACLE_CACHE = OUT_ROOT / "oracle-cache.json"
DEFAULT_RELEVANT = ROOT / "tests" / "orch" / "relevant.json"

DEFAULT_WORKERS = 2
MAX_WORKERS = 2
# Cache schema tag: bumped when the oracle invocation itself changes so stale
# script-mode results are not reused for the module-mode fallback.
ORACLE_RUNNER = "home-prewarm-v3"
# The uv-provided CPython interpreter ships no ``test`` package (and no
# ``_testcapi``/``_testlimitedcapi``), so the official suite cannot run against
# it as-is.  The helpers below rebuild those test-only pieces from the pinned
# source tree and expose them together with the source ``test`` package, which
# lets the oracle behave like an in-place CPython build.
ORACLE_ENV_ROOT = OUT_ROOT / "oracle-env"
ORACLE_MODULES_ROOT = OUT_ROOT / "oracle-modules"
DEFAULT_TIMEOUT = 60.0
DEFAULT_IDLE_SECONDS = 15.0
DEFAULT_STUCK_SECONDS = 45.0
LIVENESS_POLL_SECONDS = 1.0
KILL_AFTER = 2.0
MEM_POLL_SECONDS = 0.25
MEM_WAIT_SECONDS = 10.0
MEMORY_STATUS = "memkill"
ERROR_STATUS = "error"
ZERO_STATUS = "zero_tests"
STATUSES = (*compat.STATUSES, MEMORY_STATUS, ERROR_STATUS, ZERO_STATUS)
# Failures that point at Hydro (or at the harness) rather than at the oracle.
BACKLOG_STATUSES = ("hydro_fail", "timeout", MEMORY_STATUS, ERROR_STATUS, ZERO_STATUS)

MODULE_PATTERNS = (
    re.compile(r"module '([^']+)'"),
    re.compile(r"No module named '([^']+)'"),
    re.compile(r"No module named ([A-Za-z_][\w.]*)"),
    re.compile(r"cannot import name '[^']+' from '([^']+)'"),
    re.compile(r"'from ([A-Za-z_][\w.]*) import"),
)

_ACTIVE: set[subprocess.Popen] = set()
_ACTIVE_LOCK = threading.Lock()
_STOP = threading.Event()
# Tests such as `test_audit` spawn one child interpreter per test method and
# every child recompiles the same script. A per-run directory lets Hydro replay
# the identical compile diagnostics instead of re-resolving the import graph.
_COMPILE_CACHE: tempfile.TemporaryDirectory[str] | None = None


def compile_cache_dir() -> str:
    global _COMPILE_CACHE
    if _COMPILE_CACHE is None:
        _COMPILE_CACHE = tempfile.TemporaryDirectory(prefix="hydro-compile-cache-")
    return _COMPILE_CACHE.name


def log(message: str) -> None:
    compat.log(message)


def utc_now() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def env_int(name: str, default: int) -> int:
    raw = os.environ.get(name)
    if not raw:
        return default
    try:
        return int(raw)
    except ValueError:
        log(f"warning: ignoring non-integer ${name}={raw!r}")
        return default


# --------------------------------------------------------------- memory watchdog
def available_mb() -> int | None:
    """Return ``MemAvailable`` in MiB, or None when /proc/meminfo is absent."""
    try:
        with open("/proc/meminfo", encoding="ascii", errors="replace") as handle:
            for line in handle:
                if line.startswith("MemAvailable:"):
                    try:
                        return int(line.split()[1]) // 1024
                    except (IndexError, ValueError):
                        return None
    except OSError:
        return None
    return None


def wait_for_memory(min_avail_mb: int) -> int | None:
    """Wait briefly for memory to recover; return the still-low value if not."""
    if min_avail_mb <= 0:
        return None
    avail = available_mb()
    if avail is None or avail >= min_avail_mb:
        return None
    deadline = time.monotonic() + MEM_WAIT_SECONDS
    log(
        f"memory watchdog: {avail} MB available < {min_avail_mb} MB; "
        f"waiting up to {MEM_WAIT_SECONDS:g}s for recovery"
    )
    while time.monotonic() < deadline:
        if _STOP.wait(min(1.0, MEM_WAIT_SECONDS)):
            break
        avail = available_mb()
        if avail is None or avail >= min_avail_mb:
            return None
    return avail


# -------------------------------------------------------------- liveness monitor
def format_seconds(value: float) -> str:
    """Format a duration for the human-readable ``timeout_reason`` text."""
    return f"{value:g} s"


def parse_proc_stat(raw: str) -> tuple[int, int, int] | None:
    """Parse ``/proc/<pid>/stat`` into ``(ppid, pgrp, utime+stime ticks)``.

    The ``comm`` field can contain spaces and parentheses, so the fields after
    it are located from the last ``)``.  ``utime``/``stime`` are fields 14/15;
    after ``state`` (field 3) they are indexes 11/12 of the tail split.
    """
    close = raw.rfind(")")
    if close < 0:
        return None
    fields = raw[close + 2 :].split()
    if len(fields) < 13:
        return None
    try:
        return int(fields[1]), int(fields[2]), int(fields[11]) + int(fields[12])
    except (IndexError, ValueError):
        return None


def process_tree_cpu_ticks(root_pid: int) -> int | None:
    """Sum user+system CPU ticks over one process group and its descendants.

    One ``/proc`` scan per poll.  ``None`` means the sample is unusable (no
    ``/proc`` or the group leader vanished); the caller must not read that as a
    liveness stall, because the run is about to be reaped.
    """
    stats: dict[int, tuple[int, int, int]] = {}
    try:
        entries = os.listdir("/proc")
    except OSError:
        return None
    for entry in entries:
        if not entry.isdigit():
            continue
        pid = int(entry)
        try:
            with open(
                f"/proc/{pid}/stat", "r", encoding="ascii", errors="replace"
            ) as handle:
                raw = handle.read()
        except OSError:
            continue
        parsed = parse_proc_stat(raw)
        if parsed is not None:
            stats[pid] = parsed
    if root_pid not in stats:
        return None
    children: dict[int, list[int]] = defaultdict(list)
    for pid, (ppid, _, _) in stats.items():
        children[ppid].append(pid)
    total = 0
    seen: set[int] = set()
    stack = [root_pid]
    while stack:
        pid = stack.pop()
        if pid in seen:
            continue
        seen.add(pid)
        if pid in stats:
            total += stats[pid][2]
        stack.extend(children.get(pid, ()))
    # A descendant whose parent died is reparented away from the ppid tree but
    # keeps the process-group id; count those members too.
    for pid, (_, pgrp, ticks) in stats.items():
        if pgrp == root_pid and pid not in seen:
            total += ticks
    return total


PROGRESS_LINE_RE = re.compile(r"^(\w+) \((?:[^()]*)\)(?: \.\.\.|\s*$)")
RESULT_LINE_RE = re.compile(
    r"^(?:FAIL|ERROR|SKIPPED|EXPECTED FAILURE|UNEXPECTED SUCCESS): (\S+)"
)


def progress_test_name(line: str) -> str | None:
    """Return the test id of a unittest verbose progress line, if any.

    CPython's ``TextTestResult(verbosity=2)`` writes ``test_foo
    (pkg.Class.test_foo) ... ok`` (the status may follow a docstring line), and
    the failure summary lines start with ``FAIL:``/``ERROR:``.  Plain verbosity
    1 dots carry no test id and are ignored.
    """
    clean = compat.ANSI_RE.sub("", line).strip()
    match = PROGRESS_LINE_RE.match(clean)
    if match:
        return match.group(1)
    match = RESULT_LINE_RE.match(clean)
    if match:
        return match.group(1)
    return None


class OutputTracker:
    """Incremental reader for one streamed child-output file."""

    def __init__(self, path: Path):
        self.path = path
        self.offset = 0
        self._partial = ""
        try:
            self._mtime_ns = path.stat().st_mtime_ns
        except OSError:
            self._mtime_ns = None

    def read_new_lines(self) -> tuple[list[str], bool]:
        """Return newly written complete lines and whether the file grew."""
        try:
            info = self.path.stat()
        except OSError:
            return [], False
        mtime_changed = (
            self._mtime_ns is not None and info.st_mtime_ns != self._mtime_ns
        )
        self._mtime_ns = info.st_mtime_ns
        grew = info.st_size != self.offset or mtime_changed
        if info.st_size < self.offset:
            # The run directory was replaced; re-read from the start.
            self.offset = 0
            self._partial = ""
        if info.st_size == self.offset:
            return [], grew
        try:
            with self.path.open("rb") as handle:
                handle.seek(self.offset)
                chunk = handle.read(info.st_size - self.offset)
        except OSError:
            return [], grew
        self.offset += len(chunk)
        text = self._partial + chunk.decode("utf-8", "replace")
        lines = text.splitlines()
        if text.endswith(("\n", "\r")):
            self._partial = ""
        else:
            self._partial = lines.pop() if lines else text
            if len(self._partial) > 8192:
                self._partial = self._partial[-8192:]
        return lines, True


@dataclass(frozen=True)
class LivenessConfig:
    """Liveness thresholds for one Hydro run; ``hard_seconds`` is ``--timeout``."""

    idle_seconds: float
    stuck_seconds: float
    hard_seconds: float


class LivenessMonitor:
    """Track CPU and output progress of one Hydro process group.

    The run loop calls :meth:`poll` every iteration (about four times a second)
    so the hard cap stays exact; CPU/output sampling happens at most once per
    ``poll_seconds``.  Injected ``clock``/``cpu_sampler`` keep the rules unit
    testable without real processes or ``/proc``.
    """

    def __init__(
        self,
        *,
        root_pid: int,
        stdout_path: Path,
        stderr_path: Path,
        config: LivenessConfig,
        clock=time.monotonic,
        cpu_sampler=process_tree_cpu_ticks,
        poll_seconds: float = LIVENESS_POLL_SECONDS,
    ):
        self.root_pid = root_pid
        self.config = config
        self.last_test: str | None = None
        self._clock = clock
        self._cpu_sampler = cpu_sampler
        self._poll_seconds = poll_seconds
        self._started = clock()
        self._next_sample = self._started + poll_seconds
        self._last_activity = self._started
        self._last_output = self._started
        self._last_progress: float | None = None
        self._ticks = cpu_sampler(root_pid)
        self._outputs = (OutputTracker(stdout_path), OutputTracker(stderr_path))

    def _sample_output(self, now: float) -> bool:
        grew = False
        for tracker in self._outputs:
            lines, changed = tracker.read_new_lines()
            if changed:
                grew = True
            for line in lines:
                name = progress_test_name(line)
                if name is not None:
                    self.last_test = name
                    self._last_progress = now
        if grew:
            self._last_output = now
        return grew

    def _sample_cpu(self) -> bool:
        ticks = self._cpu_sampler(self.root_pid)
        if ticks is not None and self._ticks is not None:
            grew = ticks > self._ticks
        else:
            grew = False
        if ticks is not None:
            self._ticks = ticks
        return grew

    def poll(self) -> str | None:
        """Return a kill reason, or ``None`` while the run is healthy."""
        now = self._clock()
        if (
            self.config.hard_seconds > 0
            and now - self._started >= self.config.hard_seconds
        ):
            return (
                "hard cap: still running after "
                f"{format_seconds(self.config.hard_seconds)}"
            )
        if now < self._next_sample:
            return None
        self._next_sample = now + self._poll_seconds
        output_grew = self._sample_output(now)
        cpu_grew = self._sample_cpu()
        if cpu_grew or output_grew:
            self._last_activity = now
        if (
            self.config.idle_seconds > 0
            and self._ticks is not None
            and now - self._last_activity >= self.config.idle_seconds
        ):
            return (
                "idle: no CPU and no output for "
                f"{format_seconds(self.config.idle_seconds)}"
            )
        # New output or a new test line both count as health, so STUCK needs
        # the progress line and the output stream to be quiet while CPU burns.
        if (
            self.config.stuck_seconds > 0
            and self.last_test is not None
            and self._last_progress is not None
            and now - self._last_progress >= self.config.stuck_seconds
            and now - self._last_output >= self.config.stuck_seconds
            and cpu_grew
        ):
            return (
                f"stuck in {self.last_test} for "
                f"{format_seconds(self.config.stuck_seconds)}"
            )
        return None

    def finish(self) -> None:
        """One last output scan so the final progress line is recorded."""
        self._sample_output(self._clock())


# ----------------------------------------------------------- process-group runs
def _signal_group(proc: subprocess.Popen, sig: int) -> None:
    if proc.poll() is not None:
        return
    try:
        if hasattr(os, "killpg"):
            os.killpg(proc.pid, sig)
        elif sig == signal.SIGKILL:
            proc.kill()
        else:
            proc.terminate()
    except (ProcessLookupError, PermissionError):
        pass


def kill_group(proc: subprocess.Popen, *, grace: float = KILL_AFTER) -> None:
    """SIGTERM the process group, then SIGKILL after *grace* seconds."""
    _signal_group(proc, signal.SIGTERM)
    try:
        proc.wait(timeout=grace)
        return
    except subprocess.TimeoutExpired:
        pass
    _signal_group(proc, signal.SIGKILL)
    try:
        proc.wait(timeout=10.0)
    except subprocess.TimeoutExpired:
        log(f"warning: process group {proc.pid} survived SIGKILL; abandoning it")


def terminate_active() -> None:
    with _ACTIVE_LOCK:
        procs = list(_ACTIVE)
    for proc in procs:
        kill_group(proc)


def run_in_group(
    cmd: list[str],
    *,
    cwd: Path,
    env: dict[str, str],
    timeout: float,
    min_avail_mb: int,
    stdout_path: Path,
    stderr_path: Path,
    liveness: LivenessConfig | None = None,
) -> dict:
    """Run *cmd* in its own session, streaming stdout/stderr to files.

    The whole process group is killed on timeout or when ``MemAvailable``
    falls below *min_avail_mb*.  Full output is never held in memory.

    With *liveness* set (Hydro runs only), an in-loop poller additionally kills
    a run that stops making CPU/output progress or stops advancing unittest
    progress lines; ``--timeout`` remains the absolute hard cap.
    """
    started = time.perf_counter()
    result = {
        "exit": None,
        "timed_out": False,
        "timeout_reason": None,
        "last_test": None,
        "mem_killed": False,
        "mem_avail_mb": None,
        "skipped": False,
        "error": None,
        "duration_ms": 0.0,
    }
    if _STOP.is_set():
        result["skipped"] = True
        result["error"] = "run stopped before launch"
        return result

    low = wait_for_memory(min_avail_mb)
    if low is not None:
        result["mem_killed"] = True
        result["mem_avail_mb"] = low
        result["error"] = (
            f"not started: MemAvailable {low} MB below watchdog threshold "
            f"{min_avail_mb} MB"
        )
        return result

    # A hard address-space cap protects the host from an unbounded Hydro
    # allocation (a `range` bug once reached 46 GB RSS). It is applied per
    # child through `prlimit`, not as a preexec_fn, because this harness runs
    # children from a thread pool and preexec_fn is not thread-safe.
    cap = os.environ.get("HYDRO_TRIAGE_MEMORY_LIMIT", "8000000000")
    prlimit = shutil.which("prlimit")
    if prlimit is not None:
        cmd = [prlimit, f"--as={cap}", "--", *cmd]
    with stdout_path.open("wb") as out_handle, stderr_path.open("wb") as err_handle:
        try:
            proc = subprocess.Popen(
                cmd,
                cwd=str(cwd),
                env=env,
                stdin=subprocess.DEVNULL,
                stdout=out_handle,
                stderr=err_handle,
                start_new_session=True,
                close_fds=True,
            )
        except OSError as exc:
            message = f"failed to start {cmd[0]}: {exc}\n"
            err_handle.write(message.encode("utf-8", "replace"))
            result["error"] = message.strip()
            result["duration_ms"] = round((time.perf_counter() - started) * 1000.0, 1)
            return result

        with _ACTIVE_LOCK:
            _ACTIVE.add(proc)
        monitor = None
        if liveness is not None:
            monitor = LivenessMonitor(
                root_pid=proc.pid,
                stdout_path=stdout_path,
                stderr_path=stderr_path,
                config=liveness,
            )
        deadline = time.monotonic() + timeout
        try:
            while True:
                if proc.poll() is not None:
                    break
                if _STOP.is_set():
                    kill_group(proc)
                    result["error"] = "run stopped by interrupt"
                    break
                avail = available_mb()
                if min_avail_mb > 0 and avail is not None and avail < min_avail_mb:
                    result["mem_killed"] = True
                    result["mem_avail_mb"] = avail
                    kill_group(proc, grace=min(1.0, KILL_AFTER))
                    break
                now = time.monotonic()
                if monitor is not None:
                    reason = monitor.poll()
                    if reason is not None:
                        # The process can exit between the check above and the
                        # sample; only a still-running group is a timeout.
                        if proc.poll() is not None:
                            break
                        result["timed_out"] = True
                        result["timeout_reason"] = reason
                        result["last_test"] = monitor.last_test
                        kill_group(proc)
                        break
                elif now >= deadline:
                    result["timed_out"] = True
                    kill_group(proc)
                    break
                time.sleep(min(MEM_POLL_SECONDS, max(0.01, deadline - now)))
            # Reap whatever is left (the loop may have broken out after a kill).
            try:
                proc.wait(timeout=10.0)
            except subprocess.TimeoutExpired:
                log(f"warning: pid {proc.pid} still running after wait")
            result["exit"] = proc.poll()
            if monitor is not None:
                monitor.finish()
                result["last_test"] = monitor.last_test
        finally:
            with _ACTIVE_LOCK:
                _ACTIVE.discard(proc)

    result["duration_ms"] = round((time.perf_counter() - started) * 1000.0, 1)
    return result


# ------------------------------------------------------------ error attribution
def first_error_from_files(stderr_path: Path, stdout_path: Path) -> str | None:
    """First ``error[HYDnnnn]`` line, else the first unittest ``FAILED`` line,
    else the first exception, else the last non-empty line."""
    for path in (stderr_path, stdout_path):
        first_exception: str | None = None
        first_failed: str | None = None
        try:
            with path.open("r", encoding="utf-8", errors="replace") as handle:
                for line in handle:
                    clean = compat.ANSI_RE.sub("", line).strip()
                    if not clean:
                        continue
                    if compat.HYDRO_CODE_RE.search(clean):
                        return clean[: compat.MAX_ERROR_CHARS]
                    if first_failed is None and clean.startswith("FAILED "):
                        # Hydro's unittest runner: `FAILED <Test.test>: (<class ...>, exc, ...)`
                        first_failed = clean[: compat.MAX_ERROR_CHARS]
                    if first_exception is None and compat.EXCEPTION_RE.match(clean):
                        first_exception = clean[: compat.MAX_ERROR_CHARS]
        except OSError:
            continue
        if first_failed:
            return first_failed
        if first_exception:
            return first_exception

    for path in (stderr_path, stdout_path):
        tail = ""
        try:
            with path.open("r", encoding="utf-8", errors="replace") as handle:
                for line in handle:
                    stripped = compat.ANSI_RE.sub("", line).strip()
                    if stripped:
                        tail = stripped
        except OSError:
            continue
        if tail:
            return tail[: compat.MAX_ERROR_CHARS]
    return None


def module_from_error(error: str | None) -> str:
    if not error:
        return "(no error captured)"
    for pattern in MODULE_PATTERNS:
        match = pattern.search(error)
        if match:
            return match.group(1)
    return "(unclassified)"


def classify(cpython_run: dict, hydro_run: dict) -> str:
    if cpython_run.get("error") or hydro_run.get("error"):
        if hydro_run.get("mem_killed") or cpython_run.get("mem_killed"):
            return MEMORY_STATUS
        return ERROR_STATUS
    if hydro_run.get("mem_killed") or cpython_run.get("mem_killed"):
        return MEMORY_STATUS
    if hydro_run.get("timed_out"):
        return "timeout"
    return compat.classify(cpython_run, hydro_run)


def ran_zero_tests(paths: tuple[Path, ...]) -> bool:
    """Whether a successful unittest run executed no test cases.

    A zero-test exit is indistinguishable from success by exit status alone;
    the CPython report must never count it as a compatibility pass.
    """
    for path in paths:
        try:
            with path.open("r", encoding="utf-8", errors="replace") as handle:
                for line in handle:
                    clean = compat.ANSI_RE.sub("", line)
                    if "Ran 0 test" in clean:
                        return True
        except OSError:
            continue
    return False


def retry_oracle_as_module(run: dict) -> bool:
    """Whether a script-mode oracle failure is worth retrying as a module.

    CPython's own runner imports the test as ``test.test_<name>`` (so
    ``__module__`` is the package path), whereas running the file directly makes
    it ``__main__``.  A few tests assert the module-qualified name (for example
    ``test_descr``'s ``__slots__`` message) and therefore fail spuriously in
    script mode.  A passing script run is authoritative; only a failing,
    otherwise-complete run is retried through ``-m unittest``.
    """
    if run.get("timed_out") or run.get("mem_killed") or run.get("skipped"):
        return False
    if run.get("error"):
        return False
    exit_code = run.get("exit")
    return isinstance(exit_code, int) and not isinstance(exit_code, bool) and exit_code != 0


def describe_failure(
    status: str,
    *,
    timeout: float,
    min_avail_mb: int,
    cpython_run: dict,
    hydro_run: dict,
    cpython_stderr: Path,
    cpython_stdout: Path,
    hydro_stderr: Path,
    hydro_stdout: Path,
) -> str | None:
    if status == MEMORY_STATUS:
        parts: list[str] = []
        for label, run in (("CPython oracle", cpython_run), ("Hydro", hydro_run)):
            if not run.get("mem_killed"):
                continue
            if run.get("error"):
                parts.append(f"{label}: {run['error']}")
            elif run.get("mem_avail_mb") is not None:
                parts.append(
                    f"{label}: watchdog kill at {run['mem_avail_mb']} MB available "
                    f"(threshold {min_avail_mb} MB)"
                )
            else:
                parts.append(
                    f"{label}: watchdog kill (threshold {min_avail_mb} MB)"
                )
        return "; ".join(parts)[: compat.MAX_ERROR_CHARS] or "memory watchdog triggered"
    if status == ERROR_STATUS:
        detail = hydro_run.get("error") or cpython_run.get("error") or "unknown run error"
        return f"harness: {detail}"[: compat.MAX_ERROR_CHARS]
    if status == "timeout":
        reason = hydro_run.get("timeout_reason")
        if reason:
            return f"Hydro timed out after {timeout:g}s — {reason}"[
                : compat.MAX_ERROR_CHARS
            ]
        return f"Hydro timed out after {timeout:g}s"
    if status == ZERO_STATUS:
        return "Hydro exited 0 but executed 0 tests"
    if status == "cpython_fail":
        if cpython_run.get("timed_out"):
            return f"CPython oracle timed out after {timeout:g}s while Hydro passed"
        return (
            f"CPython oracle exited {cpython_run.get('exit')} while Hydro passed"
        )

    error = first_error_from_files(hydro_stderr, hydro_stdout)
    if error:
        return error
    error = first_error_from_files(cpython_stderr, cpython_stdout)
    if error:
        return error
    if status == compat.PASS_STATUS:
        return None
    return f"Hydro exited {hydro_run.get('exit')} with no captured error"


# ------------------------------------------------------------------ log output
def copy_text(src: Path, dst) -> None:
    if not src.is_file() or src.stat().st_size == 0:
        dst.write("(empty)\n")
        return
    with src.open("r", encoding="utf-8", errors="replace") as handle:
        shutil.copyfileobj(handle, dst)
    dst.write("\n")


def write_log(
    log_path: Path,
    *,
    test_path: Path,
    source: Path,
    cpython: Path,
    tea: Path,
    cpython_cmd: list[str],
    hydro_cmd: list[str],
    cpython_run: dict,
    hydro_run: dict,
    cpython_stdout: Path,
    cpython_stderr: Path,
    hydro_stdout: Path,
    hydro_stderr: Path,
    status: str,
    error: str | None,
) -> None:
    log_path.parent.mkdir(parents=True, exist_ok=True)
    handle = tempfile.NamedTemporaryFile(
        mode="w",
        encoding="utf-8",
        errors="replace",
        dir=str(log_path.parent),
        prefix=f".{log_path.name}.",
        suffix=".tmp",
        delete=False,
    )
    tmp_path = Path(handle.name)
    try:
        with handle:
            handle.write(f"# {test_path.name}\n")
            handle.write(f"generated: {utc_now()}\n")
            handle.write(f"source: {source}\n")
            handle.write(f"status: {status}\n")
            handle.write(f"first error: {error or '-'}\n\n")
            for label, cmd, cwd, run, stdout, stderr in (
                (
                    "CPython oracle",
                    cpython_cmd,
                    source / "Lib",
                    cpython_run,
                    cpython_stdout,
                    cpython_stderr,
                ),
                (
                    "Hydro",
                    hydro_cmd,
                    ROOT,
                    hydro_run,
                    hydro_stdout,
                    hydro_stderr,
                ),
            ):
                handle.write(f"## {label}\n")
                handle.write("command: " + " ".join(cmd) + "\n")
                handle.write(f"cwd: {cwd}\n")
                handle.write(
                    "exit: {exit} timed_out={timed_out} mem_killed={mem_killed} "
                    "duration_ms={duration_ms}\n".format(**run)
                )
                if run.get("timeout_reason"):
                    handle.write(f"timeout reason: {run['timeout_reason']}\n")
                if run.get("last_test"):
                    handle.write(f"last test: {run['last_test']}\n")
                if run.get("error"):
                    handle.write(f"run error: {run['error']}\n")
                handle.write("\n### stdout\n")
                copy_text(stdout, handle)
                handle.write("### stderr\n")
                copy_text(stderr, handle)
                handle.write("\n")
        os.chmod(tmp_path, 0o644)
        os.replace(tmp_path, log_path)
    except BaseException:
        tmp_path.unlink(missing_ok=True)
        raise


# ------------------------------------------------------------------ checkpoint
def load_checkpoint(path: Path) -> dict[str, dict]:
    records: dict[str, dict] = {}
    if not path.is_file():
        return records
    try:
        with path.open("r", encoding="utf-8", errors="replace") as handle:
            for lineno, line in enumerate(handle, 1):
                line = line.strip()
                if not line:
                    continue
                try:
                    record = json.loads(line)
                except ValueError:
                    log(f"warning: ignoring malformed checkpoint line {lineno} in {path}")
                    continue
                if isinstance(record, dict) and isinstance(record.get("name"), str):
                    records[record["name"]] = record
    except OSError as exc:
        log(f"warning: cannot read checkpoint {path}: {exc}")
    return records


def reset_checkpoint(path: Path) -> None:
    if not path.exists():
        return
    backup = path.with_name(path.name + ".prev")
    try:
        os.replace(path, backup)
        log(f"previous checkpoint rotated to {backup}")
    except OSError as exc:
        log(f"warning: cannot rotate checkpoint {path}: {exc}")


def append_checkpoint(path: Path, record: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("a", encoding="utf-8") as handle:
        handle.write(json.dumps(record, sort_keys=True, ensure_ascii=False) + "\n")
        handle.flush()
        os.fsync(handle.fileno())


def record_matches(
    record: dict, *, source: Path, timeout: float, min_avail_mb: int
) -> bool:
    return (
        record.get("python_target") == compat.TARGET_PYTHON
        and record.get("source") == str(source)
        and record.get("timeout") == timeout
        and record.get("min_avail_mb") == min_avail_mb
        and record.get("status") in STATUSES
    )


# -------------------------------------------------------------------- per test
def cached_oracle_run(entry: dict, cpython_stderr: Path) -> dict:
    """Rebuild an oracle run dict from a cache entry.

    The cached first error is written to ``cpython_stderr`` so the log and the
    downstream error attribution read the same text a fresh run would give.
    """
    error = entry.get("error")
    if isinstance(error, str) and error:
        cpython_stderr.write_text(
            f"# oracle cache hit (exit {entry['exit']})\n{error}\n",
            encoding="utf-8",
            errors="replace",
        )
    return {
        "exit": entry["exit"],
        "timed_out": False,
        "timeout_reason": None,
        "last_test": None,
        "mem_killed": False,
        "mem_avail_mb": None,
        "skipped": False,
        "error": None,
        "duration_ms": entry["duration_ms"],
    }


def evaluate_test(
    path: Path,
    *,
    source: Path,
    cpython: Path,
    tea: Path,
    timeout: float,
    min_avail_mb: int,
    idle_seconds: float,
    stuck_seconds: float,
    cpython_env: dict[str, str],
    hydro_env: dict[str, str],
    log_path: Path,
    oracle_cache: triage_cache.OracleCache | None = None,
    oracle_version: str = compat.TARGET_PYTHON,
) -> dict:
    lib_dir = source / "Lib"
    name = subject_name(path)
    module = oracle_module_name(path)
    # With ``PYTHONHOME`` set the oracle runs through the prewarm driver: this
    # keeps ``test.support.script_helper`` from isolating child processes, which
    # otherwise cannot import the source ``test`` package.
    use_driver = bool(cpython_env.get("PYTHONHOME"))
    oracle_cwd = ORACLE_ENV_ROOT if use_driver else lib_dir
    if path.is_dir():
        # Package tests (``test_json``, ``test_unittest``) ship a ``load_tests``
        # hook; Hydro cannot run that protocol yet, so drive it explicitly and
        # let the run report zero executed tests.
        hydro_cmd = [
            str(tea),
            "-c",
            f"import unittest\nunittest.main(module={module!r}, argv=[{module!r}])\n",
        ]
    else:
        hydro_cmd = [str(tea), "infuse", "--color=never", str(path)]
    workdir = Path(tempfile.mkdtemp(prefix=f"{path.stem}.", dir=str(log_path.parent)))
    cpython_stdout = workdir / "cpython.stdout"
    cpython_stderr = workdir / "cpython.stderr"
    hydro_stdout = workdir / "hydro.stdout"
    hydro_stderr = workdir / "hydro.stderr"
    try:
        key = None
        cached = None
        if oracle_cache is not None and path.is_file():
            try:
                digest = triage_cache.file_digest(path)
            except OSError as exc:
                log(f"warning: cannot hash {path} for the oracle cache: {exc}")
            else:
                key = triage_cache.cache_key(
                    f"{oracle_version}|{ORACLE_RUNNER}", name, digest
                )
                cached = oracle_cache.get(key)
        if use_driver:
            driver = (
                "from test.support import script_helper as _sh\n"
                "_sh.interpreter_requires_environment()\n"
                "import unittest\n"
                f"unittest.main(module={module!r}, argv=[{module!r}])\n"
            )
            cpython_cmd = [str(cpython), "-c", driver]
        else:
            cpython_cmd = [str(cpython), str(path)]
        oracle_stdout = cpython_stdout
        oracle_stderr = cpython_stderr
        if cached is not None:
            cpython_run = cached_oracle_run(cached, cpython_stderr)
            log(f"oracle cache: {name} hit ({cached.get('duration_ms')} ms)")
        else:
            cpython_run = run_in_group(
                cpython_cmd,
                cwd=oracle_cwd,
                env=cpython_env,
                timeout=timeout,
                min_avail_mb=min_avail_mb,
                stdout_path=cpython_stdout,
                stderr_path=cpython_stderr,
            )
            if not use_driver and retry_oracle_as_module(cpython_run):
                # CPython imports tests as ``test.test_<name>``; a script-mode
                # failure can be a ``__module__`` artifact, so retry through the
                # proper module runner before trusting the failure.
                module_stdout = workdir / "cpython_module.stdout"
                module_stderr = workdir / "cpython_module.stderr"
                module_cmd = [str(cpython), "-m", "unittest", module]
                module_run = run_in_group(
                    module_cmd,
                    cwd=lib_dir,
                    env=cpython_env,
                    timeout=timeout,
                    min_avail_mb=min_avail_mb,
                    stdout_path=module_stdout,
                    stderr_path=module_stderr,
                )
                if not (
                    module_run.get("timed_out")
                    or module_run.get("mem_killed")
                    or module_run.get("error")
                    or module_run.get("skipped")
                ):
                    cpython_run = module_run
                    cpython_cmd = module_cmd
                    oracle_stdout = module_stdout
                    oracle_stderr = module_stderr
            if (
                oracle_cache is not None
                and key is not None
                and triage_cache.is_cacheable(cpython_run)
            ):
                # A passing oracle has no first error; only failures cache text.
                oracle_error = (
                    first_error_from_files(oracle_stderr, oracle_stdout)
                    if cpython_run.get("exit") != 0
                    else None
                )
                entry = triage_cache.make_entry(cpython_run, oracle_error)
                if not oracle_cache.put(key, entry):
                    log(f"warning: cannot persist the oracle cache for {path.name}")
        if cpython_run.get("mem_killed"):
            # Do not start a second interpreter under the same memory pressure.
            hydro_run = {
                "exit": None,
                "timed_out": False,
                "timeout_reason": None,
                "last_test": None,
                "mem_killed": False,
                "mem_avail_mb": None,
                "skipped": True,
                "error": "not started: CPython oracle hit the memory watchdog",
                "duration_ms": 0.0,
            }
        else:
            hydro_run = run_in_group(
                hydro_cmd,
                cwd=ROOT,
                env=hydro_env,
                timeout=timeout,
                min_avail_mb=min_avail_mb,
                stdout_path=hydro_stdout,
                stderr_path=hydro_stderr,
                liveness=LivenessConfig(
                    idle_seconds=idle_seconds,
                    stuck_seconds=stuck_seconds,
                    hard_seconds=timeout,
                ),
            )
        status = classify(cpython_run, hydro_run)
        if status == compat.PASS_STATUS and ran_zero_tests((hydro_stdout, hydro_stderr)):
            status = ZERO_STATUS
        error = describe_failure(
            status,
            timeout=timeout,
            min_avail_mb=min_avail_mb,
            cpython_run=cpython_run,
            hydro_run=hydro_run,
            cpython_stderr=oracle_stderr,
            cpython_stdout=oracle_stdout,
            hydro_stderr=hydro_stderr,
            hydro_stdout=hydro_stdout,
        )
        write_log(
            log_path,
            test_path=path,
            source=source,
            cpython=cpython,
            tea=tea,
            cpython_cmd=cpython_cmd,
            hydro_cmd=hydro_cmd,
            cpython_run=cpython_run,
            hydro_run=hydro_run,
            cpython_stdout=oracle_stdout,
            cpython_stderr=oracle_stderr,
            hydro_stdout=hydro_stdout,
            hydro_stderr=hydro_stderr,
            status=status,
            error=error,
        )
        return {
            "name": name,
            "status": status,
            "error": error,
            "module": module_from_error(error),
            "timeout_reason": hydro_run.get("timeout_reason"),
            "last_test": hydro_run.get("last_test"),
            "cpython": {
                "exit": cpython_run["exit"],
                "timed_out": cpython_run["timed_out"],
                "mem_killed": cpython_run["mem_killed"],
                "duration_ms": cpython_run["duration_ms"],
            },
            "hydro": {
                "exit": hydro_run["exit"],
                "timed_out": hydro_run["timed_out"],
                "mem_killed": hydro_run["mem_killed"],
                "duration_ms": hydro_run["duration_ms"],
            },
            "log": str(log_path),
            "python_target": compat.TARGET_PYTHON,
            "source": str(source),
            "timeout": timeout,
            "idle_seconds": idle_seconds,
            "stuck_seconds": stuck_seconds,
            "min_avail_mb": min_avail_mb,
            "generated": utc_now(),
        }
    finally:
        shutil.rmtree(workdir, ignore_errors=True)


def failed_record(
    path: Path,
    *,
    source: Path,
    timeout: float,
    min_avail_mb: int,
    idle_seconds: float,
    stuck_seconds: float,
    log_path: Path,
    error: str,
) -> dict:
    if not log_path.exists():
        try:
            log_path.parent.mkdir(parents=True, exist_ok=True)
            log_path.write_text(
                f"# {subject_name(path)}\nstatus: {ERROR_STATUS}\n"
                f"first error: harness: {error}\n",
                encoding="utf-8",
            )
        except OSError as exc:
            log(f"warning: cannot write harness log {log_path}: {exc}")
    return {
        "name": subject_name(path),
        "status": ERROR_STATUS,
        "error": f"harness: {error}"[: compat.MAX_ERROR_CHARS],
        "module": "(harness)",
        "timeout_reason": None,
        "last_test": None,
        "cpython": {
            "exit": None,
            "timed_out": False,
            "mem_killed": False,
            "duration_ms": 0.0,
        },
        "hydro": {
            "exit": None,
            "timed_out": False,
            "mem_killed": False,
            "duration_ms": 0.0,
        },
        "log": str(log_path),
        "python_target": compat.TARGET_PYTHON,
        "source": str(source),
        "timeout": timeout,
        "idle_seconds": idle_seconds,
        "stuck_seconds": stuck_seconds,
        "min_avail_mb": min_avail_mb,
        "generated": utc_now(),
    }


# ---------------------------------------------------------------------- reports
def group_failures(records: list[dict]) -> dict[str, list[dict]]:
    by_error: dict[str, list[dict]] = defaultdict(list)
    by_module: dict[str, list[dict]] = defaultdict(list)
    for record in records:
        if record.get("status") not in BACKLOG_STATUSES:
            continue
        key = record.get("error") or "(no error captured)"
        by_error[key].append(record)
        by_module[record.get("module") or "(unclassified)"].append(record)

    def pack(groups: dict[str, list[dict]]) -> list[dict]:
        packed = []
        for key, items in groups.items():
            statuses = Counter(item["status"] for item in items)
            packed.append(
                {
                    "key": key,
                    "count": len(items),
                    "by_status": dict(sorted(statuses.items())),
                    "tests": sorted(item["name"] for item in items),
                }
            )
        packed.sort(key=lambda group: (-group["count"], group["key"]))
        return packed

    return {"by_error": pack(by_error), "by_module": pack(by_module)}


def summarize(records: list[dict], selected: int) -> dict:
    by_status = Counter(record["status"] for record in records)
    counts = {status: by_status.get(status, 0) for status in STATUSES}
    passed = counts[compat.PASS_STATUS]
    return {
        "selected": selected,
        "completed": len(records),
        "passed": passed,
        "failed": len(records) - passed,
        "backlog": sum(counts[status] for status in BACKLOG_STATUSES),
        "by_status": counts,
    }


def md_group_table(groups: list[dict], key_header: str) -> list[str]:
    lines = [
        f"| # | {key_header} | Tests | Statuses | Examples |",
        "| ---: | --- | ---: | --- | --- |",
    ]
    if not groups:
        return lines + ["| - | No Hydro-attributable failures. | 0 | - | - |"]
    for index, group in enumerate(groups, 1):
        statuses = ", ".join(
            f"{status}={count}" for status, count in group["by_status"].items()
        )
        examples = ", ".join(f"`{name}`" for name in group["tests"][:5])
        if len(group["tests"]) > 5:
            examples += f", … (+{len(group['tests']) - 5})"
        lines.append(
            f"| {index} | {compat.md_cell(group['key'], 160)} | {group['count']} | "
            f"{compat.md_cell(statuses)} | {compat.md_cell(examples) or '-'} |"
        )
    return lines


def render_markdown(
    *,
    meta: dict,
    summary: dict,
    groups: dict[str, list[dict]],
    records: list[dict],
) -> str:
    cpython = meta["cpython"]
    hydro = meta["hydro"]
    out: list[str] = []
    out.append("# CPython official-suite triage backlog")
    out.append("")
    out.append("Generated by `scripts/cpython_triage.py`.")
    out.append("")
    out.append(
        "Root-cause inventory and the strict 100 % gate: "
        "[`docs/FULL_COMPAT.md`](FULL_COMPAT.md)."
    )
    out.append("")
    out.append(
        f"Environment: CPython `{cpython['version']}` (`{cpython['path']}`) · "
        f"Hydro `{hydro['version']}` (`{hydro['path']}`)"
    )
    out.append("")
    out.append(f"Source: `{meta['source']}` · generated {meta['date']}")
    out.append("")
    out.append(f"Checkpoint: `{meta['checkpoint']}` · logs: `{meta['log_dir']}`")
    out.append("")
    out.append(
        f"Run complete: {'yes' if meta['complete'] else 'no'} · "
        f"{summary['completed']}/{summary['selected']} selected tests recorded · "
        f"{meta['elapsed_seconds']:g}s"
    )
    out.append("")
    out.append("## Summary")
    out.append("")
    out.append("| Status | Tests |")
    out.append("| --- | ---: |")
    for status in STATUSES:
        out.append(f"| {status} | {summary['by_status'][status]} |")
    out.append(f"| **Total** | {summary['completed']} |")
    out.append("")
    out.append(
        f"Backlog: **{summary['backlog']}** tests need Hydro work "
        "(`hydro_fail`, `timeout`, `memkill`, `error`). `expected_fail` means the "
        "CPython oracle also fails in this environment; `cpython_fail` means the "
        "oracle failed while Hydro passed."
    )
    out.append("")
    out.append("## Backlog by first error")
    out.append("")
    out.extend(md_group_table(groups["by_error"], "First error"))
    out.append("")
    out.append("## Backlog by module")
    out.append("")
    out.extend(md_group_table(groups["by_module"], "Module"))
    out.append("")
    timeouts = sorted(
        (record for record in records if record.get("status") == "timeout"),
        key=lambda record: record["name"],
    )
    if timeouts:
        out.append("## Timeout details")
        out.append("")
        out.append("| Test | Reason | Last test |")
        out.append("| --- | --- | --- |")
        for record in timeouts:
            out.append(
                f"| `{record['name']}` | "
                f"{compat.md_cell(record.get('timeout_reason') or 'hard cap / unknown', 160)} | "
                f"{compat.md_cell(record.get('last_test') or '-', 160)} |"
            )
        out.append("")
    out.append("## Per-test logs")
    out.append("")
    out.append(
        "Full stdout/stderr for every completed test is in "
        f"`{meta['log_dir']}/<test>.log`; the machine-readable report is "
        f"`{meta['json_path']}`."
    )
    out.append("")
    return "\n".join(out)


def build_payload(
    *,
    meta: dict,
    summary: dict,
    groups: dict[str, list[dict]],
    records: list[dict],
) -> dict:
    return {
        "meta": meta,
        "summary": summary,
        "backlog": groups,
        "tests": records,
    }


# ------------------------------------------------------------ oracle test layer
def subject_name(path: Path) -> str:
    """Return the ``test_*.py``-style name used in records and manifests.

    Package tests (``Lib/test/test_json/``) are directories; their manifest and
    record names keep the ``.py`` suffix so they match the task's test list.
    """
    return path.name if path.is_file() else f"{path.name}.py"


def oracle_module_name(path: Path) -> str:
    """Return the dotted ``test.*`` module name for the oracle and Hydro."""
    stem = path.name if path.is_dir() else path.stem
    return f"test.{stem}"


def _compile_oracle_module(
    compiler: str, output: Path, sources: list[Path], includes: list[Path]
) -> bool:
    """Compile one test-only extension module; return whether it was produced."""
    output.parent.mkdir(parents=True, exist_ok=True)
    command = [
        compiler,
        "-shared",
        "-fPIC",
        "-O2",
        *(f"-I{include}" for include in includes),
        "-o",
        str(output),
        *(str(source) for source in sources),
    ]
    try:
        result = subprocess.run(
            command,
            cwd=str(ROOT),
            capture_output=True,
            text=True,
            timeout=180,
        )
    except (OSError, subprocess.TimeoutExpired):
        return False
    if result.returncode != 0:
        log(f"warning: compiling {output.name} failed: {result.stderr.strip()[:300]}")
        return False
    return output.is_file()


def ensure_oracle_modules(source: Path) -> Path | None:
    """Build the test-only extension modules from the pinned source.

    The uv-managed CPython interpreter omits ``_testcapi``,
    ``_testlimitedcapi`` and ``_testbuffer``, so the official suite cannot run
    against it.  They are small and only depend on the public headers, so they
    are compiled once into ``.hydro`` and reused.  ``_testbuffer`` matters
    beyond its buffer helpers: ``test_buffer`` imports its ``PyBUF_*``
    constants with ``from _testbuffer import *``, and without the module those
    names are undefined even though CPython passes.
    Returns the directory holding them, or ``None`` when no compiler is present.
    """
    suffix = sysconfig.get_config_var("EXT_SUFFIX") or ".so"
    needed = {
        name: ORACLE_MODULES_ROOT / f"{name}{suffix}"
        for name in ("_testcapi", "_testlimitedcapi", "_testbuffer")
    }
    if all(path.is_file() for path in needed.values()):
        return ORACLE_MODULES_ROOT
    compiler = shutil.which("gcc") or shutil.which("cc")
    if compiler is None:
        return None

    includes: list[Path] = []
    include_dir = sysconfig.get_config_var("INCLUDEPY")
    if include_dir:
        includes.append(Path(include_dir))
    includes.extend(
        [source / "Include", source / "Include" / "internal", source / "Modules"]
    )
    # The interpreter's pyconfig advertises HAVE_SYS_SYSCTL_H even where glibc
    # has no such header; provide a declaration-only shim so the module builds.
    if not Path("/usr/include/sys/sysctl.h").exists():
        shim = ORACLE_ENV_ROOT / "include" / "sys"
        shim.mkdir(parents=True, exist_ok=True)
        (shim / "sysctl.h").write_text(
            "#pragma once\n#include <stddef.h>\n"
            "int sysctlbyname(const char *name, void *oldp, size_t *oldlenp,"
            " void *newp, size_t newlen);\n",
            encoding="utf-8",
        )
        includes.append(ORACLE_ENV_ROOT / "include")

    limited = [source / "Modules" / "_testlimitedcapi.c"] + sorted(
        (source / "Modules" / "_testlimitedcapi").rglob("*.c")
    )
    if not _compile_oracle_module(
        compiler,
        needed["_testlimitedcapi"],
        limited,
        includes + [source / "Modules" / "_testlimitedcapi"],
    ):
        return None
    capi = [source / "Modules" / "_testcapimodule.c"] + sorted(
        (source / "Modules" / "_testcapi").rglob("*.c")
    )
    if not _compile_oracle_module(
        compiler,
        needed["_testcapi"],
        capi,
        includes + [source / "Modules" / "_testcapi"],
    ):
        return None
    if not _compile_oracle_module(
        compiler,
        needed["_testbuffer"],
        [source / "Modules" / "_testbuffer.c"],
        includes,
    ):
        return None
    return ORACLE_MODULES_ROOT


def ensure_oracle_env(source: Path) -> tuple[str | None, str | None]:
    """Prepare a runnable oracle environment; return (PYTHONHOME, PYTHONPATH).

    CPython's ``test.support.script_helper`` documents ``PYTHONHOME`` as the way
    to run the suite from an installed interpreter: it makes subprocess helpers
    inherit the environment instead of isolating it (``-I``), which otherwise
    cannot import the source ``test`` package.  A neutral ``test`` view keeps
    ``sys._stdlib_dir`` consistent with ``os.__file__``.
    """
    prefix = sysconfig.get_config_var("prefix")
    if not prefix:
        return None, None
    env_root = ORACLE_ENV_ROOT
    env_root.mkdir(parents=True, exist_ok=True)
    source_test = source / "Lib" / "test"
    if not (env_root / "test").exists():
        os.symlink(str(source_test), str(env_root / "test"))
    # `test.test_tools` derives the source root by walking four parents up from
    # its ``__file__``.  Through the ``test`` symlink above that lands on the
    # directory *containing* the oracle view, so expose the source ``Tools``
    # tree there; otherwise ``test_clinic`` reports "clinic directory could not
    # be found" even though CPython passes.
    tools_link = ORACLE_ENV_ROOT.parent / "Tools"
    if (source / "Tools").is_dir() and not os.path.lexists(tools_link):
        os.symlink(str(source / "Tools"), str(tools_link))
    # test_unittest's functional test spawns ``python -E -m unittest discover``
    # with cwd=Lib/test/test_unittest, so ``import test`` must resolve there.
    # A stub package (not a symlink to Lib/test, which would make discovery
    # recurse forever) forwards its ``__path__`` to the real package and defines
    # ``load_tests`` so discovery does not descend into it.
    unittest_dir = source_test / "test_unittest"
    inner = unittest_dir / "test"
    if unittest_dir.is_dir() and not inner.is_dir():
        if inner.is_symlink():
            inner.unlink()
        inner.mkdir()
        (inner / "__init__.py").write_text(
            "import os\n"
            "__path__ = [os.path.abspath(os.path.join("
            "os.path.dirname(__file__), '..', '..'))]\n\n"
            "def load_tests(loader, tests, pattern):\n"
            "    return tests\n",
            encoding="utf-8",
        )

    entries = [str(env_root)]
    modules = ensure_oracle_modules(source)
    if modules is not None:
        entries.append(str(modules))
    return str(prefix), os.pathsep.join(entries)


# ------------------------------------------------------------------------ main
def env_for_runs(source: Path) -> tuple[dict[str, str], dict[str, str]]:
    env = dict(os.environ)
    env["BROWSER"] = "true"  # keep `import antigravity`/webbrowser from opening a window
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    env.setdefault("NO_COLOR", "1")
    cpython_env = dict(env)
    oracle_home, oracle_path = ensure_oracle_env(source)
    if oracle_home and oracle_path:
        cpython_env["PYTHONHOME"] = oracle_home
        cpython_env["PYTHONPATH"] = oracle_path
    else:
        cpython_env["PYTHONPATH"] = str(source / "Lib")
    hydro_env = dict(env)
    # Hydro resolves its standard library from the vendored ``stdlib/py`` tree.
    # The helper root supplies only the source tree's ``test.test_<x>`` helper
    # modules; ``test.support``/``test.libregrtest`` come from the vendored
    # tree.
    helper = compat.test_helper_root(source)
    # CPython's ``test.test_tools`` derives the source root by walking up from
    # its ``__file__`` (``test/test_tools/__init__.py`` -> ``test`` -> ``Lib``
    # -> source root) and then looks for ``Tools``. The helper root flattens
    # ``Lib/test`` to ``test``, so add a ``Lib`` view (a symlink to the helper
    # root itself) and expose the source tree's ``Tools``. The package is then
    # imported through ``<helper>/Lib/test`` exactly like CPython's ``Lib``.
    lib_view = helper / "Lib"
    if not lib_view.exists():
        os.symlink(".", lib_view)
        tools = source / "Tools"
        if tools.is_dir():
            os.symlink(tools, helper / "Tools")
    hydro_env["PYTHONPATH"] = str(lib_view)
    # Official CPython tests assert that statically-known-invalid operations
    # (`None in 'abc'`, `range()`, `'a' < 1`) raise their runtime TypeError.
    # Compile them to the dynamic operation instead of failing the build;
    # syntax/unsupported-construct diagnostics stay fatal.
    hydro_env["HYDRO_COMPAT_RUNTIME_ERRORS"] = "1"
    # CPython's own test files are not written against Hydro's strict typing
    # rules; they must keep exact CPython runtime semantics (`docs/STRICT_TYPING.md`).
    hydro_env["HYDRO_TYPES"] = "none"
    hydro_env["HYDRO_COMPILE_CACHE_DIR"] = compile_cache_dir()
    return cpython_env, hydro_env


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(
        description=(
            "Resumable triage of CPython's official Lib/test suite against Hydro "
            "(full per-test logs, memory watchdog, JSONL checkpoint)."
        ),
    )
    ap.add_argument("--source", metavar="PATH", help="CPython source tree (default: pinned cache)")
    ap.add_argument("--cpython", metavar="PATH", help="CPython oracle executable (default: pinned)")
    ap.add_argument("--tea", help="path to the Hydro binary (default: $HYDRO_BIN, release, debug)")
    ap.add_argument("--limit", type=int, help="run at most N selected tests (chunked triage)")
    ap.add_argument("--only", help="comma-separated test names (with or without .py)")
    ap.add_argument(
        "--workers",
        type=int,
        choices=range(1, MAX_WORKERS + 1),
        default=DEFAULT_WORKERS,
        metavar=f"1-{MAX_WORKERS}",
        help=f"concurrent tests (1-{MAX_WORKERS}, default {DEFAULT_WORKERS})",
    )
    ap.add_argument(
        "--timeout",
        type=float,
        default=DEFAULT_TIMEOUT,
        help=f"hard per-interpreter cap in seconds, then SIGTERM/SIGKILL (default {DEFAULT_TIMEOUT:g})",
    )
    ap.add_argument(
        "--idle-seconds",
        type=float,
        default=DEFAULT_IDLE_SECONDS,
        help="kill a Hydro run with no CPU progress and no new output for this "
        f"many seconds (default {DEFAULT_IDLE_SECONDS:g}; 0 disables)",
    )
    ap.add_argument(
        "--stuck-seconds",
        type=float,
        default=DEFAULT_STUCK_SECONDS,
        help="kill a Hydro run whose unittest progress line has not advanced for "
        f"this many seconds while CPU burns (default {DEFAULT_STUCK_SECONDS:g}; 0 disables)",
    )
    ap.add_argument(
        "--min-avail-mb",
        type=int,
        default=env_int("HYDRO_MIN_AVAIL_MB", 1500),
        help="kill the test group below this MemAvailable threshold in MB "
        "(default: $HYDRO_MIN_AVAIL_MB or 1500; 0 disables)",
    )
    ap.add_argument(
        "--resume",
        action="store_true",
        help="keep the JSONL checkpoint and skip tests already recorded for this source/timeout",
    )
    ap.add_argument(
        "--relevant",
        action="store_true",
        help=f"run only tests listed in {DEFAULT_RELEVANT.relative_to(ROOT)} "
        "(skip expected_fail/cpython_fail tests without running either interpreter)",
    )
    ap.add_argument(
        "--no-oracle-cache",
        action="store_true",
        help=f"ignore and do not update the oracle cache ({DEFAULT_ORACLE_CACHE.relative_to(ROOT)})",
    )
    ap.add_argument("--json", metavar="PATH", help=f"JSON report path (default: {DEFAULT_JSON})")
    ap.add_argument("--md", metavar="PATH", help=f"Markdown backlog path (default: {DEFAULT_MD})")
    return ap.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    _STOP.clear()

    if args.timeout <= 0:
        log("error: --timeout must be positive")
        return 1
    if args.idle_seconds < 0:
        log("error: --idle-seconds must be non-negative (0 disables)")
        return 1
    if args.stuck_seconds < 0:
        log("error: --stuck-seconds must be non-negative (0 disables)")
        return 1
    if args.limit is not None and args.limit < 0:
        log("error: --limit must be non-negative")
        return 1
    if args.min_avail_mb < 0:
        log("error: --min-avail-mb must be non-negative (0 disables the watchdog)")
        return 1

    tea, hydro_error = compat.resolve_hydro(args.tea)
    if tea is None:
        log(f"error: {hydro_error}")
        return 2

    cpython, cpython_version, cpython_error = compat.resolve_cpython(args.cpython)
    if cpython is None or cpython_version is None:
        log(f"error: {cpython_error}")
        return 2

    source, source_error = compat.resolve_source(args.source, allow_download=True)
    if source is None:
        log(f"error: {source_error}")
        return 2

    test_dir = source / "Lib" / "test"
    # With --relevant the limit must count *kept* tests, not discovered ones.
    discovery_limit = None if args.relevant else args.limit
    paths, unknown = compat.discover_tests(test_dir, args.only, discovery_limit)
    if args.only:
        # ``test_json`` and ``test_unittest`` are packages (``test_*/__init__.py``)
        # with a ``load_tests`` hook, not top-level ``test_*.py`` files.
        for part in (piece.strip() for piece in args.only.split(",")):
            name = part[:-3] if part.endswith(".py") else part
            package = test_dir / name
            if name and package.is_dir() and (package / "__init__.py").is_file():
                if package not in paths:
                    paths.append(package)
        paths.sort(key=lambda path: path.name)
        known = {path.name for path in paths}
        unknown = [name for name in unknown if name not in known]
    for name in unknown:
        log(f"warning: test not found in {test_dir}: {name}")
    if not paths:
        log(f"error: no test_*.py selected in {test_dir}")
        return 1

    skipped_irrelevant: list[str] = []
    if args.relevant:
        try:
            relevant = triage_cache.load_relevant(DEFAULT_RELEVANT)
        except (OSError, ValueError) as exc:
            log(f"error: {exc}")
            log("hint: write it with `python3 <orch>/baseline.py relevant`")
            return 2
        kept, skipped_irrelevant = triage_cache.select_relevant(
            [subject_name(path) for path in paths], relevant
        )
        if skipped_irrelevant:
            log(
                f"relevant: skipping {len(skipped_irrelevant)} test(s) excluded by "
                f"{DEFAULT_RELEVANT.relative_to(ROOT)}"
            )
        kept_names = set(kept)
        paths = [path for path in paths if subject_name(path) in kept_names]
        if args.limit is not None:
            paths = paths[: args.limit]
        if not paths:
            log(
                f"error: no relevant test_*.py selected in {test_dir} "
                f"(all {len(skipped_irrelevant)} are excluded by {DEFAULT_RELEVANT.relative_to(ROOT)})"
            )
            return 1

    json_path = Path(args.json).expanduser() if args.json else DEFAULT_JSON
    md_path = Path(args.md).expanduser() if args.md else DEFAULT_MD
    checkpoint_path = DEFAULT_CHECKPOINT
    log_dir = OUT_ROOT
    log_dir.mkdir(parents=True, exist_ok=True)
    oracle_cache = None
    if not args.no_oracle_cache:
        oracle_cache = triage_cache.OracleCache.load(DEFAULT_ORACLE_CACHE)
        log(
            f"oracle cache: {oracle_cache.count()} entr(ies) from {DEFAULT_ORACLE_CACHE}"
        )
    if args.min_avail_mb > 0:
        avail = available_mb()
        if avail is None:
            log("warning: /proc/meminfo unavailable; memory watchdog disabled")
        else:
            log(
                f"memory watchdog: {avail} MB available, "
                f"killing below {args.min_avail_mb} MB"
            )

    if not args.resume:
        reset_checkpoint(checkpoint_path)
    checkpoint = load_checkpoint(checkpoint_path)
    resumable = {
        name: record
        for name, record in checkpoint.items()
        if record_matches(
            record,
            source=source,
            timeout=args.timeout,
            min_avail_mb=args.min_avail_mb,
        )
    }
    selected_names = [subject_name(path) for path in paths]
    results: dict[str, dict] = {
        name: resumable[name] for name in selected_names if name in resumable
    }
    pending = [path for path in paths if subject_name(path) not in results]

    if resumable:
        log(
            f"resume: {sum(1 for p in paths if subject_name(p) in resumable)} "
            "test(s) already recorded"
        )
    if not pending:
        log("nothing to run; rebuilding reports from the checkpoint")

    cpython_env, hydro_env = env_for_runs(source)
    started = time.perf_counter()
    interrupted = False
    total = len(pending)

    if pending:
        executor = ThreadPoolExecutor(max_workers=args.workers)
        futures = {}
        try:
            for path in pending:
                futures[
                    executor.submit(
                        evaluate_test,
                        path,
                        source=source,
                        cpython=cpython,
                        tea=tea,
                        timeout=args.timeout,
                        min_avail_mb=args.min_avail_mb,
                        idle_seconds=args.idle_seconds,
                        stuck_seconds=args.stuck_seconds,
                        cpython_env=cpython_env,
                        hydro_env=hydro_env,
                        log_path=log_dir / f"{subject_name(path)[:-3]}.log",
                        oracle_cache=oracle_cache,
                        oracle_version=cpython_version,
                    )
                ] = path
            for index, future in enumerate(as_completed(futures), 1):
                path = futures[future]
                try:
                    record = future.result()
                except Exception as exc:  # a worker bug must not lose the run
                    log(f"error: {subject_name(path)} crashed the worker: {exc}")
                    record = failed_record(
                        path,
                        source=source,
                        timeout=args.timeout,
                        min_avail_mb=args.min_avail_mb,
                        idle_seconds=args.idle_seconds,
                        stuck_seconds=args.stuck_seconds,
                        log_path=log_dir / f"{subject_name(path)[:-3]}.log",
                        error=str(exc),
                    )
                results[subject_name(path)] = record
                try:
                    append_checkpoint(checkpoint_path, record)
                except OSError as exc:
                    log(f"error: cannot append checkpoint {checkpoint_path}: {exc}")
                log(
                    f"[{index}/{total}] {subject_name(path)}: {record['status']}"
                    + (f" — {record['error']}" if record.get("error") else "")
                )
        except KeyboardInterrupt:
            interrupted = True
            _STOP.set()
            log("interrupt: terminating running test groups; checkpoint is intact")
            terminate_active()
        finally:
            executor.shutdown(wait=True, cancel_futures=interrupted)
    else:
        counts = Counter(record["status"] for record in results.values())
        detail = ", ".join(
            f"{status}={count}" for status, count in sorted(counts.items())
        )
        log("checkpoint: " + (detail or "empty"))

    elapsed = round(time.perf_counter() - started, 1)
    date = utc_now()
    records = [results[name] for name in selected_names if name in results]
    summary = summarize(records, len(paths))
    groups = group_failures(records)

    only = (
        sorted(part.strip() for part in args.only.split(",") if part.strip())
        if args.only
        else None
    )
    meta = {
        "date": date,
        "python_target": compat.TARGET_PYTHON,
        "cpython": {"path": str(cpython), "version": cpython_version},
        "hydro": {"path": str(tea), "version": compat.hydro_version(tea)},
        "source": str(source),
        "checkpoint": str(checkpoint_path),
        "log_dir": str(log_dir),
        "json_path": str(json_path),
        "md_path": str(md_path),
        "options": {
            "timeout": args.timeout,
            "idle_seconds": args.idle_seconds,
            "stuck_seconds": args.stuck_seconds,
            "min_avail_mb": args.min_avail_mb,
            "workers": args.workers,
            "limit": args.limit,
            "only": only,
            "resume": args.resume,
            "relevant": args.relevant,
            "oracle_cache": not args.no_oracle_cache,
        },
        "skipped_irrelevant": sorted(skipped_irrelevant),
        "complete": len(records) == len(paths) and not interrupted,
        "interrupted": interrupted,
        "elapsed_seconds": elapsed,
        "cwd": str(ROOT),
    }
    payload = build_payload(meta=meta, summary=summary, groups=groups, records=records)
    compat.write_text(
        json_path,
        json.dumps(payload, indent=2, sort_keys=True, ensure_ascii=False) + "\n",
    )
    compat.write_text(
        md_path,
        render_markdown(meta=meta, summary=summary, groups=groups, records=records),
    )

    log(
        f"triage: {summary['completed']}/{summary['selected']} recorded "
        f"({summary['passed']} pass, {summary['failed']} fail, "
        f"{summary['backlog']} backlog) in {elapsed:g}s -> {json_path}, {md_path}"
    )
    for status in STATUSES:
        if summary["by_status"][status]:
            log(f"  {status}: {summary['by_status'][status]}")
    if interrupted:
        log(f"interrupted; continue with: {sys.argv[0]} --resume")
        return 130
    return 0


if __name__ == "__main__":
    sys.exit(main())
