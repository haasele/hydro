"""Tests for the --repo option and the one-writer run lock."""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

TESTS_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(TESTS_DIR.parent))
sys.path.insert(0, str(TESTS_DIR))

from helpers import env_with_path, git, init_repo, make_fake_harness, write_task

ORCH = TESTS_DIR.parent / "orch.py"


def run_cli(args, cwd, env):
    """Run the orch CLI and return the completed process."""
    return subprocess.run(
        [sys.executable, str(ORCH), *args],
        cwd=str(cwd),
        env=env,
        capture_output=True,
        text=True,
        timeout=120,
    )


class RepoOptionTests(unittest.TestCase):
    """--repo targets a repository other than the process working directory."""

    def test_gate_and_guards_run_in_the_target_repo(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            repo = root / "repo"
            repo.mkdir()
            init_repo(repo)
            write_task(repo, task_id="T100", harness="omp", gate='["fmt"]')
            git(repo, "add", "-A")
            git(repo, "commit", "-m", "task")
            base = git(repo, "rev-parse", "HEAD")
            (repo / "allowed.txt").write_text("base\nchanged\n", encoding="utf-8")
            elsewhere = root / "elsewhere"
            elsewhere.mkdir()
            bin_dir = root / "bin"
            bin_dir.mkdir()
            cargo = bin_dir / "cargo"
            cargo.write_text("#!/bin/sh\necho fake-cargo \"$@\"\n", encoding="utf-8")
            cargo.chmod(0o755)
            task_file = str(repo / "task.md")
            guards = run_cli(
                ["guards", "--repo", str(repo), "--base", base, "--task", task_file],
                elsewhere,
                env_with_path(bin_dir),
            )
            self.assertEqual(guards.returncode, 0, guards.stderr)
            self.assertIn("guards: clean", guards.stdout)
            gate = run_cli(
                ["gate", "--repo", str(repo), "--task", task_file],
                elsewhere,
                env_with_path(bin_dir),
            )
            self.assertEqual(gate.returncode, 0, gate.stderr + gate.stdout)
            self.assertIn("fmt: pass", gate.stdout)
            missing = run_cli(
                ["guards", "--repo", str(root / "nowhere"), "--base", base, "--task", task_file],
                elsewhere,
                env_with_path(bin_dir),
            )
            self.assertEqual(missing.returncode, 2)
            self.assertIn("not inside a git repository", missing.stderr)

    def test_run_starts_the_harness_in_the_target_repo(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            repo = root / "repo"
            repo.mkdir()
            init_repo(repo)
            write_task(repo, task_id="T100", harness="omp", gate="[]")
            git(repo, "add", "-A")
            git(repo, "commit", "-m", "task")
            fake_dir = root / "bin"
            make_fake_harness(fake_dir)
            elsewhere = root / "elsewhere"
            elsewhere.mkdir()
            proc = run_cli(
                ["run", "--repo", str(repo), str(repo / "task.md")],
                elsewhere,
                env_with_path(fake_dir),
            )
            self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)
            result = json.loads(
                (repo / ".hydro" / "orch" / "T100" / "result.json").read_text(encoding="utf-8")
            )
            self.assertEqual(result["status"], "green")
            # The harness ran with cwd = repo: it wrote allowed.txt there and
            # the branch was created in that repository.
            self.assertIn("agent-output", git(repo, "show", "orch/T100:allowed.txt"))
            self.assertFalse((elsewhere / "allowed.txt").exists())
            self.assertFalse((elsewhere / ".hydro").exists())
            self.assertTrue((repo / ".hydro" / "orch" / "ledger.jsonl").is_file())


class LockTests(unittest.TestCase):
    """The LOCK file admits one live run per worktree."""

    def setUp(self) -> None:
        holder = tempfile.TemporaryDirectory(prefix="orch-lock-")
        self.addCleanup(holder.cleanup)
        self.root = Path(holder.name)
        self.repo = self.root / "repo"
        self.repo.mkdir()
        init_repo(self.repo)
        write_task(self.repo, task_id="T100", harness="omp", gate="[]")
        git(self.repo, "add", "-A")
        git(self.repo, "commit", "-m", "task")
        self.fake_dir = self.root / "bin"
        self.lock = self.repo / ".hydro" / "orch" / "LOCK"

    def run_repo(self, *args):
        """Run the orch CLI with --repo against the test repository."""
        return run_cli(
            [*args, "--repo", str(self.repo)],
            self.root,
            env_with_path(self.fake_dir),
        )

    def test_live_lock_refuses_the_run(self):
        make_fake_harness(self.fake_dir)
        self.lock.parent.mkdir(parents=True)
        self.lock.write_text(f"pid: {os.getpid()}\ntask: T999\n", encoding="utf-8")
        proc = self.run_repo("run", str(self.repo / "task.md"))
        self.assertEqual(proc.returncode, 2)
        self.assertIn("held by another run", proc.stderr)
        self.assertIn("pid", proc.stderr)
        self.assertIn("T999", proc.stderr)
        self.assertFalse((self.repo / ".hydro" / "orch" / "T100" / "result.json").exists())
        self.assertTrue(self.lock.is_file())

    def test_stale_lock_is_replaced_and_removed(self):
        make_fake_harness(self.fake_dir)
        self.lock.parent.mkdir(parents=True)
        self.lock.write_text("pid: 999999999\ntask: T999\n", encoding="utf-8")
        proc = self.run_repo("run", str(self.repo / "task.md"))
        self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)
        self.assertFalse(self.lock.exists())
        result = json.loads(
            (self.repo / ".hydro" / "orch" / "T100" / "result.json").read_text(encoding="utf-8")
        )
        self.assertEqual(result["status"], "green")

    def test_lock_is_removed_after_a_failed_run(self):
        self.fake_dir.mkdir()
        script = self.fake_dir / "omp"
        script.write_text(
            "#!/bin/sh\necho 'agent-output' >> AGENTS.md\nexit 0\n", encoding="utf-8"
        )
        script.chmod(0o755)
        proc = self.run_repo("run", str(self.repo / "task.md"))
        self.assertEqual(proc.returncode, 1, proc.stderr + proc.stdout)
        result = json.loads(
            (self.repo / ".hydro" / "orch" / "T100" / "result.json").read_text(encoding="utf-8")
        )
        self.assertEqual(result["status"], "rejected")
        self.assertFalse(self.lock.exists())

    def test_dry_run_takes_no_lock(self):
        make_fake_harness(self.fake_dir)
        proc = self.run_repo("run", str(self.repo / "task.md"), "--dry-run")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertFalse(self.lock.exists())


