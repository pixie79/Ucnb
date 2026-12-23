---
Title: Limit what SQL can reach with DuckDB's own allowlist
Space: ARCH
Parent: ADRs
Layout: article

type: adr
adr-id: "0015"
status: For Review
architectural-significance: HIGH
domain: ucnb
decision-makers: ["Mark Olliver (pixie79), author"]
superseded-by:
version: "1.0"
last-modified: 2026-12-23
confluence-url:
---

# ADR-0015: Limit what SQL can reach with DuckDB's own allowlist

| | |
|---|---|
| **State** | For Review |
| **Architectural Significance** | HIGH |
| **Domain** | ucnb |
| **Document version** | 1.0 |

## Reference

[PLAN.md](../../PLAN.md) (build phases and test plan) and the [README](../../README.md).

## Summary

With `[network] mode = "enforce"`, ucnb builds a list from config (workspace hosts, source hosts and buckets, plus `allow`), loads every extension it will need, then sets `allowed_directories`, `allowed_paths` and `enable_external_access = false`. Off by default.

## Context

SQL can read from and write to any URL (`COPY … TO 'https://…'`, `read_csv('https://…?d=' || secret)`). An imported notebook, a model-written query or a pasted snippet could send governed rows anywhere. Read-only mode stops `COPY`, not a URL built from data.

Checked on DuckDB 2.0.0 with stand-in servers: listed hosts and buckets can be read; other hosts, URLs built from data, local files, `COPY` out and `INSTALL` are refused before any request; a Unity Catalog attach works only when its endpoint is listed; none of it can be changed back from SQL. A listed prefix is matched as text, so `…/ok/../other` gets through: rules are per host or bucket only.

## Decision makers

- Mark Olliver (pixie79), author — primary decision maker

## Recommended option

Option 1. A filtering proxy is added only if the live checklist shows traffic that escapes it.

## Options considered + consequences

### Option 1: DuckDB's own allowlist, set after start-up

**Description:** Job output keeps working through `allowed_paths` (the one `--out` file) or the `--out-dir` folder, so `COPY` stays blocked everywhere else. ucnb's own downloads for SQL (archives) check the same list in Rust. Start-up fails if the list cannot be applied.

**Consequences:**
- Pros: a few lines and no new moving part; refused before any network call; also closes local file reads and writes from SQL; cannot be undone by SQL.
- Cons: host or bucket granularity only; table storage buckets must be listed by hand; an extension cannot be loaded for the first time afterwards; **whether Delta table reads obey it is not verified**.

### Option 2: Filtering proxy inside ucnb

**Description:** A loopback CONNECT proxy; DuckDB's `http_proxy` and the process proxy variables point at it.

**Consequences:**
- Pros: covers clients that ignore DuckDB's file-system checks if they honour proxy variables; logs every host contacted.
- Cons: more code and a new listener; host names only; plain HTTP to loopback bypasses it; SQL can reset the setting unless configuration is locked.

### Option 3: Operating-system or network controls only

**Description:** Leave it to the corporate proxy, firewall or a container.

**Consequences:**
- Pros: no code; strongest when present.
- Cons: not present on most laptops; cannot tell ucnb's traffic from the user's browser.

## Document version history

| Version | Date | Notes |
|---------|------|-------|
| 0.1 | 2026-12-23 | Initial draft of a proposal; nothing is built yet. |
| 1.0 | 2026-12-23 | Draft to For Review: built on DuckDB's own allowlist; off by default. |
