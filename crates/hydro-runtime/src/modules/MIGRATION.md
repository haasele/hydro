# T015 migration inventory (temporary — delete before closure)

Baseline: `mod.rs` is 39,985 lines (production 1–28,906, tests 28,907–39,985).
`registry.rs`/`build.rs` already own directory modules; this plan moves every
remaining inline module group into `modules/<name>/` and leaves only shared
glue in `mod.rs`. Behaviour must stay byte-identical; no IR/ABI changes.

## Dispatcher surfaces that must end up registry-only

| function | lines (baseline) | remaining responsibility |
|---|---|---|
| `module_get_default_named` | 4079–4327 | `__name__`/`__dict__`/spec/loader, alias delegation, registry hooks, nested modules, spec function/constant lookup, supplemental, globals, PEP 562 |
| `supplemental_value` | 4433–4474 | delete; served by DEF `getattr` hooks |
| `dispatch_kw` | 4802–4932 | ntpath special case + alias + registry hooks + generic error |
| `dispatch` | 5532–5593 | ntpath special case + alias + registry hooks + generic error |
| `runtime_extra_constant` | 7503–7528 | delete; served by DEF `constant` hooks |
| `constant_value` | 8149–8343 | registry hooks + generic `missing_attribute` |
| `supplemental_function` | 3749–3763 | look up registry `function_spec` (fallback for inspect during migration, then sole source) |
| `module_dict` | 4482–4544 | spec names + registry `names` hook (unchanged) |

Legacy match arms to delete from the dispatchers (module → new owner):

math, operator/_operator, runpy, time/_time, _thread, rich.status, threading,
queue/_queue, multiprocessing/_multiprocessing, pickle/_pickle, html, json/_json,
csv/_csv, io/_io, os, os.path, random/_random, pathlib, platform, faulthandler,
statistics/_statistics, dataclasses, contextlib, plus class arms in
`module_get_default_named`/`constant_value`/`runtime_extra_constant`/
`supplemental_value` for csv/io/pickle/random/threading/contextlib/pathlib/time/
math/dataclasses/os/json/asyncio.events.

## Ownership map (production)

Blocks are contiguous baseline ranges; helper lines are exact fn ranges.

