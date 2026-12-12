#!/usr/bin/env python3
"""Render the README progress chart from the generated compatibility reports.

The chart is intentionally small: it shows the release-facing measures
(CPython's own test suite, the stdlib import matrix, the stdlib behaviour programs
and the top-PyPI application programs) plus the stdlib import layers
so it is obvious what is implemented and what is still missing.

    python3 scripts/progress.py            # write docs/progress.svg
    python3 scripts/progress.py --check    # fail when the SVG is stale
"""

from __future__ import annotations

import argparse
import json
from pathlib import Path
import sys
from xml.sax.saxutils import escape

ROOT = Path(__file__).resolve().parent.parent
# Newest official-suite triage (relevant tests only; excludes tests that are
# unsupported by design or fail under CPython itself).
CPYTHON_REPORT = ROOT / "tests/orch/triage-round3.json"
STDLIB_REPORT = ROOT / "benchmarks/compat/latest.json"
# Behaviour suites (differential vs CPython, byte-identical stdout): importing is
# not running, so these rows show what actually executes correctly.
MODULES_REPORT = ROOT / "tests/modules/report.json"
PACKAGES_REPORT = ROOT / "tests/packages/report.json"
PINS = ROOT / "benchmarks/ecosystem/pins.json"
# Official test files excluded from the relevant set (platform-specific or
# failing under CPython 3.14.9 itself) are n/a, not Hydro failures.
RELEVANT = ROOT / "tests/orch/relevant.json"
OUTPUT = ROOT / "docs/progress.svg"

GREEN = "#2da44e"
ORANGE = "#f0883e"
TRACK = "#d0d7de"
TEXT = "#6e7781"
STRONG = "#57606a"


def _excluded_apps() -> int:
    try:
        return len(json.loads(PINS.read_text(encoding="utf-8"))["apps"]["excluded_cpython_fail"])
    except (OSError, KeyError, ValueError):
        return 0


PACKAGES_EXCLUDED = _excluded_apps()


def load(path: Path) -> dict:
    with path.open(encoding="utf-8") as handle:
        return json.load(handle)


def percentage(done: int, total: int) -> str:
    return f"{100 * done / total:.0f}%" if total else "n/a"


def bar(done: int, total: int, x: int, y: int, width: int, height: int, na: int = 0) -> str:
    """Green = passing, orange (right end) = not testable / no test yet.

    The orange part is not a Hydro failure; it is kept in the bar so the
    denominator stays honest.
    """
    filled = 0 if not total else round(width * done / total)
    orange = 0 if not total else round(width * na / total)
    parts = [f'<rect x="{x}" y="{y}" width="{width}" height="{height}" rx="4" fill="{TRACK}"/>']
    if orange:
        parts.append(
            f'<rect x="{x + width - orange}" y="{y}" width="{orange}" height="{height}" rx="4" fill="{ORANGE}"/>'
        )
    parts.append(f'<rect x="{x}" y="{y}" width="{filled}" height="{height}" rx="4" fill="{GREEN}"/>')
    return "".join(parts)


def row(label: str, done: int, total: int, y: int, strong: bool = False, na: int = 0) -> str:
    label_colour = STRONG if strong else TEXT
    font_weight = ' font-weight="600"' if strong else ""
    if na:
        # Percentage of what can be tested at all, plus the share that is n/a,
        # so neither number hides the other.
        tested = total - na
        summary = (
            f"{done}/{tested} testable = {percentage(done, tested)}"
            f" · {na} n/a ({percentage(na, total)} of {total})"
        )
    else:
        summary = f"{done}/{total} = {percentage(done, total)}"
    return (
        f'<text x="24" y="{y + 15}" fill="{label_colour}" font-size="14"{font_weight}>'
        f"{escape(label)}</text>"
        f"{bar(done, total, 330, y, 330, 14, na)}"
        f'<text x="676" y="{y + 15}" fill="{TEXT}" font-size="12">'
        f"{summary}</text>"
    )


def behaviour_counts(report: dict | None, excluded: int = 0) -> tuple[int, int, int]:
    """Return (passing, testable, not_applicable) for a behaviour report.

    not_applicable = programs that cannot run offline plus the apps removed
    because they already fail under CPython itself (`excluded`).
    """
    if not report:
        return 0, 0, excluded
    results = report.get("results", [])
    not_testable = sum(1 for r in results if r.get("status") in {"not_testable_offline", "cpython_fail"})
    testable = [r for r in results if r.get("status") not in {"not_testable_offline", "cpython_fail"}]
    passing = sum(1 for r in testable if r.get("status") == "pass")
    return passing, len(testable), not_testable + excluded


