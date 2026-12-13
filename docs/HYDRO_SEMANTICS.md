# Hydro Semantics

> **Status: design, not implemented yet.** The work is split into three slices (HS1: mode,
> `hydro.toml`, init, layer checker, static dependency graph; HS2: `run` syntax, composable
> registry, application entry point; HS3: runtime graph, source maps, Tea CLI). This document is
> the contract those slices implement; update it together with the code. Nothing here changes the
> default Hydro/Python behaviour.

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

`executors/main.py` is the predefined global entry point (`[app] entry` in `hydro.toml`), so `tea
build`/`tea brew` can build the whole application from it.

## `hydro.toml`

```toml
[project]
name = "demo"
semantics = "hydro"          # absent: the mode is not activated by the file

[types]
mode = "strict"              # strict | implied | none (see STRICT_TYPING.md)

[app]
entry = "executors.main"
```

Precedence for typing: module pragma > `hydro.toml` > default.

## Graphs and provenance

- Static dependency graph: `.hydro/graphs/dependencies.json` and `dependencies.mmd` (Mermaid).
- Runtime execution graph (opt-in, no effect on program behaviour): `.hydro/graphs/execution.ndjson`
  with start/end of every `run`, caller, callee, source span and failures.
- The origin of each composable call is resolved statically through the registry and exposed via
  source maps/generated metadata for IDE navigation; the original source file is never rewritten.

## Compatibility rules

1. Without the flag/`hydro.toml` key, behaviour and all existing gates are unchanged.
2. Both modes can be used in one project independently.
3. `run` stays an ordinary identifier in the default mode.
4. No silent fallback for invalid `run` targets or project structure.
