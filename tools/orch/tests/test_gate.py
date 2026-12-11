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
    check_relevance,
    evaluate_official,
    load_baseline,
    load_relevant,
    load_relevant_names,
    read_official_lines,
    read_official_records,
    regress_sample,
    render_gate_commands,
    run_gate,
    run_stage,
    stage_commands,
    stage_env,
    tea_skip_reason,
    triage_command,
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
            [["cargo", "nextest", "run", "--no-fail-fast", "--workspace"]],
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
            [["cargo", "nextest", "run", "--no-fail-fast", "-p", "a", "-p", "b"]],
        )

    def test_build_stage_only_builds_the_runtime(self):
        """Test build never chains the Tea build: it is a separate stage."""
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "repo"
            repo.mkdir()
            self.assertEqual(
                stage_commands("build", make_task(), repo),
                [["cargo", "build", "--release", "-p", "hydro-runtime"]],
            )
            (Path(tmp) / "tea").mkdir()
            self.assertEqual(
                stage_commands("build", make_task(), repo),
                [["cargo", "build", "--release", "-p", "hydro-runtime"]],
            )

    def test_tea_stage_command(self):
        """Test the tea stage builds the sibling checkout by manifest path."""
        self.assertEqual(
            stage_commands("tea", make_task(), Path("/tmp")),
            [["cargo", "build", "--release", "--manifest-path", "../tea/Cargo.toml"]],
        )

    def test_tea_runs_whenever_a_sibling_checkout_exists(self):
        """Test tea is skipped only without a sibling <repo>/../tea checkout."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            tea = root / "tea"
            tea.mkdir()
            canonical = root / "hydro"
            canonical.mkdir()
            self.assertIsNone(tea_skip_reason(canonical))
            worktree = root / "hydro-wt"
            worktree.mkdir()
            self.assertIsNone(tea_skip_reason(worktree))
            lane = root / "lanes" / "1"
            (lane / "tea").mkdir(parents=True)
            (lane / "hydro").mkdir()
            self.assertIsNone(tea_skip_reason(lane / "hydro"))
        with tempfile.TemporaryDirectory() as tmp:
            lone = Path(tmp) / "solo"
            lone.mkdir()
            self.assertIn("no Tea checkout", tea_skip_reason(lone))

    def test_tea_stage_runs_with_a_sibling_checkout(self):
        """Test run_stage builds the sibling Tea checkout next to the repo."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            hydro = root / "lanes" / "1" / "hydro"
            hydro.mkdir(parents=True)
            (hydro.parent / "tea").mkdir()
            bin_dir = root / "bin"
            make_cargo(bin_dir)
            result = run_stage(
                "tea",
                make_task(gate=["tea"]),
                hydro,
                hydro / "state",
                env={"PATH": str(bin_dir)},
            )
            self.assertEqual(result.status, "pass")
            self.assertIsNone(result.note)
            log = Path(result.log).read_text(encoding="utf-8")
            self.assertIn("--manifest-path ../tea/Cargo.toml", log)
            self.assertIn("fake-cargo", log)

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
                    "--relevant",
                    "--only",
                    "test_os,test_sys.py",
                    "--workers",
                    "1",
                    "--timeout",
                    "120",
                ]
            ],
        )

    def test_regress_command_uses_fixed_sample(self):
        """Test regress runs the first 12 sorted hydro_pass baseline names."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            entries = {
                f"test_{index:02d}.py": {"status": "hydro_pass"} for index in range(15)
            }
            entries["test_00_fail.py"] = {"status": "hydro_fail"}
            entries["test_01_skip.py"] = {"status": "expected_fail"}
            self.write_baseline(root, entries)
            commands = stage_commands("regress", make_task(), root)
            self.assertEqual(len(commands), 1)
            argv = commands[0]
            only = argv[argv.index("--only") + 1]
            sample = only.split(",")
            self.assertEqual(len(sample), 12)
            self.assertEqual(sample[0], "test_00.py")
            self.assertEqual(sample[-1], "test_11.py")
            self.assertIn("--relevant", argv)

    @staticmethod
    def write_baseline(root, entries):
        """Write a baseline file below root."""
        target = root / "tests" / "orch"
        target.mkdir(parents=True, exist_ok=True)
        (target / "baseline.json").write_text(json.dumps(entries), encoding="utf-8")
        relevant = {
            "python_target": "3.14.9",
            "relevant": sorted(name for name in entries),
            "excluded": {},
        }
        (target / "relevant.json").write_text(json.dumps(relevant), encoding="utf-8")

    def test_triage_command_always_passes_relevant(self):
        """Test triage command is relevance-filtered."""
        self.assertEqual(
            triage_command([], timeout="60"),
            [
                "uv",
                "run",
                "--python",
                "3.14.9",
                "scripts/cpython_triage.py",
                "--relevant",
                "--workers",
                "1",
                "--timeout",
                "60",
            ],
        )

    def test_render_gate_commands(self):
        """Test render gate commands."""
        rendered = render_gate_commands(make_task())
        self.assertEqual(
            rendered,
            "cargo fmt --all -- --check; "
            "cargo clippy --workspace --all-targets -- -D warnings; "
            "cargo nextest run --no-fail-fast --workspace",
        )
        self.assertEqual(render_gate_commands(make_task(gate=[])), "none")
        with_extra = render_gate_commands(
            make_task(gate=["official", "compat"], tests=["test_os"])
        )
        self.assertIn("scripts/cpython_triage.py --relevant --only test_os", with_extra)
        self.assertIn("scripts/verify.sh --quick", with_extra)

    def test_unknown_stage_raises(self):
        """Test unknown stage raises."""
        with self.assertRaises(ValueError):
            stage_commands("lint", make_task(), Path("/tmp"))

    def test_regress_stage_is_selectable_in_task_files(self):
        """Test importing gate makes the regress stage a known task stage."""
        from orchlib.task import TaskError, parse_task_text

        text = (
            "+++\n"
            'id = "T200"\n'
            'title = "x"\n'
            'harness = "cmd"\n'
            "allowed_paths = []\n"
            'gate = ["regress"]\n'
            "+++\n"
        )
        task = parse_task_text(text)
        self.assertEqual(task.gate, ["regress"])
        with self.assertRaises(TaskError):
            parse_task_text(text.replace('"regress"', '"lint"'))

    def test_tea_stage_is_selectable_in_task_files(self):
        """Test the tea stage is part of the task-file allowlist."""
        from orchlib.task import parse_task_text

        text = (
            "+++\n"
            'id = "T201"\n'
            'title = "x"\n'
            'harness = "cmd"\n'
            "allowed_paths = []\n"
            'gate = ["build", "tea"]\n'
            "+++\n"
        )
        self.assertEqual(parse_task_text(text).gate, ["build", "tea"])


class StageEnvTests(unittest.TestCase):
    """Triage stages pin HYDRO_BIN to the sibling Tea binary."""

    def test_official_stage_sets_hydro_bin_from_the_sibling_tea(self):
        """Test official and regress use <repo>/../tea/target/release/tea."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            hydro = root / "lanes" / "1" / "hydro"
            hydro.mkdir(parents=True)
            tea = hydro.parent / "tea"
            tea.mkdir()
            expected = str(tea / "target" / "release" / "tea")
            for stage in ("official", "regress"):
                env = stage_env(stage, hydro, None)
                self.assertEqual(env["HYDRO_BIN"], expected)
            override = stage_env("official", hydro, {"PATH": "/custom"})
            self.assertEqual(override["PATH"], "/custom")
            self.assertEqual(override["HYDRO_BIN"], expected)

    def test_official_stage_keeps_env_without_a_sibling_tea(self):
        """Test an ad-hoc worktree without ../tea leaves HYDRO_BIN untouched."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            solo = root / "solo"
            solo.mkdir()
            self.assertEqual(stage_env("official", solo, {"PATH": "/custom"}), {"PATH": "/custom"})

    def test_other_stages_do_not_set_hydro_bin(self):
        """Test fmt, clippy and nextest keep the caller environment."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "tea").mkdir()
            hydro = root / "hydro"
            hydro.mkdir()
            for stage in ("fmt", "clippy", "nextest", "build", "tea"):
                self.assertNotIn("HYDRO_BIN", stage_env(stage, hydro, {"PATH": "/custom"}))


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

    def test_expected_fail_baseline_is_not_trusted(self):
        """Test excluded statuses are absent from the rank table."""
        records = {"test_os.py": {"status": "hydro_fail"}}
        baseline = {"test_os.py": {"status": "expected_fail"}}
        ok, problems = evaluate_official(["test_os.py"], records, baseline)
        self.assertFalse(ok)
        self.assertIn("test_os.py", problems[0])

    def test_timeout_ranks_between_pass_and_fail(self):
        """Test timeout ranks below hydro_fail and above hydro_pass."""
        records = {"test_os.py": {"status": "timeout"}}
        ok, _ = evaluate_official(["test_os.py"], records, {"test_os.py": {"status": "hydro_fail"}})
        self.assertFalse(ok)
        ok, _ = evaluate_official(["test_os.py"], records, {"test_os.py": {"status": "hydro_pass"}})
        self.assertFalse(ok)
        ok, _ = evaluate_official(["test_os.py"], records, {"test_os.py": {"status": "timeout"}})
        self.assertTrue(ok)
        ok, _ = evaluate_official(
            ["test_os.py"], {"test_os.py": {"status": "hydro_fail"}}, {"test_os.py": {"status": "timeout"}}
        )
        self.assertTrue(ok)

    def test_worse_counts_fail_even_with_same_status(self):
        """Test parseable counts catch a partial regression."""
        records = {"test_os.py": {"status": "hydro_fail", "ran": 5, "failed": 4}}
        baseline = {"test_os.py": {"status": "hydro_fail", "ran": 10, "failed": 2}}
        ok, problems = evaluate_official(["test_os.py"], records, baseline)
        self.assertFalse(ok)
        self.assertIn("ran 5 < baseline 10", problems[0])
        self.assertIn("failed 4 > baseline 2", problems[0])

    def test_counts_are_parsed_from_the_record_log(self):
        """Test a triage record is compared through its log footer."""
        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp) / "test_os.log"
            log.write_text(
                "# test_os.py\nstatus: hydro_fail\n\n## Hydro\n"
                "Ran 7 tests in 0.01s\n\nFAILED (failures=3, errors=0)\n",
                encoding="utf-8",
            )
            records = {"test_os.py": {"status": "hydro_fail", "log": str(log)}}
            baseline = {"test_os.py": {"status": "hydro_fail", "ran": 7, "failed": 1}}
            ok, problems = evaluate_official(["test_os.py"], records, baseline)
            self.assertFalse(ok)
            self.assertIn("failed 3 > baseline 1", problems[0])

    def test_equal_counts_still_pass(self):
        """Test identical counts are accepted."""
        records = {"test_os.py": {"status": "hydro_fail", "ran": 10, "failed": 2}}
        baseline = {"test_os.py": {"status": "hydro_fail", "ran": 10, "failed": 2}}
        ok, _ = evaluate_official(["test_os.py"], records, baseline)
        self.assertTrue(ok)

    def test_missing_counts_fall_back_to_status_only(self):
        """Test a missing footer does not invent a regression."""
        records = {"test_os.py": {"status": "hydro_fail", "ran": None, "failed": None}}
        baseline = {"test_os.py": {"status": "hydro_fail", "ran": 10, "failed": 2}}
        ok, _ = evaluate_official(["test_os.py"], records, baseline)
        self.assertTrue(ok)


