"""Machine-wide build slots and the coordination message board.

The dispatcher puts ``tools/orch/shims`` first on PATH for harnesses, gate
stages and lanes, so every cargo invocation goes through the shim.  Heavy
cargo subcommands take one of N flock-backed slot files before they start;
the kernel releases the lock when the holder exits, so a crashed holder never
blocks the machine.  Light commands pass straight through.  Holders, waiters
and free-form notes are visible through ``orch.py slots``/``board``/``say``
and the monitor.
"""

from __future__ import annotations

import fcntl
import json
import os
import shlex
import signal
import subprocess
import sys
import time
from pathlib import Path

SLOTS_ENV = "HYDRO_BUILD_SLOTS"
TASK_ENV = "HYDRO_ORCH_TASK"
LANE_ENV = "HYDRO_ORCH_LANE"
RUNTIME_NAME = "hydro-orch"
DEFAULT_SLOTS = 2
POLL_SECONDS = 0.25
WAIT_MESSAGE_SECONDS = 30.0
BOARD_MAX_BYTES = 1024 * 1024
BOARD_KINDS = ("note", "build", "test", "warn")
BOARD_DEFAULT_LINES = 30
WAITER_MAX_AGE = 6 * 3600

HEAVY_SUBCOMMANDS = frozenset(
    {
        "build",
        "b",
        "check",
        "c",
        "clippy",
        "test",
        "t",
        "nextest",
        "run",
        "r",
        "doc",
        "bench",
        "install",
    }
)
# Cargo global options that consume a following value, before the subcommand.
VALUE_OPTIONS = frozenset(
    {
        "--color",
        "--config",
        "--target-dir",
        "--manifest-path",
        "--message-format",
        "--jobs",
        "-j",
        "-Z",
    }
)
FLAG_OPTIONS = frozenset(
    {
        "-v",
        "--verbose",
        "-q",
        "--quiet",
        "--frozen",
        "--locked",
        "--offline",
        "--no-default-features",
    }
)


class _SignalExit(Exception):
    """Raised from a SIGINT/SIGTERM handler so cleanup always runs."""

    def __init__(self, signum: int) -> None:
        super().__init__(signum)
        self.signum = signum


# ---------------------------------------------------------------------------
# Paths and small helpers


def runtime_dir() -> Path:
    """Return the machine-wide coordination directory."""
    base = os.environ.get("XDG_RUNTIME_DIR") or "/tmp"
    return Path(base) / RUNTIME_NAME


def shims_dir() -> Path:
    """Return the absolute directory holding the PATH shims."""
    return Path(__file__).resolve().parents[1] / "shims"


def utc_now() -> str:
    """Return the current UTC timestamp in ISO form."""
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())


def ensure_dir(path: Path, mode: int = 0o700) -> Path:
    """Create a private directory and enforce its mode."""
    path = Path(path)
    path.mkdir(parents=True, exist_ok=True)
    try:
        os.chmod(path, mode)
    except OSError:
        pass
    return path


def fmt_duration(seconds: object) -> str:
    """Format a duration compactly: 12s, 4m12s, 2h05m."""
    if isinstance(seconds, bool) or not isinstance(seconds, (int, float)):
        return "n/a"
    total = max(0, int(round(seconds)))
    hours, rest = divmod(total, 3600)
    minutes, secs = divmod(rest, 60)
    if hours:
        return f"{hours}h{minutes:02d}m"
    if minutes:
        return f"{minutes}m{secs:02d}s"
    return f"{secs}s"


def slot_count() -> int:
    """Return the number of build slots (HYDRO_BUILD_SLOTS, default 2)."""
    raw = os.environ.get(SLOTS_ENV, "")
    try:
        value = int(raw)
    except (TypeError, ValueError):
        value = DEFAULT_SLOTS
    return max(1, value)


def task_id() -> str | None:
    """Return the task id exported by the dispatcher, if any."""
    value = os.environ.get(TASK_ENV, "").strip()
    return value or None


