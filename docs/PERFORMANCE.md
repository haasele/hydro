# Hydro Performance Notes

This file records measured profiles and the optimizations behind them. Numbers
are from the host used for the P12 slice (Linux x86-64, 12 logical CPUs, 2026-12-14);
wall-clock runs are medians unless stated otherwise. Callgrind instruction counts
are deterministic and are the primary before/after comparison; wall time moves
with host load and Turbo frequency.

## asyncio, locks and native state (2026-12-31)

Same benchmark and method as in the next section: speed relative to CPython
3.14, release build, best of two runs. "before" is the state before the native
stack change, so the group totals include the next section.

| Benchmark | before | after |
|---|---:|---:|
| gather, 10k tasks | 0.48 | 1.15 |
| Queue producer/consumer | 0.36 | 0.75 |
| Event ping-pong | 0.55 | 0.99 |
| Lock, 100 tasks | 0.70 | 0.98 |
| 2000 parallel timers | 0.32 | 0.54 |
| `run_in_executor` | 0.30 | 0.39 |
| `sleep(0)` switches | 1.23 | 0.99 |
| async, all | 0.56 | 0.80 |
| concurrency, all | 0.96 | 1.29 |
| all 53 programs | 0.99 | 1.14 |

1. Futures, tasks and `deque` keep their state in native fields that are read by
   index instead of in attributes with reserved names.
2. Method call sites cache `__enter__` and `__exit__`; native locks have direct
   handlers. `with lock:` went from about 1070 ns to 140 ns (perf profile).
3. `WaitSignal` skips the kernel when no thread waits; `std`'s `Condvar` enters
   it for every notification.
4. A collection no longer scans the 890 KiB of thread-local storage at the top of
   a spawned thread's stack, and most of it starts as zero pages.
5. Classes of native values, ABC registrations and builtins are remembered per
   thread instead of being looked up under a process lock.

What is left: an executor job still costs several cache-missing method calls,
a timer compares `TimerHandle` objects in `heapq` through Python, and a sleeping
task owns a fiber although it runs no Python code.

## Activations on the native stack (2026-12-30)

Same benchmark and method as in the next section; "before" is its "after",
measured again in this run.

| Benchmark group | before | after |
|---|---:|---:|
| CPU | 1.64 | 1.76 |
| strings | 1.90 | 1.85 |
| data structures | 1.26 | 1.29 |
| objects | 0.81 | 0.97 |
| serialization | 0.90 | 0.95 |
| I/O | 0.62 | 0.63 |
| async | 0.56 | 0.60 |
| concurrency | 0.98 | 1.21 |
| all 53 programs | 1.01 | 1.09 |

One call, in nanoseconds (one million calls, one run each):

| Call | CPython | before | after |
|---|---:|---:|---:|
| function | 38.4 | 14.8 | 8.1 |
| method | 39.2 | 34.3 | 17.3 |
| property | 23.3 | 36.8 | 15.2 |
| function value | 38.7 | 24.6 | 16.2 |
| callback from `map` | 45.3 | 43.1 | 37.8 |
| new instance | 62.0 | 55.0 | 48.9 |

1. A generated function keeps its activation record (roots, line, metadata) in
   its own stack frame and links it with a few stores. The runtime is called
   only for the recursion limit, a trace hook, an exception or an observed frame.
2. Publishing the current line is one store.
3. Call sites cache the wrapper of a method, and of a property getter, that never
   asks how it was called (no nested definition, no `super()`), and enter it
   without announcing the function value and class. Property reads used to be
   cached per object and are now cached per class.

What is left: such a method call still passes through the runtime once to check
the cache, and calls from the runtime (`map`, `sort` keys, `lru_cache`) still
announce every call.

## Runtime hot paths (2026-12-30)

Speed relative to CPython 3.14 (above 1 is faster), `tea build` with the release
build, best of two `--quick` runs of each program, taken in turn on a desktop.
"Before" is the state after "Direct await"; both columns were measured in this
run, so "before" differs a little from the table there.

