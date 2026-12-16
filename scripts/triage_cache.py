#!/usr/bin/env python3
"""Pure helpers for the official-suite triage: oracle cache and relevance.

``scripts/cpython_triage.py`` imports this module; it never starts an
interpreter, so ``scripts/tests`` can exercise it directly.

Oracle cache
------------

The oracle (CPython) run for one test is a pure function of the oracle build,
the test file content and the interpreter environment, so its result is worth
reusing across triage sessions.  An entry is keyed by
``<oracle version>|<test name>|<sha256 of the test file>`` and stores the exit
code, the wall-clock duration and the first error text derived from
stdout/stderr.  Only runs that completed normally are stored: timeouts, memory
watchdog kills and harness errors stay uncached because they describe the host
rather than the oracle.

The cache file is JSON (``{"version": 1, "entries": {...}}``), written
atomically via a temporary sibling and ``os.replace``.  A missing, malformed or
partially invalid file degrades to a cache miss; it is never fatal.

Relevance manifest
------------------

``tests/orch/relevant.json`` is written by the standalone orch repository's ``baseline.py relevant``
and lists the tests that matter for Hydro parity.  Tests whose oracle result is
``expected_fail`` (the oracle fails here too) or ``cpython_fail`` (the oracle
failed while Hydro passed) are excluded and must not be executed.
"""

from __future__ import annotations

import hashlib
import json
import os
import tempfile
import threading
from datetime import datetime, timezone
from pathlib import Path

CACHE_VERSION = 1


def utc_now() -> str:
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def cache_key(oracle_version: str, test_name: str, digest: str) -> str:
    """Return the cache key for one oracle run."""
    return f"{oracle_version}|{test_name}|{digest}"


def file_digest(path: Path) -> str:
    """Return the SHA-256 hex digest of a file."""
    digest = hashlib.sha256()
    with Path(path).open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def empty_cache() -> dict:
    return {"version": CACHE_VERSION, "entries": {}}


def valid_entry(entry: object) -> bool:
    """Whether *entry* has the shape written by :func:`make_entry`."""
    if not isinstance(entry, dict):
        return False
    exit_code = entry.get("exit")
    if isinstance(exit_code, bool) or not isinstance(exit_code, int):
        return False
    duration = entry.get("duration_ms")
    if isinstance(duration, bool) or not isinstance(duration, (int, float)):
        return False
    error = entry.get("error")
    return error is None or isinstance(error, str)


def make_entry(run: dict, error: str | None) -> dict:
    """Build a cache entry from a completed oracle run."""
    return {
        "exit": run["exit"],
        "duration_ms": run["duration_ms"],
        "error": error,
        "generated": utc_now(),
    }


def is_cacheable(run: dict) -> bool:
    """Whether a finished run is stable enough to cache."""
    if run.get("timed_out") or run.get("mem_killed"):
        return False
    if run.get("error") or run.get("skipped"):
        return False
    exit_code = run.get("exit")
    return isinstance(exit_code, int) and not isinstance(exit_code, bool)


def load_cache(path: Path) -> dict:
    """Load the cache, tolerating a missing, corrupt or partial file."""
    try:
        data = json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return empty_cache()
    if not isinstance(data, dict) or not isinstance(data.get("entries"), dict):
        return empty_cache()
    entries = {
        key: entry
        for key, entry in data["entries"].items()
        if isinstance(key, str) and valid_entry(entry)
    }
    return {"version": CACHE_VERSION, "entries": entries}


def save_cache(path: Path, cache: dict) -> None:
    """Write the cache atomically (temporary sibling plus ``os.replace``)."""
    target = Path(path)
    target.parent.mkdir(parents=True, exist_ok=True)
    handle = tempfile.NamedTemporaryFile(
        mode="w",
        encoding="utf-8",
        errors="replace",
        dir=str(target.parent),
        prefix=f".{target.name}.",
        suffix=".tmp",
        delete=False,
    )
    tmp_path = Path(handle.name)
    try:
        with handle:
            json.dump(cache, handle, indent=2, sort_keys=True, ensure_ascii=False)
            handle.write("\n")
            handle.flush()
            os.fsync(handle.fileno())
        os.chmod(tmp_path, 0o644)
        os.replace(tmp_path, target)
    except BaseException:
        tmp_path.unlink(missing_ok=True)
        raise


class OracleCache:
    """Thread-safe in-memory view of one oracle cache file."""

    def __init__(self, path: Path, cache: dict | None = None):
        self.path = Path(path)
        self._cache = cache if isinstance(cache, dict) else empty_cache()
        self._lock = threading.Lock()
        self.hits = 0
        self.writes = 0

    @classmethod
    def load(cls, path: Path) -> "OracleCache":
        """Load the cache file at *path* (a miss on any problem)."""
        return cls(path, load_cache(path))

    def count(self) -> int:
        """Return the number of usable entries."""
        with self._lock:
            return len(self._cache.get("entries", {}))

    def get(self, key: str) -> dict | None:
        """Return a copy of the cached entry, or None on a miss."""
        with self._lock:
            entry = self._cache.get("entries", {}).get(key)
            if not valid_entry(entry):
                return None
            self.hits += 1
            return dict(entry)

    def put(self, key: str, entry: dict) -> bool:
        """Store *entry* and persist the cache; False when the write failed."""
        if not valid_entry(entry):
            return False
        with self._lock:
            entries = self._cache.setdefault("entries", {})
            if not isinstance(entries, dict):
                entries = {}
                self._cache["entries"] = entries
            entries[key] = dict(entry)
            try:
                save_cache(self.path, self._cache)
            except OSError:
                return False
            self.writes += 1
            return True


def load_relevant(path: Path) -> set[str]:
    """Read the relevance manifest and return the relevant test names.

    Raises ``OSError`` when the file is missing/unreadable and ``ValueError``
    when it is malformed; the caller turns both into a hard failure because
    silently running excluded tests would waste oracle time.
    """
    manifest = Path(path)
    try:
        text = manifest.read_text(encoding="utf-8")
    except FileNotFoundError as exc:
        raise OSError(f"relevance manifest not found: {manifest}") from exc
    except OSError as exc:
        raise OSError(f"cannot read relevance manifest {manifest}: {exc}") from exc
    try:
        data = json.loads(text)
    except ValueError as exc:
        raise ValueError(f"relevance manifest {manifest} is not valid JSON: {exc}") from exc
    if not isinstance(data, dict):
        raise ValueError(f"relevance manifest {manifest} must contain a JSON object")
    names = data.get("relevant")
    if not isinstance(names, list) or not all(
        isinstance(name, str) and name for name in names
    ):
        raise ValueError(
            f"relevance manifest {manifest} must contain a 'relevant' list of test names"
        )
    return set(names)


def select_relevant(names: list[str], relevant: set[str]) -> tuple[list[str], list[str]]:
    """Split test names into (relevant, skipped), preserving order."""
    kept = [name for name in names if name in relevant]
    skipped = [name for name in names if name not in relevant]
    return kept, skipped