def lane_name(repo_root: Path | str | None = None) -> str:
    """Return the lane name from the environment or the worktree path."""
    env = os.environ.get(LANE_ENV, "").strip()
    if env:
        return env
    root = Path(repo_root).resolve() if repo_root is not None else Path.cwd()
    parts = root.parts
    for index in range(len(parts) - 1):
        if parts[index] == "lanes":
            return f"lane/{parts[index + 1]}"
    return "main"


def apply_child_env(
    base: dict[str, str] | None = None,
    task: str | None = None,
    lane: str | None = None,
) -> dict[str, str]:
    """Return a child environment with the shim first on PATH.

    The coordination variables tell the shim and the board which lane and
    task a command belongs to.  An explicit ``base`` is copied, never
    mutated.
    """
    env = dict(os.environ if base is None else base)
    shim = shims_dir()
    entries: list[str] = []
    for entry in env.get("PATH", "").split(os.pathsep):
        if not entry:
            continue
        try:
            if Path(entry).resolve() == shim:
                continue
        except OSError:
            pass
        entries.append(entry)
    env["PATH"] = os.pathsep.join([str(shim), *entries])
    if task is not None:
        env[TASK_ENV] = str(task)
    env[LANE_ENV] = lane if lane is not None else lane_name()
    return env


def env_uses_shims(env: dict[str, str]) -> bool:
    """Return True when PATH starts with the catalogued shim directory."""
    first = env.get("PATH", "").split(os.pathsep)[0]
    if not first:
        return False
    try:
        return Path(first).resolve() == shims_dir()
    except OSError:
        return False


def _read_json(path: Path) -> dict | None:
    """Read a JSON object, returning None on any problem."""
    try:
        data = json.loads(Path(path).read_text(encoding="utf-8", errors="replace"))
    except (OSError, ValueError):
        return None
    return data if isinstance(data, dict) else None


def _write_json_atomic(path: Path, data: dict) -> None:
    """Write a JSON object through a temporary sibling and rename."""
    path = Path(path)
    ensure_dir(path.parent)
    tmp = path.with_name(f"{path.name}.tmp{os.getpid()}")
    tmp.write_text(json.dumps(data, sort_keys=True) + "\n", encoding="utf-8")
    os.replace(tmp, path)


def _pid_alive(pid: object) -> bool:
    """Return True when a pid still exists."""
    if isinstance(pid, bool) or not isinstance(pid, int) or pid <= 0:
        return False
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    except OSError:
        return False
    return True


def summarize_holder(holder: dict, now: float | None = None) -> dict:
    """Return a display-friendly view of a holder or waiter record."""
    now = time.time() if now is None else now
    command = " ".join(str(part) for part in holder.get("command") or [])
    started = holder.get("started_at")
    age: float | None = None
    if isinstance(started, (int, float)) and not isinstance(started, bool):
        age = max(0.0, now - float(started))
    return {
        "pid": holder.get("pid"),
        "lane": holder.get("lane") or "main",
        "task": holder.get("task"),
        "cwd": holder.get("cwd"),
        "command": command,
        "age_seconds": round(age, 1) if age is not None else None,
        "age_text": fmt_duration(age) if age is not None else "n/a",
    }


def _short_command(command: str, limit: int = 60) -> str:
    """Shorten a command line for one-line holder descriptions."""
    if len(command) <= limit:
        return command
    return command[: max(0, limit - 3)] + "..."


def describe_holder(holder: dict, show_pid: bool = False) -> str:
    """Describe a holder as ``lane task: command, age``."""
    summary = summarize_holder(holder)
    who = summary["lane"] or "main"
    if summary["task"]:
        who += f" task {summary['task']}"
    text = f"{who}: {_short_command(summary['command'])}, {summary['age_text']}"
    if show_pid and summary["pid"] is not None:
        text += f" (pid {summary['pid']})"
    return text


# ---------------------------------------------------------------------------
# Slots


