---
name: ucnb-query
description: Answer a data question with ucnb from the command line (SQL, a plain-English question, a Genie space, or a notebook) against Databricks Unity Catalog or local files. Use when asked to query, explore, export or check data with ucnb, or to run a notebook without the web page.
---

# Query data with ucnb

ucnb runs the query in DuckDB on this machine. It is read-only unless
`--write` is given. Full detail: `docs/getting-started.md`, `docs/jobs.md`.

## 1. Pick where the data is

- No workspace needed (local files, made-up data): add `--local`.
- Unity Catalog: needs a config (`~/.config/ucnb/config.toml`, or
  `--config <file>`) and a sign-in (`databricks auth login --host <host>`,
  or `DATABRICKS_TOKEN`). `examples/config/one-workspace.toml` is the
  smallest config.
- A catalog is named `<prefix><catalog>` from the config: with
  `prefix = "prod_"`, `main.sales.orders` is `prod_main.sales.orders`.
- More than one workspace in the config: `--workspace prod` to use one.

## 2. Run it

SQL, printed as a table:

```zsh
ucnb sql "SELECT count(*) FROM prod_main.sales.orders"
```

SQL from a file, with a value, saved whole to a file (`.csv`, `.parquet`
or `.json`; printing stops at `max_rows`, a file does not):

```zsh
ucnb sql --file report.sql --param day=2026-12-01 --out report.parquet
```

In the SQL a parameter is `getvariable('day')`.

A question in plain English (needs `[ai]` in the config; the model sees
table and column names, never rows):

```zsh
ucnb ask --table prod_main.sales.orders "orders per day last week"
```

Add `--sql-only` to see the SQL without running it.

A Genie space (needs `[genie.<name>]` in the config):

```zsh
ucnb genie --space sales "top ten customers this month"
```

A notebook's SQL cells in order (`--python` also runs its Python cells,
if the config has `[python] enabled = true`):

```zsh
ucnb run notebook.ipynb --out-dir results
```

## 3. Read the result

- Exit code 0 is success; 124 is `--timeout` reached; 125 is
  `--memory-limit` reached; anything else is a failure with the reason on
  standard error.
- A result cut at `max_rows` says so. Never compute from a cut result:
  use `--out`, or aggregate in SQL.

## Do not

- Do not pass a token with `--token` if an environment variable or CLI
  sign-in will do: flags are visible to other users of the machine.
- Do not add `--write` unless the task is to change data.
