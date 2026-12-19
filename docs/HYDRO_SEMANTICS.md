# Hydro Semantics

> **Status: HS1, HS2, HS3, HS4, HS5 and HS5b implemented.** HS1 delivers the mode, `hydro.toml`, the
> init scaffolding API, the layer checker and the static dependency graph. HS2 adds `run` syntax,
> the composable registry and the application entry point. HS3 adds the opt-in runtime execution
> graph, static source-map provenance, graph-linking/Mermaid tooling and the Tea contract. HS4
> adds the deterministic convention proposal, the `[conventions]` table, per-rule severities,
> closed-world graph rules and `--fix` suggestions. HS5 adds graph-based dead-code elimination
> (reachability pruning, `[build] prune`, the deterministic `.hydro/graphs/pruned.json` report
> and codegen function sections) in Hydro-native mode only; HS5b makes the reachability pass
> precise (scoped per-function dynamic access, stdlib/module reachability, size attribution,
> cold-function size tier and the link-level contract). This document is the contract those
> slices implement; update it together with the code. Nothing here changes the default
> Hydro/Python behaviour.

Hydro Semantics is an **opt-in second semantics mode**. Its purpose is to make the place of every
piece of code predictable: where a thing is *defined* and where it is *called* are fixed by the
project layout, enforced by the compiler instead of by convention. The default mode
(`PythonCompatible`) stays exactly what it is today.

## Activation

- `--use-hydro-semantics` on every Tea command that checks, compiles or runs Hydro code
  (`infuse`, `steep`, `brew`, `build`, `check`, `test`, `pytest`, `repl`, and `run`). Plain
  `tea run app.py` keeps delegating to CPython via uv; `tea run --use-hydro-semantics app.py`
  uses the Hydro engine. The flag is never forwarded to the program.
- `semantics = "hydro"` in `hydro.toml` (project-wide).
- The mere presence of `composables/` or of a `hydro.toml` without that key activates nothing, and
  there is no environment variable.
- The mode is part of every compile cache key and is stored in AOT artifacts; a mismatching
  artifact is a diagnostic.
- `tea init --use-hydro-semantics` creates the layout with example code and a `hydro.toml`.

## Project layout

```
project/
├── composables/      all functions (def), auto-discovered, globally addressable
│   ├── auth.py
│   ├── network/reuse_tcp.py
│   └── decorators/retry.py
├── models/           all types, one sub-directory per kind
│   ├── classes/  dataclasses/  enums/  protocols/  typeddicts/  exceptions/
├── executors/        executable application code; calls composables
│   └── main.py       the global application entry point
├── connectors/       joins executors and composables: run + control flow only
├── api/              interfaces and middleware
└── hydro.toml
```

Every kind of thing has exactly one home:

| Thing | Where |
|---|---|
| free functions (behaviour), decorators | `composables/` (decorators in `composables/decorators/`) |
| classes, dataclasses, enums, protocols, TypedDicts/NamedTuples, exception classes | `models/<kind>/` |
| code that actually calls and runs | `executors/` |
| orchestration between executors and composables | `connectors/` |
| interfaces, CLI, middleware | `api/` |

Rules:

- `def` is allowed **only** in `composables/` (methods inside a class in `models/` and lambdas are
  part of their construct and stay allowed). `class` is allowed **only** in `models/`.
  `executors/` and `connectors/` contain neither.
- A composable file may hold any number of public functions; splitting is free, never required.
  Names starting with `_` are private to the file.
- `models/<kind>/` is checked: a `@dataclass` in `classes/` is an error. The kind directory is not
  part of the namespace (`models/dataclasses/user.py` is `models.user`); duplicate names across
  kinds are errors. `models/` depends on itself and the stdlib only and is usable from every layer.
- Only the five root directories are checked. `tests/`, `scripts/`, vendored code and
  site-packages are not subject to these rules.

## Dependency direction

```
api -> connectors -> executors -> composables
          \----------------------->/
```

`connectors` may run composables directly; `executors` use composables only; nothing depends on
`api`. Violations and cycles are errors with file and line.

## Interface bindings (`api/`): references, not calls

> **Status: design (queued as HS6); not implemented yet.** It closes a gap left by HS1-HS4: how a
> framework handler such as FastAPI's `@app.get("/users")` fits the layers.

A handler is behaviour, so it is a **composable** (`composables/users.py` with
`def list_users() -> list[User]`; its types are `models/`). *Binding* it to a route is
configuration, not behaviour, and lives in `api/`. Two facts drive the rule:

- `run name(): body` is `def` plus an **immediate call** and is file-local. `@app.get(...)` over a
  `run` would execute the handler once at import and register its result, so `run` is never used for
  handlers.
- A framework decorator needs the framework object (`app`). Composables are the lowest layer and
  must not know it (`api -> connectors -> executors -> composables`).

Rules:

