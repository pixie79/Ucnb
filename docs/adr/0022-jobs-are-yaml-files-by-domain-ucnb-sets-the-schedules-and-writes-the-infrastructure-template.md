---
Title: Jobs are YAML files by domain; ucnb sets the schedules and writes the infrastructure template
Space: ARCH
Parent: ADRs
Layout: article

type: adr
adr-id: "0022"
status: Draft
architectural-significance: HIGH
domain: ucnb
decision-makers: ["Mark Olliver (pixie79), author"]
superseded-by:
version: "0.1"
last-modified: 2026-12-26
confluence-url:
---

# ADR-0022: Jobs are YAML files by domain; ucnb sets the schedules and writes the infrastructure template

| | |
|---|---|
| **State** | Draft |
| **Architectural Significance** | HIGH |
| **Domain** | ucnb |
| **Document version** | 0.1 |

## Reference

[PLAN.md](../../PLAN.md) (build phases and test plan) and the [README](../../README.md).

## Summary

The owner asked for a job scheduling system kept in git and deployed by CI/CD, a status view over CloudWatch and EventBridge, alerts by importance, and a way to tell lineage and dependency between jobs. This record holds the decisions made on 26 December 2026 and the proposal for the part still open. Nothing here is built.

## Context

Two groups own two different things. Data engineers and end users own jobs: what runs, when, how important it is. A platform team owns where it runs: network, roles, sizes. They should sit in one repository but be approved by different people. EventBridge Scheduler only knows time, so it cannot express that one job follows another, and nothing yet records which tables a job reads or writes.

## Decision makers

- Mark Olliver (pixie79), author — primary decision maker

## Recommended option

Decided by the owner: (1) one YAML file per job, in a folder per domain (`jobs/<domain>/<job>.yaml`), so CODEOWNERS can give each domain its own approvers; (2) a separate infra YAML in the same repository, from which ucnb writes a CloudFormation template; (3) ucnb sets the schedules itself through the EventBridge Scheduler API, showing a diff before it applies; (4) the status view lives inside ucnb, to be wrapped in a service with sign-in later if wanted; (5) alerts are AWS rules and topics, generated from the job files' importance levels. Proposed for the open part: every run records the tables it read and wrote, taken from the SQL it ran, in its status line; a job file may declare `needs`, and `ucnb jobs check` fails CI on a cycle, an unknown job, or a job that reads a table another job writes without declaring it; a job with `needs` has no clock schedule and is started by an EventBridge rule on the success of what it needs, checking at start that all of them have succeeded for the same run date; `ucnb jobs graph` draws the result.

## Options considered + consequences

### Option 1: Job files by domain, schedules by API, infrastructure by generated template, lineage recorded by each run

**Description:** Recommended option

**Consequences:**
- Pros: each group approves only its own files; a schedule change needs no stack update; lineage costs job authors nothing because ucnb already has the SQL; dependencies are checked against what jobs really read.
- Cons: ucnb needs AWS permissions to write schedules; table-level lineage only, and only for SQL (Python cells are opaque); a job with several `needs` relies on a check at start, not on an orchestrator.

### Option 2: Step Functions for dependencies

**Description:** Open

**Consequences:**
- Pros: a real orchestrator: joins, retries and a visual run history.
- Cons: one state machine per chain to generate and deploy, and a second place to look for status.

### Option 3: Hand-written dependencies only

**Description:** Not chosen

**Consequences:**
- Pros: simplest to build.
- Cons: they drift from what the SQL does, and say nothing about lineage.

### Option 4: Everything, schedules included, in the infrastructure template

**Description:** Not chosen

**Consequences:**
- Pros: one deployment path.
- Cons: every job change becomes a stack update approved by the platform team; the owner chose the API for schedules.

## Document version history

| Version | Date | Notes |
|---------|------|-------|
| 0.1 | 2026-12-26 | Initial draft of a proposal; nothing is built yet. |
