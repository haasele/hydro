# T017 — `_posixsubprocess` / subprocess fidelity triage record

Generated 2026-12-10. Branch HEAD (`wip: killed by watchdog, to be continued`)
plus the T017 fix set. Commands run from the repository root with the pinned
CPython 3.14.9 oracle and the freshly rebuilt `../tea/target/release/tea`:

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

## After (T017 + T017d fix rounds, final)

| Test | Status | Detail |
| --- | --- | --- |
| `test_osx_env.py` | hydro_pass | 1 test |
| `test_popen.py` | hydro_pass | 5 tests |
| `test_pty.py` | **hydro_pass** | 6 tests (was timeout) |
| `test_subprocess.py` | **hydro_fail** | suite runs to completion in **77.1 s** (120 s gate): **353 ran, 60 failed** (was an import-time compile error; the T017 intermediate run timed out at 120 s). |
| `test_c_locale_coercion.py` | hydro_pass | 6 tests |
| `test_tabnanny.py` | hydro_pass | — |
| `test_plistlib.py` | hydro_pass | 71 tests |

Deltas: the four-test gate is **2 pass / 1 fail / 1 timeout → 3 pass /
1 hydro_fail / 0 timeout** (total wall time 90.6 s); the seven-file set is
**5 pass / 1 fail / 1 timeout → 6 pass / 0 fail / 1 hydro_fail**. The
official gate compares against `tests/orch/baseline.json`
(`test_subprocess.py` = `hydro_fail`, no method counts), so the suite now
matches the accepted baseline instead of ranking worse as a timeout.

## T017d fix round (continuation)

The T017 slice moved `test_subprocess` from a compile failure to a running
suite, but the gate timed out. The T017d fixes are:

- **CPython launcher argv for `sys.executable`.** The vendored
  `subprocess.py` re-executes the Tea binary for child Python processes.
  `_posixsubprocess.fork_exec` and `os.posix_spawn` now normalize
  `[sys.executable, -E/-I/-X/-W ..., script.py]` to `tea infuse <script>` and
  `[..., -c, code]` to `tea -c <code>` when the executable is the running JIT
  launcher (AOT binaries and native `tea` subcommands are untouched). This
  unblocked the `pass_fds`/`close_fds`/`fd_status.py` family, including
  `test_pass_fds_redirected`, which previously deadlocked in `os.read`.
- **`sys.path[0]` is the JIT script's directory**, like CPython.
  `test.support.findfile("fd_status.py", subdir="subprocessdata")` now returns
  an absolute path from the CPython source tree instead of an unresolvable
  relative name.
- **Exception subclasses with keyword constructors** are real exception
  payloads (`subprocess.TimeoutExpired(..., output=...)` is raisable);
  user `__str__`/`__repr__` overrides are honored. This fixed the
  `communicate(timeout=...)` error paths and `test_timeout_exception`.
- **`sys.stdout.buffer` / `sys.stdin.buffer` / `sys.stderr.buffer`** expose a
  cached binary view over the descriptor; child `-c` programs that write bytes
  through `sys.stdout.buffer` now work.
- **`TextIOWrapper.read`/`readline` over live pipes** consume incrementally
  (`BufReader::fill_buf`/`consume`) instead of reading to end and seeking;
  `test_universal_newlines_and_text` no longer deadlocks.
- **`threading.Timer`** is implemented (constructor, `run`, `cancel`, inherited
  `start`/`join`/`is_alive`); `test_threadsafe_wait` now kills its 12 s child
  instead of leaving it for the next test's teardown (saved ~24 s).

The four-test gate duration dropped from 134.6 s (timeout) to 90.6 s, with
`test_subprocess` itself at 77.1 s. `cargo nextest` stays green with the
added regression tests (fork/posix-spawn argv translation, exception keyword
construction, pipe text reads, std-stream buffers, timer).

## What was fixed in this slice

- `_posixsubprocess.fork_exec` with CPython 3.14's exact 22-argument list and
  child semantics (fd close/keep/dup, `cwd`, `env`, `close_fds`, `restore_signals`,
  `start_new_session`, `process_group`/`pgid_to_set`, `uid`/`gid`/`extra_groups`,
  `child_umask`, `preexec_fn`, errpipe `OSError:<hex errno>:<msg>`), plus 29
  Rust unit tests covering pipes, cwd, env, exec errors, pass_fds, signals and
  argument validation. The module doc records the async-signal-safe fork rules.
- Provider decision (evidence: `import subprocess; subprocess.__file__` is
  `stdlib/py/subprocess.py`, `subprocess.Popen.__module__ == "subprocess"`):
  the vendored pure-Python `subprocess.py` over the native `_posixsubprocess`
  is the Python-visible provider. The directory-owned native `subprocess`
  module has no central `ModuleSpec` and is the internal fallback only; the
  registry allow-list documents that split. `stdlib/EXTENSIONS.md` now lists
  `_posixsubprocess` as `rust`.
- Runtime gaps found by the target tests: bytes `%` formatting; lazy
  `os.fdopen` over pipes; structured `OSError` members (`.errno`, `.strerror`,
  `.filename`) from flattened os/io messages including the `(os error N)`
  shape; CPython errno→OSError-subclass selection on base `OSError(...)`
  construction; `warnings.warn(..., source=...)`; `io.TextIOWrapper.fileno`
  (class method + supplemental spec); builtin-container subclass instance
  attributes and inherited methods (`class L(list): ...`); function
  `__call__`; and bytes-like `memoryview` acceptance in `os.write` and binary
  file writes.

## Remaining `test_subprocess` failures (60 of 353)

The logs are `.hydro/official/test_subprocess.log`; the first error is also in
`triage.json`. The remaining failure groups are:

1. **GC/weakref finalizer timing** (`test_leak_fast_process_del_killed`,
   `test_zombie_fast_process_del`): a stale conservative register keeps a
   `Popen` alive across the synchronous `support.gc_collect()`, so the
   `ResourceWarning` is emitted on a later collection and `check_warnings`
   records none. This needs a precise-root/codegen fix.
2. **CPython-object fidelity** (`test_class_getitems` — `Popen` is not a
   `GenericAlias`; `test_io_unbuffered_works` — buffered files are not
   `RawIOBase`; `MagicMock`/`assertWarns`/`assertStartsWith` arity gaps in the
   vendored unittest/mock surface).
3. **Signal/format details** (`test_CalledProcessError_str_signal` — the
   message says "died with 6" instead of naming the signal;
   `test_send_signal` — the child does not print `KeyboardInterrupt`).
4. **Remaining subprocess edge paths**: `test_pipe_cloexec_real_tools`,
   `test_preexec_*`, `test_select_unbuffered`, `test_post_timeout_...`,
   `test_close_fds_when_max_fd_is_lowered`, and the `BrokenPipeError` mocks.
   These are independent runtime/stdlib gaps, not gate blockers.
5. `test_fork_exec` / `test_fork_exec_sorted_fd_sanity_check` are reported as
   **skipped** by the official file itself ("implementation detail specific to
   cpython"); the native `fork_exec` is covered by the 31 Rust unit tests in
   `crates/hydro-runtime/src/modules/posixsubprocess/tests.rs`.
