# ucnb build and test plan

`ucnb` (Unity Catalog notebook) is a single Rust binary that gives a
Jupyter-like notebook over Databricks Unity Catalog, with DuckDB as the
engine, so reads cost no DBUs.

Working name only. Rename freely.

## 1. Who it is for

| Persona | What they need | How v0.1 serves them |
|---|---|---|
| Power data engineer | Free-form SQL, multi-statement cells, keyboard-driven, writes when allowed | **SQL** cell mode with a SQL editor, `Ctrl/Cmd+Enter`, `read_only = false` in config |
| Data-literate end user, no SQL | Pick a table, drag fields, see a chart | **Build** cell mode: drag columns from the catalog tree into Group by / Measures / Filters |
| Data-literate end user, prompt style | Ask a question in English | **Ask** cell mode: prompt to SQL via a model of your choice (Databricks serving, an OpenAI-style server or one on this machine, or Bedrock) |

All three modes produce plain SQL that is shown in the cell, so an end
user's cell can be handed to an engineer and edited as SQL. One notebook
format serves everyone.

## 2. Architecture

```
browser (embedded UI)  <-- HTTP on 127.0.0.1 + session token -->  ucnb
                                                                   |
   +---------------------------------------------------------------+
   |  axum server                                                  |
   |    engine      DuckDB (in-process) + unity_catalog extension  |
   |    auth        community-databricks-core credential chain     |
   |    refresher   re-applies the DuckDB secret when token rotates|
   |    ipynb       nbformat 4 read/write, unknown fields kept     |
   |    workspace   Databricks import/export (format JUPYTER)      |
   |    ask         serving endpoint chat call, schema only        |
   +---------------------------------------------------------------+
```

Decisions:

| Area | Choice | Why |
|---|---|---|
| Engine | `duckdb` crate 1.20001 (DuckDB 2.0.1) | Version with UC create/write and Azure/GCS vending fixes |
| Auth | `community-databricks-core` default chain | Same env vars, `~/.databrickscfg` profiles and Databricks CLI login as the official SDKs; it already caches and refreshes OAuth tokens |
| Token into DuckDB | `CREATE OR REPLACE SECRET` with the bearer token | The only input the `unity_catalog` secret accepts |
| Charts | Vega-Lite, vendored into the binary | Chart is data (JSON), works offline, no CDN |
| Notebook file | `.ipynb`, SQL cells stored as `%sql` | Databricks' default notebook format; cells run in both places |
| UI | Plain HTML/JS embedded with `include_str!` | No Node build step to produce the binary |
| Config | TOML, `~/.config/ucnb/config.toml` or `--config` | Per-user UC endpoint, no secrets in the file |

## 3. Security rules (not optional)

1. Bind `127.0.0.1` only. Reject requests whose `Host` is not loopback
   (DNS rebinding).
2. Random per-run session token; every `/api/*` call needs it as a bearer
   header. Compared in constant time.
3. Databricks tokens live in memory only: never in config, notebooks,
   logs or persistent DuckDB secrets. DuckDB errors are scrubbed of the
   token before they are returned or logged.
4. `read_only = true` by default: every statement must pass DuckDB's own
   parser as a `SELECT`. Build and Ask cells are always read-only, even
   when the config allows writes.
5. Ask sends table and column names and types to the model, never rows.
6. Imported notebooks are untrusted: markdown is shown as text, chart
   settings are re-validated field by field, nothing from a file is
   injected as HTML. A Content-Security-Policy backs this up.
7. Notebook file names are confined to the configured notebook directory.
8. Result sets sent to the browser are capped (`max_rows`, default 10,000).
9. A Genie result is cached in memory only, never written to disk, and is
   gone when ucnb exits. Presigned result links are fetched without the
   Databricks token.
10. Job mode fails closed: a workspace that cannot sign in is an error,
    not a warning.

Planned with phases 13 and 14, because they open new ways for data to leave:

