#!/usr/bin/env python3
"""Compare sequential, threaded and process Levenshtein runners.

Runs the reference sequential program, the tiled anti-diagonal wavefront and
the independent-pair distribution under CPython 3.14.9 (plus the free-threaded
build when available), Hydro JIT and Hydro AOT.  Prints seconds, speedup over
CPython sequential for the same workload, and effective cores used (child CPU
time / wall time).

Usage:
    python3 benchmarks/hydro/compare_levenshtein.py [--repeats 3]
    uv run --python 3.14.9 benchmarks/hydro/compare_levenshtein.py --quick
"""
from __future__ import annotations

import argparse
import os
import resource
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
HYD = ROOT.parent / "tea" / "target" / "release" / "tea"
RUNTIME_LIB = ROOT / "target" / "release" / "libhydro_runtime.a"
SCRIPT_SEQ = HERE / "levenshtein.py"
SCRIPT_PAR = HERE / "levenshtein_parallel.py"


def log(message: str) -> None:
    print(message, file=sys.stderr, flush=True)


def find_cpython(version: str) -> Path | None:
    proc = subprocess.run(
        ["uv", "python", "find", version],
        capture_output=True,
        text=True,
        timeout=60,
    )
    if proc.returncode != 0:
        return None
    first = next((line.strip() for line in proc.stdout.splitlines() if line.strip()), "")
    candidate = Path(first).expanduser()
    return candidate if candidate.is_file() else None


def find_free_threaded() -> Path | None:
    for version in ("3.14.9t", "3.14t", "3.14.9+freethreaded", "3.14t+freethreaded"):
        py = find_cpython(version)
        if py is None:
            continue
        try:
            proc = subprocess.run(
                [str(py), "-c", "import sys; print(sys.version_info[:2])"],
                capture_output=True,
                text=True,
                timeout=30,
            )
        except (OSError, subprocess.SubprocessError):
            continue
        if proc.returncode == 0 and "(3, 14)" in proc.stdout:
            return py
    return None


def rusage_children_cpu() -> float:
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    return usage.ru_utime + usage.ru_stime


def run_once(cmd: list[str], cwd: Path, timeout: float) -> tuple[str, float, float]:
    before = rusage_children_cpu()
    start = time.perf_counter()
    proc = subprocess.run(
        cmd,
        cwd=cwd,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=timeout,
    )
    wall = time.perf_counter() - start
    cpu = max(0.0, rusage_children_cpu() - before)
    if proc.returncode != 0:
        raise RuntimeError(
            f"command failed ({proc.returncode}): {' '.join(cmd)}\n{proc.stderr[-2000:]}"
        )
    return proc.stdout, wall, cpu


def measure(
    cmd: list[str], cwd: Path, repeats: int, timeout: float, expected: str | None
) -> dict:
    out, wall, cpu = run_once(cmd, cwd, timeout)
    if expected is not None and out != expected:
        return {
            "status": "output_diff",
            "stdout": out,
            "seconds": wall,
            "cores": cpu / wall if wall > 0 else 0.0,
        }
    walls = []
    cores = []
    for _ in range(max(1, repeats)):
        out2, wall2, cpu2 = run_once(cmd, cwd, timeout)
        if out2 != out:
            return {
                "status": "non_deterministic",
                "stdout": out2,
                "seconds": wall2,
                "cores": cpu2 / wall2 if wall2 > 0 else 0.0,
            }
        walls.append(wall2)
        cores.append(cpu2 / wall2 if wall2 > 0 else 0.0)
    return {
        "status": "ok",
        "stdout": out,
        "seconds": statistics.median(walls),
        "cores": statistics.median(cores),
    }