| Benchmark group | before | after |
|---|---:|---:|
| CPU | 1.53 | 1.57 |
| strings | 1.33 | 1.91 |
| data structures | 1.03 | 1.15 |
| objects | 0.70 | 0.83 |
| serialization | 0.89 | 0.92 |
| I/O | 0.55 | 0.59 |
| async | 0.38 | 0.56 |
| concurrency | 0.71 | 0.89 |
| all 53 programs | 0.82 | 0.99 |

27 of the 53 programs are at least as fast as CPython. The async generator is
about 15 % slower than before (still 1.25), confirmed with more runs.

What changed, with the program that shows it most:

1. `split`/`strip`/`replace` and UTF-8 work on bytes and vectors (0.41 to 1.21,
   0.74 to 1.76).
2. A raise keeps the arguments and renders the message on demand (0.54 to 1.11).
3. A fiber switch jumps instead of returning, which the return predictor always
   missed (`sleep(0)`: 0.71 to 1.29).
4. `pickle` caches the lookup of program functions (process pool: 0.19 to 0.52).
5. Collections no longer scan the stacks of suspended fibers quadratically, and
   idle task finalizers are skipped (`Queue`: 0.15 to 0.35).
6. A float is one heap cell; instances hold eight attributes inline.

What is left: a Python call costs about 950 instructions, 350 of them for the
frame record, garbage collector roots, line and scope. That limits every program
made of many small calls (methods, `lru_cache`, `asyncio`). Task and future
attributes are in a locked table, and `complex` values are heap objects
(Mandelbrot 0.53). `pathlib` (0.26) and `run_in_executor` (0.28) are the slowest.

`container_payload` must stay split: when its instance branch was part of it, the
release build stopped inlining the kind check and `dict` access lost a quarter.

## Direct await (2026-12-30)

Same benchmark and method as in the next section, but the runs were not pinned
to cores. "Before" is the state of the next section.

| Benchmark | before | after |
|---|---:|---:|
| `Queue` producer/consumer | 0.14 | 0.28 |
| `Event` ping-pong | 0.34 | 0.56 |
| `Lock` contention | 0.36 | 0.67 |
| `sleep(0)` switches | 0.71 | 1.28 |
| `gather` of 10,000 tasks | 0.33 | 0.38 |
| async (all nine) | 0.37 | 0.52 |
| all 52 programs | 0.83 | 0.90 |

What changed:

1. `await f(...)` runs a coroutine function's body on the awaiting fiber's
   stack. Only tasks and coroutine objects that are stored first get a fiber.
2. Plain attribute reads ignore a class's `__setattr__`/`__delattr__`;
   asyncio's event loop defines one, which disabled every cache for it.
3. The name of a created coroutine is a hash lookup instead of a scan of all
   program functions (half of `gather`).

`asyncio` is still slower than CPython mostly because of generic attribute
tables on tasks, futures and handles.

## Call-site caches (2026-12-30)

A 52-program benchmark (CPU, strings, data, objects, serialisation, I/O,
asyncio, threads and processes), AOT release build against CPython 3.14.10.
Runs alternated on four performance cores of a lightly loaded desktop; each
value is the geometric mean of `CPython time / Hydro time`, best of two runs,
so above 1 means Hydro is faster.

| Category | before | after |
|---|---:|---:|
| cpu | 1.37 | 1.54 |
| strings | 1.33 | 1.34 |
| data | 0.99 | 1.08 |
| objects | 0.42 | 0.70 |
| serialize | 0.92 | 0.94 |
| io | 0.51 | 0.59 |
| async | 0.36 | 0.38 |
| concurrency | 0.63 | 0.66 |
| all | 0.73 | 0.83 |

What changed:

