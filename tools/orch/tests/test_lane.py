"""Tests for parallel lane worktrees and lane-scoped dispatcher runs."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

TESTS_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(TESTS_DIR.parent))
sys.path.insert(0, str(TESTS_DIR))

from helpers import (
    env_with_path,
    git,
    init_repo,
    make_fake_harness,
    write_task,
)
from orchlib import lane as la
from orchlib.gate import run_stage
from orchlib.task import Task

ORCH = TESTS_DIR.parent / "orch.py"


def run_cli(args, cwd, env=None):
    """Run the orch CLI and return the completed process."""
    return subprocess.run(
        [sys.executable, str(ORCH), *args],
        cwd=str(cwd),
        env=env,
        capture_output=True,
        text=True,
        timeout=120,
    )


def init_tea(root):
    """Create a minimal Tea git repository."""
    root.mkdir()
    git(root, "init", "-b", "main")
    git(root, "config", "user.email", "orch@example.com")
    git(root, "config", "user.name", "Orch Tests")
    (root / ".gitignore").write_text("target/\n.hydro/\n", encoding="utf-8")
    (root / "Cargo.toml").write_text('[package]\nname = "tea"\n', encoding="utf-8")
    (root / "README.md").write_text("tea\n", encoding="utf-8")
    git(root, "add", "-A")
    git(root, "commit", "-m", "init")


class LaneFixture(unittest.TestCase):
    """Canonical hydro + tea siblings with a seeded .hydro cache."""

    def setUp(self):
        holder = tempfile.TemporaryDirectory(prefix="orch-lane-")
        self.addCleanup(holder.cleanup)
        self.root = Path(holder.name)
        self.hydro = self.root / "hydro"
        self.hydro.mkdir()
        init_repo(self.hydro)
        self.tea = self.root / "tea"
        init_tea(self.tea)
        cpython = self.hydro / ".hydro" / "cpython" / "Python-3.14.9"
        cpython.mkdir(parents=True)
        (cpython / "marker.txt").write_text("cache\n", encoding="utf-8")
        official = self.hydro / ".hydro" / "official"
        official.mkdir(parents=True)
        (official / "oracle-cache.json").write_text(
            '{"entries": {}}\n', encoding="utf-8"
        )
        orch = self.hydro / ".hydro" / "orch"
        orch.mkdir(parents=True)
        (orch / "probe.json").write_text('{"cmd_effort": "max"}\n', encoding="utf-8")

    def create_lane(self, number="1"):
        """Create a lane through the library and return it."""
        return la.create(self.hydro, number)


class CreateTests(LaneFixture):
    """lane create builds both worktrees and seeds the lane state."""

    def test_create_builds_sibling_worktrees_and_seeds_state(self):
        lane = self.create_lane("1")
        self.assertTrue(lane.hydro.is_dir())
        self.assertTrue(lane.tea.is_dir())
        self.assertEqual(git(lane.hydro, "rev-parse", "--abbrev-ref", "HEAD"), "lane/1")
        self.assertEqual(git(lane.tea, "rev-parse", "--abbrev-ref", "HEAD"), "lane/1")
        self.assertEqual(
            git(lane.hydro, "rev-parse", "HEAD"),
            git(self.hydro, "rev-parse", "main"),
        )
        self.assertEqual(
            git(lane.tea, "rev-parse", "HEAD"), git(self.tea, "rev-parse", "HEAD")
        )
        link = lane.hydro / ".hydro" / "cpython"
        self.assertTrue(link.is_symlink())
        self.assertEqual(
            link.resolve(), (self.hydro / ".hydro" / "cpython").resolve()
        )
        self.assertEqual(
            (lane.hydro / ".hydro" / "official" / "oracle-cache.json").read_text(
                encoding="utf-8"
            ),
            '{"entries": {}}\n',
        )
        self.assertEqual(
            (lane.hydro / ".hydro" / "orch" / "probe.json").read_text(
                encoding="utf-8"
            ),
            '{"cmd_effort": "max"}\n',
        )

    def test_create_refuses_an_existing_lane(self):
        self.create_lane("1")
        with self.assertRaises(la.LaneError):
            self.create_lane("1")

    def test_create_requires_a_tea_checkout(self):
        shutil.rmtree(self.tea)
        with self.assertRaises(la.LaneError):
            self.create_lane("1")

    def test_create_refuses_an_existing_lane_branch(self):
        git(self.hydro, "branch", "lane/1")
        with self.assertRaises(la.LaneError):
            self.create_lane("1")

    def test_create_rejects_unsafe_names(self):
        for name in ("", "..", "a/b", "-x"):
            with self.assertRaises(la.LaneError):
                la.validate_number(name)

    def test_cli_create_prints_the_lane_hydro_path(self):
        proc = run_cli(
            ["lane", "create", "7", "--repo", str(self.hydro)], self.root
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        expected = (self.root / "lanes" / "7" / "hydro").resolve()
        self.assertEqual(proc.stdout.strip(), str(expected))


class ListTests(LaneFixture):
    """lane list reports branch, dirty and lock state."""

    def test_cli_list_reports_branch_dirty_and_lock(self):
        lane = self.create_lane("1")
        proc = run_cli(["lane", "list", "--repo", str(self.hydro)], self.root)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("lane/1", proc.stdout)
        self.assertIn("free", proc.stdout)
        (lane.hydro / "dirty.txt").write_text("x\n", encoding="utf-8")
        proc = run_cli(["lane", "list", "--repo", str(self.hydro)], self.root)
        self.assertIn("yes", proc.stdout)
        lock = lane.hydro / ".hydro" / "orch" / "LOCK"
        lock.write_text(f"pid: {os.getpid()}\ntask: T9\n", encoding="utf-8")
        proc = run_cli(["lane", "list", "--repo", str(self.hydro)], self.root)
        self.assertIn("T9", proc.stdout)

    def test_cli_list_without_lanes(self):
        proc = run_cli(["lane", "list", "--repo", str(self.hydro)], self.root)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("none", proc.stdout)

    def test_existing_sorts_numeric_lanes(self):
        self.create_lane("10")
        self.create_lane("2")
        numbers = [lane.number for lane in la.existing(self.hydro)]
        self.assertEqual(numbers, ["2", "10"])


class RemoveTests(LaneFixture):
    """lane remove enforces cleanliness and deletes only merged branches."""

    def test_remove_deletes_merged_worktrees_and_branches(self):
        lane = self.create_lane("1")
        proc = run_cli(["lane", "remove", "1", "--repo", str(self.hydro)], self.root)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertFalse(lane.hydro.exists())
        self.assertFalse(lane.tea.exists())
        self.assertFalse(la.git.branch_exists(self.hydro, "lane/1"))
        self.assertFalse(la.git.branch_exists(self.tea, "lane/1"))
        self.assertIn("deleted branch", proc.stdout)

    def test_remove_refuses_dirty_without_force(self):
        lane = self.create_lane("1")
        (lane.hydro / "dirty.txt").write_text("x\n", encoding="utf-8")
        proc = run_cli(["lane", "remove", "1", "--repo", str(self.hydro)], self.root)
        self.assertEqual(proc.returncode, 2)
        self.assertIn("uncommitted changes", proc.stderr)
        self.assertTrue(lane.hydro.is_dir())
        proc = run_cli(
            ["lane", "remove", "1", "--force", "--repo", str(self.hydro)], self.root
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertFalse(lane.hydro.exists())

    def test_remove_refuses_a_live_lock_without_force(self):
        lane = self.create_lane("1")
        lock = lane.hydro / ".hydro" / "orch" / "LOCK"
        lock.write_text(f"pid: {os.getpid()}\ntask: T9\n", encoding="utf-8")
        proc = run_cli(["lane", "remove", "1", "--repo", str(self.hydro)], self.root)
        self.assertEqual(proc.returncode, 2)
        self.assertIn("dispatcher LOCK", proc.stderr)
        self.assertTrue(lane.hydro.is_dir())
        proc = run_cli(
            ["lane", "remove", "1", "--force", "--repo", str(self.hydro)], self.root
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertFalse(lane.hydro.exists())

    def test_remove_keeps_unmerged_branches(self):
        lane = self.create_lane("1")
        (lane.hydro / "extra.txt").write_text("x\n", encoding="utf-8")
        git(lane.hydro, "add", "-A")
        git(lane.hydro, "commit", "-m", "lane work")
        (lane.tea / "extra.txt").write_text("y\n", encoding="utf-8")
        git(lane.tea, "add", "-A")
        git(lane.tea, "commit", "-m", "tea lane work")
        proc = run_cli(["lane", "remove", "1", "--repo", str(self.hydro)], self.root)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertTrue(la.git.branch_exists(self.hydro, "lane/1"))
        self.assertTrue(la.git.branch_exists(self.tea, "lane/1"))
        self.assertIn("kept branch", proc.stdout)

    def test_remove_missing_lane_errors(self):
        proc = run_cli(["lane", "remove", "9", "--repo", str(self.hydro)], self.root)
        self.assertEqual(proc.returncode, 2)
        self.assertIn("does not exist", proc.stderr)


class SyncTests(LaneFixture):
    """lane sync merges main into the lane branch."""

    def advance_main(self):
        """Commit one new file on canonical main."""
        (self.hydro / "new.txt").write_text("new\n", encoding="utf-8")
        git(self.hydro, "add", "-A")
        git(self.hydro, "commit", "-m", "advance")

    def test_sync_merges_main_into_the_lane(self):
        lane = self.create_lane("1")
        self.advance_main()
        output = la.sync(self.hydro, "1")
        self.assertTrue(output)
        self.assertIn("new.txt", git(lane.hydro, "ls-files"))
        self.assertEqual(
            git(lane.hydro, "rev-parse", "HEAD"),
            git(self.hydro, "rev-parse", "main"),
        )

    def test_sync_refuses_a_dirty_lane(self):
        lane = self.create_lane("1")
        self.advance_main()
        (lane.hydro / "dirty.txt").write_text("x\n", encoding="utf-8")
        with self.assertRaises(la.LaneError):
            la.sync(self.hydro, "1")


class MergeLaneTests(LaneFixture):
    """merge-lane merges the lane branch into main with a merge commit."""

    def commit_in_lane(self, lane):
        """Commit one file on the lane hydro branch."""
        (lane.hydro / "feature.txt").write_text("f\n", encoding="utf-8")
        git(lane.hydro, "add", "-A")
        git(lane.hydro, "commit", "-m", "feature")

    def test_merge_lane_creates_a_merge_commit(self):
        lane = self.create_lane("1")
        self.commit_in_lane(lane)
        proc = run_cli(["merge-lane", "1", "--repo", str(self.hydro)], self.root)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        head = git(self.hydro, "rev-parse", "HEAD")
        self.assertIn(head, proc.stdout)
        self.assertIn("merge commit:", proc.stdout)
        parents = git(self.hydro, "rev-list", "--parents", "-n", "1", "main").split()
        self.assertEqual(len(parents), 3)
        self.assertEqual(git(self.hydro, "show", "main:feature.txt"), "f")

    def test_merge_lane_requires_a_clean_main(self):
        self.create_lane("1")
        (self.hydro / "dirty.txt").write_text("x\n", encoding="utf-8")
        proc = run_cli(["merge-lane", "1", "--repo", str(self.hydro)], self.root)
        self.assertEqual(proc.returncode, 2)
        self.assertIn("uncommitted changes", proc.stderr)

    def test_merge_lane_requires_main(self):
        self.create_lane("1")
        git(self.hydro, "checkout", "-b", "side")
        proc = run_cli(["merge-lane", "1", "--repo", str(self.hydro)], self.root)
        self.assertEqual(proc.returncode, 2)
        self.assertIn("expected 'main'", proc.stderr)

    def test_merge_lane_refuses_a_running_dispatcher(self):
        lane = self.create_lane("1")
        self.commit_in_lane(lane)
        lock = lane.hydro / ".hydro" / "orch" / "LOCK"
        lock.write_text(f"pid: {os.getpid()}\ntask: T9\n", encoding="utf-8")
        proc = run_cli(["merge-lane", "1", "--repo", str(self.hydro)], self.root)
        self.assertEqual(proc.returncode, 2)
        self.assertIn("running dispatcher", proc.stderr)
        self.assertFalse((self.hydro / "feature.txt").exists())


class LaneRunTests(LaneFixture):
    """orch.py run --repo works against a lane hydro worktree."""

    def test_run_repo_targets_the_lane_worktree(self):
        lane = self.create_lane("1")
        write_task(lane.hydro, task_id="T100", harness="omp", gate="[]")
        git(lane.hydro, "add", "-A")
        git(lane.hydro, "commit", "-m", "task")
        fake_dir = self.root / "bin"
        make_fake_harness(fake_dir)
        proc = run_cli(
            ["run", "--repo", str(lane.hydro), str(lane.hydro / "task.md")],
            self.root,
            env=env_with_path(fake_dir),
        )
        self.assertEqual(proc.returncode, 0, proc.stderr + proc.stdout)
        result = json.loads(
            (lane.hydro / ".hydro" / "orch" / "T100" / "result.json").read_text(
                encoding="utf-8"
            )
        )
        self.assertEqual(result["status"], "green")
        self.assertFalse(
            (self.hydro / ".hydro" / "orch" / "T100" / "result.json").exists()
        )
        self.assertEqual(
            git(lane.hydro, "rev-parse", "--abbrev-ref", "HEAD"), "lane/1"
        )


class LaneGateTests(LaneFixture):
    """Gate stages run against the lane trees, not the canonical checkout."""

    def test_tea_stage_runs_in_the_lane(self):
        lane = self.create_lane("1")
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        cargo = bin_dir / "cargo"
        cargo.write_text("#!/bin/sh\necho \"$PWD\"\n", encoding="utf-8")
        cargo.chmod(0o755)
        task = Task(id="T1", title="T", harness="cmd", allowed_paths=[], gate=["tea"])
        result = run_stage(
            "tea",
            task,
            lane.hydro,
            lane.hydro / "state",
            env={"PATH": str(bin_dir)},
        )
        self.assertEqual(result.status, "pass")
        self.assertIn(str(lane.hydro), Path(result.log).read_text(encoding="utf-8"))

    def test_official_stage_uses_the_lane_tea_binary(self):
        lane = self.create_lane("1")
        (lane.hydro / "tests" / "orch").mkdir(parents=True)
        (lane.hydro / "tests" / "orch" / "relevant.json").write_text(
            json.dumps(
                {
                    "python_target": "3.14.9",
                    "relevant": ["test_ok.py"],
                    "excluded": {},
                }
            ),
            encoding="utf-8",
        )
        (lane.hydro / "tests" / "orch" / "baseline.json").write_text(
            json.dumps({"test_ok.py": {"status": "hydro_pass"}}), encoding="utf-8"
        )
        (lane.hydro / ".hydro" / "official").mkdir(parents=True, exist_ok=True)
        bin_dir = self.root / "bin"
        bin_dir.mkdir()
        uv = bin_dir / "uv"
        uv.write_text(
            "#!/bin/sh\n"
            'printf \'%s\\n\' "$HYDRO_BIN" > hydro-bin.txt\n'
            "printf '{\"name\":\"test_ok.py\",\"status\":\"hydro_pass\"}\\n' "
            ">> .hydro/official/results.jsonl\n"
            "exit 0\n",
            encoding="utf-8",
        )
        uv.chmod(0o755)
        task = Task(
            id="T1",
            title="T",
            harness="cmd",
            allowed_paths=[],
            gate=["official"],
            tests=["test_ok"],
        )
        result = run_stage(
            "official",
            task,
            lane.hydro,
            lane.hydro / "state",
            env={"PATH": str(bin_dir)},
        )
        self.assertEqual(result.status, "pass", result.note)
        seen = (lane.hydro / "hydro-bin.txt").read_text(encoding="utf-8").strip()
        self.assertEqual(seen, str(lane.tea / "target" / "release" / "tea"))


class LaneStatusTests(LaneFixture):
    """lane status combines every lane's result.json."""

    def write_result(self, number, task, status, duration):
        """Write one lane result.json."""
        target = (
            self.root / "lanes" / number / "hydro" / ".hydro" / "orch" / task
        )
        target.mkdir(parents=True)
        (target / "result.json").write_text(
            json.dumps(
                {"task": task, "status": status, "duration_seconds": duration}
            ),
            encoding="utf-8",
        )

    def test_status_combines_every_lane_result(self):
        self.create_lane("1")
        self.create_lane("2")
        self.write_result("1", "T001", "green", 12.5)
        self.write_result("2", "T002", "red", 33.0)
        proc = run_cli(["lane", "status", "--repo", str(self.hydro)], self.root)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        for text in ("T001", "green", "12.5s", "T002", "red", "33.0s"):
            self.assertIn(text, proc.stdout)
        rows = la.lane_results(self.hydro)
        self.assertEqual([row["task"] for row in rows], ["T001", "T002"])

    def test_status_without_results(self):
        self.create_lane("1")
        proc = run_cli(["lane", "status", "--repo", str(self.hydro)], self.root)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("none", proc.stdout)


if __name__ == "__main__":
    unittest.main()
