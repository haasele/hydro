"""Control channel and steer/followup/abort CLI tests."""

from __future__ import annotations

import json
import os
import stat
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

TESTS_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(TESTS_DIR.parent))
sys.path.insert(0, str(TESTS_DIR))

from helpers import env_with_path, init_repo
from orchlib import control, harness
from orchlib import run as runner
from orchlib.task import Task
from rpc_fakes import make_fake_rpc_omp, read_log

ORCH = TESTS_DIR.parent / "orch.py"


def make_task(minutes: float = 5.0) -> Task:
    """Build a minimal omp task."""
    return Task(
        id="T100",
        title="Steering task",
        harness="omp",
        allowed_paths=["allowed.txt"],
        gate=[],
        max_minutes=minutes,
    )


def wait_for_socket(path: Path, timeout: float = 20.0) -> bool:
    """Wait until a control socket appears."""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if path.is_socket():
            return True
        time.sleep(0.02)
    return False


def run_cli(args: list[str], cwd: Path, env: dict[str, str]) -> subprocess.CompletedProcess:
    """Run the orch CLI and return the completed process."""
    return subprocess.run(
        [sys.executable, str(ORCH), *args],
        cwd=str(cwd),
        env=env,
        capture_output=True,
        text=True,
        timeout=120,
    )


class ControlChannelTests(unittest.TestCase):
    """The socket server and client speak one line in, one line out."""

    def setUp(self) -> None:
        holder = tempfile.TemporaryDirectory(prefix="orch-control-")
        self.addCleanup(holder.cleanup)
        self.root = Path(holder.name)
        self.task_dir = self.root / "T100"
        self.path = control.control_path(self.task_dir)

    def test_roundtrip_and_socket_mode(self) -> None:
        server = control.ControlServer(self.path, lambda line: f"ok: {line}")
        server.start()
        self.addCleanup(server.close)
        mode = stat.S_IMODE(self.path.stat().st_mode)
        self.assertEqual(mode, 0o600)
        self.assertTrue(control.has_control(self.task_dir))
        self.assertEqual(control.send(self.path, "steer hello"), "ok: steer hello")

    def test_stale_path_is_replaced(self) -> None:
        self.task_dir.mkdir(parents=True)
        self.path.write_text("stale", encoding="utf-8")
        server = control.ControlServer(self.path, lambda line: "ok")
        server.start()
        self.addCleanup(server.close)
        self.assertTrue(self.path.is_socket())
        self.assertEqual(control.send(self.path, "steer x"), "ok")

    def test_handler_failure_becomes_an_error_reply(self) -> None:
        def handler(line: str) -> str:
            raise RuntimeError("boom")

        server = control.ControlServer(self.path, handler)
        server.start()
        self.addCleanup(server.close)
        self.assertEqual(control.send(self.path, "steer x"), "err: boom")

    def test_close_unlinks_the_socket(self) -> None:
        server = control.ControlServer(self.path, lambda line: "ok")
        server.start()
        server.close()
        self.assertFalse(self.path.exists())
        self.assertFalse(control.has_control(self.task_dir))

    def test_send_without_server_raises(self) -> None:
        with self.assertRaises(control.ControlError):
            control.send(self.path, "steer x")

    def test_parse_request_and_log(self) -> None:
        self.assertEqual(control.parse_request("steer do it"), ("steer", "do it"))
        self.assertEqual(control.parse_request("  ABORT "), ("abort", ""))
        self.assertEqual(control.parse_request(""), ("", ""))
        control.append_log(self.task_dir, "steer", "a\nb", "ok", round_no=1)
        with control.log_path(self.task_dir).open("a", encoding="utf-8") as handle:
            handle.write("not json\n")
        entries = control.read_log(self.task_dir)
        self.assertEqual(entries[-1]["kind"], "steer")
        self.assertEqual(entries[-1]["text"], "a\nb")
        self.assertEqual(entries[-1]["round"], 1)

    def test_sanitize_text_collapses_newlines(self) -> None:
        self.assertEqual(control.sanitize_text("a\nb\r\nc"), "a b c")


