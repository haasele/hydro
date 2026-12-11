"""Per-run steering channel: a private Unix socket in the task directory.

``run_harness`` serves ``<task_dir>/control`` (mode 0600) while an omp RPC run
is live.  Clients send one line and read one line back:

    steer <text>      -> ok | err: ...
    followup <text>   -> ok | err: ...
    abort             -> ok | err: ...

The dispatcher translates these into RPC commands on the agent's stdin and
appends every accepted request to ``<task_dir>/steering.jsonl``.  A missing
socket means the run is not steerable (cmd harness, run finished, or the run
never started).
"""

from __future__ import annotations

import json
import os
import socket
import threading
import time
from pathlib import Path

NAME = "control"
LOG_NAME = "steering.jsonl"
MAX_LINE_BYTES = 64 * 1024
REPLY_TIMEOUT = 10.0
ACCEPT_TIMEOUT = 0.5


class ControlError(RuntimeError):
    """Raised when the control channel cannot be used."""


def control_path(task_dir: Path | str) -> Path:
    """Return the control socket path of one task directory."""
    return Path(task_dir) / NAME


def log_path(task_dir: Path | str) -> Path:
    """Return the steering log path of one task directory."""
    return Path(task_dir) / LOG_NAME


def sanitize_text(text: str) -> str:
    """Collapse all whitespace so one request stays one protocol line."""
    return " ".join(str(text).split())


def parse_request(line: str) -> tuple[str, str]:
    """Split one control line into its command and its message text."""
    stripped = line.strip()
    if not stripped:
        return "", ""
    parts = stripped.split(None, 1)
    kind = parts[0].lower()
    text = parts[1].strip() if len(parts) > 1 else ""
    return kind, text


def has_control(task_dir: Path | str) -> bool:
    """Return True when the task directory currently has a control socket."""
    path = control_path(task_dir)
    try:
        return path.is_socket()
    except OSError:
        return False


def send(path: Path | str, line: str, timeout: float = REPLY_TIMEOUT) -> str:
    """Send one control request and return the server's one-line reply."""
    payload = sanitize_text(line)
    if not payload:
        raise ControlError("empty control message")
    data = b""
    try:
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
            sock.settimeout(timeout)
            sock.connect(str(path))
            sock.sendall(payload.encode("utf-8") + b"\n")
            while b"\n" not in data and len(data) <= MAX_LINE_BYTES:
                chunk = sock.recv(4096)
                if not chunk:
                    break
                data += chunk
    except OSError as exc:
        raise ControlError(f"cannot reach control channel {path}: {exc}") from exc
    reply = data.decode("utf-8", "replace").strip()
    if not reply:
        raise ControlError(f"control channel {path} closed without a reply")
    return reply


def append_log(
    task_dir: Path | str,
    kind: str,
    text: str,
    reply: str,
    round_no: int | None = None,
    timestamp: str | None = None,
) -> None:
    """Append one steering record, tolerating a read-only task directory."""
    entry = {
        "ts": timestamp or _utc_now(),
        "kind": kind,
        "text": text,
        "reply": reply,
    }
    if round_no is not None:
        entry["round"] = round_no
    path = log_path(task_dir)
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("a", encoding="utf-8") as handle:
            handle.write(json.dumps(entry, sort_keys=True) + "\n")
    except OSError:
        pass


def read_log(task_dir: Path | str, limit: int = 10) -> list[dict]:
    """Return the last ``limit`` steering records, skipping malformed lines."""
    try:
        lines = log_path(task_dir).read_text(encoding="utf-8", errors="replace").splitlines()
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
    return entries[-limit:]


def _utc_now() -> str:
    """Return the current UTC timestamp in ISO form."""
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())


class ControlServer:
    """Serve one task's control socket from a dispatcher thread."""

    def __init__(self, path: Path | str, handler) -> None:
        self.path = Path(path)
        self.handler = handler
        self._socket: socket.socket | None = None
        self._thread: threading.Thread | None = None
        self._closing = threading.Event()

    def start(self) -> None:
        """Bind the socket (0600), remove a stale one, and serve it."""
        try:
            self.path.parent.mkdir(parents=True, exist_ok=True)
            if self.path.exists() or self.path.is_symlink():
                self.path.unlink()
            sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            try:
                sock.bind(str(self.path))
                os.chmod(self.path, 0o600)
                sock.listen(8)
                sock.settimeout(ACCEPT_TIMEOUT)
            except OSError:
                sock.close()
                raise
        except OSError as exc:
            try:
                self.path.unlink()
            except OSError:
                pass
            raise ControlError(f"cannot serve {self.path}: {exc}") from exc
        self._socket = sock
        self._thread = threading.Thread(
            target=self._serve, name="orch-control", daemon=True
        )
        self._thread.start()

    def _serve(self) -> None:
        """Accept requests until closed; one line in, one line out."""
        while not self._closing.is_set():
            sock = self._socket
            if sock is None:
                return
            try:
                conn, _ = sock.accept()
            except socket.timeout:
                continue
            except OSError:
                return
            try:
                with conn:
                    conn.settimeout(REPLY_TIMEOUT)
                    reply = self._handle(conn)
                    try:
                        conn.sendall((reply + "\n").encode("utf-8"))
                    except OSError:
                        pass
            except OSError:
                continue

    def _handle(self, conn: socket.socket) -> str:
        """Read one request line and dispatch it, returning the reply."""
        data = b""
        try:
            while b"\n" not in data and len(data) <= MAX_LINE_BYTES:
                chunk = conn.recv(4096)
                if not chunk:
                    break
                data += chunk
        except OSError as exc:
            return f"err: {exc}"
        line = data.decode("utf-8", "replace").strip()
        if not line:
            return "err: empty request"
        try:
            return str(self.handler(line))
        except Exception as exc:  # a handler bug must never kill the server
            return f"err: {exc}"

    def close(self) -> None:
        """Stop accepting, unlink the socket, and join the thread."""
        self._closing.set()
        if self._socket is not None:
            try:
                self._socket.close()
            except OSError:
                pass
            self._socket = None
        if self._thread is not None:
            self._thread.join(timeout=5)
            self._thread = None
        try:
            self.path.unlink()
        except OSError:
            pass
