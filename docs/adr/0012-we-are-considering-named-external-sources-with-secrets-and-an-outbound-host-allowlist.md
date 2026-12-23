---
Title: We are considering named external sources with secrets and an outbound host allowlist
Space: ARCH
Parent: ADRs
Layout: article

type: adr
adr-id: "0012"
status: Draft
architectural-significance: HIGH
domain: ucnb
decision-makers: ["Mark Olliver (pixie79), author"]
superseded-by:
version: "0.1"
last-modified: 2026-12-23
confluence-url:
---

# ADR-0012: We are considering named external sources with secrets and an outbound host allowlist

| | |
|---|---|
| **State** | Draft |
| **Architectural Significance** | HIGH |
| **Domain** | ucnb |
| **Document version** | 0.1 |

## Reference

[PLAN.md](../../PLAN.md) (build phases and test plan) and the [README](../../README.md).

## Summary

Proposal: config names external sources (HTTPS, S3, SFTP); ucnb resolves each credential from a secret store into a temporary, host-scoped DuckDB secret; outbound HTTP from SQL is limited to an allowlist of hosts.

## Context

People need reference data from REST APIs, S3 and SFTP alongside Unity Catalog tables. DuckDB can already read HTTPS and S3 (`httpfs`), and community extensions add other HTTP verbs and SFTP; nothing was found for FTP.

Outbound calls from SQL are also a way for governed data to leave: an imported notebook or a model-written query could post rows to any URL.

## Decision makers

- Mark Olliver (pixie79), author — primary decision maker

## Recommended option

Option 1, and only together with the allowlist.

## Options considered + consequences

### Option 1: Named sources, resolved secrets, host allowlist

**Description:** Secrets from AWS Secrets Manager, Databricks secrets or the environment; DuckDB's HTTP proxy setting pointed at an allowlisting proxy inside ucnb.

**Consequences:**
- Pros: SQL stays plain (`FROM 's3://...'`); secrets never reach the browser, notebook or logs; a control on exfiltration.
- Cons: community extensions are third-party code and must be embedded like the others (ADR-0008); whether Databricks secrets can be read off-cluster is unconfirmed; whether the proxy setting covers every extension's traffic is unconfirmed.

### Option 2: Let users create DuckDB secrets themselves

**Description:** Document `CREATE SECRET`.

**Consequences:**
- Pros: no code.
- Cons: secrets typed into notebook cells and saved in files; no exfiltration control.

### Option 3: Connectors written in Rust

**Description:** Table functions for each source.

**Consequences:**
- Pros: full control, FTP possible.
- Cons: much more code than reusing DuckDB's own file systems.

## Document version history

| Version | Date | Notes |
|---------|------|-------|
| 0.1 | 2026-12-23 | Initial draft of a proposal; nothing is built yet. |