def build_aot(source: Path, out: Path, timeout: float) -> None:
    proc = subprocess.run(
        [
            str(HYD),
            "build",
            str(source),
            "-o",
            str(out),
            "--runtime-lib",
            str(RUNTIME_LIB),
        ],
        cwd=ROOT,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=timeout,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"AOT build failed for {source.name}:\n{proc.stderr[-2000:]}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repeats", type=int, default=3)
    parser.add_argument("--timeout", type=float, default=300.0)
    parser.add_argument("--size", type=int, default=3000)
    parser.add_argument("--pairs", type=int, default=4)
    parser.add_argument("--pairs-size", type=int, default=1500)
    parser.add_argument("--workers", type=int, default=min(8, os.cpu_count() or 4))
    parser.add_argument("--tile", type=int, default=128)
    parser.add_argument("--workload", choices=("all", "single", "pairs"), default="all")
    parser.add_argument("--quick", action="store_true", help="one repetition")
    args = parser.parse_args()
    repeats = 1 if args.quick else args.repeats

    if not HYD.exists():
        log(f"error: {HYD} not found")
        return 2
    if not RUNTIME_LIB.exists():
        log(f"error: {RUNTIME_LIB} missing; cargo build --release -p hydro-runtime")
        return 2
    cpython = find_cpython("3.14.9")
    if cpython is None:
        log("error: CPython 3.14.9 not found via uv")
        return 2
    free_threaded = find_free_threaded()

    py_impls: list[tuple[str, Path]] = [("cpython", cpython)]
    if free_threaded is not None and free_threaded != cpython:
        py_impls.append(("cpython-ft", free_threaded))

    workloads: list[tuple[str, dict[str, list[str]]]] = []
    if args.workload in ("all", "single"):
        workloads.append(
            (
                "single",
                {
                    "sequential": [str(SCRIPT_SEQ), "--size", str(args.size)],
                    "threads-wavefront": [
                        str(SCRIPT_PAR),
                        "--mode",
                        "threads-wavefront",
                        "--size",
                        str(args.size),
                        "--workers",
                        str(args.workers),
                        "--tile",
                        str(args.tile),
                    ],
                    "processes-wavefront": [
                        str(SCRIPT_PAR),
                        "--mode",
                        "processes-wavefront",
                        "--size",
                        str(args.size),
                        "--workers",
                        str(args.workers),
                        "--tile",
                        str(args.tile),
                    ],
                },
            )
        )
    if args.workload in ("all", "pairs"):
        pairs_args = [
            "--size",
            str(args.pairs_size),
            "--pairs",
            str(args.pairs),
        ]
        workloads.append(
            (
                "pairs",
                {
                    "sequential": [str(SCRIPT_PAR), "--mode", "serial-pairs", *pairs_args],
                    "threads-pairs": [
                        str(SCRIPT_PAR),
                        "--mode",
                        "threads-pairs",
                        *pairs_args,
                        "--workers",
                        str(args.workers),
                    ],
                    "processes-pairs": [
                        str(SCRIPT_PAR),
                        "--mode",
                        "processes-pairs",
                        *pairs_args,
                        "--workers",
                        str(args.workers),
                    ],
                },
            )
        )

    rows: list[dict] = []
    with tempfile.TemporaryDirectory(prefix="hydro-lev-compare-") as tmp:
        tmpdir = Path(tmp)
        aot_bins: dict[tuple[str, str], Path] = {}
        templates: dict[tuple[str, str], list[str]] = {}
        for workload_name, modes in workloads:
            for mode_name, script_args in modes.items():
                source = SCRIPT_SEQ if mode_name == "sequential" and workload_name == "single" else SCRIPT_PAR
                key = (source.name, mode_name)
                if key not in aot_bins:
                    out = tmpdir / f"{source.stem}-{mode_name}.bin"
                    try:
                        build_aot(source, out, args.timeout)
                        aot_bins[key] = out
                    except Exception as exc:  # noqa: BLE001
                        log(f"AOT build failed for {source.name}: {exc}")
                        aot_bins[key] = Path()
                if source == SCRIPT_SEQ:
                    templates[(workload_name, mode_name, "hydro-jit")] = [
                        str(HYD),
                        "infuse",
                        "--no-ui",
                        str(SCRIPT_SEQ),
                        *script_args,
                    ]
                else:
                    templates[(workload_name, mode_name, "hydro-jit")] = [
                        str(HYD),
                        "infuse",
                        "--no-ui",
                        str(SCRIPT_PAR),
                        *script_args,
                    ]
                templates[(workload_name, mode_name, "hydro-aot")] = [
                    *([str(aot_bins[key])] if aot_bins[key].exists() else []),
                    *script_args,
                ]

            # Expected output: CPython sequential for this workload.
            expected_cmd = [str(cpython), *modes["sequential"]]
            expected, _, _ = run_once(expected_cmd, ROOT, args.timeout)
            reference_seconds = None
            for impl_name, py in py_impls:
                for mode_name, script_args in modes.items():
                    cmd = [str(py), *script_args]
                    result = measure(cmd, ROOT, repeats, args.timeout, expected)
                    if mode_name == "sequential" and impl_name == "cpython":
                        reference_seconds = result["seconds"]
                    rows.append(
                        {
                            "workload": workload_name,
                            "mode": mode_name,
                            "impl": impl_name,
                            "status": result["status"],
                            "seconds": result["seconds"],
                            "cores": result["cores"],
                            "speedup": 0.0,
                            "output_ok": result["status"] == "ok",
                        }
                    )
            for impl_name in ("hydro-jit", "hydro-aot"):
                for mode_name, script_args in modes.items():
                    cmd = [*templates[(workload_name, mode_name, impl_name)]]
                    if not cmd or (impl_name == "hydro-aot" and not Path(cmd[0]).exists()):
                        rows.append(
                            {
                                "workload": workload_name,
                                "mode": mode_name,
                                "impl": impl_name,
                                "status": "build_failed",
                                "seconds": 0.0,
                                "cores": 0.0,
                                "speedup": 0.0,
                                "output_ok": False,
                            }
                        )
                        continue
                    result = measure(cmd, ROOT, repeats, args.timeout, expected)
                    rows.append(
                        {
                            "workload": workload_name,
                            "mode": mode_name,
                            "impl": impl_name,
                            "status": result["status"],
                            "seconds": result["seconds"],
                            "cores": result["cores"],
                            "speedup": 0.0,
                            "output_ok": result["status"] == "ok",
                        }
                    )
            if reference_seconds and reference_seconds > 0:
                for row in rows:
                    if row["workload"] == workload_name and row["status"] == "ok":
                        row["speedup"] = reference_seconds / row["seconds"]

    print(
        f"Levenshtein comparison: single size={args.size}, pairs={args.pairs} x "
        f"{args.pairs_size}, workers={args.workers}, tile={args.tile}, repeats={repeats}"
    )
    if free_threaded is None:
        print("free-threaded CPython 3.14 build: not available (skipped)")
    print()
    print(
        f"{'workload':<9} {'mode':<20} {'impl':<11} {'seconds':>9} {'speedup':>8} "
        f"{'cores':>6} {'output':>8}  status"
    )
    print("-" * 92)
    for row in rows:
        print(
            f"{row['workload']:<9} {row['mode']:<20} {row['impl']:<11} "
            f"{row['seconds']:>9.4f} {row['speedup']:>7.2f}x {row['cores']:>6.2f} "
            f"{'ok' if row['output_ok'] else 'DIFF':>8}  {row['status']}"
        )
    return 0 if all(row["status"] == "ok" for row in rows) else 1


if __name__ == "__main__":
    raise SystemExit(main())
