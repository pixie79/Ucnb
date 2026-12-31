# Job files

A scheduled job is one YAML file, kept in Git beside the notebook or SQL
it runs. `ucnb jobs check` validates the whole set, so it is the check to
run in CI on every pull request.

An example repository is in [examples/jobs-repo](../examples/jobs-repo).

## Layout

```
jobs/
  trading/
    daily-stakes.yaml
  risk/
    exposure.yaml
notebooks/
sql/
infra/platform.yaml
```

The folder is the job's domain and the file its name: the job above is
`trading/daily-stakes`. One folder per domain means one CODEOWNERS line
per domain decides who approves changes to its jobs.
`infra/platform.yaml` says where jobs run and belongs to the platform
team (see [scheduling](scheduling.md)).

## A job

```yaml
description: Stakes by sport for yesterday
run: notebooks/daily_stakes.ipynb
out: /tmp/out
schedule: "15 6 * * *"
timezone: Europe/London
platform: fargate
timeout: 3600
memory_mb: 8192
importance: critical
needs: [trading/positions]
params:
  day: yesterday
```

| Field | Meaning |
|---|---|
| `run` or `sql` | The notebook or the file of SQL to run, as a path from the repository's top folder. One of the two. |
| `out` | Where results go: a folder for a notebook, a file for SQL. Optional. |
| `schedule` | Five cron fields: minute, hour, day of month, month, day of week. Numbers, `*`, ranges, lists and `/step`. |
| `timezone` | The zone the schedule is read in: `UTC`, or a name from the time zone database such as `Europe/London`. Default `UTC`. |
| `platform` | `lambda` (up to 900 seconds and 10,240 MB) or `fargate` (any length). |
| `timeout` | Seconds the job may take. |
| `memory_mb` | Memory for the job's container. Lambda: 128 to 10,240. Fargate: one of its set sizes (512, whole GB up to 30, every 4 GB from 32 to 60, every 8 GB from 64 to 120, or 244 GB). |
| `importance` | `critical`, `high`, `normal` (default) or `low`: decides who is told when it fails (see [alerts](scheduling.md#alerts)). |
| `needs` | Jobs, as `domain/job`, that must have succeeded first. |
| `params` | Read in SQL as `getvariable('name')`. |
| `write`, `python`, `workspace` | As the command-line options of the same names. |

## Checking

```zsh
ucnb jobs check
```

It reports everything wrong, each problem with its file, and exits 1 if
there is any. Otherwise it prints the jobs as a table. Add
`--root <folder>` if the repository is not the current folder.

What it catches:

- a misspelt field, a schedule or time zone that is not valid;
- a notebook or SQL file that is not there, or a notebook that cannot be
  read;
- a limit the platform does not allow;
- a job that needs one that does not exist, or jobs that wait on each
  other in a circle;
- a job that reads a table another job writes without needing that job.

With `infra/platform.yaml` present it also checks each job against the
platform: a Lambda job must fit the function's memory and end at least 10
seconds inside its timeout, and a schedule may limit the day of the month
or the day of the week but not both.

## Jobs that depend on each other

A job that lists others under `needs` keeps its own ordinary schedule.
When it starts it waits, looking every few seconds, until each job it
needs has a run that ended `ok` that day. Only then does it do its work.
There is no orchestrator: the order comes from the
[run records](run-history.md), so the job's config needs `[history]`.

- **The wait counts toward the job's own `timeout`.** If the limit passes
  first, the run ends as a timeout that says what it was still waiting
  for.
- **A needed job that failed is not the end.** Its schedule may run it
  again, and the waiting job goes on once it succeeds.
- **"That day" is the UTC date the waiting job started on.** Schedule a
  chain of jobs so that none of it crosses midnight UTC.

### The check works out what you need

`ucnb jobs check` reads each job's SQL without running it (a SQL file, or
a notebook's SQL cells; not its Python) and fails when a job reads a
table another job writes without needing it, directly or through other
jobs. The message names the fix:

```
jobs/risk/exposure.yaml: reads prod_main.trading.positions, which trading/positions writes: add trading/positions to needs
```

- Table names are compared as written, so use the same full name in both
  jobs.
- A table the job has created or replaced outright earlier in its own
  script (`CREATE TABLE`, `CREATE OR REPLACE TABLE`) is its own work. One
  it reads first, reads in the statement that writes it, or only adds to
  (`INSERT`, `CREATE TABLE IF NOT EXISTS`) is not.
- Temporary tables are never counted.
- If the job that writes the table already waits for the job that reads
  it, the check says the order itself must change.

### Seeing the order

```zsh
ucnb jobs graph
```

prints the jobs and what each waits for as a Mermaid flowchart, which
GitHub shows as a picture in any Markdown file.

### By hand

The same wait is `--needs`:

```zsh
ucnb --job risk/report --needs trading/positions,risk/exposure --timeout 900 sql --file sql/report.sql
```