1. **References are allowed in `api/`, calls are not.** A composable address used as a *value*
   (`users.list_users`, not `users.list_users()`) may appear in `api/` registration statements, for
   example a route table or `app.add_api_route("/users", users.list_users)`. Calling a composable
   from `api/` stays `HYD0504`; calls still go through `connectors/`.
2. **A reference outside `api/` (and outside decorator position) is `HYD0507`**, so a composable
   cannot be smuggled into a layer that must not use it.
3. **Decorator syntax stays possible without leaking `app`:** a decorator composable such as
   `composables/decorators/route.py` (`route("GET", "/users")`) only records metadata (method, path)
   in a registry table; `api/` hands that table to the framework. The decoration is data; the
   framework object stays in `api/`.
4. **Creating the framework object** (`FastAPI()`) is a call, so it happens in `connectors/` (or the
   executor entry) and the object is passed to `api/`.
5. **The static graph records references as edges** (kind `reference`), next to `run` calls and
   decorator uses. Reachability analysis (graph-based pruning, HS5) and the dead-code rule `HYD0502`
   treat a reference as a use; without this a handler registered only by reference would be
   removed.

| Code | Meaning |
|---|---|
| `HYD0507` | A composable address is used as a value outside `api/` registration or decorator position. |

## Composables and `run`

Composables need no import. Their namespace is the directory path plus the file name; the address
is `<path>.<function>`: `composables/auth.py` with `def login` is `auth.login`,
`composables/network/reuse_tcp.py` with `def connect` is `network.reuse_tcp.connect`. File names use
`_`, not `-`. When a file contains a function named like the file, the path alone is a shorthand
(`network.reuse_tcp` is `network.reuse_tcp.reuse_tcp`). Any ambiguity is an error, never a random
pick. Registration reads signatures statically and never executes a function body.

`run` is a native construct, not a function:

```python
conn = run network.reuse_tcp(host="localhost", port=8080)   # call a registered composable

run startup():                                              # define and execute in one snippet
    print("starting")
```

`run name(): body` is exactly `def name(): body` followed by `name()`. Such a name is **file-local**:
it may run repeatedly within the file, any use from another file (import, registry, `run ns.name`)
is an error telling the user to write a composable instead.

`executors/main.hy` is the predefined global entry point (`[app] entry` in `hydro.toml`), so `tea
build`/`tea brew` can build the whole application from it.

## Source extension `.hy`

Inside a Hydro Semantics project (a directory with `hydro.toml` or `composables/`) sources use the
`.hy` extension: `composables/greeting.hy`, `executors/main.hy`, `models/classes/user.hy`.
`tea init --use-hydro-semantics` scaffolds `.hy` files. The extension is reserved for this mode:
registry, layer checker, naming conventions, entry resolution (`[app] entry`, targets) and module
imports all accept `.hy`, preferring it over `.py` for the same module; plain `.py` files stay valid
inside a project. `tea fmt` formats `.py` as Python and `.hy` with the additional rule that `run`
is followed by exactly one space. The IDE extensions (`tea-editors`: VS Code, IntelliJ IDEA, Zed)
highlight `.hy`, complete composable addresses after `run`, and complete `hydro.toml` sections,
keys and values.

## `hydro.toml`

```toml
[project]
name = "demo"
semantics = "hydro"          # absent: the mode is not activated by the file

[types]
mode = "strict"              # strict | implied | none (see STRICT_TYPING.md)

[app]
entry = "executors.main"

[build]
prune = true                 # graph-based dead-code pruning (default true)

[targets.dev]                # named way to run or build the project
mode = "infuse"              # infuse (default) | brew
args = ["--verbose"]         # extra program arguments

[targets.release]
entry = "executors.main"     # dotted module or project-relative .py path; default: [app] entry
mode = "brew"
output = "dist/app"          # brew only, relative to the project root
```

### Targets

`[targets.NAME]` tables name a run or build. `NAME` uses letters, digits, `_` and `-`; `entry`, `mode`,
`output` and `args` (a one-line array of quoted strings) are the only keys; duplicates and unknown
keys are `HYD0401`. Tea resolves them (`tea infuse dev`, `tea run dev`, `tea brew release`):

- A file or path argument always wins over a target of the same name.
- `tea infuse` and `tea run` without an argument run the `default` target, else `[app] entry`
  (`tea run` only inside a Hydro project, otherwise it stays `uv run`).
- A target runs only in its own mode: `tea infuse release` (a `brew` target) and `tea brew dev` (an
  `infuse` target) are usage errors that name the right command.
- `tea brew NAME` builds the whole application when the target's entry is `[app] entry`, otherwise
  that single file, and writes to `output` unless `-o` is given.
- `tea run NAME` runs a Hydro target before falling back to a `uv run` script of that name.
- `tea init --use-hydro-semantics` also writes a minimal `pyproject.toml` (never overwriting one), so
  `tea sync`, `tea add` and `uv sync` work.