def holder_record(
    command: list[str],
    cwd: Path | str | None = None,
    task: str | None = None,
    lane: str | None = None,
) -> dict:
    """Build the sidecar record for a slot holder."""
    directory = Path(cwd).resolve() if cwd is not None else Path.cwd().resolve()
    return {
        "pid": os.getpid(),
        "cwd": str(directory),
        "task": task if task is not None else task_id(),
        "lane": lane or lane_name(directory),
        "command": [str(part) for part in command],
        "started_at": time.time(),
        "started": utc_now(),
    }


class Slot:
    """One acquired build slot backed by an flock'ed file."""

    def __init__(self, index: int, fd: int, holder_path: Path) -> None:
        self.index = index
        self._fd: int | None = fd
        self._holder_path = holder_path

    def release(self) -> None:
        """Remove the holder sidecar and drop the lock."""
        if self._fd is None:
            return
        try:
            self._holder_path.unlink()
        except OSError:
            pass
        try:
            fcntl.flock(self._fd, fcntl.LOCK_UN)
        finally:
            try:
                os.close(self._fd)
            except OSError:
                pass
            self._fd = None


def _slot_paths(index: int) -> tuple[Path, Path]:
    """Return (lock path, holder sidecar path) for one slot index."""
    directory = runtime_dir() / "slots"
    return directory / f"{index}.lock", directory / f"{index}.holder.json"


def try_acquire_slot(index: int, holder: dict) -> Slot | None:
    """Try one slot without blocking; return the slot or None."""
    lock_path, holder_path = _slot_paths(index)
    ensure_dir(lock_path.parent)
    try:
        fd = os.open(lock_path, os.O_RDWR | os.O_CREAT, 0o600)
    except OSError:
        return None
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        os.close(fd)
        return None
    try:
        _write_json_atomic(holder_path, holder)
    except OSError:
        pass
    return Slot(index, fd, holder_path)


def slot_states(create: bool = True) -> list[dict]:
    """Return one state record per slot: index, held, holder.

    With ``create=False`` nothing is written or created; a missing runtime
    directory yields only free slots, which keeps the monitor read-only.
    """
    count = slot_count()
    states: list[dict] = []
    for index in range(count):
        lock_path, holder_path = _slot_paths(index)
        state = {"index": index, "held": False, "holder": None}
        flags = os.O_RDONLY if not create else os.O_RDWR | os.O_CREAT
        try:
            fd = os.open(lock_path, flags, 0o600)
        except OSError:
            states.append(state)
            continue
        try:
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except OSError:
                state["held"] = True
                state["holder"] = _read_json(holder_path)
            else:
                fcntl.flock(fd, fcntl.LOCK_UN)
        finally:
            os.close(fd)
        states.append(state)
    return states


def waiting_message(prefix: str = "cargo", states: list[dict] | None = None) -> str:
    """Build the periodic one-line wait message."""
    if states is None:
        states = slot_states(create=False)
    holders = [
        state["holder"]
        for state in states
        if state.get("held") and isinstance(state.get("holder"), dict)
    ]
    if holders:
        detail = "held by " + describe_holder(holders[0])
    else:
        detail = "holder unknown"
    return f"{prefix}: waiting for a build slot ({detail})"


def register_waiter(holder: dict) -> None:
    """Record a waiting process so slots/monitor can show it."""
    directory = ensure_dir(runtime_dir() / "waiters")
    record = dict(holder)
    record["waited_since"] = time.time()
    try:
        _write_json_atomic(directory / f"{os.getpid()}.json", record)
    except OSError:
        pass


def unregister_waiter() -> None:
    """Remove this process's waiter record."""
    try:
        (runtime_dir() / "waiters" / f"{os.getpid()}.json").unlink()
    except OSError:
        pass


def read_waiters() -> list[dict]:
    """Return live waiter records, ignoring stale or malformed files."""
    directory = runtime_dir() / "waiters"
    try:
        entries = list(directory.glob("*.json"))
    except OSError:
        return []
    now = time.time()
    waiters: list[dict] = []
    for entry in entries:
        record = _read_json(entry)
        if not isinstance(record, dict) or not _pid_alive(record.get("pid")):
            continue
        waited = record.get("waited_since")
        if isinstance(waited, (int, float)) and not isinstance(waited, bool):
            if now - float(waited) > WAITER_MAX_AGE:
                continue
        waiters.append(record)
    waiters.sort(key=lambda item: float(item.get("waited_since") or 0.0))
    return waiters


