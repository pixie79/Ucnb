---
Title: Hold dependencies for 48 hours and never build on yanked crates
Space: ARCH
Parent: ADRs
Layout: article

type: adr
adr-id: "0014"
status: For Review
architectural-significance: MEDIUM
domain: ucnb
decision-makers: ["Mark Olliver (pixie79), author"]
superseded-by:
version: "0.1"
last-modified: 2026-12-23
confluence-url:
---

# ADR-0014: Hold dependencies for 48 hours and never build on yanked crates

| | |
|---|---|
| **State** | For Review |
| **Architectural Significance** | MEDIUM |
| **Domain** | ucnb |
| **Document version** | 0.1 |

## Reference

[PLAN.md](../../PLAN.md) (build phases and test plan) and the [README](../../README.md).

## Summary

`Cargo.lock` may only name crate versions published at least 48 hours ago and never a yanked one. CI checks this on every change and daily, with cargo-deny for advisories, licences and sources.

## Context

ucnb holds Databricks and cloud credentials on analysts' machines. Malicious or broken crate releases are usually found and yanked within a day or two of publication, so the newest version is the riskiest one.

## Decision makers

- Mark Olliver (pixie79), author — primary decision maker

## Recommended option

Option 1. Exceptions (our own crates; a security fix that cannot wait) are written in `cooldown.toml` with a reason and an expiry.

## Options considered + consequences

### Option 1: Cool-down check on the lockfile

**Description:** `scripts/check-cooldown.py` reads `Cargo.lock` and the crates.io index (publish time and yanked flag); `--pin` moves a too-new crate back. cargo-deny covers advisories, licences and sources.

**Consequences:**
- Pros: no service to run; works offline from the index; a yank or advisory after merge is caught by the daily run.
- Cons: a fix can be up to 48 hours late unless an exception is added; pinning interdependent crates can take two rounds; the CI job has not run on GitHub yet.

### Option 2: Dependabot or Renovate with a minimum release age

**Description:** Let the bot delay its pull requests.

**Consequences:**
- Pros: no script to own.
- Cons: only delays the bot; a manual `cargo update` bypasses it.

### Option 3: Vendor all crates

**Description:** Commit `vendor/`.

**Consequences:**
- Pros: builds need no registry.
- Cons: large diffs nobody reviews; does not by itself stop a bad version being vendored.

## Document version history

| Version | Date | Notes |
|---------|------|-------|
| 0.1 | 2026-12-23 | Initial draft, written from the working implementation. |