def render(cpython: dict, stdlib: dict, modules: dict | None = None, packages: dict | None = None) -> str:
    suite = cpython["summary"]
    counts = stdlib["meta"]["counts"]
    layers = counts["by_layer"]
    order = ("builtin/frozen", "pure", "extension", "unknown")
    # Modules that already fail to import under CPython 3.14.9 on this host
    # cannot be compared, so they are n/a rather than Hydro failures.
    cpython_failed_by_layer: dict[str, int] = {}
    for item in stdlib.get("modules", []):
        if item.get("status") == "cpython_failed":
            layer_name = item.get("layer", "unknown")
            cpython_failed_by_layer[layer_name] = cpython_failed_by_layer.get(layer_name, 0) + 1
    import_na = sum(cpython_failed_by_layer.values())
    layer_rows = []
    for index, name in enumerate(order):
        layer = layers.get(name, {"ok": 0, "total": 0})
        layer_rows.append(
            row(
                f"    {name}",
                layer["ok"],
                layer["total"],
                168 + index * 30,
                na=cpython_failed_by_layer.get(name, 0),
            )
        )
    # All official files = relevant ones that were run + excluded ones; files whose
    # oracle run fails too (expected_fail) are n/a as well.
    run_total = suite.get("selected", suite.get("total", suite.get("completed", 0)))
    try:
        excluded_files = len(json.loads(RELEVANT.read_text(encoding="utf-8")).get("excluded", {}))
    except (OSError, ValueError):
        excluded_files = 0
    oracle_failed = cpython.get("summary", {}).get("by_status", {}).get("expected_fail", 0)
    official_total = run_total + excluded_files
    official_na = excluded_files + oracle_failed
    module_pass, module_tested, module_na = behaviour_counts(modules)
    package_pass, package_tested, package_na = behaviour_counts(packages, PACKAGES_EXCLUDED)
    # Modules without a behaviour program yet are "no test", not failures.
    module_untested = counts["total"] - module_tested - module_na
    svg_rows = [
        row(
            "CPython 3.14.9 Lib/test (all files)",
            suite["passed"],
            official_total,
            42,
            True,
            official_na,
        ),
        row("Stdlib modules importable", counts["ok"], counts["total"], 72, True, import_na),
        row(
            "Stdlib modules run (tests/modules)",
            module_pass,
            counts["total"],
            102,
            True,
            module_untested + module_na,
        ),
        row(
            "PyPI top-100 apps run (tests/packages)",
            package_pass,
            package_tested + package_na,
            132,
            True,
            package_na,
        ),
        *layer_rows,
        f'<rect x="24" y="294" width="10" height="10" rx="2" fill="{ORANGE}"/>'
        f'<text x="40" y="303" fill="{TEXT}" font-size="12">orange = n/a: no test written yet, '
        f"not testable offline, or already failing under CPython itself (not a Hydro failure)</text>",
    ]
    date = str(cpython.get("meta", {}).get("date") or stdlib["meta"]["date"])[:10]
    return f"""<svg xmlns="http://www.w3.org/2000/svg" width="960" height="316" viewBox="0 0 960 316" font-family="Arial, Helvetica, sans-serif" role="img" aria-label="Hydro compatibility progress">
<title>Hydro compatibility progress</title>
<text x="24" y="22" fill="{STRONG}" font-size="16" font-weight="600">Hydro compatibility progress</text>
<text x="936" y="22" text-anchor="end" fill="{TEXT}" font-size="12">{date}</text>
{chr(10).join(svg_rows)}
</svg>
"""


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="fail if stale")
    args = parser.parse_args()
    rendered = render(
        load(CPYTHON_REPORT),
        load(STDLIB_REPORT),
        load(MODULES_REPORT) if MODULES_REPORT.exists() else None,
        load(PACKAGES_REPORT) if PACKAGES_REPORT.exists() else None,
    )
    if args.check:
        current = OUTPUT.read_text(encoding="utf-8") if OUTPUT.exists() else ""
        if current != rendered:
            print(f"{OUTPUT.relative_to(ROOT)} is stale; run scripts/progress.py", file=sys.stderr)
            return 1
        return 0
    OUTPUT.write_text(rendered, encoding="utf-8")
    print(f"wrote {OUTPUT.relative_to(ROOT)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
