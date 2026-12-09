"""Tests for the pure triage helpers: oracle cache and relevance filtering."""

from __future__ import annotations

import json
import sys
import tempfile
import threading
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts"))

import triage_cache


def make_run(**overrides):
    """Build a completed oracle run dict."""
    run = {
        "exit": 0,
        "timed_out": False,
        "mem_killed": False,
        "mem_avail_mb": None,
        "skipped": False,
        "error": None,
        "duration_ms": 12.5,
    }
    run.update(overrides)
    return run


class CacheKeyTests(unittest.TestCase):
    """Cover the cache key and cacheability rules."""

    def test_key_includes_version_name_and_digest(self):
        """Test the key concatenates version, name and digest."""
        self.assertEqual(
            triage_cache.cache_key("3.14.9", "test_os.py", "abc"),
            "3.14.9|test_os.py|abc",
        )
        self.assertNotEqual(
            triage_cache.cache_key("3.14.9", "test_os.py", "abc"),
            triage_cache.cache_key("3.14.9", "test_os.py", "abd"),
        )
        self.assertNotEqual(
            triage_cache.cache_key("3.14.9", "test_os.py", "abc"),
            triage_cache.cache_key("3.13.0", "test_os.py", "abc"),
        )

    def test_file_digest_tracks_content(self):
        """Test file digests change with file content."""
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "test_sample.py"
            path.write_text("x = 1\n", encoding="utf-8")
            first = triage_cache.file_digest(path)
            path.write_text("x = 2\n", encoding="utf-8")
            self.assertNotEqual(first, triage_cache.file_digest(path))
            self.assertEqual(len(first), 64)

    def test_cacheable_only_for_clean_runs(self):
        """Test timeouts, watchdog kills and harness errors are not cached."""
        self.assertTrue(triage_cache.is_cacheable(make_run()))
        self.assertTrue(triage_cache.is_cacheable(make_run(exit=1)))
        self.assertFalse(triage_cache.is_cacheable(make_run(timed_out=True)))
        self.assertFalse(triage_cache.is_cacheable(make_run(mem_killed=True)))
        self.assertFalse(triage_cache.is_cacheable(make_run(error="boom")))
        self.assertFalse(triage_cache.is_cacheable(make_run(skipped=True)))
        self.assertFalse(triage_cache.is_cacheable(make_run(exit=None)))

    def test_entry_roundtrip_shape(self):
        """Test entries built from runs validate."""
        entry = triage_cache.make_entry(make_run(exit=2), "AssertionError: x")
        self.assertTrue(triage_cache.valid_entry(entry))
        self.assertEqual(entry["exit"], 2)
        self.assertEqual(entry["duration_ms"], 12.5)
        self.assertEqual(entry["error"], "AssertionError: x")
        self.assertFalse(triage_cache.valid_entry({"exit": "0"}))
        self.assertFalse(triage_cache.valid_entry({"exit": True, "duration_ms": 1.0}))
        self.assertFalse(triage_cache.valid_entry(None))


