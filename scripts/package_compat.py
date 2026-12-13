#!/usr/bin/env python3
"""Differential compatibility suite for the top-100 PyPI applications.

Each application in ``tests/packages/<app>/app.py`` must print identical,
deterministic stdout under three runners:

* the pinned CPython 3.14.9 oracle,
* Hydro JIT (``tea infuse``), and
* Hydro AOT (``tea build`` once, then the produced binary),

and all three must exit 0. The package list, ranking date, pinned versions and
wheel digests live under the ``apps`` key of ``benchmarks/ecosystem/pins.json``;
statuses for packages that are deliberately not run (``no_wheel``,
``not_testable_offline``) are recorded there too.

    python3 scripts/package_compat.py --install      # install the pinned apps tree
    python3 scripts/package_compat.py --pin          # resolve versions + wheel digests
    python3 scripts/package_compat.py                # run every app
    python3 scripts/package_compat.py --only requests,jinja2 --no-aot
    python3 scripts/package_compat.py --gate

Every Hydro/Tea invocation is wrapped as
``prlimit --as=8000000000 -- timeout 120 <command>`` and runs alone.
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
import urllib.request
from collections import Counter
from datetime import datetime, timezone
from pathlib import Path
from typing import Iterable

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
BENCH_DIR = ROOT / "benchmarks" / "ecosystem"
PINS_PATH = BENCH_DIR / "pins.json"
APPS_DIR = ROOT / "tests" / "packages"
REPORT_JSON = APPS_DIR / "report.json"
REPORT_MD = APPS_DIR / "report.md"

TARGET_PYTHON = "3.14.9"
DEFAULT_TIMEOUT = 120.0
ADDRESS_SPACE_LIMIT = "8000000000"
MAX_ERROR_CHARS = 300
MAX_STDOUT_CHARS = 4000
DIFF_LINES = 24

ANSI_RE = re.compile(r"\x1b\[[0-9;]*m")
HYDRO_CODE_RE = re.compile(r"error\[(HYD\d+)\]")
TRACEBACK_MARKER = "Traceback (most recent call last)"

RUNNABLE = {"pass", "cpython_fail", "compile_error", "runtime_error", "timeout",
            "output_diff", "pin_mismatch"}
SKIP = {"no_wheel", "not_testable_offline"}


# --------------------------------------------------------------------- helpers
def log(message: str) -> None:
    print(message, file=sys.stderr, flush=True)


def normalized_name(name: str) -> str:
    return re.sub(r"[-_.]+", "-", name).strip().lower()


def app_dir(name: str) -> Path:
    return APPS_DIR / re.sub(r"[-.]+", "_", name).lower()


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8", "replace")).hexdigest()


def load_pins() -> dict:
    with PINS_PATH.open(encoding="utf-8") as handle:
        return json.load(handle)


def save_pins(pins: dict) -> None:
    PINS_PATH.write_text(json.dumps(pins, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


def apps_section(pins: dict) -> dict:
    section = pins.get("apps")
    if not isinstance(section, dict) or not isinstance(section.get("packages"), list):
        raise SystemExit("pins.json has no `apps.packages` section")
    return section


def resolve_executable(cli_value: str | None, env_name: str, candidates: Iterable[Path]) -> Path | None:
    raw = cli_value or os.environ.get(env_name)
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
            [uv, "python", "find", TARGET_PYTHON], capture_output=True, text=True, timeout=30
        )
        first = next((line.strip() for line in proc.stdout.splitlines() if line.strip()), "")
        candidate = Path(first).expanduser()
        if proc.returncode != 0 or not candidate.is_file():
            raise SystemExit(f"cannot find CPython {TARGET_PYTHON}: {proc.stderr.strip()}")
        py = candidate.resolve()
    version = subprocess.run(
        [str(py), "-c", "import sys; print('%d.%d.%d' % sys.version_info[:3])"],
        capture_output=True, text=True, timeout=30,
    ).stdout.strip()
    if version != TARGET_PYTHON:
        raise SystemExit(f"oracle {py} reports {version}; this suite pins {TARGET_PYTHON}")
    return py


def resolve_site(section: dict, cli_value: str | None) -> Path:
    raw = cli_value or os.environ.get("HYDRO_ECOSYSTEM_SITE_PACKAGES") or section.get("site_packages")
    if not raw:
        raise SystemExit("no site-packages tree configured")
    site = Path(raw).expanduser()
    if not site.is_absolute():
        site = ROOT / site
    return site.resolve()


def wrapped(cmd: list[str], timeout: float) -> list[str]:
    return [
        "prlimit",
        f"--as={ADDRESS_SPACE_LIMIT}",
        "--",
        "timeout",
        f"{max(1, int(round(timeout)))}",
        *cmd,
    ]


def make_env(site: Path) -> dict[str, str]:
    env = dict(os.environ)
    env["PYTHONPATH"] = str(site)
    env["HYDRO_SITE_PACKAGES"] = str(site)
    for key in ("VIRTUAL_ENV", "CONDA_PREFIX", "PYTHONHOME"):
        env.pop(key, None)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    env["PYTHONHASHSEED"] = "0"
    env["PYTHONIOENCODING"] = "utf-8"
    env["PYTHONUTF8"] = "1"
    env["PYTHONNOUSERSITE"] = "1"
    # Third-party applications are not written against strict typing.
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


# ------------------------------------------------------------------- installed
def scan_site(site: Path) -> dict[str, dict]:
    found: dict[str, dict] = {}
    for dist_info in sorted(site.glob("*.dist-info")):
        metadata = dist_info / "METADATA"
        if not metadata.is_file():
            continue
        name = version = None
        with metadata.open(encoding="utf-8", errors="replace") as handle:
            for line in handle:
                if name is None and line.startswith("Name:"):
                    name = line.split(":", 1)[1].strip()
                elif version is None and line.startswith("Version:"):
                    version = line.split(":", 1)[1].strip()
                if name and version:
                    break
        if name and version:
            found.setdefault(normalized_name(name), {
                "name": name, "version": version,
                "dist_info": dist_info.name, "path": dist_info, "site": site,
            })
    return found


def is_native(dist_info: Path, top_level: str | None) -> bool:
    record = dist_info / "RECORD"
    if record.is_file():
        with record.open(encoding="utf-8", errors="replace") as handle:
            for line in handle:
                path = line.split(",", 1)[0]
                if path.endswith((".so", ".pyd")):
                    return True
        return False
    if top_level:
        root = dist_info.parent / top_level
        if root.is_dir():
            return next(root.rglob("*.so"), None) is not None or next(
                root.rglob("*.pyd"), None
            ) is not None
    return False


# ------------------------------------------------------------------------ pin
def fetch_wheel_digest(name: str, version: str, cache: dict) -> str | None:
    key = f"{normalized_name(name)}=={version}"
    if key in cache:
        return cache[key]
    url = f"https://pypi.org/pypi/{name}/{version}/json"
    try:
        with urllib.request.urlopen(url, timeout=30) as response:
            payload = json.load(response)
    except Exception:
        cache[key] = None
        return None
    best = None
    for item in payload.get("urls", []):
        filename = item.get("filename", "")
        if not filename.endswith(".whl"):
            continue
        if "cp314" in filename and "manylinux" in filename and "x86_64" in filename:
            best = item
            break
        if "py3-none-any" in filename and best is None:
            best = item
    cache[key] = (best or {}).get("digests", {}).get("sha256")
    return cache[key]


def pin(args: argparse.Namespace) -> int:
    pins = load_pins()
    section = apps_section(pins)
    site = resolve_site(section, args.site)
    installed = scan_site(site)
    cache_path = BENCH_DIR / "wheel_digests.json"
    cache = json.loads(cache_path.read_text()) if cache_path.is_file() else {}
    missing = []
    for entry in section["packages"]:
        name = entry["name"]
        if entry.get("status") in SKIP:
            entry.setdefault("kind", "unknown")
            continue
        info = installed.get(normalized_name(name))
        if info is None:
            entry["status"] = "no_wheel"
            entry.setdefault("detail", "not installed in the pinned site tree")
            missing.append(name)
            continue
        entry["version"] = info["version"]
        record = info["path"] / "RECORD"
        entry["dist_info"] = info["dist_info"]
        entry["dist_info_record_sha256"] = sha256_file(record) if record.is_file() else None
        entry["wheel_sha256"] = fetch_wheel_digest(name, info["version"], cache)
        top_level = info["path"].name.split("-")[0].lower().replace("-", "_")
        entry["kind"] = "native" if is_native(info["path"], top_level) else "pure"
        entry["status"] = None
        entry.pop("detail", None)
    cache_path.write_text(json.dumps(cache, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    save_pins(pins)
    log(f"pinned {len(section['packages']) - len(missing)} packages, {len(missing)} not installed")
    for name in missing:
        log(f"  no wheel: {name}")
    return 0


# -------------------------------------------------------------------- install
def install(args: argparse.Namespace) -> int:
    pins = load_pins()
    section = apps_section(pins)
    site = resolve_site(section, args.site)
    site.mkdir(parents=True, exist_ok=True)
    installed = scan_site(site)
    todo: list[str] = []
    for entry in section["packages"]:
        if entry.get("status") in SKIP:
            continue
        info = installed.get(normalized_name(entry["name"]))
        want = entry.get("version")
        if info is None or (want and info["version"] != want):
            todo.append(f"{entry['name']}=={want}" if want else entry["name"])
    if not todo:
        log("all pinned apps packages already installed")
        return 0
    uv = shutil.which("uv")
    if uv is None:
        raise SystemExit("uv is required to install the apps tree")
    cmd = [uv, "pip", "install", "--target", str(site), "--python", TARGET_PYTHON, *todo]
    log("installing " + ", ".join(todo))
    proc = subprocess.run(cmd, capture_output=True, text=True, timeout=1800)
    if proc.returncode != 0:
        sys.stderr.write(proc.stdout[-4000:])
        sys.stderr.write(proc.stderr[-4000:])
        return 1
    log(proc.stdout.strip().splitlines()[-1] if proc.stdout.strip() else "installed")
    return 0


# ------------------------------------------------------------------------ run
def classify(cpython: dict, jit: dict, aot: dict | None, build: dict | None,
             build_ok: bool, use_aot: bool, timeout: float, workdir: Path) -> tuple[str, str | None, dict]:
    runs = [("jit", jit)] + ([("aot", aot)] if use_aot else [])
    if cpython["timed_out"]:
        return "timeout", f"CPython oracle timed out after {timeout:g}s", {}
    if cpython["exit"] != 0:
        detail = last_non_empty_line(cpython["stderr"]) or f"CPython exited {cpython['exit']}"
        return "cpython_fail", detail[:MAX_ERROR_CHARS], {}
    if use_aot and not build_ok:
        if build is None:
            return "compile_error", "AOT build did not run", {}
        if build["timed_out"]:
            return "timeout", f"AOT build timed out after {timeout:g}s", {}
        code, message = extract_error(build["stderr"], build["stdout"], workdir)
        detail = message or last_non_empty_line(build["stderr"]) or last_non_empty_line(build["stdout"])
        detail = detail or "AOT build produced no executable"
        prefix = "AOT build failed"
        if build["exit"] is not None:
            prefix += f" (exit {build['exit']})"
        if code:
            prefix += f" [{code}]"
        return "compile_error", f"{prefix}: {detail}"[:MAX_ERROR_CHARS], {}
    for name, run in runs:
        if run and run["timed_out"]:
            return "timeout", f"{name} timed out after {timeout:g}s", {}
    for name, run in runs:
        if run and run["exit"] != 0:
            code, message = extract_error(run["stderr"], run["stdout"], workdir)
            detail = message or f"{name} exited {run['exit']}"
            if code:
                return "compile_error", f"{name}: {detail}"[:MAX_ERROR_CHARS], {}
            return "runtime_error", f"{name}: {detail}"[:MAX_ERROR_CHARS], {}
    differences = {}
    for name, run in runs:
        if run and run["stdout"] != cpython["stdout"]:
            differences[name] = diff_text(cpython["stdout"], run["stdout"], name)
    if differences:
        return "output_diff", "stdout differs: " + ", ".join(sorted(differences)), differences
    return "pass", None, {}


def run_app(entry: dict, app: Path, site: Path, cpython: Path, tea: Path,
            timeout: float, use_aot: bool) -> dict:
    with tempfile.TemporaryDirectory(prefix="hydro-apps-") as tmp:
        workdir = Path(tmp)
        script = workdir / "app.py"
        shutil.copyfile(app, script)
        env = make_env(site)
        cpython_run = run_process([str(cpython), str(script)], timeout, env, workdir)
        jit_run = run_process([str(tea), "infuse", "--color=never", str(script)], timeout, env, workdir)
        aot_run = None
        build_run = None
        build_ok = False
        if use_aot:
            binary = workdir / "aot_binary"
            build_run = run_process(
                [str(tea), "build", "--color=never", str(script), "-o", str(binary)],
                timeout, env, workdir,
            )
            build_ok = (
                not build_run["timed_out"] and build_run["exit"] == 0
                and binary.is_file() and os.access(binary, os.X_OK)
            )
            if build_ok:
                aot_run = run_process([str(binary)], timeout, env, workdir)
        status, detail, differences = classify(
            cpython_run, jit_run, aot_run, build_run, build_ok, use_aot, timeout, workdir,
        )
        return {
            "status": status,
            "detail": detail,
            "differences": differences,
            "runs": {
                "cpython": slim_run(cpython_run),
                "jit": slim_run(jit_run),
                "aot": slim_run(aot_run) if aot_run else None,
            },
            "aot_build": slim_run(build_run) if build_run else None,
        }


def selected(entries: list[dict], only: str | None) -> list[dict]:
    if not only:
        return entries
    tokens = {part.strip() for part in only.split(",") if part.strip()}
    return [e for e in entries if e["name"] in tokens or
            re.sub(r"[-.]+", "_", e["name"].lower()) in tokens]


def suite(args: argparse.Namespace) -> int:
    pins = load_pins()
    section = apps_section(pins)
    site = resolve_site(section, args.site)
    if not site.is_dir():
        raise SystemExit(f"site tree not found: {site} (run --install)")
    tea = resolve_tea(args.tea)
    cpython = resolve_cpython(args.cpython)
    installed = scan_site(site)
    entries = selected(section["packages"], args.only)
    if not entries:
        raise SystemExit("no packages selected")
    started = time.perf_counter()
    results = []
    for index, entry in enumerate(entries, 1):
        name = entry["name"]
        row = {
            "rank": entry.get("rank"),
            "name": name,
            "kind": entry.get("kind"),
            "version": entry.get("version"),
            "app": str(app_dir(name).relative_to(ROOT) / "app.py"),
            "status": None,
            "detail": None,
            "differences": {},
            "runs": {"cpython": None, "jit": None, "aot": None},
            "aot_build": None,
        }
        if entry.get("status") in SKIP:
            row["status"] = entry["status"]
            row["detail"] = entry.get("detail")
            results.append(row)
            continue
        info = installed.get(normalized_name(name))
        want = entry.get("version")
        if info is None:
            row["status"] = "no_wheel"
            row["detail"] = "not installed in the pinned site tree"
            results.append(row)
            continue
        if want and info["version"] != want:
            row["status"] = "pin_mismatch"
            row["detail"] = f"installed {info['version']} != pinned {want}"
            results.append(row)
            continue
        app = app_dir(name) / "app.py"
        if not app.is_file():
            row["status"] = "not_testable_offline"
            row["detail"] = entry.get("detail") or "no application authored"
            results.append(row)
            continue
        log(f"[{index}/{len(entries)}] {name}")
        outcome = run_app(entry, app, site, cpython, tea, args.timeout, not args.no_aot)
        row.update(outcome)
        results.append(row)

    counts = Counter(row["status"] for row in results)
    elapsed = round(time.perf_counter() - started, 1)
    meta = {
        "date": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "python": f"CPython {TARGET_PYTHON}",
        "python_executable": str(cpython),
        "tea": str(tea),
        "site": str(site),
        "source": section.get("source"),
        "source_json": section.get("source_json"),
        "ranking_date": section.get("ranking_date"),
        "elapsed_seconds": elapsed,
        "options": {"only": args.only, "timeout": args.timeout, "aot": not args.no_aot},
    }
    payload = {"meta": meta, "counts": dict(sorted(counts.items())), "results": results}
    REPORT_JSON.parent.mkdir(parents=True, exist_ok=True)
    REPORT_JSON.write_text(json.dumps(payload, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    REPORT_MD.write_text(render_markdown(meta, results, counts), encoding="utf-8")
    log(f"apps: {len(results)} ({counts.get('pass', 0)} pass) in {elapsed:g}s -> {REPORT_JSON}")
    if args.gate:
        ok = counts.get("pass", 0) + sum(counts.get(s, 0) for s in SKIP) == len(results)
        return 0 if ok else 1
    return 0


def md_cell(value: object, limit: int | None = None) -> str:
    text = " ".join(str(value).split()) if value is not None else ""
    if limit is not None and len(text) > limit:
        text = text[: limit - 1].rstrip() + "…"
    return text.replace("|", "\\|") or "-"


def render_markdown(meta: dict, results: list[dict], counts: Counter) -> str:
    out = [
        "# Top-100 PyPI applications under CPython and Hydro",
        "",
        f"Ranking: <{meta['source']}> (`{meta['source_json']}`), "
        f"date **{meta['ranking_date']}**. Oracle CPython {TARGET_PYTHON}; "
        f"tag `tea {Path(meta['tea']).name}`; site `{meta['site']}`.",
        "",
        "An app passes only when the oracle, Hydro JIT and (unless `--no-aot`) "
        "the AOT binary all exit 0 with byte-identical stdout.",
        "",
        "## Summary",
        "",
        "| Status | Packages |",
        "| --- | ---: |",
    ]
    for status, count in sorted(counts.items()):
        out.append(f"| {status} | {count} |")
    out.append(f"| **Total** | {len(results)} |")
    out += ["", "## Packages", "",
            "| # | Package | Kind | Version | Status | Detail |",
            "| ---: | --- | --- | --- | --- | --- |"]
    for row in results:
        out.append(
            "| {} | `{}` | {} | {} | {} | {} |".format(
                md_cell(row.get("rank")),
                md_cell(row["name"]),
                md_cell(row.get("kind") or "-"),
                md_cell(row.get("version") or "-"),
                md_cell(row["status"]),
                md_cell(row.get("detail") or "-", 110),
            )
        )
    out.append("")
    return "\n".join(out)


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(description="Top-100 PyPI apps: CPython vs Hydro.")
    ap.add_argument("--tea")
    ap.add_argument("--cpython")
    ap.add_argument("--site")
    ap.add_argument("--timeout", type=float, default=DEFAULT_TIMEOUT)
    ap.add_argument("--only")
    ap.add_argument("--no-aot", action="store_true")
    ap.add_argument("--gate", action="store_true")
    ap.add_argument("--install", action="store_true")
    ap.add_argument("--pin", action="store_true")
    return ap.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    if args.install:
        return install(args)
    if args.pin:
        return pin(args)
    return suite(args)


if __name__ == "__main__":
    sys.exit(main())