`[build] prune` is a bare boolean (`true`/`false`); any other value or key is
`HYD0401`. It only has an effect in Hydro-native projects. The API opt-out is
`CompileOptions::prune(false)`; either `prune = false` or the API option
disables pruning (and suppresses `pruned.json`), leaving the pre-HS5 output
byte-for-byte unchanged.

Precedence for typing: module pragma > `hydro.toml` > default.

The parser is strict: unknown sections, unknown keys, duplicate keys, unknown
`semantics`/`types.mode` values and malformed lines are errors. `semantics` is
accepted in `[project]` (as shown) or as a top-level key; a `hydro.toml` without
the key activates nothing. Project-root discovery walks up from the entry file
to the directory containing `hydro.toml`.

## Diagnostics (`HYD04xx`)

Hydro-semantics diagnostics use their own stable block. Like every other
diagnostic they are rendered cargo-style with an exact span and an optional
`help:` line; the JSON form is unchanged.

| Code | Meaning |
|---|---|
| `HYD0401` | Malformed `hydro.toml`, unknown section/key/value, duplicate key, or a refused `init` overwrite/IO failure. |
| `HYD0402` | `def` outside `composables/` or `class` outside `models/` (methods inside a model class and lambdas stay allowed). |
| `HYD0403` | Invalid or ambiguous composable address; `run` misuse; explicit import of a composable; direct execution of a composable file. |
| `HYD0404` | Model kind mismatch (`@dataclass` under `classes/`, …) or one model address defined in more than one kind. |
| `HYD0405` | Dependency direction violation; the help names the allowed targets for the importing layer. |
| `HYD0406` | Dependency cycle; the span points at the import that closes the reported cycle. |
| `HYD0407` | An AOT artifact was built for a different semantics mode than the current compilation. |
| `HYD0501` | A name does not follow the configured convention style for its kind/category. |
| `HYD0502` | A composable is never referenced by the closed project world (dead code). |
| `HYD0503` | Two composables have the same or a near-identical signature. |
| `HYD0504` | A `run` call skips a layer of the dependency direction (`api`/`models` calling composables directly). |
| `HYD0505` | A namespace mixes annotated and unannotated public composables. |
| `HYD0506` | An invalid `[conventions]` key, naming style or severity. |

## Implemented status (HS1/HS4)

- `hydro_ir::SemanticsMode` has `PythonCompatible` (default) and `HydroNative`.
  `CompileOptions::semantics` carries it; the default pipeline output is
  unchanged.
- `hydro_frontend::config` discovers and strictly parses `hydro.toml`.
  `check_file_with_options` activates Hydro semantics from the explicit option
  or from `semantics = "hydro"`; `check_file_resolved` is the Tea-side
  convenience for the configuration half of the contract. The explicit flag
  `--use-hydro-semantics` maps to `CompileOptions::with_semantics(HydroNative)`
  in Tea; there is no environment variable.
- `hydro_frontend::layers::check_project` validates the five root directories,
  model kinds, composable addresses, dependency direction and cycles. It writes
  `.hydro/graphs/dependencies.json` and `dependencies.mmd` for valid and
  violating projects. Files that fail to parse are left to the compiler's
  syntax diagnostics.
- `hydro_frontend::project::init_project`/`scaffold_files` write the example
  layout, refuse to overwrite, and validate their own output with the layer
  checker. The example lives in one place so HS2 can replace the ordinary
  composable call with `run`.
- `hydro_codegen` exposes the mode in the AOT cache key and embeds a
  `.hydro.aot` metadata marker in Hydro-native objects
  (`check_aot_semantics` rejects a mismatch with `HYD0407`). Default objects are
  byte-for-byte unchanged. `hydro_interp::InterpOptions` and the JIT entry point
  carry the same mode for symmetry.
- Hydro-native project compilation adds the project root to the module search
  path, so a project module can still resolve ordinary `models/` imports from
  `executors/`; HS2's scaffold uses `run` and needs no composable import.

### HS2: `run`, registry and application entry point

- **Grammar.** `run` is a contextual keyword only in `HydroNative`. The
  ordinary Python parser is untouched, so `run` remains an identifier in the
  default mode and in explicit `PythonCompatible` compiles. In Hydro mode the
  lexer token is rewritten with the **same byte span**: `run composable(...)`
  becomes an `await` token (the AST marker `hydro_frontend::run_syntax` looks
  for), and `run name():` becomes a `def` token. That keeps every diagnostic,
  traceback and source map on the original text. Any other use of `run` is a
  keyword diagnostic. The forms are exactly (a) a registered composable call,
  usable as an expression, and (b) `run name(): body`, which lowers to the
  definition followed by an immediate `name()` call.
