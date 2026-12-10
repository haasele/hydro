+++
id = "T014"
title = "Remove HYDRO_STDLIB from the remaining compat scripts (Ember trial)"
harness = "cmd"
model = "meta/muse-ember-1.1:free"
allowed_paths = ["scripts/", "docs/STDLIB.md"]
gate = ["fmt"]
max_turns = 120
max_minutes = 60
max_cost_usd = 5
+++

# T014 — Finish removing `HYDRO_STDLIB` from scripts

Hydro no longer reads `HYDRO_STDLIB` (it resolves the vendored `stdlib/py`
tree; override env is `HYDRO_STDLIB_DIR`, see `docs/STDLIB.md`). Two scripts
still set it for the Hydro run:

- `scripts/stdlib_compat.py` (around line 620)
- `scripts/ecosystem_compat.py` (around line 423)

Tasks:
1. Remove those assignments for the **Hydro** process environment. Where the
   script also needs a CPython `Lib` path for its **oracle** (CPython) run,
   keep that, but under a differently named local variable so no env var
   `HYDRO_STDLIB` is set anywhere.
2. `grep -rn "HYDRO_STDLIB\b" scripts` must only show comments/docs that say it
   is ignored.
3. `python3 -m py_compile` both scripts (use `uv run --python 3.14.9`).
4. Do not change behaviour otherwise; do not touch Rust, `tools/`, `tests/`.

Final message: the exact lines changed and the grep output.
