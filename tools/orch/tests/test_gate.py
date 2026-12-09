"""Tests for gate stage commands and result evaluation."""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

TESTS_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(TESTS_DIR.parent))
sys.path.insert(0, str(TESTS_DIR))

from orchlib.gate import (
    evaluate_official,
    load_baseline,
    read_official_lines,
    read_official_records,
    render_gate_commands,
    run_gate,
    run_stage,
    stage_commands,
)
from orchlib.task import Task

from helpers import git, init_repo


def make_task(gate=None, crates=None, tests=None):
    """Build a Task for gate tests."""
    return Task(
        id="T1",
        title="T",
        harness="cmd",
        allowed_paths=["crates/"],
        gate=["fmt", "clippy", "nextest"] if gate is None else gate,
        crates=crates or [],
        tests=tests or [],
    )


def make_cargo(directory, exit_code=0):
    """Create a fake cargo executable that prints a marker."""
    directory.mkdir(parents=True, exist_ok=True)
    path = directory / "cargo"
    path.write_text(
        f"#!/bin/sh\necho fake-cargo \"$@\"\nexit {exit_code}\n", encoding="utf-8"
    )
    path.chmod(0o755)
    return path


class StageCommandTests(unittest.TestCase):
    """Cover the rendered command lines for each stage."""

    def test_default_stage_commands(self):
        """Test default stage commands."""
        root = Path("/tmp")
        self.assertEqual(
            stage_commands("fmt", make_task(), root),
            [["cargo", "fmt", "--all", "--", "--check"]],
        )
        self.assertEqual(
            stage_commands("clippy", make_task(), root),
            [["cargo", "clippy", "--workspace", "--all-targets", "--", "-D", "warnings"]],
        )
        self.assertEqual(
            stage_commands("nextest", make_task(), root),
            [["cargo", "nextest", "run", "--workspace"]],
        )

    def test_crate_scope(self):
        """Test crate scope."""
        task = make_task(crates=["a", "b"])
        self.assertEqual(
            stage_commands("clippy", task, Path("/tmp")),
            [["cargo", "clippy", "-p", "a", "-p", "b", "--all-targets", "--", "-D", "warnings"]],
        )
        self.assertEqual(
            stage_commands("nextest", task, Path("/tmp")),
            [["cargo", "nextest", "run", "-p", "a", "-p", "b"]],
        )

    def test_build_with_and_without_tea(self):
        """Test build with and without tea."""
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "repo"
            repo.mkdir()
            self.assertEqual(len(stage_commands("build", make_task(), repo)), 1)
            (Path(tmp) / "tea").mkdir()
            commands = stage_commands("build", make_task(), repo)
            self.assertEqual(len(commands), 2)
            self.assertEqual(commands[1][-1], "../tea/Cargo.toml")

    def test_official_command(self):
        """Test official command."""
        task = make_task(tests=["test_os", "test_sys.py"])
        commands = stage_commands("official", task, Path("/tmp"))
        self.assertEqual(
            commands,
            [
                [
                    "uv",
                    "run",
                    "--python",
                    "3.14.9",
                    "scripts/cpython_triage.py",
                    "--only",
                    "test_os,test_sys.py",
                    "--workers",
                    "1",
                    "--timeout",
                    "120",
                ]
            ],
        )

    def test_render_gate_commands(self):
        """Test render gate commands."""
        rendered = render_gate_commands(make_task())
        self.assertEqual(
            rendered,
            "cargo fmt --all -- --check; "
            "cargo clippy --workspace --all-targets -- -D warnings; "
            "cargo nextest run --workspace",
        )
        self.assertEqual(render_gate_commands(make_task(gate=[])), "none")
        with_extra = render_gate_commands(
            make_task(gate=["official", "compat"], tests=["test_os"])
        )
        self.assertIn("scripts/cpython_triage.py --only test_os", with_extra)
        self.assertIn("scripts/verify.sh --quick", with_extra)

    def test_unknown_stage_raises(self):
        """Test unknown stage raises."""
        with self.assertRaises(ValueError):
            stage_commands("lint", make_task(), Path("/tmp"))


