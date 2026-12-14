# tests/orch

Official-suite (CPython `Lib/test`) triage records used by the orchestrator and the docs.

- `triage-round4.{json,md}`: latest full triage (2026-12-14, 111 of 351 testable pass); the cluster
  specs C32+ are built from its failures. `docs/CPYTHON_TESTS.md` is generated from the same data.
- `triage-round3.{json,md}`: previous full triage (kept as the diff base for the regression view).
- `baseline.json`, `baseline-waveA.json`, `relevant.json`: inputs of the gate's regression and
  relevance checks (`scripts/cpython_triage.py`, orchestrator gate).

Older intermediate snapshots were removed; they remain available in git history.
