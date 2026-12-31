# Jobs

Run SQL and notebooks without the web page: by hand, on a schedule, in order, with a history.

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

```zsh
ucnb genie "What was total stake by sport last week?" --workspace prod
```

```zsh
ucnb ask "How many orders per sport last week?" --table main.sales.orders
```

- `ask` puts one question to the `[ai]` model about the tables you name
  with `--table catalog.schema.table` (repeat it for more; put a part in
  double quotes if it has a dot in it). The model's SQL goes to stderr
  and the rows to the terminal or `--out`, so the output can be piped.
  The SQL always runs read-only, even with `--write`. `--sql-only`
  prints the SQL and runs nothing. As in an Ask cell, the model is sent
  the question and column names and types, never rows.
- `genie` asks a configured Genie space one question (one warehouse
  query). The rows go to the terminal or `--out`; Genie's words and the
  SQL it ran go to stderr, so the output can be piped. It only signs in:
  no catalogs are attached, so it starts fast. `--space <name>` picks the
  space when the workspace has more than one.
- `--workspace <name>` (or `UCNB_WORKSPACE`; repeat it or separate names
  with commas) limits the run to those workspaces from the config: only
  they are signed in to and attached. Without it, every configured
  workspace is used. It works for the notebook server too.
- `--out` takes `.csv`, `.parquet` or `.json` and writes the whole result.
- `run` executes SQL cells in order and stops at the first failure. Text
  and Genie cells are skipped and counted, and so are Python cells unless
  you add `--python` (see "Python cells").
- `--param name=value` is read in SQL as `getvariable('name')`.
- `--write` allows statements that change data (Build and Ask cells stay
  read-only).
- `--job <name>` names the run and ends it with one JSON line on stderr:
  `{"ucnb_job":"daily","status":"ok","seconds":4.2,"peak_memory_mb":310}`.
  `status` is `ok`, `error`, `timeout` or `out_of_memory`; a failure adds
  a `message`. Peak memory is reported on Linux.
- `--timeout <seconds>` stops the job when its time is up, with exit
  code 124.
- `--memory-limit <size>` (such as `800MB` or `3GB`) caps DuckDB's
  memory. What can spill to disk does; a query that still does not fit
  fails with DuckDB's own error and exit code 125. It works for the
  notebook server too.

Exit codes: 0 done, 124 out of time, 125 out of memory, 1 anything else.
Each of the three flags can also be set in the environment: `UCNB_JOB`,
`UCNB_TIMEOUT`, `UCNB_MEMORY_LIMIT`.

### Scheduled jobs on AWS

Each release publishes a container image for arm64,
`ghcr.io/pixie79/ucnb:<version>`, holding ucnb, `uv` and a ready Python
environment (pyarrow only). The same image runs as a Fargate task or as a
Lambda function, and as a job on any other container platform. Build
your own on top of it with your config and job files, and push that to
ECR (Lambda only takes images from ECR):

```dockerfile
FROM ghcr.io/pixie79/ucnb:0.7.0
COPY config.toml /etc/ucnb/config.toml
COPY jobs/ /jobs/
ENV UCNB_CONFIG=/etc/ucnb/config.toml
```

Python cells in a job can call APIs and anything else on the network, as
they can on your own machine: what a job can reach is decided by where
you run it (its subnet and security group), not by ucnb or the image.

**Python packages.** A job cannot install anything when it runs (no
writable disk on Lambda, often no route to an index), so packages go in
at build time. Name them in the config, as `packages` or as a pinned
`requirements` file, and add one step that builds the environment:

```toml
[python]
enabled = true
requirements = "/etc/ucnb/requirements.txt"
```

```dockerfile
COPY requirements.txt /etc/ucnb/requirements.txt
RUN --mount=type=secret,id=index,env=UV_DEFAULT_INDEX ["/usr/local/bin/ucnb", "python-env"]
```

```zsh
docker build --platform linux/arm64 --secret id=index,env=UV_DEFAULT_INDEX -t my-jobs .
```

`UV_DEFAULT_INDEX` is your private index (Artifactory, a company PyPI),
with its credentials, for example
`https://<user>:<token>@<company>.jfrog.io/artifactory/api/pypi/<repo>/simple`.
Passed as a build secret it is used for that one step and is not kept in
the image. Leave the mount out to install from PyPI. Any `UV_*` setting
is passed to uv. Only ready-built wheels are installed, never source
packages. The same `python-env` command and `requirements` setting work
outside a container.

**Fargate**, for jobs of any length: the task's command is the job.

```json
["--job", "daily-stakes", "--timeout", "3600", "--memory-limit", "6GB", "run", "/jobs/daily.ipynb", "--out-dir", "/tmp/out"]
```

Fargate has no time limit of its own, so always give `--timeout`. Set
`--memory-limit` to about 70% of the task's memory.

**Lambda**, for short jobs that should start fast: leave the image's
default command (`lambda`) in place and put the job in the event.

```json
{"job": "hourly-check", "args": ["sql", "--file", "/jobs/hourly.sql"]}
```