1. Every attribute and method site owns a `SiteCache` (`core/inline_cache.rs`),
   keyed by class and class epoch. Instances whose attributes left the inline
   slots are cached by table position, re-checked by name. Native handlers of
   `list`, `dict`, `str`, `bytes`, `bytearray`, `deque`, `BytesIO`, `StringIO`
   and `random.Random` are cached the same way.
2. Global reads load the binding's slot directly. A module with a `globals()`
   view (any program with a module-level `@dataclass`) scanned the whole
   dictionary on every read; it now remembers the entry's position.
3. `HYDRO_ATTRIBUTE_OVERRIDES` is a set of flags per module. Importing
   `asyncio` used to disable the inline `len` and `math.sqrt` paths.
4. Set algebra on `int`/`str` elements reuses the stored hashes, float in-place
   arithmetic on subscripts stays unboxed, and raising reuses location names.

Still slower than CPython, with the cause: generator switches cost several
mispredicted returns each, and method calls publish a frame record per call.

## P13 — micro-benchmark regression recovery (2026-12-15)

Bisecting the P13 regression identified `bfaee34` (`wip: session ended, to be
continued`) as the first bad commit for `list_append` (AOT **33.8 ms** vs
**10.6 ms** at its parent `de8af00` on the loaded build host). The host was
busy throughout this session, so wall numbers are noisy; the table below uses
deterministic Callgrind instruction counts and process CPU time
(`ru_utime + ru_stime`, 15 samples) from the release `hydro-aot` binaries.

### Root causes and fixes

1. **Dynamic method dispatch for empty/unresolved lists.** Lowering decided
   whether a receiver was native before type inference had resolved `out = []`,
   so `out.append(x)` fell back to `GetAttr` + indirect call (binding a method
   value and taking the generic dispatcher) instead of the direct append path.
   The frontend now always lowers `HExprKind::MethodCall`; `sema::emit_expr`
   chooses the static `ExprKind::MethodCall` node after inference proves a
   concrete receiver, and dynamic receivers emit `GetAttr` followed by the call
   with the same left-to-right evaluation order. Annotated empty assignments
   (`out: list[int] = []`) retain the concrete annotation type until a later
   conflicting store widens it.
2. **Per-call frame materialization in the no-hook path.** `trace::call_event`
   and fiber resume built `FrameData` records even with no trace/profile hook.
   A single thread-local `HOOKS_ACTIVE` flag now gates both; the frame stack is
   only inspected when a hook exists.
3. **Per-yield activation splicing.** Resuming a generator moved the resumer's
   activation prefix into the fiber vector and back on every yield (including
   vector drops). Fibers now keep their own vectors and link through
   `frame_owner`; `exc` traverses the chain lazily for `f_back`,
   `sys._getframe`, tracebacks, origin capture and `frame_clear`, while hot
   operations (`frame_enter/bind/leave`, `set_line`) touch only the current
   context's top.
4. **Per-call runtime overhead.**
   - GC scoped roots moved from the mutex-protected thread record to a
     thread-local `ScopedRoots` published at safepoints; native stack bounds
     are cached per thread.
   - Handler stacks and pending-exception state gained thread-local fast
     mirrors (`handlers_state_empty`, `pending`) so ordinary generator resumes
     and calls do not borrow `STATE`; the resume aux-stack restore clears
     directly rather than saving four words on every resume.
   - Activation source files use a non-atomic refcount on the thread-owned
     frame chain; frame leaves skip hook dispatch when inactive and pop the
     activation in place; fixed-signature non-fiber wrappers skip the wrapper
     GC frame; `function_kwdefaults_slot` avoids the mutex unless keyword-only
     defaults exist.
   - `iter_next` uses one iterator-state lookup and a `step ±1` range fast
     path; `sum(range)` walks the range directly; `operator`/`reduce` use
     native binary dispatch; lazy `map`/`filter` avoid per-step list
     allocations; tagged-integer arithmetic/comparisons have immediate fast
     paths; the module registry uses a fast address hasher.
