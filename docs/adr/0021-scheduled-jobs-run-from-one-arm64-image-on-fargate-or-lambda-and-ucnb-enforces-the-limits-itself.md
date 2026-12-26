---
Title: Scheduled jobs run from one arm64 image on Fargate or Lambda, and ucnb enforces the limits itself
Space: ARCH
Parent: ADRs
Layout: article

type: adr
adr-id: "0021"
status: For Review
architectural-significance: MEDIUM
domain: ucnb
decision-makers: ["Mark Olliver (pixie79), author"]
superseded-by:
version: "0.1"
last-modified: 2026-12-26
confluence-url:
---

# ADR-0021: Scheduled jobs run from one arm64 image on Fargate or Lambda, and ucnb enforces the limits itself

| | |
|---|---|
| **State** | For Review |
| **Architectural Significance** | MEDIUM |
| **Domain** | ucnb |
| **Document version** | 0.1 |

## Reference

[PLAN.md](../../PLAN.md) (build phases and test plan) and the [README](../../README.md).

## Summary

Jobs are to run on a schedule on AWS. The owner chose EventBridge Scheduler in front of both Fargate (any length) and Lambda (short, fast to start), from an arm64-only image to keep run costs down, and asked that a job stopped for time or memory says so plainly. ucnb gains `--timeout`, `--memory-limit`, a one-line JSON status per run, and a Lambda runtime loop.

## Context

Left to the platform, a job that runs out of time or memory is killed from outside and the reasons blur: Lambda reports an out-of-memory kill as a generic runtime exit; Fargate reports exit code 137, which also means other things, and has no time limit at all. Two platforms would also mean two ways of finding out what happened.

## Decision makers

- Mark Olliver (pixie79), author — primary decision maker

## Recommended option

ucnb stops inside the platform's limits and reports in one shape. `--timeout` ends the job with exit code 124. `--memory-limit` caps DuckDB, which spills to disk where it can and otherwise fails with its own error, exit code 125. `--job` adds a final JSON line (name, status, seconds, peak memory, message). `ucnb lambda` speaks Lambda's runtime API: each event names one job, run as a fresh child process, with both limits defaulted from the function's own (its deadline less five seconds; 70% of its memory); a failed job fails the invocation with a typed error. One arm64 image, with `lambda` as its default command, serves both platforms; it carries uv and a ready Python environment, so Python cells run with a read-only file system and no network, and `python.requirements` with a private index covers a team's own packages. **Not yet run on AWS.**

## Options considered + consequences

### Option 1: Limits and status in ucnb; one image; a small runtime loop of our own

**Description:** Recommended option

**Consequences:**
- Pros: the same reason and the same log line on both platforms; no new dependency; a job cannot leak state into the next, because each is its own process.
- Cons: a limit set too close can still be beaten by the platform, which leaves no status line, so platform alarms are still needed; the timeout ends the process without unwinding; a Python package added on top means building the environment into a derived image (`ucnb python-env`), since nothing can be installed when a job runs.

### Option 2: Rely on each platform's own signals

**Description:** Not chosen

**Consequences:**
- Pros: no code.
- Cons: the cause of a kill is often not stated, and each platform says it differently.

### Option 3: The AWS Lambda Rust runtime crate

**Description:** Not chosen

**Consequences:**
- Pros: maintained by AWS.
- Cons: a dependency tree under the cool-down rule for two HTTP calls; it would run jobs inside one long-lived process.

### Option 4: Images for both processor types

**Description:** Not chosen

**Consequences:**
- Pros: runs anywhere.
- Cons: the owner asked for arm64 only, the cheaper type; x86-64 binaries are still released.

## Document version history

| Version | Date | Notes |
|---------|------|-------|
| 0.1 | 2026-12-26 | Initial draft, written from the working implementation. |
