"""Liveness-monitor tests for ``scripts/cpython_triage.py``.

The monitor's clock and ``/proc`` sampler are injected, so the rule tests never
spawn a process or read real ``/proc``; one small wiring test runs a sleeping
interpreter through ``run_in_group`` on Linux.
"""

from __future__ import annotations

import os
import sys
import tempfile
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))

import cpython_compat as compat
import cpython_triage


class FakeClock:
    """A monotonic clock the test drives by hand."""

    def __init__(self, now: float = 0.0):
        self.now = now

    def __call__(self) -> float:
        return self.now


def make_monitor(
    tmp: str,
    clock: FakeClock,
    *,
    ticks,
    idle_seconds: float = 15.0,
    stuck_seconds: float = 45.0,
    hard_seconds: float = 60.0,
):
    stdout = Path(tmp) / "hydro.stdout"
    stderr = Path(tmp) / "hydro.stderr"
    stdout.write_bytes(b"")
    stderr.write_bytes(b"")
    return cpython_triage.LivenessMonitor(
        root_pid=4242,
        stdout_path=stdout,
        stderr_path=stderr,
        config=cpython_triage.LivenessConfig(
            idle_seconds=idle_seconds,
            stuck_seconds=stuck_seconds,
            hard_seconds=hard_seconds,
        ),
        clock=clock,
        cpu_sampler=ticks,
    )


def append(path: Path, text: str) -> None:
    with path.open("a", encoding="utf-8") as handle:
        handle.write(text)


class ProcStatTests(unittest.TestCase):
    """Cover /proc/<pid>/stat parsing and unittest progress detection."""

    def test_parse_proc_stat_handles_spaces_and_parens_in_comm(self):
        """The comm field may contain spaces and parentheses."""
        raw = (
            "123 (tea worker (x)) S 7 123 123 0 -1 4194560 "
            "1 2 3 4 50 60 0 0 20 0 1 0\n"
        )
        self.assertEqual(cpython_triage.parse_proc_stat(raw), (7, 123, 110))
        self.assertIsNone(cpython_triage.parse_proc_stat("no comm"))
        self.assertIsNone(cpython_triage.parse_proc_stat("1 (x) S"))

    def test_progress_test_name_variants(self):
        """Verbose unittest lines yield the test id; dots are ignored."""
        self.assertEqual(
            cpython_triage.progress_test_name(
                "test_foo (test.test_mod.Class.test_foo) ... ok"
            ),
            "test_foo",
        )
        self.assertEqual(
            cpython_triage.progress_test_name(
                "test_foo (test.test_mod.Class.test_foo)"
            ),
            "test_foo",
        )
        self.assertEqual(
            cpython_triage.progress_test_name(
                "  test_bar (test.test_x.C.test_bar) ... FAIL"
            ),
            "test_bar",
        )
        self.assertEqual(
            cpython_triage.progress_test_name(
                "ERROR: test_baz (test.test_x.C.test_baz)"
            ),
            "test_baz",
        )
        self.assertIsNone(cpython_triage.progress_test_name("............"))
        self.assertIsNone(cpython_triage.progress_test_name("Ran 4 test(s)"))


class LivenessRuleTests(unittest.TestCase):
    """Cover DEAD, STUCK, HEALTHY and the hard cap."""

    def test_dead_when_no_cpu_and_no_output(self):
        """A silent run with no CPU progress is killed after --idle-seconds."""
        with tempfile.TemporaryDirectory() as tmp:
            clock = FakeClock()
            monitor = make_monitor(tmp, clock, ticks=lambda pid: 100)
            self.assertIsNone(monitor.poll())
            for second in range(1, 15):
                clock.now = float(second)
                self.assertIsNone(monitor.poll(), f"fired early at {second}s")
            clock.now = 15.0
            self.assertEqual(
                monitor.poll(), "idle: no CPU and no output for 15 s"
            )

    def test_dead_ignores_output_growth(self):
        """Any new output keeps a run alive even when CPU stays flat."""
        with tempfile.TemporaryDirectory() as tmp:
            clock = FakeClock()
            monitor = make_monitor(tmp, clock, ticks=lambda pid: 100)
            stdout = Path(tmp) / "hydro.stdout"
            for second in range(1, 40):
                clock.now = float(second)
                append(stdout, f"working {second}\n")
                self.assertIsNone(monitor.poll(), f"fired at {second}s")

    def test_stuck_requires_burning_cpu_and_no_progress(self):
        """CPU-burning runs stop advancing the last progress line."""
        with tempfile.TemporaryDirectory() as tmp:
            clock = FakeClock()
            monitor = make_monitor(
                tmp,
                clock,
                ticks=lambda pid: 1000 + int(clock.now * 10),
                hard_seconds=120.0,
            )
            append(
                Path(tmp) / "hydro.stderr",
                "test_foo (test.test_mod.Class.test_foo) ... ok\n",
            )
            clock.now = 1.0
            self.assertIsNone(monitor.poll())
            self.assertEqual(monitor.last_test, "test_foo")
            clock.now = 45.0
            self.assertIsNone(monitor.poll())
            clock.now = 46.0
            self.assertEqual(
                monitor.poll(), "stuck in test_foo for 45 s"
            )

    def test_stuck_does_not_fire_without_progress_lines(self):
        """A CPU-burning run without verbose progress uses the hard cap."""
        with tempfile.TemporaryDirectory() as tmp:
            clock = FakeClock()
            monitor = make_monitor(
                tmp,
                clock,
                ticks=lambda pid: 1000 + int(clock.now * 10),
                hard_seconds=120.0,
            )
            for second in range(1, 120):
                clock.now = float(second)
                self.assertIsNone(monitor.poll(), f"fired at {second}s")
            clock.now = 120.0
            self.assertEqual(
                monitor.poll(), "hard cap: still running after 120 s"
            )

    def test_healthy_run_uses_the_full_hard_cap(self):
        """New test lines on every poll keep a run alive until the hard cap."""
        with tempfile.TemporaryDirectory() as tmp:
            clock = FakeClock()
            monitor = make_monitor(
                tmp,
                clock,
                ticks=lambda pid: 1000 + int(clock.now * 10),
                hard_seconds=120.0,
            )
            stderr = Path(tmp) / "hydro.stderr"
            for second in range(1, 120):
                clock.now = float(second)
                append(
                    stderr,
                    f"test_case_{second} (test.test_mod.C.test_case_{second}) ... ok\n",
                )
                self.assertIsNone(monitor.poll(), f"fired at {second}s")
            self.assertEqual(monitor.last_test, "test_case_119")
            clock.now = 120.0
            self.assertEqual(
                monitor.poll(), "hard cap: still running after 120 s"
            )

    def test_disabled_rules_leave_only_the_hard_cap(self):
        """0 disables the idle/stuck rules; the hard cap still applies."""
        with tempfile.TemporaryDirectory() as tmp:
            clock = FakeClock()
            monitor = make_monitor(
                tmp,
                clock,
                ticks=lambda pid: 100,
                idle_seconds=0.0,
                stuck_seconds=0.0,
                hard_seconds=30.0,
            )
            for second in range(1, 30):
                clock.now = float(second)
                self.assertIsNone(monitor.poll(), f"fired at {second}s")
            clock.now = 30.0
            self.assertEqual(
                monitor.poll(), "hard cap: still running after 30 s"
            )