5. **Generator expressions over `range`.** `sum(i * i for i in range(n))`
   previously allocated a range iterator and called `hydro_iter_next` per
   item inside the fiber. When the outer iterable lowered to the builtin
   `range(...)` call and the step is statically a non-zero literal, the
   synthetic generator's first clause now reads the constructed range's
   `start`/`stop`/`step` once and uses the iterative `ForRange` kernel.
   Outer-`range` evaluation/validation stays in the creating frame, and
   shadowed/dynamic-range cases keep the ordinary `ForEach` path.

### Measurements

Callgrind instruction counts per benchmark process (100000 iterations):

| Workload | Before this session's frame/iterator slices | After | Reduction |
|---|---:|---:|---:|
| `sum_genexp` | 121.0 M (extrapolated from 24.2 M / 20k) | **40.7 M** | 3.0× |
| `map_lambda` | 172.5 M (34.5 M / 20k) | **143.2 M** | 1.20× |
| `filter_lambda` | 208.7 M (41.7 M / 20k) | **132.8 M** | 1.57× |
| `list_comp` | — | 31.6 M | — |
| `filter_comp` | — | 34.7 M | — |
| `reduce_add` | — | 21.6 M | — |
| `string_concat` | — | 13.2 M | — |

`sum_genexp`'s `resume_raw` self cost fell from 331 Ir per resume to
**166 Ir per resume** after removing the splice and handler/pending fast-path
work.

CPU-time ratio, AOT / CPython 3.14.9 on the shared host (minimum / median of
15 fresh processes, milliseconds; lower is better):

| Workload | CPython min/med | Hydro AOT min/med | Ratio min/med |
|---|---:|---:|---:|
| `sum_genexp` | 26.01 / 30.13 | 16.02 / 22.12 | 0.62 / 0.73 |
| `map_lambda` | 27.73 / 35.02 | 19.73 / 28.17 | 0.71 / 0.80 |
| `filter_lambda` | 27.21 / 31.25 | 19.83 / 27.17 | 0.73 / 0.87 |
| `lambda_call` | 29.61 / 35.40 | 17.57 / 20.54 | 0.59 / 0.58 |
| `list_append` | 35.67 / 39.07 | 7.65 / 11.39 | 0.21 / 0.29 |
| `list_comp` | 26.30 / 28.16 | 9.87 / 14.61 | 0.38 / 0.52 |
| `filter_comp` | 20.71 / 24.35 | 8.98 / 11.60 | 0.43 / 0.48 |
| `string_concat` | 22.81 / 31.93 | 7.84 / 12.71 | 0.34 / 0.40 |
| `reduce_add` | 26.13 / 32.25 | 7.02 / 10.70 | 0.27 / 0.33 |
| `range_sum` | 19.66 / 23.27 | 6.05 / 9.28 | 0.31 / 0.40 |
| `json_dumps` | 34.30 / 43.09 | 8.37 / 12.29 | 0.24 / 0.29 |
| `json_loads` | 32.59 / 38.93 | 9.05 / 13.91 | 0.28 / 0.36 |
| `while_sum` | 43.09 / 48.67 | 6.51 / 9.40 | 0.15 / 0.19 |
| `for_sum` | 35.60 / 50.37 | 6.77 / 11.50 | 0.19 / 0.23 |
| `math_loop` | 25.11 / 30.19 | 4.77 / 6.53 | 0.19 / 0.22 |

The medians move with machine load (the host was active during the run);
deterministic Callgrind Ir is the primary comparison. The checked-in
`thresholds.json` keeps the existing absolute `max_ms` bounds and adds
`max_cpython_ratio` on every workload/implementation, validated against the
CPython median in the same `results/latest.json` run by
`scripts/check_benchmarks.py`.

### Verification and regression tests