- **Registry.** `hydro_frontend::composables::Registry` scans `composables/`
  recursively, parses signatures only (bodies are never executed), and maps
  `<path>.<function>` plus the file shorthand when the function matches the
  file name. `_`-prefixed functions/path components are private. Files below
  `composables/decorators/` are usable as decorators without an import
  (`@decorators.retry`). Clashing addresses are ambiguous and rejected with
  `HYD0403`; no random pick exists.
- **Lowering and IR.** A `run` call is rewritten to an ordinary imported
  function call; `run name():` becomes a normal function definition plus a
  call. The injected import is placed after the module docstring and
  `__future__` imports, so it is bound before the first decorator/run executes.
  No IR node or ABI entry was added: `hydro-ir`, the interpreter and Cranelift
  codegen execute the same `Call`/`Function` nodes as hand-written code, which
  is why interpreter, JIT and AOT results are identical.
- **Static call checks.** Arity and keyword binding are validated against the
  registry signature before lowering (unknown keyword, duplicate binding,
  missing required parameter, too many positional arguments). In
  `strict`/`implied` mode a literal argument is also checked against a simple
  annotation (`int`, `str`, `float`, `bool`, `bytes`, `None`).
- **Errors.** A `run name():` function is file-local: importing it from another
  file or addressing it through `run` is an error that tells the user to write
  a composable. Ordinary Python imports of `composables...` (including relative
  imports inside `composables/`) are errors. Executing a composable file
  directly is an error.
- **Entry point.** `hydro_frontend::compile_project(root)` reads `[app] entry`
  (default `executors.main`), resolves it below the project root and compiles
  the entry together with everything reachable through imports and `run`.
  `init_project` now scaffolds `print(run greeting("Hydro"))`.
- **Coverage.** Frontend tests cover every form and error; JIT, AOT and the IR
  interpreter run the same `run` application and agree. A default-mode
  program that uses `run` as an ordinary variable is unchanged.

### HS3: runtime graph, provenance and graph tooling

- **Opt-in, compiled out.** `CompileOptions::graph` (default `false`) is the
  single switch. When it is false no tracing statement, wrapper or runtime
  import is generated at all, so the compiled program is exactly the HS2
  lowering; there is no per-call branch to pay. `CompileOptions::with_graph(true)`
  turns it on. `compile_project_with_options` forwards the flag through the
  project entry point; `compile_project` keeps the default (off).
- **Generated wrapper.** For every instrumented `run`, the frontend emits an
  ordinary module-level function (and, for `run name():`, a file-scope function
  next to its definition) that calls `_hydro_graph.enter`, delegates to the
  resolved composable with `*args`/`**kwargs`, sets an explicit success flag and
  calls `_hydro_graph.exit` in a `finally` block. These are ordinary IR
  `Call`/`Try`/`Assign` nodes: the interpreter, JIT and AOT run the same code,
  and no IR node or ABI entry was added. The sink itself lives in
  `hydro-runtime::modules::_hydro_graph`; codegen was not changed.
- **Records.** The sink appends flat JSON objects, one per line, to the path
  baked into the wrapper (`.hydro/graphs/execution.ndjson` below the project
  root). A `start` carries `seq`, call-site `id`, `address`, `caller_file`,
  `caller_line/col/end_line/end_col`, `callee_file`,
  `callee_line/col/end_line/end_col` and `depth`; an `end` carries `seq`, `id`,
  `depth`, `status` (`ok`/`failed`) and, on failure, the exception type in
  `error`. There are no timestamps, so a single-threaded run is byte-for-byte
  deterministic. `depth` is the number of enclosing instrumented `run` frames
  on the current thread. A hard abort leaves the last `start` without its
  `end`; consumers treat that as aborted. The original source is never
  rewritten.
- **Provenance.** `prepare_module` records every resolved `run` call in
  `HydroModule::provenance`; a Hydro-native compile writes
  `.hydro/graphs/provenance.json` (deterministic order) before lowering. The
  file is flat and stable: `version`, then `calls` with `id`, `kind`
  (`composable`/`local`), `address`, `caller_*` and `callee_*` positions
  (1-based, exclusive end column). The `id` is shared with the runtime records.
  `provenance::read` parses it and `provenance::annotate` renders an on-demand
  copy with `# SOURCE: <callee file>` above each call; the file on disk is not
  touched.
- **Graph tooling.** `hydro_frontend::graphs` reads the NDJSON stream
  (`read_execution`), exports the runtime call graph as Mermaid
  (`execution_to_mermaid`, `.hydro/graphs/execution.mmd`) and links it onto the
  static dependency graph (`LinkedGraph::build`, `write_reports`,
  `.hydro/graphs/linked.json` + `linked.mmd`). Linked node ids are exactly the
  project-relative file paths used by `dependencies.json`; edges aggregate the
  observed runtime calls as `{from, to, calls}`. Ordering is sorted and
  deterministic. The layer checker now parses Hydro-native `run` syntax (and
  does not treat `run name():` as an ordinary `def`), so files that use `run`
  appear in the static graph.
