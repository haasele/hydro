"""Tests for the read-only coordination panel: slots, waiters and board."""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

import monhelpers
import render
import sources

ORCH_DIR = monhelpers.MONITOR_DIR.parent


def wait_for(predicate, timeout=15.0, interval=0.05):
    """Poll until predicate is true or the deadline passes."""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return True
        time.sleep(interval)
    return False


class CoordFixture(unittest.TestCase):
    """An isolated runtime dir plus helpers to hold slots and write notes."""

    def setUp(self):
        holder = tempfile.TemporaryDirectory(prefix="monitor-coord-")
        self.addCleanup(holder.cleanup)
        self.runtime = Path(holder.name)
        patch = mock.patch.dict(
            os.environ,
            {
                "XDG_RUNTIME_DIR": str(self.runtime),
                "HYDRO_BUILD_SLOTS": "1",
            },
        )
        patch.start()
        self.addCleanup(patch.stop)
        for key in ("HYDRO_ORCH_LANE", "HYDRO_ORCH_TASK"):
            os.environ.pop(key, None)

    def spawn(self, code: str) -> subprocess.Popen:
        """Start a helper Python process and guarantee cleanup."""
        env = {
            **os.environ,
            "XDG_RUNTIME_DIR": str(self.runtime),
            "HYDRO_BUILD_SLOTS": "1",
        }
        proc = subprocess.Popen(
            [sys.executable, "-c", code],
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
        )
        self.addCleanup(self._reap, proc)
        return proc

    @staticmethod
    def _reap(proc):
        if proc.poll() is None:
            proc.kill()
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            pass
        if proc.stdout is not None:
            proc.stdout.close()

    def hold_slot(
        self, lane="lane/2", task="C3d", command=("cargo", "clippy", "--workspace")
    ) -> subprocess.Popen:
        """Hold slot 0 from a child process and wait until the lock is held."""
        code = "\n".join(
            [
                "import sys, time",
                f"sys.path.insert(0, {str(ORCH_DIR)!r})",
                "from orchlib import coord",
                "slot = coord.acquire_slot(coord.holder_record(",
                f"    {list(command)!r}, lane={lane!r}, task={task!r}))",
                "print('held', flush=True)",
                "time.sleep(120)",
            ]
        )
        proc = self.spawn(code)
        self.assertEqual(proc.stdout.readline().strip(), "held")
        return proc

    def start_waiter(self, lane="lane/1", task="T7") -> subprocess.Popen:
        """Start a child blocked on the slot and wait for its waiter record."""
        code = "\n".join(
            [
                "import sys",
                f"sys.path.insert(0, {str(ORCH_DIR)!r})",
                "from orchlib import coord",
                "slot = coord.acquire_slot(coord.holder_record(",
                f"    ['cargo', 'build'], lane={lane!r}, task={task!r}))",
            ]
        )
        proc = self.spawn(code)
        self.assertTrue(
            wait_for(
                lambda: any(
                    entry.get("pid") == proc.pid
                    for entry in sources.coord.read_waiters()
                )
            ),
            "waiter record was not written",
        )
        return proc

    def write_board(self, entries):
        """Write board entries directly into the runtime dir."""
        path = self.runtime / "hydro-orch" / "board.jsonl"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(
            "\n".join(json.dumps(entry) for entry in entries) + "\n",
            encoding="utf-8",
        )
        return path


class CollectTests(CoordFixture):
    """collect_coordination reads slots, waiters and the board read-only."""

    def test_missing_runtime_is_unavailable_and_not_created(self):
        missing = self.runtime / "absent"
        with mock.patch.dict(os.environ, {"XDG_RUNTIME_DIR": str(missing)}):
            data = sources.collect_coordination()
        self.assertFalse(data["available"])
        self.assertFalse(missing.exists())

    def test_holder_waiter_and_board_are_reported(self):
        self.hold_slot()
        self.start_waiter()
        self.write_board(
            [
                {
                    "ts": f"2026-12-10T12:00:{index:02d}Z",
                    "lane": "lane/2",
                    "task": "C3d",
                    "kind": "note",
                    "text": f"note {index}",
                }
                for index in range(12)
            ]
        )
        data = sources.collect_coordination()
        self.assertTrue(data["available"])
        self.assertTrue(data["slots"][0]["held"])
        self.assertEqual(data["slots"][0]["holder"]["lane"], "lane/2")
        self.assertEqual(data["slots"][0]["holder"]["task"], "C3d")
        self.assertIn("cargo clippy --workspace", data["slots"][0]["holder"]["command"])
        self.assertEqual(len(data["waiters"]), 1)
        self.assertEqual(data["waiters"][0]["lane"], "lane/1")
        self.assertEqual([entry["text"] for entry in data["board"]], [
            f"note {index}" for index in range(2, 12)
        ])

    def test_collect_state_includes_coordination(self):
        self.hold_slot()
        repo = monhelpers.make_repo(self)
        state = sources.collect(repo, [])
        self.assertTrue(state["coord"]["available"])
        self.assertTrue(state["coord"]["slots"][0]["held"])

    def test_text_and_html_render_coordination(self):
        self.hold_slot()
        self.write_board(
            [
                {
                    "ts": "2026-12-10T12:00:00Z",
                    "lane": "lane/2",
                    "task": "C3d",
                    "kind": "warn",
                    "text": "changed shared crate X API",
                }
            ]
        )
        state = sources.collect(None, [])
        text = render.render_text(state)
        self.assertIn("== COORDINATION", text)
        self.assertIn("lane/2 task C3d", text)
        self.assertIn("cargo clippy --workspace", text)
        self.assertIn("changed shared crate X API", text)
        page = render.render_page(state)
        self.assertIn("Coordination", page)
        self.assertIn("changed shared crate X API", page)

    def test_board_text_is_escaped_in_html(self):
        self.write_board(
            [
                {
                    "ts": "2026-12-10T12:00:00Z",
                    "lane": "lane/1",
                    "task": "T1",
                    "kind": "note",
                    "text": monhelpers.MALICIOUS,
                }
            ]
        )
        state = sources.collect(None, [])
        page = render.render_page(state)
        self.assertNotIn(monhelpers.MALICIOUS, page)
        self.assertIn("&lt;script&gt;alert(1)&lt;/script&gt;", page)

    def test_unavailable_coordination_renders_na(self):
        state = sources.collect(None, [])
        text = render.render_text(state)
        self.assertIn("== COORDINATION", text)
        self.assertIn("n/a (no build slots or board yet)", text)
        page = render.render_page(state)
        self.assertIn("n/a (no build slots or board yet)", page)


if __name__ == "__main__":
    unittest.main()
