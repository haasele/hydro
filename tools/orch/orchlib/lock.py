"""One-writer lock for dispatcher runs: .hydro/orch/LOCK holds pid + task id."""

from __future__ import annotations

import os
from pathlib import Path

LOCK_REL = Path(".hydro/orch/LOCK")


class LockError(RuntimeError):
    """Raised when the lock is held by a live dispatcher run."""


def lock_path(repo_root: Path) -> Path:
    """Return the lock file path for a repository."""
    return Path(repo_root) / LOCK_REL


def pid_alive(pid: int) -> bool:
    """Return True when the pid names a live process."""
    if pid <= 0:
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


def read_lock(path: Path) -> dict | None:
    """Read a lock file into {pid, task}, or None when unreadable."""
    try:
        text = Path(path).read_text(encoding="utf-8", errors="replace")
    except OSError:
        return None
    pid: int | None = None
    task = ""
    for line in text.splitlines():
        key, _, value = line.partition(":")
        key = key.strip().lower()
        value = value.strip()
        if key == "pid":
            try:
                pid = int(value)
            except ValueError:
                pid = None
        elif key == "task":
            task = value
    if pid is None:
        return None
    return {"pid": pid, "task": task}


def lock_holder(path: Path) -> dict | None:
    """Return the live holder of an existing lock, or None."""
    path = Path(path)
    if not path.exists():
        return None
    holder = read_lock(path)
    if holder is None:
        return None
    if not pid_alive(holder["pid"]):
        return None
    return holder


def describe(holder: dict) -> str:
    """Return a human-readable description of a lock holder."""
    pid = holder.get("pid")
    task = holder.get("task") or "?"
    return f"pid {pid}, task {task}"


def acquire(repo_root: Path, task_id: str) -> Path:
    """Create the lock file, replacing a stale lock, and return its path.

    Raises LockError when a live process holds the lock.  A lock whose pid is
    dead (a crashed run) is replaced.
    """
    path = lock_path(repo_root)
    path.parent.mkdir(parents=True, exist_ok=True)
    holder = lock_holder(path)
    if holder is not None:
        raise LockError(
            f"{path} is held by another run ({describe(holder)}); "
            "wait for it to finish or remove the file if that process is gone"
        )
    try:
        path.write_text(f"pid: {os.getpid()}\ntask: {task_id}\n", encoding="utf-8")
    except OSError as exc:
        raise LockError(f"cannot write lock file {path}: {exc}") from exc
    return path


def release(path: Path) -> None:
    """Remove the lock file if this process owns it."""
    path = Path(path)
    holder = read_lock(path) if path.exists() else None
    if holder is not None and holder["pid"] != os.getpid():
        return
    try:
        path.unlink()
    except OSError:
        pass


class RunLock:
    """Context manager holding the dispatcher lock for one run."""

    def __init__(self, repo_root: Path, task_id: str) -> None:
        self.repo_root = Path(repo_root)
        self.task_id = task_id
        self.path: Path | None = None

    def __enter__(self) -> "RunLock":
        self.path = acquire(self.repo_root, self.task_id)
        return self

    def __exit__(self, exc_type, exc, tb) -> None:
        if self.path is not None:
            release(self.path)
            self.path = None
