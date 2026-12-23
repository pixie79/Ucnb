---
Title: Name external sources in config and resolve their credentials from a secret store
Space: ARCH
Parent: ADRs
Layout: article

type: adr
adr-id: "0012"
status: For Review
architectural-significance: HIGH
domain: ucnb
decision-makers: ["Mark Olliver (pixie79), author"]
superseded-by:
version: "1.0"
last-modified: 2026-12-23
confluence-url:
---

# ADR-0012: Name external sources in config and resolve their credentials from a secret store

| | |
|---|---|
| **State** | For Review |
| **Architectural Significance** | HIGH |
| **Domain** | ucnb |
| **Document version** | 1.0 |

## Reference

[PLAN.md](../../PLAN.md) (build phases and test plan) and the [README](../../README.md).

## Summary

Config names each external source (S3, HTTPS, SFTP) with the address prefix it covers and where its credential is kept. At start-up ucnb reads the credential from AWS Secrets Manager, Databricks secrets or the environment and creates a temporary DuckDB secret limited to that prefix.

## Context

People need reference data from REST APIs, S3 and SFTP alongside Unity Catalog tables. DuckDB can already read HTTPS and S3 (`httpfs`); a community extension adds SFTP; nothing was found for FTP.

The credentials must not be typed into notebooks, saved in config or shown in the browser.

## Decision makers

- Mark Olliver (pixie79), author — primary decision maker

## Recommended option

Option 1. The outbound host allowlist that was first proposed with it is now its own decision: ADR-0015.

## Options considered + consequences

### Option 1: Named sources with resolved, scoped secrets

**Description:** `[sources.<name>]` with `kind`, `scope` and `secret = aws-sm:… | databricks:<workspace>/<scope>/<key> | env:NAME`. Each becomes `CREATE TEMPORARY SECRET … SCOPE '<prefix>'`.

**Consequences:**
- Pros: SQL stays plain (`FROM 's3://...'`); DuckDB sends a credential only to its own prefix (checked against stand-in servers); values never reach the browser, a notebook or an error message; job mode fails closed.
- Cons: credentials are read once at start-up, so rotation needs a re-lookup; reading Databricks secrets off-cluster and real AWS are unverified; SFTP needs a community extension that is not embedded or tested; AWS SDK adds about 60 crates.

### Option 2: Let users create DuckDB secrets themselves

**Description:** Document `CREATE SECRET`.

**Consequences:**
- Pros: no code.
- Cons: secrets typed into notebook cells and saved in files.

### Option 3: Connectors written in Rust

**Description:** Table functions for each source.

**Consequences:**
- Pros: full control, FTP possible.
- Cons: much more code than reusing DuckDB's own file systems.

## Document version history

| Version | Date | Notes |
|---------|------|-------|
| 0.1 | 2026-12-23 | Initial draft of a proposal; nothing is built yet. |
| 1.0 | 2026-12-23 | Draft to For Review: built; the host allowlist moved to ADR-0015. |
