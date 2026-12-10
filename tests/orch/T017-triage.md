# T017 — `_posixsubprocess` / subprocess fidelity triage record

Generated 2026-12-10 on branch HEAD (`wip: killed by watchdog, to be continued`)
plus the T017 fix set. Commands run from the repository root with the pinned
CPython 3.14.9 oracle:

```
uv run --python 3.14.9 scripts/cpython_triage.py --relevant \
  --only test_subprocess,test_popen,test_osx_env,test_pty --workers 1 --timeout 120
uv run --python 3.14.9 scripts/cpython_triage.py --relevant \
  --only test_c_locale_coercion,test_tabnanny,test_plistlib --workers 1 --timeout 120
```

## Before (HEAD worktree before the T017 fix set)

| Test | Status | Detail |
| --- | --- | --- |
| `test_osx_env.py` | hydro_pass | 1 test |
| `test_popen.py` | hydro_pass | 5 tests |
| `test_pty.py` | **timeout** | 120 s; hung after `SmallPtyTests` monkeypatched `pty.select`/`pty.fork` |
| `test_subprocess.py` | **hydro_fail** | compile error: `_posixsubprocess.fork_exec() takes 22 argument(s) (23 given)` |
| `test_c_locale_coercion.py` | hydro_pass | 6 tests |
| `test_tabnanny.py` | hydro_pass | — |
| `test_plistlib.py` | hydro_pass | 71 tests |

## After (T017 fix set)

| Test | Status | Detail |
| --- | --- | --- |
| `test_osx_env.py` | hydro_pass | 1 test |
| `test_popen.py` | hydro_pass | 5 tests |
| `test_pty.py` | **hydro_pass** | 6 tests (was timeout) |
| `test_subprocess.py` | **timeout** | was a compile failure; the module now imports and runs, then exceeds the gate's 120 s per-file budget |
| `test_c_locale_coercion.py` | hydro_pass | 6 tests |
| `test_tabnanny.py` | hydro_pass | — |
| `test_plistlib.py` | hydro_pass | 71 tests |

The four-test gate delta is **2 pass / 1 fail / 1 timeout → 3 pass / 0 fail /
1 timeout**; the seven-file set is 5 pass / 1 fail / 1 timeout → 6 pass /
0 fail / 1 timeout.

## `test_subprocess.py` remaining cause

`test_subprocess` no longer fails at import (the 23-argument `fork_exec`
probe, `bytes.rsplit`, `int(bytes)`, `unittest.mock.patch`, writable function
attributes and the native-package `from unittest import mock` binding are
fixed). It now runs the suite and exceeds the 120 s budget. Two concrete
remaining blockers were observed:

1. **Interpreter-flag CLI gap (Tea, outside T017's allowed paths).**
   `test.support.script_helper` spawns `sys.executable` as
   `[tea, "-X", "faulthandler", "-E"|"-I", "-c"|script, ...]`; the Tea CLI
   rejects every CPython interpreter flag (`tea: unknown command '-E'`), so
   those child assertions fail and each spawn prints the Tea help text.
2. **Blocking-read self-deadlock observed once.** During the direct
   (non-triage) run the process was found blocked in
   `os.read(fd=5)` while still holding fd 6, the write end of the same
   pipe; the child had already exited. This is a parent-side pipe-close
   gap in the subprocess/`Popen` path (not reproduced in the small
   `Popen`/`communicate` cases, which pass), and it prevents the suite from
   finishing within the gate timeout.

Everything else in the target files passes; the remaining `test_subprocess`
work is the above CLI/pipe cleanup, both larger than the T017 slice.
