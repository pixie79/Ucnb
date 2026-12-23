---
Title: Embed DuckDB extension files in the binary for firewalled networks
Space: ARCH
Parent: ADRs
Layout: article

type: adr
adr-id: "0008"
status: For Review
architectural-significance: HIGH
domain: ucnb
decision-makers: ["Mark Olliver (pixie79), author"]
superseded-by:
version: "0.1"
last-modified: 2026-12-23
confluence-url:
---

# ADR-0008: Embed DuckDB extension files in the binary for firewalled networks

| | |
|---|---|
| **State** | For Review |
| **Architectural Significance** | HIGH |
| **Domain** | ucnb |
| **Document version** | 0.1 |

## Reference

[PLAN.md](../../PLAN.md) (build phases and test plan) and the [README](../../README.md).

## Summary

Release builds embed DuckDB's own signed `unity_catalog`, `delta` and `httpfs` extension files. ucnb unpacks them to a private cache folder on first start and tells DuckDB to load only from there, so nothing is downloaded at run time.

## Context

DuckDB downloads an extension the first time it is used. Corporate firewalls block that, and the extensions ucnb depends on are not part of the DuckDB core that the Rust crate can compile in.

## Decision makers

- Mark Olliver (pixie79), author — primary decision maker

## Recommended option

Option 1. It meets the requirement with DuckDB's official artefacts and a small amount of code.

## Options considered + consequences

### Option 1: Embed the official extension files

**Description:** `scripts/fetch-extensions.sh` downloads them at build time; `build.rs` embeds them; start-up unpacks them.

**Consequences:**
- Pros: no run-time downloads; DuckDB still verifies the signatures; verified by loading all three with no network.
- Cons: about 52 MB more per platform; files must match the linked DuckDB version exactly, per platform; about three seconds on first start.

### Option 2: Statically link the extensions

**Description:** Build DuckDB from source with the out-of-tree extensions linked in.

**Consequences:**
- Pros: truly one artefact with nothing unpacked.
- Cons: a custom CMake/vcpkg build of DuckDB plus the Rust Delta kernel for every platform; a large ongoing maintenance cost.

### Option 3: Ship extensions beside the binary or mirror the repository internally

**Description:** Point DuckDB at a local folder or an internal mirror.

**Consequences:**
- Pros: simple build.
- Cons: no longer a single file; a mirror is infrastructure someone must run.

## Document version history

| Version | Date | Notes |
|---------|------|-------|
| 0.1 | 2026-12-23 | Initial draft, written from the working implementation. |
