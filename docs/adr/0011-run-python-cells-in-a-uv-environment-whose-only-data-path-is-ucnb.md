---
Title: Run Python cells in a uv environment whose only data path is ucnb
Space: ARCH
Parent: ADRs
Layout: article

type: adr
adr-id: "0011"
status: For Review
architectural-significance: HIGH
domain: ucnb
decision-makers: ["Mark Olliver (pixie79), author"]
superseded-by:
version: "1.3"
last-modified: 2026-12-23
confluence-url:
---

# ADR-0011: Run Python cells in a uv environment whose only data path is ucnb

| | |
|---|---|
| **State** | For Review |
| **Architectural Significance** | HIGH |
| **Domain** | ucnb |
| **Document version** | 1.3 |

## Reference

[PLAN.md](../../PLAN.md) (build phases and test plan) and the [README](../../README.md).

## Summary

A Python cell runs in a Python process that ucnb starts from a uv-built environment. Its only route to data is `ucnb.sql()`, a loopback call authorised by a token made for that process. `_sqldf` (the result of the notebook's last SQL cell, kept by ucnb) is fetched the same way, and `ucnb.table()` hands a table back to SQL cells as a local in-memory table, never to a catalog. It is off by default, needs the user's consent per notebook, and is not a sandbox.

## Context

Notebooks from Databricks contain Python: loops, functions and DataFrame code. Translating to SQL only covers the SQL-shaped parts. Embedding CPython ends the single binary; RustPython has no pandas.

## Decision makers

- Mark Olliver (pixie79), author — primary decision maker

## Recommended option

Option 1, in steps. Built: the uv process, state across cells, the scoped callback, consent, a cleared environment. Also built: PySpark-style code, where a `spark` object made with SQLFrame turns DataFrame calls and Spark SQL into DuckDB SQL that runs through the same `ucnb.sql()`. Decided against: an operating-system sandbox.

## Options considered + consequences

### Option 1: uv environment and a direct Python child process

**Description:** ucnb builds a virtual environment with uv once (pyarrow plus configured packages) and starts its Python directly, so Stop can end it. JSON lines on stdin/stdout; tables travel as Arrow.

**Consequences:**
- Pros: real Python including loops and functions; ucnb's credentials never reach Python (environment cleared, private home folder); results are exact (Arrow); a truncated query is an error, not wrong numbers; no Python needed for SQL-only users.
- Cons: **not a sandbox**: a cell can read the user's files and reach the network, so it is opt-in, asks per notebook and cannot be combined with the network allowlist; needs uv and a package index; Stop loses the variables. In job mode the same process runs a notebook's Python cells, only when `--python` is given on the command line (ADR-0009).

### Option 2: Pyodide in the browser

**Description:** CPython compiled to WebAssembly.

**Consequences:**
- Pros: sandboxed by the browser; no install.
- Cons: large download, slow start, no PySpark, compiled packages need special builds.

### Option 3: Embed CPython with PyO3

**Description:** Link Python into the binary.

**Consequences:**
- Pros: fast calls.
- Cons: needs a Python runtime shipped or installed; runs unsandboxed with the user's credentials in the same process.

### Option 4: An operating-system sandbox around the Python process

**Description:** Keep option 1 and confine the child: bubblewrap or Landlock on Linux, `sandbox-exec` on macOS, a restricted token or AppContainer on Windows, allowing its own folder and the loopback callback only.

**Consequences:**
- Pros: would remove the file and network access a cell has today.
- Cons: three mechanisms to build and keep working, one per system (Apple marks `sandbox-exec` deprecated); packages that read local files or call services would stop working unless holes are opened for them. **Decided against by the repository owner on 23 December 2026.** What is accepted instead: a cell can read the user's files and reach the network, limited only by Python being off by default, allowed per notebook by a person, given none of ucnb's credentials, and refused together with the network allowlist.

## Document version history

| Version | Date | Notes |
|---------|------|-------|
| 0.1 | 2026-12-23 | Initial draft of a proposal; nothing is built yet. |
| 1.0 | 2026-12-23 | Draft to For Review: the first step is built (uv process, scoped callback, consent); the title and options now describe what was built. |
| 1.1 | 2026-12-23 | Job mode runs Python cells when started with --python. |
| 1.2 | 2026-12-23 | SQL and Python cells mix both ways: `_sqldf` is the result the last SQL cell of the same notebook produced (kept by ucnb, not re-run), and `ucnb.table()` hands a table back as a local table. Still nothing reaches data except through ucnb. |
| 1.3 | 2026-12-23 | PySpark-style code runs as SQL through ucnb (SQLFrame), switched on with python.spark. An operating-system sandbox was decided against. |
