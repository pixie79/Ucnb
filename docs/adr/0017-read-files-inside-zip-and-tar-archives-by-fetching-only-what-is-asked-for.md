---
Title: Read files inside zip and tar archives by fetching only what is asked for
Space: ARCH
Parent: ADRs
Layout: article

type: adr
adr-id: "0017"
status: For Review
architectural-significance: MEDIUM
domain: ucnb
decision-makers: ["Mark Olliver (pixie79), author"]
superseded-by:
version: "0.1"
last-modified: 2026-12-23
confluence-url:
---

# ADR-0017: Read files inside zip and tar archives by fetching only what is asked for

| | |
|---|---|
| **State** | For Review |
| **Architectural Significance** | MEDIUM |
| **Domain** | ucnb |
| **Document version** | 0.1 |

## Reference

[PLAN.md](../../PLAN.md) (build phases and test plan) and the [README](../../README.md).

## Summary

`'zip://<archive>/<file>'` and `'tar://<archive>/<file>'` in SQL. ucnb reads the archive's index with range requests, downloads only the wanted members into a private temporary folder, and rewrites the SQL to the local path.

## Context

Inbound files arrive as archives, often multi-gigabyte, on S3 or behind HTTPS. DuckDB reads single compressed files but not archives. Community extensions exist for zip and plain tar, but they are third-party code that would have to be embedded, and none covers `.tar.gz`.

## Decision makers

- Mark Olliver (pixie79), author — primary decision maker

## Recommended option

Option 1.

## Options considered + consequences

### Option 1: Unpack in ucnb, with ranged reads

**Description:** Zip and plain tar are read by seeking (HTTP `Range`), `.tar.gz` from the start. Fetched with the covering source's credential; S3 requests are signed with the AWS SDK's signer. Guards: safe member names, byte and file limits counted as written, the network allowlist.

**Consequences:**
- Pros: one named file from a large zip or tar costs kilobytes; covers `.tar.gz`; no third-party extension; works with the allowlist on.
- Cons: members are copied to local disk before DuckDB reads them and fetched again per query; no SFTP, Unity Catalog volumes or encrypted zips; S3 signing is unverified against real AWS; two more crates (`zip`, `tar`).

### Option 2: Embed the `zipfs` and `tarfs` community extensions

**Description:** `zip://` and `tar://` handled inside DuckDB.

**Consequences:**
- Pros: no local copy; DuckDB's own credentials and globbing.
- Cons: third-party code in the binary; no `.tar.gz`; must be rebuilt and re-vetted for every DuckDB version.

### Option 3: Download and unpack the whole archive

**Description:** Fetch through DuckDB, unpack everything.

**Consequences:**
- Pros: simplest.
- Cons: a multi-gigabyte archive costs its full size in time and disk for one file.

## Document version history

| Version | Date | Notes |
|---------|------|-------|
| 0.1 | 2026-12-23 | Initial draft, written from the working implementation. |
