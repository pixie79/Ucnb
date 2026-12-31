# ucnb documentation

Start with [getting started](getting-started.md). Then go to the page for
what you want to do.

## Using the notebook

| Page | What is in it |
|---|---|
| [Getting started](getting-started.md) | Try it, write a config, sign in, first query, a tour of the notebook. |
| [Configuration](configuration.md) | Every setting in the config file. |
| [Ask and Genie](ask-and-genie.md) | Plain-English questions: the model behind Ask, and Databricks Genie spaces. |
| [Python cells](python.md) | Python and PySpark-style code beside SQL. |
| [Data outside Unity Catalog](sources.md) | PostgreSQL and Lakebase, Glue, Athena, Redshift, Iceberg, Delta Sharing, files, APIs, archives. |

## Running jobs

| Page | What is in it |
|---|---|
| [Jobs](jobs.md) | `ucnb sql`, `run`, `ask` and `genie` from the command line; options; exit codes. |
| [Job files](job-files.md) | One YAML file per job in Git, `ucnb jobs check`, jobs that depend on each other. |
| [Scheduling on AWS](scheduling.md) | The job image, Lambda and Fargate, `ucnb jobs plan` and `apply`. |
| [Run history](run-history.md) | A record of every run, lineage, the hourly fold into Parquet. |

## Running it for others

| Page | What is in it |
|---|---|
| [Hub](hub.md) | One address, a ucnb for each signed-in person. |
| [Security](security.md) | What ucnb protects, and how to limit what SQL can reach. |
| [Building and releasing](building.md) | Build from source, offline builds, releases, tests, dependency rules. |

## Background

| Page | What is in it |
|---|---|
| [Examples](../examples/README.md) | Configs, notebooks and a repository of job files to copy from. |
| [Design decisions](adr/README.md) | Why ucnb is built the way it is: one record per decision. |
| [Build plan](../PLAN.md) | Phases, what is built, the test plan and the live checklist. |
