# ucnb

A self-service notebook and job runner over Databricks Unity Catalog, in
one Rust binary. Queries run in an embedded DuckDB on your own machine or
container, so reading your tables uses no Databricks compute.

## Why it exists

Exploring data and running small scheduled jobs on Databricks means paying
for a SQL warehouse or a cluster, even for a query a laptop could answer.
ucnb reads the same Unity Catalog tables, with the same permissions, on
compute you already have:

- **People who know the data but not SQL** get a notebook where they can
  drag tables together, or ask in plain English, and see a chart.
- **Data engineers** get SQL, Python and PySpark-style cells, a command
  line for one-off queries, and scheduled jobs that start in seconds.
- **Platform teams** get one binary with no downloads at run time, a
  network allowlist, and nothing to run but a container.

Unity Catalog still decides who may read what. ucnb signs in as you, and
asks Unity Catalog for short-lived access to each table's files.

## What it does

- **A notebook in the browser.** Four ways to get an answer, all kept as
  SQL: Build (drag and drop), Ask (plain English), Genie (a Databricks
  Genie space) and SQL. Charts, a Stop button, exact results, `.ipynb`
  files that round-trip with Databricks.
- **Several workspaces at once**, each with its own sign-in, so one query
  can compare prod with UAT or one account with another.
- **Python beside SQL.** Python and PySpark-style cells run in their own
  process; ucnb is their only way to the data.
- **Data outside Unity Catalog.** PostgreSQL and Lakebase, AWS Glue,
  Athena, Redshift, Iceberg REST catalogs, Delta Sharing, S3, HTTPS APIs,
  SFTP, and files inside zip and tar archives. Credentials come from AWS
  Secrets Manager or Databricks secrets, never from the config file.
- **Jobs.** `ucnb sql` and `ucnb run notebook.ipynb` with no web server;
  job files in Git, one per job, by domain; schedules set in AWS
  EventBridge Scheduler to match them; Lambda or Fargate; a status line
  that says why a job stopped; a run history in Parquet; lineage; jobs
  that wait for the jobs they depend on.
- **A hub for a team.** One address that gives each signed-in person a
  ucnb of their own, started on demand and stopped when idle.

## Try it

With no workspace at all:

```zsh
ucnb --local
```

With a workspace:

```zsh
ucnb --example-config > ~/.config/ucnb/config.toml
```

Edit the host, catalogs and region in that file, sign in with the
Databricks CLI, and run `ucnb`. [Getting started](docs/getting-started.md)
has the detail.

## Where to read more

| | |
|---|---|
| [Documentation](docs/README.md) | Every feature, a page per area. |
| [Examples](examples/README.md) | Configs, notebooks and a repository of job files to copy from. |
| [Design decisions](docs/adr/README.md) | Why it is built this way. |
| [Build plan](PLAN.md) | What is built, what is next, the test plan. |
| [AGENTS.md](AGENTS.md) | Working on the code, for people and coding agents. |
| [.claude/skills](.claude/skills) | Step-by-step skills for coding agents: using ucnb and working on it. |

## Status

v0.20. Everything is covered by automated tests, run against stand-ins
for Databricks and AWS. **It has not yet been run against a real Unity
Catalog, real cloud storage or real AWS services**: start with the live
checklist in [PLAN.md](PLAN.md) section 5.2. The generated infrastructure
template has been checked with cfn-lint and never deployed. Not built
yet: the hub's part of that template.

## Licence

MIT. See [LICENSE](LICENSE).
