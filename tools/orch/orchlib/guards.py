"""Diff guards applied to agent work before the gate runs."""

from __future__ import annotations

import re
from pathlib import Path

from . import git
from .task import Task

RULE_OUTSIDE = "outside_allowed_paths"
RULE_FORBIDDEN = "forbidden_path"
RULE_SKIP_MARKERS = "added_skip_markers"
RULE_DELETED_TESTS = "deleted_tests"
RULE_MAX_FILES = "max_files"

BUILTIN_FORBIDDEN = (
    "tools/orch/",
    "scripts/verify.sh",
    "tests/compat/",
    ".github/",
    "Cargo.lock",
    "AGENTS.md",
    "docs/ARCHITECTURE.md",
    "crates/hydro-ir/src/ir.rs",
    "crates/hydro-ir/src/model.rs",
    "include/hydro_native.h",
)

SKIP_PATTERNS = (
    ("ignore_attribute", re.compile(r"#\[ignore")),
    ("unittest_skip", re.compile(r"@unittest\.skip")),
    ("unittest_expected_failure", re.compile(r"@unittest\.expectedFailure")),
    ("pytest_skip", re.compile(r"pytest\.mark\.skip")),
    ("should_panic", re.compile(r"#\[should_panic")),
    ("minimum_passing", re.compile(r"minimum_passing")),
)

TEST_MARKER_PATTERNS = (
    re.compile(r"#\[test\]"),
    re.compile(r"^\s*def test_"),
)


def effective_forbidden(task: Task) -> list[str]:
    """Return built-in plus task-specific forbidden path prefixes."""
    allowed = {path.rstrip("/") for path in task.allowed_paths}
    result: list[str] = []
    for path in BUILTIN_FORBIDDEN:
        if path == "Cargo.lock" and "Cargo.lock" in allowed:
            continue
        if path not in result:
            result.append(path)
    for path in task.forbidden_paths:
        if path not in result:
            result.append(path)
    return result


def is_under(path: str, prefix: str) -> bool:
    """Return True when path equals prefix or lies below it."""
    clean = prefix.rstrip("/")
    return path == clean or path.startswith(clean + "/")


def changed_files(repo_root: Path, base: str) -> list[str]:
    """Return tracked changes plus untracked files, without duplicates."""
    paths: list[str] = []
    for path in git.diff_name_only(repo_root, base) + git.untracked_files(repo_root):
        if path not in paths:
            paths.append(path)
    return paths


def parse_diff(text: str) -> dict[str, dict[str, list[str]]]:
    """Split a unified diff into added and removed lines per file."""
    changes: dict[str, dict[str, list[str]]] = {}
    current: str | None = None
    in_hunk = False
    for line in text.splitlines():
        if line.startswith("diff --git "):
            header = line[len("diff --git ") :]
            current = header.rsplit(" b/", 1)[1] if " b/" in header else None
            if current is not None:
                changes.setdefault(current, {"added": [], "removed": []})
            in_hunk = False
            continue
        if line.startswith("@@"):
            in_hunk = True
            continue
        if not in_hunk or current is None:
            continue
        if line.startswith("+"):
            changes[current]["added"].append(line[1:])
        elif line.startswith("-"):
            changes[current]["removed"].append(line[1:])
    return changes


def collect_changes(repo_root: Path, base: str) -> dict[str, dict[str, list[str]]]:
    """Return added and removed lines per file, including untracked files."""
    changes = parse_diff(git.diff_text(repo_root, base))
    for path in git.untracked_files(repo_root):
        try:
            content = (repo_root / path).read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        entry = changes.setdefault(path, {"added": [], "removed": []})
        entry["added"].extend(content.splitlines())
    return changes


def check_skip_markers(changes: dict[str, dict[str, list[str]]]) -> list[dict]:
    """Report added lines that disable or weaken tests."""
    violations: list[dict] = []
    for path, lines in changes.items():
        for line in lines["added"]:
            for name, pattern in SKIP_PATTERNS:
                if pattern.search(line):
                    violations.append(
                        {
                            "rule": RULE_SKIP_MARKERS,
                            "path": path,
                            "detail": f"{name}: {line.strip()[:120]}",
                        }
                    )
                    break
    return violations


def check_deleted_tests(changes: dict[str, dict[str, list[str]]]) -> list[dict]:
    """Report a net loss of test markers over the whole diff.

    Counting per file falsely rejects refactors that move tests between files
    (delete a 58-test file, re-add the tests across many new files), so the
    totals are compared over the entire diff.  A violation lists only the
    files that end with fewer markers than they started with.
    """
    total_removed = 0
    total_added = 0
    net_removals: list[str] = []
    for path, lines in changes.items():
        removed = sum(1 for line in lines["removed"] if _is_test_marker(line))
        added = sum(1 for line in lines["added"] if _is_test_marker(line))
        total_removed += removed
        total_added += added
        if removed > added:
            net_removals.append(f"{path} ({removed} removed, {added} added)")
    if total_removed <= total_added:
        return []
    detail = (
        f"{total_removed} test marker(s) removed, {total_added} added overall; "
        "net removals: " + ", ".join(net_removals)
    )
    return [
        {
            "rule": RULE_DELETED_TESTS,
            "path": "",
            "detail": detail,
        }
    ]


def _is_test_marker(line: str) -> bool:
    """Return True when a line declares a test."""
    return any(pattern.search(line) for pattern in TEST_MARKER_PATTERNS)


def run_guards(repo_root: Path, base: str, task: Task) -> list[dict]:
    """Evaluate all guard rules against the worktree."""
    files = changed_files(repo_root, base)
    forbidden = effective_forbidden(task)
    violations: list[dict] = []
    if not files:
        violations.append(
            {
                "rule": "no_changes",
                "path": "",
                "detail": "harness finished without changing any file",
            }
        )
    for path in files:
        if not any(is_under(path, prefix) for prefix in task.allowed_paths):
            violations.append(
                {
                    "rule": RULE_OUTSIDE,
                    "path": path,
                    "detail": "path is outside allowed_paths",
                }
            )
        for prefix in forbidden:
            if is_under(path, prefix):
                violations.append(
                    {
                        "rule": RULE_FORBIDDEN,
                        "path": path,
                        "detail": f"path is under forbidden prefix {prefix}",
                    }
                )
                break
    changes = collect_changes(repo_root, base)
    # Vendored upstream code is copied verbatim: its skip markers are not
    # ours, and its files do not count towards max_files.
    vendored = task.vendored_paths
    own_changes = {
        path: lines
        for path, lines in changes.items()
        if not any(is_under(path, prefix) for prefix in vendored)
    }
    violations.extend(check_skip_markers(own_changes))
    violations.extend(check_deleted_tests(changes))
    counted = [path for path in files if not any(is_under(path, prefix) for prefix in vendored)]
    if len(counted) > task.max_files:
        violations.append(
            {
                "rule": RULE_MAX_FILES,
                "path": "",
                "detail": f"{len(counted)} changed files exceed max_files={task.max_files}",
            }
        )
    return violations