class ControlTargetTests(unittest.TestCase):
    """Task ids and lane names resolve to a task directory."""

    def setUp(self) -> None:
        holder = tempfile.TemporaryDirectory(prefix="orch-target-")
        self.addCleanup(holder.cleanup)
        self.root = Path(holder.name)
        self.repo = self.root / "repo"
        self.repo.mkdir()
        init_repo(self.repo)

    def test_task_id_resolution(self) -> None:
        task_dir, lane = runner.resolve_control_target("T5", self.repo)
        self.assertEqual(task_dir, self.repo / ".hydro" / "orch" / "T5")
        self.assertEqual(lane, "main")

    def test_invalid_task_id_is_rejected(self) -> None:
        with self.assertRaises(runner.OrchError):
            runner.resolve_control_target("../escape", self.repo)

    def test_lane_name_uses_the_lane_worktree(self) -> None:
        lane_task = self.root / "lanes" / "2" / "hydro" / ".hydro" / "orch" / "T7"
        lane_task.mkdir(parents=True)
        server = control.ControlServer(
            control.control_path(lane_task), lambda line: "ok"
        )
        server.start()
        self.addCleanup(server.close)
        task_dir, lane = runner.resolve_control_target("lane/2", self.repo)
        self.assertEqual(task_dir, lane_task)
        self.assertEqual(lane, "lane/2")

    def test_lane_without_live_task_is_an_error(self) -> None:
        (self.root / "lanes" / "2" / "hydro" / ".hydro" / "orch" / "T7").mkdir(
            parents=True
        )
        with self.assertRaises(runner.OrchError):
            runner.resolve_control_target("lane/2", self.repo)

    def test_several_live_lane_tasks_are_ambiguous(self) -> None:
        servers = []
        for name in ("T7", "T8"):
            task_dir = (
                self.root / "lanes" / "2" / "hydro" / ".hydro" / "orch" / name
            )
            task_dir.mkdir(parents=True)
            server = control.ControlServer(
                control.control_path(task_dir), lambda line: "ok"
            )
            server.start()
            servers.append(server)
            self.addCleanup(server.close)
        with self.assertRaises(runner.OrchError) as caught:
            runner.resolve_control_target("lanes/2", self.repo)
        self.assertIn("several live tasks", str(caught.exception))


