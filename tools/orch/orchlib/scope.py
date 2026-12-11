"""Memory-limited systemd user scopes around harness processes.

An agent's child process once allocated tens of gigabytes and pushed the
machine into memory pressure.  Every harness start therefore runs inside a
transient systemd user scope with a hard ``MemoryMax`` and no swap, when user
sessions are available.  The scope is only a wrapper: stdio and the exit code
pass through unchanged, and the harness process group stays killable.

Availability is probed once per process (``systemd-run --user --scope
MemoryMax=1G true``) and cached.  ``HYDRO_ORCH_SCOPE=off`` disables the wrapper
(used by tests and as an operator escape hatch); ``HYDRO_ORCH_SCOPE=on`` skips
the probe and assumes scopes work.
"""

from __future__ import annotations

import os
import re
import subprocess

MEM_ENV = "HYDRO_AGENT_MEM_MAX"
SCOPE_ENV = "HYDRO_ORCH_SCOPE"
DEFAULT_MEM_MAX = "18G"
PROBE_MEM_MAX = "1G"
PROBE_TIMEOUT = 10.0
SYSTEMCTL_TIMEOUT = 10.0
_UNSAFE_UNIT_CHARS = re.compile(r"[^A-Za-z0-9:_.\-]")
_PROBE: dict[str, bool] = {}


def mem_max(override: str | None = None) -> str:
    """Return the per-agent memory limit (CLI override, env, or 18G)."""
    value = (override or os.environ.get(MEM_ENV) or DEFAULT_MEM_MAX).strip()
    return value or DEFAULT_MEM_MAX


def unit_name(lane: str, task: str, round_no: int) -> str:
    """Return the unique transient scope name of one harness run.

    Lane names contain ``/`` (``lane/2``) and task ids may contain dots;
    systemd unit names allow neither, so every unsafe character becomes ``-``.
    """
    parts = ("hydro-orch", lane or "main", str(task), str(round_no))
    return "-".join(_UNSAFE_UNIT_CHARS.sub("-", part) for part in parts)


def _probe_scope(timeout: float = PROBE_TIMEOUT) -> bool:
    """Run the probe once and return whether user scopes are usable."""
    try:
        proc = subprocess.run(
            [
                "systemd-run",
                "--user",
                "--scope",
                "--quiet",
                "-p",
                f"MemoryMax={PROBE_MEM_MAX}",
                "true",
            ],
            capture_output=True,
            text=True,
            timeout=timeout,
        )
    except (OSError, subprocess.SubprocessError):
        return False
    return proc.returncode == 0


def available(timeout: float = PROBE_TIMEOUT) -> bool:
    """Return whether harness runs get a memory scope, probing once."""
    mode = os.environ.get(SCOPE_ENV, "").strip().lower()
    if mode in ("off", "0", "no", "false"):
        return False
    if mode in ("on", "1", "yes", "true"):
        return True
    if "available" not in _PROBE:
        _PROBE["available"] = _probe_scope(timeout)
    return _PROBE["available"]


def reset_probe() -> None:
    """Forget the cached probe result (tests change PATH and the env)."""
    _PROBE.clear()


def wrap(command: list[str], unit: str, limit: str | None = None) -> list[str] | None:
    """Return the command inside a memory scope, or None when unavailable."""
    if not available():
        return None
    return [
        "systemd-run",
        "--user",
        "--scope",
        "--quiet",
        "-p",
        f"MemoryMax={mem_max(limit)}",
        "-p",
        "MemorySwapMax=0",
        "--unit",
        unit,
        "--",
        *command,
    ]


def _systemctl(*args: str) -> subprocess.CompletedProcess | None:
    """Run one quiet systemctl --user command, or None on any failure."""
    try:
        return subprocess.run(
            ["systemctl", "--user", *args],
            capture_output=True,
            text=True,
            timeout=SYSTEMCTL_TIMEOUT,
        )
    except (OSError, subprocess.SubprocessError):
        return None


def reset_unit(unit: str) -> None:
    """Forget a leftover finished scope so its name can be reused.

    An active unit with the same name is never stopped: it may belong to a
    concurrently running dispatcher, and ``systemd-run`` will report the
    collision instead of killing live work.
    """
    proc = _systemctl("show", f"{unit}.scope", "-p", "ActiveState", "--value")
    state = (proc.stdout or "").strip() if proc is not None else ""
    if state in ("active", "activating", "reloading", "deactivating"):
        return
    _systemctl("reset-failed", f"{unit}.scope")


def stop_unit(unit: str) -> None:
    """Stop every process still in the run's scope (best effort)."""
    _systemctl("stop", f"{unit}.scope")


def oom_killed(unit: str) -> bool | None:
    """Return True when the scope reports an OOM kill, or None if unknowable.

    A transient scope keeps its ``Result`` property after it ends, so the
    check is a single cheap ``systemctl show``.  ``systemctl`` reports
    ``Result=success`` for unknown units, so only ``oom-kill`` is a positive
    signal; a failed systemctl call means the answer is unknown.
    """
    proc = _systemctl("show", f"{unit}.scope", "-p", "Result", "--value")
    if proc is None or proc.returncode != 0:
        return None
    value = (proc.stdout or "").strip()
    if "=" in value:
        value = value.split("=", 1)[1].strip()
    if not value:
        return None
    return value == "oom-kill"
