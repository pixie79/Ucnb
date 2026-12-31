---
name: ucnb-sources
description: Connect ucnb to data outside Unity Catalog (S3, an HTTPS API, SFTP, PostgreSQL or Lakebase, AWS Glue, Athena, Redshift, an Iceberg REST catalog, Delta Sharing) by adding a source to the config with its secret kept in a secret store. Use when asked to add, fix or explain a [sources.*] entry or a secret reference.
---

# External sources in ucnb

A source is a `[sources.<name>]` block in the config. Full detail and one
worked example per kind: `docs/sources.md`. `examples/config/sources.toml`
has three to copy.

## Rules

1. **Never put a credential in the config.** `secret` says where it is
   kept:

   | Form | Where |
   |---|---|
   | `aws-sm:<name>` or `aws-sm:<name>#<field>` | AWS Secrets Manager |
   | `databricks:<workspace>/<scope>/<key>` | Databricks secrets |
   | `env:NAME` | an environment variable |
   | `lakebase:<workspace>/<endpoint path>` | a Lakebase token ucnb asks for and renews |

2. **`scope` is as narrow as the task allows** and ends in `/` for files
   and APIs (`s3://bucket/folder/`, `https://api.example.com/v1/`). The
   credential is only ever used inside it.
3. **Read-only by default.** A database source is writable only with
   `write = true` on that source and `read_only = false`, or a job's
   `--write`.
4. **Redshift is the exception**: it is sent its own SQL
   (`redshift_query('<source>', '...')`), which ucnb cannot make
   read-only. Its keys must have SELECT only. Say so when adding one.

## Steps

1. Pick the `kind`: `s3`, `http`, `sftp`, `postgres`, `glue`, `athena`,
   `redshift`, `iceberg`, `delta_sharing`.
2. Copy that kind's block from `docs/sources.md` and fill it in.
3. Start ucnb, or run a one-line query, and read the error if the source
   is "not ready": it names the secret that could not be read.
4. Query it: files and APIs by address (`FROM 's3://bucket/folder/x.parquet'`),
   databases and catalogs by the source's name (`FROM orders_db.public.orders`).

If `[network] mode = "enforce"` is on, a source's host or bucket is
allowed automatically; other addresses must be listed under `allow`.
