---
name: ucnb-jobs
description: Add, change, check, order or schedule a ucnb job (a job file under jobs/<domain>/, its SQL or notebook, needs between jobs, the platform file, run history). Use when asked to create or edit a scheduled ucnb job, fix a failing `ucnb jobs check`, or explain why a job waited, timed out or failed.
---

# Scheduled jobs with ucnb

A jobs repository looks like `examples/jobs-repo`. Full detail:
`docs/job-files.md`, `docs/scheduling.md` and `docs/run-history.md`.

```
jobs/<domain>/<job>.yaml   one file per job; the job's name is domain/job
sql/  notebooks/           what the jobs run
infra/platform.yaml        where jobs run (platform team's file: do not edit unasked)
```

## Add or change a job

1. Write the SQL (`sql/<name>.sql`) or notebook. Use full table names
   (`catalog.schema.table`) and the same spelling in every job: the
   dependency check compares names as written.
2. Write `jobs/<domain>/<job>.yaml`. Copy the nearest job in
   `examples/jobs-repo/jobs`. Fields:
   - `sql:` or `run:` (a notebook), relative to the repository's top.
   - `schedule:` five-field cron, `timezone:` an IANA name (default UTC).
   - `platform:` `lambda` (up to 900 seconds; the job's `timeout` must be
     at least 10 seconds under the function's) or `fargate`.
   - `timeout:` seconds, `memory_mb:`.
   - `importance:` `critical`, `high`, `normal` or `low`.
   - `write: true` if the SQL changes data. `python: true` to run a
     notebook's Python cells.
   - `params:` read in SQL as `getvariable('name')`.
   - `needs:` jobs that must have succeeded first, as `domain/job`.
3. Check, and fix everything it reports (each line names the file):

```zsh
ucnb jobs check
```

4. See the order:

```zsh
ucnb jobs graph
```

## When the check says "reads X, which a/b writes: add a/b to needs"

Add `a/b` to this job's `needs`. Do not rename the table to dodge the
check. A job that needs another through a third job is already covered.

## How needs behave at run time

- The job keeps its own schedule. At start it waits for an `ok` run of
  each needed job on the same UTC date, then runs. Needs `[history]` in
  the job container's config.
- The wait counts toward `timeout`; a timeout says what it was still
  waiting for. Schedule a chain so that none of it crosses midnight UTC.

## Deploying (only when asked)

`ucnb jobs plan` shows what would change in the scheduler and changes
nothing. `ucnb jobs apply` changes it, and removes schedules that have no
job file. Both need AWS credentials. Run `plan` first and show it.

## Why did a run stop

`ucnb jobs infra` prints a CloudFormation template for what the jobs run
on and for alerts by importance, from `stack:` in `infra/platform.yaml`.
An alert says a job of that importance failed, not which one.

`ucnb jobs status` lists the day's runs and how each ended (`--failed`
for the failures only, `--date YYYY-MM-DD` for another day). Run from the
jobs repository (or with `--root`) it also reads the schedules: `missed`
(due, time limit passed, no record), `awaited`, `scheduled`, `not due`.

Every named run ends with one JSON line on standard error and, with
`[history]`, a record: `status` is `ok`, `error`, `timeout` (exit 124) or
`out_of_memory` (exit 125), with `message`, `seconds`, `peak_memory_mb`,
`reads` and `writes`.