- `crates/hydro-frontend/src/sema/tests.rs`:
  `empty_list_append_keeps_the_static_method_call_node` compiles
  `out = []; out.append(1)` and `out: list[int] = []; out.append(1)` and
  asserts the emitted IR contains `ExprKind::MethodCall`.
- `crates/hydro-codegen/src/lower/mod.rs`:
  `dynamic_getattr_reads_attribute_before_arguments` runs a JIT program whose
  class `__getattr__` records `"attr:missing"` before the argument expression
  records `"arg"`, then calls the returned method.
- `crates/hydro-runtime/tests/allocator.rs`:
  `native_list_append_does_not_register_objects_per_call` performs 100000
  `hydro_method(list, "append", ...)` calls and asserts the `hydro_gc_objects`
  registration delta is O(1) (≤ 4) while the list reaches length 100000.
- `scripts/test_check_benchmarks.py` adds pass/fail/update/missing-CPython
  coverage for `max_cpython_ratio`; `python3 scripts/check_benchmarks.py --check`
  passes the checked-in baseline (45 passed, 0 failed, 2 skipped).
- Frontend library tests, targeted fiber/sys/codegen/runtime tests and the
  benchmark self-tests pass; workspace fmt/clippy/nextest are the final gate.
- Semantics were checked against CPython on range generator expressions with
  side-effecting arguments, negative steps, filters, nested clauses, shadowed
  `range` and large bounds (byte-identical AOT output).

## P12 — Levenshtein tight loop (2026-12-14)

Reference programs: `benchmarks/hydro/levenshtein.py` (3000 × 3000 = 9,000,000
inner iterations) and `benchmarks/hydro/levenshtein_large.py` (25000 × 25000 =
625,000,000 inner iterations). Parallel variants live in
`benchmarks/hydro/levenshtein_parallel.py`; the cross-runtime harness is
`benchmarks/hydro/compare_levenshtein.py`.

### Before: profile of the 127 ns/iteration loop

The task's reference measurement was AOT **1.14 s** (JIT 1.48 s, CPython 3.14.9
2.22 s), ~127 ns per inner iteration. Re-measured on this host, the same baseline
binary took **0.62 s** median (0.57–0.74 s across runs, ~69 ns/iteration).

Callgrind on the 300 × 300 variant (90,000 cells) recorded **122,789,470**
instructions. The generated function itself was 42.1 M instructions (34.3%);
the rest was per-cell runtime calls:

| Cost centre | Ir share | Why it appeared in the inner loop |
|---|---:|---|
| generated code (`__hydro_fn_2`) | 34.3% | tag/kind guards, shadow-root stores/clears, line caching, safepoint poll, branch slow paths |
| `hydro_set_line` | 8.4% | two statements on alternating lines called the runtime line tracker every iteration (the line cache invalidated each time) |
| `container::subscript` | 7.1% | dynamic `previous[j]`, `current[j-1]`, `b[j-1]` subscript dispatch (static types erased by the swap unpack) |
| `value::as_list` | 6.2% | each dynamic list read/write checked the receiver chain and payload kind |
| `hydro_exc_pending` | 6.2% | an exception-pending call after every runtime operation (~8 calls/cell) |
| `builtins::extremum` | 5.9% | `min(a, b, c)` built the argv stack array and called the generic comparison loop |
| `ops::binop` | 4.9% | `char_a == b[j-1]` went through dynamic equality dispatch |
| `container::subscript_set` | 3.8% | `current[j] = ...` dynamic receiver dispatch |
| `hydro_list_get` / `list_items_mut` | 6.3% | typed list path still made runtime calls; mutation took `ContainerGuard` refresh/locks |
| `data_ref` / `str_char_value` / `char_at` | 5.3% | repeated header/payload loads and character-cache lookup per indexed character |

