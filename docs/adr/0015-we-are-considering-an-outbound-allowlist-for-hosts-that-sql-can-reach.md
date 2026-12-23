---
Title: We are considering an outbound allowlist for hosts that SQL can reach
Space: ARCH
Parent: ADRs
Layout: article

type: adr
adr-id: "0015"
status: Draft
architectural-significance: HIGH
domain: ucnb
decision-makers: ["Mark Olliver (pixie79), author"]
superseded-by:
version: "0.1"
last-modified: 2026-12-23
confluence-url:
---

# ADR-0015: We are considering an outbound allowlist for hosts that SQL can reach

| | |
|---|---|
| **State** | Draft |
| **Architectural Significance** | HIGH |
| **Domain** | ucnb |
| **Document version** | 0.1 |

## Reference

[PLAN.md](../../PLAN.md) (build phases and test plan) and the [README](../../README.md).

## Summary

Proposal: after start-up, DuckDB may only reach the hosts and buckets ucnb knows about (configured workspaces, their table storage, configured sources and an explicit extra list), and may not write files or re-open access. Built first on DuckDB's own `allowed_directories` switch; a filtering proxy only if testing shows a gap.

## Context

SQL can read from and write to any URL (`COPY … TO 'https://…'`, `read_csv('https://…?d=' || secret)`). An imported notebook, a model-written query or a pasted snippet could send governed rows anywhere. Read-only mode stops `COPY`, not a URL built from data.

Checked on DuckDB 2.0.0 with stand-in servers: with `allowed_directories` set and `enable_external_access = false`, reads from a listed URL prefix work, other hosts, local files, `COPY` out and `INSTALL` are refused, a Unity Catalog attach works only when its endpoint is listed, and neither setting can be changed back from SQL. A listed prefix is matched as text, so `…/ok/../other` gets through: rules are only safe per host or per bucket. `http_proxy` carries HTTPS and S3 traffic (the proxy sees the host name) but not plain HTTP to loopback, and SQL can reset it unless `lock_configuration` is on.

Not yet known: whether Delta table reads (which use their own HTTP client) obey either control, and how table storage locations can be listed before they are known.

## Decision makers

- Mark Olliver (pixie79), author — primary decision maker

## Recommended option

Option 1, starting with a spike on the two unknowns, and off by default until the live checklist passes with it on.

## Options considered + consequences

### Option 1: DuckDB's own allowlist, set after start-up

**Description:** Build the list from config: each workspace host, each source's host or bucket, `allow_hosts` and `allow_buckets` in config. After secrets and attaches: `allowed_directories`, `allow_persistent_secrets = false`, `enable_external_access = false`, `lock_configuration = true`. `mode = "off" | "enforce"`.

**Consequences:**
- Pros: a few lines and no new moving part; DuckDB refuses the request before any network call; also closes local file reads and writes from SQL; cannot be undone by SQL.
- Cons: host or bucket granularity only; job-mode `--out` and notebook save must write through Rust, not `COPY`; token refresh re-attach and source re-lookup must still work after the lock; table storage buckets must be listed by hand unless they can be discovered; Delta coverage unproven.

### Option 2: Filtering proxy inside ucnb

**Description:** A loopback CONNECT proxy; DuckDB's `http_proxy` and the process proxy variables point at it; it allows or refuses by host name.

**Consequences:**
- Pros: covers clients that ignore DuckDB's file-system checks if they honour proxy variables; gives a log of every host contacted.
- Cons: more code and a new listener; sees host names only; plain HTTP to loopback bypasses it; needs `lock_configuration` anyway.

### Option 3: Operating-system or network controls only

**Description:** Leave it to the corporate proxy, firewall or a container.

**Consequences:**
- Pros: no code; strongest when present.
- Cons: not present on most laptops; cannot tell ucnb's traffic from the user's browser.

## Document version history

| Version | Date | Notes |
|---------|------|-------|
| 0.1 | 2026-12-23 | Initial draft of a proposal; nothing is built yet. |