def acquire_slot(
    holder: dict,
    prefix: str = "cargo",
    stream: object | None = None,
    wait_seconds: float = WAIT_MESSAGE_SECONDS,
    register: bool = True,
) -> Slot:
    """Block until one of the N slots is free and return it.

    The first wait line is printed immediately, then every ``wait_seconds``.
    Waiting is interruptible: SIGINT/SIGTERM raise and the waiter record is
    removed.  A crashed holder frees its slot via the kernel's flock cleanup.
    """
    out = sys.stderr if stream is None else stream
    registered = False
    next_message = time.monotonic()
    try:
        while True:
            for index in range(slot_count()):
                slot = try_acquire_slot(index, holder)
                if slot is not None:
                    return slot
            if register and not registered:
                register_waiter(holder)
                registered = True
            now = time.monotonic()
            if now >= next_message:
                print(
                    waiting_message(prefix, slot_states(create=False)),
                    file=out,
                    flush=True,
                )
                next_message = now + max(0.001, wait_seconds)
            time.sleep(POLL_SECONDS)
    finally:
        if registered:
            unregister_waiter()


# ---------------------------------------------------------------------------
# Message board


def board_path() -> Path:
    """Return the board file path."""
    return runtime_dir() / "board.jsonl"


def append_board(
    kind: str,
    text: str,
    lane: str | None = None,
    task: str | None = None,
) -> dict:
    """Append one board entry, rotating an oversized board first."""
    entry = {
        "ts": utc_now(),
        "lane": lane or lane_name(),
        "task": task if task is not None else task_id(),
        "kind": kind,
        "text": str(text),
    }
    path = board_path()
    ensure_dir(path.parent)
    lock_path = path.with_name("board.lock")
    fd = os.open(lock_path, os.O_RDWR | os.O_CREAT, 0o600)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX)
        try:
            size = path.stat().st_size
        except OSError:
            size = 0
        if size > BOARD_MAX_BYTES:
            try:
                os.replace(path, path.with_name(path.name + ".1"))
            except OSError:
                pass
        with path.open("a", encoding="utf-8") as handle:
            handle.write(json.dumps(entry, sort_keys=True) + "\n")
    finally:
        try:
            fcntl.flock(fd, fcntl.LOCK_UN)
        finally:
            os.close(fd)
    return entry


def _board_post(holder: dict, kind: str, text: str) -> None:
    """Post a board entry, never letting bookkeeping break a build."""
    try:
        append_board(
            kind,
            text,
            lane=holder.get("lane") if isinstance(holder, dict) else None,
            task=holder.get("task") if isinstance(holder, dict) else None,
        )
    except OSError:
        pass


def _board_entries(path: Path) -> list[dict]:
    """Parse one board file, skipping malformed lines."""
    try:
        lines = Path(path).read_text(encoding="utf-8", errors="replace").splitlines()
    except OSError:
        return []
    entries: list[dict] = []
    for line in lines:
        stripped = line.strip()
        if not stripped:
            continue
        try:
            value = json.loads(stripped)
        except ValueError:
            continue
        if isinstance(value, dict):
            entries.append(value)
    return entries


def read_board(limit: int = BOARD_DEFAULT_LINES) -> list[dict]:
    """Return the last ``limit`` board entries, including the rotated file."""
    path = board_path()
    entries = _board_entries(path.with_name(path.name + ".1"))
    entries.extend(_board_entries(path))
    if limit <= 0:
        return entries
    return entries[-limit:]


def format_board_entry(entry: dict) -> str:
    """Render one board entry as a single line."""
    lane = str(entry.get("lane") or "main")
    task = entry.get("task")
    kind = str(entry.get("kind") or "note")
    text = " ".join(str(entry.get("text") or "").split())
    who = lane + (f"/{task}" if task else "")
    return f"{entry.get('ts', '?')}  {who:<14} [{kind:<5}] {text}"