class RelevanceTests(unittest.TestCase):
    """Cover relevant.json loading, filtering and sampled regressions."""

    def write_relevant(self, root, relevant, excluded=None):
        """Write tests/orch/relevant.json below root."""
        target = root / "tests" / "orch"
        target.mkdir(parents=True, exist_ok=True)
        (target / "relevant.json").write_text(
            json.dumps(
                {
                    "python_target": "3.14.9",
                    "relevant": relevant,
                    "excluded": excluded or {},
                }
            ),
            encoding="utf-8",
        )

    def test_load_relevant_missing_and_present(self):
        """Test load relevant missing and present."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            names, excluded = load_relevant(root)
            self.assertIsNone(names)
            self.assertEqual(excluded, {})
            self.write_relevant(root, ["test_b.py", "test_a.py"])
            names, _ = load_relevant(root)
            self.assertEqual(names, {"test_a.py", "test_b.py"})
            self.assertEqual(load_relevant_names(root), {"test_a.py", "test_b.py"})

    def test_load_relevant_malformed_is_absent(self):
        """Test a malformed manifest degrades to None."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            target = root / "tests" / "orch"
            target.mkdir(parents=True)
            (target / "relevant.json").write_text("{not json", encoding="utf-8")
            self.assertIsNone(load_relevant(root)[0])

    def test_check_relevance_rejects_excluded(self):
        """Test excluded tests fail the precheck with the recorded reason."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.write_relevant(
                root,
                ["test_ok.py"],
                {
                    "test_android.py": {
                        "reason": "expected_fail",
                        "first_error": "Skipped: Android-specific",
                    }
                },
            )
            self.assertIsNone(check_relevance(["test_ok"], root))
            message = check_relevance(["test_ok.py", "test_android.py"], root)
            self.assertIn("test_android.py", message)
            self.assertIn("expected_fail", message)

    def test_check_relevance_requires_manifest(self):
        """Test a missing manifest is a hard failure."""
        with tempfile.TemporaryDirectory() as tmp:
            message = check_relevance(["test_ok.py"], Path(tmp))
            self.assertIn("relevant.json", message)

    def test_regress_sample_is_deterministic_and_relevant_only(self):
        """Test the sample is the first 12 sorted relevant hydro_pass names."""
        baseline = {
            f"test_{index:02d}.py": {"status": "hydro_pass"} for index in range(15)
        }
        baseline["test_00_bad.py"] = {"status": "hydro_fail"}
        relevant = set(baseline) - {"test_00.py"}
        sample = regress_sample(baseline, relevant)
        self.assertEqual(sample, [f"test_{index:02d}.py" for index in range(1, 13)])

    def test_regress_sample_empty_without_passes(self):
        """Test no hydro_pass entries yield an empty sample."""
        self.assertEqual(regress_sample({"test_a.py": {"status": "hydro_fail"}}, set()), [])


class RegressStageTests(unittest.TestCase):
    """Run the regress stage with a fake runner writing results."""

    def make_fake_uv(self, directory, statuses):
        """Create a fake uv that appends one-record-per-status results line."""
        directory.mkdir(parents=True, exist_ok=True)
        lines = "".join(
            f'{{"name":"{name}","status":"{status}"}}\\n'
            for name, status in statuses.items()
        )
        path = directory / "uv"
        path.write_text(
            "#!/bin/sh\n"
            f"printf '{lines}' >> .hydro/official/results.jsonl\n"
            "exit 0\n",
            encoding="utf-8",
        )
        path.chmod(0o755)
        return path

    @staticmethod
    def prepare_results(root):
        """Create the directory the fake uv appends its results to."""
        (root / ".hydro" / "official").mkdir(parents=True, exist_ok=True)

    def test_regress_passes_when_sample_stays_hydro_pass(self):
        """Test a green sample passes the stage."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            baseline = {
                f"test_{index:02d}.py": {"status": "hydro_pass"} for index in range(12)
            }
            StageCommandTests.write_baseline(root, baseline)
            bin_dir = root / "bin"
            self.make_fake_uv(
                bin_dir, {name: "hydro_pass" for name in baseline}
            )
            self.prepare_results(root)
            result = run_stage(
                "regress",
                make_task(gate=["regress"]),
                root,
                root / "state",
                env={"PATH": str(bin_dir)},
            )
            self.assertEqual(result.status, "pass")
            log = Path(result.log).read_text(encoding="utf-8")
            self.assertIn("--relevant", log)

    def test_regress_fails_when_a_sample_test_regresses(self):
        """Test one sample test turning hydro_fail fails the stage."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            baseline = {
                f"test_{index:02d}.py": {"status": "hydro_pass"} for index in range(12)
            }
            StageCommandTests.write_baseline(root, baseline)
            statuses = {name: "hydro_pass" for name in baseline}
            statuses["test_03.py"] = "hydro_fail"
            bin_dir = root / "bin"
            self.make_fake_uv(bin_dir, statuses)
            self.prepare_results(root)
            result = run_stage(
                "regress",
                make_task(gate=["regress"]),
                root,
                root / "state",
                env={"PATH": str(bin_dir)},
            )
            self.assertEqual(result.status, "fail")
            self.assertIn("test_03.py", result.note)

    def test_official_rejects_excluded_test_before_running(self):
        """Test an excluded listed test fails without starting the runner."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            target = root / "tests" / "orch"
            target.mkdir(parents=True)
            (target / "relevant.json").write_text(
                json.dumps(
                    {
                        "python_target": "3.14.9",
                        "relevant": ["test_ok.py"],
                        "excluded": {"test_android.py": {"reason": "expected_fail"}},
                    }
                ),
                encoding="utf-8",
            )
            calls = root / "calls.log"
            bin_dir = root / "bin"
            bin_dir.mkdir()
            uv = bin_dir / "uv"
            uv.write_text(
                f"#!/bin/sh\necho called >> '{calls}'\nexit 0\n", encoding="utf-8"
            )
            uv.chmod(0o755)
            result = run_stage(
                "official",
                make_task(gate=["official"], tests=["test_android"]),
                root,
                root / "state",
                env={"PATH": str(bin_dir)},
            )
            self.assertEqual(result.status, "fail")
            self.assertIn("test_android.py", result.note)
            self.assertFalse(calls.exists())

    def test_official_compares_only_listed_tests(self):
        """Test unrelated checkpoint records do not decide the stage."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            StageCommandTests.write_baseline(
                root,
                {"test_ok.py": {"status": "hydro_fail", "ran": 3, "failed": 1}},
            )
            bin_dir = root / "bin"
            self.make_fake_uv(
                bin_dir,
                {"test_ok.py": "hydro_fail", "test_other.py": "hydro_pass"},
            )
            self.prepare_results(root)
            result = run_stage(
                "official",
                make_task(gate=["official"], tests=["test_ok.py"]),
                root,
                root / "state",
                env={"PATH": str(bin_dir)},
            )
            self.assertEqual(result.status, "pass")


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