class OfficialEvaluationTests(unittest.TestCase):
    """Cover hydro_pass and baseline comparisons."""

    def test_hydro_pass_is_accepted(self):
        """Test hydro pass is accepted."""
        records = {"test_os.py": {"status": "hydro_pass"}}
        ok, problems = evaluate_official(["test_os"], records, {})
        self.assertTrue(ok)
        self.assertEqual(problems, [])

    def test_baseline_allows_same_status(self):
        """Test baseline allows same status."""
        records = {"test_os.py": {"status": "hydro_fail"}}
        baseline = {"test_os.py": {"status": "hydro_fail", "ran": 10, "failed": 2}}
        ok, _ = evaluate_official(["test_os.py"], records, baseline)
        self.assertTrue(ok)

    def test_worse_than_baseline_fails(self):
        """Test worse than baseline fails."""
        records = {"test_os.py": {"status": "hydro_fail"}}
        baseline = {"test_os.py": {"status": "expected_fail"}}
        ok, problems = evaluate_official(["test_os.py"], records, baseline)
        self.assertFalse(ok)
        self.assertIn("test_os.py", problems[0])

    def test_unknown_baseline_status_is_not_trusted(self):
        """Test that unknown status strings never pass."""
        records = {"test_os.py": {"status": "mystery"}}
        baseline = {"test_os.py": {"status": "mystery"}}
        ok, _ = evaluate_official(["test_os.py"], records, baseline)
        self.assertFalse(ok)

    def test_missing_record_fails_without_baseline(self):
        """Test missing record fails without baseline."""
        ok, problems = evaluate_official(["test_os"], {}, {})
        self.assertFalse(ok)
        self.assertIn("no result", problems[0])

    def test_load_baseline_missing_and_present(self):
        """Test load baseline missing and present."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.assertEqual(load_baseline(root), {})
            target = root / "tests" / "orch"
            target.mkdir(parents=True)
            (target / "baseline.json").write_text(
                json.dumps({"test_os.py": {"status": "hydro_pass"}}), encoding="utf-8"
            )
            self.assertEqual(load_baseline(root)["test_os.py"]["status"], "hydro_pass")

    def test_read_official_records_skips_previous_snapshot(self):
        """Test read official records skips previous snapshot."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            path = root / ".hydro" / "official" / "results.jsonl"
            path.parent.mkdir(parents=True)
            old = '{"name": "test_a.py", "status": "hydro_fail"}\n'
            path.write_text(old, encoding="utf-8")
            previous = read_official_lines(root)
            path.write_text('{"name": "test_b.py", "status": "hydro_pass"}\n', encoding="utf-8")
            rotated = read_official_records(root, previous)
            self.assertIn("test_b.py", rotated)
            self.assertNotIn("test_a.py", rotated)
            path.write_text(old + '{"name": "test_b.py", "status": "hydro_pass"}\n', encoding="utf-8")
            appended = read_official_records(root, previous)
            self.assertIn("test_b.py", appended)
            self.assertNotIn("test_a.py", appended)


class RunStageTests(unittest.TestCase):
    """Run real subprocesses only for harmless fake tools."""

    def test_compat_is_skipped_without_script(self):
        """Test compat is skipped without script."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            result = run_stage("compat", make_task(gate=["compat"]), root, root / "state")
            self.assertEqual(result.status, "skipped")
            self.assertIn("not present", result.note)
            self.assertTrue(Path(result.log).is_file())

    def test_official_without_tests_is_skipped(self):
        """Test official without tests is skipped."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            result = run_stage("official", make_task(gate=["official"]), root, root / "state")
            self.assertEqual(result.status, "skipped")

    def test_missing_tool_is_error(self):
        """Test missing tool is error."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            empty = root / "empty"
            empty.mkdir()
            result = run_stage(
                "fmt",
                make_task(gate=["fmt"]),
                root,
                root / "state",
                env={"PATH": str(empty)},
            )
            self.assertEqual(result.status, "error")
            self.assertIn("command not found", result.note)

    def test_fake_cargo_pass(self):
        """Test fake cargo pass."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bin_dir = root / "bin"
            make_cargo(bin_dir)
            result = run_stage(
                "fmt",
                make_task(gate=["fmt"]),
                root,
                root / "state",
                env={"PATH": str(bin_dir)},
            )
            self.assertEqual(result.status, "pass")
            self.assertEqual(result.exit_code, 0)
            self.assertIn("fake-cargo", Path(result.log).read_text(encoding="utf-8"))

    def test_fake_cargo_failure(self):
        """Test fake cargo failure."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bin_dir = root / "bin"
            make_cargo(bin_dir, exit_code=3)
            result = run_stage(
                "fmt",
                make_task(gate=["fmt"]),
                root,
                root / "state",
                env={"PATH": str(bin_dir)},
            )
            self.assertEqual(result.status, "fail")
            self.assertEqual(result.exit_code, 3)

    def test_run_gate_stops_on_failure(self):
        """Test run gate stops on failure."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bin_dir = root / "bin"
            bin_dir.mkdir()
            cargo = bin_dir / "cargo"
            cargo.write_text(
                "#!/bin/sh\n"
                "case \"$*\" in\n"
                "  *--check*) echo bad; exit 1 ;;\n"
                "esac\n"
                "exit 0\n",
                encoding="utf-8",
            )
            cargo.chmod(0o755)
            task = make_task(gate=["fmt", "nextest"])
            outcome = run_gate(
                task,
                root,
                root / "state",
                stop_on_failure=True,
                env={"PATH": str(bin_dir)},
            )
            self.assertEqual(
                [result.stage for result in outcome.results], ["fmt-apply", "fmt"]
            )
            self.assertEqual(outcome.results[1].status, "fail")