In Lambda ucnb sets the two limits itself unless you do: the timeout is
the function's own, less ten seconds, and the memory limit is 70% of
the function's memory. Each event runs as a fresh process. A job that
fails makes the invocation fail, with the error type `ucnb.timeout`,
`ucnb.out_of_memory`, `ucnb.error` or `ucnb.bad_event`. An event can
only run a job, never the notebook server.

An EventBridge Scheduler schedule can target either: `ecs:RunTask` with
the command as a container override, or the Lambda function with the
event as its input.

**Knowing why a job failed.** Because ucnb stops inside the platform's
limits, the reason is in the last log line whichever platform ran it. A
CloudWatch Logs metric filter on `{ $.ucnb_job = * }` with `status` as a
dimension gives one success and failure count per job for both. A job
the platform killed anyway (a limit set too close) leaves no line: catch
those with the Lambda `Errors` metric and with an EventBridge rule on
stopped ECS tasks whose container exit code is not 0.

Not yet run on AWS: tested against a stand-in for Lambda's runtime API,
and the image is smoke-tested in the release build, including a Python
cell run with the file system read-only and the network cut off, to
prove that nothing has to be installed when a job starts. The private-index
build step has not been run against a real Artifactory.

## Job files

Scheduled jobs are described in YAML, one file per job, kept in git with
the notebooks and SQL they run:

```
jobs/
  trading/
    daily-stakes.yaml
  risk/
    exposure.yaml
notebooks/
sql/
```

The folder is the job's domain and the file its name, so the job above is
`trading/daily-stakes`. One folder per domain means a CODEOWNERS line per
domain decides who approves changes to its jobs.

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
| `timezone` | The zone the schedule is read in: `UTC`, or an area and place from the time zone database such as `Europe/London`. A name that is not in the database is refused. Default `UTC`. |
| `platform` | `lambda` (up to 900 seconds and 10,240 MB) or `fargate` (any length). |
| `timeout` | Seconds the job may take. |
| `memory_mb` | Memory for the job's container. Lambda: 128 to 10,240. Fargate: one of its set sizes (512, whole GB up to 30, every 4 GB from 32 to 60, every 8 GB from 64 to 120, or 244 GB). |
| `importance` | `critical`, `high`, `normal` (default) or `low`: decides who is told when it fails. |
| `needs` | Jobs, as `domain/job`, that must have succeeded for the same run date first. |
| `params` | Read in SQL as `getvariable('name')`. |
| `write`, `python`, `workspace` | As the command-line flags of the same names. |

```zsh
ucnb jobs check
```

reads every job file under `jobs/` and reports everything wrong, each
problem with its file: a misspelt field, a notebook that is not there, a
schedule that is not valid, a limit the platform does not allow, a job
that needs one that does not exist, jobs that wait on each other in a
circle, a job that reads a table another job writes without needing that
job. It exits 1 if there is any problem and otherwise prints the jobs
as a table, so it is the check to run in CI on every pull request. Add
`--root <folder>` if the repository is not the current folder.

### Jobs that depend on each other

A job that lists others under `needs` keeps its own ordinary schedule.
When it starts it waits, looking every few seconds, until each job it
needs has a run that ended `ok` that day, and only then does its work.
There is no orchestrator: the order comes from the run records, so it
needs `[history]` in the config (see Run history).

- The wait counts toward the job's own `timeout`. If the limit passes
  first, the run ends as a timeout that says what it was still waiting
  for.
- A needed job that failed is not the end: its schedule may run it again,
  and the waiting job goes on once it succeeds.
- "That day" is the UTC date the waiting job started on. Schedule a chain
  of jobs so that none of it crosses midnight UTC.
- `ucnb jobs check` reads each job's SQL (a notebook's SQL cells; not its
  Python) and fails if a job reads a table another job writes without
  needing it, directly or through other jobs. Table names are compared as
  written, so use the same full name in both jobs.

```zsh
ucnb jobs graph
```

prints the jobs and what each waits for as a Mermaid flowchart, which
GitHub shows as a picture in any Markdown file.

By hand, the same wait is `--needs`:

```zsh
ucnb --job risk/report --needs trading/positions,risk/exposure --timeout 900 sql --file sql/report.sql
```

### Schedules

`ucnb` sets the schedules itself, in EventBridge Scheduler, from the job
files. Where jobs run is described once, by whoever runs the platform, in
`infra/platform.yaml` (a different folder so that it can have different
code owners):

```yaml
region: eu-west-1
schedule_group: ucnb-jobs
scheduler_role: arn:aws:iam::123456789012:role/ucnb-scheduler
job_root: /work
lambda:
  function: arn:aws:lambda:eu-west-1:123456789012:function:ucnb-jobs
  memory_mb: 4096
  timeout: 900
fargate:
  cluster: arn:aws:ecs:eu-west-1:123456789012:cluster/ucnb
  task_definition: arn:aws:ecs:eu-west-1:123456789012:task-definition/ucnb
  container: ucnb
  subnets: [subnet-0abc, subnet-0def]
  security_groups: [sg-0abc]
```