class LockModuleTests(unittest.TestCase):
    """The lock helpers report holders and stale files correctly."""

    def setUp(self) -> None:
        sys.path.insert(0, str(TESTS_DIR.parent))
        from orchlib import lock

        self.lock = lock
        holder = tempfile.TemporaryDirectory(prefix="orch-lockmod-")
        self.addCleanup(holder.cleanup)
        self.root = Path(holder.name)

    def test_acquire_and_release_round_trip(self):
        path = self.lock.acquire(self.root, "T1")
        self.assertTrue(path.is_file())
        holder = self.lock.lock_holder(path)
        self.assertEqual(holder["pid"], os.getpid())
        self.assertEqual(holder["task"], "T1")
        self.lock.release(path)
        self.assertFalse(path.exists())

    def test_live_holder_blocks_acquire(self):
        path = self.lock.lock_path(self.root)
        path.parent.mkdir(parents=True)
        path.write_text(f"pid: {os.getpid()}\ntask: T2\n", encoding="utf-8")
        with self.assertRaises(self.lock.LockError):
            self.lock.acquire(self.root, "T3")

    def test_dead_pid_is_stale(self):
        path = self.lock.lock_path(self.root)
        path.parent.mkdir(parents=True)
        path.write_text("pid: 999999999\ntask: T2\n", encoding="utf-8")
        self.assertIsNone(self.lock.lock_holder(path))
        acquired = self.lock.acquire(self.root, "T3")
        holder = self.lock.read_lock(acquired)
        self.assertEqual(holder["task"], "T3")

    def test_unreadable_lock_is_stale(self):
        path = self.lock.lock_path(self.root)
        path.parent.mkdir(parents=True)
        path.write_text("garbage without a pid\n", encoding="utf-8")
        self.assertIsNone(self.lock.lock_holder(path))
        self.assertTrue(self.lock.acquire(self.root, "T4").is_file())

    def test_release_ignores_a_foreign_lock(self):
        path = self.lock.lock_path(self.root)
        path.parent.mkdir(parents=True)
        path.write_text("pid: 999999999\ntask: other\n", encoding="utf-8")
        self.lock.release(path)
        self.assertTrue(path.exists())


if __name__ == "__main__":
    unittest.main()
