#!/usr/bin/env python3
"""Build and compare the official CPython test baseline.

``relevant`` turns the baseline into the relevance manifest
``tests/orch/relevant.json``: tests whose oracle result is ``expected_fail``
(the CPython oracle fails them in this environment too) or ``cpython_fail``
(the oracle failed while Hydro passed) say nothing about Hydro parity, so they
are excluded from triage runs and gate comparisons.  Every other status
(``hydro_pass``, ``hydro_fail``, ``timeout``, ``zero_tests``, ...) stays
relevant.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

DEFAULT_RESULTS = Path(".hydro/official/results.jsonl")
DEFAULT_OUTPUT = Path("tests/orch/baseline.json")
DEFAULT_RELEVANT = Path("tests/orch/relevant.json")
TARGET_PYTHON = "3.14.9"
EXCLUDED_STATUSES = {
    "expected_fail": "the CPython oracle fails this test in this environment",
    "cpython_fail": "the CPython oracle failed while Hydro passed",
}
COUNT_KEYS = ("ran", "failed", "errors", "skipped")

RAN_RE = re.compile(r"^Ran (\d+) test")
SHIM_FAILED_RE = re.compile(r"^AssertionError: (\d+) test\(s\) failed\b")
FAILED_PARENS_RE = re.compile(r"^FAILED \((.*)\)\s*$")
OK_RE = re.compile(r"^OK\b(?:\s*\(skipped=(\d+)\))?\s*$")
COUNT_RES = {
    "failures": re.compile(r"\bfailures=(\d+)"),
    "errors": re.compile(r"\berrors=(\d+)"),
    "skipped": re.compile(r"\bskipped=(\d+)"),
}


def hydro_section(text: str) -> list[str]:
    """Return the log lines belonging to the Hydro run."""
    lines = text.splitlines()
    start = None
    for index, line in enumerate(lines):
        if line.strip() == "## Hydro":
            start = index + 1
            break
    if start is None:
        return []
    section: list[str] = []
    for line in lines[start:]:
        if line.startswith("## "):
            break
        section.append(line)
    return section


def _count(body: str, name: str, default: int) -> int:
    """Return the number for name= in body, or the default."""
    match = COUNT_RES[name].search(body)
    return int(match.group(1)) if match else default


def parse_counts(text: str) -> dict[str, int | None]:
    """Parse unittest footer counts from the Hydro section of a log."""
    counts: dict[str, int | None] = {key: None for key in COUNT_KEYS}
    for line in hydro_section(text):
        stripped = line.strip()
        ran = RAN_RE.match(stripped)
        if ran:
            counts["ran"] = int(ran.group(1))
            continue
        shim = SHIM_FAILED_RE.match(stripped)
        if shim:
            counts["failed"] = int(shim.group(1))
            continue
        failed = FAILED_PARENS_RE.match(stripped)
        if failed:
            body = failed.group(1)
            counts["failed"] = _count(body, "failures", 0)
            counts["errors"] = _count(body, "errors", 0)
            counts["skipped"] = _count(body, "skipped", 0)
            continue
        ok = OK_RE.match(stripped)
        if ok:
            counts["failed"] = 0
            counts["errors"] = 0
            counts["skipped"] = int(ok.group(1)) if ok.group(1) else 0
    return counts


def read_log(path: str | None) -> str:
    """Read a log file, returning an empty string when it is unavailable."""
    if not isinstance(path, str) or not path:
        return ""
    try:
        return Path(path).read_text(encoding="utf-8", errors="replace")
    except OSError:
        return ""


def build_entry(record: dict) -> dict:
    """Build one baseline entry from a results record and its log."""
    entry: dict[str, object] = {
        "status": record.get("status"),
        "error": record.get("error"),
    }
    entry.update(parse_counts(read_log(record.get("log"))))
    return entry


def read_records(results_path: Path) -> list[dict]:
    """Return valid records from the triage checkpoint."""
    try:
        text = Path(results_path).read_text(encoding="utf-8", errors="replace")
    except OSError as exc:
        raise OSError(f"cannot read results file '{results_path}': {exc}") from exc
    records: list[dict] = []
    for line in text.splitlines():
        stripped = line.strip()
        if not stripped:
            continue
        try:
            record = json.loads(stripped)
        except ValueError:
            continue
        if isinstance(record, dict) and isinstance(record.get("name"), str):
            records.append(record)
    return records


def build_baseline(results_path: Path) -> dict[str, dict]:
    """Build the per-test baseline mapping from the triage checkpoint."""
    entries: dict[str, dict] = {}
    for record in read_records(results_path):
        entries[record["name"]] = build_entry(record)
    return entries


def summary_lines(entries: dict[str, dict]) -> list[str]:
    """Render status counts and footer coverage for the summary table."""
    counts: dict[str, int] = {}
    for entry in entries.values():
        status = entry.get("status")
        label = status if isinstance(status, str) else "unknown"
        counts[label] = counts.get(label, 0) + 1
    lines = [f"{'status':<16}{'tests':>6}"]
    for status in sorted(counts):
        lines.append(f"{status:<16}{counts[status]:>6}")
    lines.append(f"{'total':<16}{len(entries):>6}")
    parsed = sum(1 for entry in entries.values() if entry.get("ran") is not None)
    lines.append(f"parsed footers: {parsed}/{len(entries)}")
    return lines


def cmd_build(results_path: Path, output_path: Path) -> int:
    """Write the baseline file and print its summary table."""
    try:
        entries = build_baseline(results_path)
    except OSError as exc:
        print(f"baseline: error: {exc}", file=sys.stderr)
        return 2
    output_path.parent.mkdir(parents=True, exist_ok=True)
    output_path.write_text(
        json.dumps(entries, indent=2, sort_keys=True, ensure_ascii=False) + "\n",
        encoding="utf-8",
    )
    for line in summary_lines(entries):
        print(line)
    print(f"wrote {output_path} ({len(entries)} entries)")
    return 0


def load_tests(path: Path) -> dict[str, dict]:
    """Load test records from a baseline or compat JSON file."""
    try:
        data = json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        raise OSError(f"cannot read '{path}': {exc}") from exc
    tests = data.get("tests") if isinstance(data, dict) and "tests" in data else data
    if isinstance(tests, list):
        found: dict[str, dict] = {}
        for record in tests:
            if isinstance(record, dict) and isinstance(record.get("name"), str):
                found[record["name"]] = record
        return found
    if isinstance(tests, dict):
        return {name: entry for name, entry in tests.items() if isinstance(entry, dict)}
    return {}


def build_relevant(entries: dict[str, dict]) -> dict:
    """Build the relevance manifest from baseline entries.

    A test is excluded only when its status is ``expected_fail`` or
    ``cpython_fail``: both describe the CPython oracle, not Hydro.  Everything
    else -- including ``timeout`` and ``zero_tests`` -- stays relevant.
    """
    relevant: list[str] = []
    excluded: dict[str, dict] = {}
    for name in sorted(entries):
        entry = entries[name]
        status = entry.get("status") if isinstance(entry, dict) else None
        if status in EXCLUDED_STATUSES:
            error = entry.get("error")
            excluded[name] = {
                "reason": status,
                "first_error": error if isinstance(error, str) and error else None,
            }
        else:
            relevant.append(name)
    return {"python_target": TARGET_PYTHON, "relevant": relevant, "excluded": excluded}


def relevant_counts(manifest: dict) -> tuple[int, int]:
    """Return (relevant, excluded) counts for one manifest."""
    return len(manifest.get("relevant") or []), len(manifest.get("excluded") or {})


def load_relevant(path: Path) -> set[str]:
    """Load the relevant set from a manifest; an empty set when unreadable."""
    try:
        data = json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return set()
    names = data.get("relevant") if isinstance(data, dict) else None
    if not isinstance(names, list):
        return set()
    return {name for name in names if isinstance(name, str)}


def cmd_relevant(baseline_path: Path, output_path: Path) -> int:
    """Write the relevance manifest and print its counts."""
    try:
        entries = load_tests(baseline_path)
    except OSError as exc:
        print(f"baseline: error: {exc}", file=sys.stderr)
        return 2
    manifest = build_relevant(entries)
    output_path.parent.mkdir(parents=True, exist_ok=True)
    output_path.write_text(
        json.dumps(manifest, indent=2, sort_keys=True, ensure_ascii=False) + "\n",
        encoding="utf-8",
    )
    counts: dict[str, int] = {}
    for entry in manifest["excluded"].values():
        counts[entry["reason"]] = counts.get(entry["reason"], 0) + 1
    relevant, excluded = relevant_counts(manifest)
    print(f"relevant: {relevant}")
    for reason in sorted(counts):
        print(f"excluded ({reason}): {counts[reason]}")
    print(f"excluded total: {excluded}")
    print(f"wrote {output_path} ({relevant} relevant, {excluded} excluded)")
    return 0


def compare_baselines(old: dict[str, dict], new: dict[str, dict]) -> list[dict]:
    """Return old hydro_pass tests that are no longer hydro_pass."""
    rows: list[dict] = []
    for name in sorted(old):
        if old[name].get("status") != "hydro_pass":
            continue
        current = new.get(name)
        if not isinstance(current, dict):
            rows.append({"name": name, "status": "missing", "error": "-"})
            continue
        status = current.get("status")
        if status == "hydro_pass":
            continue
        error = current.get("error")
        rows.append(
            {
                "name": name,
                "status": status if isinstance(status, str) else "unknown",
                "error": error if isinstance(error, str) and error else "-",
            }
        )
    return rows


def cmd_compare(old_path: Path, new_path: Path) -> int:
    """Print tests that regressed from hydro_pass to another status."""
    try:
        old = load_tests(old_path)
        new = load_tests(new_path)
    except OSError as exc:
        print(f"baseline: error: {exc}", file=sys.stderr)
        return 2
    rows = compare_baselines(old, new)
    print(f"regressions: {len(rows)}")
    for row in rows:
        error = row["error"].replace("\n", " ")[:160]
        print(f"{row['name']}\t{row['status']}\t{error}")
    return 0


def build_parser() -> argparse.ArgumentParser:
    """Build the command-line parser."""
    parser = argparse.ArgumentParser(
        prog="baseline.py",
        description="Build and compare the official CPython test baseline.",
    )
    subparsers = parser.add_subparsers(dest="command", required=True)
    build_cmd = subparsers.add_parser("build", help="write tests/orch/baseline.json")
    build_cmd.add_argument(
        "--results", default=str(DEFAULT_RESULTS), help="triage checkpoint (JSONL)"
    )
    build_cmd.add_argument(
        "--output", default=str(DEFAULT_OUTPUT), help="baseline file to write"
    )
    compare_parser = subparsers.add_parser("compare", help="list hydro_pass regressions")
    compare_parser.add_argument("--old", required=True, help="previous baseline or compat JSON")
    compare_parser.add_argument(
        "--new", default=str(DEFAULT_OUTPUT), help="new baseline file"
    )
    relevant_parser = subparsers.add_parser(
        "relevant", help="write tests/orch/relevant.json from the baseline"
    )
    relevant_parser.add_argument(
        "--baseline", default=str(DEFAULT_OUTPUT), help="baseline file to read"
    )
    relevant_parser.add_argument(
        "--output", default=str(DEFAULT_RELEVANT), help="relevance manifest to write"
    )
    return parser


def main(argv: list[str] | None = None) -> int:
    """Dispatch to the requested command."""
    parser = build_parser()
    args = parser.parse_args(argv)
    if args.command == "build":
        return cmd_build(Path(args.results), Path(args.output))
    if args.command == "compare":
        return cmd_compare(Path(args.old), Path(args.new))
    if args.command == "relevant":
        return cmd_relevant(Path(args.baseline), Path(args.output))
    parser.error(f"unknown command: {args.command}")
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