- **Tea contract.** Tea owns the CLI; the frontend API is the contract:
  - `--use-hydro-semantics` maps to
    `CompileOptions::with_semantics(SemanticsMode::HydroNative)`.
  - A graph flag (recommended spelling `--graph`, alias `--execution-graph`)
    maps to `CompileOptions::with_graph(true)` on `infuse`/`steep`/`brew`/
    `build`/`check`/`test`/`pytest`/`repl`/`run`; it is never forwarded to the
    program.
  - `tea init --use-hydro-semantics` calls `init_project`/`scaffold_files`.
  - A graph command reads `.hydro/graphs/dependencies.json` (or
    `check_project`), reads `execution.ndjson` with
    `graphs::read_execution`, prints/renders `execution_to_mermaid`, and calls
    `graphs::write_reports` to refresh `linked.json`/`linked.mmd`.
  - An annotate command reads `provenance.json` with `provenance::read` and
    prints `provenance::annotate`; it never writes the source file.
  - The graph output path is derived from the project root at compile time; no
    environment variable or global mode is required.

Still open: nothing in the HS1–HS3 contract. Tea's CLI flags and commands remain
Tea-side work; the frontend API above is their entry point.

### HS4: deterministic conventions

There is no hidden learning in the compiler. `suggest_conventions(project)`
computes a **proposal** once from the existing project; `check_conventions`
enforces **only** the `[conventions]` table in `hydro.toml`. Writing the table is
an explicit confirmation step, so builds stay reproducible and a proposal has no
effect until it is written.

- **Proposal.** For each kind (`composables`, `models/<kind>`, `executors`,
  `connectors`, `api`) and category (`functions`, `classes`, `variables`,
  `constants`, `files`, `directories`) the detector records the distinct names,
  the exact counts per style and the outliers of the dominant style. A style is
  proposed only for a strict majority of at least two names; ties and single
  samples are reported but not proposed. There are no percentages or confidence
  numbers. `Proposal::render()` is the human view and `Proposal::to_toml()`
  renders the canonical table.
- **Styles.** `snake_case`, `pascal_case`, `upper_snake_case`, `camel_case` and
  `kebab_case` are recognized. A module- or class-level literal binding is a
  constant; every other collected binding is a variable (function locals are not
  profiled). `models/<kind>/` is one kind per directory.
  Directory and file names use `_`, not `-`; a kebab-case majority is therefore
  reported but never proposed.
- **Configuration.** The table is strict like the rest of `hydro.toml`:

  ```toml
  [conventions]
  composables.functions = "snake_case"
  composables.files = "snake_case"
  models.classes.classes = "pascal_case"
  executors.variables = "snake_case"

  severity.naming = "warn"
  severity.unused_composable = "warn"
  severity.duplicate_signature = "warn"
  severity.layer_skip = "error"
  severity.return_annotation = "warn"
  ```

  Naming keys are `<kind>.<category>` (the category is the last component).
  Severity keys are `severity.<rule>` (a bare rule name is accepted as an
  alias). Severity values are `error`, `warn`, `note` and `off`; absent rules
  use the conservative defaults shown above. `error` fails a build, `warn` only
  with an explicit `--deny`, and `note`/`off` never fail. Unknown keys, styles
  and severities are `HYD0506`. Only the categories that apply to a kind are
  accepted (`functions` only for `composables`, `classes` only for
  `models.<kind>`).
- **Closed-world rules.** These use the five checked roots and the `run`
  registry; nothing outside them is guessed:
  - `HYD0502` unused composables: no `run` call, decorator reference or
    same-file direct call reaches the definition. Both the full and the file
    shorthand address count.
  - `HYD0503` duplicate/near-duplicate signatures: composables with the same
    annotated parameter shape and return annotation; a near duplicate differs
    only in parameter names. Signatures without any annotation are not grouped.
  - `HYD0504` layer-skipping `run` calls: the caller role must be allowed to
    depend on `composables` by the HS1 direction. `api` and `models` calls must
    go through `connectors`/stay inside `models`.
  - `HYD0505` inconsistent return annotations: a composable namespace (file)
    mixes annotated and unannotated public functions. If the annotated
    functions share one annotation, the fix inserts it.
- **Suggestions and `--fix`.** Findings carry the S2 suggestion type
  (`start`/`end`, verbatim `replacement`, `applicable` flag, owning `file`).
  Renames of functions/classes/variables are machine-applicable and update the
  declaration plus the resolvable references (`run` addresses, decorators,
  same-file uses, class imports). File/directory renames and shorthand-address
  cases are reported-only because renaming them cannot be expressed as a safe
  source edit. `apply_convention_suggestions` applies the applicable edits per
  file; re-running the check is the round-trip verification.