def slot_lines(include_waiters: bool = True) -> list[str]:
    """Return human-readable slot and waiter lines."""
    lines: list[str] = []
    for state in slot_states(create=False):
        holder = state.get("holder")
        if state.get("held") and isinstance(holder, dict):
            lines.append(
                f"slot {state['index']}: held by {describe_holder(holder, show_pid=True)}"
            )
        else:
            lines.append(f"slot {state['index']}: free")
    if include_waiters:
        waiters = read_waiters()
        for waiter in waiters:
            lines.append(f"waiting: {describe_holder(waiter, show_pid=True)}")
        if not waiters:
            lines.append("waiters: none")
    return lines


def cmd_board() -> int:
    """Print recent board entries and the current slot holders."""
    entries = read_board(BOARD_DEFAULT_LINES)
    print(f"board ({len(entries)} entries, newest last):")
    if not entries:
        print("  n/a")
    for entry in entries:
        print("  " + format_board_entry(entry))
    print("slots:")
    for line in slot_lines(include_waiters=False):
        print("  " + line)
    return 0


def cmd_slots() -> int:
    """Print current slot holders and waiters."""
    print(f"slots (N={slot_count()}):")
    for line in slot_lines(include_waiters=True):
        print("  " + line)
    return 0


def cmd_say(text: str, kind: str = "note") -> int:
    """Append one note to the board."""
    if kind not in BOARD_KINDS:
        print(f"orch: error: unknown board kind '{kind}'", file=sys.stderr)
        return 2
    entry = append_board(kind, text)
    print(f"board: wrote {format_board_entry(entry)}")
    return 0


# ---------------------------------------------------------------------------
# Command execution: with-slot helper and the cargo shim


def _command_text(args: list[str]) -> str:
    """Render a shim command for the board and holder sidecar."""
    text = "cargo " + shlex.join([str(arg) for arg in args])
    return text if len(text) <= 160 else text[:157] + "..."


def normalize_exit(code: int | None) -> int:
    """Convert a wait status into a shell-style exit code."""
    if code is None:
        return 1
    if code < 0:
        return min(255, 128 - code)
    return min(255, code)


def _wait_child(state: dict, timeout: float = 10.0) -> int | None:
    """Wait for the child after a signal, killing it if it lingers."""
    child = state.get("child")
    if child is None:
        return None
    try:
        return child.wait(timeout=timeout)
    except subprocess.TimeoutExpired:
        try:
            child.kill()
        except OSError:
            pass
        try:
            return child.wait(timeout=5)
        except subprocess.TimeoutExpired:
            return None


def _install_signal_handlers(state: dict) -> None:
    """Make SIGINT/SIGTERM forward to the child and raise for cleanup."""

    def handler(signum, frame):  # noqa: ARG001 - signal handler signature
        state["signum"] = signum
        child = state.get("child")
        if child is not None and child.poll() is None:
            try:
                child.send_signal(signum)
            except OSError:
                pass
        raise _SignalExit(signum)

    for signum in (signal.SIGINT, signal.SIGTERM):
        try:
            signal.signal(signum, handler)
        except (OSError, ValueError):
            pass


def with_slot_main(argv: list[str]) -> int:
    """Run a command while holding one slot (used by the official stage)."""
    argv = [str(part) for part in argv]
    if argv and argv[0] == "--":
        argv = argv[1:]
    if not argv:
        print("orch with-slot: missing command", file=sys.stderr)
        return 2
    holder = holder_record(argv)
    started = time.monotonic()
    state = {"child": None, "slot": None, "signum": None}
    _install_signal_handlers(state)
    exit_code: int | None = None
    try:
        slot = acquire_slot(holder, prefix="orch")
        state["slot"] = slot
        _board_post(holder, "build", f"command started: {shlex.join(argv)}")
        child = subprocess.Popen(argv)
        state["child"] = child
        exit_code = child.wait()
    except _SignalExit as exc:
        _wait_child(state)
        exit_code = 128 + exc.signum
    except KeyboardInterrupt:
        _wait_child(state)
        exit_code = 130
    except OSError as exc:
        if state.get("slot") is None:
            print(f"orch with-slot: cannot take a build slot: {exc}", file=sys.stderr)
        else:
            print(f"orch with-slot: cannot start {argv[0]}: {exc}", file=sys.stderr)
        exit_code = 127
    finally:
        if state.get("slot") is not None:
            duration = time.monotonic() - started
            _board_post(
                holder,
                "build",
                f"command finished: {shlex.join(argv)} "
                f"(exit {exit_code if exit_code is not None else 130}, "
                f"{fmt_duration(duration)})",
            )
            state["slot"].release()
    return normalize_exit(exit_code if exit_code is not None else 130)


