# T017 — `_posixsubprocess` / subprocess fidelity triage record

Generated 2026-12-10 from the repository root with the pinned CPython 3.14.9
oracle and `../tea/target/release/tea` rebuilt from the current Hydro sources:

```
uv run --python 3.14.9 scripts/cpython_triage.py --relevant \
  --only test_subprocess,test_popen,test_osx_env,test_pty --workers 1 --timeout 120
uv run --python 3.14.9 scripts/cpython_triage.py --relevant \
  --only test_c_locale_coercion,test_tabnanny,test_plistlib --workers 1 --timeout 120
```

## Original before (HEAD worktree before the T017 fix set)

| Test | Status | Detail |
| --- | --- | --- |
| `test_osx_env.py` | hydro_pass | 1 test |
| `test_popen.py` | hydro_pass | 5 tests |
| `test_pty.py` | **timeout** | 120 s; hung after `SmallPtyTests` monkeypatched `pty.select`/`pty.fork` |
| `test_subprocess.py` | **hydro_fail** | compile error: `_posixsubprocess.fork_exec() takes 22 argument(s) (23 given)` |
| `test_c_locale_coercion.py` | hydro_pass | 6 tests |
| `test_tabnanny.py` | hydro_pass | — |
| `test_plistlib.py` | hydro_pass | 71 tests |

## T017/T017d baseline at commit 92d44be

Measured after rebuilding Tea from that commit. This is the comparison point
for the continuation round below.

| Test | Status | Detail |
| --- | --- | --- |
| `test_osx_env.py` | hydro_pass | 1 test (2.8 s) |
| `test_popen.py` | hydro_pass | 5 tests (2.0 s) |
| `test_pty.py` | hydro_pass | 6 tests (3.5 s) |
| `test_subprocess.py` | hydro_fail | suite ran to completion: **353 ran, 58 failed**, 108.6 s |
| Four-test gate | 3 pass / 1 fail / 0 timeout | 119.2 s total |
| `test_c_locale_coercion.py` | hydro_pass | 6 tests |
| `test_tabnanny.py` | hydro_pass | — |
| `test_plistlib.py` | hydro_pass | 71 tests |

The official gate compares against `tests/orch/baseline.json`
(`test_subprocess.py` = `hydro_fail`, no method counts); this run matched the
accepted baseline.

## Final after (T017e continuation round)

| Test | Status | Detail |
| --- | --- | --- |
| `test_osx_env.py` | hydro_pass | 1 test (2.8 s) |
| `test_popen.py` | hydro_pass | 5 tests (2.0 s) |
| `test_pty.py` | hydro_pass | 6 tests (3.5 s) |
| `test_subprocess.py` | hydro_fail | suite ran to completion: **353 ran, 28 failed**, 70.3 s |
| Four-test gate | 3 pass / 1 fail / 0 timeout | 78.6 s total |
| `test_c_locale_coercion.py` | hydro_pass | 6 tests |
| `test_tabnanny.py` | hydro_pass | — |
| `test_plistlib.py` | hydro_pass | 71 tests |
| Three-file set | 3 pass / 0 fail | 13.8 s total |

Delta: `test_subprocess` failures **58 → 28** with the identical 353-test
suite and 38.3 s less wall time; the accepted baseline status (`hydro_fail`) is
preserved and the four-test gate no longer times out. `test_pty`,
`test_popen`, `test_osx_env`, `test_c_locale_coercion`, `test_tabnanny` and
`test_plistlib` remain green.

