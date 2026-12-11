"""Read-only data collection for the orchestration monitor."""

from __future__ import annotations

import datetime
import json
import os
import shutil
import subprocess
import sys
import threading
import time
from collections import OrderedDict
from pathlib import Path

import streams

ORCH_PARENT = Path(__file__).resolve().parents[1]
if str(ORCH_PARENT) not in sys.path:
    sys.path.insert(0, str(ORCH_PARENT))
try:
    from orchlib import control as orch_control
    from orchlib import coord
except ImportError:  # pragma: no cover - monitor stays usable without orchlib
    orch_control = None
    coord = None

ORCH_REL = Path(".hydro/orch")
OFFICIAL_REL = Path(".hydro/official/results.jsonl")
BASELINE_REL = Path("tests/orch/baseline.json")
RELEVANT_REL = Path("tests/orch/relevant.json")
COMMANDCODE_HOME = Path("~/.commandcode").expanduser()
COMMANDCODE_PROJECTS = Path(
    os.environ.get("HYDRO_ORCH_COMMANDCODE_PROJECTS")
    or COMMANDCODE_HOME / "projects"
).expanduser()
COMMANDCODE_SESSIONS = Path(
    os.environ.get("HYDRO_ORCH_COMMANDCODE_SESSIONS")
    or COMMANDCODE_HOME / "session-messages"
).expanduser()
OMP_SESSIONS = Path(
    os.environ.get("HYDRO_ORCH_OMP_SESSIONS") or "~/.omp/agent/sessions"
).expanduser()

AGENT_NAMES = {"omp", "cmd", "commandcode", "command-code", "opencode", "opencode.exe"}
HARNESS_TITLES = {"command-code": "cmd", "commandcode": "cmd"}
INTERPRETERS = {"node", "bun", "deno", "python", "python3", "python3.14"}
TOOL_NAMES = ("cargo", "rustc", "cpython_triage.py")
STATUS_RANK = {
    "hydro_pass": 0,
    "cpython_fail": 1,
    "expected_fail": 2,
    "timeout": 3,
    "hydro_fail": 4,
}

TAIL_BYTES = 1024 * 1024
TAIL_CHUNK_BYTES = 64 * 1024
TAIL_SCAN_BYTES = 24 * 1024 * 1024
TAIL_LINE_BYTES = 256 * 1024
STREAM_CHUNK_BYTES = 1024 * 1024
STREAM_LINE_BYTES = 4 * 1024 * 1024
LAST_EVENTS = 80
LEDGER_LINES = 20
RECENT_OFFICIAL = 5
SILENCE_SECONDS = 10 * 60
MEM_ALERT_MB = 4000
GIT_TTL_SECONDS = 2.0
CMD_TIMEOUT = 5.0
TRANSCRIPT_MAX_AGE = 24 * 3600
TRANSCRIPT_TAIL_BYTES = 512 * 1024
COORD_BOARD_LINES = 10

_GIT_CACHE: dict[str, tuple[float, dict]] = {}
_GIT_LOCK = threading.Lock()
_STREAM_CACHE: "OrderedDict[str, dict]" = OrderedDict()
_STREAM_CACHE_LIMIT = 8
_STREAM_LOCK = threading.Lock()


def find_repo_root(override: str | None = None) -> Path | None:
    """Find the repository root from an override, environment or git."""
    candidate = override or os.environ.get("HYDRO_ORCH_REPO")
    if candidate:
        path = Path(candidate).expanduser().resolve()
        return path if path.is_dir() else None
    try:
        cwd = Path.cwd()
    except OSError:
        cwd = Path(__file__).resolve().parent
    starts = [Path(__file__).resolve().parent, cwd]
    for start in starts:
        output = run_command(["git", "rev-parse", "--show-toplevel"], start)
        if output and output.strip():
            return Path(output.strip()).resolve()
    return None


