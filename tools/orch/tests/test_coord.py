"""Tests for build slots, the cargo shim, the board and the env wiring."""

from __future__ import annotations

import io
import json
import os
import signal
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

TESTS_DIR = Path(__file__).resolve().parent
ORCH_DIR = TESTS_DIR.parent
sys.path.insert(0, str(ORCH_DIR))
sys.path.insert(0, str(TESTS_DIR))

from orchlib import coord, gate, harness
from orchlib.task import Task

SHIM = ORCH_DIR / "shims" / "cargo"
ORCH = ORCH_DIR / "orch.py"
WAIT_LIMIT = 15.0


def wait_for(predicate, timeout=WAIT_LIMIT, interval=0.05):
    """Poll until predicate is true or the deadline passes."""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if predicate():
            return True
        time.sleep(interval)
    return False


def make_task(task_id="T1", harness_name="omp"):
    """Build a task for env/prompt tests."""
    return Task(id=task_id, title="t", harness=harness_name, allowed_paths=[])


class CoordFixture(unittest.TestCase):
    """A temporary runtime dir, a fake cargo and an isolated environment."""

    def setUp(self):
        holder = tempfile.TemporaryDirectory(prefix="orch-coord-")
        self.addCleanup(holder.cleanup)
        self.root = Path(holder.name)
        self.runtime = self.root / "runtime"
        self.fake_bin = self.root / "bin"
        self.fake_bin.mkdir()
        self.log = self.root / "cargo.log"
        self.write_fake_cargo()
        self.env = {
            **os.environ,
            "XDG_RUNTIME_DIR": str(self.runtime),
            "HYDRO_BUILD_SLOTS": "1",
            "FAKE_CARGO_LOG": str(self.log),
            "PATH": os.pathsep.join(
                [str(SHIM.parent), str(self.fake_bin), "/usr/local/bin", "/usr/bin", "/bin"]
            ),
        }
        for key in ("HYDRO_ORCH_LANE", "HYDRO_ORCH_TASK", "FAKE_CARGO_SLEEP"):
            self.env.pop(key, None)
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

    def write_fake_cargo(self):
        """Write a fake cargo that logs argv and can sleep or fail."""
        path = self.fake_bin / "cargo"
        path.write_text(
            "#!/bin/sh\n"
            'printf "%s\\n" "$*" >> "${FAKE_CARGO_LOG:-/dev/null}"\n'
            'if [ -n "${FAKE_CARGO_SLEEP:-}" ]; then sleep "$FAKE_CARGO_SLEEP"; fi\n'
            'exit "${FAKE_CARGO_EXIT:-0}"\n',
            encoding="utf-8",
        )
        path.chmod(0o755)
        return path

    def run_shim(self, *args, extra_env=None, timeout=60):
        """Run the shim with the fixture environment."""
        env = dict(self.env)
        if extra_env:
            env.update(extra_env)
        return subprocess.run(
            [str(SHIM), *args],
            cwd=str(self.root),
            env=env,
            capture_output=True,
            text=True,
            timeout=timeout,
        )

    def start_shim(self, *args, extra_env=None, stderr=None):
        """Start the shim in the background and guarantee cleanup."""
        env = dict(self.env)
        if extra_env:
            env.update(extra_env)
        proc = subprocess.Popen(
            [str(SHIM), *args],
            cwd=str(self.root),
            env=env,
            stdout=subprocess.DEVNULL,
            stderr=stderr if stderr is not None else subprocess.DEVNULL,
        )
        self.addCleanup(self._reap, proc)
        return proc

    @staticmethod
    def _reap(proc):
        """Kill and collect a background process if it is still alive."""
        if proc.poll() is None:
            proc.kill()
        try:
            proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            pass
        if proc.stdout is not None:
            proc.stdout.close()

    def slots_dir(self):
        """Return the slots directory of the temporary runtime."""
        return self.runtime / "hydro-orch" / "slots"

    def board_file(self):
        """Return the board file of the temporary runtime."""
        return self.runtime / "hydro-orch" / "board.jsonl"

    def holder_file(self, index=0):
        """Return one slot holder sidecar path."""
        return self.slots_dir() / f"{index}.holder.json"

    def wait_holder(self, proc, timeout=WAIT_LIMIT):
        """Wait until the background shim holds slot 0."""
        held = wait_for(lambda: self.holder_file().is_file(), timeout)
        self.assertTrue(held, "holder sidecar was not written")
        return json.loads(self.holder_file().read_text(encoding="utf-8"))

    def wait_message(self, path, needle, timeout=WAIT_LIMIT):
        """Wait until path contains needle and return its text."""
        wait_for(
            lambda: path.is_file() and needle in path.read_text(errors="replace"),
            timeout,
        )
        text = path.read_text(errors="replace") if path.is_file() else ""
        self.assertIn(needle, text)
        return text


