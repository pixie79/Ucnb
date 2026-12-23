---
Title: Authenticate with the community Databricks SDK and re-attach catalogs when tokens rotate
Space: ARCH
Parent: ADRs
Layout: article

type: adr
adr-id: "0003"
status: For Review
architectural-significance: HIGH
domain: ucnb
decision-makers: ["Mark Olliver (pixie79), author"]
superseded-by:
version: "0.1"
last-modified: 2026-12-23
confluence-url:
---

# ADR-0003: Authenticate with the community Databricks SDK and re-attach catalogs when tokens rotate

| | |
|---|---|
| **State** | For Review |
| **Architectural Significance** | HIGH |
| **Domain** | ucnb |
| **Document version** | 0.1 |

## Reference

[PLAN.md](../../PLAN.md) (build phases and test plan) and the [README](../../README.md).

## Summary

Each workspace signs in through `community-databricks-core`'s default credential chain. ucnb copies the current bearer token into a per-workspace DuckDB secret and, when the SDK rotates the token, replaces the secret and re-attaches that workspace's catalogs.

## Context

DuckDB's `unity_catalog` secret accepts only a bearer token. OAuth tokens last about an hour, so something must keep DuckDB's copy current.

Testing the real extension against stand-in workspaces showed that an attached catalog keeps the token it was attached with: replacing the secret alone has no effect. Without re-attaching, queries would start failing about an hour into a session.

```mermaid
%% name: credential-flow
sequenceDiagram
  participant U as ucnb
  participant W as Databricks workspace
  participant S as Cloud storage
  U->>W: sign in (SDK chain), get OAuth token
  U->>U: CREATE SECRET, ATTACH catalog
  U->>W: list schemas / tables (bearer token)
  U->>W: temporary-table-credentials (bearer token)
  W-->>U: short-lived credential scoped to the table path
  U->>S: read Delta log + Parquet (vended credential)
  Note over U,W: token rotates about hourly, then replace secret and re-attach
```

## Decision makers

- Mark Olliver (pixie79), author — primary decision maker

## Recommended option

Option 1, with re-attach on by default (`reattach_on_refresh = true`).

## Options considered + consequences

### Option 1: SDK credential chain + secret refresh + re-attach

**Description:** A background task compares the SDK's current token with the one DuckDB holds, once a minute.

**Consequences:**
- Pros: same sign-in as the official SDKs (CLI login, env vars, profiles, M2M); tokens only in memory; verified to pick up a rotated token.
- Cons: a query in flight at the moment of re-attach may fail; not yet observed against a live workspace.

### Option 2: Long-lived personal access tokens

**Description:** Users paste a PAT into config.

**Consequences:**
- Pros: nothing to refresh.
- Cons: long-lived secrets on disk; against Databricks guidance; kept only as a paste-in option held in memory.

### Option 3: Replace the secret only

**Description:** The original design.

**Consequences:**
- Pros: no disruption to running queries.
- Cons: does not work: the attached catalog ignores the new secret.

## Document version history

| Version | Date | Notes |
|---------|------|-------|
| 0.1 | 2026-12-23 | Initial draft, written from the working implementation. |