`test_fork_exec` / `test_fork_exec_sorted_fd_sanity_check` are reported as
**skipped** by the official file itself ("implementation detail specific to
cpython"); the native `fork_exec` is covered by the 32 Rust unit tests in
`crates/hydro-runtime/src/modules/posixsubprocess/tests.rs`.

## Final after (vfork + raw-fd round)

| Test | Status | Detail |
| --- | --- | --- |
| `test_osx_env.py` | hydro_pass | 1 test |
| `test_popen.py` | hydro_pass | 5 tests |
| `test_pty.py` | hydro_pass | 6 tests |
| `test_subprocess.py` | hydro_fail | suite ran to completion: **353 ran, 27 failed**, **34.8 s** |
| Four-test gate | 3 pass / 1 fail / **0 timeout** | **43.6 s total** |

Delta from the T017e continuation round: the identical 353-test suite now
takes **70.3 s → 34.8 s** and the four-test gate **78.6 s → 43.6 s**; the
timeout risk that failed the official stage is gone while the accepted
baseline status (`hydro_fail`) is preserved. `test_select_unbuffered` now
passes (the failure count drops 28 → 27). 1024 failed bare-name `Popen`
calls take **3.9 s → 0.53 s** (CPython 3.14 on this host: 0.14 s).

## T017e fixes (vfork + raw-fd round)

- **_posixsubprocess vfork** (`modules/posixsubprocess/mod.rs`): `fork_exec`
  now mirrors CPython 3.14. When no `preexec_fn`/uid/gid/extra groups are
  requested it blocks every signal in the calling thread, parks the collector
  (`heap::blocking_enter`), calls `vfork()` (plain `fork()` on refusal or
  other targets), and in the child resets caught signal dispositions before
  restoring the parent's mask and exec'ing; the parent restores its mask and
  unpark order afterwards. This removes the page-table copy that dominated
  spawn-heavy tests (`test_leaking_fds_on_error` spends 1024 forks). Requests
  that need Python (`preexec_fn`) or libc's thread-list-aware credential
  wrappers keep the plain fork path.
- **Raw fd reads** (`core/value.rs`, `core/methods.rs`,
  `modules/io/mod.rs`, `modules/os/mod.rs`): binary descriptor streams that
  CPython exposes as raw (`io.FileIO(fd)`, `io.open(fd, 'rb', buffering=0)`,
  `os.fdopen(fd, 'rb', 0)`) now use a `FileBody::Raw` body. `read(n)` issues
  one direct `read(2)` (no read-ahead) and `readline()` reads byte-wise, so
  bytes after the requested count stay in the kernel; `select.select` on the
  descriptor keeps reporting it readable. `test_select_unbuffered` passes.
  Buffered `io.open`/`os.fdopen` streams, native Popen pipes and
  `sys.stdin.buffer` keep the existing `BufReader` form.

## T017e fixes (continuation round)

- **OSError errno subclasses** (`core/exc.rs`): runtime raises that carry a
  flattened `[Errno N]` / `(os error N)` message now select CPython's
  subclass (`FileNotFoundError`, `BrokenPipeError`, `BlockingIOError`,
  `FileExistsError`, `IsADirectoryError`, `NotADirectoryError`,
  `ConnectionRefusedError`, ...) while keeping the rendered message and
  structured `.errno`/`.strerror`/`.filename` members. Added
  `raise_os_error_with_members` for call sites that already have the message.
- **Structured `os_error_from_io`** (`modules/helpers/oserr.rs`): keeps the
  existing `function: [Errno N] ...` text but raises the mapped subclass with
  structured members.
- **os PathLike** (`modules/os/mod.rs`): `os.fspath`/`os.fsencode` and the
  `os.path` functions (`dirname`, `basename`, `join`, `split`, `isabs`,
  `abspath`, `normpath`, `relpath`, predicates, `stat` accessors, ...) accept
  objects with `__fspath__`; bytes-returning `__fspath__` keeps bytes
  semantics.
- **`os.posix_spawn` env validation**: an `=` in an environment variable name
  raises `ValueError("illegal environment variable name")`; embedded NULs keep
  raising `ValueError("embedded null byte")`.
- **`resource.getrlimit`**: returns tagged Python ints (`RLIM_INFINITY` as
  `-1`) instead of raw representation values, fixing the `(None, None)` result
  that also broke `test.support.SuppressCrashReport`.
- **`_posixsubprocess`**: `hydro_launcher_argv` recognises a `tea -c` process
  (no JIT source registered) as a re-enterable launcher, so a nested
  `subprocess.Popen([sys.executable, fd_status.py])` becomes
  `tea infuse fd_status.py` instead of a Tea usage error; `fork()` failures
  raise the errno subclass (`EAGAIN` → `BlockingIOError`).
- **Standard streams** (`core/value.rs`, `core/iter.rs`, `core/builtins.rs`):
  `type(sys.stdin)` is the cached `io.TextIOWrapper` class,
  `isinstance(sys.stdin, io.TextIOBase)` holds, and `for line in sys.stdin`
  reads live lines from descriptor 0 (qcat.py/qgrep.py work).
- **io buffering** (`modules/io/mod.rs`): binary `buffering=0` opens are
  tagged `io.FileIO`/`RawIOBase` (fd and path forms); text + `buffering=0`
  raises CPython's `ValueError`.
- **Native method binding** (`core/methods.rs`,
  `modules/unittest_assertions.rs`): native class-attribute functions with a
  `self`-leading signature bind the receiver (unittest `assertWarns`,
  `assertStartsWith`, `assertWarnsRegex`, ... and the scalar `__str__`/
  `__repr__` slots); decorated/wrapped methods (`functools.wraps`,
  `@mock.patch.object`) bind the receiver into the wrapper's `*args` and
  forward keywords; class-valued attributes construct with keywords.
- **array methods** (`modules/array_mod/specs.rs`): supplemental specs are
  keyed by the fully qualified native name, so every `array.array` method
  (`append`, `tobytes`, `__len__`, `__repr__`, ...) resolves.
- **`Path.mkdir(parents=True, exist_ok=False)`** on an existing directory
  raises `FileExistsError` with `[Errno 17]` (was base `OSError`).

## Remaining `test_subprocess` failures (27 of 353) by cause

1. **Signal enum repr** (1): `test_CalledProcessError_str_signal` —
   `repr(signal.Signals(6))` renders `6`, not `<Signals.SIGABRT: 6>`. The
   enum fix-up compares class-attribute identity
   (`getattr(enum_class, "__repr__")` vs the int base); Hydro's cached int
   type returns the `builtins.repr` wrapper while the subclass resolves the
   inherited scalar slot, so `Enum.__repr__` is never installed. Needs
   general class-attribute identity semantics (pprint-sensitive), not a
   subprocess fix.
2. **GC/weakref finalizer timing** (2): `test_leak_fast_process_del_killed`,
   `test_zombie_fast_process_del` — the synchronous `support.gc_collect()`
   does not observe the `ResourceWarning` because a conservative root keeps
   the `Popen` alive across the collection. Needs precise-root/codegen work.
3. **Interpreter shutdown hook** (1): `test_preexec_at_exit` — Hydro has no
   `_PyInterpreterState_GetFinalizing` equivalent, so `subprocess` cannot
   reject `preexec_fn` at finalization.
4. **gc module disable** (1): `test_preexec_gc_module_failure` —
   `gc.disable()` is a no-op in `modules/gc`, so the test's first
   `gc.isenabled()` assertion fails before any subprocess call.
5. **select over a raw pipe** (fixed in the vfork + raw-fd round):
   `test_select_unbuffered` — the raw `io.FileIO` body no longer reads ahead,
   so `select.select([f], ...)` sees the unread pipe byte.
6. **SIGINT default action** (1): `test_send_signal` — the child does not
   print `KeyboardInterrupt`; the default SIGINT handler does not raise into
   the interpreter.
7. **`bufsize=1` binary warning** (2): `test_bufsize_equal_one_binary_mode`
   (ProcessTestCase and NoPoll) — expected stderr warning vs actual output
   (`b'line\n' != b''`).
8. **`types.GenericAlias`** (2): `test_class_getitems` — `Popen[bytes]` /
   `CompletedProcess[str]` must be `types.GenericAlias` instances; class
   subscription needs `__class_getitem__` dispatch plus a constructible
   `types.GenericAlias`.
9. **`-X` launcher options** (1): `test_encoding_warning` — the launcher
   translation drops `-Xwarn_default_encoding`, and `io.open` does not emit
   `EncodingWarning`.
10. **post-timeout `communicate`** (2): `test_post_timeout_communicate_sends_input`
    (ProcessTestCase and NoPoll) — stdout/content mismatch after the timeout
    path closes stdin.
11. **mock / BrokenPipeError surface** (5): `test_communicate_BrokenPipeError_stdin_close`,
    `..._stdin_flush`, `..._stdin_write`, `..._stdin_close_with_timeout`,
    `test_broken_pipe_cleanup` — mock callable/`MagicMock.flush` and
    exception-cleanup gaps (partly vendored `unittest.mock`).
12. **mock kwarg surface** (1): `test_send_signal_race2` —
    `function.object() got an unexpected keyword argument 'new'`.
13. **PathLike argv / `os.PathLike`** (4): `test_pathlike_executable_replaces_shell`
    (2 classes), `test_run_with_pathlike_path`,
    `test_run_with_pathlike_path_and_arguments` — `os.posix_spawn` argv items
    still reject path-like instances, and a PathLike `args` value is not
    recognised as `os.PathLike` before sequence conversion.
14. **Timeout traceback formatting** (1): `test_run_with_shell_timeout_and_capture_output`
    — `list.format() got an unexpected keyword argument 'colorize'` while
    formatting the timeout traceback.
15. **`mock.patch` decorated methods** (3): the three
    `*_keyboardinterrupt_no_kill` tests — `mock.patch` needs
    `function.__dict__` on the decorated function.

A child `tea` process can still print usage to a closed stdout (the harness
closes its pipe) and panic with `tea: internal compiler error (ICE)`; that is
a Tea CLI stdout-error path (`../tea`), outside this repository's allowed edit
set. It does not change any test classification.

## Gate commands (final, vfork + raw-fd round)

- `cargo fmt --all -- --check` — green
- `cargo clippy --workspace --all-targets -- -D warnings` — green
- `cargo nextest run --workspace` — **3422 tests run: 3422 passed, 1 skipped**
  (includes the new vfork and raw-fd unit tests)
- `cargo build --release -p hydro-runtime` — green
- `cargo build --release --manifest-path ../tea/Cargo.toml` — green
- Four-test official triage — 3 hydro_pass, 1 hydro_fail (baseline rank),
  **0 timeout, 43.6 s** (`test_subprocess` 34.8 s, 27 failed of 353)
