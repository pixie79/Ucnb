---
Title: Ship ucnb as a single Rust binary with an embedded web UI
Space: ARCH
Parent: ADRs
Layout: article

type: adr
adr-id: "0002"
status: For Review
architectural-significance: HIGH
domain: ucnb
decision-makers: ["Mark Olliver (pixie79), author"]
superseded-by:
version: "0.1"
last-modified: 2026-12-23
confluence-url:
---

# ADR-0002: Ship ucnb as a single Rust binary with an embedded web UI

| | |
|---|---|
| **State** | For Review |
| **Architectural Significance** | HIGH |
| **Domain** | ucnb |
| **Document version** | 0.1 |

## Reference

[PLAN.md](../../PLAN.md) (build phases and test plan) and the [README](../../README.md).

## Summary

ucnb is one executable: an axum server, DuckDB, and a plain HTML/JS notebook UI compiled in with `include_bytes!`. Users run it and open a local link; there is nothing else to install.

## Context

The audience includes people who do not have, and should not need, a Python or Node environment. Self-service fails if installation needs an engineer.

```mermaid
%% name: components
flowchart LR
  B[Browser UI] -- "HTTP on 127.0.0.1 + session token" --> S[axum server]
  subgraph ucnb process
    S --> E[DuckDB engine]
    S --> A[Auth: community Databricks SDK]
    S --> N[ipynb read/write]
    A -- "token per workspace" --> E
  end
  E -- "catalog + credential requests" --> UC[(Unity Catalog)]
  E -- "Delta log + Parquet" --> ST[(Cloud storage)]
  S -- "notebooks, Ask, Genie" --> DBX[(Databricks REST)]
```

## Decision makers

- Mark Olliver (pixie79), author — primary decision maker

## Recommended option

Option 1. One file to distribute is what makes the tool self-service; the cost is that we own a small UI.

## Options considered + consequences

### Option 1: Single binary, embedded UI

**Description:** Rust server plus vendored Vega-Lite, CodeMirror and Arrow JS; no front-end build step.

**Consequences:**
- Pros: one download; works offline; same binary serves the UI and job mode (ADR-0009); UI and engine version together.
- Cons: we maintain the notebook UI; the binary is large once DuckDB and extensions are inside (about 140 MB).

### Option 2: Jupyter kernel in Rust

**Description:** Speak the Jupyter protocol and let JupyterLab be the UI.

**Consequences:**
- Pros: mature UI for free.
- Cons: every user needs a Python/Jupyter install; drag-and-drop and prompt modes do not fit the kernel model.

### Option 3: Launcher around DuckDB's own UI extension

**Description:** Handle auth, then start DuckDB's bundled notebook UI.

**Consequences:**
- Pros: almost no code.
- Cons: no control over the UI, charting or cell types; another extension to ship.

## Document version history

| Version | Date | Notes |
|---------|------|-------|
| 0.1 | 2026-12-23 | Initial draft, written from the working implementation. |
