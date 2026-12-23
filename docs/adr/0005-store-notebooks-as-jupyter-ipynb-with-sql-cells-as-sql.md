---
Title: Store notebooks as Jupyter ipynb with SQL cells as %sql
Space: ARCH
Parent: ADRs
Layout: article

type: adr
adr-id: "0005"
status: For Review
architectural-significance: MEDIUM
domain: ucnb
decision-makers: ["Mark Olliver (pixie79), author"]
superseded-by:
version: "0.1"
last-modified: 2026-12-23
confluence-url:
---

# ADR-0005: Store notebooks as Jupyter ipynb with SQL cells as %sql

| | |
|---|---|
| **State** | For Review |
| **Architectural Significance** | MEDIUM |
| **Domain** | ucnb |
| **Document version** | 0.1 |

## Reference

[PLAN.md](../../PLAN.md) (build phases and test plan) and the [README](../../README.md).

## Summary

Notebooks are nbformat 4 `.ipynb` files. SQL cells are code cells beginning with `%sql`; ucnb's own settings live under a `ucnb` key in cell metadata; everything it does not understand is written back untouched.

## Context

Databricks creates notebooks in `.ipynb` by default and its workspace API imports and exports the format, so one file can move between the two tools. Databricks treats every `.ipynb` as Python, running SQL through the `%sql` magic.

## Decision makers

- Mark Olliver (pixie79), author — primary decision maker

## Recommended option

Option 1.

## Options considered + consequences

### Option 1: ipynb with %sql cells

**Description:** Round-trip through Databricks import/export (format JUPYTER).

**Consequences:**
- Pros: cells run in both places; opens in Jupyter and VS Code; no conversion step.
- Cons: catalog prefixes (ADR-0007) and DuckDB-only SQL do not run unchanged on Databricks; results are not saved in the file, by choice.

### Option 2: A ucnb-specific file format

**Description:** For example one SQL file per notebook with front matter.

**Consequences:**
- Pros: simplest to read and diff.
- Cons: no interchange with Databricks or Jupyter.

## Document version history

| Version | Date | Notes |
|---------|------|-------|
| 0.1 | 2026-12-23 | Initial draft, written from the working implementation. |
