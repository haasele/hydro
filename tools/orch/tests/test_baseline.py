"""Tests for the official-test baseline builder and comparator."""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import baseline


def make_log(
    status="hydro_fail",
    cpython_stdout="Ran 5 tests in 0.100s\n\nOK\n",
    hydro_stdout="Ran 5 test(s)\n",
    hydro_stderr="(empty)\n",
):
    """Build a triage log in the format written by cpython_triage.write_log."""
    return (
        "# test_sample.py\n"
        "generated: 2026-12-09T00:00:00Z\n"
        "source: /src\n"
        f"status: {status}\n"
        "first error: -\n\n"
        "## CPython oracle\n"
        "command: python test_sample.py\n"
        "cwd: /src\n"
        "exit: 0 timed_out=False mem_killed=False duration_ms=1\n\n"
        "### stdout\n"
        f"{cpython_stdout}\n"
        "### stderr\n"
        "(empty)\n\n"
        "## Hydro\n"
        "command: tea infuse test_sample.py\n"
        "cwd: /repo\n"
        "exit: 1 timed_out=False mem_killed=False duration_ms=1\n\n"
        "### stdout\n"
        f"{hydro_stdout}\n"
        "### stderr\n"
        f"{hydro_stderr}\n"
    )


class ParseCountsTests(unittest.TestCase):
    """Cover the Hydro unittest footer variants."""

    def test_shim_pass_reports_ran_only(self):
        """Test the Hydro shim pass footer reports only the run count."""
        counts = baseline.parse_counts(make_log(hydro_stdout="Ran 43 test(s)\n"))
        self.assertEqual(
            counts,
            {"ran": 43, "failed": None, "errors": None, "skipped": None},
        )

    def test_shim_failure_reports_failed(self):
        """Test the shim AssertionError footer reports failed tests."""
        stderr = (
            "FAILED <X testMethod=test_a>: AssertionError: boom\n"
            "Traceback (most recent call last):\n"
            "  File \"test_sample.py\", line 3, in <module>\n"
            "AssertionError: 64 test(s) failed\n"
        )
        counts = baseline.parse_counts(
            make_log(hydro_stdout="Ran 74 test(s)\n", hydro_stderr=stderr)
        )
        self.assertEqual(counts["ran"], 74)
        self.assertEqual(counts["failed"], 64)
        self.assertIsNone(counts["errors"])
        self.assertIsNone(counts["skipped"])

    def test_standard_failed_footer(self):
        """Test a standard FAILED footer with all counts."""
        text = make_log(
            hydro_stdout="Ran 10 tests in 0.010s\n\nFAILED (failures=2, errors=1, skipped=3)\n"
        )
        counts = baseline.parse_counts(text)
        self.assertEqual(counts["ran"], 10)
        self.assertEqual(counts["failed"], 2)
        self.assertEqual(counts["errors"], 1)
        self.assertEqual(counts["skipped"], 3)

    def test_standard_ok_footer(self):
        """Test a standard OK footer with skips."""
        text = make_log(hydro_stdout="Ran 5 tests in 0.010s\n\nOK (skipped=2)\n")
        counts = baseline.parse_counts(text)
        self.assertEqual(counts["ran"], 5)
        self.assertEqual(counts["failed"], 0)
        self.assertEqual(counts["errors"], 0)
        self.assertEqual(counts["skipped"], 2)

    def test_cpython_section_is_ignored(self):
        """Test footers are only read from the Hydro section."""
        text = make_log(
            cpython_stdout="Ran 9 tests in 0.010s\n\nOK (skipped=4)\n",
            hydro_stdout="(empty)\n",
            hydro_stderr="(empty)\n",
        )
        counts = baseline.parse_counts(text)
        self.assertTrue(all(value is None for value in counts.values()))

    def test_missing_hydro_section(self):
        """Test a log without a Hydro section yields null counts."""
        counts = baseline.parse_counts("# test_sample.py\nstatus: timeout\n")
        self.assertTrue(all(value is None for value in counts.values()))


