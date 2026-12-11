"""HTML escaping and HTTP endpoint tests."""

from __future__ import annotations

import http.client
import json
import threading
import unittest

import monhelpers
import monitor
import render
import sources

REQUIRED_KEYS = {
    "agents",
    "tasks",
    "streams",
    "git",
    "official",
    "system",
    "coord",
    "alerts",
}


class EscapingTests(unittest.TestCase):
    """Untrusted event text never reaches the page unescaped."""

    def setUp(self) -> None:
        self.repo = monhelpers.make_repo(self)
        monhelpers.build_fake_tree(self.repo)
        stream = self.repo / ".hydro" / "orch" / "T003" / "cmd.out.jsonl"
        self.state = sources.collect(self.repo, [stream])

    def test_malicious_text_present_as_plain_string_in_state(self) -> None:
        events = self.state["streams"][0]["events"]
        joined = "\n".join(events)
        self.assertIn(monhelpers.MALICIOUS, joined)

    def test_page_escapes_script_tag(self) -> None:
        page = render.render_page(self.state)
        self.assertNotIn(monhelpers.MALICIOUS, page)
        self.assertIn("&lt;script&gt;alert(1)&lt;/script&gt;", page)

    def test_page_escapes_quotes_and_breaks(self) -> None:
        state = {
            "repo": '"><img src=x onerror=alert(2)>',
            "generated": "now",
            "agents": {"available": True, "processes": [], "tools": {}},
            "tasks": {"available": True, "results": [], "running": [], "ledger": []},
            "streams": [],
            "git": {"ok": False},
            "official": {"available": False},
            "system": {},
            "alerts": [{"level": "red", "text": "<b>boom</b>"}],
        }
        page = render.render_page(state)
        self.assertNotIn("<img src=x", page)
        self.assertNotIn("<b>boom</b>", page)
        self.assertIn("&lt;b&gt;boom&lt;/b&gt;", page)

    def test_alerts_include_failed_stage_and_red_task(self) -> None:
        texts = [alert["text"] for alert in self.state["alerts"]]
        self.assertTrue(any("T002" in text for text in texts))
        self.assertTrue(any("clippy" in text for text in texts))

    def test_no_external_resources(self) -> None:
        page = render.render_page(self.state)
        self.assertNotIn("http://", page.split('<script>')[0].lower())
        self.assertNotIn("https://", page.split('<script>')[0].lower())
        self.assertNotIn("<link", page)


class HttpTests(unittest.TestCase):
    """The state endpoint serves JSON with all required keys."""

    def setUp(self) -> None:
        self.repo = monhelpers.make_repo(self)
        monhelpers.build_fake_tree(self.repo)
        self.stream = self.repo / ".hydro" / "orch" / "T003" / "cmd.out.jsonl"
        self.server = monitor.make_server(self.repo, [self.stream], 0)
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()
        self.addCleanup(self._stop)
        self.port = self.server.server_address[1]

    def _stop(self) -> None:
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=5)

    def request(self, path: str) -> tuple[int, str, bytes]:
        """Perform one localhost GET request."""
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=10)
        try:
            conn.request("GET", path)
            response = conn.getresponse()
            return response.status, response.getheader("Content-Type", ""), response.read()
        finally:
            conn.close()

    def test_state_endpoint(self) -> None:
        status, content_type, body = self.request("/api/state")
        self.assertEqual(status, 200)
        self.assertIn("application/json", content_type)
        state = json.loads(body)
        self.assertTrue(REQUIRED_KEYS.issubset(set(state)))
        self.assertEqual(state["git"]["branch"], "master" if self._git_default_master() else "main")
        task_ids = [task["id"] for task in state["tasks"]["results"]]
        self.assertIn("T002", task_ids)
        streams = state["streams"]
        self.assertEqual(len(streams), 1)
        joined = "\n".join(streams[0]["events"])
        self.assertIn(monhelpers.MALICIOUS, joined)

    def test_index_page_escapes_untrusted_text(self) -> None:
        status, content_type, body = self.request("/")
        self.assertEqual(status, 200)
        self.assertIn("text/html", content_type)
        text = body.decode("utf-8")
        self.assertNotIn(monhelpers.MALICIOUS, text)
        self.assertIn("&lt;script&gt;alert(1)&lt;/script&gt;", text)
        self.assertNotIn("__REPO__", text)
        self.assertNotIn("__SCRIPT__", text)

    def _git_default_master(self) -> bool:
        return (self.repo / ".git" / "refs" / "heads" / "master").exists()

    def test_index_page(self) -> None:
        status, content_type, body = self.request("/")
        self.assertEqual(status, 200)
        self.assertIn("text/html", content_type)
        text = body.decode("utf-8")
        self.assertIn("hydro orch monitor", text)
        self.assertIn("/api/state", text)
        self.assertIn("setInterval", text)
        self.assertIn("scrollTo", text)

    def test_unknown_path_is_404(self) -> None:
        status, _, _ = self.request("/nope")
        self.assertEqual(status, 404)

    def test_binds_localhost_only(self) -> None:
        self.assertEqual(self.server.server_address[0], "127.0.0.1")


if __name__ == "__main__":
    unittest.main()
