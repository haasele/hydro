# Forge trial: building Hydro with the Forge Rust backend

Evaluation of [Forge](https://github.com/0xtlt/forge) v0.2.0 as a replacement
for rustc+LLVM when building the Hydro workspace and, above all, the
`hydro-runtime` staticlib that Tea links into every AOT binary.

- Date: 2026-12-12
- Host: Linux 7.3.5 (CachyOS), x86_64, 12 logical CPUs, 62 GiB RAM.
  Shared with other orchestration agents; every build time below is labelled
  with the 1-minute load average at start/end.
- LLVM baseline: distro rustc 1.100.0 (`0ef1bc386`, Arch Linux).
- Forge: `forge v0.2.0 (3d67651fed3d, stable channel)`, backend for rustup
  rustc 1.100.1 (`20ddd0171`), installed isolated under `~/forge-trial`.

Hydro itself already uses Cranelift (`crates/hydro-codegen`) for Python code
generation; the Rust code is what LLVM compiles today. This trial therefore
compares the Rust build backend only.

## 1. Setup

Install root: `FORGE_HOME=$HOME/forge-trial/forge-home`, with
`RUSTUP_HOME=$HOME/forge-trial/rustup` and `CARGO_HOME=$HOME/.cargo` (registry
cache). No shell-profile changes.

- Release archive `forge-v0.2.0-x86_64-unknown-linux-gnu.tar.gz`:
  `sha256sum -c` against the shipped `SHA256SUMS.txt` → OK
  (`d7393143ce863f1f8987c6c6735146918d42846a2f5b22df7fa3643b02dabcd1`).
  The installer itself only checks this SHA-256.
- `manifest.json` OpenSSH signature (additional check, not performed by
  `install.sh`):

  ```
  Good "file" signature for releases@forge.prismsdk.dev with ED25519 key
  SHA256:5fpb1Y0tJP7e8RoNyjAgQFWKK8eUx10bqI0J1/6Tyfc
  ```

- Only one rustup toolchain is installed: `1.100.1-x86_64-unknown-linux-gnu`,
  installed with `--profile minimal`. `rustup component list --installed`
  reports exactly `cargo`, `rust-std`, `rustc`.
- `forge doctor` (run with the isolated environment):

  ```
  pass  PATH       /home/lh/forge-trial/forge-home/bin/forge
  pass  host       x86_64-unknown-linux-gnu: native Linux host, rustc loads librustc_codegen_forge.so
  pass  toolchain  1.100.1 (rustup default): rustc 1.100.1 (20ddd0171 2026-11-25)
  pass  plugin     /home/lh/forge-trial/forge-home/backend/librustc_codegen_forge.so, built for this rustc
  pass  linker     /usr/bin/cc
  pass  ccache     not on PATH: C and C++ objects are cached in /home/lh/forge-trial/forge-home/native-cache
  pass  store      /home/lh/forge-trial/forge-home/store: 531 units, 1139 files (8.25 GB), reused 0 times (default)
  Forge works (0 warnings).
  ```

Forge's documented properties relevant here (read from `README.md`,
`docs/cli.md`, `docs/architecture.md`, `docs/engineering-notes.md`,
`docs/cross-compilation.md`, `docs/rustc-tests.md`):

- The CLI is Cargo with `RUSTC_WRAPPER=forge`; `Cargo.toml`/`Cargo.lock` are
  unchanged. A crate the backend cannot compile falls back to LLVM with one
  `forge: warning:` line (or fails with `--no-llvm-fallback`).
- `crate-type = ["rlib", "staticlib"]` is supported. A profile's
  `lto = true/"fat"/"thin"` becomes Forge's own whole-program mode for
  **executables**; rustc itself is always given `lto = false`. A staticlib is
  produced as an archive of per-crate optimized objects, so Forge's
  cross-crate whole-program LTO does not run for it.
