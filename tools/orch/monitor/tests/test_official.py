"""Official triage table, filters, baseline and --all snapshot tests."""

from __future__ import annotations

import http.client
import json
import subprocess
import sys
import threading
import unittest

import monhelpers
import monitor
import render
import sources

MONITOR = monhelpers.MONITOR_DIR / "monitor.py"


class OfficialFullListTests(unittest.TestCase):
    """collect_official keeps every record for the table."""

    def setUp(self) -> None:
        self.repo = monhelpers.make_repo(self)
        monhelpers.write_official_records(self.repo, 400)

    def test_state_has_every_test(self) -> None:
        official = sources.collect_official(self.repo)
        self.assertEqual(official["records"], 400)
        self.assertEqual(len(official["tests"]), 400)
        first = official["tests"][0]
        self.assertEqual(first["name"], "test_case_000.py")
        self.assertEqual(first["status"], "hydro_pass")
        self.assertEqual(first["ran"], 10)
        self.assertEqual(first["failed"], 0)
        self.assertEqual(official["tests"][-1]["name"], "test_case_399.py")
        second = official["tests"][1]
        self.assertIsNone(second["ran"])
        self.assertTrue(second["error"].startswith("FAILED"))

    def test_statuses_and_recent_unchanged(self) -> None:
        official = sources.collect_official(self.repo)
        self.assertEqual(sum(official["statuses"].values()), 400)
        self.assertEqual(len(official["recent"]), 5)
        self.assertEqual(official["recent"][-1]["name"], "test_case_399.py")

    def test_baseline_column_data(self) -> None:
        monhelpers.write_json(
            self.repo / "tests" / "orch" / "baseline.json",
            {
                "test_case_000.py": {"status": "hydro_fail", "ran": 5, "failed": 2},
                "test_case_001.py": {"status": "hydro_pass", "ran": 5, "failed": 0},
            },
        )
        official = sources.collect_official(self.repo)
        self.assertTrue(official["baseline"]["present"])
        relations = {test["name"]: test["vs_baseline"] for test in official["tests"]}
        self.assertEqual(relations["test_case_000.py"], "better")
        self.assertEqual(relations["test_case_001.py"], "worse")
        self.assertEqual(official["baseline"]["better"], 1)
        self.assertEqual(official["baseline"]["worse"], 1)
        page = render.render_page(sources.collect(self.repo, []))
        self.assertIn('data-key="vs_baseline"', page)
        self.assertIn('class="vs better"', page)
        self.assertIn('class="vs worse"', page)

    def test_html_contains_the_full_table(self) -> None:
        state = sources.collect(self.repo, [])
        page = render.render_page(state)
        self.assertIn('id="official-table"', page)
        self.assertIn('id="official-rows"', page)
        start = page.index('id="official-table"')
        end = page.index('id="official-groups"')
        section = page[start:end]
        self.assertEqual(section.count("<tr>"), 401)
        self.assertIn("test_case_000.py", section)
        self.assertIn("test_case_399.py", section)
        self.assertIn('data-status="hydro_fail"', page)
        self.assertIn('id="official-search"', page)
        self.assertIn('id="official-group-toggle"', page)
        for column in ("name", "status", "error", "ran", "failed"):
            self.assertIn(f'data-key="{column}"', page)

    def test_html_truncates_errors_with_tooltip(self) -> None:
        long_error = "A" * 140 + "B" * 60
        monhelpers.write_ndjson(
            self.repo / ".hydro" / "official" / "results.jsonl",
            [{"name": "long.py", "status": "hydro_fail", "error": long_error}],
        )
        page = render.render_page(sources.collect(self.repo, []))
        self.assertIn('title="' + long_error + '"', page)
        self.assertIn(">" + "A" * 140 + "</td>", page)
        self.assertNotIn(">" + long_error + "</td>", page)

    def test_polling_keeps_filter_state(self) -> None:
        page = render.render_page(sources.collect(self.repo, []))
        self.assertIn("officialUI", page)
        self.assertIn("excluded", page)
        self.assertIn("lastSections", page)
        self.assertIn("grouped by first error", page)
        self.assertNotIn("new Date().toISOString()", page)


class OfficialHttpTests(unittest.TestCase):
    """/api/state carries every official test record."""

    def setUp(self) -> None:
        self.repo = monhelpers.make_repo(self)
        monhelpers.write_official_records(self.repo, 400)
        self.server = monitor.make_server(self.repo, [], 0)
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()
        self.addCleanup(self._stop)
        self.port = self.server.server_address[1]

    def _stop(self) -> None:
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=5)

    def request(self, path: str) -> tuple[int, bytes]:
        """Perform one localhost GET request."""
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=10)
        try:
            conn.request("GET", path)
            response = conn.getresponse()
            return response.status, response.read()
        finally:
            conn.close()

    def test_state_has_all_tests(self) -> None:
        status, body = self.request("/api/state")
        self.assertEqual(status, 200)
        state = json.loads(body)
        self.assertEqual(len(state["official"]["tests"]), 400)
        self.assertEqual(state["official"]["tests"][0]["name"], "test_case_000.py")
        self.assertEqual(state["official"]["records"], 400)

    def test_page_contains_all_test_names(self) -> None:
        status, body = self.request("/")
        self.assertEqual(status, 200)
        text = body.decode("utf-8")
        self.assertIn("test_case_000.py", text)
        self.assertIn("test_case_399.py", text)


