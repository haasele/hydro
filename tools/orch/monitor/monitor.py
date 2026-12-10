"""Read-only live monitor for hydro orchestration runs.

Run with `uv run --python 3.14.9 tools/orch/monitor/monitor.py` and open
http://127.0.0.1:8765/. Modes: HTTP dashboard (default), `--tui` terminal
view, `--once` single text snapshot. Standard library only.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
import time

sys.dont_write_bytecode = True

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlsplit

import render
import sources

try:
    from orchlib import control as orch_control
except ImportError:  # pragma: no cover - monitor stays usable without orchlib
    orch_control = None

DEFAULT_PORT = 8765
REFRESH_SECONDS = 3.0
BIND_HOST = "127.0.0.1"
STEER_PATH = "/api/steer"
MAX_STEER_BODY = 64 * 1024
LOCAL_HOSTS = frozenset({"127.0.0.1", "localhost", "::1"})
TASK_ID = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]*\Z")


def build_parser() -> argparse.ArgumentParser:
    """Build the command line parser."""
    parser = argparse.ArgumentParser(
        prog="monitor.py",
        description="Read-only live monitor for hydro orchestration runs.",
    )
    parser.add_argument("--port", type=int, default=DEFAULT_PORT, help="HTTP port")
    parser.add_argument("--tui", action="store_true", help="terminal view instead of HTTP")
    parser.add_argument("--once", action="store_true", help="print one text snapshot and exit")
    parser.add_argument(
        "--all",
        action="store_true",
        dest="show_all",
        help="with --once/--tui: print one line per official test",
    )
    parser.add_argument(
        "--stream",
        action="append",
        default=[],
        metavar="PATH",
        help="extra harness NDJSON file to tail (repeatable)",
    )
    parser.add_argument(
        "--repo",
        default=None,
        metavar="PATH",
        help="repository root override (default: git rev-parse from here)",
    )
    return parser


def gather(repo: Path | None, streams: list[Path]) -> dict:
    """Collect one fresh monitor state snapshot."""
    try:
        return sources.collect(repo, streams)
    except Exception as exc:
        return {
            "generated": sources.local_timestamp(),
            "repo": str(repo) if repo else None,
            "agents": {"available": False, "processes": [], "tools": {}},
            "tasks": {"available": False, "results": [], "running": [], "ledger": []},
            "now": [],
            "streams": [],
            "git": {"ok": False},
            "official": {
                "available": False,
                "path": None,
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
            "system": {},
            "coord": {
                "available": False,
                "dir": None,
                "slots": [],
                "waiters": [],
                "board": [],
            },
            "alerts": [{"level": "warn", "text": f"state collection failed: {exc}"}],
        }


def run_once(repo: Path | None, streams: list[Path], show_all: bool = False) -> int:
    """Print one text snapshot and exit zero."""
    print(render.render_text(gather(repo, streams), show_all))
    return 0


def run_tui(
    repo: Path | None, streams: list[Path], show_all: bool = False
) -> int:
    """Refresh the text view every REFRESH_SECONDS until interrupted."""
    try:
        while True:
            state = gather(repo, streams)
            sys.stdout.write("\x1b[2J\x1b[H")
            sys.stdout.write(render.render_text(state, show_all))
            sys.stdout.flush()
            time.sleep(REFRESH_SECONDS)
    except KeyboardInterrupt:
        sys.stdout.write("\n")
        return 0


def _host_name(value: str) -> str:
    """Return the host part of a Host header (bracketed IPv6 included)."""
    text = (value or "").strip().lower()
    if not text:
        return ""
    if text.startswith("["):
        closing = text.find("]")
        return text[1:closing] if closing > 0 else text[1:]
    if text.count(":") == 1:
        return text.rsplit(":", 1)[0]
    return text


def is_local_request(headers) -> bool:
    """Return True when Host (and any Origin) name this loopback monitor.

    The monitor binds 127.0.0.1, but that alone does not stop DNS rebinding or
    cross-site requests.  /api/steer therefore accepts only requests whose Host
    is 127.0.0.1/localhost/::1 and whose Origin (when present) is local too.
    """
    if _host_name(headers.get("Host", "")) not in LOCAL_HOSTS:
        return False
    origin = headers.get("Origin")
    if origin is None:
        return True
    parsed = urlsplit(origin)
    return parsed.scheme in ("http", "https") and (
        parsed.hostname or ""
    ).lower() in LOCAL_HOSTS


def steer_task(
    repo: Path | None, task: str, message: str, kind: str = "steer"
) -> tuple[int, dict]:
    """Forward one steering message to a running task's control socket."""
    if orch_control is None:
        return 503, {"ok": False, "error": "orchlib control unavailable"}
    if repo is None:
        return 404, {"ok": False, "error": "repository root not found"}
    if TASK_ID.fullmatch(task or "") is None:
        return 400, {"ok": False, "error": "invalid task id"}
    text = orch_control.sanitize_text(message or "")
    if not text:
        return 400, {"ok": False, "error": "empty message"}
    if kind not in ("steer", "followup"):
        return 400, {"ok": False, "error": "kind must be steer or followup"}
    task_dir = Path(repo) / ".hydro" / "orch" / task
    if not task_dir.is_dir():
        return 404, {"ok": False, "error": f"no task directory for {task}"}
    if not orch_control.has_control(task_dir):
        return 409, {"ok": False, "error": f"{task}: no live control channel"}
    try:
        reply = orch_control.send(
            orch_control.control_path(task_dir), f"{kind} {text}"
        )
    except orch_control.ControlError as exc:
        return 502, {"ok": False, "error": str(exc)}
    if reply != "ok":
        return 502, {"ok": False, "error": reply}
    return 200, {"ok": True}


