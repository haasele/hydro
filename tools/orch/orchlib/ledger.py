"""Append-only run ledger kept in .hydro/orch/ledger.jsonl."""

from __future__ import annotations

import json
from pathlib import Path

LEDGER_REL = Path(".hydro/orch/ledger.jsonl")


def ledger_path(repo_root: Path) -> Path:
    """Return the ledger file path for a repository."""
    return Path(repo_root) / LEDGER_REL


def append_entry(repo_root: Path, entry: dict) -> Path:
    """Append one JSON entry to the ledger and return its path."""
    path = ledger_path(repo_root)
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("a", encoding="utf-8") as handle:
        handle.write(json.dumps(entry, sort_keys=True) + "\n")
    return path


def read_entries(repo_root: Path) -> list[dict]:
    """Read all valid ledger entries in file order."""
    try:
        lines = ledger_path(repo_root).read_text(encoding="utf-8").splitlines()
    except OSError:
        return []
    entries: list[dict] = []
    for line in lines:
        stripped = line.strip()
        if not stripped:
            continue
        try:
            entry = json.loads(stripped)
        except ValueError:
            continue
        if isinstance(entry, dict):
            entries.append(entry)
    return entries


def read_last(repo_root: Path, count: int) -> list[dict]:
    """Return the most recent ledger entries."""
    entries = read_entries(repo_root)
    if count <= 0:
        return []
    return entries[-count:]


def format_entry(entry: dict) -> str:
    """Format one ledger entry as a single readable line."""
    timestamp = str(entry.get("ts", ""))[:19]
    task = str(entry.get("task", "?"))
    status = str(entry.get("status", "?"))
    duration = entry.get("duration_seconds")
    duration_text = f"{duration:.1f}s" if isinstance(duration, (int, float)) else "-"
    cost = entry.get("cost_usd")
    cost_text = f"${cost:.4f}" if isinstance(cost, (int, float)) else "$-"
    head = str(entry.get("head") or "")[:7]
    branch = str(entry.get("branch") or "-")
    return (
        f"{timestamp}  {task:<10}  {status:<8}  {duration_text:>8}  "
        f"{cost_text:>9}  {branch}  {head}"
    )