class ShimTests(CoordFixture):
    """The cargo shim queues heavy commands and passes light ones through."""

    def test_light_commands_pass_through_without_a_slot(self):
        for args in (("metadata",), ("--version",), ("fmt", "--all")):
            with self.subTest(args=args):
                proc = self.run_shim(*args)
                self.assertEqual(proc.returncode, 0, proc.stderr)
                self.assertIn(" ".join(args), self.log.read_text(encoding="utf-8"))
        self.assertFalse((self.runtime / "hydro-orch").exists())

    def test_heavy_commands_take_and_release_a_slot(self):
        proc = self.run_shim("build", "--release")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("build --release", self.log.read_text(encoding="utf-8"))
        self.assertFalse(self.holder_file().exists())
        board = self.board_file().read_text(encoding="utf-8")
        self.assertIn("build started: cargo build --release", board)
        self.assertIn("build finished: cargo build --release (exit 0", board)
        self.assertIn("build started", board)
        self.assertEqual(self.slots_dir().stat().st_mode & 0o777, 0o700)
        self.assertEqual(
            (self.slots_dir() / "0.lock").stat().st_mode & 0o777, 0o600
        )

    def test_toolchain_prefix_is_still_heavy(self):
        proc = self.run_shim("+nightly", "test")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("+nightly test", self.log.read_text(encoding="utf-8"))
        self.assertTrue(self.board_file().is_file())

    def test_exit_code_is_forwarded(self):
        proc = self.run_shim("check", extra_env={"FAKE_CARGO_EXIT": "7"})
        self.assertEqual(proc.returncode, 7)

    def test_waiting_message_names_the_holder(self):
        holder = self.start_shim(
            "build",
            extra_env={
                "FAKE_CARGO_SLEEP": "30",
                "HYDRO_ORCH_LANE": "lane/2",
                "HYDRO_ORCH_TASK": "C3d",
            },
        )
        record = self.wait_holder(holder)
        self.assertEqual(record["pid"], holder.pid)
        self.assertEqual(record["task"], "C3d")
        self.assertEqual(record["lane"], "lane/2")
        self.assertEqual(record["command"][0], "cargo")
        self.assertTrue(record["cwd"])
        self.assertIn("started_at", record)
        err_path = self.root / "waiter.err"
        with err_path.open("w", encoding="utf-8") as err:
            waiter = self.start_shim("clippy", "--workspace", stderr=err)
            text = self.wait_message(err_path, "waiting for a build slot")
        self.assertIn("cargo: waiting for a build slot", text)
        self.assertIn("held by lane/2 task C3d: cargo build", text)
        holder.terminate()
        holder.wait(timeout=20)
        self.assertEqual(waiter.wait(timeout=30), 0)
        self.assertFalse(self.holder_file().exists())

    def test_wait_message_repeats_on_its_interval(self):
        holder = self.start_shim("build", extra_env={"FAKE_CARGO_SLEEP": "30"})
        self.wait_holder(holder)
        stream = io.StringIO()
        result = {}

        def worker():
            result["slot"] = coord.acquire_slot(
                coord.holder_record(["cargo", "build"]),
                stream=stream,
                wait_seconds=0.2,
            )

        thread = threading.Thread(target=worker, daemon=True)
        thread.start()
        self.assertTrue(
            wait_for(
                lambda: stream.getvalue().count("waiting for a build slot") >= 2,
                10,
            ),
            stream.getvalue(),
        )
        holder.terminate()
        holder.wait(timeout=20)
        thread.join(timeout=20)
        self.assertFalse(thread.is_alive())
        result["slot"].release()

    def test_waiting_is_interruptible(self):
        holder = self.start_shim(
            "build", extra_env={"FAKE_CARGO_SLEEP": "30"}
        )
        self.wait_holder(holder)
        err_path = self.root / "waiter.err"
        with err_path.open("w", encoding="utf-8") as err:
            waiter = self.start_shim("test", stderr=err)
            self.wait_message(err_path, "waiting for a build slot")
        waiter.send_signal(signal.SIGINT)
        self.assertEqual(waiter.wait(timeout=20), 130)

        def waiter_gone():
            return not any(
                entry.get("pid") == waiter.pid for entry in coord.read_waiters()
            )

        self.assertTrue(wait_for(waiter_gone, 10))
        holder.terminate()
        holder.wait(timeout=20)

    def test_crashed_holder_frees_the_slot(self):
        code = "\n".join(
            [
                "import sys, time",
                f"sys.path.insert(0, {str(ORCH_DIR)!r})",
                "from orchlib import coord",
                "slot = coord.acquire_slot(",
                "    coord.holder_record(['cargo', 'build'], lane='lane/9', task='X'))",
                "print('held', flush=True)",
                "time.sleep(120)",
            ]
        )
        proc = subprocess.Popen(
            [sys.executable, "-c", code],
            cwd=str(self.root),
            env=self.env,
            stdout=subprocess.PIPE,
            text=True,
        )
        self.addCleanup(self._reap, proc)
        self.assertEqual(proc.stdout.readline().strip(), "held")
        os.kill(proc.pid, signal.SIGKILL)
        proc.wait(timeout=10)
        started = time.monotonic()
        slot = coord.acquire_slot(
            coord.holder_record(["cargo", "check"]), wait_seconds=1
        )
        try:
            self.assertLess(time.monotonic() - started, 5.0)
        finally:
            slot.release()
        proc_check = self.run_shim("build", timeout=20)
        self.assertEqual(proc_check.returncode, 0, proc_check.stderr)