- **Tea contract.** Tea owns the CLI:
  - `tea lint --init-conventions [--use-hydro-semantics]` calls
    `suggest_conventions` and prints `Proposal::render()`; nothing is written.
  - `tea lint --init-conventions --write` calls `write_conventions` after the
    explicit confirmation flag. Existing `severity.*` lines are preserved.
  - `tea lint --use-hydro-semantics` calls `check_conventions`, renders the
    findings in the normal diagnostic format with the severity, and applies the
    `--fix` suggestions through `apply_convention_suggestions`. The exit status
    follows `ConventionsReport::fails(deny)`; `--deny` upgrades warnings.
  - The graph/provenance commands and flags from HS3 are unchanged.
- **Coverage.** Frontend tests cover proposal counts/outliers, strict-majority
  thresholds, enforcement only from `hydro.toml`, the severity matrix, dead
  composables, duplicate signatures, layer skips, return annotations, the
  file/directory `_` rule, config validation and the `--fix` round trip:
  `crates/hydro-frontend/tests/hydro_semantics_conventions.rs` plus unit tests
  in `crates/hydro-frontend/src/conventions.rs`.

Still open: nothing in the HS4 contract. Tea's CLI wiring remains Tea-side work.

### HS5: graph-based dead-code elimination

Pruning runs only for `semantics = "hydro"` (`SemanticsMode::HydroNative`) when
`[build] prune` is true (the default) and `CompileOptions::prune` is not
disabled. `PythonCompatible` never prunes and never writes a pruning report:
its pipeline output is byte-for-byte unchanged.

- **Reachability pass on the IR.** After the layer check, registry resolution
  and lowering, the frontend builds the typed `Program` and computes the
  reachable functions before codegen. Roots are the `[app] entry` module body,
  module initializers that are actually imported by reachable code, decorated
  definitions and decorators, module protocol hooks (`__getattr__`, `__dir__`,
  `load_tests`), `__all__` entries of star-imported modules, composable
  addresses referenced as values, and dynamic-access targets reached from a
  reachable function. The walk follows:
  - `Callee::Function`, `FunctionRef` values (callbacks passed as values),
    `ClassCall::init`, `Closure` nested functions and `GlobalGet`/`ModuleAttr`
    lookups into the module global tables;
  - decorator application and `run ns.fn(...)` edges (lowered to ordinary
    imports/calls by HS2);
  - class instantiation/reference and class bases (including class values held
    in module-body locals), which keep all methods of a reachable class
    (conservative); an unreachable class keeps only methods reached another
    way and no unconditional dunder roots;
  - module-hard import edges (`unit.deps` minus `deferred_deps`) keep the
    imported module initializer, while a nested import linked ahead of lowering
    initializes its module only when its enclosing function is reachable or a
    symbol from that module is reachable;
  - any name, attribute chain or string constant that can address a registered
    composable (its address, module-qualified function, simple name or module
    namespace), including `api/` registration values. String constants in an
    `__all__` assignment are excluded unless the module is star-imported.
  Unreachable functions and unreferenced module initializers are removed from
  `Program::functions`/`Program::initializers`; every remaining `FunctionId`
  (`main`, `initializers`, calls, closures, class methods, `FunctionRef`,
  `ClassCall::init`) is remapped by filtering only. No IR node or ABI entry is
  added and codegen runs on the pruned program.
- **Scoped dynamic access (HS5b, no silent miscompile).** Dynamic analysis is
  attached to each IR function and only runs for functions the reachability
  walk actually keeps:
  - literal `getattr`/`hasattr` on a module alias (`getattr(m, "f")`),
    literal `__import__("m")`/`importlib.import_module("m")` assigned to a
    local alias followed by literal attributes (`mod.f`), and literal
    `globals()["name"]` resolve to one exact module symbol (and its unit);
  - computed `getattr`/`hasattr`/`setattr`/`delattr` on a known module alias,
    `globals()`/`locals()` at module scope, `vars(module)` and `eval`/`exec`
    keep every top-level symbol of that one namespace (`dynamic access keeps
    module`); computed `__import__`/`import_module` keeps the enclosing
    module and its direct dependencies (or the project modules in a project
    unit);
  - an unresolved computed attribute receiver keeps the project modules only
    when it occurs in a project unit (the bounded fallback, because a project
    object parameter may be a module); in stdlib units a computed receiver is
    treated as an object attribute whose class methods stay with reachable
    classes, never as a reason to keep the whole stdlib module;
  - an unreachable function's dynamic access has no effect, and a plain
    import binding (`m = __import__("m")` stored in a module local/global) is
    not itself an escape.
  In doubt the reachable function is kept. Sources and source maps/provenance
  for retained functions are unchanged.
