"""Repository scoping, prompts and harness naming for the agents section."""

from __future__ import annotations

import tempfile
import unittest
from pathlib import Path

import monhelpers
import render
import sources


class ProcessFilterTests(unittest.TestCase):
    """process_relevant keeps only processes tied to this repository."""

    def setUp(self) -> None:
        self.repo = monhelpers.make_repo(self)
        self.root = self.repo.resolve()
        holder = tempfile.TemporaryDirectory(prefix="monitor-worktree-")
        self.addCleanup(holder.cleanup)
        self.worktree = Path(holder.name).resolve()

    def test_cwd_inside_repo_kept(self) -> None:
        self.assertTrue(
            sources.process_relevant(
                ["cmd", "-p", "work"], str(self.repo / "crates"), [self.root]
            )
        )

    def test_cwd_inside_worktree_kept(self) -> None:
        self.assertTrue(
            sources.process_relevant(
                ["cmd"], str(self.worktree), [self.root, self.worktree]
            )
        )

    def test_cwd_outside_dropped(self) -> None:
        self.assertFalse(
            sources.process_relevant(["cmd"], "/tmp", [self.root])
        )
        self.assertFalse(
            sources.process_relevant(["cmd"], "/home", [self.root, self.worktree])
        )

    def test_argv_mentioning_repo_kept(self) -> None:
        self.assertTrue(
            sources.process_relevant(
                ["cmd", "-p", f"edit files in {self.root}"], "/tmp", [self.root]
            )
        )

    def test_daemon_and_worker_dropped(self) -> None:
        self.assertFalse(
            sources.process_relevant(["cmd", "--daemon"], str(self.repo), [self.root])
        )
        self.assertFalse(
            sources.process_relevant(
                ["omp", "worker", "--mode", "json"], str(self.repo), [self.root]
            )
        )

    def test_no_repo_keeps_non_workers(self) -> None:
        self.assertTrue(sources.process_relevant(["cmd"], "/tmp", []))
        self.assertFalse(sources.process_relevant(["cmd", "worker"], "/tmp", []))


class PromptTests(unittest.TestCase):
    """Prompt extraction and harness naming match the harness command lines."""

    def test_prompt_after_print_flags(self) -> None:
        self.assertEqual(
            sources._extract_prompt(["cmd", "-p", "hello there"]), "hello there"
        )
        self.assertEqual(
            sources._extract_prompt(["cmd", "--print", "x", "--yolo"]), "x"
        )
        self.assertEqual(
            sources._extract_prompt(["cmd", "--print=x"]), "x"
        )

    def test_prompt_falls_back_to_last_positional(self) -> None:
        self.assertEqual(
            sources._extract_prompt(["omp", "-p", "--mode", "json", "the prompt"]),
            "the prompt",
        )
        self.assertEqual(
            sources._extract_prompt(["cmd", "last positional"]), "last positional"
        )

    def test_prompt_truncated_to_100(self) -> None:
        self.assertEqual(
            sources._extract_prompt(["cmd", "-p", "B" * 200]), "B" * 100
        )

    def test_command_code_maps_to_cmd(self) -> None:
        self.assertEqual(sources._harness_name(["command-code"]), "cmd")
        self.assertEqual(
            sources._harness_name(["/usr/local/bin/command-code", "--print", "x"]),
            "cmd",
        )
        self.assertEqual(
            sources._harness_name(["/usr/bin/node", "/opt/command-code/index.js"]),
            "cmd",
        )
        self.assertIsNone(sources._harness_name(["bash", "-c", "cmd -p x"]))

    def test_cwd_display_is_relative_to_repo(self) -> None:
        repo = Path("/home/example/hydro")
        self.assertEqual(
            sources._cwd_display("/home/example/hydro/tools/orch", repo),
            "tools/orch",
        )
        self.assertEqual(sources._cwd_display("/home/example/hydro", repo), ".")
        self.assertEqual(sources._cwd_display("/tmp/elsewhere", repo), "/tmp/elsewhere")
        self.assertEqual(sources._cwd_display(None, repo), "n/a")


class RecordProcessTests(unittest.TestCase):
    """_record_process filters and annotates agent records."""

    def setUp(self) -> None:
        self.repo = monhelpers.make_repo(self)
        self.tools = {"cargo": {"count": 0, "longest": None}}

    def test_relevant_agent_gets_cwd(self) -> None:
        processes: list[dict] = []
        sources._record_process(
            ["cmd", "-p", "do it"],
            42,
            3.0,
            processes,
            self.tools,
            [self.repo.resolve()],
            self.repo,
            str(self.repo / "tools"),
        )
        self.assertEqual(len(processes), 1)
        self.assertEqual(processes[0]["harness"], "cmd")
        self.assertEqual(processes[0]["prompt"], "do it")
        self.assertEqual(processes[0]["cwd"], "tools")

    def test_worker_agent_dropped(self) -> None:
        processes: list[dict] = []
        sources._record_process(
            ["cmd", "--worker"],
            43,
            3.0,
            processes,
            self.tools,
            [self.repo.resolve()],
            self.repo,
            str(self.repo),
        )
        self.assertEqual(processes, [])

    def test_outside_agent_dropped(self) -> None:
        processes: list[dict] = []
        sources._record_process(
            ["cmd", "-p", "elsewhere"],
            44,
            3.0,
            processes,
            self.tools,
            [self.repo.resolve()],
            self.repo,
            "/tmp",
        )
        self.assertEqual(processes, [])

    def test_html_agent_table_has_cwd_column(self) -> None:
        state = {
            "repo": str(self.repo),
            "generated": "now",
            "agents": {
                "available": True,
                "processes": [
                    {
                        "pid": 7,
                        "harness": "cmd",
                        "elapsed": "3s",
                        "cwd": "tools/orch",
                        "prompt": "do it",
                    }
                ],
                "tools": {},
            },
            "tasks": {"available": False},
            "streams": [],
            "git": {"ok": False},
            "official": {"available": False},
            "system": {},
            "alerts": [],
        }
        page = render.render_page(state)
        self.assertIn("<th>cwd</th>", page)
        self.assertIn("<td>tools/orch</td>", page)


if __name__ == "__main__":
    unittest.main()
