"""Ledger/result parsing and text snapshot tests on synthetic repos."""

from __future__ import annotations

import subprocess
import sys
import unittest

import monhelpers
import render
import sources

MONITOR = monhelpers.MONITOR_DIR / "monitor.py"

SECTION_HEADINGS = [
    "== COORDINATION",
    "== AGENTS",
    "== DISPATCHER TASKS",
    "== LIVE ACTIVITY",
    "== GIT",
    "== OFFICIAL TRIAGE",
    "== SYSTEM",
]


class TaskParsingTests(unittest.TestCase):
    """collect_tasks reads results, running tasks and the ledger."""

    def setUp(self) -> None:
        self.repo = monhelpers.make_repo(self)
        monhelpers.build_fake_tree(self.repo)

    def test_results_and_running_detected(self) -> None:
        tasks = sources.collect_tasks(self.repo)
        self.assertTrue(tasks["available"])
        ids = {task["id"]: task for task in tasks["results"]}
        self.assertEqual(set(ids), {"T001", "T002"})
        self.assertEqual(ids["T001"]["status"], "green")
        self.assertEqual(ids["T001"]["cost_text"], "$1.2500")
        self.assertEqual(ids["T002"]["status"], "red")
        self.assertEqual(ids["T002"]["cost_text"], "n/a")
        stage_names = [stage["stage"] for stage in ids["T002"]["stages"]]
        self.assertEqual(stage_names, ["clippy"])
        running_ids = [item["id"] for item in tasks["running"]]
        self.assertEqual(running_ids, ["T003"])
        self.assertEqual(tasks["running"][0]["status"], "running")

    def test_ledger_last_twenty(self) -> None:
        tasks = sources.collect_tasks(self.repo)
        self.assertEqual(len(tasks["ledger"]), 20)
        self.assertEqual(tasks["ledger"][-1]["task"], "T024")

    def test_ledger_tolerates_bad_lines(self) -> None:
        path = self.repo / ".hydro" / "orch" / "ledger.jsonl"
        path.write_text(
            '{"task": "A", "status": "green"}\nnot json\n{"task": "B"}\n{"task": "C"',
            encoding="utf-8",
        )
        tasks = sources.collect_tasks(self.repo)
        self.assertEqual([entry["task"] for entry in tasks["ledger"]], ["A", "B"])

    def test_missing_state_reports_unavailable(self) -> None:
        empty = monhelpers.make_repo(self)
        tasks = sources.collect_tasks(empty)
        self.assertFalse(tasks["available"])
        self.assertEqual(tasks["results"], [])

    def test_result_json_with_running_status_is_live(self) -> None:
        monhelpers.write_json(
            self.repo / ".hydro" / "orch" / "T009" / "result.json",
            {"task": "T009", "title": "In flight", "status": "running", "stages": []},
        )
        monhelpers.write_ndjson(
            self.repo / ".hydro" / "orch" / "T009" / "cmd.out.jsonl",
            [{"type": "event", "event": {"type": "turn_start", "turnNumber": 1}}],
        )
        tasks = sources.collect_tasks(self.repo)
        running_ids = [item["id"] for item in tasks["running"]]
        self.assertIn("T009", running_ids)
        self.assertNotIn("T009", [task["id"] for task in tasks["results"]])
        entry = next(item for item in tasks["running"] if item["id"] == "T009")
        self.assertTrue(entry["stream"].endswith("cmd.out.jsonl"))

    def test_bad_result_json_is_ignored(self) -> None:
        monhelpers.write_json(
            self.repo / ".hydro" / "orch" / "BAD" / "result.json", "{broken"
        )
        tasks = sources.collect_tasks(self.repo)
        self.assertNotIn("BAD", [task["id"] for task in tasks["results"]])