- Outbound HTTP from SQL goes through an allowlist of hosts.
- Secrets are resolved into temporary, host-scoped DuckDB secrets and are
  never shown, logged or saved.
- Python runs with a scrubbed environment (no Databricks or cloud
  credentials) and needs explicit consent for notebooks from elsewhere.
  `uv` isolates packages, not the process: a Python cell
  can read the user's files and reach the network.

## 4. Build phases

| Phase | Scope | Status in this drop |
|---|---|---|
| 0 | Project, config, CLI, logging | Built |
| 1 | Engine: DuckDB, statement splitter, read-only guard, row cap, Arrow to JSON | Built |
| 2 | Auth: SDK chain, UI/CLI token override, refresh loop, secret + attach | Built; run through the real extension against stand-in workspaces, **not against a live one** |
| 3 | Server: session security, query, catalog tree, status | Built |
| 4 | Notebook: `.ipynb` read/write, local open/save, browser import/export | Built |
| 5 | Databricks import/export | Built, tested against a mock |
| 6 | UI: cells, SQL editor, results grid, Vega-Lite chart builder | Built |
| 7 | Build mode (drag and drop to SQL) | Built |
| 8 | Ask mode (prompt to SQL) | Built, tested against a mock |
| 8b | `ucnb ask "<question>" --table <catalog.schema.table>`: Ask from the command line | Built (v0.5), tested through the binary against a stand-in model |
| 8a | A choice of model for Ask: Databricks serving, any OpenAI-style server (a model on this machine included), or Amazon Bedrock | Built (v0.5), tested against stand-in servers; **not run against a real one** |
| 9 | Release: static (`bundled`) builds for Linux (x86-64, arm64), macOS (arm64) and Windows (x86-64), published from a tag; tests on all three systems | Built (v0.5). **Not done**: code signing |
| 10 | Arrow IPC to the browser, query cancel, several workspaces with separate sign-ins | Built (v0.2); multi-workspace attach verified against stand-ins |
| 11 | **Job mode**: `ucnb sql` and `ucnb run notebook.ipynb` with no web server, file output, parameters, exit codes | Built (v0.3) |
| 12 | **Genie cell**: ask a Genie space, keep its SQL in the cell, cache the result in local DuckDB | Built (v0.3) against a mock; **not run against a real space** |
| 12a | **Extensions built in**: DuckDB's unity_catalog, delta and httpfs files embedded at build time and loaded offline, so a firewall cannot block them | Built (v0.3); verified by loading the real extensions with no network |
| 13 | **External sources and secrets**: named sources (HTTPS, S3, SFTP) backed by scoped DuckDB secrets; values from AWS Secrets Manager, Databricks secrets or the environment | Built (v0.4). S3 and HTTPS verified through the real `httpfs` against stand-ins; secret stores against stand-ins. **Not verified**: real AWS or Databricks secrets (including whether `secrets/get` answers off-cluster), SFTP |
| 13a | **Genie re-execute** (refresh data without re-asking), **compiled-in Rust functions** (`odds_to_decimal`) | Built (v0.4); re-execute against a mock only |
| 13d | **`ucnb genie "question"`** on the command line; **`--workspace` / `UCNB_WORKSPACE`** limits any run to named workspaces | Built (v0.4); Genie against a mock only |
| 13e | **Sign in with browser** from the UI (OAuth authorisation code with PKCE, in-memory session, renewed) | Built (v0.4) on the SDK's `BrowserLogin` (community-databricks-core 0.2.2); tested against a stand-in, **not against a real workspace** |
| 13b | **Dependency rules**: 48-hour cool-down, no yanked crates, advisories, licences; MIT licence | Built (v0.4); the CI job itself has not run yet |
| 13c | **Network allowlist** (`[network] mode = "enforce"`): SQL limited to configured hosts, buckets and folders using DuckDB's own switch | Built (v0.4), off by default. Verified with the real `httpfs` against stand-ins. **Not verified**: Delta table reads through Unity Catalog |
| 13f | **Archives**: `zip://` and `tar://` with partial downloads over HTTPS and S3 | Built (v0.4). Verified against stand-ins; **S3 request signing not checked by real AWS** |
| 14 | **Python cells**: run in a `uv` child process whose only data path is a scoped callback to ucnb, Arrow in and out; PySpark-style code translated to SQL (SQLFrame) | Built, in steps 14a and 14b |
| 14a | **Python cells, first step**: Python in a uv environment with state across cells, `ucnb.sql()` as the only data path (with `_sqldf` and `ucnb.table()` so SQL and Python cells mix both ways), consent per notebook, off by default | Built (v0.5). Job mode runs them with `ucnb run --python`. |
| 14b | **PySpark-style code**: with `python.spark = true`, a `spark` object (SQLFrame) turns DataFrame calls and Spark SQL into DuckDB SQL run through `ucnb.sql()`; `display()` | Built (v0.5) |
| 13a | **More sources**, all usable from the UI and the CLI with their extensions built in: PostgreSQL and Lakebase (a catalog, read-only unless write mode is on) | Built (v0.5); tested against a real PostgreSQL in CI; **not run against a real Lakebase** |
| 13b | AWS Glue (Iceberg tables, DuckDB's `iceberg` extension) | Built (v0.5); attach SQL unit-tested and the extensions load in the release smoke test; **not run against a real Glue catalog** |
| 13c | Amazon Athena and Amazon Redshift (AWS's own DuckDB extensions, embedded with AWS's signing keys: Athena is a catalog; Redshift runs `redshift_query`, outside read-only mode, with a warning) | Built (v0.5); attach SQL unit-tested; the release smoke test loads both; **not run against real Athena or Redshift** |
| 13d | Open sharing two ways: any Iceberg REST catalog (a Databricks share read as Iceberg, Polaris, ...) through DuckDB's `iceberg` extension, and Delta Sharing spoken by ucnb itself in Rust | Built (v0.5); Iceberg REST tested in CI against a real catalog and store, Delta Sharing against a stand-in server; **neither run against a Databricks share** |
| 17 | **Jobs that say why they stopped**: `--job` status line, `--timeout` (exit 124), `--memory-limit` (exit 125); an arm64 container image published with each release; `ucnb lambda`, so the one image runs on Fargate and on Lambda; uv and a ready Python environment in the image, `python.requirements` and `ucnb python-env` for a team's own packages from a private index | Built (v0.7); Lambda tested against a stand-in runtime API, **not run on AWS** |
| 18 | **Job files**: one YAML per job under `jobs/<domain>/`, so each domain has its own code owners: what to run, schedule and time zone, platform (Lambda or Fargate), limits, importance, `needs`, params. `ucnb jobs check` reports every problem with its file (unknown fields, missing files, bad schedules, platform limits, unknown or circular needs) and exits 1, for CI | Built (v0.8) |
| 19 | **Run history**: with `[history]`, each named run writes a small record (status, reason, times, peak memory, platform) to a folder or an S3-API bucket, also when its time limit ends it; `ucnb jobs fold`, hourly, gathers them into one Parquet file per date (`days/<date>/`) and removes them, never writing over a file, so overlapping or failed folds cannot lose a run. `fold_history` in the platform file schedules it | Built (v0.14), against a stand-in bucket |
| 19a | **Lineage in the record**: the tables each run read and wrote, taken from the SQL it executed (`reads` and `writes` in the record and in the daily Parquet) | Built (v0.15) |
| 20 | **Dependencies**: `needs` in a job file, checked in CI against what jobs really read and write; a job with `needs` waits at start for the run records of what it needs. No orchestrator. `ucnb jobs graph` | Built (v0.16): "the same run" is the same UTC date |
| 21 | **Status**: `ucnb jobs status` and a Jobs page in the UI, reading the run history with DuckDB and the schedules: scheduled, running, done, failed and why, missed; filterable; refresh every N seconds | Built (v0.19): `ucnb jobs status` prints a day's runs from the history and, from the job files' schedules, what was missed, is awaited or is still to come. The notebook has a Jobs page over the same data: a day, a filter, failures only, read again every N seconds (`[jobs]`). A run in progress cannot be told from a missed one until its time limit passes: records are written at the end |
| 22 | **Schedules**: `ucnb jobs plan` / `apply` set the scheduler to match the job files through its API (EventBridge Scheduler first), with a diff first. One schedule per job in a group of ucnb's own; schedules with no job file are removed. Platform settings in `infra/platform.yaml`. Time zones checked against the real list | Built (v0.9), against a stand-in for the API: not yet run against AWS |
| 23 | **Infrastructure and alerts**: `ucnb jobs infra` writes CloudFormation (cluster, task definition, function, roles, bucket, alert rules and topics for Slack and PagerDuty by importance) from a separate infra YAML owned by the platform team | Built (v0.20), checked with cfn-lint, never deployed: `ucnb jobs infra` from a `stack` section in `infra/platform.yaml`. One alarm per importance on the job's status line (the alert does not name the job); an SNS topic per importance with the listed subscriptions, no Chatbot. Optional and locked down: a network for Fargate jobs (private subnets, one NAT gateway, HTTPS out only), the image repository in a template of its own, and jobs' access to named secrets and buckets |
| 24 | **Hub**: `ucnb hub` gives each signed-in person a ucnb of their own behind one address: started on demand, stopped when idle, optional hot spares, a ceiling on sessions. The proxy in front names the person in a header; API calls caused by another site are refused; sessions start signed out of Databricks. Sessions are processes on the hub's machine | Built (v0.10), tested on Linux |
| 25 | **Hub on ECS**: `[hub.ecs]` runs a container per person (Fargate, or a capacity provider such as an EC2 scaling group), found again by tag after a hub restart so the hub keeps no database; tasks that stop on their own are replaced; a slow start shows "starting". `[hub.alb]` checks the load balancer's signed token instead of trusting a header. Sessions listen for the hub with `--listen` and never print their secret | Built (v0.11), against stand-ins for the ECS API and the load balancer's keys: not yet run on AWS |
| 26 | **Databricks sign-in through the hub**: with `public_url` under `[hub]` and a custom OAuth app, "Sign in with browser" returns to the hub's address and through it to the person's session, which knows its own sign-in by its `state` | Built (v0.12), against a stand-in workspace |
| 27 | **Notebooks in a bucket**: with `[hub.notebooks]` the hub keeps each person's notebooks in a folder of their own in an S3 bucket (or any store that speaks its API) and answers the page's notebook calls itself, so sessions need no way into the bucket | Built (v0.13), against a stand-in bucket |
| 28 | **Hub infrastructure**: load balancer, hub service and session task definition in the generated CloudFormation (with phase 23) | Built (v0.21), checked with cfn-lint, never deployed: a `hub` section in `infra/platform.yaml`. An internal load balancer that signs everyone in with OIDC, three security groups in a chain, the hub told where it runs through `UCNB_CONFIG_EXTRA` |
| 15 | DataFusion spike | Later |
| 29 | **dbt import** (an option, not decided): `ucnb dbt import` turns a compiled dbt project into job files, one per model, with `needs` taken from dbt's manifest, regenerated in CI and never edited by hand. Views and full-refresh tables first; incremental models and snapshots stay on Databricks until writing `MERGE` to Unity Catalog tables from DuckDB has been tried. Embedding dbt's own engine was considered and left: it would run incremental models, snapshots, tests and macros as dbt wrote them, at the cost of a very large dependency and a second thing deciding run order | Option |

Decided against (23 December 2026): an operating-system sandbox for Python cells. Python stays opt-in, consent-gated and never combined with the network allowlist.
| 16 | SQL autocomplete (catalog, schema, table, column, alias), Markdown shown in text cells, results kept in the notebook file when asked | Built (v0.6); tested in a browser against local DuckDB, **autocomplete not tried against a real Unity Catalog** |
| 16a | Ask checks its own SQL: DuckDB plans it without reading rows and the model corrects what it objects to (twice at most). Column statistics for a result and for a table | Built (v0.6), tested against a stand-in model |

## 5. Test plan

### 5.1 Automated (run here, no workspace needed)

| Layer | What is checked |
|---|---|
| Unit: config | Defaults, full file, bad values rejected, host normalised |
| Unit: SQL splitter | Quotes, comments, dollar quoting, trailing semicolons |
| Unit: read-only guard | SELECT, WITH, DESCRIBE, SHOW, SUMMARIZE pass; INSERT, UPDATE, DROP, COPY, ATTACH, SET, CALL, INSTALL, CREATE SECRET, CTE-then-INSERT fail |
| Unit: builder | Identifier quoting, literal escaping, aggregates, filters, injection attempts |
| Unit: secret SQL | Quote escaping, token scrubbed from errors |
| Unit: ipynb | Round trip keeps unknown cells, metadata and outputs; `%sql` handling; chart settings validated |
| Unit: ask | SQL extracted from fenced and plain model replies |
| Unit: file names | Path traversal rejected |
| Unit: engine | Exact Arrow types, IPC round trip, row cap, a running query is cancelled and the engine stays usable |
| Integration: HTTP | No token = 401; wrong Host = 403; Arrow query responses, row cap, read-only, cancel, catalog endpoints; notebook save/open |
| Integration: two workspaces | Each mock workspace only ever sees its own token; a missing workspace choice is refused; Ask goes to the configured one |
| Integration: Databricks mock | Export/import call shape, Ask call shape, bearer token present |
| Unit: refresh | A changed token is applied exactly once; a failed apply is retried |
| Job mode | `ucnb sql` prints a table and writes CSV/Parquet/JSON; `ucnb run` executes cells in order, stops at the first failure with a non-zero exit, honours read-only and parameters |
| Genie (mock) | Ask, poll to completion, follow-up in the same conversation, inline and external-link results, typed local table, failure and timeout surfaced, token never sent to an external link |
| Sources and secrets | Secret references parse strictly; config rejects plain-text secrets, clear-text HTTP and unknown workspaces; each kind becomes a scoped secret; AWS Secrets Manager (signed request) and Databricks secrets against stand-ins; status never returns a credential or its location |
| Real `httpfs`, stand-in API and S3 (`e2e-sources`) | Bearer token and signed S3 requests reach only their own source; nothing is sent outside a source's scope; a missing secret stops a job; no credential in any output |
| Network allowlist (`e2e-sources`) | Allowed sources still read; another host, a URL built from data, another bucket, a local file, a local write, an extension download and switching it off are all refused with no request sent; the `--out` file is still written |
| Archives | Address parsing, globs, zip / tar / tar.gz listing and unpacking, a member that tries to leave its folder, SQL rewriting that ignores comments and names; end to end: one file from a zip over HTTPS and from a tar on S3 downloads a fraction of the archive, with the source's credential |
| Browser sign-in | PKCE request, wrong `state` refused, code exchange, renewal, no token in status |
| Rust functions | Odds parsing; callable from SQL, NULL in and out |
| Dependencies | Cool-down script self-test; lockfile passes cool-down and yanked checks; `cargo deny` |
| Extensions | Embedded files unpack into DuckDB's layout, wrong versions are refused, a damaged file is repaired |
| Real extension, stand-in workspaces (`e2e-uc`) | Offline load; two workspaces attach with their own tokens; browse both; one query spans both; row reads request storage credentials from the right workspace; a rotated token is picked up; no workspace sees another's token |
| UI: logic | Chart-spec generation and Arrow decoding (decimals, dates, 64-bit integers) under `node --test` |
| UI: browser | Headless Chrome: SQL cell from the keyboard, drag a table and column into a Build cell, chart, stop a long query, exact decimal/date/bigint display, save and reopen, hostile notebook renders no markup |

### 5.1a What the stand-in tests already settled

Found by running the real `unity_catalog` extension (DuckDB 2.0.0 build)
against mock workspaces. Each would otherwise have surfaced on your first
live run.

| Finding | Consequence |
|---|---|
| DuckDB refuses to attach a catalog as `main` (also `temp`, `system`, `memory`) | A `prefix` is now required for those names; the config explains this at start-up |
| A catalog keeps the token it was attached with; replacing the secret alone changes nothing | `reattach_on_refresh` now defaults to `true`, otherwise queries would fail about an hour in |
| Reading rows calls `temporary-table-credentials` on the owning workspace with that workspace's token | The credential-vending path is wired correctly up to the storage read |
| Extensions load with no network once embedded, including in a fully static binary (143 MB, DuckDB compiled in) | The firewall requirement is met on Linux x86-64; other platforms are untested |

### 5.2 Live workspace checklist (needs you)

Run in this order; the first two decide a config default.

1. **Attach**: `ucnb` with a real `[workspace]`, catalog tree loads.
2. **Token rotation**: leave it running past one hour, then query. It
   re-attaches on rotation by default; confirm a query that is running
   at that moment survives or fails cleanly.
   Then do the same with two workspaces configured, and run one query
   that reads a table from each.
3. **Auth paths**: Databricks CLI login, `DATABRICKS_TOKEN`, M2M env
   vars, token pasted in the UI.
4. **Grants**: a user without `EXTERNAL USE SCHEMA` gets a clear error.
5. **Governance**: a table with row filters or masks is refused, not
   silently unfiltered.
6. **Round trip**: save to Databricks, open there, run the `%sql` cells,
   edit, re-import. Confirm the `ucnb` cell metadata survives.
7. **Clouds**: Azure (needs the `azure` extension) and GCS if you use
   them.
8. **Size**: a query returning more than `max_rows`; a wide table; a
   multi-GB scan from a laptop on VPN.
9. **Genie**: ask a real space; confirm the answer loads, note which
   result format your workspace returns (inline rows or external links),
   and check a truncated result is flagged.
10. **Job mode**: run a notebook with M2M credentials from a scheduler;
    time start-up with one catalog and with all of them.
11. **Ask**: with your chosen serving endpoint, ten real questions from
   an end user; count how many run unedited.
12. **Network**: behind IP access lists / PrivateLink, and with buckets
    that carry VPC or IP conditions (expect 403 until your egress is allowed).

### 5.3 Exit criteria for v0.1

- All of 5.1 green in CI.
- 5.2 items 1 to 6 pass on one workspace.
- A non-SQL user builds a grouped bar chart from a UC table unaided.

## 6. Known limits in v0.1

- A catalog called `main` always needs a `prefix`, as do same-named
  catalogs in two workspaces; a prefixed name will not run unchanged on
  Databricks.
- Embedded extensions must match the linked DuckDB version exactly, per
  platform. They add about 52 MB.
- Workspaces sign in one after another at start-up, so a workspace that
  is down delays the others by a few seconds.
- Intervals display in Arrow's raw form.
- Markdown cells display as plain text.
- Python/Scala cells from Databricks are shown read-only and preserved.
- Results are not saved into the notebook (so no data leaves UC control
  inside a shared file).
- Results are capped by `max_rows`; the grid draws the first 500 rows.
  Job-mode file output is not capped.
- Job mode runs SQL cells, and Python cells only with `--python`; other
  cells are skipped and counted in the summary. A Python table result is
  saved as Arrow (`cell-NN.arrow`) and is capped by `max_rows`.
- Archive members are fetched again by every query that names them.
- External sources are set up once at start-up; a rotated credential
  needs "Look up its credential again" or a restart. There is no limit
  on which hosts SQL can reach unless `[network] mode = "enforce"` is set.
- A Genie answer is a snapshot with an "as of" time. "Refresh data"
  re-runs the same SQL on Databricks; "Ask again" re-asks
  Genie (one warehouse query each). Running Genie's SQL locally is free but only
  works when DuckDB accepts the Databricks SQL and can read the tables.
- Genie results delivered as CSV links are not supported yet.
