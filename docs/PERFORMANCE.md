# Hydro Performance Notes

This file records measured profiles and the optimizations behind them. Numbers
are from the host used for the P12 slice (Linux x86-64, 12 logical CPUs, 2026-12-14);
wall-clock runs are medians unless stated otherwise. Callgrind instruction counts
are deterministic and are the primary before/after comparison; wall time moves
with host load and Turbo frequency.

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