class OfficialParsingTests(unittest.TestCase):
    """collect_official counts statuses and recent records."""

    def setUp(self) -> None:
        self.repo = monhelpers.make_repo(self)
        monhelpers.build_fake_tree(self.repo)

    def test_record_counts(self) -> None:
        official = sources.collect_official(self.repo)
        self.assertTrue(official["available"])
        self.assertEqual(official["records"], 7)
        self.assertEqual(official["statuses"]["hydro_pass"], 2)
        self.assertEqual(official["statuses"]["hydro_fail"], 2)
        self.assertEqual(official["statuses"]["timeout"], 1)
        self.assertEqual(len(official["recent"]), 5)
        last = official["recent"][-1]
        self.assertEqual(last["name"], "test_case_6.py")
        self.assertLessEqual(len(last["error"]), 100)

    def test_baseline_comparison(self) -> None:
        monhelpers.write_json(
            self.repo / "tests" / "orch" / "baseline.json",
            {
                "test_case_0.py": {"status": "hydro_pass", "ran": 1, "failed": 0},
                "test_case_1.py": {"status": "hydro_pass", "ran": 1, "failed": 0},
                "test_case_2.py": {"status": "hydro_fail", "ran": 1, "failed": 1},
            },
        )
        official = sources.collect_official(self.repo)
        self.assertTrue(official["baseline"]["present"])
        self.assertEqual(official["baseline"]["better"], 1)
        self.assertEqual(official["baseline"]["worse"], 1)
        self.assertEqual(official["baseline"]["same"], 1)

    def test_missing_results(self) -> None:
        empty = monhelpers.make_repo(self)
        official = sources.collect_official(empty)
        self.assertFalse(official["available"])
        self.assertEqual(official["records"], 0)


class SnapshotTests(unittest.TestCase):
    """--once on a synthetic repository prints every section."""

    def setUp(self) -> None:
        self.repo = monhelpers.make_repo(self)
        monhelpers.build_fake_tree(self.repo)

    def test_once_prints_all_sections(self) -> None:
        proc = subprocess.run(
            [
                sys.executable,
                str(MONITOR),
                "--once",
                "--repo",
                str(self.repo),
                "--stream",
                str(self.repo / ".hydro" / "orch" / "T003" / "cmd.out.jsonl"),
            ],
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        for heading in SECTION_HEADINGS:
            self.assertIn(heading, proc.stdout)
        self.assertIn("T001", proc.stdout)
        self.assertIn("T002", proc.stdout)
        self.assertIn("test_case_6.py", proc.stdout)
        self.assertNotIn("Traceback", proc.stdout)

    def test_render_text_has_no_raw_script(self) -> None:
        state = sources.collect(self.repo, [])
        text = render.render_text(state)
        self.assertIn(monhelpers.MALICIOUS, text)

    def test_once_without_state_still_prints(self) -> None:
        empty = monhelpers.make_repo(self)
        proc = subprocess.run(
            [sys.executable, str(MONITOR), "--once", "--repo", str(empty)],
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        for heading in SECTION_HEADINGS:
            self.assertIn(heading, proc.stdout)
        self.assertIn("n/a", proc.stdout)

    def test_missing_repo_argument_falls_back(self) -> None:
        proc = subprocess.run(
            [sys.executable, str(MONITOR), "--once", "--repo", "/nonexistent/path"],
            capture_output=True,
            text=True,
            timeout=60,
            cwd=str(monhelpers.MONITOR_DIR),
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("== SYSTEM", proc.stdout)


if __name__ == "__main__":
    unittest.main()


class ResolvedTaskAlertTests(unittest.TestCase):
    """Merged or superseded tasks must not keep red banners alive."""

    def test_merged_and_superseded_tasks_raise_no_alerts(self):
        from monitor import sources

        tasks = {
            "results": [
                {"id": "A", "status": "red", "stages": [{"stage": "build", "status": "fail"}]},
                {"id": "B", "status": "rejected", "stages": []},
                {"id": "C", "status": "red", "stages": []},
                {"id": "D", "status": "red", "merged": True, "stages": []},
            ],
            "ledger": [
                {"id": "A", "status": "merged"},
                {"id": "B", "status": "superseded"},
            ],
        }
        texts = [a["text"] for a in sources.build_alerts(tasks, [], {})]
        self.assertEqual(texts, ["task C is red"])
