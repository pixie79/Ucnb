---
Title: Sign in from the UI with the SDK's browser flow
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

# ADR-0016: Sign in from the UI with the SDK's browser flow

| | |
|---|---|
| **State** | For Review |
| **Architectural Significance** | MEDIUM |
| **Domain** | ucnb |
| **Document version** | 0.1 |

## Reference

[PLAN.md](../../PLAN.md) (build phases and test plan) and the [README](../../README.md).

## Summary

The Connection dialog starts the community SDK's `external-browser` sign-in (OAuth authorisation code with PKCE) on Databricks' own page. The browser returns to a one-off loopback listener; the SDK keeps the tokens in memory and refreshes them.

## Context

People without the Databricks CLI had to paste a token. The flow was first written inside ucnb, then moved into `community-databricks-core` 0.2.2 so every tool shares one implementation.

## Decision makers

- Mark Olliver (pixie79), author — primary decision maker

## Recommended option

Option 1. ucnb adds two guards of its own around the SDK call: the HTTP client it passes never follows redirects, and the token endpoint must be https.

## Options considered + consequences

### Option 1: The SDK's `BrowserLogin`

**Description:** Public client `databricks-cli` with its fixed redirect `http://localhost:8020` (or `oauth_client_id`); the SDK serves the redirect, checks `state` and echoes nothing from the request.

**Consequences:**
- Pros: nothing to install; no token is typed or pasted; tokens never reach disk or the browser page; one implementation shared with other tools.
- Cons: sign in again after each restart; port 8020 is shared with `databricks auth login`; the page says signed in just before the code is exchanged; not yet run against a real workspace.

### Option 2: Run `databricks auth login` as a child process

**Description:** Let the CLI do the flow and its token cache.

**Consequences:**
- Pros: few lines; survives restarts.
- Cons: needs the CLI installed, which is the thing this avoids.

### Option 3: Keep a copy of the flow in ucnb

**Description:** The first implementation, `src/oauth.rs`.

**Consequences:**
- Pros: no dependency on an SDK release.
- Cons: two implementations to keep safe; removed once the SDK released it.

## Document version history

| Version | Date | Notes |
|---------|------|-------|
| 0.1 | 2026-12-23 | Initial draft, written from the working implementation. |
