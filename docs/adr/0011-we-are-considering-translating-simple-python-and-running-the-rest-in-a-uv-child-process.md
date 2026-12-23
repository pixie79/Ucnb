---
Title: We are considering translating simple Python and running the rest in a uv child process
Space: ARCH
Parent: ADRs
Layout: article

type: adr
adr-id: "0011"
status: Draft
architectural-significance: HIGH
domain: ucnb
decision-makers: ["Mark Olliver (pixie79), author"]
superseded-by:
version: "0.1"
last-modified: 2026-12-23
confluence-url:
---

# ADR-0011: We are considering translating simple Python and running the rest in a uv child process

| | |
|---|---|
| **State** | Draft |
| **Architectural Significance** | HIGH |
| **Domain** | ucnb |
| **Document version** | 0.1 |

## Reference

[PLAN.md](../../PLAN.md) (build phases and test plan) and the [README](../../README.md).

## Summary

Proposal: PySpark DataFrame code is translated to SQL where it is simple (SQLFrame); other Python runs in a `uv` child process whose only route to data is a scoped callback to ucnb, with Arrow in and out.

## Context

Notebooks from Databricks contain Python: loops, functions and DataFrame code. Translating to SQL only covers the SQL-shaped parts. Embedding CPython ends the single binary; RustPython has no pandas.

## Decision makers

- Mark Olliver (pixie79), author — primary decision maker

## Recommended option

Option 1, in two steps: `uv` with a scrubbed environment and a consent prompt first, an operating-system sandbox second.

## Options considered + consequences

### Option 1: Translate where simple, uv child process otherwise

**Description:** ucnb stays the only holder of credentials; Python calls `ucnb.sql()` over loopback with a per-kernel token.

**Consequences:**
- Pros: real Python including loops and functions; credentials never reach Python; no Python needed for SQL-only users.
- Cons: `uv` isolates packages, not the process: until an OS sandbox is added a cell can read the user's files and reach the network; needs `uv` and a package index.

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

## Document version history

| Version | Date | Notes |
|---------|------|-------|
| 0.1 | 2026-12-23 | Initial draft of a proposal; nothing is built yet. |
