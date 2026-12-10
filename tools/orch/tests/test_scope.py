"""Memory-limited systemd scope wrapping of harness runs (fake systemd only)."""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

TESTS_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(TESTS_DIR.parent))
sys.path.insert(0, str(TESTS_DIR))

from helpers import commit_all, env_with_path, init_repo, write_task
from orchlib import harness, scope
from orchlib.task import Task
from rpc_fakes import make_fake_rpc_omp, make_fake_scope

ORCH = TESTS_DIR.parent / "orch.py"


def make_task(minutes: float = 5.0) -> Task:
    """Build a minimal omp task for harness runs."""
    return Task(
        id="T100",
        title="Memory task",
        harness="omp",
        allowed_paths=["allowed.txt"],
        gate=[],
        max_minutes=minutes,
    )


class ScopeUnitTests(unittest.TestCase):
    """Unit naming, limits and the cached probe."""

    def setUp(self) -> None:
        self.addCleanup(scope.reset_probe)

    def test_unit_name_is_sanitized(self) -> None:
        self.assertEqual(
            scope.unit_name("lane/2", "T1", 0), "hydro-orch-lane-2-T1-0"
        )
        self.assertEqual(
            scope.unit_name("main", "T10.a_b", 3), "hydro-orch-main-T10.a_b-3"
        )

    def test_limit_override_env_and_default(self) -> None:
        with mock.patch.dict(os.environ, {}, clear=False):
            os.environ.pop(scope.MEM_ENV, None)
            self.assertEqual(scope.mem_max(), "18G")
        self.assertEqual(scope.mem_max("2G"), "2G")
        with mock.patch.dict(os.environ, {scope.MEM_ENV: "4G"}):
            self.assertEqual(scope.mem_max(), "4G")
            self.assertEqual(scope.mem_max("1G"), "1G")
        with mock.patch.dict(os.environ, {scope.MEM_ENV: ""}):
            self.assertEqual(scope.mem_max(), "18G")

    def test_off_and_on_short_circuit_the_probe(self) -> None:
        with mock.patch.dict(os.environ, {scope.SCOPE_ENV: "off"}):
            self.assertFalse(scope.available())
        with mock.patch.dict(os.environ, {scope.SCOPE_ENV: "on"}):
            self.assertTrue(scope.available())

    def test_probe_runs_once_and_is_cached(self) -> None:
        holder = tempfile.TemporaryDirectory(prefix="orch-scope-probe-")
        self.addCleanup(holder.cleanup)
        root = Path(holder.name)
        bin_dir = make_fake_scope(root / "bin")
        log = root / "scope.log"
        env = {
            "PATH": str(bin_dir) + os.pathsep + os.environ.get("PATH", ""),
            "FAKE_SCOPE_LOG": str(log),
        }
        env.pop(scope.SCOPE_ENV, None)
        with mock.patch.dict(os.environ, env):
            os.environ.pop(scope.SCOPE_ENV, None)
            self.assertTrue(scope.available())
            self.assertTrue(scope.available())
        calls = [
            line
            for line in log.read_text(encoding="utf-8").splitlines()
            if "systemd-run" in line
        ]
        self.assertEqual(len(calls), 1)
        self.assertIn("MemoryMax=1G", calls[0])
        self.assertIn("true", calls[0])


