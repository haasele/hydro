#!/usr/bin/env python3
"""Differential behaviour suite for the CPython standard library under Hydro.

Each ``tests/modules/<module>.py`` program exercises the public API surface of
one stdlib module and must print deterministic output only.  The program is run
three times:

* under the pinned CPython 3.14.9 oracle,
* under Hydro JIT (``tea infuse``), and
* under Hydro AOT (``tea build`` once, then the produced binary; disable with
  ``--no-aot``).

A module passes when the oracle and every Hydro runner exit 0 with
byte-identical stdout.  The oracle result is cached (keyed by interpreter
version, program name and program digest) so repeated runs cost one Hydro run
per program.

    python3 scripts/module_compat.py                 # every program, JIT + AOT
    python3 scripts/module_compat.py --no-aot        # JIT only
    python3 scripts/module_compat.py --only json,re  # subset
    python3 scripts/module_compat.py --gate          # non-zero on any non-pass
    python3 scripts/module_compat.py --json          # machine-readable summary

Statuses: ``pass``, ``cpython_fail``, ``compile_error``, ``runtime_error``,
``timeout`` and ``output_diff``.  Every Hydro/Tea invocation is wrapped as
``prlimit --as=8000000000 -- timeout 120 <command>`` and runs alone.

Reports are written to ``tests/modules/report.json`` and
``tests/modules/report.md`` (one line of cause per non-passing module).
"""

from __future__ import annotations

import argparse
import difflib
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from collections import Counter
from datetime import datetime, timezone
from pathlib import Path
from typing import Iterable

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
MODULES_DIR = ROOT / "tests" / "modules"
DATA_DIR = MODULES_DIR / "data"
REPORT_JSON = MODULES_DIR / "report.json"
REPORT_MD = MODULES_DIR / "report.md"
CACHE_PATH = MODULES_DIR / ".oracle-cache.json"

TARGET_PYTHON = "3.14.9"
DEFAULT_TIMEOUT = 120.0
ADDRESS_SPACE_LIMIT = "8000000000"
MAX_ERROR_CHARS = 300
MAX_STDOUT_CHARS = 4000
DIFF_LINES = 24
CACHE_VERSION = 1

ANSI_RE = re.compile(r"\x1b\[[0-9;]*m")
HYDRO_CODE_RE = re.compile(r"error\[(HYD\d+)\]")
TRACEBACK_MARKER = "Traceback (most recent call last)"


# --------------------------------------------------------------------- helpers
def log(message: str) -> None:
    print(message, file=sys.stderr, flush=True)


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8", "replace")).hexdigest()


def resolve_executable(value: str | None, env_name: str, candidates: Iterable[Path]) -> Path | None:
    raw = value or os.environ.get(env_name)
    if raw:
        candidate = Path(raw).expanduser()
        return candidate.resolve() if candidate.is_file() and os.access(candidate, os.X_OK) else None
    for candidate in candidates:
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return candidate.resolve()
    return None


def resolve_tea(value: str | None) -> Path:
    tea = resolve_executable(
        value,
        "HYDRO_BIN",
        (
            ROOT.parent / "tea" / "target" / "release" / "tea",
            ROOT.parent / "tea" / "target" / "debug" / "tea",
        ),
    )
    if tea is None:
        raise SystemExit("Hydro binary not found (use --tea or $HYDRO_BIN)")
    return tea


def resolve_cpython(value: str | None) -> Path:
    py = resolve_executable(value, "HYDRO_CPYTHON", ())
    if py is None:
        uv = shutil.which("uv")
        if uv is None:
            raise SystemExit("CPython oracle not found (use --cpython or install uv)")
        proc = subprocess.run(
            [uv, "python", "find", TARGET_PYTHON], capture_output=True, text=True, timeout=60
        )
        first = next((line.strip() for line in proc.stdout.splitlines() if line.strip()), "")
        candidate = Path(first).expanduser()
        if proc.returncode != 0 or not candidate.is_file():
            raise SystemExit(f"cannot find CPython {TARGET_PYTHON}: {proc.stderr.strip()}")
        py = candidate.resolve()
    version = subprocess.run(
        [str(py), "-c", "import sys; print('%d.%d.%d' % sys.version_info[:3])"],
        capture_output=True, text=True, timeout=60,
    ).stdout.strip()
    if version != TARGET_PYTHON:
        raise SystemExit(f"oracle {py} reports {version}; this suite pins {TARGET_PYTHON}")
    return py


