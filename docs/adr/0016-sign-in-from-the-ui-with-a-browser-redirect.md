---
Title: Sign in from the UI with a browser redirect
Space: ARCH
Parent: ADRs
Layout: article

type: adr
adr-id: "0016"
status: For Review
architectural-significance: MEDIUM
domain: ucnb
decision-makers: ["Mark Olliver (pixie79), author"]
superseded-by:
version: "0.1"
last-modified: 2026-12-23
confluence-url:
---

# ADR-0016: Sign in from the UI with a browser redirect

| | |
|---|---|
| **State** | For Review |
| **Architectural Significance** | MEDIUM |
| **Domain** | ucnb |
| **Document version** | 0.1 |

## Reference

[PLAN.md](../../PLAN.md) (build phases and test plan) and the [README](../../README.md).

## Summary

The Connection dialog can start an OAuth sign-in (authorisation code with PKCE) on Databricks' own page. The browser returns to a one-off loopback listener; ucnb keeps the tokens in memory and renews them.

## Context

People without the Databricks CLI had to paste a token. The community SDK (0.2.1) has service, cloud and CLI-delegated sign-ins but no browser flow of its own.

## Decision makers

- Mark Olliver (pixie79), author — primary decision maker

## Recommended option

Option 1 now, written so `src/oauth.rs` can be offered to the SDK as a pull request and then deleted here.

## Options considered + consequences

### Option 1: Browser flow inside ucnb

**Description:** Endpoints from the SDK's discovery; public client `databricks-cli` with its fixed redirect `http://localhost:8020` (or a configured client); `state` checked before anything else; nothing from the request is echoed.

**Consequences:**
- Pros: nothing to install; no token is typed or pasted; tokens never reach disk or the browser page.
- Cons: sign in again after each restart; port 8020 is shared with `databricks auth login`; not yet run against a real workspace.

### Option 2: Run `databricks auth login` as a child process

**Description:** Let the CLI do the flow and its token cache.

**Consequences:**
- Pros: few lines; survives restarts.
- Cons: needs the CLI installed, which is the thing this avoids.

### Option 3: Wait for the SDK

**Description:** Add the flow upstream first.

**Consequences:**
- Pros: one implementation for every tool.
- Cons: blocks ucnb on an SDK release.

## Document version history

| Version | Date | Notes |
|---------|------|-------|
| 0.1 | 2026-12-23 | Initial draft, written from the working implementation. |
