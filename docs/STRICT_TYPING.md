# Strict typing

Hydro keeps its gradual checker (`sema`) for CPython semantics and adds an
opt-in strict layer in `crates/hydro-frontend/src/strict.rs`. The pass runs on
the parser AST, never changes the IR or runtime semantics, and only makes the
written types available to the optimizer.

## Modes

| Mode | Meaning |
|---|---|
| `none` | Gradual: annotations are respected where present, the rest is `Any`. |
| `strict` | Types are written out at every binding; a missing one is an error (`HYD0301`) with a machine-applicable suggestion. |
| `implied` | Kotlin style: public signatures are explicit, locals and private helpers are inferred. |

Selection, in order: the `# hydro: types=<mode>` pragma in the file, the
`HYDRO_TYPES` environment variable (compatibility harnesses and stdlib units use
`HYDRO_TYPES=none`), then the toolchain default.

## Diagnostics

| Code | Meaning |
|---|---|
| `HYD0301` | Binding without the required annotation. |
| `HYD0302` | Call argument does not match the declared parameter type. |
| `HYD0303` | `return` value does not match the declared return type. |
| `HYD0304` | Wrong element type in a parameterized container. |
| `HYD0305` | `Optional`/union used without a `None` check. |
| `HYD0306` | Assignment of the wrong type to a typed binding. |
| `HYD0307` | Wrong number of type arguments (`list[int, str]`). |

## API

`suggest_annotations` infers the annotation a missing binding should carry,
`apply_suggestions` rewrites the source changing only annotation text (comments,
formatting, CRLF and UTF-8 are preserved), `analyze` returns the `HYD03xx`
diagnostics and `render_diagnostics` prints them cargo style. Tea exposes them
through `tea check` and `tea lint`.