| Field | Meaning |
|---|---|
| `schedule_group` | A schedule group for ucnb's jobs and nothing else. It must exist already. `default` is refused. |
| `scheduler_role` | The role EventBridge Scheduler uses to start a job: it must be allowed to invoke the function and to run the task (with `iam:PassRole` for the task's roles). |
| `job_root` | The folder in the image that holds this repository, so `sql/prices.sql` runs as `/work/sql/prices.sql`. Build the job image from the ucnb image plus the repository. |
| `lambda` | The one function that runs every Lambda job, with its memory and timeout: the ceiling for those jobs. Leave out if there is none. |
| `fargate` | Cluster, task definition, the container's name in it, subnets and security groups. `public_ip: true` if the subnets have no NAT. Leave out if there is none. |
| `fold_history` | `lambda` or `fargate`: keep an hourly schedule that runs `ucnb jobs fold` there (see Run history). Leave out for none. |

```zsh
ucnb jobs plan
```

```zsh
ucnb jobs apply
```

`plan` prints what would change and changes nothing; `apply` prints the
same lines and does them:

```
create  trading.daily-stakes  cron(15 6 * * ? *) Europe/London
update  risk.exposure  (ScheduleExpression, Target.Input)
delete  risk.retired
```

Both run every check first, and with `infra/platform.yaml` present so
does `ucnb jobs check`: a Lambda job must fit the function's memory and
end at least 10 seconds inside its timeout, and a schedule may limit the
day of the month or the day of the week but not both (EventBridge cannot
do both). The usual pipeline is `check` and `plan` on a pull request and
`apply` on merge.

What to know:

- **A schedule with no job file is deleted.** That is how a removed job
  stops running, and why the group must be ucnb's alone.
- Each job gets one schedule named `domain.job`. A Lambda job is sent
  `{"job": ..., "args": [...]}`; a Fargate job gets the same arguments as
  the container's command, with CPU and memory for that run from
  `memory_mb` (the smallest CPU size Fargate sells with that memory).
  `--memory-limit` is set to 70% of `memory_mb`.
- If a job cannot be started, EventBridge tries 3 more times within an
  hour and then gives up. A job that starts and fails is not run again by
  the schedule. Lambda has a setting of its own that runs a failed
  function twice more: set the function's retry attempts to 0.
- AWS credentials come from the usual places (environment, profile, the
  CI job's role). They need `scheduler:ListSchedules`, `GetSchedule`,
  `CreateSchedule`, `UpdateSchedule`, `DeleteSchedule` on the group and
  `iam:PassRole` on the scheduler role.
- `apply` stops at the first change AWS refuses; run it again once the
  cause is fixed, and it carries on from what is left.

### Run history

Give ucnb somewhere to keep it, and every run that has a name (`--job`,
which `ucnb jobs apply` sets for each scheduled job) leaves a record of
how it ended:

```toml
[history]
url = "s3://ucnb-history/prod"
region = "eu-west-1"
```

`url` is a bucket and folder, or a plain folder on disk. A record is a
small JSON file, `runs/<date>/<job>__<time>-<id>.json`, with the job,
when it started and ended, its status (`ok`, `error`, `timeout`,
`out_of_memory`), the reason, its peak memory and where it ran. It is
written when the run ends, including when the time limit ends it.

The record also lists the tables the run's SQL read (`reads`) and wrote
(`writes`), each name as it was written. They are taken from the text of
the statements, never from the data: a file or a table function
(`read_parquet(...)`) is not listed, nor is a temporary table, and a
table built up by name inside Python is only seen once it reaches
`ucnb.sql()`.

A run the platform kills outright (Lambda's own timeout, a container
out of memory) writes nothing. Its missing record is the sign: the
schedule says it should have run, and there is no run.

Every hour, `ucnb jobs fold` gathers the day's records into one Parquet
file under `days/<date>/` and removes them:

```zsh
ucnb jobs fold
```

That makes the history a table any engine can read, however many runs
there have been:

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

- To have the fold scheduled with the jobs, add `fold_history: lambda`
  (or `fargate`) to `infra/platform.yaml`: `ucnb jobs apply` then keeps
  an hourly schedule called `fold-history`.
- A fold never writes over anything: it makes a date's new file from
  the waiting records and the file already there, and only then removes
  those. So a fold that fails half way, or two at once, can never lose
  a run. They can leave a run in two files until the next fold, which is
  why the query above takes one row per `run`.
- A record written while a fold is under way is taken by the next one.
- A job's role needs `s3:PutObject` under `runs/`. The fold's needs
  `s3:ListBucket`, and `s3:GetObject`, `s3:PutObject` and
  `s3:DeleteObject` under the folder.
- A record that cannot be written within 5 seconds is a warning on the
  run, never a failure of it.
- Not built yet: the status page and alerts (phases 21 and 23 of the
  [build plan](../PLAN.md)).