| owner (dir) | inline group | shared helpers it needs |
|---|---|---|
| `math` | 11889–12737 (`domain_error`…`floor_sqrt_int`; `math_*`) | `number` (helpers), `encode_int`, `failed`, `missing_attribute` |
| `operator` | 12961–13272 (`exact_index_value`…`operator_count_of`) | `encode_int`, `missing_attribute` |
| `csv` | 17803–18623 (`CSV_*` consts, dialect struct/statics, `csv_*`) | `encode_int`, `missing_attribute` |
| `random` | 10369–11401 (`GLOBAL_RANDOM`, `choices_*`, `*_random*`, `random_call`) | `number` (helpers), `range`, `encode_int`, `missing_attribute` |
| `json` | 18667–19586 (incl. `push_scalar`, `JsonParser`) | `encode_int`, `missing_attribute`, `serialize` |
| `dataclasses` | 9829–10324 | `encode_int`, `missing_attribute` |
| `contextlib` | 8435–9828 | `encode_int`, `missing_attribute`, core module-namespace helpers |
| `pathlib` | 11402–11509 (incl. `pathlib_construct`) | `missing_attribute` |
| `statistics` | 11781–11885 | `missing_attribute`, helpers `number` |
| `platform` | 11656–11780 (`platform_call`) | helpers `platform_*`, `number`, `range`, `missing_attribute` |
| `html` | 18624–18666 | `missing_attribute` |
| `rich` | 15334–15380 | `missing_attribute` |
| `queue` | 16562–16579 | `thread` helpers |
| `multiprocessing` | 16580–16666 | `thread` helpers, os `cpu_count` helper |
| `runpy` | 25245–25251 + 25339–25468 | core namespace/sys registry helpers; `importlib::runpy_call*` |
| `time` | 13273–14907 (clock statics, struct_time, strptime tables) | `os_error_from_io`, `number`, `encode_int` |
| `pickle` | 16667–17802 | io `tw_file`/`io_data`/`io_pos`/`io_set_pos`/`io_open_check`; core registry |
| `io` | 26356–28906 (minus os-tail helpers) | `os_path_os_string`, `os_fspath` helper, `missing_attribute`, core |
| `_thread` (dir `_thread`) | 14908–15333 | `encode_int`, `missing_attribute` |
| `threading` | 15381–16561 | `_thread` helpers, `encode_int`, `missing_attribute` |
| `faulthandler` | 11641–11655 | `missing_attribute` |
| `sys` | 6966–6968, 7150–7177, 7483–7502, 7529–7673, 7923–7931, 8762–8774, 10325–10333, 10351–10368, 25469–26355 | core registry/path helpers |
| `unittest` | 5594–6020 | `encode_int`, `missing_attribute` |
| `socket` | 6020–6030 (`socket_error_class`) | `encode_int` |
| `http` | 6414–6613 (`HTTP_STATUSES`, `http_status_*`) | `encode_int`, `range` |
| `functools` | 12738–12960 | `encode_int`, `missing_attribute`, `failed` |
| `itertools` | 4936–5471 | none (core `serialize`?) |
| `collections` | 6882–6886, 8347–8434 | `registry_lookup` |
| `future` | 8042–8148 | `encode_int`, `heap`, `value` |
| `codecs` | 7529–7621 (`codecs_codecinfo_class/new`) | `encode_int`, `heap`, `value` |
| `builtins` | 5472–5531 (`builtins_dispatch*`) | core builtins |
| `importlib` | 7935–7943, 25263–25337 (`importlib_gcd_import`) | core registry, importlib_util/machinery |
| `importlib_machinery` | 7674–7922 (`importlib_bootstrap_external_call`, `path_argument`, `bootstrap_write_atomic`), 7951–7959 | helpers `os_error_from_io`, `os_fspath` |
| `os` | 19587–20365 (os.path), 20366–20922 (structseq engine+layouts+stat helpers), 20923–25244, 28843–28906 (os tail: cpu/umask/parent/getenv; `parse_mode` stays io) | helpers `structseq`, `platform_*`, `namedtuple`, `os_error_from_io`, `cpu_count` |

## Shared helpers (moved first; old names re-exported from `mod.rs` during migration)

New `modules/helpers/` (no manifest; registry test allow-lists it):

- `helpers/numeric.rs`: `number` (11898–11907)
- `helpers/platform.rs`: `platform` (10351–10361), `read_trimmed`, `platform_system`,
  `platform_machine`, `platform_release`, `platform_version`, `platform_node`,
  `platform_processor`, `platform_system_alias`, `platform_python_build`,
  `platform_uname`, `cpu_count`, `process_cpu_count`
- `helpers/platform_uname.rs`: `uname_result`, `platform_uname_result`,
  `namedtuple_result`, `uname_len`, `platform_uname_len`, `uname_getitem`,
  `platform_uname_getitem`, `uname_field_at`
- `helpers/oserr.rs`: `os_error_from_io`
- `helpers/paths.rs`: `os_fspath`
- `helpers/structseq.rs`: `StructSeqLayout`, `STAT_RESULT_LAYOUT`,
  `RUSAGE_LAYOUT`, `INT_INFO_LAYOUT`, `STRUCTSEQ_VALUES`, `structseq_*`
- `helpers/mod.rs` declares the modules.

`mod.rs` keeps `pub(crate) use helpers::<topic>::*;` re-exports until the final
sweep so every existing call site (`crate::modules::number`, `search_path`, …)
keeps compiling.

## Supplemental table (baseline 239–3748, 627 entries → 3,510 lines)