def cargo_subcommand(args: list[str]) -> str | None:
    """Return the cargo subcommand, skipping toolchain and global options."""
    index = 0
    while index < len(args):
        arg = args[index]
        if arg.startswith("+"):
            index += 1
            continue
        if arg in FLAG_OPTIONS:
            index += 1
            continue
        if arg in VALUE_OPTIONS:
            index += 2
            continue
        if arg.startswith("-"):
            index += 1
            continue
        return arg
    return None


def is_heavy_cargo(args: list[str]) -> bool:
    """Return True when the command must take a build slot."""
    return cargo_subcommand(args) in HEAVY_SUBCOMMANDS


def find_real_cargo(shim_path: Path | str) -> str | None:
    """Find the next cargo on PATH after the shim directory, then ~/.cargo."""
    shim = Path(shim_path).resolve()
    skip_dir = shim.parent
    for entry in os.environ.get("PATH", "").split(os.pathsep):
        if not entry:
            continue
        candidate = Path(entry) / "cargo"
        try:
            resolved = candidate.resolve()
        except OSError:
            resolved = candidate
        try:
            same_dir = Path(entry).resolve() == skip_dir
        except OSError:
            same_dir = False
        if same_dir or resolved == shim:
            continue
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return str(candidate)
    fallback = Path.home() / ".cargo" / "bin" / "cargo"
    if fallback.is_file() and os.access(fallback, os.X_OK):
        return str(fallback)
    return None


def shim_main(args: list[str], shim_path: Path | str) -> int:
    """Entry point of the cargo shim: pass through or take a slot first."""
    args = [str(arg) for arg in args]
    real = find_real_cargo(shim_path)
    if real is None:
        print("cargo: shim cannot find a real cargo on PATH", file=sys.stderr)
        return 127
    if not is_heavy_cargo(args):
        try:
            os.execv(real, [real, *args])
        except OSError as exc:
            print(f"cargo: cannot execute {real}: {exc}", file=sys.stderr)
            return 127
    holder = holder_record(["cargo", *args])
    started = time.monotonic()
    state = {"child": None, "slot": None, "signum": None}
    _install_signal_handlers(state)
    exit_code: int | None = None
    try:
        slot = acquire_slot(holder, prefix="cargo")
        state["slot"] = slot
        _board_post(holder, "build", f"build started: {_command_text(args)}")
        child = subprocess.Popen([real, *args])
        state["child"] = child
        exit_code = child.wait()
    except _SignalExit as exc:
        _wait_child(state)
        exit_code = 128 + exc.signum
    except KeyboardInterrupt:
        _wait_child(state)
        exit_code = 130
    except OSError as exc:
        if state.get("slot") is None:
            print(f"cargo: shim cannot take a build slot: {exc}", file=sys.stderr)
        else:
            print(f"cargo: cannot execute {real}: {exc}", file=sys.stderr)
        exit_code = 127
    finally:
        if state.get("slot") is not None:
            duration = time.monotonic() - started
            _board_post(
                holder,
                "build",
                f"build finished: {_command_text(args)} "
                f"(exit {exit_code if exit_code is not None else 130}, "
                f"{fmt_duration(duration)})",
            )
            state["slot"].release()
    return normalize_exit(exit_code if exit_code is not None else 130)