class BuildBaselineTests(unittest.TestCase):
    """Cover checkpoint reading, entry building and the summary table."""

    def write_fixture(self, root):
        """Write a synthetic results.jsonl and its log files."""
        logs = root / "logs"
        logs.mkdir()
        pass_log = logs / "test_pass.log"
        pass_log.write_text(
            make_log(status="hydro_pass", hydro_stdout="Ran 7 test(s)\n"),
            encoding="utf-8",
        )
        fail_log = logs / "test_fail.log"
        fail_log.write_text(
            make_log(
                hydro_stderr="AssertionError: 3 test(s) failed\n",
                hydro_stdout="Ran 9 test(s)\n",
            ),
            encoding="utf-8",
        )
        results = root / "results.jsonl"
        records = [
            {
                "name": "test_pass.py",
                "status": "hydro_pass",
                "error": None,
                "log": str(pass_log),
                "hydro": {"exit": 0, "timed_out": False},
                "cpython": {"exit": 0},
            },
            {
                "name": "test_fail.py",
                "status": "hydro_fail",
                "error": "boom",
                "log": str(fail_log),
                "hydro": {"exit": 1, "timed_out": False},
                "cpython": {"exit": 0},
            },
            {
                "name": "test_missing.py",
                "status": "timeout",
                "error": "timed out",
                "log": str(logs / "absent.log"),
                "hydro": {"exit": -9, "timed_out": True},
                "cpython": {"exit": 0},
            },
        ]
        results.write_text(
            "\n".join(json.dumps(record) for record in records) + "\n",
            encoding="utf-8",
        )
        return results

    def test_builds_entries_from_records_and_logs(self):
        """Test build entries from records and logs."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            entries = baseline.build_baseline(self.write_fixture(root))
            self.assertEqual(sorted(entries), ["test_fail.py", "test_missing.py", "test_pass.py"])
            self.assertEqual(entries["test_pass.py"]["status"], "hydro_pass")
            self.assertEqual(entries["test_pass.py"]["ran"], 7)
            self.assertEqual(entries["test_fail.py"]["failed"], 3)
            self.assertEqual(entries["test_fail.py"]["error"], "boom")
            self.assertIsNone(entries["test_missing.py"]["ran"])

    def test_cmd_build_writes_json_and_summary(self):
        """Test cmd build writes JSON and prints a summary."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            results = self.write_fixture(root)
            output = root / "baseline.json"
            code = baseline.cmd_build(results, output)
            self.assertEqual(code, 0)
            data = json.loads(output.read_text(encoding="utf-8"))
            self.assertEqual(len(data), 3)
            lines = baseline.summary_lines(data)
            self.assertEqual(lines[-2].split(), ["total", "3"])
            self.assertEqual(lines[-1], "parsed footers: 2/3")


class RelevantTests(unittest.TestCase):
    """Cover the relevance manifest built from the baseline."""

    def test_excludes_only_oracle_statuses(self):
        """Test only expected_fail and cpython_fail are excluded."""
        entries = {
            "test_pass.py": {"status": "hydro_pass", "error": None},
            "test_fail.py": {"status": "hydro_fail", "error": "boom"},
            "test_timeout.py": {"status": "timeout", "error": "Hydro timed out"},
            "test_zero.py": {"status": "zero_tests", "error": None},
            "test_expected.py": {"status": "expected_fail", "error": "oracle boom"},
            "test_oracle.py": {"status": "cpython_fail", "error": None},
        }
        manifest = baseline.build_relevant(entries)
        self.assertEqual(manifest["python_target"], "3.14.9")
        self.assertEqual(
            manifest["relevant"],
            ["test_fail.py", "test_pass.py", "test_timeout.py", "test_zero.py"],
        )
        self.assertEqual(
            manifest["excluded"],
            {
                "test_expected.py": {
                    "reason": "expected_fail",
                    "first_error": "oracle boom",
                },
                "test_oracle.py": {"reason": "cpython_fail", "first_error": None},
            },
        )
        self.assertEqual(baseline.relevant_counts(manifest), (4, 2))

    def test_cmd_relevant_writes_manifest(self):
        """Test cmd relevant writes the file and keeps names sorted."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            source = root / "baseline.json"
            source.write_text(
                json.dumps(
                    {
                        "test_b.py": {"status": "hydro_pass"},
                        "test_a.py": {"status": "hydro_fail"},
                        "test_z.py": {"status": "expected_fail", "error": "x"},
                    }
                ),
                encoding="utf-8",
            )
            output = root / "relevant.json"
            code = baseline.cmd_relevant(source, output)
            self.assertEqual(code, 0)
            data = json.loads(output.read_text(encoding="utf-8"))
            self.assertEqual(data["relevant"], ["test_a.py", "test_b.py"])
            self.assertIn("test_z.py", data["excluded"])

    def test_cmd_relevant_missing_baseline_is_error(self):
        """Test a missing baseline reports an error."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            code = baseline.cmd_relevant(root / "absent.json", root / "out.json")
            self.assertEqual(code, 2)

    def test_load_relevant_tolerates_missing_file(self):
        """Test load relevant returns an empty set when unreadable."""
        with tempfile.TemporaryDirectory() as tmp:
            self.assertEqual(baseline.load_relevant(Path(tmp) / "absent.json"), set())


