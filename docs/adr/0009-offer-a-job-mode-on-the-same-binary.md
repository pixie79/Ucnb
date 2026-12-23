---
Title: Offer a job mode on the same binary
Space: ARCH
Parent: ADRs
Layout: article

type: adr
adr-id: "0009"
status: For Review
architectural-significance: MEDIUM
domain: ucnb
decision-makers: ["Mark Olliver (pixie79), author"]
superseded-by:
version: "0.1"
last-modified: 2026-12-23
confluence-url:
---

# ADR-0009: Offer a job mode on the same binary

| | |
|---|---|
| **State** | For Review |
| **Architectural Significance** | MEDIUM |
| **Domain** | ucnb |
| **Document version** | 0.1 |

## Reference

[PLAN.md](../../PLAN.md) (build phases and test plan) and the [README](../../README.md).

## Summary

`ucnb sql` and `ucnb run notebook.ipynb` execute without the web server, write results to the terminal or to files, and exit non-zero on any failure. A workspace that cannot sign in is an error.

## Context

Notebooks built interactively are worth scheduling, and predefined SQL is worth running from scripts, without a second tool or a different engine.

## Decision makers

- Mark Olliver (pixie79), author — primary decision maker

## Recommended option

Option 1.

## Options considered + consequences

### Option 1: Subcommands on the same binary

**Description:** Same engine, config and auth; no listener.

**Consequences:**
- Pros: one artefact; identical SQL behaviour interactively and in jobs; the binary starts in tens of milliseconds, so start-up cost is sign-in and attach.
- Cons: runs SQL cells only; Python and Genie cells are skipped.

### Option 2: A separate runner

**Description:** A second program or a Python wrapper.

**Consequences:**
- Pros: could be smaller.
- Cons: two things to version and distribute; behaviour can drift.

## Document version history

| Version | Date | Notes |
|---------|------|-------|
| 0.1 | 2026-12-23 | Initial draft, written from the working implementation. |