def run_command(argv: list[str], cwd: Path | None = None) -> str | None:
    """Run one subprocess with a hard timeout and return stdout or None."""
    try:
        proc = subprocess.run(
            argv,
            cwd=str(cwd) if cwd is not None else None,
            capture_output=True,
            text=True,
            timeout=CMD_TIMEOUT,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    if proc.returncode != 0:
        return None
    return proc.stdout


def fmt_duration(seconds: object) -> str:
    """Format a duration compactly: 12s, 4m07s, 2h05m."""
    number = _number(seconds)
    if number is None:
        return "n/a"
    total = max(0, int(round(number)))
    hours, rest = divmod(total, 3600)
    minutes, secs = divmod(rest, 60)
    if hours:
        return f"{hours}h{minutes:02d}m"
    if minutes:
        return f"{minutes}m{secs:02d}s"
    return f"{secs}s"


def local_timestamp() -> str:
    """Return the current local time as ISO 8601 with an explicit offset."""
    return datetime.datetime.now().astimezone().isoformat(timespec="seconds")


def _number(value: object) -> float | None:
    """Return a float for non-boolean int/float values, else None."""
    if isinstance(value, (int, float)) and not isinstance(value, bool):
        return float(value)
    return None


def _cost_text(value: object) -> str:
    """Format a cost value as dollars or n/a."""
    number = _number(value)
    return f"${number:.4f}" if number is not None else "n/a"


def _coord_holder(holder: object) -> dict | None:
    """Summarize one slot holder or waiter for the monitor state."""
    if coord is None or not isinstance(holder, dict):
        return None
    summary = coord.summarize_holder(holder)
    summary["cwd"] = str(summary.get("cwd") or "")
    return summary


def collect_coordination() -> dict:
    """Read build slots, waiters and the recent board; never raises.

    The monitor is read-only: it never creates the runtime directory, slot
    files or waiter records, and a missing runtime directory is simply
    reported as unavailable.
    """
    data = {
        "available": False,
        "dir": None,
        "slots": [],
        "waiters": [],
        "board": [],
    }
    if coord is None:
        return data
    try:
        runtime = coord.runtime_dir()
        exists = runtime.is_dir()
        states = coord.slot_states(create=False) if exists else []
        waiters = coord.read_waiters() if exists else []
        board = coord.read_board(COORD_BOARD_LINES) if exists else []
    except Exception:
        return data
    data["dir"] = str(runtime)
    data["slots"] = [
        {
            "index": state.get("index"),
            "held": bool(state.get("held")),
            "holder": _coord_holder(state.get("holder")),
        }
        for state in states
    ]
    data["waiters"] = [
        summary
        for summary in (_coord_holder(waiter) for waiter in waiters)
        if summary is not None
    ]
    data["board"] = [
        {
            "ts": str(entry.get("ts") or ""),
            "lane": str(entry.get("lane") or "main"),
            "task": entry.get("task"),
            "kind": str(entry.get("kind") or "note"),
            "text": " ".join(str(entry.get("text") or "").split())[:300],
        }
        for entry in board
        if isinstance(entry, dict)
    ]
    data["available"] = exists and bool(states or waiters or board)
    return data


def read_json(path: Path) -> dict | None:
    """Read a JSON object from a file, returning None on any problem."""
    try:
        text = Path(path).read_text(encoding="utf-8", errors="replace")
        data = json.loads(text)
    except (OSError, ValueError):
        return None
    return data if isinstance(data, dict) else None


def read_jsonl_text(text: str) -> list[dict]:
    """Parse NDJSON text into dicts, skipping malformed or non-object lines."""
    items: list[dict] = []
    for line in text.splitlines():
        stripped = line.strip()
        if not stripped:
            continue
        try:
            value = json.loads(stripped)
        except ValueError:
            continue
        if isinstance(value, dict):
            items.append(value)
    return items


def read_jsonl(path: Path) -> list[dict]:
    """Read an NDJSON file into dicts, tolerating truncation and bad lines."""
    try:
        text = Path(path).read_text(encoding="utf-8", errors="replace")
    except OSError:
        return []
    return read_jsonl_text(text)


def tail_text(
    path: Path,
    limit: int = TAIL_BYTES,
    line_limit: int = TAIL_LINE_BYTES,
    scan_limit: int = TAIL_SCAN_BYTES,
) -> str:
    """Return the last complete lines of a file, up to limit bytes.

    Harness streams contain single events larger than the window (the T010
    omp stream ends with a 2.7 MB ``agent_end``), so a plain byte tail can
    hold no complete line at all.  Scan backwards instead and skip any line
    longer than line_limit; stop after scan_limit bytes so one huge file
    still costs nothing.  The partial first line of the window is dropped.
    """
    target = Path(path)
    size = target.stat().st_size
    chunks: list[bytes] = []
    total = 0
    scanned = 0
    current = bytearray()
    oversized = False
    with target.open("rb") as handle:
        pos = size
        while pos > 0 and total < limit and scanned < scan_limit:
            step = min(TAIL_CHUNK_BYTES, pos)
            pos -= step
            handle.seek(pos)
            data = handle.read(step)
            scanned += step
            index = len(data)
            while index > 0:
                newline = data.rfind(b"\n", 0, index)
                piece = data[:index] if newline < 0 else data[newline + 1 : index]
                if oversized or len(current) + len(piece) > line_limit:
                    oversized = True
                    current = bytearray()
                else:
                    current[:0] = piece
                if newline < 0:
                    break
                line = bytes(current)
                current = bytearray()
                oversized = False
                if line:
                    if total + len(line) + 1 > limit:
                        total = limit
                        break
                    chunks.append(line)
                    total += len(line) + 1
                index = newline
        if (
            pos == 0
            and current
            and not oversized
            and total + len(current) + 1 <= limit
        ):
            chunks.append(bytes(current))
    chunks.reverse()
    return b"\n".join(chunks).decode("utf-8", "replace")


def _mtime(path: Path) -> float:
    """Return a file mtime, or 0 when it cannot be read."""
    try:
        return path.stat().st_mtime
    except OSError:
        return 0.0


def git_snapshot(repo: Path) -> dict:
    """Return a briefly cached summary of the repository git state."""
    key = str(repo)
    now = time.monotonic()
    with _GIT_LOCK:
        cached = _GIT_CACHE.get(key)
        if cached is not None and now - cached[0] < GIT_TTL_SECONDS:
            return cached[1]
    data = _collect_git(repo)
    with _GIT_LOCK:
        _GIT_CACHE[key] = (now, data)
    return data


def _collect_git(repo: Path) -> dict:
    """Collect branch, head, commits, status, diffstat and orch branches."""
    data = {
        "ok": False,
        "branch": None,
        "head": None,
        "subject": None,
        "commits": [],
        "modified": None,
        "untracked": None,
        "diffstat": None,
        "orch_branches": [],
    }
    branch = run_command(["git", "rev-parse", "--abbrev-ref", "HEAD"], repo)
    if branch is None:
        return data
    data["ok"] = True
    data["branch"] = branch.strip()
    head = run_command(["git", "log", "-1", "--format=%h %s", "HEAD"], repo)
    if head and head.strip():
        parts = head.strip().split(" ", 1)
        data["head"] = parts[0]
        data["subject"] = parts[1] if len(parts) > 1 else ""
    log = run_command(["git", "log", "-8", "--format=%h %s", "HEAD"], repo)
    data["commits"] = [line for line in (log or "").splitlines() if line.strip()]
    status = run_command(
        ["git", "--no-optional-locks", "status", "--porcelain"], repo
    )
    if status is not None:
        lines = [line for line in status.splitlines() if line.strip()]
        untracked = sum(1 for line in lines if line.startswith("??"))
        data["untracked"] = untracked
        data["modified"] = len(lines) - untracked
    diff = run_command(
        ["git", "--no-optional-locks", "diff", "--stat"], repo
    )
    if diff is not None:
        lines = [line for line in diff.splitlines() if line.strip()]
        data["diffstat"] = lines[-1].strip() if lines else "no changes"
    refs = run_command(
        [
            "git",
            "for-each-ref",
            "refs/heads/orch",
            "--format=%(refname:short)%09%(subject)",
        ],
        repo,
    )
    for line in (refs or "").splitlines():
        name, _, subject = line.partition("\t")
        if name.strip():
            data["orch_branches"].append(
                {"name": name.strip(), "subject": subject.strip()}
            )
    return data


_WORKTREE_CACHE: dict[str, tuple[float, list[str]]] = {}


def git_worktrees(repo: Path | None) -> list[Path]:
    """Return the repository root and every linked git worktree root."""
    if repo is None:
        return []
    key = str(repo)
    now = time.monotonic()
    with _GIT_LOCK:
        cached = _WORKTREE_CACHE.get(key)
        if cached is not None and now - cached[0] < GIT_TTL_SECONDS:
            return [Path(item) for item in cached[1]]
    roots = [Path(repo)]
    output = run_command(["git", "worktree", "list", "--porcelain"], repo)
    for line in (output or "").splitlines():
        if line.startswith("worktree "):
            candidate = line[len("worktree ") :].strip()
            if candidate:
                roots.append(Path(candidate))
    unique: list[Path] = []
    seen: set[str] = set()
    for root in roots:
        try:
            resolved = root.resolve()
        except OSError:
            continue
        if str(resolved) not in seen:
            seen.add(str(resolved))
            unique.append(resolved)
    with _GIT_LOCK:
        _WORKTREE_CACHE[key] = (now, [str(item) for item in unique])
    return unique


def _within(path: str | Path, root: Path) -> bool:
    """Return True when path resolves inside root."""
    try:
        Path(path).resolve().relative_to(root)
        return True
    except (OSError, ValueError):
        return False


def process_relevant(argv: list[str], cwd: str | None, roots: list[Path]) -> bool:
    """Return True when a process belongs to this repository or its worktrees."""
    for arg in argv:
        lowered = arg.lower()
        if "daemon" in lowered or "worker" in lowered:
            return False
    if not roots:
        return True
    if cwd and any(_within(cwd, root) for root in roots):
        return True
    texts = [str(root) for root in roots]
    return any(text in arg for arg in argv for text in texts)


def _read_proc_cwd(pid: str) -> str | None:
    """Read one process working directory from /proc, or None."""
    try:
        return os.readlink(f"/proc/{pid}/cwd")
    except OSError:
        return None


def _cwd_display(cwd: str | None, repo: Path | None) -> str:
    """Render a working directory relative to the repository root."""
    if not cwd:
        return "n/a"
    if repo is None:
        return cwd
    try:
        relative = Path(cwd).resolve().relative_to(Path(repo).resolve())
    except (OSError, ValueError):
        return cwd
    return str(relative) or "."


def _read_proc_argv(pid: str) -> list[str]:
    """Read one process command line from /proc."""
    try:
        raw = Path(f"/proc/{pid}/cmdline").read_bytes()
    except OSError:
        return []
    if not raw:
        return []
    return [part.decode("utf-8", "replace") for part in raw.split(b"\0") if part]


def _read_proc_elapsed(pid: str, uptime: float) -> float | None:
    """Compute one process's elapsed seconds from /proc/<pid>/stat."""
    try:
        stat = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8", errors="replace")
        ticks = os.sysconf("SC_CLK_TCK")
    except (OSError, ValueError):
        return None
    closing = stat.rfind(")")
    if closing < 0:
        return None
    fields = stat[closing + 2 :].split()
    try:
        start_ticks = int(fields[19])
    except (IndexError, ValueError):
        return None
    return max(0.0, uptime - start_ticks / ticks)


def parse_etime(text: str) -> float | None:
    """Parse a ps etime value such as 1-02:03:04 into seconds."""
    text = text.strip()
    days = 0
    if "-" in text:
        day_part, text = text.split("-", 1)
        try:
            days = int(day_part)
        except ValueError:
            days = 0
    try:
        numbers = [int(piece) for piece in text.split(":")]
    except ValueError:
        return None
    if len(numbers) == 3:
        hours, minutes, seconds = numbers
    elif len(numbers) == 2:
        hours = 0
        minutes, seconds = numbers
    elif len(numbers) == 1:
        hours = minutes = 0
        seconds = numbers[0]
    else:
        return None
    return days * 86400 + hours * 3600 + minutes * 60 + seconds


def _print_prompt(argv: list[str]) -> str | None:
    """Return the prompt passed with -p/--print, or None for interactive runs."""
    candidate = None
    for index, arg in enumerate(argv):
        if arg in ("-p", "--print"):
            if index + 1 < len(argv):
                following = argv[index + 1]
                if following and not following.startswith("-"):
                    candidate = following
            break
        if arg.startswith("--print="):
            candidate = arg[len("--print=") :]
            break
    if candidate is None:
        return None
    text = " ".join(candidate.split())
    return text[:100] or None


def _arg_value(argv: list[str], name: str) -> str | None:
    """Return the value of one long option in a command line."""
    for index, arg in enumerate(argv):
        if arg == name and index + 1 < len(argv):
            return argv[index + 1]
        if arg.startswith(name + "="):
            return arg[len(name) + 1 :]
    return None


def _is_rpc(argv: list[str]) -> bool:
    """Return True for an omp RPC host; its prompt travels over stdin."""
    return _arg_value(argv, "--mode") in ("rpc", "rpc-ui")


def _extract_prompt(argv: list[str]) -> str | None:
    """Extract a short prompt from a harness command line, best effort."""
    if _is_rpc(argv):
        return None
    candidate = _print_prompt(argv)
    if candidate is None and len(argv) > 1 and not argv[-1].startswith("-"):
        candidate = argv[-1]
    if candidate is None:
        return None
    text = " ".join(candidate.split())
    return text[:100] or None


def _is_interactive(argv: list[str]) -> bool:
    """Return True for a harness process without any -p/--print argument."""
    if _is_rpc(argv):
        return False
    return _harness_name(argv) is not None and not any(
        arg in ("-p", "--print") or arg.startswith("--print=") for arg in argv[1:]
    )


def _normalize_project(name: str) -> str:
    """Reduce a repository path or transcript directory to lowercase letters."""
    return "".join(char for char in name.lower() if char.isalnum())


def project_directory(base: Path, repo: Path | None) -> Path | None:
    """Find the transcript directory for a repository under a projects base.

    Harnesses slug repositories differently (``~/.commandcode`` splits
    camelCase, ``~/.omp`` keeps case), so match on the normalized name.
    """
    if repo is None:
        return None
    root = Path(base)
    if not root.is_dir():
        return None
    target = _normalize_project(str(Path(repo).resolve()))
    best: tuple[int, Path] | None = None
    try:
        entries = [entry for entry in root.iterdir() if entry.is_dir()]
    except OSError:
        return None
    for entry in entries:
        candidate = _normalize_project(entry.name)
        if not candidate or len(candidate) < 8:
            continue
        if target.endswith(candidate) or candidate.endswith(target):
            longer = max(len(candidate), len(target))
            if best is None or longer > best[0]:
                best = (longer, entry)
    return best[1] if best is not None else None


def _session_for_pid(pid: int | None) -> str | None:
    """Return the Command Code session id owned by a live pid, if known."""
    if pid is None:
        return None
    for record in _session_records():
        if record.get("pid") == pid and isinstance(record.get("sessionId"), str):
            return record["sessionId"]
    return None


def _recent_files(directory: Path, suffixes: tuple[str, ...]) -> list[Path]:
    """Return recently modified files with one of a directory's suffixes."""
    try:
        entries = [entry for entry in directory.iterdir() if entry.is_file()]
    except OSError:
        return []
    cutoff = time.time() - TRANSCRIPT_MAX_AGE
    found = []
    for entry in entries:
        if not entry.name.endswith(suffixes):
            continue
        try:
            stamp = entry.stat().st_mtime
        except OSError:
            continue
        if stamp >= cutoff:
            found.append((stamp, entry))
    found.sort(key=lambda pair: pair[0], reverse=True)
    return [entry for _, entry in found]


def _session_records() -> list[dict]:
    """Return every live session-message record."""
    try:
        entries = [entry for entry in COMMANDCODE_SESSIONS.iterdir() if entry.is_file()]
    except OSError:
        return []
    return [record for entry in entries if (record := read_json(entry)) is not None]


def _session_record(session_id: str | None) -> dict | None:
    """Return the live session-message record for one session id."""
    if not session_id:
        return None
    record = read_json(COMMANDCODE_SESSIONS / f"{session_id}.json")
    if isinstance(record, dict):
        return record
    for candidate in _session_records():
        if candidate.get("sessionId") == session_id:
            return candidate
    return None


def _interactive_session_ids(directory: Path) -> list[str]:
    """Return interactive (TUI) session ids, most recently modified first."""
    found: list[tuple[float, str]] = []
    try:
        entries = [entry for entry in directory.glob("*.meta.json") if entry.is_file()]
    except OSError:
        return []
    cutoff = time.time() - TRANSCRIPT_MAX_AGE
    for entry in entries:
        meta = read_json(entry)
        if not isinstance(meta, dict) or meta.get("entrypoint") == "print":
            continue
        stamp = _mtime(entry)
        if stamp and stamp >= cutoff:
            found.append((stamp, entry.name[: -len(".meta.json")]))
    found.sort(key=lambda pair: pair[0], reverse=True)
    return [session for _, session in found]


def _commandcode_transcript(repo: Path | None, pid: int | None = None) -> dict | None:
    """Summarize the newest recent Command Code session for this repository.

    Prefers the session whose live session-message record names the scanned
    pid, then the most recently modified interactive (TUI) session.
    """
    directory = project_directory(COMMANDCODE_PROJECTS, repo)
    if directory is None:
        return None
    candidates: list[str] = []
    hint = _session_for_pid(pid)
    if hint:
        candidates.append(hint)
    candidates.extend(_interactive_session_ids(directory))
    for session_id in candidates:
        record = _session_record(session_id)
        name = str((record or {}).get("name") or f"session {session_id[:8]}")
        transcript = directory / f"{session_id}.jsonl"
        checkpoint = directory / f"{session_id}.checkpoints.jsonl"
        prompt = _last_user_prompt(transcript) if transcript.is_file() else ""
        if not prompt:
            prompt = _checkpoint_prompt(checkpoint)
        stamp = (
            _mtime(transcript)
            or _mtime(checkpoint)
            or _mtime(COMMANDCODE_SESSIONS / f"{session_id}.json")
            or _mtime(directory / f"{session_id}.meta.json")
        )
        return _transcript_result(name, prompt, stamp)
    checkpoints = _recent_files(directory, (".checkpoints.jsonl",))
    if checkpoints:
        checkpoint = checkpoints[0]
        session_id = checkpoint.name.split(".checkpoints.jsonl")[0]
        prompt = _checkpoint_prompt(checkpoint)
        return _transcript_result(f"session {session_id[:8]}", prompt, _mtime(checkpoint))
    return None


def _checkpoint_prompt(path: Path) -> str:
    """Return the first recorded prompt of a Command Code checkpoint file."""
    for entry in read_jsonl(path)[:3]:
        prompt = entry.get("prompt")
        if isinstance(prompt, str) and prompt.strip():
            return " ".join(prompt.split())
    return ""


def _transcript_result(name: str, prompt: str, mtime: float) -> dict:
    """Build an interactive-transcript summary record."""
    age = max(0.0, time.time() - mtime) if mtime else None
    return {
        "session": name or None,
        "prompt": " ".join(prompt.split())[:120] or None,
        "updated_seconds": round(age, 1) if age is not None else None,
        "updated_text": fmt_duration(age) if age is not None else "n/a",
    }


def _last_user_prompt(path: Path) -> str:
    """Return the last user message text of a harness transcript file."""
    try:
        text = tail_text(path, TRANSCRIPT_TAIL_BYTES)
    except OSError:
        return ""
    for entry in read_jsonl_text(text):
        message = entry.get("message")
        if not isinstance(message, dict) or message.get("role") != "user":
            continue
        piece = " ".join(streams.flatten_text(message.get("content")).split())
        if piece:
            return piece[:400]
    return ""


def _omp_transcript(repo: Path | None, pid: int | None = None) -> dict | None:
    """Summarize the newest recent omp session transcript for this repository."""
    directory = project_directory(OMP_SESSIONS, repo)
    if directory is None:
        return None
    files = _recent_files(directory, (".jsonl",))
    if not files:
        return None
    path = files[0]
    title = ""
    try:
        head = head_text(path, 4096)
        for entry in read_jsonl_text(head):
            if entry.get("type") != "title":
                continue
            title = " ".join(str(entry.get("title") or "").split())[:80]
            break
    except OSError:
        return _transcript_result("", "", _mtime(path))
    return _transcript_result(title, _last_user_prompt(path), _mtime(path))


def interactive_session(
    harness: str, repo: Path | None, pid: int | None = None
) -> dict | None:
    """Return best-effort transcript info for an interactive harness session."""
    try:
        if harness == "cmd":
            return _commandcode_transcript(repo, pid)
        if harness == "omp":
            return _omp_transcript(repo, pid)
    except (OSError, ValueError):
        return None
    return None


def _harness_name(argv: list[str]) -> str | None:
    """Return the harness name for a process command line, if it is one."""
    if not argv:
        return None
    base = Path(argv[0]).name
    if base in AGENT_NAMES:
        return HARNESS_TITLES.get(base, base)
    if base in INTERPRETERS and len(argv) > 1:
        for arg in argv[1:]:
            if arg.startswith("-"):
                continue
            for segment in Path(arg).parts:
                if segment in AGENT_NAMES:
                    return HARNESS_TITLES.get(segment, segment)
            break
    return None


def _record_process(
    argv: list[str],
    pid: int,
    elapsed: float | None,
    processes: list[dict],
    tools: dict,
    roots: list[Path],
    repo: Path | None,
    cwd: str | None,
) -> None:
    """Classify one process into the agents or compiler-tools bucket."""
    harness = _harness_name(argv)
    base = Path(argv[0]).name if argv else ""
    if harness is not None:
        if not process_relevant(argv, cwd, roots):
            return
        interactive = _is_interactive(argv)
        record = {
            "pid": pid,
            "harness": f"{harness} (interactive)" if interactive else harness,
            "harness_name": harness,
            "interactive": interactive,
            "elapsed_seconds": elapsed,
            "elapsed": fmt_duration(elapsed),
            "prompt": None if interactive else _extract_prompt(argv),
            "cwd": _cwd_display(cwd, repo),
            "session": None,
            "transcript_prompt": None,
            "transcript_age": None,
        }
        if interactive:
            transcript = interactive_session(harness, repo, pid)
            if transcript is not None:
                record["session"] = transcript.get("session")
                record["transcript_prompt"] = transcript.get("prompt")
                record["transcript_age"] = transcript.get("updated_text")
        processes.append(record)
        return
    tool = base if base in tools else None
    if tool is None:
        for arg in argv[1:]:
            piece = Path(arg).name
            if piece in tools:
                tool = piece
                break
    if tool is None:
        return
    info = tools[tool]
    info["count"] += 1
    longest = info["longest"]
    if elapsed is not None and (longest is None or elapsed > longest):
        info["longest"] = elapsed


def scan_agents(repo: Path | None = None) -> dict:
    """Scan /proc (or ps) for repository agent processes and compiler counts."""
    processes: list[dict] = []
    tools = {name: {"count": 0, "longest": None} for name in TOOL_NAMES}
    roots = git_worktrees(repo)
    available = Path("/proc/self/cmdline").is_file()
    if available:
        try:
            entries = os.listdir("/proc")
        except OSError:
            entries = []
        try:
            uptime = float(Path("/proc/uptime").read_text(encoding="utf-8").split()[0])
        except (OSError, ValueError, IndexError):
            uptime = None
        for entry in entries:
            if not entry.isdigit():
                continue
            argv = _read_proc_argv(entry)
            if not argv:
                continue
            elapsed = _read_proc_elapsed(entry, uptime) if uptime is not None else None
            _record_process(
                argv,
                int(entry),
                elapsed,
                processes,
                tools,
                roots,
                repo,
                _read_proc_cwd(entry),
            )
    else:
        output = run_command(["ps", "-eo", "pid,etime,args"])
        for line in (output or "").splitlines()[1:]:
            parts = line.split(None, 2)
            if len(parts) < 3 or not parts[0].isdigit():
                continue
            argv = parts[2].split()
            if not argv:
                continue
            _record_process(
                argv,
                int(parts[0]),
                parse_etime(parts[1]),
                processes,
                tools,
                roots,
                repo,
                None,
            )
    for info in tools.values():
        info["longest_text"] = fmt_duration(info["longest"])
    processes.sort(key=lambda item: item.get("elapsed_seconds") or 0.0, reverse=True)
    return {"available": available, "processes": processes, "tools": tools}


def summarize_result(dir_name: str, result: dict) -> dict:
    """Build one compact task record from a result.json payload."""
    stages = []
    for stage in result.get("stages") or []:
        if isinstance(stage, dict):
            stages.append(
                {
                    "stage": str(stage.get("stage", "?")),
                    "status": str(stage.get("status", "?")),
                    "duration_text": fmt_duration(stage.get("duration_seconds")),
                }
            )
    error = result.get("error")
    return {
        "id": str(result.get("task") or dir_name),
        "title": str(result.get("title") or ""),
        "status": str(result.get("status") or "error"),
        "rounds": result.get("rounds"),
        "duration": fmt_duration(result.get("duration_seconds")),
        "cost_usd": _number(result.get("cost_usd")),
        "cost_text": _cost_text(result.get("cost_usd")),
        "stages": stages,
        "error": " ".join(str(error).split())[:200] if error else None,
        "created_at": result.get("created_at"),
    }


def summarize_ledger(entry: dict) -> dict:
    """Build one compact ledger record for rendering."""
    failed = entry.get("gate_failed")
    if isinstance(failed, list):
        failed_list = [str(stage) for stage in failed if isinstance(stage, str)]
    else:
        failed_list = []
    return {
        "ts": str(entry.get("ts") or "")[:19],
        "task": str(entry.get("task") or "?"),
        "title": str(entry.get("title") or ""),
        "status": str(entry.get("status") or "?"),
        "rounds": entry.get("rounds"),
        "duration": fmt_duration(entry.get("duration_seconds")),
        "cost_text": _cost_text(entry.get("cost_usd")),
        "gate_failed": failed_list,
    }


def _output_files(directory: Path) -> list[Path]:
    """Return a task directory's harness output files, oldest first."""
    try:
        files = [path for path in directory.glob("*.out.jsonl") if path.is_file()]
    except OSError:
        return []
    return sorted(files, key=_mtime)


def stream_harness(name: str) -> str:
    """Return the harness encoded in an output file name (omp, cmd, ...)."""
    head = str(name).split(".out.jsonl")[0].split(".")[0]
    if head in HARNESS_TITLES:
        return HARNESS_TITLES[head]
    return head or "n/a"


def collect_steering(directory: Path, limit: int = 10) -> list[dict]:
    """Read the read-only steering log of one task (newest last)."""
    if orch_control is None:
        return []
    entries = []
    for record in orch_control.read_log(directory, limit):
        entries.append(
            {
                "ts": str(record.get("ts") or ""),
                "kind": str(record.get("kind") or "?"),
                "text": " ".join(str(record.get("text") or "").split())[:300],
                "reply": str(record.get("reply") or ""),
            }
        )
    return entries


def control_available(directory: Path) -> bool:
    """Return True when the task currently has a live steering socket."""
    if orch_control is None:
        return False
    return orch_control.has_control(directory)


def collect_tasks(repo: Path) -> dict:
    """Collect dispatcher results, running tasks and recent ledger lines."""
    base = Path(repo) / ORCH_REL
    data = {"available": base.is_dir(), "results": [], "running": [], "ledger": []}
    if not base.is_dir():
        return data
    try:
        directories = sorted(entry for entry in base.iterdir() if entry.is_dir())
    except OSError:
        directories = []
    for directory in directories:
        steering = collect_steering(directory)
        has_control = control_available(directory)
        result = read_json(directory / "result.json")
        if result is not None:
            if str(result.get("status") or "") == "running":
                outputs = _output_files(directory)
                entry = summarize_result(directory.name, result)
                entry["stream"] = str(outputs[-1]) if outputs else None
                entry["harness"] = str(result.get("harness") or "?")
                entry["steering"] = steering
                entry["has_control"] = has_control
                data["running"].append(entry)
            else:
                entry = summarize_result(directory.name, result)
                entry["harness"] = str(result.get("harness") or "?")
                entry["steering"] = steering
                entry["has_control"] = has_control
                data["results"].append(entry)
            continue
        outputs = _output_files(directory)
        if outputs:
            stream = outputs[-1]
            data["running"].append(
                {
                    "id": directory.name,
                    "status": "running",
                    "stream": str(stream),
                    "harness": stream_harness(stream.name),
                    "steering": steering,
                    "has_control": has_control,
                }
            )
    ledger = [summarize_ledger(entry) for entry in read_jsonl(base / "ledger.jsonl")]
    data["ledger"] = ledger[-LEDGER_LINES:]
    return data


def normalize_event(event: dict) -> dict:
    """Unwrap the cmd event envelope when one is present."""
    if event.get("type") == "event" and isinstance(event.get("event"), dict):
        return event["event"]
    return event


def summarize_event(event: dict) -> str:
    """Render one raw event as a short single line (fallback summarizer)."""
    etype = str(event.get("type") or "?")
    tool = event.get("toolName") or event.get("tool") or event.get("name")
    parts = [etype]
    if isinstance(tool, str) and tool:
        parts.append(tool)
    text = streams.args_preview(str(tool or ""), event.get("args") or event.get("input"))
    if not text:
        for key in ("text", "delta", "error", "content", "message", "finalText"):
            text = streams.one_line(streams.flatten_text(event.get(key)), 120)
            if text:
                break
    if text:
        parts.append(text)
    return " ".join(parts)


def head_text(path: Path, limit: int = 8192) -> str:
    """Return the first limit bytes of a file, best effort."""
    try:
        with Path(path).open("rb") as handle:
            return handle.read(limit).decode("utf-8", "replace")
    except OSError:
        return ""


def _first_timestamp(path: Path, events: list[dict]) -> float | None:
    """Return the stream start time from a session event or the file head."""
    for event in events:
        if event.get("type") == "session":
            stamp = streams.iso_epoch(event.get("timestamp"))
            if stamp is not None:
                return stamp
    for event in read_jsonl_text(head_text(path)):
        stamp = streams.iso_epoch(event.get("timestamp"))
        if stamp is not None:
            return stamp
    prompt = Path(path).parent / "prompt.txt"
    start = _mtime(prompt)
    return start or None


def _stream_start(path: Path, sample: list[dict]) -> float | None:
    """Return the stream start time from the first event or the file head."""
    return _first_timestamp(Path(path), sample)


def _round_from_name(name: str) -> int | None:
    """Return the fix round encoded in a harness output file name."""
    return streams.fix_round(name)


def _feed_line(aggregator: "streams.StreamAggregator", line: bytes) -> None:
    """Feed one complete NDJSON line into the aggregator, tolerating junk."""
    if len(line) > STREAM_LINE_BYTES:
        return
    stripped = line.strip()
    if not stripped:
        return
    try:
        event = json.loads(stripped)
    except ValueError:
        return
    if isinstance(event, dict):
        aggregator.feed(normalize_event(event))


def _feed_new_events(target: Path, state: dict) -> None:
    """Feed every complete line appended since the cached offset.

    Harness streams grow to tens of megabytes while the monitor polls them,
    so the aggregation state persists per file: each refresh parses only the
    new bytes, in chunks, so a huge tool result is never held twice.  A
    shrunk or replaced file restarts from the beginning, and a trailing
    partial line is left for the next refresh.
    """
    offset = int(state.get("offset") or 0)
    identity = state.get("identity")
    aggregator = state["aggregator"]
    with target.open("rb") as handle:
        stat = os.fstat(handle.fileno())
        current = (stat.st_dev, stat.st_ino)
        size = stat.st_size
        if (identity is not None and identity != current) or size < offset:
            aggregator = streams.StreamAggregator()
            state["aggregator"] = aggregator
            offset = 0
        state["identity"] = current
        handle.seek(offset)
        remaining = size - offset
        carry = b""
        dropping = False
        consumed = 0
        while remaining > 0:
            chunk = handle.read(min(STREAM_CHUNK_BYTES, remaining))
            if not chunk:
                break
            remaining -= len(chunk)
            data = carry + chunk
            carry = b""
            lines = data.split(b"\n")
            carry = lines.pop()
            for line in lines:
                consumed += len(line) + 1
                if dropping:
                    dropping = False
                    continue
                _feed_line(aggregator, line)
            if len(carry) > STREAM_LINE_BYTES:
                consumed += len(carry)
                carry = b""
                dropping = True
    state["offset"] = offset + consumed


def aggregate_stream(target: Path) -> dict:
    """Aggregate a whole stream file, keeping incremental state across polls."""
    key = str(target.resolve())
    with _STREAM_LOCK:
        state = _STREAM_CACHE.get(key)
        if state is None:
            state = {"offset": 0, "aggregator": streams.StreamAggregator()}
            _STREAM_CACHE[key] = state
        _STREAM_CACHE.move_to_end(key)
        while len(_STREAM_CACHE) > _STREAM_CACHE_LIMIT:
            _STREAM_CACHE.popitem(last=False)
        _feed_new_events(target, state)
        return state["aggregator"].result()


def analyze_stream(name: str, path: Path) -> dict:
    """Aggregate one whole harness output file into readable lines."""
    info = {
        "name": name,
        "task": name,
        "path": str(path),
        "harness": "n/a",
        "round": None,
        "round_text": "n/a",
        "turns": 0,
        "tools": 0,
        "tool_calls": 0,
        "tools_by_name": [],
        "subagents_started": 0,
        "subagents_finished": 0,
        "files_edited": 0,
        "event_count": 0,
        "events": [],
        "assistant_blocks": [],
        "last_line": None,
        "elapsed_seconds": None,
        "elapsed": "n/a",
        "silent_seconds": None,
        "silent_text": "n/a",
        "stale": False,
        "final": False,
        "error": None,
    }
    target = Path(path)
    try:
        stat = target.stat()
    except OSError as exc:
        info["error"] = str(exc)
        return info
    age = max(0.0, time.time() - stat.st_mtime)
    try:
        aggregate = aggregate_stream(target)
    except OSError as exc:
        info["error"] = str(exc)
        return info
    info["silent_seconds"] = round(age, 1)
    info["silent_text"] = fmt_duration(age)
    info["stale"] = age > SILENCE_SECONDS and not aggregate["final"]
    info["harness"] = streams.detect_harness(target, aggregate["sample"])
    round_no = _round_from_name(target.name)
    info["round"] = round_no
    info["round_text"] = f"round {round_no + 1}" if round_no is not None else "n/a"
    info["turns"] = aggregate["turns"]
    info["tools"] = aggregate["tool_calls"]
    info["tool_calls"] = aggregate["tool_calls"]
    info["tools_by_name"] = aggregate["tools_by_name"]
    info["subagents_started"] = aggregate["subagents_started"]
    info["subagents_finished"] = aggregate["subagents_finished"]
    info["files_edited"] = aggregate["files_edited"]
    info["event_count"] = aggregate["event_count"]
    info["events"] = aggregate["events"][-LAST_EVENTS:]
    info["assistant_blocks"] = aggregate["assistant_blocks"]
    info["last_line"] = aggregate["last_line"]
    info["final"] = aggregate["final"]
    start = _stream_start(target, aggregate["sample"])
    duration = aggregate.get("duration_ms")
    if isinstance(duration, (int, float)) and not isinstance(duration, bool):
        elapsed = max(0.0, float(duration) / 1000.0)
    elif start is not None:
        elapsed = max(0.0, time.time() - start)
    else:
        elapsed = None
    if elapsed is not None:
        info["elapsed_seconds"] = round(elapsed, 1)
        info["elapsed"] = fmt_duration(elapsed)
    return info


def collect_streams(repo: Path | None, running: list[dict], extra: list[Path]) -> list[dict]:
    """Analyze running task outputs and extra --stream files."""
    streams_info: list[dict] = []
    seen: set[str] = set()
    for task in running:
        raw = task.get("stream")
        if not raw:
            continue
        path = Path(raw)
        key = str(path.resolve())
        if key in seen:
            continue
        seen.add(key)
        task_id = str(task.get("id") or path.name)
        entry = analyze_stream(task_id, path)
        entry["task"] = task_id
        streams_info.append(entry)
    base = Path(repo) if repo is not None else Path.cwd()
    for raw in extra:
        path = Path(raw).expanduser()
        if not path.is_absolute():
            path = base / path
        key = str(path.resolve())
        if key in seen:
            continue
        seen.add(key)
        label = path.name.split(".out.jsonl")[0] or path.name
        entry = analyze_stream(label, path)
        entry["task"] = label
        streams_info.append(entry)
    return streams_info


def build_now(running: list[dict], stream_records: list[dict]) -> list[dict]:
    """Build the top-of-page "what is happening now" summary lines."""
    by_task = {entry.get("task"): entry for entry in stream_records}
    now: list[dict] = []
    for task in running:
        task_id = str(task.get("id") or "?")
        stream = by_task.get(task_id)
        entry = {
            "task": task_id,
            "harness": "n/a",
            "round_text": "n/a",
            "elapsed": "n/a",
            "line": "no harness output yet",
        }
        if stream is not None:
            entry["harness"] = stream.get("harness") or "n/a"
            entry["round_text"] = stream.get("round_text") or "n/a"
            entry["elapsed"] = stream.get("elapsed") or "n/a"
            entry["line"] = stream.get("last_line") or "no aggregated events yet"
        now.append(entry)
    return now


def _baseline_entries(repo: Path) -> dict[str, dict] | None:
    """Return the baseline status map, or None when the file is missing."""
    baseline = read_json(Path(repo) / BASELINE_REL)
    if baseline is None:
        return None
    entries: dict[str, dict] = {}
    for name, entry in baseline.items():
        if isinstance(name, str) and isinstance(entry, dict):
            entries[name] = entry
    return entries


def _baseline_relation(status: object, baseline_status: object) -> str | None:
    """Compare one status with its baseline status."""
    if status not in STATUS_RANK or baseline_status not in STATUS_RANK:
        return None
    if STATUS_RANK[status] < STATUS_RANK[baseline_status]:
        return "better"
    if STATUS_RANK[status] > STATUS_RANK[baseline_status]:
        return "worse"
    return "same"


def _count(value: object) -> int | None:
    """Return an integer count for test run/failed fields, else None."""
    if isinstance(value, int) and not isinstance(value, bool):
        return value
    return None


def _collect_baseline(tests: list[dict]) -> dict:
    """Aggregate latest-per-name baseline relations from the test list."""
    latest: dict[str, str | None] = {}
    for test in tests:
        latest[test["name"]] = test.get("vs_baseline")
    relations = latest.values()
    return {
        "present": True,
        "better": sum(1 for relation in relations if relation == "better"),
        "worse": sum(1 for relation in relations if relation == "worse"),
        "same": sum(1 for relation in relations if relation == "same"),
    }


def collect_relevance(repo: Path) -> dict:
    """Read tests/orch/relevant.json: which tests still say something.

    ``expected_fail`` and ``cpython_fail`` records are excluded because the
    oracle fails them in this environment; they are dimmed in the test table
    and never counted in the relevance totals.
    """
    path = Path(repo) / RELEVANT_REL
    data: dict = {
        "present": False,
        "path": str(path),
        "relevant": [],
        "excluded": {},
    }
    manifest = read_json(path)
    if manifest is None:
        return data
    names = manifest.get("relevant")
    if not isinstance(names, list):
        return data
    data["present"] = True
    data["relevant"] = sorted(name for name in names if isinstance(name, str))
    excluded = manifest.get("excluded")
    if isinstance(excluded, dict):
        data["excluded"] = {
            str(name): entry
            for name, entry in excluded.items()
            if isinstance(entry, dict)
        }
    data["python_target"] = manifest.get("python_target")
    return data


def collect_official(repo: Path) -> dict:
    """Collect every official triage record and the baseline comparison."""
    path = Path(repo) / OFFICIAL_REL
    relevance = collect_relevance(repo)
    relevant = set(relevance["relevant"])
    excluded = relevance["excluded"]
    data = {
        "available": False,
        "path": str(path),
        "records": 0,
        "statuses": {},
        "recent": [],
        "tests": [],
        "baseline": {"present": False},
        "relevance": {
            "present": relevance["present"],
            "path": relevance["path"],
            "relevant_total": len(relevant),
            "passes": 0,
            "excluded_count": len(excluded),
        },
    }
    try:
        text = path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return data
    data["available"] = True
    records = read_jsonl_text(text)
    data["records"] = len(records)
    statuses: dict[str, int] = {}
    tests: list[dict] = []
    latest: dict[str, dict] = {}
    baseline = _baseline_entries(repo)
    for record in records:
        status = str(record.get("status") or "unknown")
        name = str(record.get("name") or "?")
        is_excluded = name in excluded
        if not is_excluded:
            statuses[status] = statuses.get(status, 0) + 1
        error = record.get("error")
        relation = None
        if baseline is not None:
            entry = baseline.get(name)
            if entry is not None:
                relation = _baseline_relation(status, entry.get("status"))
        test = {
            "name": name,
            "status": status,
            "error": " ".join(str(error).split()) if error else "",
            "ran": _count(record.get("ran")),
            "failed": _count(record.get("failed")),
            "vs_baseline": relation,
            "excluded": is_excluded,
        }
        tests.append(test)
        latest[name] = test
    data["statuses"] = dict(sorted(statuses.items()))
    recent = []
    for record in records[-RECENT_OFFICIAL:]:
        error = record.get("error")
        recent.append(
            {
                "name": str(record.get("name") or "?"),
                "status": str(record.get("status") or "unknown"),
                "error": " ".join(str(error).split())[:100] if error else "",
            }
        )
    data["recent"] = recent
    data["tests"] = tests
    data["baseline"] = (
        _collect_baseline(tests) if baseline is not None else {"present": False}
    )
    if relevance["present"]:
        data["relevance"]["passes"] = _relevant_passes(relevant, latest, baseline)
    return data


def _relevant_passes(
    relevant: set[str],
    latest: dict[str, dict],
    baseline: dict[str, dict] | None,
) -> int:
    """Count relevant tests whose latest status is hydro_pass.

    A test only present in the baseline (not yet re-run) is judged by its
    baseline status; excluded tests are never in ``relevant`` at all.
    """
    passes = 0
    for name in relevant:
        status = latest.get(name, {}).get("status")
        if status is None and baseline is not None:
            status = baseline.get(name, {}).get("status")
        if status == "hydro_pass":
            passes += 1
    return passes


def collect_system(repo: Path) -> dict:
    """Collect load average, available memory and free disk space."""
    data = {
        "load": None,
        "load_text": "n/a",
        "mem_available_mb": None,
        "mem_text": "n/a",
        "disk_free_gb": None,
        "disk_text": "n/a",
    }
    try:
        data["load"] = list(os.getloadavg())
        data["load_text"] = " ".join(f"{value:.2f}" for value in data["load"])
    except (OSError, AttributeError):
        pass
    try:
        for line in Path("/proc/meminfo").read_text(encoding="utf-8").splitlines():
            if line.startswith("MemAvailable:"):
                kb = float(line.split()[1])
                data["mem_available_mb"] = round(kb / 1024.0, 1)
                data["mem_text"] = f"{data['mem_available_mb']:.0f} MB"
                break
    except (OSError, ValueError, IndexError):
        pass
    try:
        free = shutil.disk_usage(repo).free
        data["disk_free_gb"] = round(free / (1024.0**3), 1)
        data["disk_text"] = f"{data['disk_free_gb']:.1f} GB"
    except OSError:
        pass
    return data


def build_alerts(tasks: dict, streams: list[dict], system: dict) -> list[dict]:
    """Return banner alerts for the current problems."""
    alerts: list[dict] = []
    # Tasks that were merged or superseded are history, not problems: the
    # ledger carries rows {"id": ..., "status": "merged"|"superseded"} for them.
    resolved: set[str] = set()
    for row in tasks.get("ledger", []) or []:
        if not isinstance(row, dict) or row.get("status") not in ("merged", "superseded"):
            continue
        name = row.get("id") or row.get("task")
        if name and name != "?":
            resolved.add(str(name))
    for task in tasks.get("results", []):
        if task.get("merged") or str(task.get("id")) in resolved:
            continue
        status = task.get("status")
        if status in ("red", "rejected", "error"):
            alerts.append({"level": "red", "text": f"task {task['id']} is {status}"})
        for stage in task.get("stages", []):
            if stage.get("status") in ("fail", "error"):
                alerts.append(
                    {
                        "level": "red",
                        "text": f"gate {stage['stage']} {stage['status']} for {task['id']}",
                    }
                )
    for stream in streams:
        if stream.get("final"):
            continue
        seconds = stream.get("silent_seconds")
        if seconds is not None and seconds > SILENCE_SECONDS:
            alerts.append(
                {
                    "level": "warn",
                    "text": f"agent silent {fmt_duration(seconds)}: {stream['name']}",
                }
            )
    mem = system.get("mem_available_mb")
    if mem is not None and mem < MEM_ALERT_MB:
        alerts.append(
            {"level": "red", "text": f"MemAvailable {mem:.0f} MB < {MEM_ALERT_MB} MB"}
        )
    return alerts


def collect(repo: Path | None, extra_streams: list[Path] | None = None) -> dict:
    """Collect the complete monitor state, never raising."""
    generated = local_timestamp()
    state = {
        "generated": generated,
        "repo": str(repo) if repo is not None else None,
        "agents": {"available": False, "processes": [], "tools": {}},
        "tasks": {"available": False, "results": [], "running": [], "ledger": []},
        "now": [],
        "streams": [],
        "git": {
            "ok": False,
            "branch": None,
            "head": None,
            "subject": None,
            "commits": [],
            "modified": None,
            "untracked": None,
            "diffstat": None,
            "orch_branches": [],
        },
        "official": {
            "available": False,
            "records": 0,
            "statuses": {},
            "recent": [],
            "tests": [],
            "baseline": {"present": False},
            "relevance": {
                "present": False,
                "path": None,
                "relevant_total": 0,
                "passes": 0,
                "excluded_count": 0,
            },
        },
        "system": {
            "load": None,
            "load_text": "n/a",
            "mem_available_mb": None,
            "mem_text": "n/a",
            "disk_free_gb": None,
            "disk_text": "n/a",
        },
        "coord": {
            "available": False,
            "dir": None,
            "slots": [],
            "waiters": [],
            "board": [],
        },
        "alerts": [],
    }
    try:
        state["coord"] = collect_coordination()
    except Exception:
        pass
    if repo is None:
        state["alerts"] = [{"level": "warn", "text": "repository root not found (n/a)"}]
        return state
    root = Path(repo)
    try:
        state["agents"] = scan_agents(root)
    except Exception:
        pass
    try:
        state["tasks"] = collect_tasks(root)
    except Exception:
        pass
    try:
        state["streams"] = collect_streams(
            root, state["tasks"].get("running", []), extra_streams or []
        )
    except Exception:
        pass
    try:
        state["now"] = build_now(state["tasks"].get("running", []), state["streams"])
    except Exception:
        pass
    try:
        state["git"] = git_snapshot(root)
    except Exception:
        pass
    try:
        state["official"] = collect_official(root)
    except Exception:
        pass
    try:
        state["system"] = collect_system(root)
    except Exception:
        pass
    try:
        state["alerts"] = build_alerts(
            state["tasks"], state["streams"], state["system"]
        )
    except Exception:
        pass
    return state