class CacheFileTests(unittest.TestCase):
    """Cover cache read/write, corruption tolerance and hits."""

    def test_missing_file_is_empty(self):
        """Test a missing cache file loads empty."""
        with tempfile.TemporaryDirectory() as tmp:
            cache = triage_cache.load_cache(Path(tmp) / "absent.json")
            self.assertEqual(cache, triage_cache.empty_cache())

    def test_corrupt_file_is_empty(self):
        """Test corrupt JSON and wrong shapes degrade to an empty cache."""
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "cache.json"
            path.write_text("{broken", encoding="utf-8")
            self.assertEqual(triage_cache.load_cache(path)["entries"], {})
            path.write_text("[1, 2]", encoding="utf-8")
            self.assertEqual(triage_cache.load_cache(path)["entries"], {})
            path.write_text('{"entries": "nope"}', encoding="utf-8")
            self.assertEqual(triage_cache.load_cache(path)["entries"], {})

    def test_invalid_entries_are_dropped(self):
        """Test invalid entries are filtered, valid neighbours survive."""
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "cache.json"
            path.write_text(
                json.dumps(
                    {
                        "version": 1,
                        "entries": {
                            "good": {"exit": 1, "duration_ms": 1.0, "error": None},
                            "bad": {"exit": "x"},
                        },
                    }
                ),
                encoding="utf-8",
            )
            cache = triage_cache.load_cache(path)
            self.assertEqual(sorted(cache["entries"]), ["good"])

    def test_save_and_reload(self):
        """Test a saved cache reloads with the same entries."""
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "nested" / "cache.json"
            cache = triage_cache.empty_cache()
            cache["entries"]["k"] = {"exit": 0, "duration_ms": 3.0, "error": None}
            triage_cache.save_cache(path, cache)
            self.assertEqual(triage_cache.load_cache(path), cache)
            self.assertEqual(
                [entry.name for entry in Path(tmp).glob("nested/.*.tmp")], []
            )

    def test_oracle_cache_get_put_persists(self):
        """Test the wrapper counts hits and writes through to disk."""
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "cache.json"
            cache = triage_cache.OracleCache.load(path)
            self.assertEqual(cache.count(), 0)
            self.assertIsNone(cache.get("missing"))
            entry = triage_cache.make_entry(make_run(), None)
            self.assertTrue(cache.put("k", entry))
            self.assertFalse(cache.put("k2", {"exit": "bad"}))
            self.assertEqual(cache.hits, 0)
            self.assertEqual(cache.get("k")["exit"], 0)
            self.assertEqual(cache.hits, 1)
            self.assertEqual(cache.writes, 1)
            reloaded = triage_cache.OracleCache.load(path)
            self.assertEqual(reloaded.count(), 1)
            self.assertEqual(reloaded.get("k")["exit"], 0)

    def test_returned_entries_are_copies(self):
        """Test mutating a returned entry does not corrupt the cache."""
        with tempfile.TemporaryDirectory() as tmp:
            cache = triage_cache.OracleCache.load(Path(tmp) / "cache.json")
            cache.put("k", triage_cache.make_entry(make_run(), None))
            entry = cache.get("k")
            entry["exit"] = 99
            self.assertEqual(cache.get("k")["exit"], 0)

    def test_concurrent_puts_keep_every_entry(self):
        """Test parallel writers do not lose entries."""
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "cache.json"
            cache = triage_cache.OracleCache.load(path)
            threads = [
                threading.Thread(
                    target=cache.put,
                    args=(f"k{index}", triage_cache.make_entry(make_run(), None)),
                )
                for index in range(8)
            ]
            for thread in threads:
                thread.start()
            for thread in threads:
                thread.join()
            self.assertEqual(triage_cache.OracleCache.load(path).count(), 8)


class RelevantFilterTests(unittest.TestCase):
    """Cover relevance manifest loading and selection."""

    def test_load_relevant_reads_names(self):
        """Test the relevant list is returned as a set."""
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "relevant.json"
            path.write_text(
                json.dumps({"relevant": ["test_a.py", "test_b.py"], "excluded": {}}),
                encoding="utf-8",
            )
            self.assertEqual(
                triage_cache.load_relevant(path), {"test_a.py", "test_b.py"}
            )

    def test_load_relevant_missing_and_malformed(self):
        """Test missing and malformed manifests fail loudly."""
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "relevant.json"
            with self.assertRaises(OSError):
                triage_cache.load_relevant(path)
            path.write_text("{bad", encoding="utf-8")
            with self.assertRaises(ValueError):
                triage_cache.load_relevant(path)
            path.write_text(json.dumps({"relevant": "test_a.py"}), encoding="utf-8")
            with self.assertRaises(ValueError):
                triage_cache.load_relevant(path)

    def test_select_relevant_splits_preserving_order(self):
        """Test selection keeps order and reports the skipped names."""
        kept, skipped = triage_cache.select_relevant(
            ["b.py", "x.py", "a.py"], {"a.py", "b.py"}
        )
        self.assertEqual(kept, ["b.py", "a.py"])
        self.assertEqual(skipped, ["x.py"])


if __name__ == "__main__":
    unittest.main()
