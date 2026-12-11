"""Monitor steering: per-task lists, the HTML form and the /api/steer endpoint."""

from __future__ import annotations

import http.client
import json
import threading
import unittest
from pathlib import Path

import monhelpers
import monitor
import render
import sources
from orchlib import control


class SteeringStateTests(unittest.TestCase):
    """collect_tasks exposes steering records and control availability."""

    def setUp(self) -> None:
        self.repo = monhelpers.make_repo(self)
        monhelpers.build_fake_tree(self.repo)
        self.task_dir = self.repo / ".hydro" / "orch" / "T010"
        monhelpers.write_ndjson(
            self.task_dir / "omp.out.jsonl",
            [{"type": "agent_start", "timestamp": "2026-12-10T10:00:00Z"}],
        )
        monhelpers.write_ndjson(
            self.task_dir / "steering.jsonl",
            [
                {"ts": "2026-12-10T10:00:01Z", "kind": "steer", "text": "slow down", "reply": "ok"},
                {
                    "ts": "2026-12-10T10:00:02Z",
                    "kind": "followup",
                    "text": "<script>alert(7)</script>",
                    "reply": "ok",
                },
            ],
        )
        self.server = control.ControlServer(
            control.control_path(self.task_dir), lambda line: "ok"
        )
        self.server.start()
        self.addCleanup(self.server.close)

    def test_running_omp_task_is_listed_with_steering(self) -> None:
        tasks = sources.collect_tasks(self.repo)
        entry = next(item for item in tasks["running"] if item["id"] == "T010")
        self.assertEqual(entry["harness"], "omp")
        self.assertTrue(entry["has_control"])
        self.assertEqual([record["text"] for record in entry["steering"]], [
            "slow down",
            "<script>alert(7)</script>",
        ])

    def test_cmd_task_has_no_control(self) -> None:
        tasks = sources.collect_tasks(self.repo)
        entry = next(item for item in tasks["running"] if item["id"] == "T003")
        self.assertEqual(entry["harness"], "cmd")
        self.assertFalse(entry["has_control"])

    def test_page_has_steer_form_only_for_steerable_tasks(self) -> None:
        state = sources.collect(self.repo, [])
        page = render.render_page(state)
        self.assertIn('<form class="steer" data-task="T010">', page)
        self.assertNotIn('data-task="T003"', page)
        self.assertIn("slow down", page)
        self.assertNotIn("<script>alert(7)</script>", page)
        self.assertIn("&lt;script&gt;alert(7)&lt;/script&gt;", page)
        self.assertIn("/api/steer", page)

    def test_text_view_lists_steering(self) -> None:
        state = sources.collect(self.repo, [])
        text = render.render_text(state)
        self.assertIn("steered [steer]: slow down", text)
        self.assertIn("steered [followup]", text)


