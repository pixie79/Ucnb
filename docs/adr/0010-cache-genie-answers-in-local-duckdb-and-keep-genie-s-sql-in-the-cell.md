---
Title: Cache Genie answers in local DuckDB and keep Genie's SQL in the cell
Space: ARCH
Parent: ADRs
Layout: article

type: adr
adr-id: "0010"
status: For Review
architectural-significance: MEDIUM
domain: ucnb
decision-makers: ["Mark Olliver (pixie79), author"]
superseded-by:
version: "0.1"
last-modified: 2026-12-23
confluence-url:
---

# ADR-0010: Cache Genie answers in local DuckDB and keep Genie's SQL in the cell

| | |
|---|---|
| **State** | For Review |
| **Architectural Significance** | MEDIUM |
| **Domain** | ucnb |
| **Document version** | 0.1 |

## Reference

[PLAN.md](../../PLAN.md) (build phases and test plan) and the [README](../../README.md).

## Summary

A Genie cell asks a Databricks Genie space, then copies the result into a local in-memory table. The cell keeps Genie's SQL, the question, an 'as of' time and the ids of the answer. Further charting and filtering use the local copy; Refresh data re-runs the same SQL on Databricks without asking Genie again.

## Context

Genie can answer over governed views and filtered tables that DuckDB cannot read directly, but every question runs on a SQL warehouse. People then want to slice the answer many ways without paying again.

## Decision makers

- Mark Olliver (pixie79), author — primary decision maker

## Recommended option

Option 1, with the snapshot made explicit in the UI and the SQL kept so it can be re-run.

## Options considered + consequences

### Option 1: Ask once, cache locally, keep the SQL

**Description:** Conversation API to ask and poll; result fetched inline or from result links; loaded as a typed local table.

**Consequences:**
- Pros: one warehouse query per question; follow-ups stay in the conversation; a refresh re-executes the stored answer, so the SQL cannot change between runs; Genie's SQL can also be tried locally for a free, current result when the tables allow.
- Cons: the cache is a snapshot outside Unity Catalog control, so it is memory-only and dies with the process; not yet run against a real space.

### Option 2: Always go back to Databricks

**Description:** Re-run on the warehouse for every change.

**Consequences:**
- Pros: always current and governed.
- Cons: a warehouse query for every chart tweak.

### Option 3: Persist the cache to disk

**Description:** Keep answers across restarts.

**Consequences:**
- Pros: survives a restart.
- Cons: governed data at rest on laptops; rejected for now.

## Document version history

| Version | Date | Notes |
|---------|------|-------|
| 0.1 | 2026-12-23 | Initial draft, written from the working implementation. |
