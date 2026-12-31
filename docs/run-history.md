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
risk/report        missed   06:25:00                    no record of the run due: 06:25
```

| Option | Meaning |
|---|---|
| `--date 2026-12-30` | Another day. |
| `--failed` | Only runs that did not end `ok`, and the missed ones. |
| `--root <folder>` | The repository's top folder. If it holds `jobs/`, the job files' schedules are read too. |

With the job files, each job's schedule is worked out for that date, in
the job's time zone, and set against the records:

| Status | Meaning |
|---|---|
| `missed` | The schedule fired, the job's time limit has passed, and there is no record. The platform killed the run, or it never started. |
| `awaited` | The schedule fired but the time limit has not passed, so the run may still be going. A record is only written when a run ends. |
| `scheduled` | Still to come that day. `started` is the next time; the message lists the rest. |
| `not due` | The schedule does not fire on that date, and nothing ran. |

| `unknown` | The job's schedule or time zone cannot be read. `ucnb jobs check` says why. |

A run counts for the latest time the schedule fired before it started,
into the next date if it was due just before midnight. On the night the
clocks go back, a time that comes twice is due once.
Times are UTC. ucnb reads the schedule from the job files, not from
EventBridge, so a job that was never applied shows as `missed`.

## The Jobs page

With `[history]` in its config, the notebook has a **Jobs** button. It
shows the same table for a day you pick, with a filter box and a
*Failures only* switch, and reads the history again every 30 seconds
while it is open.

```toml
[jobs]
root = "/srv/jobs-repo"
refresh = 30
```

| Setting | Meaning |
|---|---|
| `root` | The jobs repository's top folder. With it the page also shows `missed`, `awaited`, `scheduled` and `not due`. Without it, only the runs. |
| `refresh` | Seconds between reads, 5 at the least. `0`: only when you press *Read again*. |

The page only reads. Anyone who can open the notebook can see every
job's name, status and failure reason for the days in the history.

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