- x86-64 inline asm is supported (GPR/XMM, in place or via a SysV wrapper);
  `global_asm!` is assembled by the system assembler. `panic = "unwind"` and
  `"abort"` are supported. Build scripts stay on LLVM by design; proc-macros
  are compiled by Forge on Linux glibc hosts by default.
- Known unsupported cases include inline asm with register classes beyond
  x86-64 GPR/XMM (e.g. `portable-atomic`'s 128-bit atomics), some AVX-512
  intrinsic families, and Rust panic unwinding on Windows ARM64 MSVC.
  `-C target-cpu=native` is accepted (the unit is excluded from the remote
  store).
- std is the prebuilt LLVM-built sysroot unless `FORGE_BUILD_STD=1` is used;
  that option was not exercised (it needs `rust-src`, and the docs report
  larger/slower binaries).

Scratch space: `/tmp` is a 32 GiB tmpfs with only ~7 GiB free during the
trial (other agents' targets), so the two Cargo target directories live under
`~/forge-trial/target-llvm` and `~/forge-trial/target-forge` with symlinks
from `/tmp/forge-trial/`. All commands used `CARGO_BUILD_JOBS=4`.

The machine-wide Cargo build-slot shim was not used for the timed builds: its
two slots were held continuously by other lanes' CPython triage jobs (a trivial
`forge build` through it waited more than 3 minutes and was cancelled). Builds
were still bounded with `CARGO_BUILD_JOBS=4` and are reported with the load.

## 2. Commands

```sh
# LLVM baseline
CARGO_TARGET_DIR=$HOME/forge-trial/target-llvm CARGO_BUILD_JOBS=4 \
  cargo build --release -p hydro-runtime
CARGO_TARGET_DIR=$HOME/forge-trial/target-llvm CARGO_BUILD_JOBS=4 \
  cargo build --release --workspace
CARGO_TARGET_DIR=$HOME/forge-trial/target-llvm CARGO_BUILD_JOBS=4 \
  cargo check --workspace
CARGO_TARGET_DIR=$HOME/forge-trial/target-llvm CARGO_BUILD_JOBS=4 \
  cargo nextest run --workspace --no-fail-fast

# Forge
FORGE_HOME=$HOME/forge-trial/forge-home CARGO_BUILD_JOBS=4 \
  forge build --release -p hydro-runtime --no-store     # cold runs
FORGE_HOME=$HOME/forge-trial/forge-home CARGO_BUILD_JOBS=4 \
  forge build --release --workspace
FORGE_HOME=$HOME/forge-trial/forge-home CARGO_BUILD_JOBS=4 \
  forge check --workspace
FORGE_HOME=$HOME/forge-trial/forge-home CARGO_BUILD_JOBS=4 \
  forge test --fast --workspace --no-fail-fast -j 8 --timeout 300 --build-jobs 4
FORGE_HOME=$HOME/forge-trial/forge-home CARGO_BUILD_JOBS=4 \
  forge test --fast --release --workspace --no-fail-fast -j 8 --timeout 300 --build-jobs 4
```

Cold runs used a fresh target directory and Forge's `--no-store`, so no unit
came from the content-addressed store; each cold build compiled the same 86
crates. Incremental runs touched `crates/hydro-runtime/src/lib.rs` (mtime
only, no content change). The three cold artifacts of each backend were
byte-identical (same SHA-256), so both pipelines are deterministic here.

## 3. Build time

Wall clock, medians of three cold runs. Load is the 1-minute average at the
start of the run (LLVM / Forge); end loads are in the detail table below.

| Build | LLVM | Forge | Forge/LLVM | load at start (LLVM / Forge) |
|---|---:|---:|---:|---|
| `hydro-runtime` release, cold | 272.1 s | 116.6 s | 0.43 | 2.4–3.3 / 3.7–7.7 |
| `hydro-runtime` release, touch one file | 188.6 s | 47.8 s | 0.25 | 3.19 / 4.69 |
| `hydro-runtime` release, no-op | 0.15 s | 0.09 s | 0.60 | 3.72 / 4.72 |
| workspace release (`--workspace`) | 261.6 s | 15.7 s | 0.06 | 3.41 / 3.71 |
| workspace `check` (warm) | 42.7 s | 40.2 s | 0.94 | 3.22 / 4.07 |

Measurement detail (`load0 → load1`, seconds):

| run | load0 → load1 | wall |
|---|---|---:|
| llvm-runtime-cold-1 | 2.37 → 3.32 | 272.059 |
| llvm-runtime-cold-2 | 3.32 → 3.33 | 280.663 |
| llvm-runtime-cold-3 | 3.33 → 3.19 | 270.087 |
| forge-runtime-cold-1 | 3.72 → 7.74 | 135.603 |
| forge-runtime-cold-2 | 7.74 → 6.20 | 116.608 |
| forge-runtime-cold-3 | 6.20 → 4.69 | 113.243 |
| llvm-runtime-incr | 3.19 → 3.72 | 188.560 |
| forge-runtime-incr | 4.69 → 4.72 | 47.819 |
| llvm-runtime-noop | 3.72 → 3.72 | 0.150 |
| forge-runtime-noop | 4.72 → 4.72 | 0.090 |
| llvm-workspace-release | 3.41 → 3.22 | 261.580 |
| forge-workspace-release | 3.71 → 4.07 | 15.698 |
| llvm-workspace-check | 3.22 → 3.71 | 42.670 |
| forge-workspace-check | 4.07 → 4.18 | 40.202 |

Cold runs: LLVM 272.059 / 280.663 / 270.087 s; Forge 135.603 / 116.608 /
113.243 s. The workspace release builds reused each target directory's runtime
artifacts; the LLVM run compiled 42 crates and the Forge run 41 (the Forge
build's own summary counts 49 units, including host/proc-macro units). Forge
produced no LLVM fallback warning in any build or test run, so every Rust
target crate was compiled by the Forge backend. Build scripts (including the
`cc` compilation of `src/capi/parse.c`) ran on the host as designed.

Caveats: the toolchains differ by one patch release (1.100.0 vs 1.100.1); the
load was not identical across runs; the workspace numbers are wall clock on a
shared machine and are not a controlled microbenchmark.

## 4. Size

| Artifact | LLVM | Forge | Forge/LLVM |
|---|---:|---:|---:|
| `libhydro_runtime.a` | 145,898,968 B (139.1 MiB) | 81,891,374 B (78.1 MiB) | 0.561 |
| archive members (`ar t`) | 925 | 784 | 0.85 |
| `.text` (`size -t`) | 22,933,999 B | 25,666,992 B | 1.119 |
| `.data` | 1,642,108 B | 1,684,474 B | 1.026 |
| `.bss` | 54,551 B | 57,982 B | 1.063 |
| hello AOT binary | 29,600,312 B | 36,206,056 B | 1.223 |
| hello AOT `.text` | 24,770,438 B | 27,631,674 B | 1.116 |

The archive is 44% smaller on disk, but most of that is LLVM's embedded
`.llvmbc`/`.llvmcmd` bitcode sections (present in the LLVM objects because the
release profile sets `lto = "thin"`; absent from Forge objects). The actual
code is 12% larger, and the Tea-linked AOT binaries are 22% larger.

## 5. Correctness

| Run | Result |
|---|---|
| LLVM baseline `cargo nextest run --workspace` | 4028 tests run, 4028 passed (1 slow), 1 skipped; 80.7 s |
| Forge `forge test --fast --workspace` (debug) | 4028 tests run, 4028 passed, 1 skipped; 60.6 s |
| Forge `forge test --fast --release --workspace` | 4028 tests run, 4028 passed, 1 skipped; 32.5 s |

The skipped test is the same in all runs:
`hydro-frontend lower::tests::annotationlib_lowers_without_diagnostics`.
The debug Forge JUnit report has `tests=4029`, `failures=0`, `errors=0`
(4028 run plus the one skipped). No Forge fallback warning appeared; test
binaries contain Forge-only `__forge_alloc` symbols, so they were generated
by the Forge backend, not silently by LLVM.

Targeted areas, all passing in both debug and optimized Forge builds:

- Fiber stack switching / generators: the `core::fiber` unit tests
  (context switching via `global_asm!`, generator resume/close/yield-from,
  async generators, nested resumes, live-range stack scanning) and the
  38 test names containing "fiber" / 61 containing "generator".
- GC stack scanning and roots: `gc`, `gc_properties`, `precise_gc`,
  `precise_roots`, `stw_gc`, `concurrent_gc`, plus the inline-asm register
  dump (`spill_registers`) and stack-word load paths.
- Threads, processes and pools: `threads`, `native_concurrency`, `shutdown`,
  `pool`, including stop-the-world collection while threads allocate.
- TLS/SSL, C-extension/opaque handles, and the full runtime integration
  suite. The two HNA cdylibs were built by Forge as part of the workspace
  build; their end-to-end loading test lives in the Tea repository and was not
  exercised here.

Additional focused checks (small external crate, both backends, release):

- `catch_unwind` inside an `extern "C"` function around a panicking Rust
  function returns `Err` and the program prints `caught=42` under both
  backends.
- With `CARGO_PROFILE_RELEASE_PANIC=abort`, the same program terminates with
  exit code 134 (SIGABRT) under both backends.
- `RUSTFLAGS="-C target-cpu=native"` compiles and runs correctly with Forge.

No Forge miscompile, crash or test failure was found.

## 6. Benchmarks

Method:

- The orchestrator's `~/.cache/orch-logs/bench-window` file existed during the
  measurements (created 21:36). Before every repeat the harness verified that
  `/proc/loadavg` 1-minute load was < 3 and that `pgrep -f 'orch.py run'`
  found nothing. Observed load: 1.37–2.34; no orchestrator process ran.
- Both runtime libraries were built before the window. Tea
  (`/home/lh/Documents/GitHub/private/haasele/tea/target/release/tea`) built
  each workload twice with `--runtime-lib <llvm|forge>`; outputs were checked
  against CPython before measuring.
- The 18 runnable workloads of `benchmarks/hydro/run_micro.py` plus
  `startup_hello` were run interleaved (order alternated every repeat),
  median of 9 repeats in three independent passes and one 27-repeat pass.
  Each process ran as
  `prlimit --as=8000000000 -- timeout 300 <binary>`.
- Four workloads cannot run on this Hydro tree and were excluded; the LLVM
  and Forge AOT binaries fail identically (so this is not a Forge issue):
  `pool_map`, `pool_serial` and `pool_parallel` call `Pool.map`, which the
  current multiprocessing shim does not provide (`'Pool' object has no
  attribute 'map'`; the harness times out because the workers stay alive),
  and `process_queue` fails with `'Process' object has no attribute 'start'`.
  The Tea JIT hangs on `pool_map` as well.
- The repository's `run_micro.py` was not used directly because it hardcodes
  `target/release/libhydro_runtime.a`, builds AOT binaries inside the timed
  loop, and does not interleave two runtime variants. This harness uses the
  same workload sources and the same output verification.

Geometric mean of `forge / llvm` over the 18 workloads: **1.0249, 1.0316,
1.0407, 1.0242** in the four passes; median **1.028** (Forge 2.4–4.1% slower
aggregate, median 2.8%). Startup `hello`: 5.57–6.10 ms for LLVM and
5.40–6.11 ms for Forge across passes; ratios 0.9695, 1.0124, 0.9312, 1.0229
(parity within noise).

27-repeat pass (load 2.12–2.34), medians in milliseconds:

| workload | LLVM | Forge | Forge/LLVM |
|---|---:|---:|---:|
| while_sum | 12.32 | 11.66 | 0.947 |
| for_sum | 8.29 | 8.10 | 0.977 |
| range_sum | 14.29 | 17.50 | 1.225 |
| list_append | 54.11 | 59.00 | 1.090 |
| dict_insert | 6.92 | 6.82 | 0.985 |
| string_concat | 8.08 | 8.22 | 1.016 |
| list_comp | 13.20 | 14.32 | 1.084 |
| filter_comp | 15.66 | 16.26 | 1.038 |
| sum_genexp | 29.71 | 29.79 | 1.003 |
| map_lambda | 69.96 | 72.49 | 1.036 |
| filter_lambda | 46.86 | 45.95 | 0.981 |
| lambda_call | 40.48 | 40.68 | 1.005 |
| reduce_add | 19.90 | 23.36 | 1.174 |
| math_loop | 6.92 | 6.26 | 0.904 |
| json_dumps | 9.91 | 9.52 | 0.960 |
| json_loads | 9.25 | 9.77 | 1.056 |
| threads_serial | 33.01 | 33.04 | 1.001 |
| threads_parallel | 13.26 | 13.29 | 1.003 |
| startup_hello | 5.68 | 5.81 | 1.023 |

Individual ratios are noisy at these durations; across passes the consistent
regressions are `range_sum` (+15–22%), `reduce_add` (+17–21%),
`list_append` (+1–13%) and `list_comp` (+2–17%); `sum_genexp` and
`filter_lambda` are at parity or slightly faster with Forge, and
`threads_serial`/`threads_parallel` are at parity. `math_loop`, `while_sum`
and startup vary by several percent in both directions.

## 7. Bugs and observations

- No Forge bug, miscompile or fallback was observed. All workspace crates,
  including `hydro-runtime`, `hydro-frontend`, `hydro-codegen`, `cranelift-*`,
  `rustls`, `aws-lc-rs` and the HNA cdylibs, were compiled by the Forge
  backend.
- Pre-existing Hydro issues found while preparing the benchmark (not Forge):
  the current tree's multiprocessing shim has no `Pool.map` and no
  `Process.start`, so four `run_micro.py` workloads fail identically with the
  LLVM-built runtime and the Forge-built runtime (and hang/leak workers under
  the JIT). Repro: build `benchmarks/hydro/pool_map.py` with
  `tea build --runtime-lib <either lib>`, run it -> `AttributeError: 'Pool'
  object has no attribute 'map'`; `process_queue.py` ->
  `'Process' object has no attribute 'start'`.
- Two example programs (`examples/async_generators.py`,
  `examples/generators_async.py`) differ from the host CPython because the
  host Python fails to import `collections.abc` in this container; the LLVM
  and Forge AOT outputs are byte-identical to each other.
- The Forge build of the staticlib has no cross-crate whole-program LTO;
  this is the likely reason for the 12% larger code section and part of the
  22% larger linked binary. Forge's `FORGE_LTO=auto` only applies its
  whole-program mode to executables.
- The prebuilt backend is pinned to rustc 1.100.1; the distro toolchain
  (1.100.0) cannot load it. A Hydro/Tea Forge lane therefore needs a rustup
  or standalone 1.100.1 toolchain in addition to the current distro build.
- std remains the LLVM-built sysroot in this mode. `FORGE_BUILD_STD=1` was not
  tested (it was not installed, and Forge's docs report larger and slower
  binaries for it).

## 8. Verdict

**Runtime staticlib: technically viable, not yet a default.** Forge builds
the same `libhydro_runtime.a`, links into the same Tea AOT binaries, passes
the entire 4028-test suite in debug and release, and produces deterministic
output. Cold builds are 2.3x faster, incremental builds 3.9x faster, and the
archive is 44% smaller on disk. The costs are a 12% larger code section, a 22%
larger AOT binary, and an aggregate runtime 2.4–4.1% slower on the micro
suite (median 2.8%) with individual regressions up to 22%. That is not enough
to replace LLVM for release builds today, but it is a credible pilot.

**Whole workspace: viable for build throughput, no runtime benefit.** The
workspace builds and checks cleanly, with no fallbacks; the release build was
an order of magnitude faster in this trial, mostly from compiling
`cranelift-codegen` and the other large Rust crates. The compiler/frontend
crates do not affect Hydro AOT runtime performance.

What blocks adoption as the default:

1. The measured runtime regressions (`range_sum`, `reduce_add`, `list_append`,
   `list_comp`) and the absence of cross-crate LTO for the staticlib.
2. A hard dependency on rustc 1.100.1 plus the Forge backend, installed
   outside the distro packages; CI images and reproducibility must pin and
   verify it.
3. Supply-chain and support review: Forge is a young third-party project
   (v0.2.0, built 2026-12-11), distributed as a prebuilt plugin. The release
   has an OpenSSH signature, but `install.sh` only checks SHA-256; the
   backend runs inside every rustc invocation.
4. Only Linux x86-64 was verified here; aarch64, macOS and Windows are
   untested by this trial. Full AOT panic/abort parity on other targets and
   `FORGE_BUILD_STD` were not exercised.

Suggested next step: keep rustc+LLVM as the release/default backend, add a
non-blocking CI lane that builds `hydro-runtime` with Forge and runs the same
test suite and micro suite, and revisit once Forge's LTO/staticlib behavior
and the per-workload regressions improve.

## 9. Adopting it in Tea's embed build

Today the escape hatch works: build the staticlib with Forge, then build Tea
with `TEA_RUNTIME_LIB_PREBUILT=/path/to/libhydro_runtime.a` (or use
`--runtime-lib` at `tea build` time, as this trial did). The embedded-runtime
hash is content-based, so a different library simply invalidates the
extraction cache.

Tea's normal embed path is a nested Cargo build in `../tea/build.rs`
(`build_runtime_archive`), which runs the cargo named by `CARGO` with
`build --release -p hydro-runtime --manifest-path ../hydro/Cargo.toml
--target-dir OUT_DIR/... --locked` and strips
`MAKEFLAGS`/`CARGO_MAKEFLAGS`/`CARGO_ENCODED_RUSTFLAGS`. A native Forge path
would need:

1. An opt-in switch (e.g. `TEA_RUNTIME_BUILDER=forge`), so existing builds
   are unchanged.
2. The nested command changed from `cargo` to `forge build` (with
   `FORGE_HOME`, `RUSTUP_HOME`, the 1.100.1 toolchain and `PATH` set), or a
   `FORGE_CARGO`/`FORGE_RUSTC` pair pointing at a cargo+rustc that Forge can
   drive. Invoking `forge` directly is cleaner than exporting
   `RUSTC_WRAPPER`/`-Zcodegen-backend` into a plain Cargo invocation.
3. The build script must not strip Forge's wrapper environment, and the
   pinned toolchain must be installed in the CI image (a Hydro
   `rust-toolchain.toml` or an explicit rustup install).
4. Keeping `TEA_RUNTIME_LIB_PREBUILT` as the cacheable/CI escape hatch; it is
   already the least invasive integration and requires no Tea source change.
5. Re-running the AOT test suite after switching the embedded archive, because
   the staticlib differs in code layout and size even when tests pass.

## 10. Reproducibility notes

- Target directories: `~/forge-trial/target-llvm` (Cargo) and
  `~/forge-trial/target-forge` (Forge), symlinked from `/tmp/forge-trial/`.
- Runtime artifacts: `/tmp/forge-trial/libhydro_runtime-{llvm,forge}.a`;
  hello: `/tmp/forge-trial/hello-{llvm,forge}`.
- The build/benchmark logs, JUnit XMLs and raw benchmark JSON are under
  `/tmp/forge-trial/` in the trial session (`measurements.jsonl`,
  `logs/`, `bench-results.json`, `forge-junit.xml`,
  `forge-release-junit.xml`).
- No source changes were made; this report is the only committed file.