class CliSteeringTests(unittest.TestCase):
    """orch.py steer/followup/abort/say --to against a live fake agent."""

    def setUp(self) -> None:
        holder = tempfile.TemporaryDirectory(prefix="orch-steer-cli-")
        self.addCleanup(holder.cleanup)
        self.root = Path(holder.name)
        self.repo = self.root / "repo"
        self.repo.mkdir()
        init_repo(self.repo)
        self.bin = self.root / "bin"
        make_fake_rpc_omp(self.bin)
        self.command_log = self.root / "commands.jsonl"
        self.runtime = self.root / "runtime"
        self.task_dir = self.repo / ".hydro" / "orch" / "T100"
        self.env = env_with_path(self.bin)
        self.env["XDG_RUNTIME_DIR"] = str(self.runtime)
        patcher = mock.patch.dict(os.environ, {"HYDRO_ORCH_SCOPE": "off"})
        patcher.start()
        self.addCleanup(patcher.stop)

    def start_harness(self, mode: str) -> tuple:
        """Start the fake agent in the background and wait for its socket."""
        env = dict(self.env)
        env["FAKE_OMP_LOG"] = str(self.command_log)
        env["FAKE_OMP_MODE"] = mode
        holder: dict = {}

        def target() -> None:
            holder["run"] = harness.run_harness(
                make_task(), "the prompt", self.repo, self.task_dir, 0, env=env
            )

        thread = threading.Thread(target=target, daemon=True)
        thread.start()
        self.assertTrue(
            wait_for_socket(control.control_path(self.task_dir)),
            "control socket never appeared",
        )
        return thread, holder

    def test_steer_command(self) -> None:
        thread, holder = self.start_harness("steer")
        proc = run_cli(
            ["steer", "T100", "tighten the loop", "--repo", str(self.repo)],
            self.repo,
            self.env,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("steer: T100 ok", proc.stdout)
        thread.join(timeout=20)
        self.assertFalse(thread.is_alive())
        self.assertEqual(holder["run"].exit_code, 0)
        steers = [
            entry for entry in read_log(self.command_log) if entry.get("kind") == "steer"
        ]
        self.assertEqual(steers[0]["message"], "tighten the loop")

    def test_followup_command(self) -> None:
        thread, holder = self.start_harness("followup")
        proc = run_cli(
            ["followup", "T100", "run the gate", "--repo", str(self.repo)],
            self.repo,
            self.env,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("followup: T100 ok", proc.stdout)
        thread.join(timeout=20)
        self.assertFalse(thread.is_alive())

    def test_abort_command(self) -> None:
        thread, holder = self.start_harness("hang")
        proc = run_cli(["abort", "T100", "--repo", str(self.repo)], self.repo, self.env)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("abort: T100 ok", proc.stdout)
        thread.join(timeout=20)
        self.assertFalse(thread.is_alive())
        self.assertIn(
            '"status": "aborted"',
            (self.task_dir / "omp.out.jsonl").read_text(encoding="utf-8"),
        )

    def test_say_to_steers_and_posts_to_the_board(self) -> None:
        thread, holder = self.start_harness("steer")
        proc = run_cli(
            ["say", "shared note", "--to", "T100", "--repo", str(self.repo)],
            self.repo,
            self.env,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("steer: T100 ok", proc.stdout)
        self.assertIn("board: wrote", proc.stdout)
        thread.join(timeout=20)
        self.assertFalse(thread.is_alive())
        board = (self.runtime / "hydro-orch" / "board.jsonl").read_text(
            encoding="utf-8"
        )
        entry = json.loads(board.strip().splitlines()[-1])
        self.assertEqual(entry["text"], "shared note")
        self.assertEqual(entry["task"], "T100")
        self.assertEqual(entry["lane"], "main")
        steers = [
            entry for entry in read_log(self.command_log) if entry.get("kind") == "steer"
        ]
        self.assertEqual(steers[0]["message"], "shared note")

    def test_cmd_harness_reports_not_supported(self) -> None:
        task_dir = self.repo / ".hydro" / "orch" / "T200"
        task_dir.mkdir(parents=True)
        (task_dir / "result.json").write_text(
            json.dumps({"task": "T200", "harness": "cmd", "status": "green"}),
            encoding="utf-8",
        )
        proc = run_cli(["steer", "T200", "x", "--repo", str(self.repo)], self.repo, self.env)
        self.assertEqual(proc.returncode, 2)
        self.assertIn("not supported", proc.stderr)

    def test_finished_omp_run_reports_inactive(self) -> None:
        task_dir = self.repo / ".hydro" / "orch" / "T300"
        task_dir.mkdir(parents=True)
        (task_dir / "result.json").write_text(
            json.dumps({"task": "T300", "harness": "omp", "status": "green"}),
            encoding="utf-8",
        )
        proc = run_cli(["steer", "T300", "x", "--repo", str(self.repo)], self.repo, self.env)
        self.assertEqual(proc.returncode, 2)
        self.assertIn("not active", proc.stderr)

    def test_unknown_task_reports_no_channel(self) -> None:
        proc = run_cli(["steer", "T999", "x", "--repo", str(self.repo)], self.repo, self.env)
        self.assertEqual(proc.returncode, 2)
        self.assertIn("no task directory", proc.stderr)


if __name__ == "__main__":
    unittest.main()