class OnceAllTests(unittest.TestCase):
    """--once --all prints every official test; --once stays compact."""

    def setUp(self) -> None:
        self.repo = monhelpers.make_repo(self)
        monhelpers.write_official_records(self.repo, 400)

    def run_monitor(self, *args: str) -> subprocess.CompletedProcess:
        """Run the monitor against the synthetic repository."""
        return subprocess.run(
            [sys.executable, str(MONITOR), "--once", "--repo", str(self.repo), *args],
            capture_output=True,
            text=True,
            timeout=60,
        )

    def test_once_all_lists_every_test(self) -> None:
        proc = self.run_monitor("--all")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        lines = [
            line for line in proc.stdout.splitlines()
            if line.strip().startswith("test_case_")
        ]
        self.assertEqual(len(lines), 400)
        self.assertIn("test_case_000.py", proc.stdout)
        self.assertIn("test_case_399.py", proc.stdout)
        self.assertIn("ran=10", proc.stdout)
        self.assertIn("records=400", proc.stdout)

    def test_once_without_all_keeps_compact_summary(self) -> None:
        proc = self.run_monitor()
        self.assertEqual(proc.returncode, 0, proc.stderr)
        lines = [
            line for line in proc.stdout.splitlines()
            if line.strip().startswith("test_case_")
        ]
        self.assertEqual(len(lines), 5)
        self.assertIn("test_case_399.py", proc.stdout)
        self.assertNotIn("test_case_200.py", proc.stdout)


class RelevanceManifestTests(unittest.TestCase):
    """relevant.json drives the header counts and dims excluded tests."""

    def setUp(self) -> None:
        self.repo = monhelpers.make_repo(self)
        monhelpers.write_ndjson(
            self.repo / ".hydro" / "official" / "results.jsonl",
            [
                {"name": "test_pass.py", "status": "hydro_pass"},
                {"name": "test_fail.py", "status": "hydro_fail", "error": "boom"},
                {"name": "test_android.py", "status": "expected_fail", "error": "skipped"},
                {"name": "test_cpython.py", "status": "cpython_fail", "error": "oracle"},
            ],
        )
        monhelpers.write_json(
            self.repo / "tests" / "orch" / "relevant.json",
            {
                "python_target": "3.14.9",
                "relevant": ["test_pass.py", "test_fail.py"],
                "excluded": {
                    "test_android.py": {"reason": "expected_fail"},
                    "test_cpython.py": {"reason": "cpython_fail"},
                },
            },
        )

    def test_state_carries_counts_and_flags(self) -> None:
        official = sources.collect_official(self.repo)
        relevance = official["relevance"]
        self.assertTrue(relevance["present"])
        self.assertEqual(relevance["relevant_total"], 2)
        self.assertEqual(relevance["passes"], 1)
        self.assertEqual(relevance["excluded_count"], 2)
        flags = {test["name"]: test["excluded"] for test in official["tests"]}
        self.assertTrue(flags["test_android.py"])
        self.assertTrue(flags["test_cpython.py"])
        self.assertFalse(flags["test_pass.py"])
        self.assertNotIn("expected_fail", official["statuses"])
        self.assertNotIn("cpython_fail", official["statuses"])

    def test_header_banner_shows_passes_over_total(self) -> None:
        page = render.render_page(sources.collect(self.repo, []))
        self.assertIn('id="relevant"', page)
        self.assertIn("relevant tests: 1/2", page)
        self.assertIn("excluded (dimmed)", page)

    def test_excluded_rows_are_dimmed(self) -> None:
        page = render.render_page(sources.collect(self.repo, []))
        rows = [block for block in page.split("<tr") if "</tr>" in block]
        excluded = [row for row in rows if 'class="excluded"' in row]
        self.assertEqual(len(excluded), 2)
        self.assertTrue(any("test_android.py" in row for row in excluded))
        self.assertFalse(any("test_pass.py" in row for row in excluded))

    def test_text_view_shows_counts(self) -> None:
        text = render.render_text(sources.collect(self.repo, []))
        self.assertIn("relevant tests: 1/2", text)
        self.assertIn("excluded 2 dimmed", text)

    def test_missing_manifest_is_n_a(self) -> None:
        empty = monhelpers.make_repo(self)
        monhelpers.write_official_records(empty, 3)
        official = sources.collect_official(empty)
        self.assertFalse(official["relevance"]["present"])
        page = render.render_page(sources.collect(empty, []))
        self.assertIn("relevant tests: n/a", page)
        self.assertIn("tests/orch/relevant.json missing", page)


class LocalTimeTests(unittest.TestCase):
    """Headers carry local time with an explicit offset instead of UTC Z."""

    def setUp(self) -> None:
        self.repo = monhelpers.make_repo(self)
        self.state = sources.collect(self.repo, [])

    def test_generated_has_offset(self) -> None:
        self.assertRegex(self.state["generated"], r"[+-]\d{2}:\d{2}$")
        self.assertNotIn("Z", self.state["generated"])

    def test_text_header_has_offset(self) -> None:
        first = render.render_text(self.state).splitlines()[0]
        self.assertRegex(first, r"[+-]\d{2}:\d{2}$")
        self.assertNotIn("Z", first)

    def test_page_header_has_offset(self) -> None:
        page = render.render_page(self.state)
        self.assertIn(self.state["generated"], page)
        self.assertIn("localStamp", page)


if __name__ == "__main__":
    unittest.main()
