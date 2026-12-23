# ucnb

A self-service notebook over Databricks Unity Catalog in one Rust binary.
Queries run in an embedded DuckDB on your machine, so reads cost no DBUs.

- **Four ways to get an answer**, all kept as SQL in the notebook:
  **Build** (drag tables and columns), **Ask** (plain English to SQL),
  **Genie** (ask a Databricks Genie space, then explore the answer locally)
  and **SQL**.
- **Charts** built in (Vega-Lite), no internet needed.
- **Several workspaces at once**, each with its own sign-in, so one query
  can compare systems (prod against UAT, one account against another).
- **Job mode**: `ucnb sql` and `ucnb run notebook.ipynb` from a scheduler,
  with no web server.
- **Works behind a firewall**: the DuckDB extensions can be built into the
  binary, so nothing is downloaded at run time.
- **Stop button** on every running query, and **exact results** (rows reach
  the browser as Arrow).
- **`.ipynb` notebooks**: open, save, import, export, and round-trip with
  Databricks. SQL cells are stored as `%sql`.
- **Auth** through the community Databricks Rust SDK
  (`community-databricks-core`): the same env vars, `~/.databrickscfg`
  profiles and Databricks CLI login as the official SDKs, tokens refreshed
  automatically.

See [PLAN.md](PLAN.md) for the build phases and test plan,
[docs/adr](docs/adr/README.md) for the design decisions, and
[AGENTS.md](AGENTS.md) for how to work on the code.

## Status

v0.3. Automated tests cover everything below. Unity Catalog access has
been exercised through the **real DuckDB `unity_catalog` extension against
stand-in workspaces** (sign-in, attach, browse, credential requests, token
rotation, two workspaces at once), including from a fully static binary
with the extensions built in and no network. It has **not yet read real
tables from real cloud storage**: start with the live checklist in
PLAN.md section 5.2.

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
| `genie.<name>.space_id`, `.workspace` | A Genie space people can ask from a Genie cell. |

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

1. `databricks auth login` once; ucnb picks it up and keeps it fresh.
2. Environment: `DATABRICKS_TOKEN`, or `DATABRICKS_CLIENT_ID` and
   `DATABRICKS_CLIENT_SECRET` for a service principal (use this for jobs).
3. The **Connection** button in the UI: paste a token (memory only, not
   refreshed).
4. `--token` on the command line (visible in the process list; avoid on
   shared machines). With several workspaces, add `--workspace <name>`.

Databricks side: external data access enabled on the metastore, and
`EXTERNAL USE SCHEMA` plus the usual `USE CATALOG`, `USE SCHEMA` and
`SELECT` for each user. Storage must be reachable from where ucnb runs: a
bucket policy with VPC or IP conditions will refuse a laptop.

## Job mode

No server and no browser; a non-zero exit code on any failure. A
workspace that cannot sign in is an error, not a warning.

```zsh
ucnb sql "SELECT count(*) FROM prod_main.sales.orders"
```

```zsh
ucnb sql --file daily.sql --out daily.parquet
```

```zsh
ucnb run report.ipynb --out-dir results --param day=2026-12-23
```

- `--out` takes `.csv`, `.parquet` or `.json` and writes the whole result.
- `run` executes SQL cells in order and stops at the first failure. Text,
  Python and Genie cells are skipped and counted.
- `--param name=value` is read in SQL as `getvariable('name')`.
- `--write` allows statements that change data (Build and Ask cells stay
  read-only).

## Genie cells

Ask a Genie space a question. Genie answers once on Databricks (one
warehouse query); ucnb then copies the result into a local table, so
charting, filtering and re-running cost nothing more.

- The cell keeps Genie's SQL, the question, and an "as of" time.
- **Ask again** continues the same conversation, so follow-ups work.
- **Run this SQL locally** tries Genie's SQL directly in DuckDB: free and
  always current, but only when DuckDB accepts the Databricks SQL and can
  read the tables.
- The local copy lives in memory only and is gone when ucnb exits.

## Security model

ucnb is a local web server that can run SQL with your credentials, so:

- it listens on `127.0.0.1` only and rejects other `Host` headers;
- every API call needs the random session token from the printed link;
- Databricks tokens stay in memory and are scrubbed from errors;
- each workspace has its own DuckDB secret and only ever sees its own
  token;
- notebook content is treated as untrusted (no HTML is ever rendered
  from it, chart and Genie settings are re-validated);
- Ask sends table and column names to the model, never rows;
- Genie result files are fetched from cloud storage without the
  Databricks token.

## Building

Development (links a prebuilt DuckDB that the build downloads; extensions
are downloaded by DuckDB on first use):

```zsh
cargo build
cargo test
node --test ui/lib.test.mjs
```

### Release build for locked-down networks

Fetch the extensions once per platform, then build. The files are
DuckDB's own signed builds; they are embedded in the binary, unpacked to
`~/.cache/ucnb/extensions` on first start (about three seconds) and
verified by DuckDB when loaded. After that ucnb makes no extension
downloads at all.

```zsh
scripts/fetch-extensions.sh v2.0.1 linux_amd64
```

```zsh
cargo build --release --features bundled
```

The version given to the script must be exactly the DuckDB version the
build links; ucnb refuses to start on a mismatch. The three default
extensions add about 52 MB; the whole binary is about 143 MB on Linux. Add `azure` to the script's
arguments for Azure storage.

### Browser and integration tests

Need Playwright and Chrome. Start ucnb, then pass the printed link:

```zsh
ucnb --local --config tests/e2e.toml
```

```zsh
UCNB_URL='<printed link>' node tests/e2e.mjs
```

These two start ucnb themselves:

```zsh
UCNB_BIN=target/debug/ucnb node tests/e2e-genie.mjs
```

```zsh
UCNB_BIN=target/release/ucnb node tests/e2e-uc.mjs
```

`e2e-uc` drives two stand-in workspaces through the real `unity_catalog`
extension and needs a build with embedded extensions.

The UI is plain HTML and JS in `ui/`, compiled into the binary. Vendored
in `ui/vendor/`: Vega, Vega-Lite, Vega-Embed and Apache Arrow JS
(BSD-3-Clause / Apache-2.0) and CodeMirror 5 (MIT).

## Not yet

External sources and secrets, Python cells, SQL autocomplete, rendered
markdown, results saved inside the notebook. See PLAN.md section 4.