- **Report.** `.hydro/graphs/pruned.json` is written (only when pruning runs)
  in deterministic sorted order:

  ```json
  {
    "version": 1,
    "kept": [
      {"name": "composables.greeting.greeting", "file": "composables/greeting.hy", "reason": "reachable"}
    ],
    "removed": [
      {"name": "composables.greeting.unused", "file": "composables/greeting.hy", "reason": "unreachable"}
    ]
  }
  ```

  Each entry is one IR function (module bodies included) or one registered
  composable that was never loaded. `reason` is one of `entry`,
  `module initializer`, `reachable`, `decorator`, `dunder`, `__all__`,
  `address reference`, `dynamic access keeps module`, or `unreachable`.
  `PrunedReport::read`/`prune::read` parses the file.
- **Size attribution (HS5b).** Pruning also writes
  `.hydro/graphs/size.json` with deterministic per-module and per-reason
  `kept_functions`, `removed_functions`, `code_bytes` and
  `removed_code_bytes` (plus totals). The frontend writes the `ir-estimate`
  version (`code_bytes` is the serialized IR size of kept functions); after an
  AOT object is emitted, `hydro-codegen` reads the ELF symbol sizes for
  `__hydro_fn_<i>` and its wrappers and rewrites the report with
  `kind: "elf-symbols"`, `measured: true` and the real object bytes. The
  internal ordered map is `.hydro/graphs/.pruned-map.tsv`.
- **Opt-out.** `[build] prune = false` in `hydro.toml` or
  `CompileOptions::prune(false)` skips the pass entirely, writes no
  `pruned.json`/`size.json`, and leaves the program identical to pre-HS5
  lowering (all functions compiled and registered).
- **Soundness oracle.** `crates/hydro-codegen/tests/hydro_semantics_prune.rs`
  compiles a project with decorators, class hierarchies, callbacks and a
  computed-name `getattr` module with `CompileOptions { graph: true, prune:
  true }`, runs it under JIT and AOT, and asserts every function recorded in
  `execution.ndjson` is present in the pruned report and its file is a
  `LinkedGraph` node id. JIT and AOT execution graphs must agree.
- **Fixtures and tests (HS5b).** `tests/prune_project/` is the original
  multi-layer fixture importing `shlex`; `tests/prune_stdlib_project/` is the
  small stdlib-heavy stand-in (`argparse`, `email.*`, `socket`, `ssl`,
  `urllib.*`, `smtplib`, `subprocess` paths). Both compile with and without
  pruning, link AOT binaries, and assert a smaller object with identical
  stdout/exit code plus relative-reduction-only size assertions. Frontend tests
  cover literal vs computed and per-function dynamic access, `__all__` only
  with star consumers, reachable-only class dunders, stdlib function removal,
  `size.json` determinism, opt-out and Python-mode invariance.
- **Cold-code size mode (HS5b).** `hydro_codegen::AotOptions::cold_functions`
  (builder `cold_functions(iter)`) marks functions the runtime graph reports as
  cold. Their bodies are compiled with Cranelift's size-oriented
  `speed_and_size` tier through a separate ISA and emitted with
  `define_function_bytes`; the option is included in
  `aot_cache_key_with_aot_options` only when non-empty. Cranelift 0.120 exposes
  `opt_level` per ISA (not per function) and has no inlining pass setting, so
  the cold tier changes the optimization/register-allocation strategy rather
  than a per-function inliner; this is the documented codegen limit.
- **Codegen / Tea contract.** `hydro_codegen::AotOptions` wraps
  `CodegenOptions` and exposes `function_sections` (default `false`) and
  `cold_functions`; AOT-only switches live there so existing
  `CodegenOptions` struct-literal callers stay source-compatible. When
  `function_sections` is true, `compile_object_with_aot_options` places each
  generated function in its own section; the JIT ignores it. Tea owns the
  linker command: for Hydro-native AOT builds it should compile with
  `compile_object_with_aot_options(..., AotOptions::default()
  .function_sections(true))`, link with `-Wl,--gc-sections`, and strip symbols
  (`strip`/`-s`) after linking. The static runtime archive already pulls only
  referenced members, and `--gc-sections` additionally drops unused
  function-level sections from pulled runtime and C objects; unreferenced
  archive members and runtime modules that the generated `hydro_main` does not
  reference are therefore dropped, while modules reachable from the runtime's
  dispatch table remain (reported as the link-level limit). The historical
  `aot_cache_key` default is unchanged.
