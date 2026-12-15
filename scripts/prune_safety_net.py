#!/usr/bin/env python3
"""Conservative HS5c safety net for graph pruning.

Builds the committed pruning fixtures with `tea build` twice (default pruned
and `[build] prune = false`), injects a failing `urllib.request.urlopen` error
path into a scratch copy, and runs both binaries with proxy/network settings
pointed at a dead local endpoint. The pruned and unpruned builds must produce
the same exit code, stdout and empty stderr; the pruned binary must stay
smaller. No repository fixture is modified.

Usage:
    python3 scripts/prune_safety_net.py [--tea PATH]
"""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FIXTURES = ("prune_project", "prune_stdlib_project")

INJECTED_ERROR_PATH = """

# HS5c safety net: exercise the network error and lazy traceback/import path.
try:
    import urllib.request

    urllib.request.urlopen("http://127.0.0.1:1/", timeout=0.2)
except Exception as error:
    print("network-error", type(error).__name__)
"""

NETWORK_BLOCK_ENV = {
    "http_proxy": "http://127.0.0.1:1",
    "https_proxy": "http://127.0.0.1:1",
    "HTTP_PROXY": "http://127.0.0.1:1",
    "HTTPS_PROXY": "http://127.0.0.1:1",
    "ALL_PROXY": "http://127.0.0.1:1",
    "all_proxy": "http://127.0.0.1:1",
    "no_proxy": "",
    "NO_PROXY": "",
}


def find_tea(explicit: str | None) -> Path:
    candidates: list[Path] = []
    if explicit:
        candidates.append(Path(explicit))
    for name in ("HYDRO_BIN", "TEA"):
        if value := os.environ.get(name):
            candidates.append(Path(value))
    candidates.extend(
        [
            ROOT.parent / "tea" / "target" / "release" / "tea",
            ROOT.parent / "tea" / "target" / "debug" / "tea",
        ]
    )
    for candidate in candidates:
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return candidate.resolve()
    raise SystemExit(
        "tea binary not found (pass --tea PATH or set HYDRO_BIN/TEA); "
        f"looked in {', '.join(str(candidate) for candidate in candidates)}"
    )


def copy_fixture(source: Path, target: Path) -> None:
    shutil.copytree(
        source, target, ignore=shutil.ignore_patterns(".hydro", ".tea", "__pycache__")
    )


def build(tea: Path, root: Path, output: Path) -> None:
    completed = subprocess.run(
        [str(tea), "build", "--no-cache", "-o", str(output)],
        cwd=root,
        capture_output=True,
        text=True,
        timeout=300,
    )
    if completed.returncode != 0:
        sys.stderr.write(completed.stdout)
        sys.stderr.write(completed.stderr)
        raise SystemExit(
            f"tea build failed in {root} with exit code {completed.returncode}"
        )


def run_binary(binary: Path, root: Path) -> subprocess.CompletedProcess[str]:
    env = os.environ.copy()
    env.update(NETWORK_BLOCK_ENV)
    return subprocess.run(
        [str(binary)],
        cwd=root,
        env=env,
        capture_output=True,
        text=True,
        timeout=60,
    )


def check_fixture(tea: Path, name: str, work: Path) -> tuple[int, int]:
    source = ROOT / "tests" / name
    if not (source / "hydro.toml").is_file():
        raise SystemExit(f"missing pruning fixture {source}")
    pruned_root = work / f"{name}-pruned"
    full_root = work / f"{name}-full"
    copy_fixture(source, pruned_root)
    copy_fixture(source, full_root)

    entry = pruned_root / "executors" / "main.py"
    entry.write_text(entry.read_text() + INJECTED_ERROR_PATH)
    full_entry = full_root / "executors" / "main.py"
    full_entry.write_text(full_entry.read_text() + INJECTED_ERROR_PATH)
    config = full_root / "hydro.toml"
    config.write_text(config.read_text() + "\n[build]\nprune = false\n")

    pruned_bin = work / f"{name}-pruned.bin"
    full_bin = work / f"{name}-full.bin"
    build(tea, pruned_root, pruned_bin)
    build(tea, full_root, full_bin)

    pruned_run = run_binary(pruned_bin, pruned_root)
    full_run = run_binary(full_bin, full_root)
    if pruned_run.returncode != full_run.returncode:
        raise SystemExit(
            f"{name}: exit codes differ (pruned {pruned_run.returncode}, "
            f"unpruned {full_run.returncode})\n"
            f"pruned stderr:\n{pruned_run.stderr}\nunpruned stderr:\n{full_run.stderr}"
        )
    if pruned_run.returncode != 0:
        raise SystemExit(
            f"{name}: binaries failed with {pruned_run.returncode}\n"
            f"pruned stderr:\n{pruned_run.stderr}\nunpruned stderr:\n{full_run.stderr}"
        )
    if pruned_run.stdout != full_run.stdout:
        raise SystemExit(
            f"{name}: stdout differs\n--- pruned ---\n{pruned_run.stdout}"
            f"\n--- unpruned ---\n{full_run.stdout}"
        )
    if pruned_run.stderr or full_run.stderr:
        raise SystemExit(
            f"{name}: stderr differs or is not empty\n"
            f"pruned:\n{pruned_run.stderr}\nunpruned:\n{full_run.stderr}"
        )
    if "network-error" not in pruned_run.stdout:
        raise SystemExit(
            f"{name}: induced urllib error path did not run: {pruned_run.stdout!r}"
        )
    pruned_size = pruned_bin.stat().st_size
    full_size = full_bin.stat().st_size
    if pruned_size >= full_size:
        raise SystemExit(
            f"{name}: pruned binary is not smaller ({pruned_size} >= {full_size})"
        )
    return pruned_size, full_size


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tea", help="path to the tea binary")
    args = parser.parse_args()
    tea = find_tea(args.tea)
    with tempfile.TemporaryDirectory(prefix="hydro-prune-safety-") as temp:
        work = Path(temp)
        for name in FIXTURES:
            pruned_size, full_size = check_fixture(tea, name, work)
            reduction = (full_size - pruned_size) * 100.0 / full_size
            print(
                f"{name}: pruned {pruned_size} B, unpruned {full_size} B "
                f"({reduction:.1f}% smaller), identical output"
            )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
