---
Title: Compile shared Rust functions into the binary
Space: ARCH
Parent: ADRs
Layout: article

type: adr
adr-id: "0013"
status: For Review
architectural-significance: LOW
domain: ucnb
decision-makers: ["Mark Olliver (pixie79), author"]
superseded-by:
version: "0.1"
last-modified: 2026-12-23
confluence-url:
---

# ADR-0013: Compile shared Rust functions into the binary

| | |
|---|---|
| **State** | For Review |
| **Architectural Significance** | LOW |
| **Domain** | ucnb |
| **Document version** | 0.1 |

## Reference

[PLAN.md](../../PLAN.md) (build phases and test plan) and the [README](../../README.md).

## Summary

Functions that every analyst needs and that are awkward in SQL (first: `odds_to_decimal`) are written in Rust in `src/udf.rs` and registered on the DuckDB connection at start-up.

## Context

Odds arrive as fractional, American and decimal text. Parsing them in SQL is long and gets copied between notebooks with small differences. Job mode needs the same functions with no start-up cost.

## Decision makers

- Mark Olliver (pixie79), author — primary decision maker

## Recommended option

Option 1, kept to a short, reviewed list.

## Options considered + consequences

### Option 1: Scalar functions compiled in

**Description:** duckdb-rs vectorised Arrow scalar functions, listed in the Data panel.

**Consequences:**
- Pros: one definition for notebook and job mode; vectorised; nothing to install; no start-up cost.
- Cons: a query using one does not run on Databricks; adding one needs a release.

### Option 2: SQL macros in config

**Description:** `CREATE MACRO` at start-up from the config file.

**Consequences:**
- Pros: users can add their own without a release.
- Cons: slow and unreadable for parsing; definitions drift between users.

### Option 3: Python UDFs

**Description:** Wait for Python cells (ADR-0011).

**Consequences:**
- Pros: familiar to analysts.
- Cons: needs Python; row-at-a-time; not available in job mode without it.

## Document version history

| Version | Date | Notes |
|---------|------|-------|
| 0.1 | 2026-12-23 | Initial draft, written from the working implementation. |
