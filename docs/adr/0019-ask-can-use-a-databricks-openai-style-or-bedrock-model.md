---
Title: Ask can use a Databricks, OpenAI-style or Bedrock model
Space: ARCH
Parent: ADRs
Layout: article

type: adr
adr-id: "0019"
status: For Review
architectural-significance: LOW
domain: ucnb
decision-makers: ["Mark Olliver (pixie79), author"]
superseded-by:
version: "0.1"
last-modified: 2026-12-23
confluence-url:
---

# ADR-0019: Ask can use a Databricks, OpenAI-style or Bedrock model

| | |
|---|---|
| **State** | For Review |
| **Architectural Significance** | LOW |
| **Domain** | ucnb |
| **Document version** | 0.1 |

## Reference

[PLAN.md](../../PLAN.md) (build phases and test plan) and the [README](../../README.md).

## Summary

Ask turned a question into SQL with a Databricks serving endpoint only. The owner asked for local and remote models through OpenAI-style endpoints, Amazon Bedrock and Databricks-hosted models, as the base for further model features.

## Context

People without a serving endpoint, or who must keep even table names on their own machine, could not use Ask. Most model servers, local ones included, speak the OpenAI chat API; Bedrock has its own (Converse) and AWS signing. ucnb already carries the AWS signing code and secret stores.

## Decision makers

- Mark Olliver (pixie79), author — primary decision maker

## Recommended option

One `[ai]` setting with a `provider`: `databricks` (default, unchanged), `openai` (a base address, a model, an optional key) or `bedrock` (a region, a model, optional keys, else AWS's usual places). The same question, table and column names, and read-only rule apply to all. A key may only go over https, or http on this machine. **Tested against stand-in servers only.**

## Options considered + consequences

### Option 1: One setting, three providers, written in ucnb

**Description:** Recommended option

**Consequences:**
- Pros: covers local models, gateways and both clouds with one small module and no new dependency; the OpenAI shape is shared with Databricks serving.
- Cons: three request shapes to keep working; with a remote provider, table and column names leave the machine, which the docs say plainly.

### Option 2: OpenAI-style only

**Description:** Not chosen

**Consequences:**
- Pros: one shape; Bedrock offers an OpenAI-style address for some models.
- Cons: not every Bedrock model or account has it, and it needs its own kind of key rather than the AWS keys ucnb already handles.

### Option 3: A model SDK or gateway library

**Description:** Not chosen

**Consequences:**
- Pros: many providers at once.
- Cons: a large dependency under the cool-down rule for three HTTP calls.

## Document version history

| Version | Date | Notes |
|---------|------|-------|
| 0.1 | 2026-12-23 | Initial draft, written from the working implementation. |