def wrapped(cmd: list[str], timeout: float) -> list[str]:
    return [
        "prlimit",
        f"--as={ADDRESS_SPACE_LIMIT}",
        "--",
        "timeout",
        f"{max(1, int(round(timeout)))}",
        *cmd,
    ]


def make_env() -> dict[str, str]:
    env = dict(os.environ)
    for key in ("VIRTUAL_ENV", "CONDA_PREFIX", "PYTHONHOME", "PYTHONPATH",
                "HYDRO_SITE_PACKAGES"):
        env.pop(key, None)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    env["PYTHONHASHSEED"] = "0"
    env["PYTHONIOENCODING"] = "utf-8"
    env["PYTHONUTF8"] = "1"
    env["PYTHONNOUSERSITE"] = "1"
    env["TZ"] = "UTC"
    # stdlib test programs are not written against strict typing.
    env["HYDRO_TYPES"] = "none"
    env.setdefault("NO_COLOR", "1")
    return env


def run_process(cmd: list[str], timeout: float, env: dict[str, str], cwd: Path) -> dict:
    started = time.perf_counter()

    def text(value: object) -> str:
        if value is None:
            return ""
        if isinstance(value, bytes):
            return value.decode("utf-8", "replace")
        return str(value)

    try:
        proc = subprocess.run(
            wrapped(cmd, timeout),
            cwd=str(cwd),
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout + 20,
            stdin=subprocess.DEVNULL,
            env=env,
        )
        return {
            "exit": proc.returncode,
            "stdout": proc.stdout or "",
            "stderr": proc.stderr or "",
            "timed_out": proc.returncode == 124,
            "duration_ms": round((time.perf_counter() - started) * 1000.0, 1),
        }
    except subprocess.TimeoutExpired as exc:
        return {
            "exit": None,
            "stdout": text(exc.stdout),
            "stderr": text(exc.stderr),
            "timed_out": True,
            "duration_ms": round((time.perf_counter() - started) * 1000.0, 1),
        }
    except OSError as exc:
        return {
            "exit": None,
            "stdout": "",
            "stderr": str(exc),
            "timed_out": False,
            "duration_ms": round((time.perf_counter() - started) * 1000.0, 1),
        }


def slim_run(run: dict) -> dict:
    stdout = run.get("stdout") or ""
    stderr = run.get("stderr") or ""
    return {
        "exit": run.get("exit"),
        "timed_out": bool(run.get("timed_out")),
        "duration_ms": run.get("duration_ms"),
        "stdout_sha256": sha256_text(stdout),
        "stdout_bytes": len(stdout.encode("utf-8", "replace")),
        "stdout": stdout[:MAX_STDOUT_CHARS],
        "stderr_tail": stderr[-MAX_STDOUT_CHARS:],
    }


def last_non_empty_line(text: str) -> str:
    for line in reversed((text or "").splitlines()):
        stripped = line.strip()
        if stripped:
            return stripped
    return ""


def extract_error(stderr: str, stdout: str, workdir: Path) -> tuple[str | None, str]:
    text = ANSI_RE.sub("", stderr or "")
    code: str | None = None
    message = ""
    match = HYDRO_CODE_RE.search(text)
    if match:
        code = match.group(1)
        for line in text.splitlines():
            if match.group(0) in line:
                message = line.strip()
                break
    if not message and TRACEBACK_MARKER in text:
        message = last_non_empty_line(text)
    if not message:
        message = last_non_empty_line(text) or last_non_empty_line(stdout or "")
    if workdir:
        message = message.replace(str(workdir), "<tmp>")
    return code, message[:MAX_ERROR_CHARS]


