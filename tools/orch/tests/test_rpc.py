"""omp RPC harness runs: prompt over stdin, prompt_result end detection, steering."""

from __future__ import annotations

import json
import os
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

TESTS_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(TESTS_DIR.parent))
sys.path.insert(0, str(TESTS_DIR))

from helpers import make_fake_harness
from orchlib import control, harness
from orchlib.task import Task
from rpc_fakes import make_fake_rpc_omp, read_log


def make_task(minutes: float = 5.0, harness_name: str = "omp") -> Task:
    """Build a minimal task for harness runs."""
    return Task(
        id="T100",
        title="RPC task",
        harness=harness_name,
        allowed_paths=["allowed.txt"],
        gate=[],
        max_minutes=minutes,
    )


def wait_for_socket(path: Path, timeout: float = 20.0) -> bool:
    """Wait until the control socket appears."""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if path.is_socket():
            return True
        time.sleep(0.02)
    return False


class RpcHarnessFixture(unittest.TestCase):
    """A throwaway repo, fake omp and a task directory."""

    def setUp(self) -> None:
        holder = tempfile.TemporaryDirectory(prefix="orch-rpc-")
        self.addCleanup(holder.cleanup)
        self.root = Path(holder.name)
        self.repo = self.root / "repo"
        self.repo.mkdir()
        self.bin = self.root / "bin"
        make_fake_rpc_omp(self.bin)
        self.command_log = self.root / "commands.jsonl"
        self.task_dir = self.root / "state"
        self.env = os.environ.copy()
        self.env["PATH"] = str(self.bin) + os.pathsep + self.env.get("PATH", "")
        self.env["FAKE_OMP_LOG"] = str(self.command_log)
        patcher = mock.patch.dict(os.environ, {"HYDRO_ORCH_SCOPE": "off"})
        patcher.start()
        self.addCleanup(patcher.stop)

    def run_harness(
        self, mode: str = "immediate", minutes: float = 5.0, prompt: str = "the prompt"
    ) -> harness.HarnessRun:
        """Run one fake RPC harness to completion."""
        env = dict(self.env)
        env["FAKE_OMP_MODE"] = mode
        return harness.run_harness(
            make_task(minutes), prompt, self.repo, self.task_dir, 0, env=env
        )

    def start_harness(self, mode: str, minutes: float = 5.0) -> tuple:
        """Start a harness run in a thread and return (thread, holder)."""
        holder: dict = {}

        def target() -> None:
            holder["run"] = self.run_harness(mode, minutes)

        thread = threading.Thread(target=target, daemon=True)
        thread.start()
        return thread, holder


