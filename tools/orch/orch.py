#!/usr/bin/env python3
"""Orchestration dispatcher entry point."""

from __future__ import annotations

import argparse
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from orchlib import run as runner


def build_parser() -> argparse.ArgumentParser:
    """Build the command-line parser."""
    parser = argparse.ArgumentParser(
        prog="orch.py",
        description="Run coding-agent tasks through a fixed gate.",
    )
    subparsers = parser.add_subparsers(dest="command", required=True)
    repo_parent = argparse.ArgumentParser(add_help=False)
    repo_parent.add_argument(
        "--repo",
        default=None,
        metavar="PATH",
        help="repository or worktree to operate on (default: current directory)",
    )
    run_parser = subparsers.add_parser(
        "run", parents=[repo_parent], help="run a task file"
    )
    run_parser.add_argument("task_file", help="markdown task file with TOML front matter")
    run_parser.add_argument(
        "--merge", action="store_true", help="fast-forward the original branch after green"
    )
    run_parser.add_argument(
        "--dry-run", action="store_true", help="print the command and prompt, then exit"
    )
    gate_parser = subparsers.add_parser(
        "gate", parents=[repo_parent], help="run gate stages on the current tree"
    )
    gate_parser.add_argument("--task", help="task file that selects the stages")
    gate_parser.add_argument("--base", help="base revision passed for context")
    guards_parser = subparsers.add_parser(
        "guards", parents=[repo_parent], help="run only the diff guards"
    )
    guards_parser.add_argument("--base", required=True, help="base revision to diff against")
    guards_parser.add_argument("--task", required=True, help="task file with path rules")
    ledger_parser = subparsers.add_parser(
        "ledger", parents=[repo_parent], help="show recent ledger entries"
    )
    ledger_parser.add_argument(
        "--last", type=int, default=10, help="number of entries to show (default 10)"
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    """Dispatch to the requested command."""
    parser = build_parser()
    args = parser.parse_args(argv)
    if args.command == "run":
        return runner.cmd_run(args.task_file, args.merge, args.dry_run, args.repo)
    if args.command == "gate":
        return runner.cmd_gate(args.task, args.base, args.repo)
    if args.command == "guards":
        return runner.cmd_guards(args.task, args.base, args.repo)
    if args.command == "ledger":
        return runner.cmd_ledger(args.last, args.repo)
    parser.error(f"unknown command: {args.command}")
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
