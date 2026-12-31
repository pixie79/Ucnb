# Getting started

Install, configure, sign in and find your way round the notebook.

## Quick start

```zsh
mkdir -p ~/.config/ucnb
```

```zsh
ucnb --example-config > ~/.config/ucnb/config.toml
```

Edit the file (workspace host, catalogs, region), then sign in and run:

```zsh
databricks auth login --host https://<workspace>.cloud.databricks.com
ucnb
```

Open the link it prints. To try it with no workspace at all:

```zsh
ucnb --local
```

## Config

`~/.config/ucnb/config.toml`, or `--config <file>`, or `UCNB_CONFIG`.

```toml
[server]
port = 8642
notebook_dir = "."
max_rows = 10000
read_only = true

[workspaces.prod]
host = "https://<workspace>.cloud.databricks.com"
catalogs = ["main"]
aws_region = "eu-west-2"
prefix = "prod_"
profile = "PROD"

[workspaces.uat]
host = "https://<other-workspace>.cloud.databricks.com"
catalogs = ["main"]
aws_region = "eu-west-2"
prefix = "uat_"
profile = "UAT"

[ai]
endpoint = "<serving-endpoint-name>"
workspace = "prod"

[genie.sales]
space_id = "<genie-space-id>"
workspace = "prod"
```

A single `[workspace]` block still works and is named `default`.

| Key | Meaning |
|---|---|
| `server.read_only` | `true`: only SELECT (plus DESCRIBE, SHOW, SUMMARIZE) runs. Build, Ask and Genie cells are read-only either way. |
| `server.max_rows` | Rows returned to the browser per query. Job-mode file output is not capped. |
| `workspaces.<name>.catalogs` | Unity Catalog catalogs to attach. |
| `workspaces.<name>.prefix` | Put in front of this workspace's catalog names. **Required for a catalog called `main`, `temp`, `system` or `memory`**: DuckDB reserves those names. Also required when two workspaces share a catalog name. |
| `workspaces.<name>.aws_region` | Region of the storage behind the tables. Set it. |
| `workspaces.<name>.profile` | Profile in `~/.databrickscfg` for this workspace's sign-in. |
| `workspaces.<name>.extensions` | Extra DuckDB extensions, e.g. `["azure"]` on Azure. |
| `workspaces.<name>.reattach_on_refresh` | Default `true`. The extension keeps the token a catalog was attached with, so catalogs are re-attached when the token rotates. |
| `ai.endpoint`, `ai.workspace` | Model serving endpoint (chat) used by Ask, and the workspace that serves it. |
| `ai.provider` | Who runs Ask's model: `databricks` (the default), `openai` or `bedrock`. See "The model behind Ask". |
| `genie.<name>.space_id`, `.workspace` | A Genie space people can ask from a Genie cell. |
| `sources.<name>.kind`, `.scope`, `.secret` | Data outside Unity Catalog: `s3`, `http` or `sftp`; the address prefix its credential is valid for; and where the credential is kept. Also `region`, `endpoint`, `username`, `port`, `key_path`. See "External sources". |
| `network.mode`, `network.allow` | `"enforce"` limits SQL to the configured workspaces and sources plus the hosts, buckets and folders in `allow`. Default `"off"`. See "Limiting what SQL can reach". |
| `python.enabled`, `python.packages` | Switch Python cells on (default off) and list extra packages. See "Python cells". |
| `workspaces.<name>.oauth_client_id` | OAuth client for **Sign in with browser**. Default `databricks-cli`. |

A prefixed name such as `prod_main` exists only inside ucnb, so a cell
that uses it will not run unchanged on Databricks.

### Comparing systems

Every catalog from every workspace is attached to the same DuckDB, each
through its own credentials, so one query can read both:

```sql
SELECT 'prod' AS env, count(*) AS orders FROM prod_main.sales.orders
UNION ALL
SELECT 'uat', count(*) FROM uat_main.sales.orders
```

## Signing in

In order of preference:

1. **Sign in with browser** in the Connection dialog: opens Databricks'
   own sign-in page in a new tab and comes back to ucnb. Nothing to
   install. The session is kept in memory, renewed while ucnb runs, and
   gone when it exits. It uses Databricks' `databricks-cli` OAuth client
   and port 8020 for the redirect; set `oauth_client_id` on the workspace
   to use your own OAuth app (it must allow `http://localhost:8020`).
   **Not yet tried against a real workspace.**
2. `databricks auth login` once; ucnb picks it up and keeps it fresh.
3. Environment: `DATABRICKS_TOKEN`, or `DATABRICKS_CLIENT_ID` and
   `DATABRICKS_CLIENT_SECRET` for a service principal (use this for jobs).
4. The **Connection** button in the UI: paste a token (memory only, not
   refreshed).
5. `--token` on the command line (visible in the process list; avoid on
   shared machines). With several workspaces, add `--workspace <name>`; that run then uses only that workspace.

Databricks side: external data access enabled on the metastore, and
`EXTERNAL USE SCHEMA` plus the usual `USE CATALOG`, `USE SCHEMA` and
`SELECT` for each user. Storage must be reachable from where ucnb runs: a
bucket policy with VPC or IP conditions will refuse a laptop.

## Working in the notebook

- **Autocomplete** in SQL cells: names appear as you type, or on
  Ctrl + Space. After a dot you get what is under it (`catalog.` lists
  schemas, `catalog.schema.` tables, a table or its alias lists columns);
  elsewhere, the columns of the tables the query names, catalogs,
  built-in functions and SQL words. Names are inserted in double quotes,
  which is always safe. Nothing is suggested inside a comment or a text
  value. Python cells have none.
- **Text cells** show Markdown: headings, bold, italic, code, lists,
  quotes and links. Press Edit (or double-click) to change one, Done or
  Ctrl + Enter to show it. Tables, images and nested lists are not
  drawn. Nothing in a text cell is ever treated as HTML.
- **Statistics**: every result has a Statistics tab (values, empties,
  distinct, min, max, mean, worked out from the rows on the page). The Σ
  beside a table in the Data panel gives DuckDB's summary of each column,
  read from the table's first 100,000 rows.
- **Keep results in the file**: off unless you tick it. When on, saving
  writes the first 200 rows of each cell's last result (and what a Python
  cell printed) into the notebook, so they are there when it is opened
  again, without a run. They also go wherever the file goes, including
  "Save to Databricks", so leave it off for data that must not travel.
  Other tools show a kept result as plain tab-separated text. A cell
  edited since it last ran keeps no result. `ucnb run` never writes
  results into a notebook, ticked or not: a job puts data only where
  `--out` or `--out-dir` says, so nothing leaves by accident.

## Built-in functions

Rust functions compiled into the binary and callable from SQL. They are
listed in the Data panel; **+** inserts one into the selected cell.

| Function | Returns |
|---|---|
| `odds_to_decimal(text)` | decimal odds from `5/2`, `+250`, `-200`, `evens` or `3.5`; NULL when it cannot be read |

These exist only in ucnb: a query that uses one will not run on
Databricks. Add one in `src/udf.rs`.
