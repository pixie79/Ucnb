# Security

ucnb is a web server that can run SQL with your credentials. This page
says what it protects, what it does not, and how to limit what SQL can
reach. The rules behind it, with the tests that hold them, are in
[AGENTS.md](../AGENTS.md).

## What ucnb protects

| Area | What it does |
|---|---|
| Who can reach it | Listens on `127.0.0.1` only and rejects other `Host` headers. Every API call needs the random session token from the printed link. |
| Databricks tokens | Stay in memory and are scrubbed from errors. Each workspace has its own DuckDB secret and only ever sees its own token. |
| Notebook files | Treated as untrusted: no HTML is ever rendered from one, and chart and Genie settings are re-validated. |
| Ask | Sends table and column names to the model, never rows. |
| Genie | Result files are fetched from cloud storage without the Databricks token. |
| Source credentials | Read from the secret store at run time, kept in memory, limited to that source's address, and never sent to the browser, written to a notebook or shown in an error. |
| Changing data | Read-only unless you say otherwise: see below. |

## What it does not

- **Python cells are not sandboxed.** See [Python cells](python.md).
- **A hub that runs sessions as processes** on one machine keeps people's
  work apart but is not a security boundary. See [hub](hub.md).
- **Redshift** is sent its own SQL, which ucnb cannot make read-only. See
  [sources](sources.md).

## Read-only by default

| Where | How writing is allowed |
|---|---|
| The notebook | `read_only = false` under `[server]`. A database source also needs `write = true` of its own. |
| A job | `--write`, which makes every database source writable too. |
| Build, Ask and Genie cells, and `ucnb.sql()` from Python | Never: always read-only. |

A notebook's results are written into its file only when "Keep results"
is ticked, and `ucnb run` never writes results into a notebook.

## Limiting what SQL can reach

Off by default. With

```toml
[network]
mode = "enforce"
allow = ["s3://my-uc-table-bucket/", "/home/me/data/"]
```

SQL can read only from the workspaces and sources in the config plus the
`allow` entries. From then on:

- any other host or bucket is refused before a request is made, including
  an address built from data;
- local files cannot be read or written, except folders in `allow`;
- `COPY ... TO` works only for the file given to `--out` or the folder
  given to `--out-dir`;
- extensions cannot be installed, and none of this can be switched back
  from SQL.

Things to know:

- **The storage buckets behind your Unity Catalog tables must be listed
  in `allow`.** Whether Delta table reads obey the list at all is **not
  yet verified**: test on a real workspace before relying on it.
- Rules are per host or per bucket. DuckDB compares addresses as text, so
  a rule for one folder of a host could be stepped around; ucnb therefore
  only accepts whole hosts and buckets.
- Ask, Genie, notebook import and export, and secret lookups are made by
  ucnb itself, not by SQL. They only ever go to the configured
  workspaces, AWS and, for Ask, the model server named in `[ai]`.
- If the list cannot be switched on, ucnb stops; it never runs without
  it.
- It cannot be combined with Python cells, or yet with a database
  source.
