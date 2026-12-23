---
name: live-checklist
description: Walk through ucnb's live Databricks workspace checklist and record the results. Use when someone has a real workspace to test against, or asks what is still unverified.
---

# Live workspace checklist

Automated tests use stand-in workspaces. Reading real tables from real
cloud storage is only proven here. The list is PLAN.md section 5.2; work
through it in order and record each result.

## Before starting

- A config with at least one real workspace (see README, "Config").
  A catalog called `main` needs a `prefix`.
- The user signed in (`databricks auth login`) or M2M variables set.
- Never ask for, print or store a token. If the user pastes one into the
  chat, tell them to revoke it.

## For each item

1. Say what you are about to check and what a pass looks like.
2. Run it, or ask the user to and report back what they saw.
3. Record: pass or fail, the exact error text on failure, and the
   DuckDB version, cloud and platform.

## Reading failures

| Symptom | Likely cause |
|---|---|
| 403 from storage | Bucket or storage account limited to a VPC, endpoint or IP range; the read comes from the user's machine |
| Permission error naming `EXTERNAL USE SCHEMA` | Grant missing, or external data access not enabled on the metastore |
| Table "not supported" | Row filters, column masks, a view, a materialized view or a streaming table |
| Works, then fails after about an hour | Token rotation; check `reattach_on_refresh` is not turned off |
| Extension fails to load | Embedded extension version does not match the linked DuckDB |

## Afterwards

Update the status lines in PLAN.md and README.md with what is now
verified. A result that changes a design choice gets an ADR update (see
the `adr` skill).