- **Measured size (HS5b, real local builds, 2026-12-14).** All numbers are
  object/binary bytes from actual builds on this host.

  | Target / build | Functions | Object bytes | Linked binary | vs baseline |
  |---|---:|---:|---:|---:|
  | `preflight_hs`, HS5 baseline (unpruned, given) | 1413 | — | 49,357,072 | — |
  | `preflight_hs`, HS5 pruning (given) | 1365 | — | 48,982,632 | -0.8 % |
  | `preflight_hs`, current unpruned | 1413 | 24,500,296 | 48,595,248 | -1.5 % |
  | `preflight_hs`, HS5b pruned, raw `tea build` | 555 | 10,710,232 | 37,303,976 | -24.4 % |
  | `preflight_hs`, HS5b pruned + `-Wl,--gc-sections -s` | 555 | 10,710,232 | 34,174,040 | **-30.8 %** |
  | `tests/prune_project/` fixture, unpruned / pruned | 41 / 23 | 430,520 / 325,136 | — | -24.5 % |
  | `tests/prune_stdlib_project/` fixture, unpruned / pruned | 38 / 28 | 474,032 / 376,128 | — | -20.6 % |

  `preflight_hs` `size.json` breakdown after HS5b: 8,347,249 code bytes across
  555 kept functions (465 `reachable`, 45 `decorator`, 44 `module initializer`,
  1 `entry`), 858 removed functions; the largest remaining modules are
  `ipaddress.py` (1,483,412 B), `urllib/request.py` (1,270,370 B),
  `urllib/parse.py` (709,480 B) and `ftplib.py` (663,971 B), retained because
  the reachable `urllib` handlers/classes reference them or their module
  initializers run at import time. The baseline row is the HS5 report on the
  unmodified tree; the current unpruned row is the same source built with this
  revision (the linked baseline differs slightly with the local runtime archive
  state, so both comparisons are shown honestly). Against the current unpruned
  build the raw pruned binary is -23.2 % and the gc/strip binary is -29.7 %.

- **Independent re-measurement (Arch Linux build server, 16 cores, 2026-12-14, HS5b merged,
  `tea build` without extra linker flags).**

  | `preflight_hs` build | Linked binary | Stripped (`strip`) |
  |---|---:|---:|
  | `[build] prune = false` | 53,802,328 | 50,578,600 |
  | pruned (default) | **39,795,408** (-26.0 %) | 36,676,776 |
  | classic `preflight.py` (plain Python mode) | 67,174,624 | 63,841,376 |

  `pruned.json`: 555 functions kept, 858 removed. The numbers differ from the table above because
  this host links a newer runtime archive; the relative gain is the same order. Linker
  `--gc-sections` is not set by Tea yet, so the -31 % figure above is not reproduced here.
- **HS5c fix (import-preserving pruning).** The pruned binary now keeps
  definitions that `from <module> import <name>` bindings in every loaded or
  lazily source-loaded module still reference: the pass scans all loaded unit
  ASTs plus the lazily source-importable project/stdlib closure for aliases,
  relative imports, nested/`try` imports and star imports with `__all__`, keeps
  the referenced definitions and marks the target module initializer needed.
  The `email._policybase` -> `email.utils._has_surrogates` case is covered by
  `tests/prune_lazy_stdlib_project/`; re-measured `preflight_hs` on the current
  host is 54,057,248 B unpruned -> 41,913,600 B pruned (-22.5 %, 687 kept / 726
  removed functions). `scripts/prune_safety_net.py` runs the existing
  pruning fixtures under `tea build` with a blocked network and an induced
  `urllib.request.urlopen` error path.

Still open: Tea's CLI wiring/linker flags and passing cold function sets from
the runtime graph (Tea side); the bounded runtime-dispatch-table link limit.

## Graphs and provenance

- Static dependency graph: `.hydro/graphs/dependencies.json` and
  `dependencies.mmd` (Mermaid), written for valid and violating projects.
- Runtime execution graph (opt-in with `CompileOptions::graph`, compiled out
  when disabled): `.hydro/graphs/execution.ndjson` with start/end of every
  `run`, call-site id, caller/callee file and span, depth and failure status.
- Runtime Mermaid: `.hydro/graphs/execution.mmd`; linked static/runtime graph:
  `.hydro/graphs/linked.json` and `linked.mmd` (same node ids as the static
  graph).
- Static provenance: `.hydro/graphs/provenance.json` maps every call site to the
  original composable definition; `provenance::annotate` renders a
  `# SOURCE: <file>` view on demand without rewriting the source.
- Pruning report: `.hydro/graphs/pruned.json` lists kept/removed functions and
  reasons when HS5 pruning runs (`[build] prune` default true in Hydro-native
  mode); `.hydro/graphs/size.json` attributes code bytes per module and reason
  (IR estimate from the frontend, ELF symbol sizes after AOT codegen); see the
  HS5/HS5b sections for the formats and scoped rules.
- The full record, JSON and API contract is in the HS3/HS5 sections above.

## Compatibility rules

1. Without the flag/`hydro.toml` key, behaviour and all existing gates are unchanged.
2. Both modes can be used in one project independently.
3. `run` stays an ordinary identifier in the default mode.
4. No silent fallback for invalid `run` targets or project structure.
5. Conventions are enforced only from the `[conventions]` table; a proposal is
   never applied without explicit confirmation.
