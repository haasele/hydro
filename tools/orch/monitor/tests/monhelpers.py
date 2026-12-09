"""Shared helpers for the monitor unittest suite."""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

sys.dont_write_bytecode = True

MONITOR_DIR = Path(__file__).resolve().parents[1]
if str(MONITOR_DIR) not in sys.path:
    sys.path.insert(0, str(MONITOR_DIR))

GIT_ENV = {
    **os.environ,
    "GIT_AUTHOR_NAME": "Monitor Test",
    "GIT_AUTHOR_EMAIL": "monitor@example.com",
    "GIT_COMMITTER_NAME": "Monitor Test",
    "GIT_COMMITTER_EMAIL": "monitor@example.com",
    "GIT_CONFIG_NOSYSTEM": "1",
}

MALICIOUS = "<script>alert(1)</script>"


def make_repo(testcase) -> Path:
    """Create a throwaway git repository and register its cleanup."""
    holder = tempfile.TemporaryDirectory(prefix="monitor-test-")
    testcase.addCleanup(holder.cleanup)
    path = Path(holder.name)
    init_repo(path)
    return path


def init_repo(path: Path) -> None:
    """Initialize a git repository with one commit."""
    subprocess.run(
        ["git", "init", "-q", str(path)], check=True, capture_output=True, env=GIT_ENV
    )
    (path / "README.md").write_text("monitor test\n", encoding="utf-8")
    subprocess.run(
        ["git", "-C", str(path), "add", "."],
        check=True,
        capture_output=True,
        env=GIT_ENV,
    )
    subprocess.run(
        ["git", "-C", str(path), "commit", "-qm", "initial"],
        check=True,
        capture_output=True,
        env=GIT_ENV,
    )


def write_json(path: Path, data) -> Path:
    """Write a JSON value (or raw text) to a file, creating parents."""
    path.parent.mkdir(parents=True, exist_ok=True)
    if isinstance(data, str):
        path.write_text(data, encoding="utf-8")
    else:
        path.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")
    return path


def write_ndjson(path: Path, payloads) -> Path:
    """Write an NDJSON file from dicts or raw strings."""
    path.parent.mkdir(parents=True, exist_ok=True)
    lines = []
    for payload in payloads:
        lines.append(payload if isinstance(payload, str) else json.dumps(payload))
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")
    return path


def write_official_records(repo: Path, count: int = 400) -> list[dict]:
    """Write a synthetic results.jsonl with count records and return them."""
    statuses = [
        "hydro_pass",
        "hydro_fail",
        "expected_fail",
        "timeout",
        "cpython_fail",
        "zero_tests",
    ]
    records = []
    for index in range(count):
        status = statuses[index % len(statuses)]
        record = {
            "name": f"test_case_{index:03d}.py",
            "status": status,
            "error": ""
            if status == "hydro_pass"
            else f"FAILED test_case_{index}: boom {index}",
        }
        if index % 3 == 0:
            record["ran"] = 10 + index
            record["failed"] = 0 if status == "hydro_pass" else 2
        records.append(record)
    write_ndjson(repo / ".hydro" / "official" / "results.jsonl", records)
    return records


def build_fake_tree(repo: Path) -> Path:
    """Create a synthetic .hydro tree with tasks, streams and official data."""
    orch = repo / ".hydro" / "orch"
    write_json(
        orch / "T001" / "result.json",
        {
            "task": "T001",
            "title": "All green task",
            "status": "green",
            "rounds": 0,
            "duration_seconds": 61.2,
            "cost_usd": 1.25,
            "error": None,
            "created_at": "2026-12-09T12:00:00Z",
            "stages": [
                {
                    "stage": "fmt",
                    "status": "pass",
                    "exit_code": 0,
                    "duration_seconds": 1.5,
                    "log": "fmt.log",
                    "note": None,
                },
                {
                    "stage": "nextest",
                    "status": "pass",
                    "exit_code": 0,
                    "duration_seconds": 30.0,
                    "log": "nextest.log",
                    "note": None,
                },
            ],
        },
    )
    write_json(
        orch / "T002" / "result.json",
        {
            "task": "T002",
            "title": "Red task",
            "status": "red",
            "rounds": 2,
            "duration_seconds": 125.0,
            "cost_usd": None,
            "error": "gate stage 'clippy' failed",
            "created_at": "2026-12-09T12:30:00Z",
            "stages": [
                {
                    "stage": "clippy",
                    "status": "fail",
                    "exit_code": 101,
                    "duration_seconds": 4.0,
                    "log": "clippy.log",
                    "note": "cargo exited 101",
                }
            ],
        },
    )
    write_ndjson(
        orch / "T003" / "cmd.out.jsonl",
        [
            {"type": "event", "event": {"type": "run_start", "sessionId": "s1"}},
            {"type": "event", "event": {"type": "turn_start", "turnNumber": 1}},
            {
                "type": "event",
                "event": {
                    "type": "tool_queued",
                    "toolCallId": "c1",
                    "toolName": "bash",
                    "input": {"command": "cargo fmt --all"},
                },
            },
            {
                "type": "event",
                "event": {
                    "type": "tool_completed",
                    "toolCallId": "c1",
                    "toolName": "bash",
                    "result": "formatted 3 files",
                },
            },
            {
                "type": "event",
                "event": {
                    "type": "tool_queued",
                    "toolCallId": "c2",
                    "toolName": "read_file",
                    "input": {"file_path": "notes.txt"},
                },
            },
            {
                "type": "event",
                "event": {
                    "type": "tool_completed",
                    "toolCallId": "c2",
                    "toolName": "read_file",
                    "result": MALICIOUS,
                },
            },
            {"type": "event", "event": {"type": "run_end", "result": {"turnCount": 1}}},
        ],
    )
    write_ndjson(
        orch / "ledger.jsonl",
        [
            {
                "ts": f"2026-12-09T12:{index:02d}:00Z",
                "task": f"T{index:03d}",
                "title": "ledger entry",
                "status": "green",
                "rounds": 0,
                "duration_seconds": float(index),
                "cost_usd": 0.01 * index,
                "gate_failed": [],
            }
            for index in range(25)
        ],
    )
    official = repo / ".hydro" / "official"
    records = [
        {
            "name": f"test_case_{index}.py",
            "status": status,
            "error": f"error {index}" * 20 if status != "hydro_pass" else "",
        }
        for index, status in enumerate(
            [
                "hydro_pass",
                "hydro_fail",
                "hydro_pass",
                "expected_fail",
                "timeout",
                "cpython_fail",
                "hydro_fail",
            ]
        )
    ]
    write_ndjson(official / "results.jsonl", records + ['{"name": "truncated'])
    return repo
