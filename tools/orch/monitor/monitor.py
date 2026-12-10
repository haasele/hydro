"""Read-only live monitor for hydro orchestration runs.

Run with `uv run --python 3.14.9 tools/orch/monitor/monitor.py` and open
http://127.0.0.1:8765/. Modes: HTTP dashboard (default), `--tui` terminal
view, `--once` single text snapshot. Standard library only.
"""

from __future__ import annotations

import argparse
import json
import sys
import time

sys.dont_write_bytecode = True

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlsplit

import render
import sources

DEFAULT_PORT = 8765
REFRESH_SECONDS = 3.0
BIND_HOST = "127.0.0.1"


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


class MonitorHandler(BaseHTTPRequestHandler):
    """Serve the dashboard page and the JSON state endpoint."""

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

    def do_GET(self) -> None:
        """Route GET requests to the page or the state endpoint."""
        path = urlsplit(self.path).path
        repo, streams = self.server.monitor_target()  # type: ignore[attr-defined]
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
