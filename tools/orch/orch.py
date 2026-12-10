#!/usr/bin/env python3
"""Orchestration dispatcher entry point."""

from __future__ import annotations

import argparse
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from orchlib import coord
from orchlib import lane as lane_module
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
    run_parser.add_argument(
        "--mem-max",
        default=None,
        metavar="LIMIT",
        help="per-agent memory limit for harness scopes (default HYDRO_AGENT_MEM_MAX or 18G)",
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
    lane_parser = subparsers.add_parser(
        "lane", help="manage parallel lane worktrees"
    )
    lane_sub = lane_parser.add_subparsers(dest="lane_command", required=True)
    lane_create = lane_sub.add_parser(
        "create", parents=[repo_parent], help="create lane N worktrees"
    )
    lane_create.add_argument("number", metavar="N", help="lane name")
    lane_sub.add_parser("list", parents=[repo_parent], help="list lanes")
    lane_remove = lane_sub.add_parser(
        "remove", parents=[repo_parent], help="remove lane N worktrees"
    )
    lane_remove.add_argument("number", metavar="N", help="lane name")
    lane_remove.add_argument(
        "--force",
        action="store_true",
        help="remove despite changes or a running dispatcher",
    )
    lane_sync = lane_sub.add_parser(
        "sync", parents=[repo_parent], help="merge main into lane N"
    )
    lane_sync.add_argument("number", metavar="N", help="lane name")
    lane_sub.add_parser(
        "status", parents=[repo_parent], help="combined lane result table"
    )
    merge_lane = subparsers.add_parser(
        "merge-lane", parents=[repo_parent], help="merge lane N into main"
    )
    merge_lane.add_argument("number", metavar="N", help="lane name")
    subparsers.add_parser(
        "board", help="show recent board entries and current slot holders"
    )
    say_parser = subparsers.add_parser(
        "say", parents=[repo_parent], help="append a note for the other agents to the board"
    )
    say_parser.add_argument("text", help="note text")
    say_parser.add_argument(
        "--kind",
        choices=coord.BOARD_KINDS,
        default="note",
        help="entry kind (default: note)",
    )
    say_parser.add_argument(
        "--to",
        default=None,
        metavar="TASK",
        help="also steer this running omp task (task id or lane/<N>)",
    )
    steer_parser = subparsers.add_parser(
        "steer", parents=[repo_parent], help="steer a running omp task"
    )
    steer_parser.add_argument("target", metavar="TASK", help="task id or lane/<N>")
    steer_parser.add_argument("message", help="steering message")
    followup_parser = subparsers.add_parser(
        "followup", parents=[repo_parent], help="queue a follow-up for a running omp task"
    )
    followup_parser.add_argument("target", metavar="TASK", help="task id or lane/<N>")
    followup_parser.add_argument("message", help="follow-up message")
    abort_parser = subparsers.add_parser(
        "abort", parents=[repo_parent], help="abort a running omp task"
    )
    abort_parser.add_argument("target", metavar="TASK", help="task id or lane/<N>")
    subparsers.add_parser("slots", help="show build slot holders and waiters")
    with_slot = subparsers.add_parser(
        "with-slot", help="run a command while holding one build slot"
    )
    with_slot.add_argument(
        "argv",
        nargs=argparse.REMAINDER,
        help="command to run after --",
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    """Dispatch to the requested command."""
    parser = build_parser()
    args = parser.parse_args(argv)
    if args.command == "run":
        return runner.cmd_run(
            args.task_file, args.merge, args.dry_run, args.repo, args.mem_max
        )
    if args.command == "gate":
        return runner.cmd_gate(args.task, args.base, args.repo)
    if args.command == "guards":
        return runner.cmd_guards(args.task, args.base, args.repo)
    if args.command == "ledger":
        return runner.cmd_ledger(args.last, args.repo)
    if args.command == "lane":
        if args.lane_command == "create":
            return lane_module.cmd_lane_create(args.number, args.repo)
        if args.lane_command == "list":
            return lane_module.cmd_lane_list(args.repo)
        if args.lane_command == "remove":
            return lane_module.cmd_lane_remove(args.number, args.force, args.repo)
        if args.lane_command == "sync":
            return lane_module.cmd_lane_sync(args.number, args.repo)
        if args.lane_command == "status":
            return lane_module.cmd_lane_status(args.repo)
        parser.error(f"unknown lane command: {args.lane_command}")
    if args.command == "merge-lane":
        return lane_module.cmd_merge_lane(args.number, args.repo)
    if args.command == "board":
        return coord.cmd_board()
    if args.command == "say":
        if args.to:
            return runner.cmd_say_steer(args.text, args.to, args.kind, args.repo)
        return coord.cmd_say(args.text, args.kind)
    if args.command == "steer":
        return runner.cmd_steer(args.target, args.message, args.repo)
    if args.command == "followup":
        return runner.cmd_followup(args.target, args.message, args.repo)
    if args.command == "abort":
        return runner.cmd_abort(args.target, args.repo)
    if args.command == "slots":
        return coord.cmd_slots()
    if args.command == "with-slot":
        return coord.with_slot_main(list(args.argv))
    parser.error(f"unknown command: {args.command}")
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
