---
Title: Use embedded DuckDB to query Unity Catalog
Space: ARCH
Parent: ADRs
Layout: article

type: adr
adr-id: "0001"
status: For Review
architectural-significance: VERY HIGH
domain: ucnb
decision-makers: ["Mark Olliver (pixie79), author"]
superseded-by:
version: "0.1"
last-modified: 2026-12-23
confluence-url:
---

# ADR-0001: Use embedded DuckDB to query Unity Catalog

| | |
|---|---|
| **State** | For Review |
| **Architectural Significance** | VERY HIGH |
| **Domain** | ucnb |
| **Document version** | 0.1 |

## Reference

[PLAN.md](../../PLAN.md) (build phases and test plan) and the [README](../../README.md).

## Summary

Queries run in a DuckDB embedded in the ucnb process, reading Delta tables through DuckDB's `unity_catalog` and `delta` extensions. Reads cost no DBUs; a SQL warehouse stays the right tool for heavy, shared or governed-view workloads.

## Context

People who know the data want to explore it without a warehouse running for every question. DuckDB's Unity Catalog and Delta extensions left experimental status in 2026 and read tables with credentials vended by Unity Catalog.

Vendor rack rates (list price, US, December 2026) for the alternative: SQL Serverless $0.70/DBU, Lakehouse//RT $0.55/DBU on promotion; a 2X-Small serverless warehouse is about $2.80/hour. These are worst-case figures before any negotiated discount.

Limits that come with the choice: tables with row filters or column masks, views, materialized views and streaming tables cannot be read by an external engine, and storage must be reachable from wherever ucnb runs.

## Decision makers

- Mark Olliver (pixie79), author — primary decision maker

## Recommended option

Option 1. It is the only option that removes compute cost for exploration while keeping Unity Catalog as the authority for who may read what.

## Options considered + consequences

### Option 1: Embedded DuckDB with the unity_catalog extension

**Description:** DuckDB runs in-process; Unity Catalog vends short-lived storage credentials per table.

**Consequences:**
- Pros: no DBUs for reads; fast for megabytes to tens of gigabytes; no Databricks compute involved; official, non-experimental extensions.
- Cons: single machine; no governed views or filtered tables; extensions are separate binaries tied to an exact DuckDB version (see ADR-0008); data leaves the cloud to the user's machine (egress, network policy).

### Option 2: Databricks SQL warehouse for everything

**Description:** Send every query through the Statement Execution API.

**Consequences:**
- Pros: full governance including filters, masks and views; scales; nothing to distribute.
- Cons: every question costs DBUs (rack rate above); warehouse start-up latency; defeats the purpose of the tool.

### Option 3: DataFusion with delta-rs

**Description:** A pure-Rust engine and Delta reader.

**Consequences:**
- Pros: one static binary with no C++ build and no extension files; easy to extend in Rust.
- Cons: Unity Catalog support is younger: reading catalog-managed tables only just landed upstream, writes are not there, and deletion-vector reads are unconfirmed. Kept as a future spike.

### Option 4: DuckDB-WASM in the browser

**Description:** Run the engine in the page.

**Consequences:**
- Pros: zero install.
- Cons: the Unity Catalog and Delta extensions are not known to ship for WASM; every storage read would need CORS; tokens would live in the browser.

## Document version history

| Version | Date | Notes |
|---------|------|-------|
| 0.1 | 2026-12-23 | Initial draft, written from the working implementation. |
