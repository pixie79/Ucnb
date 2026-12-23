---
Title: Send query results to the browser as Arrow IPC
Space: ARCH
Parent: ADRs
Layout: article

type: adr
adr-id: "0006"
status: For Review
architectural-significance: MEDIUM
domain: ucnb
decision-makers: ["Mark Olliver (pixie79), author"]
superseded-by:
version: "0.1"
last-modified: 2026-12-23
confluence-url:
---

# ADR-0006: Send query results to the browser as Arrow IPC

| | |
|---|---|
| **State** | For Review |
| **Architectural Significance** | MEDIUM |
| **Domain** | ucnb |
| **Document version** | 0.1 |

## Reference

[PLAN.md](../../PLAN.md) (build phases and test plan) and the [README](../../README.md).

## Summary

The query endpoint returns an Arrow IPC stream; the browser decodes it with Apache Arrow JS. Errors and everything else stay JSON.

## Context

The first version converted results to JSON on the server. That rounded 64-bit integers, turned decimals and dates into ad-hoc strings, and built every row as a JSON value before sending.

## Decision makers

- Mark Olliver (pixie79), author — primary decision maker

## Recommended option

Option 1.

## Options considered + consequences

### Option 1: Arrow IPC

**Description:** DuckDB already produces Arrow batches; they are written straight to the response.

**Consequences:**
- Pros: exact types end to end; less server work; ready for larger results and a virtualised grid.
- Cons: one more vendored library (about 190 KB); decimals and timestamps need small formatters in the UI.

### Option 2: JSON rows

**Description:** Convert on the server.

**Consequences:**
- Pros: no browser dependency.
- Cons: lossy for decimals and big integers; several times larger and slower as row caps rise.

## Document version history

| Version | Date | Notes |
|---------|------|-------|
| 0.1 | 2026-12-23 | Initial draft, written from the working implementation. |
