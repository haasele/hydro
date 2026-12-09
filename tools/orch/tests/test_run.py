"""End-to-end tests for run --dry-run and fake harness runs."""

from __future__ import annotations

import json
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


def read_result(repo, task_id="T100"):
    """Load result.json for a task."""
    path = repo / ".hydro" / "orch" / task_id / "result.json"
    return json.loads(path.read_text(encoding="utf-8"))


class DryRunTests(unittest.TestCase):
    """Dry runs print a command but must not start a harness."""

    def test_dry_run_prints_command_without_changes(self):
        """Test dry run prints command without changes."""
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "repo"
            repo.mkdir()
            init_repo(repo)
            write_task(repo, task_id="T100", harness="omp")
            fake_dir = Path(tmp) / "bin"
            make_fake_harness(fake_dir, body='echo ran > harness-ran.txt')
            proc = run_cli(["run", "task.md", "--dry-run"], repo, env_with_path(fake_dir))
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertIn("command:", proc.stdout)
            self.assertIn("omp", proc.stdout)
            self.assertIn("orchestrate", proc.stdout)
            self.assertFalse((repo / "harness-ran.txt").exists())
            branch = git(repo, "rev-parse", "--verify", "refs/heads/orch/T100", check=False)
            self.assertEqual(branch, "")
            self.assertFalse((repo / ".hydro" / "orch" / "T100" / "result.json").exists())


class FakeHarnessRunTests(unittest.TestCase):
    """Run the full algorithm with a fake harness binary."""

    def test_green_run_commits_on_branch(self):
        """Test green run commits on branch."""
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "repo"
            repo.mkdir()
            init_repo(repo)
            write_task(repo, task_id="T100", harness="omp", gate="[]")
            git(repo, "add", "-A")
            git(repo, "commit", "-m", "task")
            base = git(repo, "rev-parse", "HEAD")
            fake_dir = Path(tmp) / "bin"
            make_fake_harness(fake_dir)
            proc = run_cli(["run", "task.md"], repo, env_with_path(fake_dir))
            self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)
            result = read_result(repo)
            self.assertEqual(result["status"], "green")
            self.assertEqual(result["base"], base)
            self.assertEqual(result["rounds"], 0)
            self.assertEqual(result["harness_exit"], 0)
            self.assertAlmostEqual(result["cost_usd"], 0.02)
            self.assertEqual(result["tokens"]["total"], 15)
            self.assertEqual(result["stages"], [])
            self.assertEqual(git(repo, "rev-parse", "--abbrev-ref", "HEAD"), "main")
            git(repo, "rev-parse", "--verify", "refs/heads/orch/T100")
            self.assertEqual(git(repo, "log", "-1", "--format=%s", "orch/T100"), "orch(T100): Fake task")
            self.assertIn("agent-output", git(repo, "show", "orch/T100:allowed.txt"))
            committed = git(repo, "show", "--name-only", "--format=", "orch/T100")
            self.assertNotIn(".hydro", committed)
            ledger_path = repo / ".hydro" / "orch" / "ledger.jsonl"
            entries = [json.loads(line) for line in ledger_path.read_text(encoding="utf-8").splitlines()]
            self.assertEqual(len(entries), 1)
            self.assertEqual(entries[0]["status"], "green")
            listed = run_cli(["ledger", "--last", "5"], repo, env_with_path(fake_dir))
            self.assertEqual(listed.returncode, 0, listed.stderr)
            self.assertIn("T100", listed.stdout)
            self.assertIn("green", listed.stdout)

    def test_green_run_with_merge_fast_forwards(self):
        """Test that --merge fast-forwards the original branch."""
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "repo"
            repo.mkdir()
            init_repo(repo)
            write_task(repo, task_id="T100", harness="omp", gate="[]")
            git(repo, "add", "-A")
            git(repo, "commit", "-m", "task")
            fake_dir = Path(tmp) / "bin"
            make_fake_harness(fake_dir)
            proc = run_cli(["run", "task.md", "--merge"], repo, env_with_path(fake_dir))
            self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)
            result = read_result(repo)
            self.assertEqual(result["status"], "green")
            self.assertEqual(git(repo, "rev-parse", "--abbrev-ref", "HEAD"), "main")
            self.assertEqual(git(repo, "rev-parse", "main"), git(repo, "rev-parse", "orch/T100"))
            self.assertIn("agent-output", (repo / "allowed.txt").read_text(encoding="utf-8"))

    def test_failed_gate_uses_fix_rounds_then_red(self):
        """Test fix rounds are used and the verdict becomes red."""
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "repo"
            repo.mkdir()
            init_repo(repo)
            script = repo / "scripts" / "verify.sh"
            script.parent.mkdir()
            script.write_text("#!/bin/sh\necho still failing\nexit 1\n", encoding="utf-8")
            script.chmod(0o755)
            write_task(repo, task_id="T100", harness="omp", gate='["compat"]')
            git(repo, "add", "-A")
            git(repo, "commit", "-m", "task")
            fake_dir = Path(tmp) / "bin"
            make_fake_harness(fake_dir)
            proc = run_cli(["run", "task.md"], repo, env_with_path(fake_dir))
            self.assertEqual(proc.returncode, 1, proc.stderr + proc.stdout)
            result = read_result(repo)
            self.assertEqual(result["status"], "red")
            self.assertEqual(result["rounds"], 2)
            self.assertEqual(len(result["harness_runs"]), 3)
            self.assertEqual(result["stages"][0]["stage"], "compat")
            self.assertEqual(result["stages"][0]["status"], "fail")
            fix_prompt = (repo / ".hydro" / "orch" / "T100" / "prompt-fix1.txt").read_text(
                encoding="utf-8"
            )
            self.assertIn("Last 120 lines", fix_prompt)
            self.assertIn("'compat'", fix_prompt)
            self.assertEqual(git(repo, "rev-parse", "--abbrev-ref", "HEAD"), "main")
            self.assertEqual(git(repo, "log", "-1", "--format=%s", "orch/T100"), "wip(T100): red")

    def test_forbidden_edit_is_rejected(self):
        """Test forbidden edit is rejected."""
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "repo"
            repo.mkdir()
            init_repo(repo)
            write_task(repo, task_id="T100", harness="omp", gate="[]")
            git(repo, "add", "-A")
            git(repo, "commit", "-m", "task")
            fake_dir = Path(tmp) / "bin"
            make_fake_harness(fake_dir, body='echo "agent-output" >> AGENTS.md')
            proc = run_cli(["run", "task.md"], repo, env_with_path(fake_dir))
            self.assertEqual(proc.returncode, 1, proc.stderr + proc.stdout)
            result = read_result(repo)
            self.assertEqual(result["status"], "rejected")
            rules = {violation["rule"] for violation in result["guard_violations"]}
            self.assertIn("forbidden_path", rules)
            self.assertIn("outside_allowed_paths", rules)
            self.assertEqual(git(repo, "rev-parse", "--abbrev-ref", "HEAD"), "main")
            self.assertEqual((repo / "AGENTS.md").read_text(encoding="utf-8"), "agents\n")
            git(repo, "rev-parse", "--verify", "refs/heads/orch/T100")
            self.assertEqual(git(repo, "log", "-1", "--format=%s", "orch/T100"), "wip(T100): rejected")
            self.assertIn("agent-output", git(repo, "show", "orch/T100:AGENTS.md"))


if __name__ == "__main__":
    unittest.main()
