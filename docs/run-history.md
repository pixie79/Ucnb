# Run history

Give ucnb somewhere to keep it, and every run that has a name leaves a
record of how it ended. An hourly fold gathers the records into one
Parquet file per day, which makes the history a table any engine can
read.

Not built yet: a Jobs page in the notebook, missed runs worked out from
the schedules, and alerts (phases 21 and 23 of the
[build plan](../PLAN.md)).

## Switching it on

```toml
[history]
url = "s3://ucnb-history/prod"
region = "eu-west-1"
```

`url` is a bucket and folder, or a plain folder on disk. A run has a name
when it is started with `--job`, which `ucnb jobs apply` sets for every
scheduled job.

## What a record holds

A record is a small JSON file, `runs/<date>/<job>__<time>-<id>.json`,
written when the run ends, including when the time limit ends it.

| Field | Meaning |
|---|---|
| `job`, `run` | The job's name, and an id for this run. |
| `status`, `message` | `ok`, `error`, `timeout` or `out_of_memory`, and the reason. |
| `started`, `ended`, `seconds` | When, in UTC, and how long. |
| `peak_memory_mb` | Peak memory, on Linux. |
| `platform`, `version` | Where it ran (Lambda, ECS or other) and which ucnb. |
| `reads`, `writes` | The tables the run's SQL read and wrote. |

**`reads` and `writes`** are taken from the text of each statement just
before it runs, never from the data, and each name is kept as written.

- A file or a table function (`read_parquet(...)`) is not listed, nor is
  a temporary table.
- SQL from Python is seen when it reaches `ucnb.sql()`.
- A Genie job lists the tables in the SQL Genie ran on Databricks.

**A run the platform kills outright** (Lambda's own timeout, a container
out of memory) writes nothing. Its missing record is the sign: the
schedule says it should have run, and there is no run.

## The hourly fold

```zsh
ucnb jobs fold
```

gathers each day's records into one Parquet file under `days/<date>/` and
removes them. To have it scheduled with the jobs, add
`fold_history: lambda` (or `fargate`) to `infra/platform.yaml`:
`ucnb jobs apply` then keeps an hourly schedule called `fold-history`.

## Seeing a day's runs

```zsh
ucnb jobs status
```

prints every run of the day (UTC), earliest first, with how it ended, how
long it took, its peak memory and the reason if it failed. It reads both
the records still waiting and the day's folded files.

```
job                status   started   seconds  peak MB  message
trading/positions  ok       06:15:02  41.3     812
risk/exposure      error    06:20:01  3.9      214      Catalog Error: Table with name positions does not exist!
risk/exposure      ok       06:31:07  58.0     905
risk/report        no run
```

| Option | Meaning |
|---|---|
| `--date 2026-12-30` | Another day. |
| `--failed` | Only runs that did not end `ok`. |
| `--root <folder>` | The repository's top folder. If it holds `jobs/`, jobs with no run that day are listed as `no run`. |

`no run` only means there is no record for that job on that date. ucnb
does not yet work out from the schedule whether one was due.

## Reading the history

```sql
WITH runs AS (
  SELECT DISTINCT ON (run) *
  FROM read_parquet('s3://ucnb-history/prod/days/*/*.parquet')
)
SELECT job, status, count(*) AS runs, max(seconds) AS slowest
FROM runs
WHERE started >= now() - INTERVAL 7 DAY
GROUP BY ALL ORDER BY job, status;
```

Take one row per `run`, as above: a run can be in two files for a short
while (see below).

## What to know

- **A fold never writes over anything.** It makes a date's new file from
  the waiting records and the files already there, and only then removes
  those. A fold that fails half way, or two at once, can never lose a
  run; they can leave a run in two files until the next fold.
- A record written while a fold is under way is taken by the next one.
- A file under `runs/` that is not one of ucnb's records is left alone
  and counted in a warning.
- A record that cannot be written within 5 seconds is a warning on the
  run, never a failure of it.
- Permissions: a job's role needs `s3:PutObject` under `runs/`. The
  fold's needs `s3:ListBucket`, and `s3:GetObject`, `s3:PutObject` and
  `s3:DeleteObject` under the folder. A job with `needs` also reads:
  `s3:ListBucket` and `s3:GetObject`.