def diff_text(expected: str, actual: str, label: str) -> str:
    diff = list(difflib.unified_diff(
        expected.splitlines(), actual.splitlines(),
        fromfile="cpython", tofile=label, lineterm="", n=2,
    ))
    if len(diff) > DIFF_LINES:
        diff = diff[:DIFF_LINES] + ["… (truncated)"]
    return "\n".join(diff)


def first_diff(expected: str, actual: str) -> str:
    """Return a one-line description of the first differing line."""
    exp_lines = expected.splitlines()
    act_lines = actual.splitlines()
    for index in range(max(len(exp_lines), len(act_lines))):
        want = exp_lines[index] if index < len(exp_lines) else "<missing>"
        got = act_lines[index] if index < len(act_lines) else "<missing>"
        if want != got:
            return "line {}: cpython {!r} != hydro {!r}".format(index + 1, want, got)[:MAX_ERROR_CHARS]
    return "stdout differs"


# ---------------------------------------------------------------------- cache
def load_cache() -> dict:
    try:
        payload = json.loads(CACHE_PATH.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {"version": CACHE_VERSION, "entries": {}}
    if not isinstance(payload, dict) or payload.get("version") != CACHE_VERSION:
        return {"version": CACHE_VERSION, "entries": {}}
    if not isinstance(payload.get("entries"), dict):
        return {"version": CACHE_VERSION, "entries": {}}
    return payload


def save_cache(cache: dict) -> None:
    tmp = CACHE_PATH.with_suffix(".tmp")
    try:
        tmp.write_text(json.dumps(cache, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        os.replace(tmp, CACHE_PATH)
    except OSError:
        pass


def cache_key(program: Path, digest: str) -> str:
    return f"{TARGET_PYTHON}|{program.stem}|{digest}"


# ------------------------------------------------------------------- discovery
def module_name(program: Path) -> str:
    return program.stem


def discover(only: str | None) -> list[Path]:
    programs = sorted(
        p for p in MODULES_DIR.glob("*.py")
        if not p.name.startswith("_") and p.is_file()
    )
    if not only:
        return programs
    tokens = {part.strip() for part in only.split(",") if part.strip()}
    return [p for p in programs if module_name(p) in tokens or module_name(p).replace(".", "_") in tokens]


# ------------------------------------------------------------------------- run
def run_program(program: Path, cpython: Path, tea: Path, timeout: float,
                use_aot: bool, cache: dict, refresh_oracle: bool) -> dict:
    source = program.read_text(encoding="utf-8")
    digest = sha256_text(source)
    key = cache_key(program, digest)
    name = module_name(program)
    with tempfile.TemporaryDirectory(prefix="hydro-modules-") as tmp:
        workdir = Path(tmp)
        script = workdir / "program.py"
        shutil.copyfile(program, script)
        # Programs run from a private temp directory, so a committed data
        # directory (the TLS test certificate) is copied beside them and its
        # location exported to both the oracle and Hydro.
        if DATA_DIR.is_dir():
            shutil.copytree(DATA_DIR, workdir / "data")
        env = make_env()
        env["HYDRO_MODULE_DATA"] = str(workdir / "data")

        oracle = None
        entry = cache.get("entries", {}).get(key)
        if entry is not None and not refresh_oracle and isinstance(entry, dict):
            if all(k in entry for k in ("exit", "stdout", "timed_out")):
                oracle = {
                    "exit": entry["exit"],
                    "stdout": entry["stdout"],
                    "stderr": entry.get("stderr", ""),
                    "timed_out": bool(entry.get("timed_out")),
                    "duration_ms": entry.get("duration_ms"),
                    "cached": True,
                }
        if oracle is None:
            oracle = run_process([str(cpython), str(script)], timeout, env, workdir)
            if not oracle["timed_out"]:
                cache.setdefault("entries", {})[key] = {
                    "exit": oracle["exit"],
                    "stdout": oracle["stdout"],
                    "stderr": oracle["stderr"],
                    "timed_out": oracle["timed_out"],
                    "duration_ms": oracle["duration_ms"],
                }
        if oracle.get("timed_out"):
            return {
                "status": "timeout",
                "detail": f"CPython oracle timed out after {timeout:g}s",
                "first_diff": None,
                "runs": {"cpython": slim_run(oracle), "jit": None, "aot": None},
                "aot_build": None,
            }
        if oracle["exit"] != 0:
            detail = last_non_empty_line(oracle["stderr"]) or f"CPython exited {oracle['exit']}"
            return {
                "status": "cpython_fail",
                "detail": detail[:MAX_ERROR_CHARS],
                "first_diff": None,
                "runs": {"cpython": slim_run(oracle), "jit": None, "aot": None},
                "aot_build": None,
            }

        jit = run_process([str(tea), "infuse", "--color=never", str(script)], timeout, env, workdir)
        aot = None
        build = None
        build_ok = False
        if use_aot:
            binary = workdir / "aot_binary"
            build = run_process(
                [str(tea), "build", "--color=never", str(script), "-o", str(binary)],
                timeout, env, workdir,
            )
            build_ok = (
                not build["timed_out"] and build["exit"] == 0
                and binary.is_file() and os.access(binary, os.X_OK)
            )
            if build_ok:
                aot = run_process([str(binary)], timeout, env, workdir)

        status, detail, first = classify(
            oracle, jit, aot, build, build_ok, use_aot, timeout, workdir,
        )
        return {
            "status": status,
            "detail": detail,
            "first_diff": first,
            "runs": {
                "cpython": slim_run(oracle),
                "jit": slim_run(jit),
                "aot": slim_run(aot) if aot else None,
            },
            "aot_build": slim_run(build) if build else None,
        }


def classify(cpython: dict, jit: dict, aot: dict | None, build: dict | None,
             build_ok: bool, use_aot: bool, timeout: float,
             workdir: Path) -> tuple[str, str | None, str | None]:
    if use_aot and not build_ok:
        if build is None:
            return "compile_error", "AOT build did not run", None
        if build["timed_out"]:
            return "timeout", f"AOT build timed out after {timeout:g}s", None
        code, message = extract_error(build["stderr"], build["stdout"], workdir)
        detail = message or last_non_empty_line(build["stderr"]) or last_non_empty_line(build["stdout"])
        detail = detail or "AOT build produced no executable"
        prefix = "AOT build failed"
        if build["exit"] is not None:
            prefix += f" (exit {build['exit']})"
        if code:
            prefix += f" [{code}]"
        return "compile_error", f"{prefix}: {detail}"[:MAX_ERROR_CHARS], None
    runs = [("jit", jit)] + ([("aot", aot)] if use_aot else [])
    for name, run in runs:
        if run and run["timed_out"]:
            return "timeout", f"{name} timed out after {timeout:g}s", None
    for name, run in runs:
        if run and run["exit"] != 0:
            code, message = extract_error(run["stderr"], run["stdout"], workdir)
            detail = message or f"{name} exited {run['exit']}"
            if code:
                return "compile_error", f"{name}: {detail}"[:MAX_ERROR_CHARS], None
            return "runtime_error", f"{name}: {detail}"[:MAX_ERROR_CHARS], None
    first = None
    for name, run in runs:
        if run and run["stdout"] != cpython["stdout"]:
            diff = diff_text(cpython["stdout"], run["stdout"], name)
            detail = f"{name}: {first_diff(cpython['stdout'], run['stdout'])}"
            return "output_diff", detail[:MAX_ERROR_CHARS], diff
    return "pass", None, first


# ---------------------------------------------------------------------- report
def md_cell(value: object, limit: int | None = None) -> str:
    text = " ".join(str(value).split()) if value is not None else ""
    if limit is not None and len(text) > limit:
        text = text[: limit - 1].rstrip() + "…"
    return text.replace("|", "\\|") or "-"


def render_markdown(meta: dict, results: list[dict], counts: Counter) -> str:
    out = [
        "# Standard-library module behaviour under CPython and Hydro",
        "",
        f"Oracle CPython {TARGET_PYTHON}; Hydro `{Path(meta['tea']).name}`; "
        f"options `{json.dumps(meta['options'], sort_keys=True)}`.",
        "",
        "Each program exercises one module's public API and must print "
        "identical, deterministic stdout under the oracle, Hydro JIT and "
        "(unless `--no-aot`) the AOT binary, all exiting 0.",
        "",
        "## Summary",
        "",
        "| Status | Modules |",
        "| --- | ---: |",
    ]
    for status, count in sorted(counts.items()):
        out.append(f"| {status} | {count} |")
    out.append(f"| **Total** | {len(results)} |")
    out += ["", "## Modules", "",
            "| Module | Status | First difference / cause |",
            "| --- | --- | --- |"]
    for row in results:
        cause = row.get("first_diff") or row.get("detail")
        out.append("| `{}` | {} | {} |".format(
            md_cell(row["module"]), md_cell(row["status"]), md_cell(cause, 160),
        ))
    out.append("")
    return "\n".join(out)


# ------------------------------------------------------------------------ main
def suite(args: argparse.Namespace) -> int:
    tea = resolve_tea(args.tea)
    cpython = resolve_cpython(args.cpython)
    programs = discover(args.only)
    if not programs:
        raise SystemExit("no module programs selected")

    cache = load_cache()
    started = time.perf_counter()
    results = []
    for index, program in enumerate(programs, 1):
        name = module_name(program)
        log(f"[{index}/{len(programs)}] {name}")
        outcome = run_program(program, cpython, tea, args.timeout,
                              not args.no_aot, cache, args.refresh_oracle)
        save_cache(cache)
        row = {
            "module": name,
            "program": str(program.relative_to(ROOT)),
            "status": outcome["status"],
            "detail": outcome["detail"],
            "first_diff": outcome["first_diff"],
            "runs": outcome["runs"],
            "aot_build": outcome["aot_build"],
        }
        results.append(row)
        log(f"  -> {row['status']}" + (f": {row['detail']}" if row.get("detail") else ""))

    counts = Counter(row["status"] for row in results)
    elapsed = round(time.perf_counter() - started, 1)
    meta = {
        "date": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "python": f"CPython {TARGET_PYTHON}",
        "python_executable": str(cpython),
        "tea": str(tea),
        "elapsed_seconds": elapsed,
        "options": {"only": args.only, "timeout": args.timeout, "aot": not args.no_aot},
    }
    payload = {"meta": meta, "counts": dict(sorted(counts.items())), "results": results}
    REPORT_JSON.parent.mkdir(parents=True, exist_ok=True)
    REPORT_JSON.write_text(json.dumps(payload, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    REPORT_MD.write_text(render_markdown(meta, results, counts), encoding="utf-8")
    log(f"modules: {len(results)} ({counts.get('pass', 0)} pass) in {elapsed:g}s -> {REPORT_JSON}")
    if args.gate:
        return 0 if counts.get("pass", 0) == len(results) else 1
    return 0


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(description="Stdlib behaviour: CPython vs Hydro.")
    ap.add_argument("--tea")
    ap.add_argument("--cpython")
    ap.add_argument("--timeout", type=float, default=DEFAULT_TIMEOUT)
    ap.add_argument("--only")
    ap.add_argument("--no-aot", action="store_true")
    ap.add_argument("--gate", action="store_true")
    ap.add_argument("--json", action="store_true",
                    help="print the report JSON to stdout instead of progress")
    ap.add_argument("--refresh-oracle", action="store_true",
                    help="ignore the oracle cache and rerun CPython")
    return ap.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    if args.json:
        quiet = suite(args)
        sys.stdout.write(REPORT_JSON.read_text(encoding="utf-8"))
        return quiet
    return suite(args)


if __name__ == "__main__":
    sys.exit(main())