class RpcRunTests(RpcHarnessFixture):
    """The dispatcher drives omp through its RPC stdin/stdout protocol."""

    def test_immediate_prompt_result_ends_the_run(self) -> None:
        run = self.run_harness("immediate", prompt="orchestrate\n\nDo it.")
        self.assertEqual(run.exit_code, 0, run.error)
        self.assertFalse(run.timed_out)
        self.assertIsNone(run.error)
        self.assertAlmostEqual(run.cost_usd, 0.02)
        self.assertEqual(run.total_tokens, 15)
        events = [
            json.loads(line)
            for line in (self.task_dir / "omp.out.jsonl").read_text(
                encoding="utf-8"
            ).splitlines()
        ]
        types = [event.get("type") for event in events]
        self.assertEqual(types[0], "ready")
        self.assertIn("prompt_result", types)
        prompts = [
            entry for entry in read_log(self.command_log) if entry.get("kind") == "prompt"
        ]
        self.assertEqual(len(prompts), 1)
        self.assertEqual(prompts[0]["id"], "orch-prompt-0")
        self.assertEqual(prompts[0]["message"], "orchestrate\n\nDo it.")
        self.assertFalse((self.task_dir / "control").exists())

    def test_large_prompt_is_read_back_from_its_file(self) -> None:
        text = "x" * (harness.PROMPT_FILE_LIMIT + 10)
        prompt_file = self.task_dir / "prompt.txt"
        prompt_file.parent.mkdir(parents=True, exist_ok=True)
        prompt_file.write_text(text, encoding="utf-8")
        run = self.run_harness("immediate", prompt="@" + str(prompt_file))
        self.assertEqual(run.exit_code, 0, run.error)
        prompts = [
            entry for entry in read_log(self.command_log) if entry.get("kind") == "prompt"
        ]
        self.assertEqual(prompts[0]["message"], text)

    def test_process_exit_ends_the_run_without_prompt_result(self) -> None:
        run = self.run_harness("exit")
        self.assertEqual(run.exit_code, 3)
        self.assertFalse(run.timed_out)
        text = (self.task_dir / "omp.out.jsonl").read_text(encoding="utf-8")
        self.assertNotIn('"prompt_result"', text)

    def test_session_settled_is_awaited(self) -> None:
        started = time.monotonic()
        run = self.run_harness("settle")
        duration = time.monotonic() - started
        self.assertEqual(run.exit_code, 0, run.error)
        self.assertGreaterEqual(duration, 0.28)
        text = (self.task_dir / "omp.out.jsonl").read_text(encoding="utf-8")
        self.assertIn('"session_settled"', text)

    def test_rejected_prompt_ends_the_run_with_an_error(self) -> None:
        run = self.run_harness("reject")
        self.assertEqual(run.error, "bad prompt")
        self.assertEqual(run.exit_code, 0)

    def test_timeout_kills_the_harness_and_removes_the_socket(self) -> None:
        run = self.run_harness("hang", minutes=0.02)
        self.assertTrue(run.timed_out)
        self.assertIsNotNone(run.exit_code)
        self.assertFalse((self.task_dir / "control").exists())

    def test_cmd_harness_has_no_control_channel(self) -> None:
        fake = self.root / "cmdbin"
        make_fake_harness(fake, name="cmd")
        env = dict(self.env)
        env["PATH"] = str(fake) + os.pathsep + env.get("PATH", "")
        run = harness.run_harness(
            make_task(harness_name="cmd"), "the prompt", self.repo, self.task_dir, 0, env=env
        )
        self.assertEqual(run.exit_code, 0, run.error)
        self.assertFalse((self.task_dir / "control").exists())
        self.assertIsNone(run.oom_killed)


class SteeringTests(RpcHarnessFixture):
    """The control socket forwards steer/followup/abort into RPC commands."""

    def start_and_wait(self, mode: str) -> tuple:
        thread, holder = self.start_harness(mode)
        path = self.task_dir / "control"
        self.assertTrue(wait_for_socket(path), "control socket never appeared")
        self.addCleanup(lambda: thread.join(timeout=20))
        return thread, holder, path

    def test_steer_is_forwarded_and_logged(self) -> None:
        thread, holder, path = self.start_and_wait("steer")
        reply = control.send(path, "steer use smaller steps\nplease")
        self.assertEqual(reply, "ok")
        thread.join(timeout=20)
        self.assertFalse(thread.is_alive())
        self.assertEqual(holder["run"].exit_code, 0, holder["run"].error)
        steers = [
            entry for entry in read_log(self.command_log) if entry.get("kind") == "steer"
        ]
        self.assertEqual(steers[0]["message"], "use smaller steps please")
        log = control.read_log(self.task_dir)
        self.assertEqual(log[-1]["kind"], "steer")
        self.assertEqual(log[-1]["text"], "use smaller steps please")
        self.assertEqual(log[-1]["reply"], "ok")
        self.assertEqual(log[-1]["round"], 0)

    def test_followup_maps_to_follow_up(self) -> None:
        thread, holder, path = self.start_and_wait("followup")
        self.assertEqual(control.send(path, "followup run the gate"), "ok")
        thread.join(timeout=20)
        self.assertFalse(thread.is_alive())
        followups = [
            entry
            for entry in read_log(self.command_log)
            if entry.get("kind") == "follow_up"
        ]
        self.assertEqual(followups[0]["message"], "run the gate")
        self.assertEqual(control.read_log(self.task_dir)[-1]["kind"], "followup")

    def test_abort_maps_to_abort_and_run_reports_aborted(self) -> None:
        thread, holder, path = self.start_and_wait("hang")
        self.assertEqual(control.send(path, "abort"), "ok")
        thread.join(timeout=20)
        self.assertFalse(thread.is_alive())
        self.assertEqual(holder["run"].exit_code, 0, holder["run"].error)
        text = (self.task_dir / "omp.out.jsonl").read_text(encoding="utf-8")
        self.assertIn('"status": "aborted"', text)

    def test_unknown_command_reports_an_error(self) -> None:
        thread, holder, path = self.start_and_wait("steer")
        reply = control.send(path, "dance now")
        self.assertTrue(reply.startswith("err: unknown command"))
        self.assertEqual(control.send(path, "steer finish"), "ok")
        thread.join(timeout=20)
        self.assertFalse(thread.is_alive())

    def test_empty_steer_is_rejected(self) -> None:
        thread, holder, path = self.start_and_wait("steer")
        self.assertEqual(control.send(path, "steer"), "err: empty message")
        self.assertEqual(control.send(path, "steer finish"), "ok")
        thread.join(timeout=20)
        self.assertFalse(thread.is_alive())