Per inner iteration the baseline issued: 2 string-index runtime calls (each
untagging, bounds-checking, loading the string payload and looking up the
Latin-1 character), 4 list-get calls (3 reads + the `current[j]` store path in
some forms), `min` with a 3-element argv buffer, one dynamic `==`, three checked
adds with guard/join blocks, and an `exc_pending` poll after every call. The 1-char
strings came from the existing Latin-1 cache rather than fresh allocation, but
the cache lookup and dynamic dispatch still dominated.

### What changed

1. **Fast-view header cache** (`hydro-runtime/src/core/value.rs`): `HydroObj`
   carries cached string bytes/length/char-length/ASCII flag and list data
   pointer/length/capacity. `ContainerGuard` refreshes the list view on mutation;
   strings are immutable after allocation. Offsets are asserted at compile time
   against codegen's constants.
2. **Inline guarded list/str access** (`hydro-codegen/src/lower/mod.rs`):
   - list get/set and ASCII string index execute inline on exact `KIND_LIST` /
     `KIND_STR` with tag + bounds checks; negative indices, out-of-range,
     bool/big-int indices, non-ASCII text and subclasses fall back to the
     unchanged runtime entry points.
   - list stores of immediate values skip the runtime graph lock (no heap edge
     needs an insertion barrier); heap-valued stores still use the runtime,
     which takes the graph lock and publishes the barrier.
   - the exported Latin-1 character table is loaded directly for string
     indexing; single-character equality compares bytes in place (identity
     shortcut, equal length, byte compare for length 1) without allocating.
3. **Inline scalar fast paths**:
   - `min`/`max` with 2–3 immediate integer candidates and a `None` key select
     inline after a combined tag guard; mixed bool/float/BigInt/keyed calls use
     the runtime.
   - `len` reads exact list/str lengths inline.
   - tagged-int `+`, `-`, `*` use one overflow/range check (`sadd_overflow` for
     multiplication, unsigned offset compare for add/sub); comparisons and
     equality guard tags with a single OR/mask and handle strings inline.
   - statically `bool` tests use a direct `True`/`False` compare instead of the
     general truthiness dispatch.
4. **Line tracking without a call on fast paths**: `hydro_set_line` only runs
   before runtime calls that can raise/observe the line and, for trace events,
   when the exported `HYDRO_TRACE_LINE_ACTIVE` flag is non-zero (checked inline).
   Pure fast-path statements execute no line-tracking call; tracing still emits
   line events through the cached `hydro_set_line` path whenever a statement's
   source line changes.
5. **Loop fast views + deferred roots**: a simple innermost range loop hoists
   invariant object kind/string-data views into registers, defers local and
   scratch root writes to the precise shadow frame, and flushes/clears them only
   around runtime calls and safepoint polls. The safepoint call itself is polled
   once per 64 backedges with no runtime call on ordinary iterations.
6. **Fused range kernel**: positive constant-step range loops whose body is
   straight-line local assignments plus one final subscript store compile to an
   untagged payload loop with prehoisted view checks. Guard failure (non-int
   values, overflow, non-ASCII/subclass, out-of-range, mixed `min`) bails out
   before any side effect to a generic tail loop starting at the current
   iteration, preserving exact CPython semantics. Untagged loop state is spilled
   to an explicit stack slot only at 64-iteration safepoint boundaries so the hot
   loop stays in registers.
7. **Tuple-swap unpack**: `a, b = b, a` with literal tuple/list sides and plain
   local targets evaluates into rooted temporaries and binds directly instead of
   allocating an intermediate tuple and calling the unpack runtime.
8. **Runtime dispatch parity fixes**: overridden `__getitem__`/`__setitem__` on
   native list/str subclass instances are dispatched before native payload fast
   paths, and assigning with a BigInt index raises `IndexError` on list targets
   like CPython.

### After: measurements