class FmtPreStepTests(unittest.TestCase):
    """The dispatcher formats once, logs it, and re-runs the guards."""

    def make_fake_fmt(self, directory, calls_path, target):
        """Create a fake cargo that logs calls and formats target."""
        directory.mkdir(parents=True, exist_ok=True)
        path = directory / "cargo"
        path.write_text(
            "#!/bin/sh\n"
            f"printf '%s\\n' \"$*\" >> '{calls_path}'\n"
            "case \"$*\" in\n"
            "  *--check*) echo checked ;;\n"
            f"  *) echo formatted; echo formatted >> '{target}' ;;\n"
            "esac\n"
            "exit 0\n",
            encoding="utf-8",
        )
        path.chmod(0o755)
        return path

    def test_fmt_apply_runs_first_and_keeps_allowed_changes(self):
        """Test cargo fmt --all runs before the check and outside paths stay clean."""
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            repo = tmp_path / "repo"
            repo.mkdir()
            init_repo(repo)
            base = git(repo, "rev-parse", "HEAD")
            calls = tmp_path / "calls.log"
            bin_dir = tmp_path / "bin"
            self.make_fake_fmt(bin_dir, calls, "crates/app/allowed.txt")
            task = make_task(gate=["fmt"])
            outcome = run_gate(
                task,
                repo,
                repo / ".hydro" / "orch" / "T1",
                base=base,
                env={"PATH": str(bin_dir)},
            )
            self.assertEqual(
                [result.stage for result in outcome.results], ["fmt-apply", "fmt"]
            )
            self.assertEqual(outcome.violations, [])
            self.assertEqual(
                calls.read_text(encoding="utf-8").splitlines(),
                ["fmt --all", "fmt --all -- --check"],
            )
            apply_log = Path(outcome.results[0].log)
            self.assertEqual(apply_log.name, "gate-fmt-apply.log")
            text = apply_log.read_text(encoding="utf-8")
            self.assertIn("$ cargo fmt --all", text)
            self.assertIn("formatted", text)

    def test_fmt_apply_outside_allowed_paths_reports_violations(self):
        """Test formatting a forbidden path surfaces guard violations."""
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            repo = tmp_path / "repo"
            repo.mkdir()
            init_repo(repo)
            base = git(repo, "rev-parse", "HEAD")
            calls = tmp_path / "calls.log"
            bin_dir = tmp_path / "bin"
            self.make_fake_fmt(bin_dir, calls, "AGENTS.md")
            task = make_task(gate=["fmt"])
            outcome = run_gate(
                task,
                repo,
                repo / ".hydro" / "orch" / "T1",
                base=base,
                env={"PATH": str(bin_dir)},
            )
            self.assertEqual([result.stage for result in outcome.results], ["fmt-apply"])
            rules = {violation["rule"] for violation in outcome.violations}
            self.assertIn("forbidden_path", rules)
            self.assertIn("outside_allowed_paths", rules)


if __name__ == "__main__":
    unittest.main()