Entries move into the owning directory as a `specs.rs` static table plus
`pub(crate) fn function_spec(name) -> Option<&'static FunctionSpec>` wired into
`DEF.function_spec`. Counts: unittest 306, collections 153, curses 61, io 49,
random 25, _testbuffer 21, sqlite3 19, array 17, _multibytecodec 15, sys 12,
pickle 10, http 8, abc 4, types 2, re 2, os 20 (incl. structseq/DirEntry/
Scandir/popen), functools 3, builtins 3, time 6, runpy 2,
itertools 1, binascii 1, csv 1, suggestions 1, importlib 1, _frozen_importlib 1,
importlib.machinery 1, collections.defaultdict/deque/ChainMap 3.
`mod.rs`'s `supplemental_function` consults `registry::lookup(module)` after
the (temporarily still present) table.

## Test ownership (baseline 28,907–39,985)

Tests move with their owner's `tests.rs`; cross-cutting tests stay in `mod.rs`.
Per-owner test names are generated from `/tmp/test_by_owner.txt` during
dispatch. Keep in `mod.rs`: cache/registry/alias/module-attribute/GC/dispatch
architecture tests, `stdlib_import_fixes_resolve`, `native_compression_*`,
`readline_curses_*`, `zstd_sha3_*`, `dbm_*`, `hashlib_*`, `import_fixups_*`,
`new_stdlib_surfaces_*`, `math_operator_pickle_functools_and_io_primitives`,
`sidecar_*`, `argparse_*`, `asyncio_*`, `datetime_*`, `typing_*`, `token_*`,
`frame_trace_*`, `faulthandler_*` (until its dir exists), `re_*`.

## Hook contract per moved module

- call: positional adapter with the legacy signature.
- call_kw / call_module / call_kw_module: only where the legacy arm had
  spelling/class/keyword handling (io, csv, pickle, random, threading, sys,
  os/os.path, unittest, socket/http, runpy, functools, itertools, builtins,
  codecs, future, collections).
- constant/constant_module: every arm removed from `constant_value`,
  `runtime_extra_constant` and the class-valued arms.
- getattr/getattr_module: every arm removed from `module_get_default_named` and
  `supplemental_value` (class values, `random.*` proxies, pickle classes, io
  class aliases, csv classes, os/runpy function values).
- function_spec: the moved supplemental entries.
- names: only where `vars(module)` already listed the names (pickle, unittest
  etc. rely on the spec; do not add names the old code did not expose).

## Batches

- A0: helpers/ extraction (one agent).
- A1 (parallel): math, operator, csv, random, json, dataclasses,
  contextlib, pathlib, statistics, platform, html, rich, faulthandler, queue,
  multiprocessing, runpy, functools, itertools, collections, future, codecs,
  builtins, unittest, socket, http, abc/types/re/binascii/suggestions/
  curses/array/testbuffer/sqlite3/codecs_native supplemental dispersal.
- A2 (parallel): time, io, pickle, _thread/threading/queue(consumers),
  sys, importlib/importlib_machinery (bootstrap), asyncio.events constant.
- Orchestrator after each batch: remove moved fns/statics/tables and dispatcher
  arms/tests from `mod.rs`, remove moved supplemental entries, add re-exports,
  keep registry tests green (extend allow-list for `helpers`), then gate.
- B: os/os.path/popen/stat_result/structseq layouts/constants/tests.
- C: final sweep — remaining helpers, empty SUPPLEMENTAL table deletion,
  `supplemental_function` registry-only, dead code, final gates, delete this
  file.

## Risks

- Registry hooks run after `alias_target`; spelling-sensitive behaviour must use
  `*_module` hooks (`_io`, `os` vs `os.path`).
- `module_get_default_named` resolves constants before `constant_value` for
  runtime-only names; DEF `constant` hooks must return every previously special
  value (os flags, pickle protocol/opcode, math constants, time constants).
- `module_dict` enumerates spec names + DEF `names`; do not change what
  `vars(module)` lists.
- Tests in child modules can use `use super::*;` (verified: it imports parent
  private helpers and `use` bindings). Cross-directory APIs need `pub(crate)`.
- No IR/ABI changes, no new dependencies, no panics in extern "C".