class BoardTests(CoordFixture):
    """The board appends JSONL entries and rotates at its size bound."""

    def test_say_and_board_commands_use_env_lane_and_task(self):
        env = dict(self.env)
        env.update({"HYDRO_ORCH_LANE": "lane/1", "HYDRO_ORCH_TASK": "T5"})
        said = subprocess.run(
            [
                sys.executable,
                str(ORCH),
                "say",
                "changed shared crate X API",
                "--kind",
                "warn",
            ],
            cwd=str(self.root),
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(said.returncode, 0, said.stderr)
        entries = [
            json.loads(line)
            for line in self.board_file().read_text(encoding="utf-8").splitlines()
        ]
        self.assertEqual(entries[-1]["lane"], "lane/1")
        self.assertEqual(entries[-1]["task"], "T5")
        self.assertEqual(entries[-1]["kind"], "warn")
        self.assertEqual(entries[-1]["text"], "changed shared crate X API")
        board = subprocess.run(
            [sys.executable, str(ORCH), "board"],
            cwd=str(self.root),
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(board.returncode, 0, board.stderr)
        self.assertIn("changed shared crate X API", board.stdout)
        self.assertIn("[warn", board.stdout)
        self.assertIn("slot 0: free", board.stdout)
        slots = subprocess.run(
            [sys.executable, str(ORCH), "slots"],
            cwd=str(self.root),
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(slots.returncode, 0, slots.stderr)
        self.assertIn("slot 0: free", slots.stdout)
        self.assertIn("waiters: none", slots.stdout)

    def test_board_rotation_bounds_the_file(self):
        with mock.patch.object(coord, "BOARD_MAX_BYTES", 500):
            for index in range(60):
                coord.append_board("note", f"entry {index:02d} " + "x" * 40)
        rotated = self.board_file().with_name("board.jsonl.1")
        self.assertTrue(rotated.is_file())
        entries = coord.read_board(200)
        self.assertTrue(entries[-1]["text"].startswith("entry 59"))
        self.assertLess(self.board_file().stat().st_size, 800)

    def test_with_slot_runs_the_command_and_posts(self):
        proc = subprocess.run(
            [sys.executable, str(ORCH), "with-slot", "--", "/bin/echo", "inside-slot"],
            cwd=str(self.root),
            env=self.env,
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(proc.stdout.strip(), "inside-slot")
        board = self.board_file().read_text(encoding="utf-8")
        self.assertIn("command started", board)
        self.assertIn("command finished", board)

    def test_read_board_tolerates_bad_lines(self):
        self.board_file().parent.mkdir(parents=True, exist_ok=True)
        self.board_file().write_text(
            '{"kind": "note", "text": "ok"}\nnot json\n{"text": "partial"',
            encoding="utf-8",
        )
        entries = coord.read_board(10)
        self.assertEqual([entry["text"] for entry in entries], ["ok"])


class EnvWiringTests(CoordFixture):
    """Harness and gate children get the shim and the lane/task ids."""

    def test_apply_child_env_prepends_shims_once(self):
        env = coord.apply_child_env({"PATH": f"{coord.shims_dir()}:/usr/bin:/bin"})
        parts = env["PATH"].split(os.pathsep)
        self.assertEqual(Path(parts[0]).resolve(), coord.shims_dir())
        self.assertEqual(parts.count(str(coord.shims_dir())), 1)
        self.assertEqual(env["HYDRO_ORCH_LANE"], "main")
        env = coord.apply_child_env(
            {"PATH": "/usr/bin"}, task="T9", lane="lane/2"
        )
        self.assertEqual(env["HYDRO_ORCH_TASK"], "T9")
        self.assertEqual(env["HYDRO_ORCH_LANE"], "lane/2")
        self.assertTrue(coord.env_uses_shims(env))

    def test_lane_name_from_path_and_env(self):
        with mock.patch.dict(os.environ, {}, clear=False):
            os.environ.pop("HYDRO_ORCH_LANE", None)
            self.assertEqual(
                coord.lane_name(Path("/x/lanes/2/hydro")), "lane/2"
            )
            self.assertEqual(coord.lane_name(Path("/x/hydro")), "main")
            os.environ["HYDRO_ORCH_LANE"] = "lane/7"
            self.assertEqual(coord.lane_name(Path("/x/hydro")), "lane/7")

    def test_stage_env_wires_shims_and_ids(self):
        lane_hydro = self.root / "lanes" / "3" / "hydro"
        lane_hydro.mkdir(parents=True)
        task = make_task("T7")
        env = gate.stage_env("clippy", lane_hydro, None, task)
        parts = env["PATH"].split(os.pathsep)
        self.assertEqual(Path(parts[0]).resolve(), coord.shims_dir())
        self.assertEqual(env["HYDRO_ORCH_TASK"], "T7")
        self.assertEqual(env["HYDRO_ORCH_LANE"], "lane/3")
        override = gate.stage_env("clippy", lane_hydro, {"PATH": "/custom"}, task)
        self.assertEqual(override, {"PATH": "/custom"})
        wrapped = gate.with_slot_command(["uv", "run", "x"])
        self.assertEqual(wrapped[1], str(ORCH))
        self.assertIn("with-slot", wrapped)
        self.assertEqual(wrapped[-3:], ["uv", "run", "x"])

    def test_run_harness_child_gets_shim_and_ids(self):
        repo = self.root / "repo"
        repo.mkdir()
        fake = self.root / "harness-bin"
        fake.mkdir()
        path_out = self.root / "child-path.txt"
        task_out = self.root / "child-task.txt"
        lane_out = self.root / "child-lane.txt"
        script = fake / "omp"
        script.write_text(
            "#!/bin/sh\n"
            'printf "%s\\n" "$PATH" > "$OUT_PATH_FILE"\n'
            'printf "%s\\n" "$HYDRO_ORCH_TASK" > "$OUT_TASK_FILE"\n'
            'printf "%s\\n" "$HYDRO_ORCH_LANE" > "$OUT_LANE_FILE"\n'
            "echo '{\"type\":\"result\",\"usage\":{\"inputTokens\":1}}'\n",
            encoding="utf-8",
        )
        script.chmod(0o755)
        extra = {
            "PATH": str(fake) + os.pathsep + os.environ.get("PATH", ""),
            "OUT_PATH_FILE": str(path_out),
            "OUT_TASK_FILE": str(task_out),
            "OUT_LANE_FILE": str(lane_out),
            "XDG_RUNTIME_DIR": str(self.runtime),
            "HYDRO_ORCH_SCOPE": "off",
        }
        with mock.patch.dict(os.environ, extra):
            run = harness.run_harness(
                make_task("T9"), "prompt", repo, self.root / "state", 0
            )
        self.assertEqual(run.exit_code, 0, run.error)
        child_path = path_out.read_text(encoding="utf-8").strip()
        self.assertEqual(
            Path(child_path.split(os.pathsep)[0]).resolve(), coord.shims_dir()
        )
        self.assertEqual(task_out.read_text(encoding="utf-8").strip(), "T9")
        self.assertEqual(lane_out.read_text(encoding="utf-8").strip(), "main")


if __name__ == "__main__":
    unittest.main()