class RpcFixtureTests(unittest.TestCase):
    """A real captured RPC stream keeps the accounting parser working."""

    def test_real_rpc_stream_is_parsed(self) -> None:
        fixture = TESTS_DIR / "fixtures" / "omp_rpc_excerpt.jsonl"
        events = [
            json.loads(line)
            for line in fixture.read_text(encoding="utf-8").splitlines()
            if line.strip()
        ]
        self.assertEqual(events[0]["type"], "ready")
        types = {event.get("type") for event in events}
        for expected in ("ready", "response", "agent_end", "prompt_result"):
            self.assertIn(expected, types)
        numbers = harness.parse_harness_output(fixture)
        self.assertAlmostEqual(numbers["cost_usd"], 0.0014757)
        self.assertEqual(numbers["input_tokens"], 9826)
        self.assertEqual(numbers["output_tokens"], 3)
        self.assertEqual(numbers["total_tokens"], 9829)
        self.assertEqual(numbers["cache_read_tokens"], 0)

    def test_prompt_result_and_session_settled_end_detection(self) -> None:
        senders: list[dict] = []
        lines = iter(
            [
                json.dumps(
                    {
                        "type": "prompt_result",
                        "id": "orch-prompt-0",
                        "status": "completed",
                        "sessionSettled": False,
                    }
                )
                + "\n",
                json.dumps({"type": "session_settled"}) + "\n",
            ]
        )
        reader = harness._RpcEventReader(
            lines, mock.Mock(), "orch-prompt-0", senders.append, mock.Mock()
        )
        reader._handle_line(next(lines))
        self.assertFalse(reader.finished.is_set())
        reader._handle_line(next(lines))
        self.assertTrue(reader.finished.is_set())

    def test_extension_dialogs_are_cancelled(self) -> None:
        senders: list[dict] = []
        reader = harness._RpcEventReader(
            iter([]), mock.Mock(), "orch-prompt-0", senders.append, mock.Mock()
        )
        reader._handle_line(
            json.dumps(
                {
                    "type": "extension_ui_request",
                    "id": "q1",
                    "method": "confirm",
                    "title": "ok?",
                    "message": "go?",
                }
            )
        )
        self.assertEqual(
            senders,
            [{"type": "extension_ui_response", "id": "q1", "cancelled": True}],
        )
        senders.clear()
        reader._handle_line(
            json.dumps(
                {"type": "extension_ui_request", "id": "w1", "method": "setWidget"}
            )
        )
        self.assertEqual(senders, [])


if __name__ == "__main__":
    unittest.main()