class WrappedHarnessTests(unittest.TestCase):
    """run_harness wraps the harness and records the scope result."""

    def setUp(self) -> None:
        holder = tempfile.TemporaryDirectory(prefix="orch-scope-")
        self.addCleanup(holder.cleanup)
        self.root = Path(holder.name)
        self.repo = self.root / "repo"
        self.repo.mkdir()
        self.bin = self.root / "bin"
        make_fake_rpc_omp(self.bin)
        make_fake_scope(self.bin)
        self.command_log = self.root / "commands.jsonl"
        self.scope_log = self.root / "scope.log"
        scope.reset_probe()
        self.addCleanup(scope.reset_probe)
        self.environment = {
            "HYDRO_ORCH_SCOPE": "on",
            "HYDRO_AGENT_MEM_MAX": "",
            "FAKE_SCOPE_LOG": str(self.scope_log),
            "PATH": str(self.bin) + os.pathsep + os.environ.get("PATH", ""),
        }
        patcher = mock.patch.dict(os.environ, self.environment)
        patcher.start()
        self.addCleanup(patcher.stop)

    def run_harness(self, mode: str = "immediate", mem_max=None, minutes: float = 5.0):
        """Run the fake harness inside the fake scope."""
        env = os.environ.copy()
        env["PATH"] = str(self.bin) + os.pathsep + env.get("PATH", "")
        env["FAKE_OMP_LOG"] = str(self.command_log)
        env["FAKE_OMP_MODE"] = mode
        env["FAKE_OMP_PID_FILE"] = str(self.root / "omp.pid")
        return harness.run_harness(
            make_task(minutes),
            "the prompt",
            self.repo,
            self.root / "state",
            0,
            env=env,
            mem_max=mem_max,
        )

    def scope_lines(self) -> list[str]:
        """Return the fake scope's recorded calls."""
        try:
            return self.scope_log.read_text(encoding="utf-8").splitlines()
        except OSError:
            return []

    def test_run_is_wrapped_with_the_default_limit(self) -> None:
        run = self.run_harness()
        self.assertEqual(run.exit_code, 0, run.error)
        lines = self.scope_lines()
        runs = [line for line in lines if line.startswith("systemd-run ")]
        self.assertTrue(runs)
        self.assertIn("MemoryMax=18G", runs[0])
        self.assertIn("MemorySwapMax=0", runs[0])
        self.assertIn("--unit hydro-orch-main-T100-0", runs[0])
        self.assertIn("-- omp --mode rpc", runs[0])
        self.assertFalse(run.oom_killed)

    def test_mem_max_env_and_argument(self) -> None:
        with mock.patch.dict(os.environ, {"HYDRO_AGENT_MEM_MAX": "4G"}):
            self.run_harness()
        self.assertIn("MemoryMax=4G", self.scope_lines()[-3])
        self.scope_log.unlink()
        self.run_harness(mem_max="2G")
        self.assertIn("MemoryMax=2G", self.scope_lines()[-3])

    def test_oom_kill_is_recorded(self) -> None:
        with mock.patch.dict(os.environ, {"FAKE_SCOPE_RESULT": "oom-kill"}):
            run = self.run_harness()
        self.assertTrue(run.oom_killed)
        self.assertTrue(
            any("show hydro-orch-main-T100-0.scope" in line for line in self.scope_lines())
        )

    def test_timeout_stops_the_scope(self) -> None:
        run = self.run_harness(mode="hang", minutes=0.02)
        self.assertTrue(run.timed_out)
        stopped = [line for line in self.scope_lines() if "stop" in line]
        self.assertTrue(
            any("hydro-orch-main-T100-0.scope" in line for line in stopped)
        )
        pid = int((self.root / "omp.pid").read_text(encoding="utf-8"))
        with self.assertRaises(ProcessLookupError):
            os.kill(pid, 0)


class UnwrappedHarnessTests(unittest.TestCase):
    """Without usable user scopes the harness still runs, with a warning."""

    def setUp(self) -> None:
        holder = tempfile.TemporaryDirectory(prefix="orch-noscope-")
        self.addCleanup(holder.cleanup)
        self.root = Path(holder.name)
        self.repo = self.root / "repo"
        self.repo.mkdir()
        self.bin = self.root / "bin"
        make_fake_rpc_omp(self.bin)
        self.scope_log = self.root / "scope.log"
        patcher = mock.patch.dict(os.environ, {"HYDRO_ORCH_SCOPE": "off"})
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_fallback_warns_and_records_no_oom(self) -> None:
        env = os.environ.copy()
        env["PATH"] = str(self.bin)
        env["FAKE_OMP_MODE"] = "immediate"
        run = harness.run_harness(
            make_task(), "the prompt", self.repo, self.root / "state", 0, env=env
        )
        self.assertEqual(run.exit_code, 0, run.error)
        self.assertIsNone(run.oom_killed)
        err = Path(run.stderr).read_text(encoding="utf-8")
        self.assertIn("warning: systemd user scopes unavailable", err)
        self.assertIn("HYDRO_AGENT_MEM_MAX=18G", err)
        self.assertIn("not enforced", err)
        self.assertFalse(self.scope_log.exists())


class DispatcherScopeWiringTests(unittest.TestCase):
    """A full dispatcher run passes --mem-max through and records oom_killed."""

    def test_run_records_mem_limit_and_oom(self) -> None:
        holder = tempfile.TemporaryDirectory(prefix="orch-scope-e2e-")
        self.addCleanup(holder.cleanup)
        root = Path(holder.name)
        repo = root / "repo"
        repo.mkdir()
        init_repo(repo)
        write_task(repo, task_id="T100", harness="omp", gate="[]")
        commit_all(repo, "task")
        bin_dir = root / "bin"
        make_fake_rpc_omp(bin_dir)
        make_fake_scope(bin_dir)
        scope_log = root / "scope.log"
        env = env_with_path(bin_dir)
        env.update(
            {
                "HYDRO_ORCH_SCOPE": "on",
                "FAKE_SCOPE_LOG": str(scope_log),
                "FAKE_SCOPE_RESULT": "oom-kill",
                "FAKE_OMP_MODE": "immediate",
                "FAKE_OMP_EDIT": str(repo / "allowed.txt"),
            }
        )
        proc = subprocess.run(
            [sys.executable, str(ORCH), "run", "task.md", "--mem-max", "2G"],
            cwd=str(repo),
            env=env,
            capture_output=True,
            text=True,
            timeout=120,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)
        result = json.loads(
            (repo / ".hydro" / "orch" / "T100" / "result.json").read_text(
                encoding="utf-8"
            )
        )
        self.assertEqual(result["status"], "green")
        self.assertTrue(result["harness_runs"][0]["oom_killed"])
        lines = scope_log.read_text(encoding="utf-8")
        self.assertIn("MemoryMax=2G", lines)
        self.assertIn("--unit hydro-orch-main-T100-0", lines)
        self.assertIn("stop hydro-orch-main-T100-0.scope", lines)


if __name__ == "__main__":
    unittest.main()