class CompareTests(unittest.TestCase):
    """Cover regression detection against the old compat file."""

    def test_lists_only_old_passes_that_regressed(self):
        """Test only old hydro_pass tests that are no longer passing are listed."""
        old = {
            "tests": [
                {"name": "test_a.py", "status": "hydro_pass"},
                {"name": "test_b.py", "status": "hydro_pass"},
                {"name": "test_c.py", "status": "hydro_fail"},
            ]
        }
        new = {
            "test_a.py": {"status": "hydro_pass"},
            "test_b.py": {"status": "hydro_fail", "error": "boom"},
            "test_c.py": {"status": "hydro_pass"},
        }
        old_tests = {record["name"]: record for record in old["tests"]}
        still_passing = {
            "test_a.py": {"status": "hydro_pass"},
            "test_b.py": {"status": "hydro_pass"},
        }
        self.assertEqual(baseline.compare_baselines(old_tests, still_passing), [])
        rows = baseline.compare_baselines(old_tests, new)
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]["name"], "test_b.py")
        self.assertEqual(rows[0]["status"], "hydro_fail")
        self.assertEqual(rows[0]["error"], "boom")

    def test_missing_new_entry_is_reported(self):
        """Test a missing new entry is reported as missing."""
        rows = baseline.compare_baselines(
            {"test_a.py": {"status": "hydro_pass"}}, {}
        )
        self.assertEqual(rows[0]["status"], "missing")
        self.assertEqual(rows[0]["error"], "-")

    def test_load_tests_handles_both_shapes(self):
        """Test load tests handles compat lists and baseline mappings."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            old_path = root / "old.json"
            old_path.write_text(
                json.dumps({"tests": [{"name": "test_a.py", "status": "hydro_pass"}]}),
                encoding="utf-8",
            )
            new_path = root / "new.json"
            new_path.write_text(
                json.dumps({"test_a.py": {"status": "hydro_fail"}}), encoding="utf-8"
            )
            self.assertEqual(baseline.load_tests(old_path)["test_a.py"]["status"], "hydro_pass")
            self.assertEqual(baseline.load_tests(new_path)["test_a.py"]["status"], "hydro_fail")

    def test_cmd_compare_prints_regressions(self):
        """Test cmd compare prints a regression line."""
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            old_path = root / "old.json"
            old_path.write_text(
                json.dumps({"tests": [{"name": "test_a.py", "status": "hydro_pass"}]}),
                encoding="utf-8",
            )
            new_path = root / "new.json"
            new_path.write_text(
                json.dumps({"test_a.py": {"status": "hydro_fail", "error": "boom"}}),
                encoding="utf-8",
            )
            code = baseline.cmd_compare(old_path, new_path)
            self.assertEqual(code, 0)


if __name__ == "__main__":
    unittest.main()
