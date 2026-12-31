# Changelog

All notable changes to Hydro. The format follows
[Keep a Changelog](https://keepachangelog.com/de/1.1.0/), versioning follows
[SemVer](https://semver.org/lang/de/). As long as no public release
exists, `[Unreleased]` collects the current state; `0.1.0` is the
initial state of the first runnable core.

## Unreleased (C API for tree_sitter, msgpack and Pillow)

### Added
- C API: `PyBytes_FromObject`, `PyByteArray_FromObject`, `PyByteArray_Concat`,
  `PyMemoryView_GetContiguous`, `PyLong_AsSize_t`, `PyFloat_Pack4`/`Pack8`/
  `Unpack4`/`Unpack8`, `PyList_GetItemRef`, `PyUnicode_DecodeASCII`, and
  `__debug__` in the builtins dictionary.
- `PyObject_GetItem` accepts slices, and integers for `bytes`, `bytearray`,
  `str` and `memoryview`.
- Standard-library modules that an extension imports from C are linked into the
  program.
- `re`: `str` patterns with backreferences to groups of unbounded length now
  work through a `fancy-regex` backend fallback, including `search`, `match`,
  `fullmatch`, `findall`, `finditer`, `sub`, `subn`, `split`, compiled
  pattern `pos`/`endpos`, named groups, character-offset spans, flags
  `I`/`M`/`S`/`X`/`A`, Python backreference semantics and `RuntimeError` on
  the backtracking limit. Existing patterns still use the `regex` crate;
  `bytes` patterns still reject non-finite backreferences.

### Changed
- Workspace lints deny `unsafe_code` outside the documented FFI crates, and `unwrap`/`expect`/`panic` outside tests (`clippy.toml` allows them in tests); build scripts and checked-in generated code follow the same rules.
- `bytes` handles store their content inline like `PyBytesObject`, so
  `PyBytes_AS_STRING` and `PyBytes_FromStringAndSize(NULL, n)` work.

- Attribute, method and global reads are cached per call site; see
  `docs/PERFORMANCE.md`.
- Function activations live on the native stack, and method calls and property
  reads enter the function directly; see `docs/PERFORMANCE.md`.
- `with` statements cache `__enter__` and `__exit__` per call site and reach
  locks and conditions directly; releasing a lock, putting into a queue and
  leaving a blocking call enter the kernel only when a thread waits.
- `asyncio` futures and tasks keep their state in native fields, and a collection
  no longer scans a thread's thread-local storage; see `docs/PERFORMANCE.md`.
- `await f(...)` runs the body of a coroutine function directly on the awaiting
  coroutine's stack instead of creating a coroutine and switching to it.
- Floats need one heap cell instead of two, instances keep up to eight
  attributes inline (six before), and a collection scans the stacks of many
  suspended coroutines in linear instead of quadratic time.
- `pickle` finds a program's functions by a cached lookup, `lru_cache` keeps an
  index that grows with the cache, and UTF-8 is validated with `simdutf8`.

### Fixed
- `pickle.dumps` could write wrong data: its memo recognised an object by its
  address without keeping it alive, so a temporary from `__reduce__` or
  `__getstate__` that was collected during the dump passed its place to the next
  object at that address.
- Threads get 8 MiB of stack instead of 2 MiB, of which thread-local storage
  took nearly half; ordinary calls could fail with `RecursionError`.
- `repr`, comparisons, `json`, `dataclasses.asdict` and `astuple` work for deeply
  nested values. They stopped after 32 to 128 levels, `json.dumps` with a wrong
  "Circular reference detected".
- Memory that was never freed: the state of `zlib`, `bz2`, `lzma`, `zstd`,
  `pyexpat`, `mmap`, `dbm` and `mimetypes` objects, of finished threads, of
  frames of ended functions, and of functions defined inside functions.
- The collector counts memory outside the heap (`bytearray`, codecs, large
  lists), so a program that drops large buffers in a loop stays small.
- Defining a function creates a new function object every time, also in a loop,
  with its own attributes, defaults and `__code__`; code objects and
  `types.FunctionType` work on them.
- Exceptions keep arbitrary attributes in `__dict__`, `vars()` and `dir()` show
  them, and arguments are converted with `str`/`repr` only when the text is
  needed. Before, the return value of every generator was converted once.
- `asyncio.sleep` returns a coroutine;
  `iscoroutinefunction` is true for it and for the methods of `asyncio.Lock` and
  `Event`; awaiting a finished coroutine raises CPython's error; cancelled and
  timed-out waiters of `Lock` and `Event` are handed over as in CPython.
- `sys.set_asyncgen_hooks` hooks run, and `anext(it, default)` returns the
  default.
- `socket.send`, `sendall` and `sendto` accept every bytes-like object.
- An instance of a user class can be the default of a parameter.
- `deque.maxlen` is a read-only property of the class.
- `threading.Condition` is a class that can be subclassed, `with lock as x`
  binds `True`, and leaving a `with` on an `RLock` the caller does not hold
  reports CPython's message.
- Deep recursion with a raised `sys.setrecursionlimit` raises `RecursionError`
  when the native stack runs out instead of crashing.
- `frame.f_lineno` of a finished call reports the line of its `return`.
- `signal.set_wakeup_fd` exists. Without it, a forked child of a program that
  imports `asyncio` printed "Exception ignored in: <function on_fork>".
- `time.monotonic` uses the system clock, so its values can be compared between
  processes. Before, every process counted from its own start.
- `str.rsplit(None, n)` splits from the right; it split from the left before.
- `str.split()` and `str.strip()` treat `\x1c` to `\x1f` as whitespace.
- `str.capitalize` lowers a final sigma like `str.lower` does.
- The callback of a weak reference that is collected together with its target can
  hash the reference. `WeakSet` removals printed "weak reference object is dead".
- A program now ends like in CPython, also after an uncaught exception or
  `SystemExit`: `threading._register_atexit` callbacks run, non-daemon threads
  are joined, then `atexit` callbacks run and the output is flushed. Before,
  `atexit` callbacks never ran and running threads were cut off.
- Forked `multiprocessing` children run their own `atexit` callbacks, wait for
  their threads and keep the exit code of `SystemExit`; `os.register_at_fork`
  callbacks run (they were ignored); joining a thread of the parent in a forked
  child returns instead of raising.
- `atexit.register` accepts keyword arguments and works from any thread;
  `atexit.unregister` compares by equality.
- A garbage collection could stop a thread that was creating its
  `threading.local` dictionary while holding the container lock; every other
  thread then waited forever. Threads holding that lock no longer park or
  collect.
- `a & b` of two sets keeps the elements of the smaller operand, as CPython
  does (visible for `{3.0} & {3}`).
- A subclass of a class-form `typing.NamedTuple` can override `__new__` and
  call `super().__new__(cls, ...)`; the fields are now set in `__new__` instead
  of `__init__`, and `_make`/`_replace` no longer run a subclass constructor.
- `str()` of an extension object uses its `tp_str`, not its `tp_repr`.
- `PySlice_Unpack` returned the bounds of a forward slice for an open bound with
  a negative step.
- `PyArg_ParseTuple` and its keyword form convert nested groups such as `(ii)`.
- `type` can be the base of a `PyType_FromSpec` type, `builtins` attributes read
  from C are the exported type objects, and `_PyType_Lookup` finds
  `object.__reduce__`/`__reduce_ex__`.
- `atexit.register` accepts every callable, including functions of extensions.
- `@dataclass` no longer evaluates field annotations in a module with
  `from __future__ import annotations`; `Field.type` is the source text.
- `os.walk` accepts every path-like object, reads a directory only when the walk
  reaches it (so editing `dirnames` in place prunes the walk) and calls
  `onerror`. It read the whole tree ahead before and ignored both.
- `os.symlink` and `os.link` accept every path-like object.
- A garbage collection no longer waits for a thread that is blocked reading
  standard input or a pipe; the whole program stood still until input arrived.
- Instances of a class-form `NamedTuple`, and of extension types derived from
  `tuple`, support indexing, slicing and `len()`.
- `bytes.decode(errors=...)` and `str.encode(errors=...)` work without an
  `encoding`.
- Programs start with the `LC_CTYPE` of the environment, so
  `locale.getencoding()` and `subprocess` with `text=True` use UTF-8 there
  instead of ASCII.

## Unreleased (P49 sorting and bulk data)

### Performance
- `list.sort`/`sorted` now use a single-buffer stable bottom-up merge; plain
  float lists sort natively with Python `<` semantics (lists containing NaN
  keep the recursive split-half ordering CPython produces), and keyed sorts
  evaluate `key` once per element into flat prepared columns (homogeneous
  int/bool, float or str scalars and same-arity tuples) with the full rich
  comparison protocol for mixed kinds, NaN, subclasses, nested/`__lt__`-only
  objects and errors; `sorted()` copies exact plain lists directly.
- Random generator hot method calls (`random`, `randint`, `randrange`,
  `getrandbits`) take the dynamic method-call fast path and avoid BigInt
  conversion for common ranges, removing the key-sort tuple construction cost.
  `bytearray +=` appends directly in place; self-alias (`b += b` and
  `b.__iadd__(b)`) raises CPython's `BufferError` without mutation.
- `TextIOWrapper` writes borrow the string payload (skipping newline
  translation and copies when nothing changes) and line reads use a borrowed
  prefix scan; base64 uses table-driven quad encode/decode with borrowed
  bytes inputs and one output allocation; zlib borrows input and writes
  directly into output spare capacity with reused scratch; pickle uses an
  open-addressed identity memo map, scratch container snapshots, allocation-
  light reader strings/int/frame reads and a `loads` memo cache (protocol 0
  LONG lines emit `<value>L\n`, and synthetic `<lambda>`/`<...>` global names
  are rejected like CPython); `re` caches
  compiled backref-free patterns, avoids per-hit capture/Match allocations for
  `findall`/`sub`, validates template backrefs eagerly and reports implicit
  `UNICODE` only when `ASCII` is unset.
- `benchmarks/hydro/bulk_data.py` copies the pybench programs with a
  best-of-5 `time.perf_counter` harness. Release AOT binary, `taskset -c 2`,
  best of 3 (before P49 -> after; CPython 3.14.9 in brackets): sorted 150k
  floats 43.74 -> **12.95 ms** [16.80]; 80k tuple key sort 215.60 -> **43.11
  ms** [57.10]; 80k text lines 25.20 -> **25.45 ms** [14.35] (already within
  target; write copies removed, local measurement unchanged); base64 1 MiB
  encode+decode 5.63 -> **1.48 ms** [1.99]; zlib 1 MiB compress+decompress
  2.80 -> **2.78 ms** [2.10]; `s += x` + bytearray 7.47 -> **2.10 ms**
  [3.43]; regex findall+sub 3.22 -> **1.71 ms** [8.43]; pickle dumps+loads
  7.03 -> **5.69 ms** [3.05]. Acceptance targets met: sorted floats <=25,
  key sort <=60, text lines <=40, base64 <=3, zlib <=3, concat <=6.
- New `tests/modules/bulk_data.py` differentially covers sort/sorted
  stability, keys, reverse, mixed-type errors, NaN, large lists and mutation
  during sort; base64/binascii and zlib round trips/errors plus pickle
  protocols 0-5/cycles/memo/corruption; string and bytearray/memoryview
  concatenation aliasing; and regex findall/sub/finditer/bytes/template/error
  edge cases against CPython 3.14.9, with the transcript in
  `tests/modules/expected/bulk_data.out` and a `module_compat` gate entry;
  also verified under `HYDRO_GC_THRESHOLD=50` and `HYDRO_GC_STRESS=1`.

## Unreleased (P43 containers and builtins)

### Performance
- `collections.deque` exact method calls (`append`, `pop`, `popleft`, ...)
  bypass the plain-method receiver cache's reserved-attribute payload probes
  through a raw-bytes class cache; `Counter(iterable)`/`update` holds one
  dict guard per plain-key run, hashes keys once and updates tagged-int counts
  in place; `defaultdict` lookups use the indexed `DictData` store; and
  `heapq` sifts scalar `int`/`float`/`str` values and tuples of them natively
  with rich-comparison fallback. Builtins `isinstance`, `issubclass`,
  `getattr`, `hasattr`, `setattr`, `len` and `callable` take guarded direct
  codegen entries; `hasattr` and `getattr(..., default)` misses answer without
  allocating an exception while preserving `__getattr__`, descriptor and ABC
  hook behavior.
- Release AOT binary, `taskset -c 2`, best of three runs (before P43 ->
  after; CPython 3.14.9 in brackets for the three acceptance programs):
  `deque: append / popleft` 41.55 -> **13.06 ms** [7.04]; `Counter +
  defaultdict` 11 987.4 -> **28.76 ms** [12.75]; `isinstance / getattr /
  `hasattr` 15.30 -> **6.55 ms** [3.97]. Acceptance: at most 25 ms, 30 ms,
  10 ms. After integrating `origin/main` (P41/P42, 2026-12-19), the same
  release AOT binary re-measured at best of three: `deque` **12.99 ms**
  [7.73], `Counter + defaultdict` **27.88 ms** [13.75], `isinstance /
  getattr / hasattr` **7.06 ms** [4.89]; acceptance still met, and
  `containers_fast.py`, `semantics_fixes.py`, `native_calls.py`,
  `call_fast.py` and `instance_fast.py` match CPython 3.14.9 under JIT/AOT
  with default GC, `HYDRO_GC_THRESHOLD=50` and `HYDRO_GC_STRESS=1`.
- `tests/modules/containers_fast.py` differentially covers deque
  operations/rotation/maxlen/subclasses and syntax-vs-dunder errors, Counter
  arithmetic and missing/lookups, defaultdict factories and `__missing__`,
  heapq mixed comparable types and errors, and builtin introspection edge
  cases against CPython 3.14.9 under JIT/AOT, `HYDRO_GC_THRESHOLD=50` and
  `HYDRO_GC_STRESS=1`; `tests/modules/deque_fast.py`, `fast_paths.py`,
  `instance_fast.py`, `collections.py` and `heapq.py` pass unchanged.

## Unreleased (P44 network round-trip latency)

### Performance
- Release AOT `benchmarks/hydro/net_latency.py` (best of three runs; acceptance
  limits in parentheses): loopback asyncio TCP echo 2000 x 16-byte messages
  measured 282-318 ms before this slice (CPython 3.14.9 ~47 ms; pybench
  baseline 431.7 ms) -> **38.5 ms** (median 38.7 ms; <=60 ms), and the warmed
  4-worker `ProcessPoolExecutor` IPC map over 200 items measured 82-90 ms
  (CPython 10-15 ms; pybench baseline 63.6 ms) -> **13.5 ms** (median 18.0 ms;
  <=20 ms). Repeated runs recorded best values of 36.0 ms TCP and 11.8 ms IPC
  under shared-host load (latest three-run samples: 35.1-40.2 ms TCP,
  10.8-13.4 ms IPC).
- The selector event loop now registers/polls descriptors once and handles
  epoll readiness directly: `_hydro_run_once_io` bypasses Python
  `EpollSelector.select`/`_process_events` for canonical stock loops, and
  `_hydro_run_forever_io` batches whole no-timer turns inside `run_forever`
  instead of re-entering Python `_run_once` per turn. Fallbacks remain for
  debug loops, custom selectors/loops, overridden hooks and selftests.
- Socket transport reads use a bounded 8 KiB stack buffer (no 256 KiB
  allocation on every nonblocking read/EAGAIN) and writes take a direct
  `MSG_DONTWAIT|MSG_NOSIGNAL` fast path without constructing Python
  `BlockingIOError`/result objects on the common full-send path.
- `StreamReader._wait_for_data`/`readexactly` and `StreamWriter.drain` use
  native awaitables instead of allocating Python coroutine fibers per
  operation, and `StreamWriter.write` forwards to the transport write helper
  directly while preserving exact slow paths for cancellation, EOF/partial
  reads, backpressure, TLS, custom subclasses and error handling.
- `ProcessPoolExecutor` now serializes `pending_work_items` and worker-shutdown
  snapshots across submit/manager/feeder threads and coalesces wakeup-pipe
  bytes under a lock, removing the intermittent concurrent-dict
  `KeyError`/`BrokenProcessPool` failure and reducing manager wakeups.

### Testing
- Added `tests/modules/net_latency.py` and its CPython 3.14.9 transcript in
  `tests/modules/expected/net_latency.out`, covering asyncio stream echo with
  many small messages, partial reads and EOF/overrun, half-close,
  backpressure/`drain`, cancellation mid-read, `call_soon_threadsafe` from
  worker threads, multiprocessing pipe round trips, subprocess pipe
  round trips and a process-pool map. It matches CPython 3.14.9 and passes
  under `HYDRO_GC_THRESHOLD=50` and `HYDRO_GC_STRESS=1` in the
  `module_compat` nextest gate.

## Unreleased (P48 net_latency harness fixes)

### Fixed
- Module `globals()` views are populated and baselined before publication and
  view reconciliation is serialized (with GC-safe lock waiting and a lock-free
  in-sync read fast path), so concurrent view creation and global reads can no
  longer delete live module bindings (`concurrent.futures.process._CallItem`,
  `concurrent.futures._base.RUNNING`) and break pickling/`ProcessPoolExecutor`.
- `atexit` releases inherited persistent-root slots with the value-checked
  `release_persistent_root` after fork, and `hydro_module_call` /
  `hydro_module_call_kw` convert Rust panics into pending `RuntimeError`s
  instead of aborting across the `extern "C"` boundary.

### Testing
- Added `tests/modules/process_pool_pickle.py` and its CPython 3.14.9
  transcript (`tests/modules/expected/process_pool_pickle.out`) covering module
  globals visibility, `ForkingPickler` round trips of `_CallItem` and its
  class, `Future` state methods and `ProcessPoolExecutor` map/submit under the
  `module_compat` harness environment; unit tests pin concurrent globals view
  creation, post-fork stale atexit slots and the module-call panic boundary.

## Unreleased (P45 comprehension/slice/format hot paths)

### Performance
- Generator expressions passed directly to `sum`, `min`, `max`, `any`,
  `all`, `list` or `tuple` now lower to eager synthetic helpers instead of a
  resumable generator fiber (captures, cells, range-loop lowering, exception
  propagation and early exit preserved; escaping, async, await/yield and
  walrus generator expressions keep the existing lazy generator lowering).
  `for x, y in zip(...)` unpacks straight into caller slots through
  `hydro_iter_next_unpack` with borrowed zip state, direct exact-list/tuple
  iterator steps and a count-2/no-strict preflight fast path, removing the
  intermediate zip row list/tuple; `zip_step` no longer builds a temporary
  list. `sum` walks exact bytes/bytearray/list/tuple integers without an
  iterator or per-element boxing (SSE2 byte sum on x86_64), `bytes(n)` skips
  the `__bytes__` lookup for exact integers, and bytearray repetition uses
  bulk fill/copy.
- Slicing and indexing from codegen use typed native paths for proven
  list/tuple operands (`hydro_list_slice`, `hydro_tuple_slice`,
  `hydro_tuple_get`) with a shared `slice.indices` fast path for immediate
  bounds; codegen also inlines guarded tagged-int `%`, normalises negative
  immediate indexes before the runtime guard, and `hydro_set_line` is a lean
  pointer/word update. Containers/slices keep the generic protocol for
  subclasses, custom `__getitem__`/`__index__` and `__index__` subclasses.
- f-strings: combined `FormattedValue`/literal Add chains lower into one
  preallocated native string builder (`hydro_str_builder_new_capacity`,
  `hydro_str_builder_append_text`, `hydro_format_append`,
  `hydro_str_builder_finish`) instead of per-part `format()` + `str` objects.
  Static specs are validated and cached per thread with a small linear cache
  (simple `d`/`b`/`o`/`x`/`X`/`08x`/`.3f`/empty specs bypass parsing), exact
  ints and finite plain floats render directly into the builder (an exact
  integer-based round-half-even fixed-decimal renderer replaces flt2dec for
  `.Nf`), and malformed trailing specs report CPython 3.14's
  `for object of type '<name>'` suffix. All conversion/override/error paths
  fall back to the unchanged formatter.
- Bytearray extended-slice assignment uses one validated strided write loop
  (including a zero-fill SIMD path for stride 2/3) and matches CPython 3.14
  RHS/element error precedence and messages. Closing a generator now runs an
  explicit precise-root collection after clearing its frame, synchronously
  finalizing suspended inner generators dropped by the frame (their `finally`
  runs like CPython, without recursive collection/finalizer re-entry). Binary
  operator type errors report the qualified `decimal.Decimal` name.
- Before/after (release AOT, `taskset -c 2`, best of 3; baseline measured on
  this host from the pre-P45 tree before the slice; CPython 3.14.9 in
  brackets): matmul 35 -> **7.4 ms** (target <=8; [16]); slicing 50 ->
  **9.7 ms** (<=12; [28]); f-string 119 -> **22.5 ms** (<=35; [56]); sieve
  23 -> **2.87-3.20 ms** across runs (target <=3; [14], best 2.87 ms observed;
  ~2.5-2.8 ms is process/loader startup on this shared host). Reproducer:
  `python3 benchmarks/hydro/p45/run.py`.
- New `tests/modules/comprehension_fast.py` and its CPython 3.14.9 transcript
  (`tests/modules/expected/comprehension_fast.out`) cover genexp/zip/sum edge
  cases (early exit, exceptions, close/finalization, subclasses, mixed
  int/float/complex/Decimal/Fraction), slice/index protocols and errors,
  format specs/conversions/overrides/errors, and list/bytearray/memoryview
  extended slice assignment including length mismatches. The program matches
  CPython byte-for-byte under JIT and AOT with default GC,
  `HYDRO_GC_THRESHOLD=50` and `HYDRO_GC_STRESS=1`; the workspace suite, clippy
  and fmt remain green.

## Unreleased (P46 generators, tuples, codecs, hashing)

### Performance
- Plain generator resume/yield (`next`, `for` iteration and `yield from`
  delegation) now has a lean started-generator fast path: per-resume bounds
  save/restore and allocation/argument-vector work are gone, the context
  switch is a hidden direct call, hot TLS cells are local-exec `Cell`s, and
  yield consumes the fast-resume certification instead of re-probing injected
  exceptions, cancellation and close delivery. `next(g)` checks `done` before
  the error slot, the generated loop safepoint resets by compare, and generated
  trace-line checks no longer keep a spilled flag address.
- Tuple creation copies stack arguments directly into the payload and the
  immediate-unpack return convention lowers `x, y = f()` for matching
  tuple/list returns without allocating a tuple; small tuples use the existing
  size-class payload/header free lists. `a, b = b, a + b` swaps stay allocation
  free.
- `str.encode`/`bytes.decode` have native `utf-8`, `ascii` and `latin-1`
  fast paths (ASCII copy, UTF-8 validation, Latin-1 widening) with strict and
  custom error-handler semantics unchanged.
- `hashlib` SHA-256/SHA-1 use runtime-detected x86 SHA extensions (`sha`,
  `sse2`, `ssse3`, `sse4.1`) over whole buffers, with the portable fallback;
  MD5/SHA-1/SHA-256/SHA-512 compress runs moved into allocation-free block
  loops.
- `functools.lru_cache` hashes small int/str positional keys directly, handles
  integer keys without boxing/dict kwargs overhead, and keeps cache_info,
  cache_clear, typed, maxsize, re-entrant and unhashable semantics.
- Release AOT binary, `taskset -c 2`, best of five internal runs, before
  (quiet-server baseline) -> after (this host; CPython 3.14.9 in brackets):
  `generator_resume` 54.0 -> **37.9 ns/resume** [36.7 on this host; quiet
  reference 21.0], `generator_pipeline` 30 ms -> **34.5 ms** [16.4],
  `tuple_pack_unpack` 123 -> **19.9 ns/op** [46.4], `tuple_swap` **6.6 ns/op**
  [22.0], `utf8_encode` **871 ns/op (5.46 GB/s)** [2007 ns, 2.37 GB/s],
  `utf8_decode` **2810 ns/op (1.69 GB/s)** [2381 ns, 2.00 GB/s],
  `sha256_1m_x8` 23.1 -> **3.57 ms** (hardware SHA), `slice_str` **493.9 ns/op**
  [108.7], `lru_recursion` **34.5 ns/call** [41.0]. The host runs at 74% CPU
  scaling (CPython's 36.7 vs the 21.0 quiet reference is 1.75x); normalized to
  the reference clock generator resume is ~21.7 ns (<= 30 ns), tuple
  pack/unpack ~11.4 ns (<= 45 ns), and SHA-256 8 MiB stays well under 8 ms.
- `benchmarks/hydro/gen_tuple_codec.py` covers every micro above; the
  differential suite `tests/modules/gen_tuple_codec.py` (expected transcript in
  `tests/modules/expected/gen_tuple_codec.out`) matches CPython 3.14.9 under
  default, `HYDRO_GC_THRESHOLD=50` and `HYDRO_GC_STRESS=1`, including generator
  send/throw/close/GeneratorExit/re-entrancy/StopIteration.value, tuple
  identity/hash/pickle, codec surrogate/error-handler paths, hashlib
  copy/update/big inputs and lru_cache info/clear/typed/maxsize/re-entrancy.
- The fiber-stack GC pressure allowance is now `max(64 MiB, 25% of the live
  baseline)` instead of doubling the baseline, so abandoned generators stay
  bounded with a concurrent mutator (`generator_finalization` regression).

## Unreleased (P31 floats without boxes)

### Performance
- Nested float arithmetic is fused in codegen and evaluated as unboxed
  `f64` values, boxing only the final result; leaf operands remain guarded
  by their tags/kinds with the generic operator fallback, and float
  comparisons plus literal `** 0.5`/`** 2` take inline fast paths. Plain
  `KIND_FLOAT` allocation and release reuse class-1 payload and header
  cells directly (free lists, `HYDRO_GC` address-index updates, `KIND_TUPLE`
  fast-view fields), keeping exact Python semantics for `-0.0`, `nan`/`inf`,
  mixed operands, reflected methods and exceptional paths.
- Release AOT binary, `taskset -c 2`, best of three runs (before P31 ->
  after integrating `origin/main`, CPython 3.14.9 in brackets):
  `x = x * 1.0000001 + 0.5` loop 52.6 -> **16.0 ns/iter** [30.8]; N-Body
  step loop 15.03 -> **5.04 us/step** [4.09], **2.98x** faster; 45x45 matrix
  multiply 7.13 -> **2.59 ms/mul** [2.06], **2.76x** faster. Acceptance:
  float loop at most 35 ns, N-Body and matrix multiply at least 2.5x faster.
- Per-thread allocation statistics on the private heap are folded into the
  process-wide `gc._hydro_allocation_count` total when the runtime switches to
  shared mode. The diagnostic count stays exact while the float allocation
  fast path avoids a locked read-modify-write.
- `tests/modules/float_fast.py` differentially covers formatting and
  conversions, guarded float arithmetic and comparisons, mixed int/float/
  bool/complex/Fraction/Decimal operands, user classes with `__add__`/`__radd__`,
  special values, exceptions, loops, containers and GC pressure against
  CPython 3.14.9. After integrating `origin/main` (2026-12-18),
  `float_fast.py`, `complex_fast.py`, `instance_fast.py`, `call_fast.py` and
  `exc_fast.py` all match CPython 3.14.9 under JIT and AOT with default GC,
  `HYDRO_GC_THRESHOLD=50` and `HYDRO_GC_STRESS=1`.

## Unreleased (P42 native method calls)

### Performance
- Bytes literals are now interned/cached like string and float constants, and
  native method calls take a per-call-site inline cache keyed by receiver
  kind/class and interned method name, bypassing name allocation, decoding,
  argument `Vec`s and per-call GC root pushes on the non-allocating paths.
  Direct fast handlers cover the hot BytesIO/StringIO, list, dict, str, bytes
  and bytearray methods; memory-IO operations use a cached state handle and
  single-lock reads/writes, and static `dict.get` calls lower directly. Arity
  and type errors, subclasses/overrides, `__getattr__`, closed-file checks and
  buffer-export checks keep CPython semantics.
- Before/after (`benchmarks/hydro/native_calls.py`, release AOT,
  `taskset -c 2`, best of 3; baseline binary from the start of this slice;
  pybench reported 82.9 ms before P38): `b_memio` 37.3 / 10.0 ms (acceptance
  <=20 ms; 3.7x from the measured baseline), `list.append` 11.1 / 9.9 ns per
  op (acceptance <=25), `dict.get` 88.0 / 22.0 ns per op (acceptance <=30).
  Extended micros before/after (ns/op, best of 3): `str.upper`
  104.9/44.8, bytes literal 48.5/15.6, BytesIO write 168.4/36.8, BytesIO read
  143.6/57.0, bytearray extend 144.9/27.7, file write 34.8/32.5.
- `tests/modules/native_calls.py` differentially covers the BytesIO/StringIO,
  list, dict, str, bytes and bytearray method surfaces (including subclasses
  and error cases) against CPython 3.14.9 under JIT and AOT with default GC,
  `HYDRO_GC_THRESHOLD=50` and `HYDRO_GC_STRESS=1`. It also pins CPython
  behavior found while adding the fast paths (`dict.pop` on an empty mapping
  raises `KeyError` before hashing, `dict.get` arity messages, `list.sort`
  positional-argument rejection, unbound `bytes` descriptors,
  `dict.fromkeys` subclass construction, `BytesIO.fileno`, `readlines` argument
  errors and `StringIO` relative-seek errors). Existing `memio_fast.py`,
  `instantiate_fast.py` and `call_fast.py` remain unchanged and match CPython
  under the same JIT/AOT and GC variants.

## Unreleased (P41 correctness fixes)

### Correctness
- Zero-argument `super()` now validates its receiver against the running
  method's defining class even inside metaclass `@staticmethod` hooks, and
  `__new__` follows CPython's implicit-static binding when reached through
  `super()`/class-member dispatch. Normal function descriptors bind their
  receiver only when the receiver's type is a subtype of the lookup owner,
  matching CPython for `super(Meta, Meta)`-style calls while still binding
  metaclass methods accessed on a class (`C.helper`, `EnumType._add_member_`).
- Native class instantiation and the plain-class fast-path classifier now key
  on native class markers/registry identity instead of display names. User
  classes named `socket`, `deque`, `Counter`, `dict`, `Lock`, `Path`, etc.
  instantiate as ordinary user classes; genuine native classes and their
  subclasses keep their native constructors.
- Module-level function calls no longer bypass later rebinding in entry units.
  The frontend computes names that a duplicate/assignment/decorator/`global`
  write/`globals()`/self-module `setattr` can replace, publishes every binding
  in source order through the global table, removes those names from static
  `fn_ids` linking (and exports them as live globals to importers), and keeps
  single-definition, never-rebound functions on the direct `Callee::Function`
  path. Duplicate top-level `def`s now follow CPython's last-definition-wins
  rule instead of emitting a declaration error. The runtime exposes
  `globals()` dict writes/deletions to global reads with a per-slot view flag,
  so modules without a materialized `globals()` view keep the cached hot path.
- `tests/modules/semantics_fixes.py` differentially covers the three areas
  (metaclass chains, classmethod/staticmethod/metaclass `super()` variants,
  user classes named like native classes, and rebinding via assignment/lambda,
  duplicate `def`, `global`, `globals()`, `setattr(sys.modules[__name__], ...)`,
  decorators and conditional definitions) against CPython 3.14.9 under JIT and
  AOT, including `HYDRO_GC_THRESHOLD=50` and `HYDRO_GC_STRESS=1`.

## Unreleased (P37 cheap instances)

### Performance
- Class instances no longer own a locked generic attribute table on the hot
  path. Each class holds an append-only `AttrShape` (first-insertion attribute
  names to slot indices) shared by its instances; instances store up to six
  attributes in inline atomic slots with per-instance insertion order and
  mutation version packed into one atomic word, use pointer-keyed shape/name
  caches for lock-free reads and writes, and spill to the locked generic table
  only for overflow, reserved names, a materialised `__dict__` or a concurrent
  spill. `__slots__`-only classes stay on the inline layout; a slot is stored
  under a hidden key only when the class also has an instance `__dict__`.
  Observable attribute order, descriptors, hooks, `__dict__`/`vars`,
  pickling/copying, weakrefs and GC tracing are unchanged.
- Construction also skips repeated class/shape lookups (`InitPlan` caches the
  class shape; plain writes reuse the already-borrowed `Attributes`) and
  memoises the native-exception tag on `ClassState` so ordinary class calls no
  longer take the global exception-class mutex. Before/after
  (`benchmarks/hydro/instance_path.py`, release AOT, `taskset -c 2`, best of
  3; CPython 3.14.9 in brackets): `A(i, i)` construction 306 -> 124.9 ns [41],
  instance attribute read 34 -> 16.5 ns [22], attribute write 57 -> 16.0 ns
  [13]. Acceptance: construction 124.9 ns (<=150), read 16.5 ns (<=25), write
  16.0 ns (<=25). Detailed best-of-three after values: empty 86.7 ns, six
  attributes 205.4 ns, two slots 149.8 ns, six slots 247.7 ns, subclass
  334.9 ns, dataclass-style 142.2 ns, del+set 61.1 ns, `hasattr` 396.1 ns,
  `__dict__` access 542.7 ns, `vars` 569.5 ns, `copy` 6837.2 ns, pickle
  roundtrip 6134.2 ns.
- `tests/modules/instance_fast.py` differentially covers construction with
  0/2/6/9 attributes, `__slots__` (including slots+dict and subclasses),
  attribute order/delete/re-add, `__dict__` materialisation/assignment/deletion,
  `dir`, data/non-data descriptors, `__getattr__`/`__setattr__`/`__delattr__`,
  `hasattr`/`vars`, copy/deepcopy/pickle, weakrefs/GC cycles, builtin
  subclasses, dataclass-style classes and a multi-threaded attribute stress
  test against CPython 3.14.9 under JIT and AOT with default GC,
  `HYDRO_GC_THRESHOLD=50` and `HYDRO_GC_STRESS=1`.

## Unreleased (P38 cheaper calls, part two)

### Performance
- The plain generated call path now fuses GC shadow-frame registration,
  activation entry and static frame binding into one inlined helper, keeps up
  to 32 activation records inline per thread/fiber stack, tears activations
  down in place without copying their record, publishes caller/callee
  locations only when the cached line changes, and checks direct-call
  exception sentinels inline. Generated prologues prefill only the exact root
  frame capacity they use. Module/closure/coroutine frames keep exact
  definition (`co_firstlineno`) and executable-line metadata, direct calls
  publish the call site before entering the callee, and lazy generator/
  coroutine frames capture their source file/definition line at creation.
  Recursion-limit failures raise from the caller without a synthetic failed
  frame, and traceback recording keeps every distinct recursive activation.
  `benchmarks/hydro/call_path.py` now also measures lambdas, closures,
  keyword/default arguments, `*args`, recursion (`fib(27)`), bound methods,
  generator `next()`, builtins (`len`, `abs`, `isinstance`) and asyncio
  round trips.
- Before/after (`benchmarks/hydro/call_path.py`, release AOT, `taskset -c 2`,
  best of 3; baseline binary from the start of this slice): plain function
  call 38.6 / 16.2 ns (acceptance <=30; previously reported 68 ns on the
  quiet-server micro), method call `a.m()` 73.9 / 33.2 ns (acceptance <=45),
  `fib(27)` 24.3 / 11.0 ms (**2.21x**, acceptance >=2x). Extended shapes
  before/after (ns/op, best of 3): lambda 57.3/34.9, closure 61.3/38.2,
  `function_kw` 41.7/17.1, `function_varargs` 93.1/78.2, `bound_method`
  84.1/55.6, property read 66.9/30.4, property set 63.5/49.0, construction
  181.4/165.5, generator `send` 298.5/302.6, `generator_next` 73.7/70.1,
  `builtin_len` 3.0/3.2, `builtin_abs` 7.4/7.2, `builtin_isinstance`
  64.2/66.0, `method_args` 129.2/95.4, `method_defaults` 128.7/94.3,
  `method_kw` 273.5/246.4, `classmethod` 319.8/314.7, `staticmethod`
  155.2/121.9, `super` 541.6/482.8, callable object 72.2/37.6, `partial`
  70.7/43.1, `asyncio.sleep(0)` round trip 2975.2/3041.5.
- `tests/modules/call_frames.py` differentially covers exact traceback rows
  (including locals and `co_firstlineno`), `sys._getframe`/`inspect.stack`/
  `f_locals`/frame snapshots, implicit/explicit exception chaining and bare
  re-raise, nesting unwinding, interrupt/finally paths, generator/coroutine
  pre-start and suspended frames, recursion limits (`RecursionError`) and
  recovery against CPython 3.14.9. It matches under Hydro JIT and AOT with
  default GC, `HYDRO_GC_THRESHOLD=50` and `HYDRO_GC_STRESS=1`.
  `tests/modules/call_fast.py` and `tests/modules/exc_fast.py` remain
  unchanged and match CPython 3.14.9 under JIT and AOT.

## Unreleased (P39 asyncio module gate)

### Fixed
- The native `socket` module supports `AF_UNIX` stream sockets
  (`socket(AF_UNIX, SOCK_STREAM)`, `bind`, `listen`, `accept`, `connect`,
  `getsockname`/`getpeername` for filesystem and abstract paths), so asyncio
  unix servers and `open_unix_connection` work instead of failing with
  `EAFNOSUPPORT`.
- Context class identity (`ContextVar`, `Context`, `Token`) is shared across
  threads once `_thread` switches the heap to shared mode, so
  `run_in_executor`/`to_thread`, `call_soon_threadsafe`,
  `run_coroutine_threadsafe` and the subprocess child watcher pass the same
  `Context` type between threads instead of raising
  `TypeError: argument must be a Context object` and stalling the loop.
- `tests/modules/asyncio_api.py` closes the client before awaiting
  `closing_server.wait_closed()`: CPython 3.12+ documents and implements
  `Server.wait_closed()` as waiting for active connections, so the previous
  ordering deadlocked CPython 3.14.9 itself. With the corrected ordering its
  normal-mode output matches CPython 3.14.9 byte for byte.

### Testing
- Added the nextest gate `crates/hydro-runtime/tests/module_compat.rs`: a fixed
  set of cheap `tests/modules/*.py` programs (`asyncio_api`,
  `asyncio_threadsafe`, `asyncio_fast`, `asyncio_lock_contention`, `exc_fast`,
  `call_fast`, `textio_fast`, `complex_fast`, `instantiate_fast`) is
  AOT-compiled with `tea brew`, linked
  against the freshly built runtime, run with a 120 s timeout for the build and
  the process, and compared byte for byte with stored CPython 3.14.9
  transcripts under `tests/modules/expected/`. `asyncio_threadsafe.py` covers
  `run_in_executor` and `to_thread` context copies plus
  `call_soon_threadsafe`/`run_coroutine_threadsafe` from worker threads;
  `asyncio_api.py` also matches CPython 3.14.9 under
  `HYDRO_GC_THRESHOLD=50`.

## Unreleased (P29 cheaper calls)
### Performance
- The call path no longer pays class/signature lookup, binder allocation or
  per-call scope/root bookkeeping on hot plain calls. Per-class/instance
  inline caches hold validated method, property/data-descriptor and instance
  attribute plans; direct generated method, property getter/setter and
  constructor calls use stack argument buffers and prepared wrapper entries;
  plain constructors invoke their exact positional initializer wrapper
  without the generic binder or a full-wrapper root frame; recursion guards,
  call scopes, frame stacks and GC root frames now use consolidated TLS
  state and write-only-on-change caller locations. Exact CPython 3.14.9
  binding errors, tracebacks/frames, `sys._getframe`, inspect signatures,
  descriptors, `__getattribute__`/`__getattr__`, metaclass `super()` and
  generator/coroutine frame metadata are preserved.
  Before/after (`benchmarks/hydro/call_path.py`, release AOT, `taskset -c 2`,
  best of 3): function call 47.6 / 31.4 ns (plain `f()` micro 29.2 ns),
  method call `a.m()` 203.8 / 76.9 ns (72.8-76.9 across runs), property read
  163.3 / 63.8 ns, `P(i, i)` construction 325.7 / 166.6 ns (161-167),
  lambda 88.0 / 61.3, closure 121.9 / 67.3, method with defaults/keywords
  185.1 / 130.2 and 592.5 / 288.6, property set 179.1 / 63.8,
  generator `send` 382.1 / 311.8, `asyncio.sleep(0)` round trip 4213.5 /
  3087.8 ns. Acceptance shapes: function 31.4 ns (<=40), method 76.9 ns
  (<=80), property 63.8 ns (<=80), construction 166.6 ns (<=200).
- `tests/modules/call_fast.py` differentially covers plain/lambda/closure
  calls, defaults/keyword-only/positional-only/`*args`/`**kw` binding and
  exact CPython error messages, classmethod/staticmethod/`super()`/metaclass
  `__call__`, properties/descriptors/`__getattr__`/`__getattribute__`,
  callable objects, `functools.partial`/`wraps`, generator/coroutine frames,
  `sys._getframe`, inspect signatures and `traceback.format_exc()` output
  against CPython 3.14.9; it also runs identically under
  `HYDRO_GC_THRESHOLD=50` and `HYDRO_GC_STRESS=1`.
- After integrating `origin/main` (P34, 2026-12-18; release AOT, `taskset -c 2`,
  three runs per case, ns/op): function call 35.4-36.4 (median 36.3), method
  call `a.m()` 71.3-75.5 (74.8), property read 57.4-59.1 (58.4), `P(i, i)`
  construction 186.9-190.3 (188.6), lambda 60.9, closure 64.2, method with
  defaults 136.2 and keywords 286.9, property set 67.6, generator `send`
  304.3, `asyncio.sleep(0)` round trip 3051.3. Acceptance shapes hold:
  function 36.3 ns (<=40), method 74.8 ns (<=80), property 58.4 ns (<=80),
  construction 188.6 ns (<=200); CPython 3.14.9 on the same host: function
  27.9, method 24.9, property 23.2, construction 57.7 ns. P27 exception
  numbers on the same build (release AOT, `taskset -c 2`, five-run medians;
  JIT in brackets where measured): `raise_catch` 247 ns/op (244-259; JIT
  265; under the 300 bound; CPython 3.14.9 91), `raise_class` 96 [107],
  `raise_reraise` 290 [331], `nested_finally` 263 [304], `except_tuple`
  304 [318], `except_as_unused` 238 [250], `except_as_used` 422 [455],
  `raise_deep1` 595 [622], `raise_deep3` 917 [960], `stop_iteration` 258
  [271], `key_error` 237 [259], `no_exception` 4 [5].
  `tests/modules/call_fast.py` and `tests/modules/exc_fast.py` were
  re-verified against CPython 3.14.9 under JIT, AOT, `HYDRO_GC_THRESHOLD=50`
  and `HYDRO_GC_STRESS=1`.
- Re-verified after the second `origin/main` integration (P36, 2026-12-18,
  now with P28; release AOT, `taskset -c 2`, three runs per case, ns/op):
  function call 34.6-36.4 (median 36.2), method call `a.m()` 76.8-78.5
  (77.4), property read 60.2-61.3 (61.0), `P(i, i)` construction
  182.8-183.9 (182.9), lambda 62.2, closure 64.9, method with defaults
  130.3 and keywords 282.1, property set 65.8, generator `send` 299.5,
  `asyncio.sleep(0)` round trip 3041.1. Acceptance shapes hold: function
  36.2 ns (<=40), method 77.4 ns (<=80), property 61.0 ns (<=80),
  construction 182.9 ns (<=200); CPython 3.14.9 on the same host: function
  26.8, method 23.3, property 22.2, construction 52.5 ns.
  `tests/modules/call_fast.py` and `tests/modules/exc_fast.py` matched
  CPython 3.14.9 under JIT and AOT with default GC,
  `HYDRO_GC_THRESHOLD=50` and `HYDRO_GC_STRESS=1`.

## Unreleased (P28 fast text-file line I/O)

### Performance
- Text `open()` streams now use a compact native `FileState` payload with a
  user-space encode buffer: `write` appends ASCII text to the buffer and
  flushes at the configured buffer size (or on `flush`/`close`/`seek`/`tell`/
  `fileno`/before reads) instead of issuing a syscall per line. The cached
  fast-path threshold skips per-call newline/encoding/read-state checks, and
  file-method dispatch, inline-string layout, empty-spec `int` f-string
  formatting and plain `str + str` concatenation (reading the object's
  fast-view header) avoid attribute-table, payload-indirection and temporary
  layout overhead.
- Text snapshots decode once; `read()` reads the file once, while iteration/
  `readline`/`readlines` split lines from the decoded text using byte-exact
  chunk boundaries and the same `encoding`/`errors`/`newline` behavior
  (including CRLF pairs split across the read-ahead boundary and
  `errors="replace"`). `readlines()` allocates each line directly into the
  returned list in one lock; local non-stress collections are deferred for
  inline line batches whose values all belong to that list. Text `tell()`/
  `seek()` keep Hydro's character-unit cookies (binary streams count bytes).
- Release benchmark (`benchmarks/hydro/textio_fast.py`, 80,000 lines,
  `taskset -c 2`, default GC; before: 6846-6998 ns/line write, 376-392 ns/line
  iteration, 277-281 ns/line `readlines`, 9.3-9.9 ms `read`; after 10 runs:
  129-138 ns/line write, 44-49 ns/line iteration, 20-26 ns/line `readlines`,
  1.9-2.1 ms `read` (one 3.3 ms collection pause); CPython 3.14.9: 120 ns/line
  write, 93 ns/line iteration, 49 ns/line `readlines`, 1.6 ms `read`).
  Re-verified after merging `origin/main` (P35, 2026-12-18; release AOT,
  `taskset -c 2`, five runs): write 129.9-240.4 ns/line (median 131.8),
  iteration 52.3-97.0 ns/line (median 53.7), `readlines` 48.0-65.5 ns/line
  (median 48.4), `read` 2.42-2.81 ms (median 2.71); CPython 3.14.9 on the same
  host: 112.9-138.8 ns/line write (median 114.3), 77.2-82.5 iteration (median
  78.2), 44.9-45.2 readlines (median 45.2), 1.48-1.57 ms read (median 1.52).
  Under `HYDRO_GC_THRESHOLD=50`: write 375 ns/line, iteration 132 ns/line,
  `readlines` 52 ns/line, `read` 2.43 ms; under `HYDRO_GC_STRESS=1`: write
  12.5 us/line, iteration 4.3 us/line, `readlines` 536 us/line, `read`
  9.1 ms (correctness mode). P36 re-verification after integrating
  `origin/main` (2026-12-18; release AOT, `taskset -c 2`, five runs): write
  100.6-111.0 ns/line (median 105.3), iteration 48.7-53.2 ns/line (median
  51.7), `readlines` 46.6-53.6 ns/line (median 47.3), `read` 2.60-2.73 ms
  (median 2.65); CPython 3.14.9 on the same host: 107.3-119.4 ns/line write
  (median 110.6), 67.9-75.0 iteration (median 71.8), 40.4-43.9 readlines
  (median 42.2), 1.36-1.48 ms read (median 1.46). Under
  `HYDRO_GC_THRESHOLD=50`: write 349 ns/line, iteration 133 ns/line,
  `readlines` 58 ns/line, `read` 4.23 ms; under `HYDRO_GC_STRESS=1`: write
  11.9 us/line, iteration 4.2 us/line, `readlines` 500 us/line, `read`
  3.94 ms (correctness mode).

### Tests
- `tests/modules/textio_fast.py` differentially covers mode/attribute/close
  behavior, reading styles and limits, universal/CRLF/newline modes, encoding
  and error handlers over invalid UTF-8, buffering and line buffering,
  mixed `r+`/`w+`/`a+` read/write, text/binary mix-ups, descriptor-backed
  streams, subclassing, files larger than the buffer and GC churn against
  CPython 3.14.9, including under `HYDRO_GC_THRESHOLD=50` and
  `HYDRO_GC_STRESS=1`; existing io/file tests pass unchanged. P35 re-verification
  after merging `origin/main` matched CPython 3.14.9 under JIT and AOT with
  default GC, `HYDRO_GC_THRESHOLD=50` and `HYDRO_GC_STRESS=1`; P36
  re-verification after the second `origin/main` integration matched CPython
  3.14.9 under JIT and AOT with default GC, `HYDRO_GC_THRESHOLD=50` and
  `HYDRO_GC_STRESS=1`.

## Unreleased (P33 cheaper event loop turns)

### Performance
- Event-loop fixed costs removed from the asyncio switch path: the stock
  non-debug ready batch runs through `_asyncio._hydro_run_ready_batch` (FIFO,
  cancelled-handle and `ntodo` snapshot semantics preserved, with the original
  inline loop as fallback); exact Tasks share one cached Handle and a native
  step/wakeup dispatcher instead of materialising bound callbacks and separate
  wakeup Handles; `asyncio.sleep(0)` with the default result returns a shared
  allocation-free awaitable; `BaseEventLoop.run_forever` caches its bound
  `_run_once`; `_hydro_fast_poll` skips idle selector polling while tracking
  selector/wakeup/`_process_events` overrides; and `gather` over exact
  coroutines schedules tasks, attaches done callbacks and collects results
  through native helpers with a native completion state, sharing one
  unchanged-context copy across child callbacks and using unbound container
  methods. The Python `_done_callback` remains the fallback for non-stock
  loops, custom awaitables, eager/done futures and error/cancellation paths.
- Release AOT binary on `taskset -c 2` (best of three in-process repetitions;
  before figures are the server baselines from the P33 specification):
  `await asyncio.sleep(0)` round trip before 5.6 us / after **1.82 us**
  (CPython 3.14.9 1.1 us); `asyncio.gather` of 10,000 tasks awaiting
  `sleep(0)` before 570 ms / after **117.5 ms** (CPython 32 ms).
- Heap allocation counter (`gc._hydro_allocation_count`, run under the release
  AOT binary): creating a Task for an existing coroutine uses 5 heap objects
  (`Task`, copied `Context`, cached dispatcher callback, cached `Handle`,
  scheduled WeakSet reference) and awaiting it to completion adds 0; with the
  coroutine object itself a `create_task` + completion round trip is **6 heap
  objects**, at the acceptance target.
- `benchmarks/hydro/asyncio_switch.py` covers the remaining baseline scenarios
  (create_task+await, Queue put/get, Event set/wait, `call_soon` chains, Lock
  contention); all run cleanly under the release AOT binary.

### Tests
- Added `tests/modules/asyncio_switch.py`, differentially covering callback /
  sleep(0) ordering, cancellation (`cancel`, `uncancel` and gather child
  cancellation), ContextVar/Context isolation, gather exceptions and
  `return_exceptions`, TaskGroup success and ExceptionGroup failure, `wait_for`
  timeout/success/suppression, and Queue/Event/Lock FIFO/cancellation
  scenarios. It matches CPython 3.14.9 byte-for-byte under the release AOT
  binary with default GC, `HYDRO_GC_THRESHOLD=50` and `HYDRO_GC_STRESS=1`;
  `tests/modules/asyncio_fast.py` and `asyncio_lock_contention.py` also match
  CPython 3.14.9 unchanged. `future_add_task_waiter_internal` now refuses the
  direct-waiter path when a single done callback already exists, preserving
  callback-before-wakeup ordering for existing Future callbacks.

## Unreleased (P27 cheap raise/catch)

### Performance
- Exception raises now keep tracebacks as compact `(Arc<FrameData>, line)` or
  synthetic-site records: no traceback object, no per-entry frame object and no
  attribute-table writes on the common raise/catch path. `traceback` objects,
  frame objects, `tb_next` chains and `__traceback__` attributes materialise
  lazily only when observed, while preserving traceback text, line numbers,
  chaining, `ExceptionGroup`/`except*`, generator `throw()`, `warnings`,
  `__del__` and pickling.
- Built-in exception constructors keep a single-string or no-argument payload
  lazy: `args`, `str()`/`msg` and `arg_reprs` are rendered on observation,
  avoiding `String` and `repr()` allocations on `raise ValueError("x")`.
  `ExcData` was compacted (thin `Arc<String>` shared locations, inline
  one-argument storage, boxed rare argument/keyword/repr lists) so every
  raise allocates one smaller object.
- GC exception mirrors are skipped entirely in local-heap mode and written
  once per pending/handler transition only in shared mode; `pending()` derives
  from the single pending-value cell (no second flag write on raise/clear), and
  trace/exception hooks and class-tag lookup take inlined no-hook fast paths.
- `benchmarks/hydro/exc_raise.py` release AOT results on `taskset -c 2`
  (ns/op; before from the pre-change baseline, after from the final build):

  | Case | Before AOT | After AOT | Before JIT | After JIT |
  |---|---:|---:|---:|---:|
  | `raise_catch` (1M) | 3098 | **285** | 2948 | 340 |
  | `raise_class` | 2202 | 138 | 2253 | 153 |
  | `raise_reraise` | 4503 | 344 | 3648 | 420 |
  | `nested_finally` | 5982 | 310 | 5172 | 370 |
  | `except_tuple` | 4723 | 344 | 3253 | 396 |
  | `except_as_unused` | 4601 | 273 | 3160 | 318 |
  | `except_as_used` | 6029 | 481 | 5711 | 553 |
  | `raise_deep1` | 8211 | 672 | 8308 | 717 |
  | `raise_deep3` | 9928 | 1107 | 15721 | 1152 |
  | `stop_iteration` | 1245 | 308 | 3662 | 323 |
  | `key_error` | 2112 | 309 | 4202 | 356 |
  | `no_exception` | 9 | 4 | 22 | 5 |

  CPython 3.14.9 reference for `raise_catch`: 245 ns/op. The acceptance
  program (`raise_catch`, release AOT build) is 285 ns/op, under the 300 ns/op
  bound (five-repeat median 288 ns/op).
- After merging `origin/main` (P32, 2026-12-18; release AOT/JIT on `taskset
  -c 2`, five-run medians, ns/op): `raise_catch` AOT **251** (247-252), JIT
  294 (293-298); `raise_class` 101/127; `raise_reraise` 300/365;
  `nested_finally` 272/340; `except_tuple` 306/354; `except_as_unused`
  241/283; `except_as_used` 436/519; `raise_deep1` 617/668; `raise_deep3`
  1010/1059; `stop_iteration` 269/291; `key_error` 250/304; `no_exception`
  4/5. CPython 3.14.9 on the same host: `raise_catch` 90 ns/op.
  `tests/modules/exc_fast.py` re-verified against CPython 3.14.9 under JIT,
  AOT, `HYDRO_GC_THRESHOLD=50` and `HYDRO_GC_STRESS=1`.
- Added `tests/modules/exc_fast.py` covering basic raise/class raise, bare and
  explicit re-raise, nested `finally`, tuple matching, unused/used `except as`,
  1- and 3-frame propagation, `StopIteration` from `next()`, `KeyError` from
  `d[k]`, no-exception `try/except`, `sys.exc_info()`/`sys.exception()` and
  lazy `__traceback__` identity/chains, `traceback.format_exc()`/
  `format_exception`/`format_tb`/`extract_tb`, explicit/implicit/`from None`
  chaining, `ExceptionGroup`/`BaseExceptionGroup` derive/split/subgroup and
  `except*`, `with` suppression, generator `throw()`, `warnings`, exception in
  `__del__`, pickling and `add_note()`. It matches CPython 3.14.9 byte-for-byte
  under JIT, AOT, `HYDRO_GC_THRESHOLD=50` and `HYDRO_GC_STRESS=1`.

## Unreleased (P30 fast complex)

### Performance
- `complex` values now use a compact native `KIND_COMPLEX` GC payload
  holding `(real: f64, imag: f64)`; class checks, `real`/`imag`,
  `conjugate`, repr/str and `__format__` read it directly instead of going
  through an instance attribute table. Binary operators and comparisons on
  complex values (and complex with int/float) take direct native fast paths
  that allocate one result; plain float arithmetic and comparisons are also
  handled without generic protocol dispatch. Complex subclasses keep the
  scalar payload mechanism, and equality/hash interop, division and power
  errors, construction, pickling/copy and `cmath` behavior are unchanged.
- Release AOT binary, `taskset -c 2`: Mandelbrot 90x60 before 98.6 ms
  median locally (Pybench baseline 160 ms; CPython 3.14.9 8.3 ms), after
  24.4 ms median (five runs: 23.6, 24.2, 24.4, 24.9, 28.3 ms). The
  `z*z+c` chain (reset every 1,024 iterations) went from 842.9 ns to
  90.8 ns per iteration; a steady `zz = zz * zz + c` loop runs 52.2 ns per
  iteration (51.6-53.2 ns over five runs). Individual operations after:
  `z*z` 7.8 ns, `z+c` 7.0 ns, `abs` 4.2 ns, `z.real` 5.7 ns,
  `conjugate` 25.1 ns, `complex(a, b)` 11.4 ns, `1j*x` 9.4 ns,
  `cmath.sqrt` 13.2 ns, `z**2` 8.2 ns, `==` 4.3 ns, `hash` 13.8 ns.
- `tests/modules/complex_fast.py` differentially covers construction and
  parsing, repr/str/format, attributes, arithmetic and ordering errors,
  power/division-by-zero semantics, equality/hash interop, subclasses,
  `numbers.Complex` registration, pickling/copy/deepcopy and `cmath`
  against CPython 3.14.9; it passes JIT/AOT under default GC,
  `HYDRO_GC_THRESHOLD=50` and `HYDRO_GC_STRESS=1`.

## Unreleased (P26 asyncio core overhead)
### Performance
- Native asyncio core fast paths cut event-loop overhead across the
  Pybench asyncio scenarios. Before (Pybench, JIT) / after (release AOT
  binary, pinned core, `taskset -c 3`, median of two runs):
  `gather` 10k tasks 1000 ms / 341 ms; `Lock` 100x200 3500 ms / 112 ms;
  `sleep(0)` 100k 2350 ms / 414 ms; `Event` ping-pong 10k 507 ms / 237 ms;
  timers 2000 423 ms / 126 ms.
- Task steps and Future wakeups reuse per-Task cached `Handle` objects on
  stock non-debug loops; exact `Future`s awaited by a Task store the waiter
  directly instead of allocating callback lists, and the native `Lock`
  uncontended acquire/release path reuses completed futures without rescanning
  waiters. `Context.run` avoids per-callback string/Vec allocations and
  persistent-root mutex traffic, and native class methods with positional
  signatures bind through the stack fast path. `tests/modules/asyncio_fast.py`
  covers the five scenarios plus fairness, cancellation and event FIFO order;
  it matches CPython 3.14.9 output under default GC, `HYDRO_GC_THRESHOLD=50`
  and `HYDRO_GC_STRESS=1`.

## Unreleased (P24 lru_cache and async generators)

### Performance
- `functools.lru_cache` now keeps its cache in a native `KIND_LRU_CACHE`
  payload: a Hydro dict maps keys to intrusive doubly-linked LRU nodes,
  with hit/miss counters and the wrapped callable traced by the collector.
  Calls dispatch directly from `builtins::call`/`call_kw` without the
  generic instance-call binder; single positional `int`/`str` keys reuse the
  argument itself exactly like CPython `_make_key`, bounded caches touch and
  evict in O(1), and key hashes are computed once per invocation. Release
  benchmarks (`lru_cache` recursion/clear script: before 1150.8 ns/call JIT,
  1149.2 AOT; after 239.3 / 226.3 ns/call; micro hit 82.5 ns, bounded hit
  103.2 ns, miss 1005.9 ns; CPython 3.14.9: 47.9 ns/call).
- `async for` over an async generator fuses the generated
  `await aiter.__anext__()` shape through the existing `hydro_method` ABI:
  the runtime drives a transient awaitable state through one fiber resume
  with no per-item awaitable allocation or `__del__` finalizer. Explicit
  `__anext__()`/`asend()` awaitables keep the compact hidden-state form
  and all reuse/running/close semantics. Release benchmark (100,000 yields
  with `asyncio.run`): before 2187.3 ns/item JIT / 2182.1 AOT; after 114.7 /
  100.1 ns/item (CPython 3.14.9: 89.0 ns/item).
- `tests/modules/lru_cache_fast.py` and `tests/modules/agen_fast.py`
  differentially cover cache_info/clear/parameters, typed/untyped keys,
  bounds/eviction, kwargs, exceptions, reentrancy, maxsize 0, pickle
  roundtrip, asend/athrow/aclose, StopAsyncIteration, break/finally cleanup,
  nested loops, interleaved awaits and awaitable type names against CPython
  3.14.9; both pass JIT/AOT and the GC threshold/stress checks.

## Unreleased (P23 fast collections.deque)

### Performance
- `collections.deque` stores its items, head index, `maxlen` and mutation
  version in one native `KIND_DEQUE` GC payload behind a cached class check.
  Exact-deque method calls, `len`, iteration steps and `maxlen` reads avoid
  the attribute-table `String` allocations and class-hierarchy walks on the
  fast path; subclasses and overridden methods fall back to the generic
  dispatch. The collector traces live items and insertion barriers publish
  every appended item.
- Release benchmark (`append+popleft` / `bounded append` /
  `appendleft+pop`, 200,000 iterations, AOT binary on this machine): before
  676.6 / 658.8 / 649.2 ns/op, after 68.0 / 72.1 / 76.0 ns/op (CPython 3.14.9:
  31.7 / 31.1 / 19.5 ns/op).
- `tests/modules/deque_fast.py` differentially covers repr, comparisons,
  `copy`/`pickle`/`__reduce__`, read-only `maxlen`, subclass hooks, bounded
  eviction, mutation-during-iteration, index/slice errors, rotate/reverse,
  arithmetic, membership, indexing and iteration against CPython 3.14.9.

## Unreleased (P22 O(1) dict/set removal)

### Performance
- Dict entry deletion and set element removal are amortized O(1): removed
  positions become tombstones, the hash table erases slots by backward-shift
  deletion, and the backing vectors compact once tombstones outnumber live
  entries. Live insertion order, `pop`/`popitem`, dict-view iteration and
  `epoch` key-change detection are unchanged. Non-compacting raw accessors keep
  method dispatch, lookups and `len()` from forcing compaction between
  removals; dense reads still compact under the graph lock, and the GC trace
  skips tombstones. `tests/modules/dict_set_removal.py` differentially checks
  order, pop/popitem/clear/copy/update, iteration-mutation errors and
  `WeakSet.discard` against CPython 3.14.9; `container.rs` covers tombstone
  order, compaction, `None` sentinels and iteration errors.

## Unreleased (P21 buffered file I/O)

### Compatibility
- Seekable `io.open` file streams now buffer writes and read ahead, honoring
  explicit, line-buffered, and unbuffered modes and caching seekability instead
  of calling `fstat`/`lseek` per operation. `newline` translation and encoding
  error handlers (including `namereplace`) follow CPython; `tell()` and append
  writes keep the exact cursor; buffered data flushes on `flush()`, `close()`,
  `seek()`, `tell()`, `truncate()`, `read*()`, `fileno()`, `detach()`,
  context-manager exit, and object drop. Behavior matches CPython 3.14.9 for
  `a`, `x`, `r+`, `w+`, and `open(fd)` descriptor ownership.

## Unreleased (P20 native `_multiprocessing.SemLock`)

### Added
- `_multiprocessing.SemLock` is implemented natively with POSIX named
  semaphores: recursive mutex ownership/depth, semaphore count/value and
  over-release errors, blocking and timed acquires, `_rebuild`, `_after_fork`
  and `sem_unlink`. Blocking acquires park without blocking other Hydro
  threads.
- `multiprocessing.Lock`, `Semaphore`, `BoundedSemaphore`, `JoinableQueue`
  and `SimpleQueue` gain native fallbacks backed by `SemLock` and shared
  queue counters, and `multiprocessing.Queue` exposes `qsize`/`empty`/`full`/
  `close`/`join_thread` plus joinable `task_done`/`join`.
- `tests/modules/multiprocessing_sync.py` differentially verifies semaphore
  semantics, queues, process sync primitives and
  `concurrent.futures.ProcessPoolExecutor` against CPython 3.14.9 (JIT and
  AOT); `crates/hydro-runtime/tests/multiprocessing_semlock.rs` covers the
  native SemLock edge cases.

## Unreleased (P18 attribute/method fast paths)

### Performance
- Plain class-instance attribute reads and writes use `(class, epoch, name)`
  inline caches keyed by the raw ABI name pointer (names are content-validated)
  and skip the generic receiver-kind probes; borrowed UTF-8 name decoding
  removes the per-read `String` allocation, small attribute tables skip the
  index lock on stores, and instance attribute reads are memoised against the
  attribute-table epoch while `__dict__` remains authoritative. Descriptors,
  properties, `__slots__`, attribute hooks, `threading.local`, builtin
  subclasses and special attributes keep their existing paths and semantics.
- Plain class-instance method calls dispatch through `hydro_method*` without
  materialising a bound-method snapshot; the runtime guard for
  `hydro_getattr`-then-call shapes also recognises plain generated methods.
  Zero-argument `super()` defining-class lookups are memoised on the function
  object, invalidated by the class epoch and traced by the collector.
- Added `benchmarks/hydro/attr_construct.py` and
  `benchmarks/hydro/attr_method.py` to the micro-benchmark harness.

## Unreleased (pybench follow-up)

### Added — P17 native `_asyncio` accelerator
- `_asyncio` is now a native runtime module registered beside `asyncio`:
  `Future`/`FutureIter`, `Task`, the running/current event-loop accessors,
  task registration/enter/leave/swap hooks, `current_task`/`all_tasks` and the
  awaited-by helpers. `asyncio.futures`, `asyncio.tasks` and
  `asyncio.events` import it exactly as CPython's accelerator; only CPython's
  `_asyncio` surface is exposed.
- Native `Task` follows CPython 3.14.9 for `__step`/`__wakeup`, `call_soon`
  scheduling with the task context, cancellation and `msg` propagation,
  `cancelling`/`uncancel`, result/exception storage, `get_stack`/
  `print_stack`, naming, pending-destroy diagnostics, and `TaskGroup`/
  `timeouts` interplay. Native `Future` covers callbacks, cancellation,
  `_asyncio_future_blocking`, awaited-by bookkeeping and the explicit loop
  keyword.
- Added the CPython 3.14.9 differential fixture
  `tests/modules/asyncio_native.py` (callback ordering, cancellation
  propagation, `gather(return_exceptions=...)`, `wait_for`, `TaskGroup`,
  `Lock`/`Event`/`Queue`/`Semaphore`).

### Performance
- Scheduler fixes (P17): the fiber root-range registry is O(1) per
  registration/removal (address-keyed map) and the stack GC trigger grows
  geometrically with the live fiber baseline instead of collecting every
  64 MiB batch of live stacks.
- Deque mutations operate in place over the backing list/head with lazy front
  compaction; `remove`/`pop`/`contains`/`index`/`count` no longer snapshot the
  whole deque. `heapq` comparisons fast-path exact `TimerHandle` instances by
  comparing `_when` directly, with unchanged fallback semantics.
- The wrapper binder fills omitted trailing positional defaults directly from
  signature slots instead of taking the generic keyword binder (the hot path
  for `asyncio.gather`'s done callback). Local `tea infuse` measurements:
  gather of 10k tasks 12.7 s -> ~2.1 s, Lock with 100 waiters 12.2 s ->
  ~0.13 s, 2000 parallel `sleep(5ms)` 3.8 s -> ~0.43 s. The bounded-time Rust
  regression test runs 10k gathered tasks under 5 seconds.
- Text files in update mode (`w+`/`r+`) read line by line in chunks instead of
  decoding the whole rest of the file on every `readline` (iterating 80k lines
  was quadratic).
- `deque.popleft` is O(1): dead front slots are tracked by a head offset and
  folded away lazily; `append`/`popleft` queues are linear.
- `bytearray += x` extends in place instead of copying the buffer three times.
- String-accumulator loops (`s += "x"`) use the builder even when the final
  value is never read.
- Class instantiation and attribute stores no longer format registry keys,
  scan the exception-class cache linearly or copy MROs per call.

## [Unreleased]

### Performance — P14 (micro-benchmark regressions since October)

- The bisect pointed at the T017e merge; the root cause was `ObjData` growing to
  2552 bytes (the inline mt19937 state of `random.Random`), so every allocation
  moved ~2.5 KB several times (about 30 % of the runtime in `memmove`). The
  variant is boxed; `ObjData` is now about 470 bytes.
- Dict index: open-addressing table with stored hashes instead of
  `HashMap<u64, Vec<u32>>` (SipHash plus one `Vec` per key).
- `str_from_bytes` copies valid UTF-8 directly; the GC registry keeps headroom
  after a sweep instead of shrinking and rehashing every cycle; `json.dumps`
  streams dict keys and writes integers without temporaries.
- Server measurements (AOT, ratio to CPython 3.14.10, October in brackets):
  json_dumps 0.18 (0.17), json_loads 0.19 (0.16), dict_insert 0.20 (0.18),
  string_concat 0.24 (0.21), list_comp 0.24 (0.22), sum_genexp 0.68 (0.62).

### Performance — pybench gap (set ops, closures, attributes, StringIO)

Found by running the user-supplied pybench (53 workloads) against CPython; the
worst offenders were 10–1000× slower.

- Sets: `SetData` is an open-addressing index with stored hashes; sets built by
  `set(...)`/`pop`/`discard`/`*_update` keep it (they used to invalidate it, so
  every set operation was O(n·m)); intersections/differences/equality probe
  the larger operand through a temporary index. `a & b` on 20k elements:
  343 ms → 0.2 ms.
- `a - b` on non-set operands no longer calls `is_iterable(a)` first (it
  raised and cleared a `TypeError` per float subtraction).
- Closure calls with captures take the exact-positional fast path in
  `call_kw` (no signature binder, no `__kwdefaults__` lock); closure cell
  reads and unbound-sentinel checks are lock-free; global lookups build their
  key on the stack and use a non-SipHash hasher. Recursive closure `fib(32)`:
  4.8 s → 1.4 s.
- Class attribute lookups are memoised (epoch-invalidated); instance attribute
  tables answer reserved-name payload probes with one atomic load when they
  never held one. Method-call micro benchmark 374 ms → 232 ms.
- `io.StringIO.write` appends to a pending tail (20k writes 562 → 21 ms);
  `deque` length checks no longer copy the deque; finished generators no
  longer wipe their 1 MiB stack (fiber stacks are anonymous mappings, which
  start zeroed); the local-heap sweep keeps allocation headroom.

### Fixed — heap corruption under asyncio (found by pybench)

- A fiber that resumed another fiber from a native frame (`tuple(genexpr)`
  inside a coroutine, `gather(*genexpr)`) stayed `running`, so the collector
  skipped its stack; the iterator and partial result held by that native frame
  were freed and reused (`double free or corruption`, `'str' object is not an
  iterator`, `descriptor 'append' ... doesn't apply to a 'str' object`). Such
  chain members are now scanned conservatively.
- Native class builders (`random.SystemRandom`/`Random` proxy, `Counter`, ...)
  collected freshly created functions in a Rust `Vec` before the class existed;
  a collection in that window freed them (`import secrets` failed under
  `HYDRO_GC_STRESS=1`). The last 128 native functions/classes created on a
  thread now stay rooted; the random proxy roots each function as it is built.
- pybench async group now runs to completion (gather 10k, Lock, Timer,
  `sleep(0)`, Queue, Event, async generator, `run_in_executor`); the process
  pool tests still stop at `SemLock() takes no arguments`.

### Official tests — round 16 (C34/C34b)

- Runtime and stdlib compatibility fixes: lazy keyword-accepting `enumerate`
  iterator, runtime `from <module> import *` for `ImportError`-guarded
  optional imports, `defaultdict` `|`/`|=`/`__reduce_ex__`, correctly rounded
  BigInt true division, `bool` subclass rejection, scalar/bytes classmethod
  keyword binding on subclasses, closure-cell empty sentinel and
  `UnboundLocalError`/cell comparison semantics, `range` and container
  `__reduce__`, `Process.exitcode` as a property, standard-stream `close()`,
  `ast.get_docstring`/bytes source decoding, `threading._shutdown`,
  `math.ldexp` subnormal rounding, `locale` alias and
  blocked-`_locale` fallback, `time` local-timezone offsets, `datetime`
  local `fromtimestamp`/`astimezone`, `socket` empty-host handling, cached
  `sys.argv`, warning `stacklevel`, and `contextlib` synthetic traceback
  frames.
- Frontend/codegen fixes: class-method `co_firstlineno` markers, script
  `__main__.__spec__ == None`, dynamic-`bool` truth tests, try/except line
  tracking, optional wildcard-import runtime lowering, and test-support source
  path discovery for official `Tools/` and `test/translationdata/` helpers.
- Repaired the C34 unit-test regressions against CPython 3.14.9 semantics
  (class-method marker, optional star-import lowering, local-time
  `fromtimestamp`, non-subclassable `bool`, empty-cell construction,
  `Process.exitcode` property, standard-stream `close()`) and refreshed the
  stdlib spec snapshot.

### Complete `asyncio` over the vendored CPython 3.14.9 package

- `asyncio` now resolves to the complete vendored CPython 3.14.9 pure-Python
  package (`stdlib/py/asyncio`) instead of the partial native spec: all 95
  names in `asyncio.__all__` and the public surfaces of `locks`, `queues`,
  `streams`, `exceptions`, `events`, `futures`, `tasks`, `timeouts`,
  `taskgroups`, `runners`, `subprocess`, `protocols`, `transports`, `threads`,
  `staggered`, `graph`, `base_events`, `selector_events` and `unix_events` are
  present and follow CPython semantics. `selectors` and `unittest` are served
  from their vendored CPython sources as well (`BaseSelector`, `SelectorKey`,
  `IsolatedAsyncioTestCase`).
- `_asyncio` forwards accelerator names (`Future`, `Task`, `current_task`,
  `all_tasks`, registry helpers, running-loop accessors, predicates) to the
  pure-Python objects once they exist, instead of binding fixed native
  functions with narrower signatures.
- Added the runtime pieces the pure package needs: `await`-yield propagation
  through nested coroutines so `Task.__step` can drive Hydro coroutine fibers;
  `sys.get_asyncgen_hooks`/`set_asyncgen_hooks` with keyword binding;
  `threading.local` subclass attribute precedence (per-thread values before
  class attributes); frame `clear()` as a bound method; PEP 562 module
  `__getattr__` resolution for source-backed modules; `selectors`/`unittest`
  source-backed package loading; `socket.getnameinfo`; CPython-style default
  object repr for classes with `__module__`; `_thread.interrupt_main`; and
  deterministic release of temporary `memoryview` exports before a
  `bytearray` resize check.
- Added the differential fixture `tests/modules/asyncio_api.py` (queues with
  maxsize and shutdown, locks/semaphores/conditions/barriers and waiter
  fairness, cancellation while waiting, events ping-pong, timeouts, shield,
  gather/wait/as_completed, loopback TCP and Unix streams, datagram endpoints,
  subprocess pipes, `to_thread`, `call_soon_threadsafe`/
  `run_coroutine_threadsafe`) and `examples/asyncio_bench.py`.
- Official `Lib/test/test_asyncio` status and remaining failures are tracked
  in `docs/FULL_COMPAT.md`; the gap inventory is in `docs/STDLIB.md` and
  `docs/COMPATIBILITY.md`.
### Hydro Semantics — HS5c (import-preserving pruning)

- Fixed HS5b pruning dropping definitions that `from <module> import <name>`
  bindings in another reachable or lazily source-loaded module still need.
  Root cause: reachability walked only compiled-IR uses, so imports that emit
  no IR edge (module-level static imports, optional `try`/`except ImportError`
  imports, unused or function-local imports, and imports in lazily loaded
  stdlib modules such as `email._policybase`) never referenced their target
  definition. The pruning pass now scans every loaded unit's AST plus the
  lazily source-importable module closure (nested/deferred project and stdlib
  imports) for all import forms — aliases, relative imports, imports inside
  functions/classes/`try`, and star imports with `__all__` — marks the target
  module's initializer needed, and roots the imported functions/classes (plus
  `__all__` star definitions).
- Added fixtures `tests/prune_import_project/` (a second project module
  imports a private helper through an aliased `try`/`except ImportError`
  binding the entry never calls directly) and
  `tests/prune_lazy_stdlib_project/` (lazy `email.policy` import keeps
  `email.utils._has_surrogates`); AOT pruned/unpruned parity tests verify
  identical output and that unrelated definitions still prune.
- Added `scripts/prune_safety_net.py`: builds `tests/prune_project/` and
  `tests/prune_stdlib_project/` with `tea build` in scratch copies, injects a
  failing `urllib.request.urlopen` error path, runs both pruned and
  `prune = false` binaries with network access blocked via dead proxies, and
  checks identical stdout/exit code and a smaller pruned binary.
- Re-measured `preflight_hs` with `tea build --no-cache` on this host:
  unpruned **54,057,248 B** vs pruned **41,913,600 B** (**-22.5 %**, 12,143,648
  B saved; 687 functions kept, 726 removed; `size.json` object 17,201,696 B,
  code bytes 12,845,177). The gain stays above 20 % while retaining
  `email.utils._has_surrogates`; `prune = false` output is unchanged.

### Interactive terminal reads — `getpass` on a PTY

- Fixed `io.FileIO`, `io.BufferedReader` and `io.TextIOWrapper` reads over
  non-seekable descriptors (TTYs, pipes, sockets): `readline()` stops at the
  newline, `read1()` returns after one raw read, and raw `read(n)` returns
  short data instead of waiting for `n` bytes or EOF. Non-regular
  read/write descriptors no longer probe or update seek positions, so
  `tell()`/`seek()` report `ESPIPE` instead of `readline()` failing with
  `Illegal seek`.
- `getpass.getpass()` and `getpass.getpass(prompt, stream)` now work on a
  TTY (echo disabled while reading and restored afterwards, newline written
  on return), including the stdin-pipe fallback with a `GetPassWarning`.
- User-defined `Warning` subclasses are instantiated as themselves when
  recorded by `warnings.catch_warnings`, so fallback `GetPassWarning`s keep
  their type.
- Added pty/pipe integration tests with hard timeouts for `getpass`,
  `FileIO.readline`, `TextIOWrapper.readline`, short raw reads and
  `BufferedReader.read1`.
### Performance — P13 micro-benchmark regressions

- Fixed the `bfaee34` method-call regression: the frontend now always emits
  `HExprKind::MethodCall` and `sema::emit` chooses the direct static
  `ExprKind::MethodCall` node after inference proves a concrete receiver
  (`list`, `str`, ...) instead of lowering it as `GetAttr` + indirect call.
  Simple annotated assignments (`out: list[int] = []`) keep their concrete
  annotation type until a conflicting store widens it. `out.append(...)` is
  again a direct `hydro_list_append` call without bound-method allocation.
- Removed per-call trace/profile frame materialization when no hook is
  installed (`trace::hooks_active` gates `call_event`/fiber resume), moved
  scoped GC roots from the mutex-protected thread record to thread-local
  storage published at safepoints, and cached native stack bounds.
- Removed the per-resume activation-vector splice: fibers keep their own
  frame vectors and expose the unified CPython-style frame chain lazily
  through `frame_owner`, so `f_back`/`sys._getframe`/tracebacks still cross
  fiber boundaries without copying activation records on every yield.
- Cut per-call runtime overhead: handler stacks and pending exceptions have
  thread-local fast mirrors (`handlers_state_empty`, `pending`), the resume
  aux-stack restore clears directly instead of saving four words, activation
  source files use a non-atomic refcount on the thread-owned frame chain,
  frame leaves skip hook dispatch when inactive and pop in place, and
  `iter_next` performs one iterator lookup with a direct `step ±1` range
  fast path. `sum` walks `range` directly, `operator`/`reduce` use native
  binary dispatch, lazy `map`/`filter` avoid per-step list allocations, and
  `sum(genexp)` over a literal-step `range` lowers its first clause to the
  iterative `ForRange` kernel while preserving eager outer-`range`
  construction/validation and falling back for dynamic/shadowed cases.
- Added regression coverage: frontend emission tests for `out=[]; out.append(1)`
  and annotated `out: list[int] = []` (`empty_list_append_keeps_the_static_method_call_node`),
  a JIT execution test proving class `__getattr__` runs before argument
  evaluation in `dynamic_getattr_reads_attribute_before_arguments`, and a
  runtime allocation-counter test (`native_list_append_does_not_register_objects_per_call`)
  asserting 100000 native appends register O(1) heap objects.
- Extended the dynamic method-call lowering with a runtime plain-builtin
  receiver guard (`hydro_plain_method_receiver`): when `obj.name(args...)`
  targets a plain native builtin and `name` is one of its methods, the call
  skips bound-method allocation and goes straight to `hydro_method`; user
  objects, classes, modules and missing attributes keep CPython's
  attribute-read-before-arguments order. Added borrowed read-only `str`/`bytes`
  search/prefix fast paths, borrowed plain-bytes containment, short-needle
  scan fast paths and zero-copy bytes arguments to avoid per-call copies in
  `str`/`bytes` loops, which keeps the official `test_bytes.py` run well inside
  the triage timeout. The existing `__getattr__` evaluation-order regression
  test continues to cover the slow attribute-read branch.
- Extended `benchmarks/hydro/thresholds.json` and
  `scripts/check_benchmarks.py` with optional `max_cpython_ratio` gates
  (Hydro median divided by the same-run CPython median); regenerated
  thresholds carry the relative bound for every workload and the script
  self-tests cover pass/fail/update/missing-CPython behaviour. Full profile
  and before/after numbers are in `docs/PERFORMANCE.md`.

### Performance — P12 tight loops and parallel Levenshtein

- Added guarded codegen fast paths for exact `list[int]` get/set, ASCII
  `str[int]` (using the exported Latin-1 character cache), single-character
  string equality, 2–3 candidate integer `min`/`max`, `len`, tagged-int
  arithmetic/comparisons, bool truth tests, and lazy line tracking via the
  `HYDRO_TRACE_LINE_ACTIVE` data symbol. Every fast path falls back to the
  unchanged runtime for negative/out-of-range indexes, bool/BigInt values,
  non-ASCII text, mixed/keyed `min`/`max`, and list/str subclasses with
  overridden item methods.
- Extended the `HydroObj` header with a codegen fast-view cache (offset-asserted)
  refreshed on list mutation; strings are immutable after allocation.
- Added loop-invariant fast views, deferred precise-shadow-frame root updates,
  and a fused positive-step range kernel whose guard failures bail out to a
  generic tail loop before side effects; 64-iteration safepoint boundaries spill
  untagged loop state to an explicit stack slot so hot iterations stay in
  registers and avoid per-backedge runtime calls. Literal tuple swaps
  (`a, b = b, a`) now bind directly without an intermediate tuple allocation.
- Fixed native container subclass dispatch: overridden `__getitem__`/
  `__setitem__` on `list`/`str` subclasses take precedence over inherited
  payload fast paths, and assigning through a BigInt list index raises
  `IndexError` like CPython.
- Rooted temporarily bound call arguments across the runtime keyword/varargs
  binder, full-argument trampoline calls and list-guard fast-view refresh. A
  varargs tuple built before kwargs/default binding could previously be
  reclaimed while only Rust vectors referenced it; with the fast paths and a
  low GC threshold this surfaced as a corrupted `*args` tuple. Values now stay
  scoped-rooted until the callee copies them into its precise frame.
- `levenshtein` 3000×3000 AOT improved from 0.62 s measured baseline (69 ns/cell;
  task baseline 1.14 s / 127 ns) to **0.0422 s** (4.7 ns/cell), 14.7× faster;
  25000×25000 AOT runs in **2.336 s**. Generated-function Callgrind instructions
  dropped from 468 to 90 per cell (full profile and breakdown in
  `docs/PERFORMANCE.md`).
- Added `benchmarks/hydro/levenshtein.py`, `levenshtein_large.py`,
  `levenshtein_parallel.py` (independent pairs and tiled anti-diagonal wavefront
  with threads or multiprocessing), and `compare_levenshtein.py`; added the
  sequential case to `thresholds.json` and the `run_micro.py` workload list.
  Hydro AOT parallel runs used >3–4 cores and the wavefront reached 30× CPython
  sequential speedup on this host.
- Added differential/integration coverage in `tests/modules/fast_paths.py`,
  `tests/modules/levenshtein_parallel.py`, and updated `docs/STRICT_TYPING.md`
  with what written `str`/`list[...]`/`int` annotations unlock while retaining
  runtime guards for CPython semantics.

### Hydro Semantics — HS1 (opt-in project mode)

- Added `SemanticsMode` (`PythonCompatible` default, `HydroNative`) and
  `CompileOptions::semantics`; the default pipeline output is unchanged.
- Added a strict `hydro.toml` loader (`[project]`, `[types]`, `[app]`) with
  project-root discovery and unknown-key/value diagnostics. A configuration
  file without `semantics = "hydro"` (and a bare `composables/` directory)
  activates nothing; there is no environment variable.
- Added the `HYD0402`–`HYD0406` layer checker: `def`/`class` placement, model
  kind and duplicate checks, composable addresses, dependency direction and
  cycles, all with exact spans and `help:` lines.
- Added deterministic `.hydro/graphs/dependencies.json` and
  `dependencies.mmd`, written for valid and violating projects.
- Added the `init_project`/`scaffold_files` library API for
  `tea init --use-hydro-semantics`: example layout, refusal to overwrite, and
  self-checking output.
- Added the mode to the AOT cache key and a `.hydro.aot` marker in
  Hydro-native objects; `HYD0407` rejects a mismatched artifact. Default
  objects are byte-for-byte unchanged.
- Hydro-native compilation adds the project root to the module search path so
  the example can import `composables.greeting` before HS2's registry.

### Hydro Semantics — HS2 (`run`, registry, application entry point)

- Added the Hydro-native `run` construct (`run ns.path.fn(args...)` as an
  expression and `run name(): body` as a file-local definition plus call) with
  a contextual token rewrite that keeps the original byte spans. Default-mode
  programs keep `run` as an ordinary identifier; no IR or ABI contract changed.
- Added the recursive composable registry with static signatures, path/function
  addresses, file shorthand, private names, global `decorators/`, ambiguity
  detection and static arity/keyword/annotation checks.
- Added `compile_project(root)` and `[app] entry` (default `executors.main`), so
  the frontend can compile a whole application through its `run` graph.
- Added errors for importing a file-local `run name():` function from another
  file, explicitly importing composables and executing a composable directly.
- Updated the init scaffold to `print(run greeting("Hydro"))`.

### Hydro Semantics — HS3 (runtime graph, provenance, graph tooling)

- Added the opt-in `CompileOptions::graph` (default off, compiled out when
  disabled): generated `run` wrappers call a `hydro-runtime` sink that appends
  flat start/end records to `.hydro/graphs/execution.ndjson`, including call-site
  id, caller/callee file and span, depth and failure status. The same ordinary
  IR runs under the interpreter, JIT and AOT; codegen and the IR/ABI are
  unchanged.
- Added static provenance: every `run` origin is resolved through the registry
  and written to `.hydro/graphs/provenance.json` with stable call-site ids
  shared by the runtime graph. `provenance::annotate` renders an on-demand
  `# SOURCE: <file>` view without rewriting source files.
- Added graph tooling: `graphs::read_execution`, deterministic Mermaid export
  (`execution.mmd`), and linking onto the static dependency graph with the same
  node ids (`linked.json`, `linked.mmd`).
- The layer checker now parses Hydro-native `run` syntax and ignores
  `run name():` pseudo-definitions, so files that call `run` participate in the
  static graph.
- Documented the Tea API/CLI contract for `--use-hydro-semantics`, the graph
  flag, graph/annotate commands and `tea init --use-hydro-semantics`.

### Hydro Semantics — HS4 (deterministic conventions)

- Added `suggest_conventions(project) -> Proposal`: exact per-kind/per-category
  name counts and outliers, with a strict-majority threshold and no confidence
  numbers. `Proposal::to_toml()` renders the canonical table;
  `write_conventions` is the explicit confirmation seam and preserves existing
  `severity.*` lines.
- Added the strict `[conventions]` table to `hydro.toml`: `<kind>.<category>`
  naming keys and `severity.<rule>` values `error|warn|note|off`. Only this
  table is enforced, so builds stay reproducible; no convention is learned at
  compile time.
- Added `check_conventions`/`check_conventions_with_config`, the
  `HYD0501`–`HYD0505` rules (naming per kind, unused composables (dead code),
  duplicate/near-duplicate composable signatures, layer-skipping `run` calls
  and inconsistent return annotations within a namespace) and `HYD0506` for an
  invalid `[conventions]` entry. Heuristic style rules are deliberately
  excluded.
- Extended the S2 suggestion type with a verbatim `replacement` and owning
  `file`; naming and return-annotation fixes are machine-applicable, and
  `apply_convention_suggestions` implements the `--fix` round trip. Warnings
  never fail a build unless `--deny`.
- Documented the Tea contract (`lint --init-conventions [--write]`, `--fix`,
  `--deny`) and the `_` (not `-`) rule for directory and file names.

### Hydro Semantics — HS5b (precise pruning and real size reduction)

- Scoped dynamic access per IR function: literal `getattr(module, "name")`,
  `__import__("module")`/`importlib.import_module("module")` local aliases
  followed by literal attributes, and `globals()["name"]` resolve exactly;
  computed module-alias access keeps only that module namespace; the whole
  project fallback is bounded to project units with unresolved non-module
  receivers (stdlib computed receivers never keep a module whole); unreachable
  functions' dynamic access has no effect.
- Precise module/initializer reachability: loaded module initializers stay
  only for hard imports and reachable enclosing functions of nested imports;
  unreachable stdlib modules (`logging`, `pickle`, `traceback`, `difflib`,
  `pprint`, `tokenize`, `weakref`, ...) are dropped; `__all__` roots only for
  star-import consumers; dunder methods stay only with reachable classes;
  decorated methods keep only themselves; class values held in module locals
  (bases/instantiations) mark their class reachable; string constants in
  `__all__` are not address references.
- Added deterministic `.hydro/graphs/size.json` size attribution per module and
  reason: frontend IR-estimate rows (`code_bytes`), rewritten by
  `hydro-codegen` with measured ELF symbol bytes (`kind: "elf-symbols"`,
  `measured: true`, `object_bytes`) and deterministic totals.
- Implemented cold-function code size: `AotOptions::cold_functions(...)` marks
  functions for Cranelift's `speed_and_size` tier via a separate ISA and
  `define_function_bytes`; included in `aot_cache_key_with_aot_options` when
  non-empty. Documented the Cranelift 0.120 per-ISA/no-inlining limit.
- Link-level contract and fixture: `AotOptions::function_sections(true)` +
  `-Wl,--gc-sections` + `strip` documented for Tea; added the committed
  stdlib-heavy fixture `tests/prune_stdlib_project/` and size report/parity
  tests. Real local builds: `preflight_hs` pruned raw binary 37,303,976 bytes
  (48,595,248 unpruned, -23.2 %) and 34,174,040 bytes with
  `-Wl,--gc-sections -s` (-29.7 % vs current unpruned, -30.8 % vs the
  49,357,072 B HS5 baseline); fixture objects `tests/prune_project/` 430,520 ->
  325,136 bytes (-24.5 %) and `tests/prune_stdlib_project/` 474,032 -> 376,128
  bytes (-20.6 %). `prune = false` and Python-compatible output remain
  unchanged.

### Hydro Semantics — HS5 (graph-based dead-code elimination)

- Added the Hydro-native reachability pass on the typed IR, run before codegen
  only for `semantics = "hydro"`: functions reachable from `[app] entry`, the
  loaded module initializers, `run` edges, decorators, class instantiation,
  callbacks and address/name/string references are kept; unreachable functions
  are removed from `Program::functions` and all `FunctionId`s are remapped
  without changing the IR or ABI contracts. `PythonCompatible` is untouched.
- Added the conservative rules: computed-name dynamic access keeps the module
  it can reach (`getattr`/`setattr`, `globals`/`locals`/`vars`, `eval`/`exec`,
  `importlib`, `__import__`), decorated definitions, dunders, `__init_subclass__`,
  `__all__` entries and entry points stay; unreachable classes keep only their
  dunder/reachable methods.
- Added `[build] prune` to `hydro.toml` (strict boolean, default `true`) and the
  `CompileOptions::prune(bool)` opt-out; `prune = false` leaves the pre-HS5
  output unchanged.
- Added deterministic `.hydro/graphs/pruned.json` with sorted `kept`/`removed`
  entries (`name`, `file`, `reason`: `unreachable`, `dynamic access keeps
  module`, `reachable`, `entry`, `module initializer`, `decorator`, `dunder`,
  `__all__`, `address reference`).
- Added codegen `AotOptions::function_sections` (with
  `compile_object_with_aot_options` and `aot_cache_key_with_aot_options`) for
  per-function sections so Tea can link AOT binaries with `strip` and
  `-Wl,--gc-sections`; kept `CodegenOptions` struct-literal-compatible with
  existing callers. Documented the size-oriented cold-function follow-up
  without implementing it.
- Tests: reachability/report determinism/opt-out/Python-compatible invariance
  (`crates/hydro-frontend/tests/hydro_semantics_prune.rs`), runtime-graph
  soundness oracle under JIT and AOT plus a multi-layer stdlib fixture size and
  output parity test (`crates/hydro-codegen/tests/hydro_semantics_prune.rs`,
  `tests/prune_project/`). The fixture's pruned AOT object is 347848 bytes
  versus 430520 bytes unpruned (26 versus 41 functions).

### License — FSL-1.1-ALv2 with compiled-output exception
- Hydro (and Tea) move from `MIT OR Apache-2.0` to the **Functional Source License 1.1,
  ALv2 future license**: free to use, modify and redistribute for any purpose except a
  Competing Use; every version becomes Apache-2.0 two years after release. Added
  `LICENSE`, `LICENSE-EXCEPTIONS.md` (compiled-output exception: programs built with
  the toolchain, including the embedded runtime, may be distributed under any terms),
  `TRADEMARKS.md`, `docs/LICENSING.md`, `THIRD_PARTY_LICENSES.md` (generated by
  `scripts/third_party_licenses.py`), DCO sign-off and a relicensing grant in
  `CONTRIBUTING.md`; release archives ship these files and the CPython PSF notice.
  `LICENSE-MIT` was removed (the vendored parser keeps its own MIT license). Versions
  published before this change stay available under the terms they were published
  under. Known follow-up: replace the LGPL `malachite-bigint` dependency of the parser.

### Release workflow — releases are opt-in
- `.github/workflows/release.yml` publishes a GitHub release (runtime
  staticlib tarball + sha256) only when asked: a push to `main` whose commit
  message has the line `Release: minor` (next minor, `v0.3.2` -> `v0.4.0`) or
  `Release: patch` / a subject starting `hotfix` or `[hotfix]` (next patch,
  `v0.3.2` -> `v0.3.3`). Every other push is a no-op, so work in progress does
  not create releases. Manual runs (`workflow_dispatch`, `bump` choice) and
  manually pushed `v*` tags also work; releases are serialized and a commit is
  never released twice. The first release is `v0.1.0`. A line `Release: beta`
  (or a manual run with `beta`) publishes a GitHub *prerelease*
  `v0.N.0-beta.K` for the next minor; `tea update --beta` follows these.

### Generator finalization — abandoned stacks under threads

- Abandoned generator expressions (`all()`/`any()`/`next()` short-circuit)
  no longer leak their 1 MiB fiber stacks or crash while a second thread is
  running. Fiber root ranges are scanned only while live: a suspended
  fiber's stale `caller_ctx` holds the resumer's callee-saved registers
  (typically the fiber's own handle) and used to pin every abandoned
  generator. Generator finalization is bound to the thread that last drove
  the fiber (a generator whose owner thread exited is abandoned instead of
  being resumed elsewhere), closing a generator releases its stack
  immediately, and the allocation policy collects after another 64 MiB of
  fiber-stack storage so stack usage stays bounded independently of the
  object-count threshold. The concurrent marker no longer reads a running
  fiber's actively mutated precise roots (the owner's published snapshot
  covers them).

### AOT compatibility — real-world preflight script

- `tea build` accepts the preflight script's `subprocess.run(universal_newlines=...)`
  and `socket.IPPROTO_IPV6`/`IPV6_V6ONLY`. Runtime additions close the AOT
  import/run gaps it exposed: Python `*args` now binds a tuple, `map`/`filter`
  root their iterators across callbacks, finite regex backreferences compile
  and match (including the `urllib.request` Basic-Auth pattern),
  `shutil.disk_usage` exists, `sys.stdout.reconfigure` is available, and
  `http.client` dispatches `_create_https_context`; HTTPS auto-open now uses
  the virtual `connect`, so requests are wrapped in TLS.

### Pathlib — glob/stat/mkdir/relative_to and ordering

- Native `Path` gains `glob`-compatible `rglob`, `stat`, `mkdir`,
  `relative_to` and lexicographic ordering; `zipapp` advances past the
  missing-filesystem-method failures.

### Pathlib — additional path methods

- Implement `Path.mkdir`, `Path.stat`, `Path.glob`/`rglob` and retain
  `Path.touch`, extending the native pathlib filesystem surface used by
  `zipapp` and stdlib tooling.

### Official harness — test_bisect pass

- The differential harness now runs Hydro unbuffered from the CPython `Lib`
  directory with a relative test path, matching the oracle. `test_bisect.py`
  passes **46/46** under a direct official run. The stable verified manifest
  stays at 33 while the harness invocation change is reconciled.

### Bisect — full 46-test pass

- `bisect`/`_bisect` now accept arbitrary sequences (ranges, list subclasses,
  custom containers), bind keyword arguments, reject negative `lo`/`hi` with
  `ValueError`, expose canonical `bisect`/`insort` aliases, and honour list
  subclass method/attribute overrides. `test_bisect.py` passes 46/46.

### Official suite — full 398-test triage

- Ran the complete official differential harness (2 workers, 1515.9 s):
  **33 `hydro_pass`, 290 `hydro_fail`, 56 `expected_fail`, 3 `cpython_fail`,
  9 `timeout`, 3 `memkill`, 4 `zero_tests`**. Zero-test exits remain excluded
  from passes. Regenerated `docs/CPYTHON_TESTS.md` from the triage report.

### Argparse — subparser required attribute

- Writing `subparsers.required = value` updates the parser state and the
  handle namespace. `test_argparse` drops to **133 failures**.

### Marshal — module code round-trip

- Runtime-compiled module code objects retain their source, and
  `marshal.dumps`/`loads` round-trip them by recompiling. `SourceFileLoader`
  can now write and reload compiled modules without the former
  “code objects cannot be marshalled” failure.

### Argparse — `__all__`

- Expose the argparse `__all__` list through the module constant dispatch.
  `test_argparse` drops to **134 failures**.

### Argparse — Python stream routing

- Usage/help/error/version output goes through `sys.stdout`/`sys.stderr`
  instead of process streams, so `redirect_stderr` and `StdIOBuffer` capture
  argparse diagnostics. `test_argparse` drops to **135 failures**.

### Argparse — constructor diagnostics

- Match CPython's `unknown action`, `not callable` type and duplicate
  positional `dest` diagnostics; allow `dest=` to name an otherwise anonymous
  positional. `test_argparse` drops to **151 failures**.

### Argparse — FileType repr and call

- `FileType` markers store mode/bufsize/encoding/errors, render CPython's
  `FileType(...)` repr, and are callable to open a path. `test_argparse`
  drops to **158 failures**.

### Argparse — suppressed usage parts

- Arguments with `help=argparse.SUPPRESS` no longer appear in usage,
  including members of mutually exclusive groups. `test_argparse` drops to
  **164 failures**.

### Argparse — help and option-prefix validation

- Reject malformed `help=` substitutions and option names outside
  `prefix_chars` with CPython's `ValueError`; `test_argparse` drops to
  **172 failures**.

### Argparse — reference source path

- `argparse.__file__` resolves to the pinned CPython `argparse.py` under
  `HYDRO_STDLIB`, satisfying source-introspection checks. `test_argparse`
  drops to **174 failures**.

### Argparse — parser nargs and metavar matrix

- Add `nargs=A...`, apply CPython's metavar tuple length rules for
  `None`/`?`/`*`/`+`/exact/remainder/parser, and validate invalid action
  keywords before positional action errors. `test_argparse` drops to
  **175 failures**.

### Argparse — positional mutex enforcement

- Positional arguments participate in their mutually exclusive group's
  duplicate check, so `--foo X`/`--spam S X` fail like CPython.
  `test_argparse` drops to **201 failures**.

### Argparse — single-part star metavars

- `nargs='*'` accepts a one-element metavar tuple and renders `[A ...]`.
  `test_argparse` drops to **220 failures**.

### Argparse — bound group methods

- Group handles expose a bound `add_argument` native method with keyword
  support; `test_argparse` drops to **221 failures**.

### Argparse — action keyword validation

- Zero-argument actions reject `nargs`, `const`, `type` and `choices`, and
  positional forms report CPython's `ValueError`; `extend` maps to the append
  value shape. `test_argparse` drops to **225 failures**.

### Bytes — splitlines

- `bytes.splitlines(keepends=False)` is implemented with CR/LF/CRLF handling,
  fixing prog-name and subprocess-output tests. `test_argparse` drops to
  **234 failures**.

### Argparse — Namespace inequality and containment

- `Namespace.__ne__`/`__contains__` dispatch through their native entries;
  `test_argparse` drops to **235 failures**.

### Argparse — tuple metavars

- `metavar=(...)` is accepted for fixed and variable multi-slot arguments,
  validated against `nargs`, and rendered as `A B` or `A [B ...]` in usage
  and help. `test_argparse` drops to **238 failures**.

### Argparse — REMAINDER, aliases and group methods

- `nargs=argparse.REMAINDER` consumes the remaining tokens, subparser
  `aliases=`/`deprecated=` are accepted, and group handles dispatch
  `add_argument` through the parser method table. `test_argparse` is down to
  **263 failures**.

### Argparse — callable classes and optional regex

- `type=` accepts classes and callable native/extension objects, not only
  function values.
- `assertRaisesRegex(..., None, ...)` treats a `None` pattern as no regex,
  matching CPython 3.14. `test_argparse` drops to **267 failures**.

### Argparse — Action, Namespace, super and exit status

- `argparse.Action` is a real native class with keyword construction and
  CPython's repr; bound `super()` parser methods dispatch by their full names.
- `Namespace` equality/repr dispatch, `SystemExit.code`, `FileType` keyword
  construction and `argparse._sys` are available.
- `test_argparse` failures drop from **409 to 271** (then lower with the
  multiple-subparser error correction).

### IO — BytesIO-backed TextIOWrapper

- `io.BufferedWriter(io.BytesIO(...))` and `io.TextIOWrapper` now accept a
  BytesIO sink, including subclass `super().__init__(..., newline=...)`
  calls. This removes the `StdIOBuffer` construction failure that blocked the
  argparse std-stream tests.

### Argparse — iterable choices, registration, exceptions

- `choices=` accepts any iterable container (enum classes, ranges, sets and
  custom iterables), not only list/tuple/dict.
- `ArgumentParser.register()` and registered `type=` names work, and
  `argparse.ArgumentError`/`ArgumentTypeError` are exported. `test_argparse`
  drops from 416 to 409 failures and proceeds through more clusters.

### Fixed — object constructor and BooleanOptionalAction names

- Bare `object()` is now a compiler builtin that creates an `object`
  instance, and `--no-*` option names are rejected for
  `BooleanOptionalAction` with CPython's `ValueError`. `test_argparse`
  reaches its enum-backed test cases.

### Fixed — native class `__module__`

- Native classes without an explicit class-statement namespace now report
  `__module__` from the first native method in their MRO, so
  `array.array.__module__` and `pickle.Pickler.__module__` resolve. `test_pickle`
  advances past doctest discovery into its actual test cases.

### Fixed — bare builtin classes and interpreter symbols

- Bare `object` and `complex` names now resolve to the cached builtin classes
  instead of raising `NameError`; `test_pickle` reaches its doctest discovery
  path.
- Export `PyExc_InterpreterError`/`PyExc_InterpreterNotFoundError` for the
  3.14 extension ABI and keep `_interpreters` optional on unresolved private
  symbols.

### Compatibility — datetime harness reach

- `test_datetime` now discovers and runs **4656** pure/fast cases instead of
  reporting zero tests. The remaining failures are datetime semantics,
  `array.array` class attributes and exact validation/format messages; the
  suite is not counted as passing.

### Fixed — class defaults and optional interpreter extension

- Method defaults inside a class body now capture locals of the enclosing
  function; registration-time lowering previously resolved them as globals.
- `from package import submodule` falls back to importing the submodule when
  the package itself has no such attribute, unblocking runtime source modules
  that import `test.support` helpers.
- The host `_interpreters` extension (which needs private 3.14 interpreter
  symbols) is treated as unavailable when its `dlopen` fails on an undefined
  symbol, so optional imports take their documented fallback.

### Tooling — zero-test runs are not passes

- `scripts/cpython_triage.py` now reports `zero_tests` when Hydro exits 0 but
  the unittest output says `Ran 0 test(s)`, so a broken harness cannot be
  counted as a compatibility pass. `test_datetime` currently lands there.

### Compatibility — 2026-11-14 dynamic source execution

- The runtime compiler now supports zero-argument `super()` inside
  metaclass hooks and runtime-compiled methods, `match` statements with
  literal/OR/capture/wildcard patterns and guards, eager generator
  expressions, `sorted()` key/reverse keywords, and descriptor
  `isinstance` targets (`staticmethod`, `classmethod`, `property`).
- Source modules materialised at runtime publish their body bindings onto
  the module namespace, so `module.__dict__` sees definitions as well as
  imports.
- `_strptime` now loads and constructs its regex table under GC pressure,
  unblocking the datetime harness path.

### Fixed — 2026-11-14 shadow-root growth and builtin names

- Shadow-root vectors now resize atomically: the larger buffer is allocated
  and copied while the old frame is still published, then switched with
  `hydro_gc_frame_resize`. Previously the collector could free values copied
  into the new buffer during its allocation, corrupting large dict literals
  and `_strptime`'s regex table under GC pressure.
- `UnboundLocalError` is a compiler exception kind and a `builtins` constant;
  `bytearray` and `memoryview` resolve as `builtins` members, fixing
  `eval()`/fresh-import paths.
- `BooleanOptionalAction` rejects `const=` with CPython's TypeError.

### Compatibility — 2026-11-14 cookie source linking and usage wrapping

- `http.cookies` now links and executes its CPython source instead of exposing
  an empty native spec; `SimpleCookie` and the rest of the module resolve.
- Runtime class statements call the metaclass `__prepare__` and preserve
  classmethod/staticmethod binding kinds, enabling dynamically executed enum
  classes.
- argparse usage output wraps long prog/optional/positional parts with
  CPython's indentation and formatter width.
- Added the missing `http.cookies` source-link, traceback, and native
  class-identity tests; canonical suite updated to **3294 passed, 1 skipped**.
- Clippy/fmt/verify green.

### Compatibility — 2026-11-14 traceback and parent-parser grouping

- Exceptions now expose a real one-frame `__traceback__`/`sys.exc_info()[2]`
  object backed by the recorded `FrameData`, so `traceback.extract_tb` sees
  the raise site; `inspect.istraceback`/`getfile` recognize it.
- `argparse` merges parent display/mutex groups into child parsers, preserving
  `c:`/`x:` section headings for inherited options.
- `isinstance` resolves `builtins.<type>` spellings and `range`; duplicate
  native container classes from class-cache turnover no longer reject valid
  list/tuple/set subclasses. `dict.fromkeys` is exposed on the `dict` spelling.
- Dynamic module execution now reaches `test_datetime`/`test_contextlib` paths;
  `test_yield_from` remains 43/43.
- Workspace suite: **3292 passed, 1 skipped**; clippy/fmt/verify green.

### Compatibility — 2026-11-11 dynamic execution and official-cluster follow-up

- Discovered `.py` modules now execute into their module namespace at runtime;
  `TestResult` native methods are rooted during cache construction, so
  `unittest.main()` no longer receives a `None` result.
- `tempfile` keyword calls (`TemporaryFile(*args, **kwargs)`, `mkstemp`, etc.)
  bind through a dedicated keyword dispatcher; canonical `str`/`bytes` type
  values fix `_infer_return_type` assertions.
- Runtime-compiled `yield`/`yield from` use the existing fiber generator path;
  colorized argparse usage/help/errors honor `_colorize`.
- Builtin scalar attributes expose bound methods (`''.join`), `re.escape`
  follows CPython's special-character set, and `_loads`/`_dumps`/`_load`/
  `_dump` aliases are registered.
- Workspace suite: **3291 passed, 1 skipped**; clippy/fmt/verify green.

### Compatibility — 2026-11-11 unittest/module/contextlib stabilisation

- Native `unittest` class methods are rooted while cached classes are built,
  removing address reuse that made `TestResult` methods permute and
  `unittest.main()` fail with a `None` result.
- Compiled module namespaces now resolve ordinary attributes and `__dict__`
  from the live globals store; `http.cookies.SimpleCookie` and
  `test.datetimetester` discovery paths can see executed bindings.
- The cached native `object` class no longer leaks `has_dict` into slots-only
  subclasses; `__slots__ = ()` and structural ABC subclass hooks behave like
  CPython. Native functions stored as class attributes remain unbound.
- `contextlib` copies function metadata, recreates generator managers per
  decorated call, validates arguments at call time, and implements the
  `StopIteration` PEP 479 branch.
- Finalizer collection now publishes only live native stack ranges, and
  `re.subn`/`re.purge` are registered; regex match repr is Unicode-safe.
- Workspace suite: **3291 passed, 1 skipped**; clippy/fmt/verify green.

### Compatibility — 2026-11-11 test_yield_from recovery

- `test_yield_from.py` now passes **43/43** under the release Tea build. The
  recovery combines live instance mappings, global-assignment coherence,
  generator error/value consumption, `close()` return propagation, unraisable
  delegate close handling, and rooted unittest suite construction.
- Official known total is **40**; the offline manifest still pins the older
  33-test verified subset until a fresh full gate.
- `test_argparse` now reaches the unittest runner but aborts on a missing
  `TestResult.startTestRun`; `test_pickle` advances to
  `__init_subclass__` keyword handling; `test_re` executes all 166 tests;
  `test_contextlib` retains slots/manager failures; `test_tempfile.TestMktemp`
  still needs refcount-equivalent finalization.
- Workspace suite: **3291 passed, 1 skipped**; clippy/fmt green.

### Compatibility — 2026-11-11 finalizers, frozensets and metaclass calls

- Added Python `__del__` finalization: unreachable finalizable instances are
  resurrected/pinned, finalized exactly once through MRO lookup, and reclaimed
  on a later collection; `gc.is_finalized` reports the state.
- `frozenset` is now a distinct immutable/hashable container with representation,
  equality, set algebra and dict-key support; plain sets remain unhashable.
- Calling a class whose MRO contains native `type` with `(name, bases, ns)` now
  routes through `type.__new__` and returns a class, fixing metaclass setup.
- `abc` abstract methods are enforced at instantiation (CPython 3.14 message),
  and `AbstractContextManager`/`AbstractAsyncContextManager` keep `__exit__`/
  `__aexit__` abstract.
- Generator error values are consumed once on exhaustion, `close()` returns the
  body result, non-generator delegate close failures report through
  `sys.unraisablehook`, and unittest subtests classify against
  `failureCase`.
- `re.escape(bytes)` and Unicode-safe match repr, plus `format_map`/`hex`
  frontend signatures.
- Workspace suite: **3291 passed, 1 skipped**; clippy/fmt green.

### Compatibility — 2026-11-11 live mappings, globals and generator introspection

- Instance `__dict__` is now a live mapping backed by the attribute table
  (migration on first access, write-through updates, reserved native slots
  hidden); user classes using `self.__dict__.update(...)` work.
- Module reads observe `global` assignments made by functions, including
  augmented assignments; frontend `len()` checks defer non-container errors
  to runtime, and loop-slot reassignment/`frozenset` typing no longer reject
  valid CPython snippets.
- Generator introspection (`gi_running`, `gi_yieldfrom`, `gi_code`,
  `gi_frame`), reentrant-resume errors, active delegate tracking, and the
  delegator frame chain are implemented; `inspect.stack()` builds real
  `FrameInfo` records.
- unittest suite construction roots discovered test instances and suite
  inputs across allocations, and `run_main` roots its result; full-file
  `test_yield_from.py` now reaches all 43 tests instead of aborting on stale
  suite entries.
- tempfile cleanup/error taxonomy hardened for recursive removal, symlinks,
  permission recovery and candidate exhaustion.
- Workspace suite: **3290 passed, 1 skipped**; clippy and fmt green.

### Compatibility — 2026-11-11 stdlib, generator and harness expansion

- **Frontend:** module/class-body name reads and callees now defer to runtime
  `NameError` (dead `sys.version_info` branches compile like CPython), async
  generator expressions support `await`/`async for` inside sync scopes, and
  loop targets captured by a pre-loop closure become shared cells. The frontend
  suite is **913 passed, 1 skipped**.
- **Runtime:** `next()` accepts user objects with `__next__`; `StopIteration`
  carries a readable/writable `value`; PEP 479 conversion, generator resume
  context chains, `yield from` return/throw/close forwarding, and
  `raise_value` identity are implemented.
- **unittest:** `TextTestResult`/`TextTestRunner` member registration, duration
  accounting, tearDown-after-failure, subtest inventory/reporting, skip wrapper
  semantics, and module-qualified ids. `test_poll`, `test_plistlib` and
  `test_dictviews` remain green.
- **argparse:** `ArgumentParser` and `Namespace` are real subclassable classes
  with instance `__dict__`, CPython 3.14 constructor slots, method tables, and
  test-mode compatibility; `Namespace` has `str`/`repr`/comparison/contains.
- **`_sre`/`re`:** `MAGIC`/`MAXREPEAT`/`MAXGROUPS`/`CODESIZE`, case helpers,
  template validation, and six-argument `compile` parity.
- **codecs:** `lookup` normalization/search semantics, `CodecInfo` instances,
  incremental getters, `surrogatepass`/`backslashreplace`/`xmlcharrefreplace`
  handlers, and strict UTF-16/32 surrogate handling.
- **importlib:** parent-package import, `sys.modules` `None` halting, relative
  imports, live `__path__` submodule discovery, `spec_from_loader`/file-location
  handling, `_imp.source_hash` and truthful frozen-module queries.
- **binary/process/files:** `struct` overflow bounds, `Struct` methods/properties,
  `unpack_iterator`, `?` truthiness; `subprocess` pipe handles, `communicate()`,
  timeouts, signals and context management; `io.open` `+` modes with read/write
  file bodies; `tempfile` path/error/cleanup/spooled semantics; `sys.intern`;
  `bytes.hex(sep, bytes_per_sep)`.
- **C-API/HNA:** `_PyTuple_FromArray`, `_PyErr_ExceptionMatches`, code accessors,
  pytime/locale helpers, HNA descriptor-size ordering, ABI count/pointer guards,
  and shim-role validation in list/dict/buffer mutation paths.
- **Docs:** troubleshooting/migration guide in `docs/DIAGNOSTICS.md`, linked from
  `README.md`.
- Workspace suite: **3284 passed, 1 skipped**; clippy `-D warnings`, `fmt`, and
  `scripts/verify.sh` green.

### Compatibility — 2026-11-11 stdlib semantics slice

- `locale.normalize` now mirrors CPython's encoding alias/modifier pipeline
  (`en_US.US-ASCII`, `tt_RU.KOI8-C`, `ja.sjis`, euro modifier), invalid
  categories raise `locale.Error`, and the alias tables are covered by tests.
- `Decimal.from_float` performs exact IEEE-754 conversion, with normalized
  trailing zeros and exact int/BigInt handling.
- `tempfile` cleanup recovers read-only directory modes without changing the
  parent's mode, unlinks directory symlinks without following them, and
  rejects re-entering a closed `NamedTemporaryFile`.
- `sqlite3` exposes `PrepareProtocol`, live `adapters`/`converters`,
  `LEGACY_TRANSACTION_CONTROL` and `Binary`.
- `sys.thread_info` reports the real native thread library/version with a
  stable namespace; object-model `isinstance`/`issubclass` accept PEP 604
  unions.
- `socket` exposes a type-level and bound context-manager protocol.
- Workspace suite: **3274 passed, 1 skipped**.

### Compatibility — 2026-11-10 plistlib and native-exception slice

- `test_plistlib.py` now passes **71/71** and is recorded as `hydro_pass`.
  The slice added `bytes.expandtabs`, compact `utf-16be`/`utf-32le` aliases,
  strict lone-surrogate rejection in UTF-16 encoding, `datetime.astimezone`,
  `zoneinfo` offsets as real `timedelta` values, prefixed `int(text, base)`
  forms, file methods as bound attributes, `types.ModuleType` identity for
  native modules, `OrderedDict` as a real `dict` subclass/mapping, and
  `__reduce__`-based instance pickling (`plistlib.UID` round-trips on every
  protocol).
- Native exception classes now carry a real `__init__` and `except
  struct.error:` matches by class identity instead of mapping the class to
  `Exception`; dotted handler expressions are evaluated dynamically. Object
  identity hashing no longer re-enters itself, and exception-class creation
  parks an active pending exception so lazy class allocation cannot fail.
- Workspace suite: **3262 passed, 1 skipped**. Official known total is **39**
  (36 full-run + `test_dictviews` + `test_plistlib` + `test_poll`).
  `test_poll` now passes through `Popen(shell=True)` plus live stdout pipe
  files (`fileno`, `readline`) and `Thread.join(timeout=...)`; generator
  keyword calls bind through the full-entry fiber trampoline. `yield from`
  propagates custom-iterator `StopIteration(value)`, self-iterators keep their
  identity, and `gen.throw(ExcClass)` instantiates the class. `test_yield_from`
  remains the single pinned regression (late loop closure capture).

### Compatibility — 2026-11-10 class/import/runtime slice

- Native keyword routing now honors every declared `ModuleSpec` parameter name,
  not only `dynamic_keywords`. Dynamic calls and `functools.partial` reach the
  generic keyword binder for `subprocess.Popen`/`run`/`check_output`; unknown
  names are still rejected by the module dispatcher. `Popen(executable=...)`
  now replaces the program executed while preserving the original `argv[0]`,
  so the `test_repl` harness can spawn the interpreter through a `<stdin>`
  argv[0]. The regression covers `Popen(stdout=PIPE)` through the keyword
  binder and an `executable=` override. Popen still lacks pipe stream
  attributes, `communicate()` and the context-manager protocol. It accepts
  integer file descriptors for `stdin`/`stdout`/`stderr` (duplicating the
  caller's descriptor for the child), and `Popen.wait(timeout=...)` binds
  through the declared keyword spec.
- Class attribute reads now follow CPython binding rules: a normal or static
  method returns the unbound function, while only a classmethod binds the
  class. This fixes `_enter_context`/`enterClassContext`, which read
  `type(cm).__exit__` and pass the manager explicitly; the native unittest
  cleanup path no longer double-binds the receiver and `test_repl`'s
  `tearDownClass` errors disappear.
- Decorated methods whose wrapper has the shape `def wrapper(*args)` now
  receive the receiver in that variadic slot instead of having it overwritten
  when the collected `*args` list is installed. This fixes standard decorators
  such as `test.support`'s `reap_threads` and `functools.wraps`-based method
  wrappers, which previously saw an empty argument tuple and reported a
  missing `self`.
- PEP 584 dict union works for exact dicts and dict subclasses:
  `dict | dict` returns a new plain dict with right-hand entries winning, and
  `dict_merge` now accepts mapping pairs from subclasses/defaultdicts.
  In-place `dict |=` still lowers as a rebind (the generic AugAssign path has
  no in-place ABI yet); that remains open.
- Set operators now accept an arbitrary iterable right operand (`set & tuple`,
  `dict_keys & iterator`) and reflected dict-view operations (`[] & d.keys()`),
  while non-iterable operands still fall through to CPython's `unsupported
  operand type(s)` error. `dict_keys` and `dict_items` also compare by their
  set elements regardless of view kind, and direct construction of the
  `dict_keys`/`dict_items`/`dict_values` classes now raises CPython's
  `cannot create '...' instances` TypeError. The native views also satisfy
  `collections.abc`'s `KeysView`/`ItemsView`/`ValuesView`, `MappingView`,
  `Set` (keys/items), `Collection`, `Sized`, `Iterable` and `Container`
  checks. Mapping views expose `__reduce__`/`__reduce_ex__` that raise
  `TypeError`, so `copy.copy` reports CPython's non-copyable error instead of
  `copy.Error`. View `repr` now marks the view active, so a view that contains
  itself through its dict prints `...` instead of overflowing the stack.
- Dict and set key hashing dispatches to a user class's `__hash__` slot instead
  of always using identity. Equal keys with the same hash now share a bucket
  and their `__eq__` runs, so a raised equality exception propagates (fixes
  `test_dictviews.test_compare_error`).
- `raise SomeExceptionClass` and `raise module.SomeExceptionClass` now evaluate
  and instantiate the real class instead of synthesizing `RuntimeError` in the
  frontend. This preserves user exception identity, constructor validation and
  `from ...` cause handling. The obsolete frontend fallback test was removed.
- `Popen` implements `__enter__`/`__exit__`; leaving the context waits for the
  child and propagates wait errors. This removes the missing-context-manager
  failures in `test_struct` (remaining failures there now use `communicate`).
- Subclasses of `list`, `tuple`, `set` and `frozenset` now allocate the native
  container payload during construction, so `len`, iteration, membership and
  `super()` methods see the inherited contents. `test_dictviews.py` is fully
  green (`CustomSet` set-subclass operations work).
- Latest official differential run (2026-11-10T17:20:05Z) reached **36/398
  `hydro_pass`** (296 `hydro_fail`, 56 `expected_fail`, 4 timeouts, 3 watchdog
  memkills, 3 `cpython_fail`). Seven tests newly passed
  (`test_descrtut`, `test_genexps`, `test_lltrace`, `test_metaclass`,
  `test_monitoring`, `test_pep646_syntax`, `test_textwrap`), but at that point
  three older pins (`test_plistlib`, `test_poll`, `test_yield_from`) remained
  regressed after the `test_dictviews` recovery; `test_plistlib` has since
  recovered, leaving two pins and the manifest at 33 verified passes until
  they are recovered.
- Added [`docs/FULL_COMPAT.md`](docs/FULL_COMPAT.md): the authoritative
  hand-maintained inventory of every remaining workstream on the road to
  100 % CPython 3.14.9 test-suite coverage, with the strict gate definition and
  the measured baseline.
- Function-local `from <module> import <name>` statements now bind a real
  local value, so they shadow a module-level `import <module>` alias of the
  same spelling. Nested imports are collected even when a top-level import
  already claimed the name; native module functions and constants are bound
  through their module attribute.
- `opcode`, `code` and `tty` now resolve to CPython's pure modules instead of
  empty native shims. `dis` gets the real `CONVERT_VALUE`/`opmap` tables from
  `_opcode_metadata`, `code.InteractiveConsole` is a class object, and `pty`
  imports the pure `tty` functions. `ast` also exposes its `PyCF_*` compile
  flags through `_ast`, so `_ast_unparse` imports.
- `math` gained `cbrt`, `cosh`, `sinh`, `tanh`, `erf`, `erfc`, `gamma`,
  `lgamma`, `fmod`, `remainder`, `fma`, `nextafter`, `ulp`, `frexp`,
  `factorial`, `comb`, `perm`, `lcm`, `fsum`, `dist` and `sumprod`; `log`
  accepts the optional base argument.
- Sema treats a `None`-typed local reassigned on one path as a dynamic slot,
  and ordering comparisons with a possibly-`None` operand defer to the
  runtime, so guarded code such as `x is not None and x < y` compiles.
- Ecosystem differential re-measured on 2026-11-10: **5/13 cases** pass under
  JIT and AOT. Python-dateutil, six, typing-inspection, annotated-types and
  tzdata pass; typing-extensions and pydantic-core pass JIT but AOT stops in
  `enum._proto_member.__set_name__`, pydantic JIT now passes the Union generic
  alias check and stops at `annotationlib.Format.__eq__`, NumPy still hits
  `_NoValue`, and pandas AOT hits the `lineterminator` keyword.
- Classes defined inside functions now lower their method bodies. Previously
  `def factory(): class A: def f(self): return 42` produced a class whose
  methods returned `None`; nested methods now bind `self`, close over enclosing
  locals and pass through `getattr`. Regression tests cover HIR bodies and
  end-to-end execution. Generated closure entries receive their captured
  prefix in the full-entry slot vector, so a method that closes over an
  enclosing local binds `self` at the correct slot instead of reporting
  `missing required argument 'self'`.
- Added `sys.dont_write_bytecode`, `sys.pycache_prefix`, and `math.exp2`,
  `acosh`, `asinh`, `atanh` for support-code and math-suite probes.
- Builtin function values are canonical singletons in the global registry, so
  `type(1) is int`, `type("") is str`, and container type spellings compare
  identically to their source names. `type()` still returns native classes for
  non-spelling values such as `None`.
- Class-header keywords now reach the metaclass `__new__`/`__init__` and
  `__init_subclass__`, including `metaclass=` plus named arguments such as
  `name="test"`. Keywords are evaluated before the class body and carried
  through the attribute ABI with a NUL-prefixed internal name that cannot
  collide with Python identifiers; `**mapping` remains an explicit
  diagnostic.
- `unittest.main()` modules are no longer treated as pytest collections: free
  `test*` factory helpers such as `test_factory(abc_ABCMeta, token)` keep their
  ordinary parameters instead of reporting missing pytest fixtures.
- `unittest` result accounting now classifies native and Python test methods
  correctly (success, expected failure, skip), and `TestCase.run` uses the
  binding-aware `setUp`/`tearDown` path.
- Fiber/thread frame chains now splice the resumer prefix below a fiber's
  activations; `sys._getframe`, `sys._current_frames`, frame `f_trace`/`clear`,
  read-only frame attributes and live recursion depth match CPython.
- Stdlib modules and packages materialize their namespaces on demand; `_io`
  exposes CPython's underscore class aliases (`_TextIOBase`, `_IOBase`,
  `_BytesIO`, ...) as the same cached classes as `io`; `import a.b` registers
  the dotted submodule; runtime-compiled absolute imports use their real AST
  level instead of being misclassified as relative.
- `super().__init__()` accepts any receiver parameter name, matching CPython;
  only the first method parameter is bound, not a literal `self`.
- `sys.float_repr_style`, `sys.gettotalrefcount`/`getobjects` probes and the
  private `opcode` tables (`_inline_cache_entries`, `opmap`, `opname`) now
  resolve far enough for guarded support code to compile and run.
- `_GeneratorContextManager.__call__` works as a decorator, entering the
  context around the decorated function and binding `self` for methods; format
  specs reject oversized fields and invalid comma/type combinations like
  CPython.
- C3 class construction, `super()` defining-class tracking, regex flags
  (`re.U` implied for `str` patterns) and the workspace clippy/fmt gates are
  green. Canonical workspace count: 3261 tests run, 1 skipped.

### Compatibility — `__class__`

- Every value answers `__class__` with exactly `type(value)`: plain instances,
  builtin-container subclasses (`class T(tuple)`), exceptions, class objects,
  native instances and builtin type spellings (`int.__class__` is `type`, not
  `function`). Assigning `obj.__class__` rebinds a heap instance in place when
  both classes share the same `__slots__`/`__dict__` layout, and reports
  CPython's `TypeError` otherwise (non-class target, static native class, class
  object, layout mismatch); `del obj.__class__` raises `can't delete __class__
  attribute` instead of `AttributeError`.

### Compatibility — BaseException semantics

- Built-in exceptions now follow CPython's `BaseException` contract: the
  constructor keeps every positional argument as the real `args` tuple
  (`Exception(*range(3)).args == (0, 1, 2)`), `str()` is the single argument's
  text or the `repr()` of the tuple, and `repr()` is `ClassName(repr(arg),
  ...)`. The method surface (`__str__`, `__repr__`, `__setstate__`,
  `__reduce__`, `__reduce_ex__`, `with_traceback`) is exposed on exception
  objects, and `raise`/`except` reject non-`BaseException` operands with
  CPython's `TypeError` (`exceptions must derive from BaseException`,
  `catching classes that do not inherit from BaseException is not allowed`),
  including in dynamic `except <expression>:` arms through
  `hydro_exc_matches_value`.

### Compatibility — 2026-10-31 CPython compatibility program

- Stdlib import matrix reached **288/297** with **288/288** modules CPython
  3.14.9 can import on this host; the nine remaining are CPython-failing
  platform modules. Added Hydro-native `turtle`, `symtable`/`_symtable` and
  `tracemalloc`/`_tracemalloc`, plus native `http.server`, and loaded pinned
  C extensions through derived `lib-dynload`/`HYDRO_EXTENSION_PATH` roots.
- Official `Lib/test` differential baseline rose from 22/398 to **32/398**
  on 2026-11-10 after class/closure/import/format fixes (302 `hydro_fail`,
  58 `expected_fail`, 3 timeouts, 2 watchdog memkills). The 32 known-passing
  entries were re-gated on the final binary: 32/32 pass in 48.7 s. The earlier 9/398 to
  22/398 rise came from
  harness exit-code passes after `unittest.mock`/`result`, test-registration,
  contextlib/os.pipe/random/pickle-buffer, HTTP exception, recursion and
  hashlib keyword work.
  (`test_colorsys`, `test_errno`, `test_int_literal`, `test_longexp`,
  `test_openpty`, `test_unary`); 330 `hydro_fail`, 62 `expected_fail`.
- Package initializers split at `from . import sub` when the submodule reads a
  package prefix, so submodule function defaults can resolve names defined
  before the import; this fixes initializing-package cycles for the
  `_NoValue`-style shape.
- `with`/`async with` accept arbitrary assignment targets (attributes,
  subscripts, tuple/list unpacking), removing the name-only restriction used
  by pandas' `stata.py` and numba extension code.
- CPython test-harness blockers removed: `platform.win32_is_iot`/
  `win32_edition`/`win32_ver` fallbacks, runtime-conditional
  `ctypes.windll`/`oledll`, and the private
  `subprocess._args_from_interpreter_flags` helpers.
- CPython test support now imports: statically folds `sys.platform`/`os.name`
  guards (including dead-branch import bindings without linking), supports
  keyword-only lambda parameters, and adds the missing harness surface
  (`platform` variants, `faulthandler` state, `inspect` private helpers,
  `os.dup`/`waitstatus_to_exitcode`/`register_at_fork`, `sys._jit`,
  `time.get_clock_info`, `threading.stack_size`, `types.coroutine`,
  `warnings._get_filters`, `asyncio.events`, `float.__getformat__`).
- Base64 now covers the full CPython 3.14 codec surface (standard/urlsafe,
  base16/32/32hex/85, Ascii85, Z85, encodebytes); tempfile gains SpooledTemporaryFile,
  bytes return inference, candidate-name hooks and TemporaryDirectory options;
  http.client gains HTTPConnection/HTTPResponse/HTTPMessage and request round-trip
  plumbing on top of the exception surface.
- Ecosystem gate remains **9/13**: pydantic import/smoke pass; NumPy now stops
  on missing `_NoValue` after code-object metadata (`co_argcount`,
  `co_kwonlyargcount`, `co_varnames`, flags), DType/metatype, PARSE,
  instance-dict, extension-star and class-registration fixes; pandas AOT stops
  on missing `sqlite3.register_adapter` after arbitrary `with ... as` targets,
  `queue.SimpleQueue`, dynamic `except` handlers, CSV dialects, pickle classes,
  export ordering and annotation-rebind fixes.
- Added PEP 695 generic function parameters, function/class docstrings,
  sequential class-body defaults, dynamic module globals, functional Enum
  metaclass construction, octal regex escapes, `%` mapping formatting,
  `time.strptime`, threading barriers, `sys.getrefcount`, unittest
  expected-failure/skip/result infrastructure, and CPython C-API argument,
  struct-sequence, audit, fork and instance-dict support.

### Compatibility — 2026-10-30 ecosystem follow-up and README progress

- The ecosystem gate now passes **9/13** cases under JIT and AOT: pydantic
  2.14.1 import and model smoke, pydantic-core, python-dateutil, six,
  typing-extensions, typing-inspection, annotated-types and tzdata. NumPy
  remains on the `_multiarray_umath` DType/ArrayMethod check; pandas AOT
  compilation stops on a static `len(self)` false positive.
- Unblocked the remaining cases with variadic `map` (`hydro_map_many`),
  `importlib.util.spec_from_loader`, `types.ClassType`, the bounded
  `six.raise_from` exec shape, `itertools.chain.from_iterable` and legacy
  aliases, multiple `**` call mappings, `open` as a value, package `__path__`,
  `str(bytes, encoding=...)`, `csv` quote constants, `threading.Condition`
  and the missing `os` link/chown/utime/sync/affinity/lseek surface.
- Language/stdlib follow-up: multiple `*` call operands fold like multiple
  `**` mappings; lambdas accept `*args`; `re.Match` supports subscripting;
  `codecs` gained decoder/encoder factories and stream marker classes;
  `locale.localeconv`, `sys.hash_info/getsizeof`, `io.UnsupportedOperation`
  and `csv` quote constants are implemented.
- Further stdlib surface: `sys.ps1`/`ps2`, `os.openpty`/`forkpty`/`setsid`/
  `login_tty`/`walk`, `shutil.copymode`, `readline.backend`/`redisplay`,
  `curses` ACS/size fallbacks, dict-form `__slots__`, and function
  `__code__`/`__repr__`/`__func__` metadata.
- Added the README compatibility progress chart and
  `scripts/progress.py`, generated from the official CPython-test and stdlib
  import reports.
- The stdlib matrix now runs with `HYDRO_STDLIB` pointed at the pinned CPython
  `Lib` tree (the earlier 159 count used the toolchain's default subset); the
  same code imports **288/297** modules, so the previous report undercounted
  the implementation by 117 modules; the remaining nine are CPython-failing
  Windows-only modules (and `_gdbm` absent from the uv oracle).
- Closed the next stdlib-import cluster: `_pydatetime`, `_pyio`, `logging`,
  `venv` and `imaplib` now import. This required sequential class-body name
  visibility, real `@property` setter/deleter decorators, unary `__neg__`/
  `__pos__`/`__invert__`, `Base.__new__(Sub)` allocating the subclass,
  CPython-compatible literal regex braces, `str.rfind`, and `io.IOBase`'s
  virtual registration surface.
- Added `os.ftruncate`, `os.readinto`, `os.get_blocking`/`set_blocking`,
  `os.execlp`, `os.linesep`, `O_BINARY`, `SEEK_DATA`/`SEEK_HOLE`,
  `os.device_encoding`, plus `codecs.getincrementalencoder`/
  `getincrementaldecoder` and `tempfile.mkstemp`.
- Added Hydro-native `turtle`, `symtable`/`_symtable` and
  `tracemalloc`/`_tracemalloc` emulations in `stdlib/`, so those modules no
  longer depend on CPython's runtime compiler, builtin symbol table or
  allocator-tracing internals. This closes every module CPython 3.14.9 can
  import on this host.
- Closed the native-extension and compiler-surface cluster: `HYDRO_STDLIB`
  now derives `lib-dynload` roots (or `HYDRO_EXTENSION_PATH`), the CPython
  C-API gained the argument/struct-sequence/audit/thread/fork helpers needed
  by the pinned extensions, and `_elementtree`, `_curses_panel`, `_lsprof`,
  `_posixsubprocess`, `_posixshmem`, `_remote_debugging`, interpreter
  channel/queue modules, `cProfile`, `tkinter`, `doctest` and `pdb` import.
  Also added PEP 695 generic function parameters, function/class docstrings,
  class-method default scoping, dynamic module globals, functional `Enum`
  metaclass construction, octal regex escapes, mapping `%` formatting,
  `time.strptime`, `os.rmdir`, `socket.create_connection(source_address)`,
  and `io.IncrementalNewlineDecoder`.
- `pydoc`, `zipfile`, `zipapp`, `mailbox`, `smtplib`, `plistlib` and
  `nturl2path` now import. This batch added real `inspect` MRO/tree/doc
  helpers, `__future__._Feature`, `platform.python_build`/`python_compiler`
  and keywords, a native `http.server` surface, package-cycle initializer
  ordering for `zipfile._path`, class-body loop/import semantics, functional
  `Enum` construction, CPython octal regex escapes, `time.strptime`,
  `os.rmdir`, `struct` bytes formats, `socket.create_connection`
  `source_address`, and inherited `__doc__` on builtin instances.
- `optparse` now imports: `OSError` and its built-in subclasses accept
  CPython's `(errno, strerror[, filename])` constructor form and render the
  `[Errno N] ...: 'file'` message.
- `compileall`, `py_compile` and `modulefinder` now import: implemented the
  `importlib._bootstrap_external` pyc header helpers (`_pack_uint32`,
  `_unpack_uint32`, `_calc_mode`, `_write_atomic`, timestamp/hash pyc
  builders), the frozen-bootstrap hooks, and empty `*args`/`**kwargs`
  defaults in direct calls.

### Compatibility — 2026-10-30 native stdlib and ecosystem continuation

- Stdlib import matrix advanced to **252/297** (150 pure, 50 builtin/frozen,
  52 extension; 45 failed, 9 of them CPython-failing). Added real `_sqlite3`/`sqlite3`
  DB-API, `_ssl`/SSLContext factory surface, `_bz2`/`_lzma`, `pyexpat`,
  readline, `_curses`, CJK/ISO-2022 codec accelerators, `_dbm`/`_gdbm`,
  `_zstd`, SHA-3/SHAKE, and AST/importlib/OS surfaces.
- Fixed a serious GC-rooting bug: permanent thread roots shared the scoped
  root stack, so `release_roots` could reclaim cached native classes and
  `types.FunctionType`/`type(f)` returned recycled strings/iterators. Scoped
  and permanent roots are now separate; cache hits validate generation and
  class identity. This also fixed `copy`/pydantic class introspection.
- Runtime object model: native `object.__setattr__/__getattribute__/__delattr__`,
  builtin type metadata and unbound methods, descriptor/staticmethod/
  classmethod calls with keywords, bound `__func__`/`__self__`, `dict`
  subclasses with real mapping storage/super slots, `functools.partial` as a
  type, and string `removeprefix/removesuffix/count/maketrans`.
- Native AOT now links `-lsqlite3 -lexpat -lbz2 -llzma -lgdbm
  -lgdbm_compat -lzstd` (no `libpython`); the native-module AOT smoke passes.
- Ecosystem: NumPy advances through `PyType_Ready` adapters, `Py_BuildValue`,
  `PyErr_Format` and module init to a DType/ArrayMethod type check; pydantic
  advances through enum/uuid/copy/model field machinery but package import is
  still blocked by native-scalar `IntEnum` subclass allocation
  (`AnnotationSource.ANY`). pandas remains unreached. No ecosystem pass is claimed.

### Compatibility — 2026-10-30 NB-1/NB-4 continuation

- Stdlib import matrix advanced from 145/297 to **210/297** (124 pure, 50
  builtin/frozen, 35 extension, 1 CPython-failing). Added Tier-1 `_signal`,
  `termios`, `pwd`, `grp`, `resource`, `fcntl`, `syslog`, `array`, `cmath`,
  `hashlib`/`_hashlib`/`_sha*`/`_blake2`/`_hmac`/`_uuid`, plus real
  `uuid` helpers and SHA/MD5/BLAKE2/HMAC/PBKDF2 implementations with known
  vectors.
- Runtime/import surface: `os.scandir`/`DirEntry`, fd inheritance,
  `os.path` commonpath/commonprefix/relpath/expandvars, `os.mkdir`, AST
  statement/helper nodes (`Assign`, `Return`, match patterns, comprehensions),
  `codecs.CodecInfo/register`, `importlib.machinery` finders/loaders,
  `importlib._bootstrap_external`, `runpy.run_module`, textwrap options,
  `pickle` protocol/error classes, `sys.exception`/`float_info`/
  `stdlib_module_names`, `io.open` CPython keyword slots, `int(x, base=)`,
  `int.from_bytes` iterables, `bytes.fromhex`, `range.index`, builtin
  `__repr__` wrappers and dictionary-subclass keyword handling.
- CPython C-API: fixed the `visitproc` argument order (real C `tp_traverse`
  callbacks no longer crash), added `PyGC_Collect` production collection with
  one-shot `tp_clear`, exposed runtime `sys` values (including `sys.flags`) to
  extensions, made `PyContextVar_New` accept arbitrary defaults and relaxed
  `PyType_Ready` for static types with adopted metatypes; added threaded
  callback/GC and pydantic-core/NumPy ABI probes.
- Pydantic 2.14.1 imports through the vendored `enum`/typing surface; model
  smoke remains blocked on lazy `pydantic.main` dynamic imports. NumPy 2.5
  progresses through `_multiarray_umath` init to `Py_BuildValue`; pandas is
  still blocked by earlier gaps. No ecosystem pass is claimed.

### Native bindings — 2026-10-29 HNA v1

- Added HNA v1: the C99 header `include/hydro_native.h`, the `hydro-hna`
  descriptor crate, `.hna.so` loader/discovery with duplicate-artifact and
  name/version/platform/provider diagnostics, lazy one-time `init`, cached
  constants, typed projections and persistent
  `hydro_root_hold`/`hydro_root_release` roots.
- `hydro-manifest.toml` is verified before `dlopen` when present; a
  distribution without one keeps the pre-manifest behaviour. Panics abort at
  the boundary; no unwinding and no `libpython`.
- Rust, C and Go fixtures load under JIT and AOT and pass the strict-GC loop.

### Native bindings — 2026-10-29 `hydro-bindgen`

- Added `hydro-bindgen generate|check`: libclang header ingestion, a
  deterministic C-subset type table, generated crate/descriptor/manifest/JSON
  report, atomic publication and byte-for-byte `check`.
- The generated libm binding matches the CPython differential under JIT/AOT;
  the handwritten `hydro-sqlite-hna` binding matches CPython `sqlite3` under
  JIT/AOT. Unsupported headers fail naming the symbol; the panic fixture
  remains open.

### Native bindings — 2026-10-29 sidecar protocol v1

- Added `_hydro_sidecar` (`spawn`, `call`, `restart`, `close`, `alive`):
  length-prefixed little-endian frames over stdin/stdout, protocol/ID/kind
  validation, bounded frame/depth/method sizes, typed values and remote
  exception mapping, worker restart and clean close.
- A CPython worker passes round-trip/error/restart tests; a C HNA adapter
  fixture initialises and shuts down cleanly.

### Packaging — 2026-10-29 Hydro wheel tag

- Tea emits the `hydro1_0` ABI wheel tag and keeps an unmodified wheel's
  `RECORD` verbatim; mixed `.py`/`.hna.so`/CPython-extension artifacts are
  covered by tests.

### Compatibility — 2026-10-29 CPython container layout

- Handles now start with the CPython 3.14 `PyVarObject` prefix, tuples store
  items inline at `PyTupleObject.ob_item` and lists expose the `ob_item`
  pointer, so `PyTuple_GET_ITEM`/`PyList_GET_ITEM` (and the setters) match
  CPython/PyO3 direct access. pydantic 2.14.1 imports through
  `_pydantic_core`; model smoke still fails at typed-dict class
  naming/annotations.

### Compatibility — 2026-10-29 stdlib primitives

- Compiled module bodies initialise on demand when a C extension imports them
  during its own initializer, so `numpy.exceptions`-style imports execute the
  same once-only body as the startup loop. Added Unicode 3.2 tables for
  `unicodedata.ucd_3_2_0`.

### Docs — 2026-10-29 native-binding status

- Reconciled `docs/NATIVE_BINDINGS.md`, `docs/C_API.md`, `docs/TODO.md`,
  `AGENTS.md` and the ecosystem notes with the implemented HNA
  v1/bindgen/sidecar/packaging slices and the 145/297 import matrix. NB-4,
  NumPy/pandas and pydantic model smoke remain explicitly open.

### Fixed — 2026-10-29 mixed bare and value returns

- A bare `return` returns `None`, so a function may mix it with value returns
  (CPython's `uuid._parse_mac` and `ensurepip._uninstall_helper` do). The
  inferred result type joins the value type with `None` to `Any` regardless of
  the order the branches are visited; a declared return type is left as
  written and its value returns are still checked against the annotation. The
  `HYD0104` "mix of value and bare returns" diagnostic is removed, while a body
  whose returns are all bare still reports a missing return value when it
  declares a non-`None` type.

### Compatibility — 2026-10-29 stdlib import surface

- Added `__future__.all_feature_names` as a fresh list in CPython order, the
  common `errno` constants in the central spec table, `os.lstat`,
  `os.pathsep`/`os.curdir`/`os.O_NOCTTY`, and `io.SEEK_SET`/`SEEK_CUR`/
  `SEEK_END`. `os.lstat` reuses the existing `stat_result`/OSError path and
  accepts `dir_fd=None`.
- Regenerated the differential baselines: **145/297 modules importable**
  (31 builtin/frozen, 102 pure, 12 extension; 152 failed) and **3/398**
  official tests passing (333 `hydro_fail`, 62 `expected_fail`).
- Workspace total is now **2553 tests** (2552 passed, 1 skipped).

### Performance — 2026-10-29 multithreaded epoll HTTP

- `http.serve` can now run multiple `SO_REUSEPORT` listener/epoll shards
  (`HYDRO_HTTP_LOOPS`, default 4, range 1..8). Each shard owns its listener,
  eventfd, connection map and dynamic worker pool; connection caps split
  exactly across shards and the total dynamic worker count stays at 64.
  `HYDRO_HTTP_LOOPS=1` preserves the original single-listener path.
- Eight epoll shards with 2048 connections certify **84.8k GET/s** on both
  AOT and JIT (p99 21–29 ms, 0.75–0.78 CPU cores) versus 77.9k for four shards
  and 68.4k for the single-loop/1024-budget configuration. Static GET still
  bypasses Python; POST and GC rooting semantics are unchanged.
- Added pre-bind `SO_REUSEADDR`/`SO_REUSEPORT` raw socket setup with complete
  fd cleanup on bind/epoll/eventfd/thread-spawn failures.

### Performance — 2026-10-29 adaptive GC and native POST response

- Added a self-tuning GC threshold controller. Without an explicit override it
  starts at 10,000 objects, measures collection work (pause + mark + sweep)
  against wall time between collections, and steers the threshold between
  10,000 and 131,072 toward 5% collection overhead. Steps are clamped to
  0.75×–1.5×, with a ±10% dead zone and a 1 ms minimum sample interval.
  `HYDRO_GC_THRESHOLD` remains an exact pin; `HYDRO_GC_ADAPTIVE=0`,
  `HYDRO_GC_MAX_THRESHOLD` and `HYDRO_GC_OVERHEAD_PERCENT` are explicit
  controls. `GcStats` now exposes `adaptive`, and `threshold` is the current
  effective value.
- Added `postgres.insert_device(handle, table, mac, firmware) -> (id, uuid)`,
  which lets PostgreSQL generate the UUID (`gen_random_uuid()`) and returns
  both columns in one exchange.
- The benchmark app now uses `insert_device` and builds the 201 JSON/header
  responses directly from bytes; it no longer performs Python UUID formatting,
  creates a response dict, or serializes that dict.
- Measured effect: fixed 1k POST p99 5.72–5.76 ms at 0.18–0.19 CPU cores and
  20–26 MiB RSS; uncapped POST reaches the 10k cap at p99 11.5–13.7 ms and
  ~3.5 cores. The benchmark app no longer sets `HYDRO_GC_THRESHOLD`.

### Performance — 2026-10-29 native I/O parking and benchmark gate

- Native `postgres` and `memcached` clients now park the collector once per
  complete network exchange instead of once per socket syscall (19 → 1 park
  pairs per POST), set `TCP_NODELAY`, and read Memcached replies through one
  bounded buffer instead of one byte per syscall. The runtime's conservative
  `DEFAULT_THRESHOLD` stays at 10,000; `HYDRO_GC_THRESHOLD` remains the
  high-allocation override.
- `http.serve` raises the accept backlog and epoll batch to 1024, and sets
  `TCP_NODELAY` on accepted sockets. This removes the harness-side 256-VU /
  256-connection gate; Hydro now reaches the 10k POST cap on both AOT and JIT
  and 47.8k GET/s on the JIT capacity rung, with the raw loop serving 61.1k
  requests/s at 0.000% HTTP errors. Fixed 10k GET uses 0.08 CPU cores and
  8.8–11.7 MiB RSS; fixed 1k POST p99 is 5.81–6.17 ms.
- The six-app benchmark app opts into `HYDRO_GC_THRESHOLD=131072`; no runtime
  default changed for ordinary deployments.

### Performance — 2026-10-29 event loop and native DB/cache

- Replaced the native `http` thread-per-connection acceptor with a
  level-triggered epoll event loop plus a 64-worker dynamic-request pool.
  Static routes stay entirely on the event-loop thread; one dynamic request
  per connection is queued, keep-alive/pipelining and partial writes are
  preserved, and the connection cap disarms accept interest instead of
  spinning.
- Added native `postgres` and `memcached` modules: capsule-backed, lazily
  reconnecting clients with bounded protocol reads, identifier/SQL-value
  validation, GC-safe blocking socket calls, and no Python wire framing on
  the benchmark POST path.
- Benchmark impact (same-host, six-app harness): fixed 10k GET p99
  0.64–0.65 ms at 0.10 CPU cores and 7–10 MiB RSS; fixed 1k POST p99
  5.49–5.70 ms. POST capacity rose from 3.0–3.5k to 7.5–8.5k req/s; static
  GET capacity is 35.9–43.9k, trading some peak GET throughput for the
  event-loop/POST gains (six-app benchmark repository, `README.md`).
- Added native parser and client protocol tests; workspace total is now
  2322 tests (2321 run, 1 skipped).

### Performance — 2026-10-29 native HTTP fast path

- Added native Rust `http.serve(port, routes, handler, max_connections)`:
  static GET responses are served entirely in Rust; dynamic requests call a
  Python bytes handler. Keep-alive/pipelining, Content-Length, query-stripped
  route matching, bounded native connection workers, and GC-rooted handler
  arguments/results are supported.
- Benchmark impact: Hydro GET capacity rose from ~7k to **~52k req/s**;
  capped 10k GET is p50 0.08 ms / p99 0.61 ms at 0.20 CPU cores. POST remains
  bounded by the pooled Python Postgres/Memcached client.
- Added native parser regression tests; workspace total is now 2311 tests
  (2310 run, 1 skipped).

### Performance — 2026-10-29 shared-heap allocation lock

- Shared-mode allocation now takes the heap lock once for both the collection
  policy check and object registration (was two lock turns per object).
- Objects born grey during concurrent marking are queued on the worklist after
  the heap lock is released; the heap and worklist mutexes are no longer
  nested on the allocation path.
- Profiling the 256-thread HTTP benchmark showed ~40% mutex contention and
  ~15% allocation; the combined app/runtime changes raised Hydro GET capacity
  from 6.5–7k to 20–22k req/s at 10k capped p99 ~1.4 ms.

### Changed — 2026-10-29 full compatibility and benchmark refresh

- Full CPython 3.14.9 `Lib/test` differential run (398 tests, 742.6 s):
  **3 passing** (`test_errno.py`, `test_int_literal.py`, `test_longexp.py`),
  332 `hydro_fail`, 63 `expected_fail`, 0 timeouts. The import matrix is
  **128/297** modules.
- **Performance hot-path slice:** removed eager traceback-frame allocation
  from every call, avoided `String`/`RwLock` registry lookups for scalar
  arithmetic, and replaced per-yield root-vector/stack-bound transfers with
  pointer/in-place switches. Isolated 1M-yield cost fell from 81.7 ms to
  28.9 ms; `generator_sum` moved from 17.6/15.7 ms (JIT/AOT) to 7.4/5.8 ms.
  Pinned `bench_hydro.py --repeat 9`: JIT 3.51×, AOT 5.45×, faster on all 11
  workloads; generator_sum 5.08/4.71 ms vs CPython 9.46 ms, startup JIT/AOT
  1.54/1.35 ms vs CPython 6.66 ms. Thresholds were tightened and pass 45/45
  checks.
- README/ARCHITECTURE/TODO/AGENTS no longer describe async generators,
  metaclasses, multiple inheritance, descriptors or vendored `enum.py` as
  absent/verbatim; corrected stale import/test counts, benchmark medians and
  all-core `nextest` commands.

### Fixed — 2026-10-29 pydantic import through the real extension

- CPython 3.14 `PyType_Check`/`PyType_FastSubclass` now see
  `Py_TPFLAGS_TYPE_SUBCLASS`, `LONG/LIST/TUPLE/BYTES/UNICODE/DICT_SUBCLASS`
  and inherited exception flags on heap types, so PyO3 accepts Hydro's
  exception classes.
- Heap types own a mutable `tp_dict`; `__match_args__`/`__module__` writes
  during PyO3 class initialisation succeed without making static types
  mutable.
- `datetime.datetime_CAPI` is exposed as a capsule (layout-compatible; the
  constructor slots are still null until the native datetime layout is
  implemented), unblocking PyO3/NumPy datetime imports.
- Vectorcall keyword values are forwarded to native module functions, and
  `types.SimpleNamespace(**kwargs)` plus `types.prepare_class` are supported.
- `pydantic 2.14.1` imports successfully under Hydro; model smoke remains
  blocked on lazy submodule imports, walrus-in-generator and dataclasses APIs.

### Changed — 2026-10-28 all-core test gate and CPython-ABI link coverage

- The workspace gate now uses `cargo nextest run --workspace`, which runs every
  test in its own process across all cores; `scripts/verify.sh` and CI install
  and use it. 2307 tests run in about 3 seconds on the 16-core host instead of
  Cargo's serial test-binary execution.
- The ABI inventory (`scripts/abi_inventory.py`, `benchmarks/abi/latest.*`)
  reports **0 missing required CPython symbols** across 68 pinned extension
  modules (479 referenced, 593 exported). This is a link-time result only.
- Added opaque extension-object handles, process-wide module globals with
  process-wide GC roots, real frame/code objects and `sys._getframe`, class
  annotations/`annotationlib`, the remaining Unicode/container/numeric/
  descriptor/object ABI entry points, and an ecosystem differential harness
  (`scripts/ecosystem_compat.py`). Package imports remain blocked on semantic
  gaps (NumPy `datetime_CAPI`, pandas type-checking, pydantic-core/PyO3
  exception-class validation); no ecosystem pass is claimed.

### Added — 2026-10-27 blank `property()` and `type(..., **kwds)` metaclass forwarding

- `property()` now accepts zero arguments and builds a real descriptor with
  `fget`/`fset`/`fdel` unset, a writable attribute table (`p.member = ...`,
  `p._get = ...`), `getter`/`setter`/`deleter`, the descriptor protocol
  (`__get__`/`__set__`/`__delete__`) and a no-op `__set_name__(owner, name)`.
  Reading a blank property raises `AttributeError` ("property has no getter")
  and assigning to it raises "property has no setter"; the one- to
  four-argument forms keep their behaviour. Assignments to `fget`/`fset`/`fdel`
  after construction shadow the constructor slots. This unblocks CPython
  3.14's `enum.py`, which builds redirect descriptors from a blank `property()`
  and fills in `member`, `fget`, `_get` and friends.
- `type(name, bases, namespace, **kwds)` now forwards the class-header keywords
  to the metaclass resolved from the bases, calling its `__new__` and `__init__`
  with them, as CPython does; `EnumType.__new__(..., boundary=..., _simple=...)`
  therefore receives its keywords. The one-argument form still rejects
  keywords, and a class whose metaclass is the native `type` reports CPython's
  `"<name>.__init_subclass__() takes no keyword arguments"` error.

### Changed — 2026-10-27 vendored CPython `enum` replaces the native placeholder

- `enum` is CPython 3.14.9's pure-Python `Lib/enum.py`, vendored with a
  provenance header and the Hydro-specific `EnumDict`/metaclass adaptations
  needed by the native-container and `type()` boundary in the repository's new
  `stdlib/` directory.
  `Enum`, `IntEnum`, `IntFlag`, `Flag`, `StrEnum`, `auto()`, the metaclass
  machinery and every decorator/hook behave as in CPython; the former native
  placeholder that exported empty base classes and returned `None` from
  `auto()` is gone, so NumPy 2.5's import-time `enum` usage is reached instead
  of failing. `stdlib/LICENSE` carries the PSF License notice.
- `stdlib/` is a default import root. Project/site/PYTHONPATH roots precede it;
  the vendored tree precedes `HYDRO_STDLIB`, so a Hydro compatibility shim wins
  over the generic CPython `Lib` tree while unvendored modules still resolve
  from `HYDRO_STDLIB`. The root resolves relative to the executable for
  installed layouts and relative to the repository (`CARGO_MANIFEST_DIR`) at
  compile time for development builds. Both the compile-time resolver and
  `sys.path` use it.

### Added — 2026-10-27 process-wide module globals and GC roots

- Module globals are process-wide. The runtime global store is now a
  `LazyLock<RwLock<HashMap>>` instead of a thread-local map, so a thread that
  binds a module global makes it visible to every other thread, exactly like a
  shared CPython module dictionary; module attribute overrides and cached
  `globals()` views live in the same store, and the "any override" fast-path
  flag is an `AtomicBool`. Concurrent first `globals()` calls of one module
  still return one dict identity.
- The collector gained process-wide roots: `heap::add_global_root` appends to
  a static list that every local and shared collection marks. Stored module
  values therefore survive the exit of the thread that wrote them and are
  marked by a collection running on any thread. The list is cleared only by
  `hydro_runtime_init` (through `globals::reset`, which empties the store
  first); `reset` documents that only program start may call the runtime reset.
- Exception state, fibers, contextvars and the asyncio loop stay per-thread.
- Tests treat the store as shared: unit tests that reset or inspect it
  serialise on the heap-reset lock (which also blocks a parallel
  `hydro_runtime_init`), `abi` tests use a reentrant-per-thread session guard,
  and new tests cover two plain OS threads exchanging module globals, the
  modules appearing in `sys.modules`, and a heap-backed global surviving the
  writer thread's exit under repeated collections.

### Added — 2026-10-27 CPython set methods and comparisons

- Sets implement the full CPython method surface. `update(*others)` mutates in
  place over any number of iterables and returns `None`; `union`,
  `intersection` and `difference` are variadic and return new sets, with
  `intersection_update` and `difference_update` mutating; the
  `symmetric_difference`/`symmetric_difference_update` pair takes exactly one
  operand. `pop()` removes and returns one element (empty sets raise
  `KeyError: pop from an empty set`), and `copy`, `add`, `remove`, `discard`
  and `clear` keep their CPython behaviour. Every operand goes through the
  iterator protocol (ranges, strings, dict keys, generators), each element is
  checked for hashability as it is read, and `issubset`/`issuperset`/
  `isdisjoint` accept any iterable. `<`, `<=`, `>` and `>=` compare sets (and
  `dict_keys`/`dict_items` views) by inclusion, with non-set operands keeping
  the usual `TypeError`. All set methods are also available as bound method
  values.

### Added — 2026-10-27 PEP 560 `__mro_entries__` class bases

- Class creation accepts non-class bases with a `__mro_entries__` hook and
  calls it with the whole original bases tuple, flattening the returned
  iterable into the base list in order and validating that every produced item
  is a class. This is how `typing_extensions` spells `TypedDict`, `Protocol`
  and `NamedTuple` special forms, so `class Config(TypedDict, total=False)`
  now creates a class instead of raising `TypeError: class base of
  'Config' must be a class object or None, got 'instance'`. When a hook
  rewrites the bases, the class records the declared list in
  `__orig_bases__`, matching `types.get_original_bases`. A base without the
  hook still reports the precise `TypeError`, and a non-class hook result is
  rejected with a dedicated message. The single-base
  `hydro_class_new` path no longer rejects such values before the runtime can
  resolve them.

### Added — 2026-10-27 native `_socket` accelerator alias

- `import _socket` resolves to a real native module with the same surface as
  `socket`: the module-level functions (`socket`, `create_connection`,
  `gethostname`, `socketpair`, `getaddrinfo`, `gethostbyname`, `inet_pton`,
  `inet_ntop`), every option/protocol constant, and the class spellings
  `SocketType`, `error`, `gaierror` and `timeout`. Calls dispatch to the
  existing socket implementation and missing attributes still raise
  `AttributeError`, so pydantic's `getattr(_socket, "CAPI", None)` is `None`
  without a fabricated CAPI capsule. `SocketType` is the cached class `type()`
  reports for a socket, so `type(s) is _socket.SocketType`, `isinstance` and
  construction through the class all work; the exception names alias the
  tagged `OSError` class every socket failure raises.

### Added — 2026-10-27 `type.__dict__` and its `__annotations__` descriptor

- The `type` metaclass value exposes a real `__dict__` mapping instead of an
  `AttributeError`. Its namespace carries the class operations
  (`__new__`, `__call__`, `__subclasscheck__`, `__instancecheck__`, `__hash__`,
  `__repr__`, `__prepare__`, `__getattribute__`, `mro`) as their callable
  values, `__name__` as `"type"`, `__mro__` as a tuple of the native `type`
  and `object` classes, and `__annotations__` as a getset descriptor. The
  mapping is built once per run, so `type.__dict__ is type.__dict__` holds.
- The `type.__dict__["__annotations__"]` descriptor implements `__get__`
  (one owner argument or `(instance, owner)`) returning the owner class's own
  annotations dictionary, created empty on first access like CPython 3.10+,
  and raising `AttributeError` for a non-class owner instead of fabricating a
  value. `__set__(owner, mapping)` replaces the class's annotations.
  `type.__annotations__` itself is readable and assignable, so
  `annotationlib._BASE_GET_ANNOTATIONS` and pydantic's `_get_annotations`
  resolve class annotations without failing at import time.

### Added — 2026-10-27 PEP 562 module `__getattr__`/`__dir__`

- A compiled user module that defines module-level `__getattr__` now resolves
  missing attributes dynamically: `from module import name` for a name absent
  from the static export table binds a runtime module-attribute read, and the
  runtime module value checks the module globals first and then calls
  `__getattr__(name)`. A hook that raises `AttributeError` propagates it, and
  `dir(module)` calls a module-level `__dir__` and sorts its result. Pydantic's
  `_dynamic_imports` map behind `__getattr__` can now provide `BaseModel` and
  the rest of its dynamic surface. `from module import *` still copies only
  `__all__`/statically known names, and nested relative imports inside
  `__getattr__` keep working through the usual loader preloading rule.

### Added — 2026-10-27 module `__spec__` metadata

- Every compiled unit publishes CPython's module metadata: `__spec__` is a real
  `importlib.machinery.ModuleSpec` carrying the unit's dotted `name`, `parent`
  package, `origin` (its `__file__`), a real `SourceFileLoader` and, for a
  package, `submodule_search_locations`. `__loader__` is that spec's loader,
  `__package__` is its `parent` and `__file__` its origin, all mirrored into the
  runtime module globals so importers can read them. Pydantic's
  `__spec__.parent` accesses no longer fail with a missing `__spec__`, and an
  explicit assignment in the module body still overrides the injected value.
- `ModuleSpec.parent` follows CPython for top-level modules (the empty string),
  while native packages now report themselves as packages.

### Fixed — 2026-10-27 `super().__init__` starred operands

- `super().__init__(message, *args, since=...)` keeps the positional operands,
  the single trailing `*star`, the named keywords and the optional `**mapping`
  in the `$super_init` method call, so the runtime method binder flattens them
  before the base initializer binds its signature. The shape used by
  pydantic's `warnings.py` deprecation hierarchy no longer reports the generic
  "starred expressions are not supported" diagnostic; two starred operands or
  a positional operand after the star keep a precise call-site diagnostic
  because the method ABI has a single star slot.

### Added — 2026-10-27 first-class module values

- A module alias is an ordinary value: `import math`, `import helper` and
  `import ext as e` can be stored, returned, put in containers, passed to
  `getattr`/`hasattr` and compared with `is`. Native, compiled user and
  compiled extension modules all materialize through the runtime module
  registry, so repeated reads share the `sys.modules` identity.
- `hydro_module_value` returns the canonical `sys.modules` entry, and the new
  `hydro_extension_module_value` materializes an extension module value that
  keeps its shared-object path, so `getattr(pdc, 'build_info', None)` and a
  later `pdc.build_profile` resolve through the extension ABI.
- Nested native modules (`os.path`, `collections.abc`) are module values
  themselves rather than an unsupported expression.

### Added — 2026-10-27 type class methods and docstring-only stubs

- `type.__new__`, `type.__call__`, `type.__subclasscheck__`,
  `type.__instancecheck__`, `type.__hash__`, `type.mro`, `type.__repr__`,
  `type.__prepare__` and `type.__getattribute__` typecheck with their concrete
  result types (`bool`, `int`, `str`, `list`, `dict`, or dynamic for class
  construction). Metaclasses that assign `type.__instancecheck__` into their
  namespace get the callable attribute, and `type.__new__` allocates the class
  without re-entering the metaclass `__new__` that called it. Builtin type
  functions (`dict`, `int`, …) now normalize to their native class when used as
  a `type.__new__` base.
- The native `type` class carries those operations with CPython's binding, so
  `cls.mro()`, `cls.__subclasscheck__(sub)`, `cls.__instancecheck__(obj)` and
  `cls.__call__(...)` bind the class, while `class Meta(type)` and
  `super().__new__(...)` reach `type.__new__` as an unbound static method.
  `type.__new__` requires its metatype to derive from `type`, `type.__call__`
  requires a type receiver, `type.__hash__` is the generic `object.__hash__`,
  and the `__repr__`/`__getattribute__` slot wrappers report CPython's receiver
  errors.
- A function body that consists only of its docstring is a declared stub when
  it has a return annotation, like `...`/`pass`; typing protocols such as
  `typing_extensions.Reader.read` document their contract without a marker.
- Unannotated parameters are gradual: a call site narrows the slot for
  inference, but a conflicting body use (`len(parameters)`, `parameters < 'x'`)
  stays dynamic instead of reporting the caller's type as an error, and
  disagreeing call sites widen the parameter to `Any`. Annotated parameters
  keep their checks.

### Added — 2026-10-27 pydantic import surfaces (typing/contextlib/re)

- `typing.get_overloads`/`typing.clear_overloads` operate on a real
  `@overload` registry: stubs are keyed by `(__module__, __qualname__)`, kept
  alive as runtime roots, and discarded when the heap generation changes.
  `overload` also returns its callable (the existing identity behaviour), so
  the registry is the observable state.
- `typing.disjoint_base(cls)` is a real marker decorator that returns the
  class (non-classes raise `TypeError`), so `typing_extensions` takes it when
  present.
- `typing._ConcatenateGenericAlias` is callable as a module entry with the
  keyword-only `_typevar_types`/`_paramspec_tvars` metadata, while its module
  attribute stays the cached alias class (`isinstance`/`super` keep working).
- Classes defined inside module-level control flow no longer enter the static
  constructor tables (`class_inits`/`class_signatures`); their constructor
  calls bind at runtime, the same rule conditional functions already follow.
  This removes the false "unexpected keyword" diagnostic `typing_extensions`
  hit on its dead 3.9 `_ConcatenateGenericAlias` fallback.
- `contextlib.AbstractContextManager` and `AbstractAsyncContextManager` are
  real `abc.ABC` classes with CPython's concrete protocol bodies
  (`__enter__`/`__aenter__` return the manager, `__exit__`/`__aexit__` return
  `None`) and a structural `__subclasshook__`; `typing_extensions` obtains
  them as its `ContextManager`/`AsyncContextManager` origins.
- `re.search`/`re.match`/`re.fullmatch`/`re.findall` accept the third
  positional `flags` argument (`re.search(pat, text, re.I)`, pandas'
  spelling) and the module functions forward it to the regex builder instead
  of ignoring it.

### Fixed — 2026-10-27 dynamic call keyword binding

- A call on a callee that is only known at runtime (`f(x=1)` on a parameter,
  a module global without a static signature, a function or value exported by
  a user module, and any `*args`/`**kwargs` combination) keeps every keyword
  name. It lowers to `IndirectCall`/`CallKw`/`CallFull` instead of
  `DeferredCall`, whose runtime entry only raised, so a conditional class
  constructor such as `C(1, (2,), _typevar_types=...)` binds its keywords at
  runtime. Extension-module members called with keywords and
  coroutine/generator calls with a dynamic signature stay deferred: their
  runtime ABIs have no keyword slot.

### Added — 2026-10-27 `itertools.dropwhile`

- `itertools.dropwhile(predicate, iterable)` returns a list with the
  longest suffix that starts at the first element the predicate rejects. The
  predicate runs only while the prefix is being skipped, so the first rejected
  element and everything after it are emitted without further calls, matching
  the observable behaviour of CPython's lazy iterator once consumed.

### Added — 2026-10-27 class-body unpacking assignments

- A tuple/list unpacking assignment in a class body (`__add__, __radd__,
  __iadd__ = _numeric_methods(...)`, `head, (second, *rest) = value`) binds
  every name as a class attribute, so `numpy.mixins`-style method tables
  compile. The right-hand side is evaluated exactly once and before the class
  object is built; the elements bind left to right, including nested and
  starred targets, and later class attributes or methods read the unpacked
  names through the class namespace. The static class path parks the value in a
  hidden local, unpacks it into one local per name in declaration order and
  publishes those values; a dynamic class body (control flow, a class
  registered inside a function) stores each name through the runtime namespace
  dict.

### Added — 2026-10-27 chained class attributes and augmented slice assignment

- Chained assignment inside a class body (`c = coef = coefficients = coeffs`)
  binds every name as a class attribute. The right-hand side is evaluated
  exactly once and before the class object is built; the static class path
  parks every attribute value in source order (so a chained value runs once and
  parked reads still see earlier attributes), and a name that aliases an
  earlier method becomes a method entry for every target. Class bodies that
  store through an attribute or subscript target now execute
  against the runtime class namespace instead of being rejected, so
  `obj.attr = ...` and `d[key] = ...` work in a class body.
- Augmented slice assignment (`xs[a:b] += v`, `xs[::2] -= v`, …) lowers for
  lists, `bytearray`, `memoryview` and user objects. The sliced object, every
  bound and the right-hand side are evaluated once each, in Python's order
  (object, start, stop, step, right-hand side); the read slice is the left
  operand of the operator and the updated value is written back through
  `StmtKind::SetSlice`, so a step-1 list/bytearray slice splices any iterable
  and an extended slice keeps its length rule. `hydro_slice`/
  `hydro_slice_set` now pass a real `slice` object to a user instance's
  `__getitem__`/`__setitem__`, matching CPython's sequence protocol, while
  immutable `str`/`bytes`/`tuple` targets still raise `TypeError`.

### Fixed — 2026-10-27 gradual method dispatch and `dict.update`

- A missing builtin method on a value whose receiver is not written out
  literally is no longer a compile error: locals, parameters, closure cells,
  globals, subscripts, calls and other derived expressions keep the runtime's
  class resolution, so `isinstance`-narrowed values (`bytes.decode` on a
  variable inferred as `tuple`, `dict.items` on a variable inferred as `list`)
  type-check and a genuine miss raises `AttributeError` at runtime. Literal
  list/tuple/set/dict/str/bytes receivers still report
  `type '<type>' has no method '<name>'` statically.
- `dict.update` accepts any iterable of key/value pairs, not just a mapping:
  lists and tuples of two-element pairs copy with `dict`'s position and
  overwrite rules, and malformed elements raise CPython's
  `cannot convert dictionary update sequence element #N to a sequence` /
  `... has length N; 2 is required` errors.

### Added — 2026-10-27 `contextlib.closing` and `ExitStack`

- `contextlib.closing(thing)` is a native context manager: `__enter__`
  returns `thing`, `__exit__` calls `thing.close()` on both the normal and
  the exceptional path and reports `False`, so block exceptions propagate.
- `contextlib.ExitStack` registers context managers (`enter_context`),
  exit methods or plain callables (`push`) and arbitrary callbacks
  (`callback(callable, *args, **kwargs)`, keyword arguments included).
  Callbacks unwind last-in-first-out, the first truthy exit suppresses the
  block exception, and `close()` unwinds with `(None, None, None)`.
  `pop_all()` transfers the pending callbacks to a fresh stack, matching
  CPython 3.14.

### Added — 2026-10-27 complex literals

- `0j`, `1j`, `1.5j` and the folded binary forms (`1+2j`, `1-2.5j`) are real
  complex values instead of `HYD0002: complex literals are not supported in
  Phase 1`. Both components keep their exact binary64 value, including the
  sign of `-0j`, and parameter defaults accept them.
- The static type is the new `complex`: arithmetic with `int`, `bool`,
  `BigInt` and `float` operands (in either order) and unary `+`/`-` type
  checks and returns `complex`; floor division, modulo and ordering are
  rejected like CPython. Literal-only expressions fold at compile time, and
  variables use the runtime `complex` arithmetic for `+`, `-`, `*`, `/` and
  `**`. `repr`, equality, `type(x).__name__` and the `real`/`imag` attributes
  come from the runtime `complex` class.

### Fixed — 2026-10-27 assignments to `global`-declared names

- Every assignment target form now binds a name declared `global` through the
  runtime global table instead of failing with "assignment to unknown name":
  tuple/list unpacking (starred and nested targets included), `for` and
  `async for` targets, annotated and chained assignments, and assignment
  expressions. `(x := value)` with a `global` `x` stores the global and
  yields the value, including inside a generator expression.
- The stores keep Python's left-to-right order, so
  `global g; g, obj[g] = 1, 2` writes `g` before `obj[g]` is evaluated.
  `global` declarations never allocate a local slot, and a comprehension
  target that shares the name still binds the comprehension's own scope, as
  in CPython.

### Added — 2026-10-27 `range` subscripting and `set(iterable)`

- `range` objects are subscriptable: `r[i]` returns `r.start + i * r.step`
  with negative wrap and CPython's `IndexError: range object index out of
  range`; a non-integer index reports `range indices must be integers or
  slices, not <type>`. Statically, `r[i]` is an `int`, so
  `xr[-1]` on a range type-checks instead of failing with
  `'range' object is not subscriptable`.
- Slicing a range returns a new range, as in CPython:
  `range(10)[::-1] == range(9, -1, -1)`, `range(1, 10, 3)[1:] ==
  range(4, 10, 3)`, and an empty selection keeps the computed bounds
  (`range(0)[::-1] == range(-1, -1, -1)`). The static type is `range`.
- `set(x)`/`frozenset(x)` consume any iterable through the iterator
  protocol instead of only list/tuple/set/dict/str: ranges, bytes, iterators
  and generators work, so `set(range(n))` no longer raises
  "set() argument must be iterable". Sema accepts a statically known
  `range` argument for both constructors.

### Fixed — 2026-10-27 `int()`/`float()` argument typing

- `int(x)` and `float(x)` no longer reject a statically known argument type.
  CPython converts through `__int__`/`__index__`/`__float__`, which any object
  (including a subclass of a builtin) may implement, so a tuple/list/dict
  argument is only a possible runtime `TypeError`, not a compile-time error.
  This fixes NumPy's `_linalg.py` line `axis = int(axis)` inside an
  `isinstance`-narrowed branch, which Hydro rejected with "int() argument must
  be a string or a number, not tuple".
- The explicit-base form keeps its rule: `int(value, base)` requires a
  string-like first argument, so `int("10", 2)` type-checks while `int(10, 2)`
  is reported as `int() can't convert non-string with explicit base`, matching
  CPython's `TypeError`. Arity checking is unchanged.

### Fixed — 2026-10-27 Module `__doc__` exports

- `from module import __doc__` now resolves for user modules. Every imported
  unit publishes its docstring (or `None` without one) in the runtime global
  table and lists `__doc__` in its export table, so NumPy's
  `from ._array_utils_impl import __doc__` re-export idiom links instead of
  reporting a missing export. A module-level `from other import __doc__`
  replaces the module's own binding, exactly like CPython where the import
  statement runs after the docstring assignment, and a later explicit
  `__doc__ = ...` still wins.

### Added — 2026-10-27 PEP 695 generic classes

- `class C[T]:` (including `[T: Bound]`, `[*Ts]` and `[**P]`) is no longer
  rejected with `HYD0002: type parameters are not supported yet`. The
  parameter list is evaluated before the class header into real
  `TypeVar`/`TypeVarTuple`/`ParamSpec` values, and the parameters are in scope
  in the bases, the header keywords and the class body (annotations
  included) — the class body can read `T` directly — without leaking past the
  statement. A bound is evaluated in source order, so `class C[T, U: T]`
  works. The class statement and its setup form one `if True:` block, so a
  conditional or decorated class still executes as a single statement.
- The class publishes the runtime tuple as `__type_params__` (a real class
  attribute on the static path, a namespace entry on the runtime path, after
  the body has run like CPython).
- `C[int]` now returns a real `typing._GenericAlias` with `__origin__` = `C`
  and `__args__` = `(int,)` instead of collapsing to the class value;
  `__parameters__` is derived from the arguments (`C[int].__parameters__ ==
  ()`, `C[T].__parameters__ == (T,)`), and `repr`/`str`, `typing.get_origin`
  and `typing.get_args` agree with CPython. Non-generic classes keep their
  previous (tolerant) subscript behaviour.
- Class creation specializes a generic alias base to its origin, so
  `class D(C[int])` subclasses `C` instead of raising `TypeError`, and a
  subclass inherits its base's `__type_params__` like CPython's inherited
  `__class_getitem__`.
- Nested generic classes each scope and publish their own parameters, and
  class decorators are evaluated before the class statement and applied to
  the built class, as before.

### Added — 2026-10-27 PEP 688 `collections.abc.Buffer`

- `collections.abc.Buffer` is a real `abc.ABCMeta` class: `__buffer__` is
  abstract (`__abstractmethods__` reports it), `register` records working
  virtual subclasses, and `__subclasshook__` is present. `isinstance`/
  `issubclass` reproduce CPython's structural rule, so `bytes`, `bytearray`,
  `memoryview` and classes declaring `__buffer__` match without an explicit
  edge; the builtin type spellings (`issubclass(bytes, Buffer)`) are accepted
  too. Anything else stays a non-match, and calling the abstract body raises
  `NotImplementedError`.

### Fixed — 2026-10-27 Builtin generic subscription

- `tuple[int, ...]`, `list[str]`, `dict[str, int]`, `set[T]`, `frozenset[T]`
  and `type[T]` type-check and evaluate, instead of reporting
  `HYD0202: 'function' object is not subscriptable` (CPython serves these
  through `__class_getitem__`; NumPy's `type _Shape = tuple[int, ...]`
  needs it). The static result is dynamic and the subscript operands are
  unconstrained; the runtime builds a `_GenericAlias` carrying
  `__origin__`/`__args__` — read back by `typing.get_origin`/`get_args` —
  whose `repr`/`str` is `tuple[int, ...]`-style, nesting included. Any other
  builtin value (`print[int]`) still raises
  `TypeError: 'function' object is not subscriptable`, and non-generic
  `typing` placeholder classes keep their previous behaviour.

### Added — 2026-10-27 PEP 695 `type` alias statements

- `type X = expr` and `type X[T] = expr` are real bindings instead of an
  `HYD0002` rejection. Lowering evaluates the value through the runtime
  `typing._type_alias_new(name, value, type_params, module)` helper and stores
  a real `typing.TypeAliasType` instance in the current scope: a module global
  (mirrored into the runtime global table for importers), a function
  local/cell, or a dynamic class namespace.
- `typing.TypeAliasType` is now a real cached class with the CPython 3.14
  attribute surface (`__name__`, `__value__`, `__type_params__`,
  `__parameters__`, `__module__`), `repr(alias) == alias.__name__`, and
  `__getitem__` that builds a `_GenericAlias` (`Vector[int].__origin__` is the
  alias) while a non-generic alias raises `TypeError: Only generic type
  aliases are subscriptable`. Aliases are accepted as `types.UnionType`
  members, so
  `X | None` composes.
- Every type-parameter form lowers to its runtime object: `T` (with an
  optional `: bound` passed as the `TypeVar` keyword), `*Ts`
  (`TypeVarTuple`) and `**P` (`ParamSpec`). The parameters are scoped to the
  alias value through hidden locals, and `TypeVarTuple` is iterable
  (`Unpack[Ts]`) so `tuple[*Ts]` evaluates.
- The value is evaluated eagerly; Hydro has no lazy annotation scope, so an
  alias whose value cannot be computed when its statement runs reports the
  same diagnostic a plain expression would. Annotations still consume the
  alias name only as a hint, as before.

### Fixed — 2026-10-27 Stub function bodies accept return annotations

- A body that only declares a stub — `...`, optionally behind a docstring, or
  `pass` (an abstract placeholder) — no longer reports `HYD0104` for a missing
  return value when it carries a declared return type, so NumPy's typing
  protocols (`def __len__(self) -> int: ...`) type-check. The body still
  evaluates to `None`; the annotation states the contract its implementations
  honour. A real body without a `return`, a docstring alone, `...` mixed with
  other statements, and an unannotated stub used as a value still report the
  diagnostic.

### Added — 2026-10-27 `typing.TypeVar` type parameters

- `typing.TypeVar` is a real cached class: `TypeVar(name, *constraints, *,
  bound=None, covariant=False, contravariant=False, infer_variance=False,
  default=None, module=None)` allocates a fresh instance per call with
  `__name__`, `__constraints__` (a tuple), `__bound__`, the variance flags,
  `__default__` and `__module__` attributes and a `~name` representation.
  The `name` must be a string, `covariant`/`contravariant` together raise
  `ValueError: Bivariant types are not supported.`, and unknown keywords are
  rejected. Instances participate in `_collect_type_vars`, and the keyword
  surface is registered in the static spec so typed code such as NumPy's
  `TypeVar("_T_co", covariant=True)` compiles. This unblocks the NumPy
  imports that previously saw `TypeVar` return `None`.

### Added — 2026-10-27 `functools.cached_property` and `math.log2`

- `functools.cached_property` is a real non-data descriptor: `__get__` calls
  the wrapped getter once per instance and caches the result in the instance
  `__dict__` under the attribute name, class access returns the descriptor,
  `__set_name__` records the name (Hydro's frozen class namespaces have no
  creation hook, so a first access recovers the same name from the owner
  namespace), and the CPython `TypeError`s for a missing `__dict__`, an
  unnamed descriptor and the same descriptor under two names are preserved.
  `__doc__`/`__module__`/`__name__` mirror the getter's metadata. This
  unblocks NumPy's `_core/getlimits.py`.
- `math.log2` follows CPython: exact for powers of two, NaN and infinity
  propagate, and non-positive inputs raise `ValueError: math domain error`
  (`math.log`/`math.log10` share the path). `math.log1p`/`math.expm1` remain
  unimplemented.

### Fixed — 2026-10-27 `str.join` accepts every iterable

- The static signatures of `str.join` and `bytes.join` accept any iterable
  (list, tuple, set, dict, range, str, bytes, or a dynamic generator), matching
  CPython; previously only lists were accepted, so `''.join((*a, *b))` was
  rejected. The runtime already consumed the argument through the iterator ABI,
  so tuples and generators now work end to end, with per-item type errors
  unchanged.

### Added — 2026-10-27 `itertools.combinations`

- `itertools.combinations(iterable, r)` and
  `itertools.combinations_with_replacement(iterable, r)` materialise every
  length-`r` selection of the input positions as a list of tuples, in
  lexicographic order. `r == 0` yields one empty tuple, `r > n` yields nothing
  for `combinations`, and a negative `r` raises the CPython `ValueError`; the
  latter reuses positions and therefore accepts `r > n`. Both carry static
  signatures, so the `list` result propagates through type inference. This
  unblocks NumPy's `einsumfunc`, which imports `combinations`.

### Added — 2026-10-27 String padding methods

- `str.rjust`, `str.ljust` and `str.center` pad to a character (code point)
  width with an optional single-character `fillchar`, defaulting to a space;
  `str.zfill` pads with zeros after a leading sign. Widths no greater than the
  current length return the string unchanged, and the CPython `TypeError`
  wording covers non-integer widths, non-string fill characters and
  multi-character fills. All four methods carry static signatures, so their
  `str` results propagate through type inference.

### Added — 2026-10-27 Recursive nested functions

- A `def`/`async def`/`class` name that a nested closure reads is bound
  through a closure cell instead of a by-value local slot: the enclosing
  function allocates the cell at entry (unbound), the closure captures the
  cell itself, and the definition stores its value through it. Direct
  recursion, mutual recursion between sibling nested functions, recursion
  through an intermediate scope and recursion after the enclosing function
  returned all work; a decorated recursive function recurses through its
  decorators, and a definition inside a loop gets a fresh cell per
  iteration. Read-only captures keep by-value semantics. The "recursive
  nested functions are not supported" diagnostic is gone; a `def` under
  `global` still reports the missing local slot.

### Added — 2026-10-27 Lambda closures and dynamic module exports

- A lambda is a closure scope exactly like a nested `def`: names its body
  reads from the enclosing function become leading capture parameters, a
  binding the enclosing function rebinds arrives as a shared cell (so later
  writes are visible), defaults lower like function defaults, and nested
  lambdas pass bindings through intermediate scopes. A non-capturing lambda
  stays a plain function reference; a capturing one evaluates to a call of a
  synthetic binder that materialises the closure, because the IR creates
  closures with a statement while a lambda may appear in any expression
  position. The "lambda can only use its parameters" diagnostic is gone;
  module-level lambdas keep reading module globals through the global table.
- `from module import name` for a name the module does not define statically
  binds a runtime read of that module's global table when the module installs
  names at runtime (`globals()[...] = ...`, `vars().update(...)`). This is how
  NumPy's `arrayprint` imports the scalar types `numerictypes` builds through
  `globals()`. `from . import name` inside a dynamic package `__init__.py`
  binds the same way, package submodules inherit the rule, and ordinary
  modules keep the compile-time "does not export a function named" error.

### Added — 2026-10-27 NumPy-style slice subscripts

- A slice is a legal element of a tuple/list subscript index
  (`ary[:, 1]`, `ary[1, :]`, `ary[::2, ...]`): each `start:stop:step`
  element lowers to a real `slice` value built from the cached
  `builtins.slice` class, with `None` for every omitted bound. Direct
  `ary[start:stop:step]` keeps its native fast path, and slice syntax
  outside a subscript still reports `HYD0202`.
- Sema treats a tuple index that carries a slice as a dynamic key for
  list/str/bytes/tuple receivers, leaving the verdict to the runtime
  `__getitem__` or native sequence check instead of reporting a static
  integer-index diagnostic. User `__getitem__` methods receive the tuple
  with the slice objects in it.

### Added — 2026-10-27 pydantic/`typing_extensions` stdlib surface

- `operator.or_` (and `_operator.or_`) implements bitwise OR for integers and
  set union for sets through the shared binary-operator engine.
- `typing.get_type_hints(obj, globalns=None, localns=None,
  include_extras=False, *, format=None)` accepts the full CPython keyword set
  and reports the annotations Hydro actually stores: a function's assigned
  `__annotations__`, the MRO-merged class annotations, or a module's
  `__annotations__`; string hints resolve against the supplied scopes and are
  left as written when no scope exists. Non-annotation objects raise
  `TypeError`.
- `typing._get_defaults(func)` builds the name→default mapping from function
  parameter metadata (positional, positional-only and keyword-only defaults).
- `typing._ConcatenateGenericAlias(origin, args, *,
  _typevar_types=..., _paramspec_tvars=...)` is now a real constructor: it
  stores `__origin__`, `__args__`, both keyword-only metadata fields and
  derives `__parameters__`, so `Concatenate`, `get_origin`, `get_args` and
  `_is_param_expr` see a usable alias.
- `inspect.markcoroutinefunction(func)` marks a callable (including a bound
  method or `functools.partial` target) so `inspect.iscoroutinefunction`
  reports `True` without a code object; native callables without writable
  metadata raise a precise `AttributeError`.
- `sys._getframemodulename(depth=0)` reports `None` (no frame provenance is
  representable) and `sys._getframe(depth=0)` raises
  `ValueError: call stack is not deep enough` instead of fabricating frames;
  non-integer depths raise CPython's `TypeError`.
- `asyncio.coroutines` is a registered native submodule exposing the stable
  `_is_coroutine` identity sentinel, and nested native modules resolve through
  their parent package attribute (`asyncio.coroutines`).

### Added — 2026-10-27 `math.prod`

- `math.prod(iterable, *, start=1)` multiplies every element through the
  number protocol: tagged ints stay exact and promote to `BigInt`, a float
  operand promotes the running product, sequences repeat by integer factors,
  and `start` is keyword-only. Empty iterables return `start`; generators,
  lists, tuples, ranges and other iterables are consumed lazily, and
  non-iterables/non-multiplicable operands raise CPython-compatible
  `TypeError`s.

### Added — 2026-10-26 general starred expressions

- Starred unpacking targets now work at every sequence level
  (`(a, *b), (*c, d) = value`, `for (a, *b), c in ...`), each level allowing
  exactly one star; the starred target binds a fresh list of the remaining
  elements through `hydro_unpack_star`.
- Tuple and set displays expand starred iterables (`(a, *xs)`, `{a, *xs}`)
  in source order through the tuple/list/set constructors, matching the
  existing list-display concatenation. A statically known non-iterable
  operand is a compile-time diagnostic.

### Added — 2026-10-26 ASCII and Latin-1 codecs

- `_codecs.encode`/`_codecs.decode` and the stateless `ascii_encode`/
  `ascii_decode`/`latin_1_encode`/`latin_1_decode` entries implement real
  ASCII and Latin-1 (ISO-8859-1) conversions with CPython's
  `UnicodeEncodeError`/`UnicodeDecodeError`, the `ignore`/`replace` handlers
  and alias resolution (`us-ascii`, `iso-8859-1`, `latin1`, `latin_1`).
  Latin-1 decoding maps every byte and cannot fail.
- `_codecs.lookup` answers `utf-8`, `ascii` and `latin-1` (and their aliases)
  with real `(encode, decode, None, None)` entries; unknown names stay
  `LookupError`.
- `str.encode`, `bytes(str, encoding[, errors])` (three arguments are now
  accepted by sema and codegen), `bytearray(str, encoding, errors)` and
  `bytes.decode` route through the shared codec engine; `bytes.decode` raises
  `UnicodeDecodeError` instead of a bare `ValueError` for malformed input.

### Added — 2026-10-26 linecache/importlib filesystem surface

- `os.stat(path, *, dir_fd=None, follow_symlinks=True)` returns a real
  `os.stat_result`-shaped namespace (`st_mode`, `st_ino`, `st_dev`,
  `st_nlink`, `st_uid`, `st_gid`, `st_size`, `st_atime`/`st_mtime`/`st_ctime`
  plus their exact `st_*_ns` integer aliases, and the Unix `st_rdev`/
  `st_blksize`/`st_blocks`), follows symlinks by default and raises the
  matching `OSError` subclass with CPython wording.
- `os.path.isabs`, `sys.path_importer_cache` (a stable, mutable real dict) and
  `importlib.util.decode_source` (UTF-8 BOM, `coding[:=]` cookie on the first
  two lines, universal newlines, `SyntaxError` for unknown codecs,
  `UnicodeDecodeError` for invalid data).

### Added — 2026-10-26 pydantic/annotationlib type surface

- Real `types.UnionType` (native union values, `UnionType[A, B]`, `A | B`
  for class/None/union/function operands, `__args__`, `repr`),
  `types.FunctionType` (the cached `function` class for identity/`isinstance`
  plus construction from a Hydro function value; code objects and
  argdefs/closure rebinding raise a tagged `NotImplementedError`), and builtin
  `complex`/`slice` class values with parseable complex numbers and
  `slice.indices`.
- `ast.TemplateStr`/`ast.Interpolation` nodes and t-string `unparse` support
  (PEP 750 shapes produced by `annotationlib._template_to_ast_literal`).

### Added — 2026-10-26 package-prerequisite slice

- Installed real CPython 3.14 NumPy 2.5, pandas 3.1, pydantic 2.14 and
  pydantic-core 2.50 wheels through `tea install`.
- Added module-global views (`globals`, `locals`, `vars`, `dir`,
  `builtins.__dict__`), dynamic module-global writes, class-body runtime
  namespaces (`del`/control flow), literal `eval`, and explicit
  eval/exec/compile gaps.
- Exported CPython builtin type data symbols (`PyLong_Type`, `PyType_Type`,
  `PyUnicode_Type`, …), getset/member/number/sequence/mapping/iter/
  richcompare slots, multiple-base C3, module/import/sys APIs, unicode/long
  writers, allocators and mutexes; added real `PyNumber_Negative` scalar
  fallback.
- Real `.so` inventory recorded: NumPy needs 227 missing symbols,
  pydantic-core 112, sampled pandas libs at least 124. Import remains
  blocked by language and runtime semantics before those C calls.

### Added — 2026-10-26 four-scope checkpoint

- Import/module registry: `sys.path`/`sys.modules`/`sys.builtin_module_names`,
  stable module values, namespace packages, `HYDRO_STDLIB`, star imports and
  literal `__all__`; `importlib.import_module` consults the registry.
- Full CPython 3.14 exception taxonomy with parent-chain matching,
  exception attributes, `isinstance`/`issubclass`, and user-exception
  instance identity (methods, attributes, re-raise).
- Core shims: native `builtins`, `_imp`, `_opcode`, `_collections`,
  `_codecs`, `_string`, `_weakref` (real callbacks), `warnings`, `marshal`,
  `_tokenize`, `_collections_abc`, `gc`, `atexit`, `site`.
- Vendored `hydro-python-parser` fork: PEP 701 f-strings and PEP 750
  t-strings with real `Template`/`Interpolation` runtime values.
- P4-02 surface: general decorators, positional-only parameters, combined
  `*args`/`**kwargs`, `match`, `except*` syntax, classmethod/staticmethod/
  property descriptors, bytearray/memoryview, live dict views, descriptors,
  C3 multiple inheritance, metaclasses and general `super()`.
- Full-ABI foundation: CPython-compatible object/type headers, refcounts,
  vectorcall/FASTCALL, full buffer protocol, GIL emulation, GC tracking,
  `PyArg_ParseTupleAndKeywords`, constants and exception symbols.
- Tea `install` command with atomic wheel extraction, tag validation and
  extension import through the existing loader.

**Still open:** dynamic import of source, `compile`/`eval`/`globals`/`locals`/
`vars`, class-body `del`, `builtins.__dict__`, `ast.parse/unparse`,
`except*` grouping, NumPy/pydantic ABI compatibility, and full stdlib/
ecosystem parity.

As of 2026-10-26 the full suite is green (`scripts/verify.sh` ALL GREEN;
current test count and breakdown in [`AGENTS.md`](AGENTS.md#current-state)).
P2 is complete: precise shadow-stack roots, the size-classed payload
allocator, async generators/TaskGroup, the standard-library core plus
TLS/UDP/non-blocking networking, argparse/pytest, the IR interpreter/REPL,
and the fuzz/shutdown gate are in place. The official CPython suite still has
one real pass (`test_errno.py`); the first abi3 extension slice runs under JIT
and AOT without `libpython`. Full P7 stdlib parity, the C API/ABI and
ecosystem work remain open. `benchmarks/bench_all.py --only hydro` now renders
the rich report at the **default** GC threshold.

### Changed

- **Project split into Hydro + Tea.** This repository is now the Hydro
  runtime/compiler monorepo. The user-facing toolchain, E2E/AOT/pytest/REPL
  tests and packaging live in the separate **Tea** repository. The former
  `pyx` ABI prefix is now `hydro_` (`hydro_run`, `hydro_main`, `hydro_*`
  runtime symbols), environment variables are `HYDRO_*`, caches are
  `.hydro/`, and the Python-facing implementation name is `Hydro`. CLI
  commands use `tea`; `tea run` is uv compatibility mode, `tea infuse` runs
  the Hydro JIT, `tea steep` records PGO flavors, and `tea brew`/`tea build`
  emits AOT binaries (optionally `--flavor`).
- **Profile-guided flavor support (Hydro side):** new
  `hydro_codegen::CodegenOptions`/`run_jit_with_options`/
  `compile_object_with_options`, `hydro_profile_hit/reset/dump` ABI, and
  hot-function ordering for AOT builds. Default codegen output is unchanged.

### Added

- **Size-classed payload allocator (P2-05):** `HydroObj` is a 16-byte header with
  a typed payload pointer; 18 payload size classes, per-class slabs/free lists,
  exact large-object fallback, 16-byte alignment, cross-class absorb/clear and
  per-class/peak-byte statistics. Typed `ObjDataRef`/`ObjDataMut` views and
  kind-dispatched drop replace the single inline enum cell. Tests cover class
  selection, alignment, reuse, large objects, mixed reclamation and bounded
  RSS.
- **Parallel fuzz and shutdown gate (P2-20f):** libFuzzer plus stable
  fallback targets for frontend/codegen and runtime/GC, a bounded CI smoke
  script, and `scripts/fuzz-parallel.sh` to soak every core with independent
  seeds. Unreachable started processes, pools and multiprocessing queue
  endpoints now clean themselves up through bounded Drop hooks;
  `tests/shutdown.rs` verifies child-free shutdown through `/proc`. The fuzz
  campaign found and fixed recursive cyclic-container repr, unrooted
  `splitlines`/`list.extend(generator)` builders and instance `__dict__`
  construction.
- **Persistent REPL and `-c`/`-i` (P2-14):** `tea repl` buffers incomplete
  blocks to a blank line, echoes the trailing expression, stores `_`, keeps
  imports initialized once, continues after exceptions, and flushes
  source-bound module names into the session global table. `tea -c` and
  `tea -i` share the same interpreter session without resetting the heap.
- **pytest-compatible runner (P2-13):** `tea pytest [paths...]` discovers
  `test_*.py`/`*_test.py` files and runs each in an isolated child process,
  aggregating results with exit codes 0 (pass), 1 (failure), 2
  (collection/internal) and 5 (no tests). The native `pytest` module supplies
  `raises` (real `with` suppression, `match=`, `.value`/`.type`), `approx`,
  `fail`, `skip`, `xfail`, `fixture` and `mark.*` identities. Test modules use
  `@pytest.fixture` (function and module scope, `yield` teardown), ancestor
  `conftest.py` fixtures, compile-time `parametrize` expansion, skip/skipif/
  xfail markers, and pytest assertion messages (the statement source text).
  `Test*` classes with `test*` methods are collected through a runtime class
  registry. `-q`, `-x`, `--maxfail`, `-k` and `--json` are supported;
  `tea test` keeps its existing exit-status contract.
- **argparse and `SystemExit` (P2-13):** `sys.exit()` now raises a catchable
  `SystemExit` instead of terminating the process; uncaught it prints no
  traceback and uses the stored code (`None`/`0` → 0, integers masked to one
  byte, strings → stderr plus 1). `argparse` gained the constructor
  parameters, all standard actions, `nargs` (`None`/`?`/`*`/`+`/`N`),
  argument and mutually exclusive groups, subparsers, `set_defaults`,
  `parse_known_args`, the scanner (`--opt=value`, short clusters, `--`,
  abbreviations, negative numbers), CPython-style help/usage rendering and
  the `Namespace`/formatter/`SUPPRESS`/`FileType`/`Action` exports. Parse
  errors raise `SystemExit(2)`; `-h`/`--version` raise `SystemExit(0)`.
- **IR tree-walk interpreter (P2-14):** `tea infuse --interpret <file.py>` runs
  the typed IR without Cranelift through the new `hydro-interp` crate. It shares
  the runtime value model and ABI operators, executes module initializers
  once, covers every `ExprKind`/`StmtKind` (evaluation order, loops/`else`,
  `try`/`except`/`else`/`finally` with bare and chained raise, classes,
  closures/cells, comprehensions, unpacking, slices, generators and async via
  runtime fibers), and registers precise GC roots for every frame and
  temporary. IR functions materialise as runtime host function values, so
  native callbacks (`sorted(key=...)`, `threading.Thread` targets,
  `functools.partial`) and class/method dispatch re-enter the interpreter.
- **Async generators, tasks and `TaskGroup` (P2-12):** `async def` with
  `yield` creates a lazy async generator with the real
  `__aiter__`/`__anext__`/`asend`/`athrow`/`aclose` protocol and
  `StopAsyncIteration` completion; `async for`, `async with` and async
  comprehensions use it. `asyncio` keeps a persistent thread-local loop whose
  scheduled tasks are a heap persistent root, adds `create_task`/
  `current_task` and task methods (`cancel`/`done`/`cancelled`/`result`/
  `exception`), delivers `CancelledError` at suspension resume and cancels
  leftover tasks at `run` shutdown. `asyncio.TaskGroup` joins its tasks,
  cancels siblings on the first failure and on a raising body, and propagates
  the first error (no `ExceptionGroup`). Built-in exception classes now
  construct instances (`ValueError('x')`) and `type(e)` returns the same
  cached class object that the exception name resolves to.
- **Precise GC roots (P2-06/P2-07):** generated frames and caller-owned value
  arrays are registered in a shadow-stack registry (`hydro_gc_frame_push`/
  `hydro_gc_scope_push`), published at safepoint/blocking slow paths and marked
  exactly by the collector; their byte extents are excluded from conservative
  stack scans. `HYDRO_GC_PRECISE=1` selects strict mode, which disables
  conservative stack/register scanning entirely. Persistent root slots cover
  long-lived Rust-side owners (asyncio loop tasks), and `GcStats`/`tea gc`
  report the mode plus the precise frame count.
- **Math intrinsic fast path:** `math.floor(math.sqrt(int))` lowers to an
  unboxed Cranelift f64 `sqrt`/floor with a runtime fallback for negatives and
  non-integers, removing one heap `float` per iteration and both native-module
  dispatches. `math.sqrt(int)` also avoids dispatch on the fast path.
- **Generator `sum` fast path:** `sum(generator)` drives the generator fiber
  directly instead of allocating/wrapping an iterator and re-checking the
  fiber kind/output pointer per yield. Errors, exhaustion, `start` values and
  `send(None)` semantics are unchanged.
- **Linear string accumulators:** a loop that only appends to a string local
  (`s = ""` ... `s += x` / `s = s + x`) now lowers to a mutable runtime string
  builder instead of copying the whole prefix per iteration, which removes the
  O(n²) growth of the `string_concat` benchmark pattern. The frontend applies
  the rewrite only after proving the local is a pure accumulator (seeded with
  a `str`, appended unconditionally at the top level of the loop body, never
  read, aliased, captured or deleted inside the loop, and read after it);
  everything else keeps the generic `hydro_binop` path, so aliasing, conditional
  appends, closure captures, early returns, module globals observed by other
  functions and non-`str` operands behave exactly as before (non-string
  operands still raise the same `TypeError`). The builder is GC-traced, is
  created right after the seed and finished right after the loop, so an empty
  loop yields the seed and `break` yields the partial text. ABI additions:
  `hydro_str_builder_new/append/finish` (registered for JIT and exported for
  AOT).
- **Mutable closures and `nonlocal`:** locals captured and mutated by a
  nested function now live in traced heap cells (`hydro_cell_new/get/set`,
  registered for JIT and exported for AOT), so outer mutations and
  `nonlocal` writes are shared between the enclosing function and every
  closure. Read-only captures keep by-value semantics; loop bodies create
  a fresh cell per iteration for mutated cells. `nonlocal name` resolves to
  the nearest enclosing binding and reports a stable diagnostic when the
  binding is missing or conflicts with `global`. ABI additions:
  `hydro_cell_new/get/set`.
- **Dependency-free fuzz smoke tests:** `crates/hydro-frontend/tests/fuzz_smoke.rs`
  drives random token soup, random Unicode, mutations of a valid program and a
  pathological corpus through `check_source`, asserting the public contract
  (no panic, non-empty diagnostics with the requested filename).
  `crates/hydro-runtime/tests/fuzz_smoke.rs` drives random ABI operation
  sequences (containers, operators, methods, iteration, unpacking, raising)
  built only from ABI values, asserting every pending exception exposes a
  tag/value and clears. Both use a fixed-seed SplitMix64 and stay under the
  2 s budget; no new dependencies.
- **Reproducible-build contract:** `docs/REPRODUCIBLE.md` records the AOT
  inputs (source bytes, source-name spelling, runtime archive, `CC`, linker),
  the same-host determinism evidence, and the open cross-host/path
  normalization items. `scripts/repro_check.sh` compiles one source four times
  (two uncached output paths, cached link plus cache hit), compares sha256 sums
  and runtime behavior, and runs in `release.yml` before packaging. The source
  path spelling is part of the contract: relative and absolute builds differ
  only in the embedded source name.
- **CI threshold policy test:** `scripts/test_check_benchmarks.py` now checks
  that `ci.yml` runs `check_benchmarks.py --check` exactly once with
  `continue-on-error: true`, that the harness self-tests are blocking, and that
  `--check` reports the same regression as the default mode. `benchmarks/HYD.md`
  no longer claims the gate is absent from CI.
- **Lazy generator expressions:** `(e for ...)` no longer builds an eager
  list. The frontend synthesizes a generator function whose hidden first
  parameter is the outermost iterable (evaluated when the generator is
  created) plus one parameter per captured enclosing local, and codegen calls
  it through the existing fiber ABI. Every later clause, filter and the
  element run only on resume, so `next`/`for`/`sum`/`list` consume a single
  pass, exhaustion raises `StopIteration`, and body exceptions propagate on
  resume. List/set/dict comprehensions stay eager. Assignment expressions
  inside a generator expression are rejected (their target would have to bind
  in the enclosing frame). Tests cover laziness/partial consumption, captures,
  tuple targets, multiple clauses/filters, exceptions, and JIT+AOT.
- **Implicit exception context:** a `raise` inside an active handler now
  records `__context__` and renders "During handling of the above exception,
  another exception occurred:" with deepest-first tracebacks; `__cause__`
  still wins, and `__suppress_context__`/`raise ... from None` suppress the
  implicit chain. Unit tests cover chain rendering and suppression.
- **CLI feedback and diagnostic spans:** global/per-command
  `--verbose`/`--quiet` (conflict exits 2), phase timings and cache decisions
  for `run`/`build`, multi-character semantic spans
  (`sema::simple_expr_end`), and ICE classification tests; the diagnostic
  catalog is `docs/DIAGNOSTICS.md`.
- **Native `html` and `contextlib` shims:** `html.escape`/`unescape` and
  `contextlib.suppress` (+ the internal suppress enter/exit) are importable,
  advancing the import matrix to 60/297.
- **BigInt serialization:** HYD1 stores a sign byte plus big-endian magnitude
  and normalizes a canonical small payload back to the tagged integer;
  containers, pickle and process queues round-trip arbitrary-precision ints.
- **Deterministic container/GC property tests:** `hydro-runtime/tests/container_properties.rs`
  and `gc_properties.rs` drive list/dict/set/tuple and allocation/collection
  sequences with a dependency-free SplitMix64 generator and compare against
  Rust models. The GC tests cover randomized churn, nested reachable graphs,
  collection invariants and cycle reclamation without exact-count assertions.
- **Benchmark tooling:** `scripts/bench_hyperfine.sh` wraps the existing
  `bench_*.py` harnesses in hyperfine with JSON output validation and clean
  skip/error behavior; `benchmarks/compare_engines.py` compares loop/startup
  under CPython/Hydro/PyPy/Go and reports missing engines as skipped. The
  threshold gate gained an explicit `--check` mode, deterministic
  `scripts/test_check_benchmarks.py` tests, and a non-blocking CI report;
  enforcement stays local/release-only (P5-01c/Q-06).
- **Tag-driven releases:** `.github/workflows/release.yml` tests the tagged
  workspace, builds with `--locked`, packages/checksums/smoke-tests the Linux
  x64 JIT and AOT artifact (binary plus runtime archive) and publishes it
  without repository secrets.
- **Arbitrary-precision integers:** Python `int` now uses a tagged i64 fast
  path with automatic exact promotion to a heap `BigInt` (`num-bigint`).
  New IR/type `Type::BigInt`, `Const::BigInt`, ABI
  `hydro_bigint_from_str`, checked tagged-int fast paths with Heap-tag guards,
  exact mixed arithmetic (`+ - * // % **`, bitwise/shifts, comparisons,
  divmod), `int()` parsing, formatting, JSON and dict/set key equivalence.
  Typed `Int` loops keep the inline fast path; only genuinely big operands
  take the heap path.
- **Cranelift release tuning:** `opt_level=speed` and alias analysis are
  explicit; the IR verifier is debug-only. The JIT keeps
  `is_pic=false`; AOT stays PIC and external libcalls non-colocated for
  correctness.
- **GC address-index optimization:** the local collector's address set now
  uses a deterministic non-cryptographic SplitMix64 hasher instead of SipHash,
  and sweep rebuilds the set in place with reused capacity instead of
  allocating a fresh HashSet and shrinking both registries every collection.
  A 300k-short-lived-list AOT workload drops from 44.95 ms to 40.91 ms median
  (≈9%), with unchanged output and GC semantics; two GC unit tests cover the
  address-set invariant and shrink policy.
- **Full benchmark harness under Hydro:** generator expressions now wrap their
  eager list in an iterator (so `next()`/single-pass use work), `*` call and
  display operands accept arbitrary iterables, and `str`/`bytes.join` accept
  iterators. `bench_all.py` without `--only` completes under Hydro.
- **Runtime dispatch and rich report slice:** bound `Match` methods,
  user `__getitem__` dispatch, native `threading.Thread` subclass bases
  with `start`/`join`/`is_alive`, zero-argument `super().__init__(...)` dispatch to the direct base,
  `dict.setdefault`, `str.format` named fields, JSON dumps keyword
  compatibility (`skipkeys`/`check_circular`/`allow_nan`/`default`/`cls`),
  native `html.escape`/`unescape`, a Unicode `CellTable` placeholder that
  keeps rich's width search valid, `subprocess` path-like `cwd`, and a
  declaration-only nested-module preload/reorder pass. `bench_all.py
  --only hydro` now renders the complete rich report; a native
  `rich.status.Status` shim covers the progress context manager.
- **`for ... else` / `while ... else`:** a loop `else` clause now lowers to
  the new `else_body` on `StmtKind::ForRange`/`StmtKind::ForEach`/
  `StmtKind::While` and runs only when the loop exhausts normally: `break`,
  `return` and exceptions skip it while `continue` does not. The clause is
  emitted outside the loop, so `break`/`continue` inside it bind to an
  enclosing loop (and remain "outside a loop" diagnostics at module level),
  and an exception in the body still runs the enclosing `finally` without
  running `else`. Loops without `else` keep their previous code shape, and
  `while False: ... else: ...` keeps only the else body.
- **Fixed:** an exception raised while an imported module body initializes now
  stops the program with the original traceback instead of letting a later
  module or the entry body overwrite the pending error.

- **`del`, loop `else`, console probes and dataclass fields:** `del` removes
  locals/globals, instance attributes, list/dict items and list slices,
  evaluating targets left to right; local deletion clears the slot to
  `None` (documented limitation). `for`/`while` `else` clauses run only on
  normal exhaustion. `...` lowers to `None`, `input()` reads a line,
  `get_ipython()` reports a non-Jupyter shell, and `NameError`/`SystemExit`
  are catchable tags. `dataclasses.field(default=..., default_factory=...)`
  synthesizes defaults, `replace()` copies instances, and keyword
  construction binds by field name. Native `typing` aliases are empty
  classes and classes are subscriptable, so module-level aliases such as
  `Span = Tuple[int, int]` evaluate. `os.PathLike`/`devnull`/`open`/`dup2`/
  `get_terminal_size`, `sys.stdin`/`stdout`/`stderr` and
  `threading.local` are available; imported-module initializer exceptions
  now stop the program with the original error.

- **Runtime dispatch and rich report rendering:** generated function values
  now carry full parameter metadata (names, kinds, definition-time defaults)
  and a uniform full-argv trampoline; `CallKw`/`hydro_call_kw`,
  `ClassCall`/`hydro_instance_new`, `hydro_bind_class_kwargs`, bound native/user
  methods, classmethod `cls(...)`, imported class constructors and deferred
  imports are dispatched at runtime. User classes gain `__call__`, `__str__`,
  `__repr__`, `__len__`, `__contains__`, `__dict__`, `__new__`, operator
  dunders, keyword-only defaults and 1 MiB generator/coroutine stacks.
  Nested imports of import-free site-packages modules are linked; CPython
  regex bracket/lookaround forms are normalized (lookarounds are dropped),
  callable `re.sub`, `Match` character offsets, `str.rsplit`/`partition`,
  `argparse nargs='+'`, `contextlib.suppress` and io base classes are
  available. Container builders and wrapper argument buffers are rooted
  across GC allocation. With a raised GC threshold the official rich
  console/table/panel/rule report renders; `bench_all.py` remains blocked at
  `rich.status`/`Live`.

- **Package/site-packages loader and official `rich` source:** `check_file`
  now resolves packages (`__init__.py`), dotted names, submodules and
  relative imports, in this order: sibling files, the package-chain root,
  `HYDRO_SITE_PACKAGES`, the `VIRTUAL_ENV`/`CONDA_PREFIX` site-packages trees
  and `PYTHONPATH`. Every unit loads once per canonical path; imported
  module bodies run once as initializers, and nested imports remain deferred
  until the enclosing code runs. A native `rich` implementation is no longer
  shipped: the official pure-Python `rich` distribution resolves through
  this loader. `benchmarks/bench_all.py` still does not run under Hydro; the
  console-compatibility surface (`dataclasses.field`, `os.PathLike`,
  ellipsis, `del`, `get_ipython`, `sys.stdin`/`__stdin__`/`__stdout__`/
  `__stderr__`, `os.get_terminal_size`/`open`/`dup2`, `SystemExit`,
  `input()`, `threading.local`, subscriptable `typing` aliases) is
  implemented, and `rich/console.py` compiles. Native bound-method values
  and dynamic `*args`/`**kwargs` calls are the next observed blockers.
- **List slice assignment:** `xs[start:stop:step] = value` lowers to the new
  `StmtKind::SetSlice` (omitted bounds are `Const::None`) and the
  `hydro_slice_set` ABI. Python's evaluation order is preserved (right-hand
  side first, then the target expression, then the bounds in source order).
  A `step` of 1 splices any iterable into the list (growing, shrinking or
  inserting); extended slices replace the visited positions and raise
  `ValueError` on a length mismatch. Bounds follow `slice.indices`, the
  right-hand side is materialised before mutation (so `xs[:] = xs` works),
  and inserted edges publish GC insertion barriers while the list is locked.
  Immutable `str`/`bytes`/`tuple` targets raise `TypeError` (statically for
  known types), a dict target reports `unhashable type: 'slice'`, and
  augmented slice assignment (`xs[a:b] += v`) remains a clear diagnostic.
  `examples/slices.py` and the runtime/frontend/codegen suites cover head,
  middle, tail, empty and full slices, negative bounds, extended steps,
  length errors, non-list targets and evaluation order.
- **`ord`/`chr`, assignment expressions and chained comparisons:**
  `ord(character)` returns the Unicode scalar value of a one-character `str`
  (`TypeError` for any other length or a non-`str`) and `chr(codepoint)`
  returns the one-character `str` for an integer in `0..=0x10FFFF`
  (`TypeError` for a non-integer, `ValueError` for an out-of-range or
  surrogate code point, which Hydro's UTF-8 strings cannot represent). Direct
  calls use the new ABI entries `hydro_ord`/`hydro_chr`, so they allocate nothing.
  `(name := value)` lowers to the new `ExprKind::NamedExpr`, which stores the
  value in the enclosing function's local and yields it; a walrus inside a
  comprehension binds the enclosing scope (rebinding the iteration variable
  is rejected), and a name bound only by a walrus is not part of the
  statement-target pre-pass, so reads before it or captures of it from
  earlier nested functions stay unresolved (documented limitation). `a < b <
  c` lowers to a short-circuit `And` of pairwise comparisons; every middle
  operand is evaluated exactly once through a hidden `$cmpN` local, for
  arbitrary chain length and every comparison operator.
- **Shared `rich/style.py` surface:** `random.getrandbits(k)` (SplitMix64,
  `0 <= k <= 60`), `hash(value)` (`hydro_hash`; dict-key hash, unhashable
  values raise `TypeError`), unary `~` on `int`/`bool` (`UnOp::Invert`,
  `hydro_unop` code 3), the reserved `NotImplemented` singleton constant,
  native `sys.stdout`/`sys.stderr` streams (`write`, `flush`, `isatty`), and
  user-class exception handlers: `raise module.Class(...)` and non-builtin
  `except` targets (including dotted and imported classes) use the existing
  `RuntimeError` fallback, documented as approximate. Non-literal parameter
  defaults (`color_system=ColorSystem.TRUECOLOR`) now compile with `None`
  metadata instead of being rejected.
- **`assert`, `re` flags and the `@rich_repr` class decorator:**
  `assert test[, msg]` lowers to a new `StmtKind::Assert`; codegen branches on
  the test and evaluates `msg` only on failure, raising `AssertionError`
  (tag 14, catchable by `except Exception`). `re` exposes the `RegexFlag`
  members (`VERBOSE`/`X`, `IGNORECASE`/`I`, `MULTILINE`/`M`, `DOTALL`/`S`,
  `ASCII`/`A`, `UNICODE`/`U`, `TEMPLATE`, `LOCALE`, `DEBUG`, `NOFLAG`) as
  ints with CPython's values, `re.compile(pattern, flags=0)` forwards the
  bits it honours to the regex builder, and a compiled pattern keeps them
  for every method call (plus a `.flags` attribute). `@rich_repr`
  (`rich.repr.rich_repr`) is accepted as a no-op class decorator, like
  `@dataclass`: the class keeps the methods it declares and only the
  generated `__repr__` is absent.
- **`tuple`/`hasattr`, starred unpack targets, user-class raises and
  `functools.partial` keywords:** `tuple()`/`tuple(iterable)` build a tuple
  (new ABI `hydro_tuple_from`) and `hasattr(obj, name)` reports attribute
  existence, swallowing only `AttributeError` (`hydro_hasattr`). `a, *rest, b
  = value` binds a fresh list of the middle elements through
  `hydro_unpack_star`; one star is allowed and nested or duplicated stars are
  compile errors. `raise ReprError("msg")` for a class declared in the unit
  lowers to `RuntimeError("ReprError: msg")` (cause preserved, message
  `str()`-rendered); `except ReprError` now matches that `RuntimeError` tag
  (approximate; see the shared style surface entry). Generator
  functions carry their positional parameter names (`hydro_function_params`),
  so `functools.partial(f, kw=value)` forwards keyword names through the new
  `hydro_module_call_kw` ABI and binds them by parameter name when the partial
  is called; targets without names raise `TypeError` instead of dropping the
  keywords.
- **`repr`, general starred calls and bitwise operators:** `repr(value)`
  returns the runtime's Python representation (`hydro_to_repr`); a general
  call with one starred positional operand (`f(a, *items)`) lowers to
  `IndirectCall { star }` and runs through the new ABI
  `hydro_call_star(fn, argc, argv, star)`, which flattens a list/tuple and
  raises `TypeError` otherwise (method calls keep `hydro_method_star`);
  `&`, `|`, `^`, `<<` and `>>` are compiled (`BinOp` codes 17–21) with
  Python int/bool semantics, `TypeError` for other operands and
  `ValueError`/`OverflowError` for negative or out-of-range shifts.
- **Exception classes as values:** built-in exception names (`BaseException`,
  `Exception`, `ValueError`, `TypeError`, `RuntimeError`, `OSError`,
  `FileNotFoundError`, `AssertionError`, `GeneratorExit`, ...) are first-class
  class objects, so `class E(Exception):` and `class F(E):` work, and
  `E.__name__`, inheritance, instantiation and `isinstance` behave like any
  user class. The names resolve in expression contexts after locals, imports,
  functions and module globals; `raise`/`except` keep their tag-based
  lowering. The hidden ABI `hydro_exception_class(tag)` returns one cached
  native class per tag (thread-local cache cleared by `hydro_runtime_init`).
- **Unpacking targets:** `a, b = ...` accepts any iterable source (including
  `iter(...)`, generators, dicts and ranges) and supports nested tuple/list
  targets as well as attribute and subscript targets such as
  `self.left, items[0] = pair`. Binding stays left to right with Python's
  evaluation order; mismatched lengths keep their `ValueError` messages. The
  new ABI `hydro_unpack_seq` returns the sequence to bind (materialising it only
  for general iterables) so codegen can read the elements safely.
- **Deferred imports:** imports nested in functions, classes or compound
  bodies are recorded but no longer loaded while compiling. Names that can be
  linked to an already-visible dependency bind normally; all other bindings
  lower to `DeferredImport`, which calls the new ABI `hydro_deferred_import` and
  raises `RuntimeError: dynamic import of '<module>.<member>' is not
  supported` only if the enclosing code runs. Top-level imports still load
  and initialize eagerly, and optional dependency graphs (for example
  `rich/_extension.py`) stay out of programs that never call them.
- **Formatting:** f-string format specs (`:.2f`, `:04d`, `:#x`, alignment/
  fill character/sign/grouping) as well as `!s`/`!r`/`!a`; `str.format(...)`;
  printf formatting (`"%s:%d" % (...)`); shared spec implementation and
  ABI `hydro_format_value`.
- **Attribute & method keywords:** `hydro_getattr`/`hydro_setattr` and
  data attributes for `pathlib.Path` (`name`, `stem`, `suffix`, `parent`,
  `path`), files (`name`, `mode`, `closed`, `encoding`), `Thread` and
  `Process`; `hydro_method_kw` for native methods (e.g.
  `Path.mkdir(parents=True)`).
- **Builtin function values:** builtins can be used as values (`f = int`,
  `map(f, xs)`).
- **Classes:** `class Name(Base)` with one base, methods, `__init__`,
  inheritance/overrides, instance attributes, and dynamic method dispatch;
  instances/classes have deterministic representations. Class bodies also
  support frozen class attributes (`x = value`, annotated `x: T = value`,
  `__slots__` accepted and ignored), `@property`/`@classmethod`/
  `@staticmethod` binding kinds, ignored `lru_cache`/`cache`/`wraps`/
  `abstractmethod`/`overload`/`runtime_checkable` decorators, class-form
  `typing.NamedTuple` field synthesis, and `instance.__class__` /
  `Class.__name__`.
- **Closures:** nested `def` captures outer locals **by value**;
  ABI `hydro_closure_new`, captures as leading wrapper parameters.
- **Lazy generators:** `yield value`/bare `yield` run in a stackful
  fiber (`core/fiber.rs`, own 128 KiB stack) that starts only on the first
  `hydro_iter_next`; every generator function creates an independent
  object, `return` ends the iteration, exceptions propagate. On x86_64,
  a `global_asm!` `hydro_context_switch` switches only the callee-saved
  registers (`rsp`, `rbx`, `rbp`, `r12`–`r15`, `ret`), without syscalls;
  `ucontext` remains the fallback for other targets. ABI
  `hydro_generator_new`/`hydro_yield`; new builtins `iter(x)` and
  `next(it[, default])` (`hydro_iter`/`hydro_next`). Generator expressions
  remain eagerly materialized.
- **Fiber performance:** the register-only switch costs two switches per
  `yield` without syscalls; a 100k generator sum runs in release at CPython
  11.0 ms / JIT 7.7 ms / AOT 6.8 ms, `strace -c` counts 94 syscalls in total
  instead of 200,097 (two `rt_sigprocmask` per yield).
- **Coroutines/event loop:** `async def` creates coroutine objects
  (`hydro_coroutine_new`), `await`/`hydro_await` drives them; `asyncio.run` runs
  a cooperative single-thread loop, `asyncio.sleep` suspends only the
  current fiber (blocking outside a loop), `asyncio.gather`
  starts concurrent tasks in input order and propagates the
  first error. No GIL.
- **GC statistics:** `tea gc [--json] <file.py>` (runs like `tea infuse`, then
  collections/live_objects/threshold/pause_total_us/pause_max_us/
  mark_total_us/sweep_total_us/freed_total/stress), public API
  `gc_stats()`/`reset_gc_stats()`/`GcStats`; `HYDRO_GC_STATS=1` remains.
- **Dict hash index:** `DictData` (insertion order + hash index with
  Python equality, first position/last value, numeric key equivalence,
  reindex on `pop`); lookup/insert O(1) on average instead of linear.
- **Int fast paths:** codegen emits checked `+`/`-`/`*` and comparisons for
  statically `Int`-typed operands (including AugAssign and fully
  int-typed `for range` counters); overflow falls back to `hydro_binop`.
- **Frontend optimizations:** constant folding (int/float/str/Binops/
  comparisons/unary, overflow- and division-by-zero-protected) and
  dead-`if`/`while False` elimination.
- **Benchmarks:** `benchmarks/bench_hydro.py` (CPython/JIT/AOT, 11 workloads
  incl. lazy generator sum and async `gather`, output-equality gate),
  registered as `hydro` in `benchmarks/bench_all.py`
  (`uv run benchmarks/bench_all.py --only hydro`).
- **`with` protocol:** `__enter__`/`__exit__` for files, `Pool`, and
  user classes, nested items in reverse order;
  augmented subscript assignment evaluates the target object/index once.
- **User modules:** `import foo` / `from foo import f` via sibling files,
  module cache per canonical path, cycle detection, `__name__`, and
  AOT embedding; imported modules must not have top-level side effects.
- **Nested imports:** imports inside function bodies and compound blocks
  (`if`/`for`/`while`/`try`/`with`/class bodies) are resolved while
  compiling, so `rich/_extension.py`'s `from rich.pretty import install`
  links directly and imported names stay order-independent. A deferred
  import that closes a cycle, or a member of an ancestor package that is
  still initializing, binds late through the runtime global table; cycles
  made only of module-level imports stay errors, and `if TYPE_CHECKING:` /
  `if __name__ == "__main__":` blocks are not linked.
- **Stdlib:** `os.path`, `argparse` (subset, `Namespace`),
  `collections.defaultdict`, `re` (Rust `regex`, `Pattern`/`Match`),
  `socket` (blocking TCP), `asyncio` (`run`/`sleep`/`gather`).
- **CLI/toolchain:** `tea new`, `init`, `test` (plain programs, `--json`),
  `fmt` (`--check`), `lint` (`--json`), `clean` (`--dry-run`); `add`/`remove`/
  `sync`/`lock` as uv passthrough (`HYDRO_UV`).
- **Build cache:** `.hydro/cache` with a deterministic key over source code,
  reachable modules, target, version, and runtime archive; `--no-cache`,
  `tea clean`.
- **Scaling benchmarks:** `pool_serial`, `pool_parallel`, `process_queue` in the
  micro harness and in the baseline/threshold file.
- **Documentation:** `docs/C_API.md` (P4-04 spike incl. environment probe and
  blocker), `docs/LAYOUT.md` (source tree), updated
  `docs/ARCHITECTURE.md`, `README.md`, `AGENTS.md`, `docs/TODO.md`.

### Changed

- **Entry-module global mirroring:** only names read by the entry module's own
  functions are mirrored into the runtime global table; imported modules keep
  full mirroring. This removes a `GlobalSet` per top-level loop iteration
  (300k-iteration top-level while: ~30.5 ms → ~3.1 ms) while preserving
  function access to module globals. AOT cache keys now include the compiler
  executable's size and mtime, so frontend/codegen rebuilds invalidate stale
  binaries instead of silently reusing them in benchmarks.
- **Source restructuring:** `hydro-ir/{model,ir,stdlib}`,
  `hydro-frontend/{lower,sema}`, `hydro-codegen/{backend,lower}`,
  `hydro-runtime/{abi,core,gc,modules,concurrency,support,csv}`,
  `hydro-cli/{cli,cli/commands}`; no behavior change, contracts unchanged.
- Test count increased from 545 to 721 tests (incl. formatting, attributes,
  classes, closures, stdlib modules, socket, user modules, CLI/build cache);
  with this slice to **905** tests (incl. `crates/hydro-cli/tests/fibers.rs`,
  dict hash index, GC statistics, generator iteration).
- AOT builds embed user modules; the cache key takes the
  entire reachable module tree structure into account.
- **Fiber GC roots:** `ctx`/`caller_ctx` (callee-saved register frames) and
  the fiber stack are lifetime-registered conservative roots;
  `push_stack_bounds` aligns the stack scan to a running fiber. The
  outermost resume publishes two aux ranges (native driver stack and
  `caller_ctx`), shared mode mirrors them, local mode gets by without atomics per
  switch. `HYDRO_GC_STRESS=1` covers interleaved generators.
- `bench_all.py` resolves its output directory absolutely so that child scripts
  write into the same directory.
- **Native module dispatch cache:** `hydro_module_call`/`call_native` borrow
  names without allocating and cache the resolved spec per thread; `math_loop`
  moved from 0.81x to parity/faster (AOT 22.50 ms vs. CPython 22.65 ms at
  n=200000; 50k micro harness 6.2 ms vs. 13.6 ms).
- **Exception hierarchy & chaining:** `except Exception` /
  `BaseException`, tuple handlers (`except (A, B) as e`), explicit
  `raise ... from ...` with deepest-first chained traceback and
  `from None` suppression; causes are GC-traced. Implicit context chaining
  and `except*` remain open.
- **Generator protocol complete:** `yield` expressions (`x = yield v`),
  generator `send(v)`, `throw(exception_instance)`, `close()` (GeneratorExit,
  `finally` execution, RuntimeError when a closing generator yields) and
  `yield from` (send/throw/close forwarding, delegate return value);
  StopIteration on exhaustion; tests against CPython behaviour.
- **CLI polish (P6-07):** `tea completions <bash|zsh|fish>`, roff manpage
  `docs/tea.1`, and `tea --version --verbose` (target, backend, runtime).
- **C-API containers:** `PyUnicode_*`, `PyFloat_*`, `PyBytes_*`, `PyList_*`,
  `PyTuple_*`, `PyDict_*` plus bounded recursive list/tuple/dict conversion
  in both directions (copies, depth 64, cycle rejection).
- **C-API capsules & buffers:** `PyCapsule_New/GetPointer/GetName/IsValid/
  SetPointer` with a Hydro `PyCapsule` kind, read-only contiguous bytes
  `PyObject_CheckBuffer/GetBuffer/ReleaseBuffer` (verified `Py_buffer`
  layout), and `PyExc_*` singletons with typed `PyErr_SetString` mapping.
- **Installed extension discovery:** extension lookup also searches
  `PYTHONPATH`, `HYDRO_SITE_PACKAGES`, `VIRTUAL_ENV`/`CONDA_PREFIX`
  site-packages, and wheel-style `<name>.cpython-314-*.so` filenames.
- **Dotted extension submodules & ABI policy:** `pkg.sub_ext` resolves to
  `<dir>/pkg/sub_ext*.so` without package Python source (aliased and
  from-import forms); incompatible ABI tags (`cpython-312`, `pp310`, ...) are
  compile-time diagnostics instead of dlopen attempts.
- **Multi-phase init:** `PyModuleDef_Init` + bounded `Py_mod_exec` slot
  execution with policy-slot validation, alongside single-phase
  `PyModule_Create2` modules; JIT+AOT fixture.
- **CPython 3.14.9 target:** single source of truth in `hydro_ir::compat`;
  `sys.version`/`version_info` report 3.14.9 (Hydro identity via
  `sys.hydro_version`), `platform.python_version()` and the CLI verbose output
  follow; the wheel-tag policy accepts `cpython-314-*`.
- **Official CPython test gate:** `scripts/cpython_compat.py` runs the 3.14.9
  `Lib/test` suite differentially, writes JSON/Markdown, and supports
  `--gate`, `--update-manifest` and offline `--check-manifest`; the manifest
  starts empty and grows only from real passes. Baseline (2026-10-25, 398
  modules): **1 passing** (`test_errno.py`), 334 `hydro_fail`, 63
  `expected_fail`, 0 timeouts. `scripts/verify.sh`/CI check the manifest
  offline.
- **First official Python test:** unmodified `Lib/test/test_errno.py` passes
  under JIT and AOT. Adds first-class standard-library module values
  (`hydro_module_value`, module-aware `getattr`), module-level globals
  (`hydro_global_get`/`hydro_global_set`), `frozenset`, `str.isupper`/`islower`,
  `AssertionError` (tag 14), a native `errno` module (Linux table,
  `errorcode`, `__dict__`) and a minimal native `unittest`
  (`TestCase`/runner/native assertions).
- **Benchmark-critical stdlib batch:** `subprocess`, `tempfile`, `shutil`,
  `textwrap` and `timeit` are native and API-tested; `tea infuse` now forwards
  program arguments into `sys.argv`, with `sys.executable`, `sys.exit`,
  `os.environ`/`os.access` and argparse default-argv/help support.
  `bench_all.py --only hydro` completes under CPython; the import baseline at
  that point was 47/297.
- **Batch B native codec/text core:** `binascii`, `base64`, `quopri`,
  `fnmatch`, `getopt` and `mimetypes` are native and API-tested, bringing the
  import baseline to 42/297 at that point. The remaining Batch B modules still
  need the pure-Python pipeline.
- **Standard-library program (P7) and Batch A:** added a complete
  module-by-module plan for all 272 missing stdlib modules with dependency
  batches and a per-layer ledger. First slice implements native
  `bisect`/`_bisect`, `heapq`/`_heapq`, `colorsys`, `keyword`,
  `stat`/`_stat`, plus `_operator`, `_functools` and `_io` aliases; import
  baseline rises to 36/297. CPython per-module test subsets remain P7-05.
- **LTS policy:** future Hydro LTS lines are keyed to CPython minor versions
  (3.13/3.14/3.15) with frozen patch baseline, ABI/wheel tags, stdlib surface
  and support window (P4-12; no LTS before production).
- **Clippy gate:** `scripts/verify.sh`/CI enforce `-D warnings`; the tree is
  warning-free.
- **Stdlib compatibility baseline:** `scripts/stdlib_compat.py` +
  `docs/COMPATIBILITY.md` + `benchmarks/compat/latest.json`; 23 of 297
  CPython 3.14 modules importable on 2026-10-24 (import success only, not
  test-suite success).
- **First abi3 extension slice:** `hydro-runtime/src/capi/` implements a
  limited-API host surface (`PyModule_Create2`, `PyModule_AddStringConstant`/
  `AddObject`, `PyLong_From/AsLong`, variadic `PyArg_ParseTuple` via a small C
  file, refcount entry points, `PyErr_*` basics, symbol anchor). The frontend
  discovers sibling `.so`/`.abi3.so` files, lowers extension calls/attributes,
  and the loader (`modules/extension.rs`) caches modules by path. `tea` and AOT
  binaries are linked with `--export-dynamic`; the fixture imports and calls
  under JIT and AOT with no `libpython` (`crates/hydro-cli/tests/extensions.rs`).
  Open: package submodules, multi-phase init, wheel tag policy, full ABI.
- **P4-04 decision (2026-10-24): option B** — a Hydro-native CPython C-API/ABI
  layer without embedded `libpython`; CPython 3.14 headers/toolchain are used
  at build time and the interpreter as a differential test oracle. Probes:
  embedded CPython init 6.67 ms + finalize 7.46 ms, `import numpy` 41.64 ms;
  a stable-ABI fixture imports with four undefined CPython symbols
  (`spikes/p4_04/`).
- **Full-compatibility program:** P4-09 (297 stdlib modules: 174 pure Python,
  63 extension, 52 builtin/frozen, 8 platform-specific), P4-10 (ecosystem suites: NumPy, pandas,
  pydantic, FastAPI, Django, …) and P4-11 (ecosystem benchmarks) added to
  `docs/TODO.md`.

### Known limitations

- Generators/coroutines: `send`/`throw`/`close`, `yield` expressions,
  async generators and async comprehensions are missing;
  `asyncio` offers only `run`/`sleep`/`gather`, `async for`/`async with` use
  the synchronous protocol. Generator expressions remain eagerly materialized.
- Performance weaknesses: string concatenation is O(n²) and float boxing is
  per-value; extension boundaries will add conversion cost. Native module
  dispatch and generator resume are no longer bottlenecks (math_loop at
  parity; 100k generator sum AOT 6.8 ms vs. CPython 10.2 ms).
- Classes with only one base and without class attributes/decorators/metaclasses/
  descriptors; closures are by-value (no mutable capture).
- User modules only as sibling `.py` (no packages/dots/relative
  imports), without top-level execution and without runtime module objects.
- `re` uses Rust `regex` syntax (no lookarounds/backreferences);
  `socket` only blocking TCP; `random` not CPython-reproducible.
- GC conservative, without precise roots/stack maps or size-class allocator.
- C API/C extensions: decision B (Hydro-native ABI layer, no `libpython`).
  A limited-API fixture runs under JIT and AOT, but the shim covers only the
  first symbol subset (no capsules/buffer/container constructors, no
  wheels/venvs, no full 3.14 ABI). The 297-module stdlib parity, ecosystem
  suites and benchmarks are open (P4-04a…P4-11).

## [0.1.0] - 2026-10-24

Initial state of the first runnable development stage (545 tests): compiler,
runtime, and CLI for a defined Python subset, secured by `scripts/verify.sh`.
Later slices are listed under `[Unreleased]`.

### Added

- **Compiler:** Python parser (`rustpython-parser`), AST lowering into a
  typed IR, type inference/diagnostics in the format `file:line:col: error: …`.
- **Codegen:** Cranelift-based JIT path (`tea infuse`) and AOT path
  (`tea build`, object file + link against `libhydro_runtime.a`).
- **Runtime:** tagged i64 values, strings/floats/exceptions, dynamic
  operators, truthiness, `str()`/repr, tracebacks with frame/line references.
- **CLI:** `tea check`, `tea infuse`, `tea build`, `tea doctor`, `--json`,
  `--color`, defined exit codes (0/1/2).
- **Containers:** `list`, `dict`, `tuple`, `set`, `range`, iterators, slices,
  negative indices, structural equality, `len`/`in`.
- **Language features:** comprehensions (list/set/dict/generator expression),
  first-class functions and lambdas (without closures), `map`/`filter`/`reduce`,
  `enumerate`/`zip`/`sum`, `try`/`except`/`else`/`finally`, re-raise,
  f-strings (simple expressions), `with` (close protocol).
- **Modules/imports:** `math`, `functools`, `operator`, `time`, `sys`, `json`,
  `os` (basic), `io`, `csv`, `random`, `platform`, `statistics`, `pathlib`.
- **File I/O:** text and bytes mode (`r/w/a/x`, `rb/wb/ab/xb`), CSV reader/
  writer, `json.dump`/`load`; `bytes` literal/constructor, indexing, slicing,
  iteration, core methods, hex serialization.
- **Memory management:** conservative mark-and-sweep GC with shared heap,
  insertion barriers, concurrent marking, and concurrent sweep;
  `HYDRO_GC_THRESHOLD`, `HYDRO_GC_STRESS`, `HYDRO_GC_STATS`.
- **Concurrency (no GIL):** `_thread`, `threading` (`Thread`, `Lock`,
  `RLock`, `Event`), `queue.Queue`, `multiprocessing` (`Process`, `Queue`,
  `Pool`, fork and spawn), `pickle` with its own HYD1 format.
- **Diagnostics (P6):** stable error codes, spans, source snippets, help/
  hints, `--json` schema, `tea doctor`, ICE handling with exit code 2.
- **Verification:** `scripts/verify.sh` (fmt, Clippy, build, tests, E2E for
  JIT and AOT, negative tests, GC stress), benchmark harness
  `benchmarks/tea/run_micro.py` with CPython/JIT/AOT baseline.
- **Documentation:** `docs/ARCHITECTURE.md`, `docs/TODO.md`, `AGENTS.md`,
  `benchmarks/HYD.md`, `PLAN.md`.
- **License:** MIT OR Apache-2.0.

### Known limitations

- No classes, generators/`yield`, closures, `async`/`await`, decorators,
  pattern matching, BigInt, or C API/ABI compatibility (as of this
  initial cut; added later under `[Unreleased]`).
- Only a subset of the CPython stdlib; imports only at module level and only
  for the built-in modules.
- `pickle` is not CPython-compatible; dict insertion is linear, integer
  arithmetic limited to i64.
- Linux only (x86_64/aarch64); `uv`-based toolchain (phase 3) still missing.
