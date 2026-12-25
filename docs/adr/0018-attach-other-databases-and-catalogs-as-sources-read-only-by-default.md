---
Title: Attach other databases and catalogs as sources, read-only by default
Space: ARCH
Parent: ADRs
Layout: article

type: adr
adr-id: "0018"
status: For Review
architectural-significance: MEDIUM
domain: ucnb
decision-makers: ["Mark Olliver (pixie79), author"]
superseded-by:
version: "0.4"
last-modified: 2026-12-23
confluence-url:
---

# ADR-0018: Attach other databases and catalogs as sources, read-only by default

| | |
|---|---|
| **State** | For Review |
| **Architectural Significance** | MEDIUM |
| **Domain** | ucnb |
| **Document version** | 0.4 |

## Reference

[PLAN.md](../../PLAN.md) (build phases and test plan) and the [README](../../README.md).

## Summary

PostgreSQL, Lakebase, AWS Glue, Amazon Athena, Amazon Redshift and Delta Sharing become source kinds beside files. A database is attached as a catalog named after the source, read-only unless switched to writable (per source in the notebook, one `--write` switch for CLI jobs), with its credential from the same secret stores; every extension needed is built into the binary; the same config serves the notebook UI and the CLI. Built: PostgreSQL, Lakebase, Glue, Athena, Redshift, Iceberg REST catalogs and Delta Sharing (the last as views over the files the sharing server names, refreshed before their addresses run out). Of these, PostgreSQL and Iceberg REST are tested in CI against real servers. Details of the first five: PostgreSQL, Lakebase, Glue, Athena and Redshift (the AWS ones **not run against real services**; their keys are not tied to one bucket). Redshift is the exception to read-only: the owner chose on 24 December 2026 to let `redshift_query` run in every mode and rely on Redshift permissions, with a warning in the docs, the log and the notebook. The per-source write switch guards against accidents, not against the user, who holds the credentials anyway; read-only requests (generated SQL) are the boundary ucnb enforces.

## Context

Data people need sits outside Unity Catalog: operational PostgreSQL databases, Lakebase, Glue catalogs, Redshift, and tables shared with open Delta Sharing. ucnb's sources were files only (HTTPS, S3, SFTP).

Checked against DuckDB 2.0: the core `postgres` extension attaches PostgreSQL but does not work with Redshift; Glue can be attached only as an Iceberg catalog, which DuckDB calls experimental; AWS publishes its own Athena and Redshift extensions, outside DuckDB's core set: Athena's shows schemas and tables, Redshift's runs Redshift SQL through `redshift_query` and lists no tables; Delta Sharing has community extensions only. Lakebase is PostgreSQL whose password is a one-hour token from the workspace.

## Decision makers

- Mark Olliver (pixie79), author — primary decision maker

## Recommended option

Option 1, with the choices the owner made on 24 December 2026: Glue as Iceberg only, Athena and Redshift through AWS's extensions, Delta Sharing written into ucnb; and every source able to take writes, read-only until write mode is switched on.

## Options considered + consequences

### Option 1: One source kind per system, read-only by default, extensions embedded

**Description:** `kind = "postgres"` with `scope = "postgres://host/database"`; the password sits in a DuckDB secret, not the attach text; while read-only, the connection asks the server to refuse writes and SQL that could get round the catalog (`postgres_query`, `postgres_execute`, an attach of the user's own) is refused; a source is writable in the notebook only with its own `write = true` and `read_only = false`, and in `ucnb sql` / `ucnb run` with `--write`, which covers every source. Lakebase is the same kind with `secret = "lakebase:<workspace>/<endpoint>"`, a token ucnb asks the workspace for and renews. Glue, Athena, Redshift and Delta Sharing follow as their own kinds.

**Consequences:**
- Pros: tables read like any other (`orders_db.public.orders`), from the UI, `ucnb sql` and `ucnb run`; no download at run time; no write reaches a database unless write mode was asked for.
- Cons: one more embedded extension per system, each to be re-fetched when DuckDB changes; Athena's and Redshift's come from AWS's repository with AWS's signing keys, carried as a private local repository; database sources cannot yet be combined with the network allowlist; Lakebase is **not verified against a real instance**.

### Option 2: Let users attach by hand in SQL

**Description:** Document `ATTACH` and leave credentials to the user.

**Consequences:**
- Pros: no code.
- Cons: passwords end up in notebooks and in `duckdb_databases()`; nothing works behind a firewall without the extensions; writes are possible.

### Option 3: Community extensions for everything

**Description:** Embed community-maintained extensions, including for Delta Sharing.

**Consequences:**
- Pros: least to build.
- Cons: third-party code outside DuckDB's core set and outside the dependency rules; the owner chose to write Delta Sharing into ucnb instead.

## Document version history

| Version | Date | Notes |
|---------|------|-------|
| 0.1 | 2026-12-23 | Initial draft, written from the working implementation. |
| 0.2 | 2026-12-23 | Sources are read-only by default and switched to writable per source (notebook) or by --write (jobs); Glue built. |
| 0.3 | 2026-12-23 | Athena and Redshift built on AWS's own extensions. Redshift is outside read-only mode by the owner's decision, with a warning. |
| 0.4 | 2026-12-23 | Open sharing built both ways, by the owner's choice: Iceberg REST catalogs, and a Delta Sharing client in Rust. |
