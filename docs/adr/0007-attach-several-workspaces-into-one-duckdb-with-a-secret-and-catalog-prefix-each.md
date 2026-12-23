---
Title: Attach several workspaces into one DuckDB with a secret and catalog prefix each
Space: ARCH
Parent: ADRs
Layout: article

type: adr
adr-id: "0007"
status: For Review
architectural-significance: HIGH
domain: ucnb
decision-makers: ["Mark Olliver (pixie79), author"]
superseded-by:
version: "0.1"
last-modified: 2026-12-23
confluence-url:
---

# ADR-0007: Attach several workspaces into one DuckDB with a secret and catalog prefix each

| | |
|---|---|
| **State** | For Review |
| **Architectural Significance** | HIGH |
| **Domain** | ucnb |
| **Document version** | 0.1 |

## Reference

[PLAN.md](../../PLAN.md) (build phases and test plan) and the [README](../../README.md).

## Summary

Any number of workspaces can be configured. Each has its own sign-in, token refresh and DuckDB secret, and all their catalogs are attached to the same DuckDB so one query can read across them. A `prefix` per workspace keeps catalog names distinct.

## Context

Comparing systems (prod against UAT, one account against another) needs both visible in one query, with credentials that never cross.

DuckDB reserves the database names `main`, `temp`, `system` and `memory`, so the most common Unity Catalog catalog name cannot be attached as-is.

## Decision makers

- Mark Olliver (pixie79), author — primary decision maker

## Recommended option

Option 1. Prefixes are explicit configuration, and ucnb refuses to start on a clash or a reserved name, explaining what to add.

## Options considered + consequences

### Option 1: One DuckDB, per-workspace secrets, explicit prefixes

**Description:** `ATTACH 'main' AS prod_main (TYPE unity_catalog, SECRET ucnb_prod)`.

**Consequences:**
- Pros: cross-workspace joins in plain SQL; verified that each workspace only ever receives its own token.
- Cons: prefixed names exist only in ucnb, so those cells are not portable to Databricks.

### Option 2: One workspace per run

**Description:** Start ucnb once per workspace.

**Consequences:**
- Pros: catalog names match Databricks.
- Cons: no comparison in one query, which is the requirement.

### Option 3: Automatic renaming on clash

**Description:** Silently alias `main` as something else.

**Consequences:**
- Pros: no configuration.
- Cons: names change when a second workspace is added, breaking saved notebooks.

## Document version history

| Version | Date | Notes |
|---------|------|-------|
| 0.1 | 2026-12-23 | Initial draft, written from the working implementation. |
