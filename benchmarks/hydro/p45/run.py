#!/usr/bin/env python3
"""P45 hot-path acceptance runner.

Builds each workload as a release AOT binary with the sibling Tea checkout,
then reports the best wall time of N runs pinned to one core (default: `taskset
-c 2`, best of 3) and the CPython 3.14.9 reference for the same source.

Usage:
    python3 benchmarks/hydro/p45/run.py [--repeats 3] [--cpu 2] [--no-build]
"""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
TEA = ROOT.parent / "tea" / "target" / "release" / "tea"
TARGET_MS = {"matmul": 8.0, "slicing": 12.0, "fstring": 35.0, "sieve": 3.0}
WORKLOADS = {
    "matmul": "matmul.py",
    "slicing": "slicing.py",
    "fstring": "fstr.py",
    "sieve": "sieve.py",
}


def timed(cmd: list[str], repeats: int) -> tuple[float, str]:
    proc = subprocess.run(cmd, capture_output=True, text=True, check=True)
    best = float("inf")
    for _ in range(repeats):
        start = time.perf_counter()
        subprocess.run(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
        best = min(best, (time.perf_counter() - start) * 1000.0)
    return best, proc.stdout.strip()


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--repeats", type=int, default=3)
    parser.add_argument("--cpu", type=int, default=2)
    parser.add_argument("--no-build", action="store_true")
    parser.add_argument("--no-cpython", action="store_true")
    args = parser.parse_args()
    prefix = ["taskset", "-c", str(args.cpu)]
    out_dir = Path(os.environ.get("HYDRO_BENCH_TMP", "/var/tmp")) / f"hydro-p45-{args.cpu}"
    out_dir.mkdir(parents=True, exist_ok=True)
    status = 0
    for name, source in WORKLOADS.items():
        src = HERE / source
        binary = out_dir / name
        if not args.no_build:
            subprocess.run([str(TEA), "build", str(src), "-o", str(binary), "--no-color",
                            "--quiet"], check=True)
        hy_ms, hy_out = timed(prefix + [str(binary)], args.repeats)
        line = f"{name:8s} hydro {hy_ms:7.2f} ms (<= {TARGET_MS[name]:.0f})"
        if not args.no_cpython:
            cp = shutil.which("uv")
            if cp:
                cmd = prefix + [cp, "run", "--python", "3.14.9", "python", "-I", str(src)]
                cp_ms, cp_out = timed(cmd, args.repeats)
                line += f"  cpython {cp_ms:7.2f} ms"
                if cp_out != hy_out:
                    line += "  OUTPUT MISMATCH"
                    status = 1
        if hy_ms > TARGET_MS[name]:
            line += "  OVER TARGET"
            status = 1
        print(line)
    return status


if __name__ == "__main__":
    sys.exit(main())
