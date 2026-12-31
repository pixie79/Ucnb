# Getting started

From nothing to a query in four steps. Every setting is in
[configuration](configuration.md); ready-made configs are in
[examples/config](../examples/config).

## 1. Try it with no workspace

```zsh
ucnb --local
```

Open the link it prints. This runs on local DuckDB only, which is enough
to open [examples/notebooks/first-look.ipynb](../examples/notebooks/first-look.ipynb).

## 2. Write a config

```zsh
mkdir -p ~/.config/ucnb
```

```zsh
ucnb --example-config > ~/.config/ucnb/config.toml
```

Edit the workspace host, catalogs and region. The smallest config is:

```toml
[workspaces.prod]
host = "https://<workspace>.cloud.databricks.com"
catalogs = ["main"]
aws_region = "eu-west-2"
prefix = "prod_"
```

`prefix` goes in front of this workspace's catalog names, so `main` is
queried as `prod_main`. It is required for a catalog called `main`,
`temp`, `system` or `memory`, because DuckDB keeps those names for
itself.

## 3. Sign in

```zsh
databricks auth login --host https://<workspace>.cloud.databricks.com
```

```zsh
ucnb
```

Ways to sign in, in order of preference:

| Way | Notes |
|---|---|
| **Sign in with browser**, in the Connection dialog | Opens Databricks' own sign-in page and comes back to ucnb. Nothing to install. Kept in memory, renewed while ucnb runs, gone when it exits. Uses Databricks' `databricks-cli` OAuth client and port 8020; set `oauth_client_id` on the workspace to use your own OAuth app (it must allow `http://localhost:8020`). **Not yet tried against a real workspace.** |
| `databricks auth login`, once | ucnb picks it up and keeps it fresh. |
| Environment | `DATABRICKS_TOKEN`, or `DATABRICKS_CLIENT_ID` and `DATABRICKS_CLIENT_SECRET` for a service principal. Use this for jobs. |
| Paste a token, in the Connection dialog | Memory only, not refreshed. |
| `--token` on the command line | Visible in the process list; avoid on shared machines. With several workspaces add `--workspace <name>`; that run then uses only that workspace. |

**What Databricks must allow.** External data access enabled on the
metastore, and for each user `EXTERNAL USE SCHEMA` plus the usual
`USE CATALOG`, `USE SCHEMA` and `SELECT`. Storage must be reachable from
where ucnb runs: a bucket policy with VPC or IP conditions will refuse a
laptop.

## 4. Query

```sql
SELECT count(*) FROM prod_main.sales.orders
```

With two workspaces in the config, every catalog from both is attached to
the same DuckDB, each through its own sign-in, so one query can compare
them:

```sql
SELECT 'prod' AS env, count(*) AS orders FROM prod_main.sales.orders
UNION ALL
SELECT 'uat', count(*) FROM uat_main.sales.orders
```

A prefixed name such as `prod_main` exists only inside ucnb, so a cell
that uses it will not run unchanged on Databricks.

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