@unittest.skipUnless(os.path.isdir("/proc"), "liveness sampling requires /proc")
class RunInGroupWiringTests(unittest.TestCase):
    """The run loop kills an idle process group with the liveness reason."""

    def test_idle_run_is_killed_and_reported(self):
        cpython_triage._STOP.clear()
        with tempfile.TemporaryDirectory() as tmp:
            started = time.monotonic()
            result = cpython_triage.run_in_group(
                [sys.executable, "-c", "import time; time.sleep(10)"],
                cwd=ROOT,
                env=dict(os.environ),
                timeout=30.0,
                min_avail_mb=0,
                stdout_path=Path(tmp) / "out",
                stderr_path=Path(tmp) / "err",
                liveness=cpython_triage.LivenessConfig(
                    idle_seconds=0.5,
                    stuck_seconds=45.0,
                    hard_seconds=30.0,
                ),
            )
            elapsed = __import__("time").monotonic() - started
        self.assertTrue(result["timed_out"])
        self.assertEqual(
            result["timeout_reason"], "idle: no CPU and no output for 0.5 s"
        )
        self.assertLess(elapsed, 8.0)
        self.assertIsNotNone(result["exit"])

    def test_hard_cap_is_reported_through_the_run_loop(self):
        cpython_triage._STOP.clear()
        with tempfile.TemporaryDirectory() as tmp:
            result = cpython_triage.run_in_group(
                [sys.executable, "-c", "import time; time.sleep(10)"],
                cwd=ROOT,
                env=dict(os.environ),
                timeout=30.0,
                min_avail_mb=0,
                stdout_path=Path(tmp) / "out",
                stderr_path=Path(tmp) / "err",
                liveness=cpython_triage.LivenessConfig(
                    idle_seconds=0.0,
                    stuck_seconds=0.0,
                    hard_seconds=0.5,
                ),
            )
        self.assertTrue(result["timed_out"])
        self.assertEqual(
            result["timeout_reason"], "hard cap: still running after 0.5 s"
        )


class ResumeCompatibilityTests(unittest.TestCase):
    """Liveness settings are recorded but never invalidate old checkpoints."""

    def test_record_matches_ignores_liveness_fields(self):
        source = Path("/src/python")
        record = {
            "python_target": compat.TARGET_PYTHON,
            "source": str(source),
            "timeout": 60.0,
            "min_avail_mb": 1500,
            "status": "timeout",
        }
        self.assertTrue(
            cpython_triage.record_matches(
                record, source=source, timeout=60.0, min_avail_mb=1500
            )
        )
        record.update(
            {
                "timeout_reason": "idle: no CPU and no output for 15 s",
                "last_test": "test_signal",
                "idle_seconds": 15.0,
                "stuck_seconds": 45.0,
            }
        )
        self.assertTrue(
            cpython_triage.record_matches(
                record, source=source, timeout=60.0, min_avail_mb=1500
            )
        )
        self.assertFalse(
            cpython_triage.record_matches(
                record, source=source, timeout=120.0, min_avail_mb=1500
            )
        )

    def test_timeout_error_carries_the_reason(self):
        run = {
            "timeout_reason": "stuck in test_foo for 45 s",
            "timed_out": True,
            "mem_killed": False,
            "exit": -15,
        }
        error = cpython_triage.describe_failure(
            "timeout",
            timeout=60.0,
            min_avail_mb=1500,
            cpython_run={},
            hydro_run=run,
            cpython_stderr=Path("/dev/null"),
            cpython_stdout=Path("/dev/null"),
            hydro_stderr=Path("/dev/null"),
            hydro_stdout=Path("/dev/null"),
        )
        self.assertEqual(
            error, "Hydro timed out after 60s — stuck in test_foo for 45 s"
        )


if __name__ == "__main__":
    unittest.main()