class MonitorHandler(BaseHTTPRequestHandler):
    """Serve the dashboard page, the JSON state endpoint and /api/steer."""

    server_version = "hydro-orch-monitor"
    sys_version = ""

    def log_message(self, format: str, *args: object) -> None:
        """Suppress request logging; the monitor writes only its page."""
        return

    def _send(self, status: int, content_type: str, body: bytes) -> None:
        """Send one HTTP response."""
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    def _send_json(self, status: int, payload: dict) -> None:
        """Send one JSON response."""
        body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
        self._send(status, "application/json; charset=utf-8", body)

    def do_GET(self) -> None:
        """Route GET requests to the page or the state endpoint."""
        path = urlsplit(self.path).path
        repo, streams = self.server.monitor_target()  # type: ignore[attr-defined]
        if path == STEER_PATH:
            self._send_json(405, {"ok": False, "error": "use POST"})
            return
        if path == "/api/state":
            state = gather(repo, streams)
            body = json.dumps(state, ensure_ascii=False).encode("utf-8")
            self._send(200, "application/json; charset=utf-8", body)
            return
        if path in ("/", "/index.html"):
            state = gather(repo, streams)
            body = render.render_page(state).encode("utf-8")
            self._send(200, "text/html; charset=utf-8", body)
            return
        self._send(404, "text/plain; charset=utf-8", b"not found\n")

    def do_POST(self) -> None:
        """Handle the one write endpoint: localhost-only task steering."""
        path = urlsplit(self.path).path
        if path != STEER_PATH:
            self._send_json(404, {"ok": False, "error": "not found"})
            return
        if not is_local_request(self.headers):
            self._send_json(403, {"ok": False, "error": "localhost requests only"})
            return
        content_type = (self.headers.get("Content-Type") or "").split(";")[0].strip()
        if content_type.lower() != "application/json":
            self._send_json(
                415, {"ok": False, "error": "Content-Type must be application/json"}
            )
            return
        try:
            length = int(self.headers.get("Content-Length") or "")
        except ValueError:
            self._send_json(400, {"ok": False, "error": "missing Content-Length"})
            return
        if length <= 0:
            self._send_json(400, {"ok": False, "error": "empty request body"})
            return
        if length > MAX_STEER_BODY:
            self._send_json(413, {"ok": False, "error": "request body too large"})
            return
        try:
            payload = json.loads(self.rfile.read(length).decode("utf-8"))
        except (UnicodeDecodeError, ValueError):
            self._send_json(400, {"ok": False, "error": "invalid JSON"})
            return
        if not isinstance(payload, dict):
            self._send_json(400, {"ok": False, "error": "JSON object required"})
            return
        repo, _streams = self.server.monitor_target()  # type: ignore[attr-defined]
        status, reply = steer_task(
            repo,
            str(payload.get("task") or ""),
            str(payload.get("message") or ""),
            str(payload.get("kind") or "steer"),
        )
        self._send_json(status, reply)


def make_server(
    repo: Path | None, streams: list[Path], port: int = DEFAULT_PORT
) -> ThreadingHTTPServer:
    """Create (but do not start) a localhost monitor server."""
    server = ThreadingHTTPServer((BIND_HOST, port), MonitorHandler)
    server.daemon_threads = True
    server.monitor_target = lambda: (repo, streams)  # type: ignore[attr-defined]
    return server


def run_http(repo: Path | None, streams: list[Path], port: int) -> int:
    """Serve the dashboard until interrupted."""
    try:
        server = make_server(repo, streams, port)
    except OSError as exc:
        print(f"monitor: cannot bind {BIND_HOST}:{port}: {exc}", file=sys.stderr)
        return 2
    actual = server.server_address[1]
    print(f"hydro orch monitor on http://{BIND_HOST}:{actual}/ (ctrl-c to stop)")
    sys.stdout.flush()
    try:
        server.serve_forever(poll_interval=0.5)
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
    return 0


def main(argv: list[str] | None = None) -> int:
    """Parse arguments and run the selected mode."""
    args = build_parser().parse_args(argv)
    if args.port < 0 or args.port > 65535:
        print("monitor: --port must be between 0 and 65535", file=sys.stderr)
        return 2
    repo = sources.find_repo_root(args.repo)
    streams = [Path(path) for path in args.stream]
    if args.once:
        return run_once(repo, streams, args.show_all)
    if args.tui:
        return run_tui(repo, streams, args.show_all)
    return run_http(repo, streams, args.port)


if __name__ == "__main__":
    sys.exit(main())