class HttpSteerTests(unittest.TestCase):
    """POST /api/steer is localhost-only and forwards to the control socket."""

    def setUp(self) -> None:
        self.repo = monhelpers.make_repo(self)
        monhelpers.build_fake_tree(self.repo)
        self.task_dir = self.repo / ".hydro" / "orch" / "T020"
        self.task_dir.mkdir(parents=True)
        monhelpers.write_ndjson(
            self.task_dir / "omp.out.jsonl",
            [{"type": "agent_start", "timestamp": "2026-12-10T10:00:00Z"}],
        )
        self.lines: list[str] = []

        def handler(line: str) -> str:
            self.lines.append(line)
            return "ok"

        self.control = control.ControlServer(
            control.control_path(self.task_dir), handler
        )
        self.control.start()
        self.addCleanup(self.control.close)
        self.server = monitor.make_server(self.repo, [], 0)
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()
        self.addCleanup(self._stop)
        self.port = self.server.server_address[1]

    def _stop(self) -> None:
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=5)

    def request(
        self,
        method: str,
        path: str,
        body: bytes | None = None,
        headers: dict[str, str] | None = None,
    ) -> tuple[int, bytes]:
        """Perform one HTTP request against the monitor."""
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=10)
        try:
            conn.request(method, path, body=body, headers=headers or {})
            response = conn.getresponse()
            return response.status, response.read()
        finally:
            conn.close()

    def post(
        self,
        payload,
        headers: dict[str, str] | None = None,
        content_type: str = "application/json",
    ) -> tuple[int, dict]:
        """POST one JSON payload to /api/steer."""
        base = {"Content-Type": content_type}
        base.update(headers or {})
        body = payload if isinstance(payload, bytes) else json.dumps(payload).encode("utf-8")
        status, data = self.request("POST", "/api/steer", body, base)
        try:
            return status, json.loads(data)
        except ValueError:
            return status, {"raw": data.decode("utf-8", "replace")}

    def test_steer_forwards_and_returns_ok(self) -> None:
        status, data = self.post({"task": "T020", "message": "keep going"})
        self.assertEqual(status, 200, data)
        self.assertEqual(data, {"ok": True})
        self.assertEqual(self.lines, ["steer keep going"])

    def test_followup_kind_is_accepted(self) -> None:
        status, data = self.post({"task": "T020", "message": "later", "kind": "followup"})
        self.assertEqual(status, 200, data)
        self.assertEqual(self.lines, ["followup later"])

    def test_bad_origin_is_rejected(self) -> None:
        status, _ = self.post(
            {"task": "T020", "message": "x"},
            headers={"Origin": "http://evil.example"},
        )
        self.assertEqual(status, 403)
        self.assertEqual(self.lines, [])

    def test_bad_host_is_rejected(self) -> None:
        status, _ = self.post(
            {"task": "T020", "message": "x"}, headers={"Host": "evil.example"}
        )
        self.assertEqual(status, 403)
        self.assertEqual(self.lines, [])

    def test_local_origin_is_accepted(self) -> None:
        status, data = self.post(
            {"task": "T020", "message": "ok"},
            headers={"Origin": f"http://127.0.0.1:{self.port}"},
        )
        self.assertEqual(status, 200, data)

    def test_unknown_task_is_404(self) -> None:
        status, data = self.post({"task": "T999", "message": "x"})
        self.assertEqual(status, 404)
        self.assertIn("no task directory", data["error"])

    def test_task_without_control_is_409(self) -> None:
        status, data = self.post({"task": "T001", "message": "x"})
        self.assertEqual(status, 409)
        self.assertIn("no live control channel", data["error"])

    def test_invalid_task_id_is_400(self) -> None:
        status, _ = self.post({"task": "../x", "message": "x"})
        self.assertEqual(status, 400)

    def test_empty_message_is_400(self) -> None:
        status, _ = self.post({"task": "T020", "message": "  "})
        self.assertEqual(status, 400)

    def test_wrong_content_type_is_415(self) -> None:
        status, _ = self.post(
            {"task": "T020", "message": "x"}, content_type="text/plain"
        )
        self.assertEqual(status, 415)

    def test_malformed_json_is_400(self) -> None:
        status, _ = self.post(b"{broken")
        self.assertEqual(status, 400)

    def test_get_is_405(self) -> None:
        status, _ = self.request("GET", "/api/steer")
        self.assertEqual(status, 405)

    def test_unknown_post_path_is_404(self) -> None:
        status, _ = self.request(
            "POST", "/api/nope", b"{}", {"Content-Type": "application/json"}
        )
        self.assertEqual(status, 404)


class RpcAgentClassificationTests(unittest.TestCase):
    """The agents table treats an RPC omp as a headless run, not a TUI."""

    def test_rpc_is_not_interactive_and_has_no_argv_prompt(self) -> None:
        argv = ["omp", "--mode", "rpc", "--no-session", "--thinking", "max"]
        self.assertFalse(sources._is_interactive(argv))
        self.assertIsNone(sources._extract_prompt(argv))

    def test_real_rpc_stream_aggregates_as_omp(self) -> None:
        fixture = (
            Path(__file__).resolve().parents[2]
            / "tests"
            / "fixtures"
            / "omp_rpc_excerpt.jsonl"
        )
        info = sources.analyze_stream("T100", fixture)
        self.assertIsNone(info["error"])
        self.assertEqual(info["harness"], "omp")
        self.assertEqual(info["turns"], 1)
        self.assertTrue(info["final"])
        self.assertIn("says: OK", "\n".join(info["events"]))
        self.assertIn("OK", info["assistant_blocks"])


if __name__ == "__main__":
    unittest.main()