| Case (AOT unless noted) | Before | After | Ratio |
|---|---:|---:|---:|
| 3000-char Levenshtein wall (this host, median) | 0.622 s | **0.0422 s** | 14.7× |
| 3000-char Levenshtein per cell | ~69 ns | **4.7 ns** | 14.7× |
| 3000-char CPython 3.14.9 median | 0.885 s | 0.885 s | — |
| 3000-char Hydro JIT median (includes compile) | — | 0.0659 s | — |
| 25000-char Levenshtein AOT | ~66 s (extrapolated) | **2.336 s** | — |
| Callgrind Ir, 300×300 total | 122,789,470 | **17,660,528** | 6.95× |
| Callgrind Ir, generated function only | 42,138,340 (468/cell) | **8,111,260 (90/cell)** | 5.2× |

All variants print the same answer (`1567` for 3000, `12909` for 25000). JIT and
AOT match CPython on the differential semantics suite in
`tests/modules/fast_paths.py`.

### Parallel variants

`benchmarks/hydro/levenshtein_parallel.py` provides (i) independent-pair
distribution and (ii) one-pair tiled anti-diagonal wavefront, each in threading
and multiprocessing forms. Every mode prints the same deterministic result as
the sequential reference.

`benchmarks/hydro/compare_levenshtein.py --quick --size 3000 --pairs 8
--pairs-size 2500 --workers 8 --tile 128` (CPython 3.14.9; free-threaded build
not installed on this host; cores = child CPU time / wall time):

| workload | mode | impl | seconds | speedup vs CPython seq | cores used | output |
|---|---|---|---:|---:|---:|---|
| single | sequential | cpython | 0.8108 | 1.00× | 1.00 | ok |
| single | threads-wavefront | cpython | 1.0095 | 0.80× | 0.99 | ok |
| single | processes-wavefront | cpython | 0.4142 | 1.96× | 0.67* | ok |
| single | sequential | hydro-jit | 0.0720 | 11.25× | 0.99 | ok |
| single | threads-wavefront | hydro-jit | 0.1182 | 6.86× | 1.57 | ok |
| single | processes-wavefront | hydro-jit | 0.1362 | 5.95× | 1.69 | ok |
| single | sequential | hydro-aot | 0.0470 | 17.26× | 0.99 | ok |
| single | threads-wavefront | hydro-aot | **0.0270** | **29.99×** | 3.47 | ok |
| single | processes-wavefront | hydro-aot | 0.0466 | 17.39× | 3.04 | ok |
| pairs | sequential | cpython | 4.7835 | 1.00× | 1.00 | ok |
| pairs | threads-pairs | cpython | 5.2994 | 0.90× | 1.00 | ok |
| pairs | processes-pairs | cpython | 1.2799 | 3.74× | 0.05* | ok |
| pairs | sequential | hydro-jit | 0.3303 | 14.48× | 0.99 | ok |
| pairs | threads-pairs | hydro-jit | 0.1849 | 25.87× | 2.56 | ok |
| pairs | processes-pairs | hydro-jit | 0.1876 | 25.50× | 2.63 | ok |
| pairs | sequential | hydro-aot | 0.2439 | 19.61× | 1.00 | ok |
| pairs | threads-pairs | hydro-aot | **0.1003** | **47.69×** | 4.05 | ok |
| pairs | processes-pairs | hydro-aot | 0.1007 | 47.48× | 4.23 | ok |

\* CPython 3.14's default multiprocessing start method uses a forkserver, whose
grandchildren are not included in `RUSAGE_CHILDREN`; the cores column is a
lower bound there. Hydro's multiprocessing children are direct and accounted.

The 8-worker Hydro AOT thread runs use **4.05 cores** (pairs) and **3.47 cores**
(wavefront) on this 12-logical-CPU host while other workloads were active, so
threads run truly in parallel. Wall speedup is lower than core count because of
the host load, all-core frequency scaling, and barrier/synchronisation overhead.

Runtime serialization findings and effects:

* **Global container graph lock in shared-heap mode.** `container::list_set` /
  `list_items_mut` serialize mutations through `GRAPH_LOCK` in shared mode. The
  inline immediate-value list store bypasses that lock (while heap-value stores
  retain both the graph lock and insertion barrier); the inner DP cells now hold
  only immediate integers, so list reads/writes no longer serialize across
  threads. Before the inline paths every cell read/write was a runtime call,
  making the parallel variants contend on the runtime's dispatch/root locks.
* **Per-row tuple allocation in shared mode.** `previous, current = current,
  previous` used to allocate a tuple and call `unpack_seq`/subscripts on every
  outer row (2500 allocations per pair, serialized by the shared heap lock). The
  direct tuple-swap lowering removes those allocations; wall/CPU effect in the
  2500-char pairs benchmark was small (~1–2%) because inner cells dominate, but
  it also removes GC pressure for long rows.
* **Safepoint polling overhead.** The kernel uses one inline modulo-64 check per
  backedge with the runtime call moved to an explicit cold save/reload block;
  ordinary iterations execute no safepoint call. The shared-heap safepoint fast
  path itself is a single atomic flag check when no collection is requested;
  collections were not triggered during the benchmark run.
* **Remaining limit:** heap-valued container stores (for example writing the
  tile boundary lists `bottom[idx] = new_bottom` in the wavefront worker) still
  take the runtime path with the global graph lock and insertion barrier. The
  wavefront only performs a small fixed number of these per tile, so the
  measured AOT wavefront still scales to 3.47 cores.

### Verification

* `tests/modules/fast_paths.py` (run under CPython 3.14.9, Hydro JIT and AOT via
  `scripts/module_compat.py`) covers negative/out-of-range/bool/BigInt indices,
  non-ASCII strings, str/list subclasses with overridden item methods, mixed
  `min`/`max` operands, BigInt promotion, list mutation/size growth inside
  loops, exceptions inside loops, and kernel bailout cases (type errors,
  overflow, out-of-range, mixed-number `min`).
* `tests/modules/levenshtein_parallel.py` verifies sequential, threaded and
  process pair results and threaded/process wavefront results all equal the
  sequential DP under CPython/JIT/AOT.
* `cargo nextest`, clippy and formatting are checked by the repository gate.

## Levenshtein on a quiet build server (2026-12-14)

Intel Core Ultra 7 255H (16 logical CPUs), Arch Linux, no other load, `tea build` AOT after P12.
One run per variant for the parallel table; five runs for the sequential reference.

| 25000 x 25000, sequential | Time |
|---|---:|
| Hydro AOT (5 runs: 1.59 to 1.66 s) | **1.63 s median** (~2.6 ns/cell) |
| CPython 3.14.9 | 44.3 s |

| 25000 x 25000 single, 16 workers, tile 512 | CPython 3.14.9 (GIL) | CPython 3.14.11 free-threaded | Hydro AOT |
|---|---:|---:|---:|
| sequential | 45.8 s | 52.1 s | 1.63 s |
| threads, wavefront | 54.2 s | 6.97 s | **0.41 s** |
| processes, wavefront | 5.66 s | 7.01 s | 0.51 s |

| 16 pairs x 8000 | CPython (GIL) | CPython free-threaded | Hydro AOT |
|---|---:|---:|---:|
| sequential | 73.6 s | 83.9 s | 2.72 s |
| threads | 90.2 s | 11.3 s | **0.57 s** |
| processes | 9.70 s | 11.3 s | 0.56 s |

CPython threads are slower than sequential (GIL); the free-threaded build scales but is ~14 %
slower sequentially. Hydro uses 7 to 8 of 16 cores here (wavefront/pair limits, not a GIL).
Reproduce: `compare_levenshtein.py --repeats 1 --size 25000 --pairs 16 --pairs-size 8000
--workers 16 --tile 512`. The free-threaded interpreter came from `uv python install 3.14t`.
