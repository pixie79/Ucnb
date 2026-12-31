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
| `ai.provider` | Who runs Ask's model: `databricks` (the default), `openai` or `bedrock`. See "The model behind Ask". |
| `genie.<name>.space_id`, `.workspace` | A Genie space people can ask from a Genie cell. |
| `sources.<name>.kind`, `.scope`, `.secret` | Data outside Unity Catalog: `s3`, `http` or `sftp`; the address prefix its credential is valid for; and where the credential is kept. Also `region`, `endpoint`, `username`, `port`, `key_path`. See "External sources". |
| `network.mode`, `network.allow` | `"enforce"` limits SQL to the configured workspaces and sources plus the hosts, buckets and folders in `allow`. Default `"off"`. See "Limiting what SQL can reach". |
| `python.enabled`, `python.packages` | Switch Python cells on (default off) and list extra packages. See "Python cells". |
| `workspaces.<name>.oauth_client_id` | OAuth client for **Sign in with browser**. Default `databricks-cli`. |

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

1. **Sign in with browser** in the Connection dialog: opens Databricks'
   own sign-in page in a new tab and comes back to ucnb. Nothing to
   install. The session is kept in memory, renewed while ucnb runs, and
   gone when it exits. It uses Databricks' `databricks-cli` OAuth client
   and port 8020 for the redirect; set `oauth_client_id` on the workspace
   to use your own OAuth app (it must allow `http://localhost:8020`).
   **Not yet tried against a real workspace.**
2. `databricks auth login` once; ucnb picks it up and keeps it fresh.
3. Environment: `DATABRICKS_TOKEN`, or `DATABRICKS_CLIENT_ID` and
   `DATABRICKS_CLIENT_SECRET` for a service principal (use this for jobs).
4. The **Connection** button in the UI: paste a token (memory only, not
   refreshed).
5. `--token` on the command line (visible in the process list; avoid on
   shared machines). With several workspaces, add `--workspace <name>`; that run then uses only that workspace.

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
- Not in the record yet: the tables a run read and wrote. That, the
  status page and alerts are the next steps (PLAN.md phases 19 to 23).

## Hub: ucnb for a team

`ucnb hub` gives a team one address. Each person who arrives gets a ucnb
of their own (their own engine, memory, Python and Databricks sign-in),
started on their first visit and stopped when they have been idle.

```toml
[hub]
listen = "127.0.0.1:8640"
user_header = "x-forwarded-email"
idle_seconds = 1800
spare = 1
max_sessions = 20
```

```zsh
ucnb hub --config /etc/ucnb/config.toml
```

| Setting | Meaning |
|---|---|
| `user_header` | The header in which the proxy in front names the signed-in person. Needed unless `[hub.alb]` is set (see below). |
| `idle_seconds` | A session nobody has used for this long is stopped. A running query counts as use. Default 1800. |
| `spare` | Sessions kept started and unclaimed, so the next person does not wait. Default 0. |
| `max_sessions` | The most sessions at once, spares included. One more person is told to try later. Default 20. |
| `wait_seconds` | How long a request waits for a session to start before the person is shown "starting" (the page then opens by itself). Keep it under the proxy's own time limit. Default 20. |

### Who is asking

The hub does not sign anyone in; the proxy in front does. There are two
ways for the hub to learn who that was.

**An AWS Application Load Balancer** that signs people in (OIDC or
Cognito) passes a signed token with each request. The hub checks the
signature against the load balancer's public key, that the token is from
*your* load balancer and that it has not expired, so a request that did
not come through it names nobody:

```toml
[hub.alb]
arn = "arn:aws:elasticloadbalancing:eu-west-1:123456789012:loadbalancer/app/ucnb/0123456789abcdef"
region = "eu-west-1"
claim = "email"
```

**Any other sign-in proxy** (oauth2-proxy, say) names the person in a
header, set with `user_header`. The hub believes that header, so it must
be reachable from that proxy only: anyone who can reach the hub directly
can name themselves as anyone.

Give one or the other, not both.

### Signing in to Databricks

Each person signs in to Databricks as themselves, inside their own
session. Pasting a token always works. For "Sign in with browser", the
browser has to come back to the hub, which takes two settings:

```toml
[hub]
public_url = "https://ucnb.example.com"

[workspaces.prod]
host = "https://dbc-1234.cloud.databricks.com"
catalogs = ["sales"]
oauth_client_id = "your-app-client-id"
```

- `public_url` is the address people open the hub at.
- `oauth_client_id` is a custom OAuth app in your Databricks account
  (a public client, with no secret) whose redirect URL is
  `https://ucnb.example.com/api/auth/callback`. Databricks' own
  `databricks-cli` client only allows a redirect to the person's own
  computer, so it cannot be used through a hub.

The tokens stay in the person's session, in memory, and go when the
session stops.

### Notebooks that outlive a session

A stopped session loses its files. Give the hub a bucket and it keeps
each person's notebooks there, in a folder of their own:

```toml
[hub.notebooks]
bucket = "ucnb-notebooks"
region = "eu-west-1"
prefix = "notebooks"
```

- The notebook list, open and save in the page then go to the bucket.
  Nothing changes for the person, except that their notebooks are there
  next time.
- **Only the hub touches the bucket.** Sessions are never given a way in,
  so one person's Python cannot read another's notebooks. Give the
  hub's role `s3:ListBucket` on the bucket and `s3:GetObject` and
  `s3:PutObject` under the prefix, and give the session's role nothing
  there.
- A notebook is stored as an ordinary `.ipynb` file at
  `<prefix>/<person>/<name>`, with characters other than letters,
  digits, `.` and `-` written as `_` and two hex digits
  (`alice_40example.com/Sales_20report.ipynb`).
- Results are not in a saved notebook unless its author ticked "Keep
  results".
- `endpoint` points at another store that speaks the S3 API (MinIO, R2).
  On AWS, use a bucket name without dots.

### Where sessions run

Without more settings, sessions are processes on the hub's machine,
under the hub's own user. That keeps people's work apart but is not a
security boundary: with Python cells on, treat everyone on such a hub as
trusting each other. It suits one team on one machine, and tests.

With `[hub.ecs]` each session is an ECS task: a container of its own.

```toml
[hub.ecs]
region = "eu-west-1"
cluster = "ucnb"
task_definition = "ucnb-session"
container = "ucnb"
subnets = ["subnet-0abc", "subnet-0def"]
security_groups = ["sg-0abc"]
```

| Setting | Meaning |
|---|---|
| `task_definition`, `container` | The session's task definition (the ucnb image, with `UCNB_CONFIG` set to the config inside it) and the container's name in it. Its size is each person's memory and CPU. |
| `subnets`, `security_groups` | Where tasks run. The security group must let the hub in on the session port, and nobody else. `public_ip = true` if the subnets have no NAT. |
| `port` | The port a session listens on. Default 8642. |
| `capacity_provider` | Run on this capacity provider (an EC2 scaling group) instead of Fargate: several idle people share a machine, and a warm machine starts a session in seconds. The task definition must use `awsvpc` networking. |

- The hub keeps no database. Its tasks are marked as started by
  `ucnb-hub` and tagged `ucnb-user` with their person, so a restarted
  hub finds everyone's session again and nobody loses their work. Run
  one hub per cluster.
- A new Fargate task takes a minute or so to start. `spare = 1` hides
  that from the next person; without a spare they see "Your session is
  starting" until it is ready.
- A task that stops on its own (out of memory, its machine reclaimed) is
  noticed within half a minute and replaced on the person's next
  request.
- The hub's role needs `ecs:RunTask`, `DescribeTasks`, `ListTasks`,
  `StopTask` and `TagResource` on the cluster's tasks, and
  `iam:PassRole` for the task's roles.
- The hub talks to a session over plain HTTP inside the network, with a
  secret per session. That secret is also readable by anyone allowed to
  describe tasks in the cluster, so keep that permission, and the
  network path to the tasks, to the hub.
- Stopping the hub leaves its tasks running for the next hub. If you
  remove a hub for good, stop the tasks started by `ucnb-hub` yourself.

What to know, wherever sessions run:

- Every session is started with the same config, so sources, limits and
  the allowlist are the same for everyone.
- A session starts signed out of Databricks. The hub will not start if the config names a
  `profile`, since that would give everyone one person's access. On ECS,
  keep Databricks credentials out of the task definition for the same
  reason.
- A stopped session loses its tables and its files. Notebooks are kept
  if the hub has a bucket for them (above); otherwise save them to the
  Databricks workspace from the notebook.
- `GET /hub/status` returns how many sessions and spares are running.

## Genie cells

Ask a Genie space a question. Genie answers once on Databricks (one
warehouse query); ucnb then copies the result into a local table, so
charting, filtering and re-running cost nothing more.

- The cell keeps Genie's SQL, the question, and an "as of" time.
- **Ask again** continues the same conversation, so follow-ups work.
- **Run this SQL locally** tries Genie's SQL directly in DuckDB: free and
  always current, but only when DuckDB accepts the Databricks SQL and can
  read the tables.
- **Refresh data** re-runs the same SQL on Databricks without asking
  Genie again, so the numbers are current and the query cannot change
  under you. It costs one warehouse query.
- The local copy lives in memory only and is gone when ucnb exits.

## External sources

Reference data outside Unity Catalog: an S3 bucket, an HTTPS API, an SFTP
drop. Name it in the config and say where its credential is kept; ucnb
looks the credential up at start-up and gives it to DuckDB for that
address only. SQL then just reads the address:

```sql
SELECT * FROM 's3://ref-bucket/prices/latest.parquet';
SELECT * FROM read_json('https://api.partner.example/v1/fixtures');
```

| `secret =` | Looked up with |
|---|---|
| `aws-sm:<name or ARN>` or `aws-sm:<name>#<field>` | AWS Secrets Manager, using your normal AWS sign-in (profile, SSO or environment) |
| `databricks:<workspace>/<scope>/<key>` | Databricks secrets, as the user signed in to that workspace |
| `env:NAME` | an environment variable |

- `s3`: the secret is JSON with `access_key_id` and `secret_access_key`
  (and `session_token` if temporary). `endpoint` points at an
  S3-compatible store.
- `http`: the secret is a bearer token. `scope` must be `https://`.
- `sftp`: `username` plus a `key_path`, or a secret holding the password.
  It needs DuckDB's community `sshfs` extension, which is **not built in
  and not tested**. FTP is not supported.
- In job mode a source that cannot be set up stops the run. In the
  notebook it shows as not ready, with **Look up its credential again**
  in the connection dialog (use that after a credential is rotated).

### Databases: PostgreSQL and Lakebase

A database source is attached as a catalog named after the source, so
you read it like any other table, in the notebook UI and in `ucnb sql`
and `ucnb run` alike:

```toml
[sources.orders_db]
kind = "postgres"
scope = "postgres://db.example.com:5432/orders"
username = "reader"
secret = "env:ORDERS_DB_PASSWORD"
```

```sql
SELECT sport, sum(stake) FROM orders_db.public.orders GROUP BY sport
```

- It is read-only by default. In the notebook each database is switched
  separately: it is writable only if the source says `write = true` and
  the config has `read_only = false`. For `ucnb sql` and `ucnb run`,
  `--write` is the one switch and makes every database writable.
- While read-only, the connection tells PostgreSQL to refuse writes.
  Writable, the catalog takes INSERT, UPDATE, DELETE and CREATE TABLE as
  far as the database role allows; a role that can only read keeps it
  read-only regardless.
- In every mode ucnb refuses the SQL that would go round the catalog:
  `postgres_query`, `postgres_execute` and an `ATTACH` of your own to
  PostgreSQL. Read-only requests (Build and Ask cells, `ucnb.sql()`)
  also cannot call `query()` or `query_table()`, which run SQL from text.
- The password comes from the same places as other secrets. It is given
  to DuckDB only for the moment of attaching and is not in the attach
  text or left in a DuckDB secret afterwards.
- Queries with filters are pushed to PostgreSQL where DuckDB can; big
  joins and aggregates run in ucnb on rows it fetches.
- **Lakebase** is the same kind with a different secret. ucnb asks the
  workspace for a database token with your sign-in and renews it while
  it runs:

  ```toml
  [sources.lake]
  kind = "postgres"
  scope = "postgres://ep-example.database.eu-west-1.databricks.com/databricks_postgres"
  username = "you@example.com"
  secret = "lakebase:prod/projects/my-project/branches/production/endpoints/my-compute"
  ```

  The host, database and endpoint name are on the Lakebase **Connect**
  dialog. Not yet tried against a real Lakebase.
- A database source cannot be combined with `network.mode = "enforce"`
  yet.
- Redshift does not work this way (it is not PostgreSQL underneath as
  far as DuckDB is concerned); it has its own kind below.

### AWS Glue (Iceberg tables)

A Glue catalog becomes a catalog named after the source, through
DuckDB's `iceberg` extension (built in, with `avro`). Only Iceberg
tables can be read; Glue tables in other formats are not.

```toml
[sources.lake]
kind = "glue"
scope = "glue://123456789012"
region = "eu-west-1"
secret = "aws-sm:prod/ucnb/glue-reader"
```

```sql
SELECT count(*) FROM lake.sales.orders
```

- `scope` is the AWS account id, optionally with a catalog:
  `glue://123456789012:s3tablescatalog/my-bucket`.
- The secret is the same JSON as for an S3 source (`access_key_id`,
  `secret_access_key`, optionally `session_token`). The same keys sign
  the Glue calls and read the tables' files, so they are not tied to one
  bucket: SQL can read any S3 address those keys can.
- Read-only by default, switched like a database: `write = true` on the
  source for the notebook, `--write` for a job.
- Not yet run against a real Glue catalog: there is none to test with in
  CI. DuckDB itself calls its Glue support experimental. China regions
  are not supported (their address differs).

### Amazon Athena

An Athena workgroup becomes a catalog named after the source, through
AWS's own `athena` extension (built in; see below).

```toml
[sources.ath]
kind = "athena"
scope = "athena://eu-west-1/my-duckdb-workgroup"
secret = "aws-sm:prod/ucnb/athena-reader"
```

```sql
SELECT count(*) FROM ath.sales.orders
```

- The workgroup must be one that runs Athena's DuckDB engine; the
  extension refuses others. Queries are billed by Athena.
- The secret is the same JSON as for an S3 source, and is not tied to
  one bucket.
- Read-only by default, switched like a database (`write = true` on the
  source, or `--write` for a job).
- `athena_query` and `athena_execute`, which send Athena SQL as written,
  are refused in every mode, as the PostgreSQL ones are: read and write
  through the catalog, where ucnb's read-only setting applies. A plain
  query on an attached table already runs in Athena.
- Joining an Athena table with a local one pulls the Athena table's rows
  first; filter or aggregate in Athena where you can.
- Not yet run against a real workgroup.

### Amazon Redshift

Redshift does not list tables. It is sent Redshift SQL through
`redshift_query`, with AWS's own `redshift` extension (built in), for a
provisioned cluster or a serverless workgroup:

```toml
[sources.rs]
kind = "redshift"
scope = "redshift://my-wg.123456789012.eu-west-1.redshift-serverless.amazonaws.com/dev"
secret = "aws-sm:prod/ucnb/redshift-reader"
```

```sql
SELECT * FROM redshift_query('rs', 'SELECT sport, sum(stake) FROM public.orders GROUP BY 1')
```

> **Warning: ucnb's read-only mode does not apply to Redshift.** The SQL
> inside `redshift_query` goes to Redshift as written, from any cell,
> including Build and Ask cells and `ucnb.sql()`. Redshift's extension
> has no read-only option, so the only limit is what the keys in the
> secret may do in Redshift. Give them SELECT only. ucnb says so in the
> log when the source connects and beside the source in the notebook.

- Sign-in is by IAM only (the same JSON keys as an S3 source); there is
  no database user or password.
- `write = true` is refused on a Redshift source, since it would change
  nothing.
- The extension unpacks an ODBC driver to disk the first time it
  attaches.
- Not yet run against a real Redshift.

### Iceberg REST catalogs

Any catalog that speaks the Iceberg REST API becomes a catalog named
after the source: a Databricks share read as Iceberg, Polaris,
Lakekeeper, Cloudflare R2 Data Catalog and others.

```toml
[sources.shared]
kind = "iceberg"
scope = "https://dbc-1234.cloud.databricks.com/api/2.0/delta-sharing/metastores/<id>/iceberg"
warehouse = "my_share"
secret = "env:SHARE_TOKEN"
```

```sql
SELECT count(*) FROM shared.sales.orders
```

- `scope` is the catalog's address and `warehouse` what to attach there:
  a name, or a location such as `s3://bucket/path`. For a Databricks
  share it is the share's name (`share = "..."` is accepted as another
  spelling).
- The secret is a bearer token, or JSON with `client_id` and
  `client_secret` (and optionally `oauth2_server_uri` and `oauth2_scope`)
  for catalogs that hand out tokens themselves.
- The catalog gives DuckDB short-lived access to the tables' files. For a
  catalog that does not, add an S3 source for the store with its keys.
- Read-only by default, switched like a database.
- Tested in CI against a real Iceberg REST catalog and an S3-compatible
  store. Not yet run against a Databricks share.

### Delta Sharing

A share from any Delta Sharing server, Databricks or not. Take the
`endpoint` and `bearerToken` from the provider's `.share` file: the
endpoint is the `scope`, and the token goes in a secret store.

```toml
[sources.partner]
kind = "delta_sharing"
scope = "https://sharing.partner.example/delta-sharing/"
share = "my_share"
secret = "env:PARTNER_SHARE_TOKEN"
```

```sql
SELECT count(*) FROM partner.sales.orders
```

- ucnb itself speaks the protocol (no extension): at connection it asks
  the server for the share's tables and each table's files, and shows
  them as views. The file addresses last about an hour, so ucnb asks
  again every 40 minutes while it runs.
- A share can only be read.
- Every query reads whole files: nothing is filtered on the server yet.
- Left out, with a line in the log saying why: tables that need newer
  Delta features (deletion vectors, column mapping) and tables of more
  than 2,000 files. Read those as Iceberg if the provider offers it. A
  table the provider stops sharing loses its view at the next refresh.
- A sharing server may only name `https` files.
- Tested against a stand-in sharing server. Not yet run against a real
  one.

### AWS's extensions and how they are built in

`athena` and `redshift` are published by AWS in its own repository
(`aws.amazon.com`) and signed with AWS's keys, not DuckDB's. A release
build fetches them and AWS's key file at build time and carries both; at
start-up ucnb sets up a private local repository from them, so DuckDB
still verifies AWS's signature and nothing is downloaded. A build without
them (a plain `cargo build`) registers `aws.amazon.com` and downloads on
first use. Because of how DuckDB trusts that private
repository, a user in write mode can still register an extension
repository of their own; read-only requests cannot.

Both extensions are open source under the Apache License 2.0 (AWS's
`duckdb-athena` and `duckdb-redshift` repositories), which allows them to
be carried inside the ucnb binary.

## The model behind Ask

Ask turns a question into SQL with a model you choose. Whichever it is,
it is sent the question and the names and types of the chosen tables'
columns, never rows, and its reply runs read-only.

Before you see the SQL, ucnb has DuckDB plan it against your tables
without running it. If DuckDB objects (a column that is not there, say),
the objection goes back to the model, which gets up to two tries at a
correction. Only objections that name tables, columns and types go back;
SQL that calls a table function such as `read_csv` is refused before
DuckDB opens the file, and any other kind of error (a file behind a view
that will not open, say) is shown to you and not sent. So still no data
reaches the model. SQL that DuckDB still refuses is shown with the
reason, for you to edit; `ucnb ask` stops with it and runs nothing.
Planning cannot catch an error that depends on values, such as text that
will not turn into a date.

A Databricks model serving endpoint, through a signed-in workspace:

```toml
[ai]
endpoint = "<serving-endpoint-name>"
workspace = "prod"
```

Any server that speaks the OpenAI chat API: OpenAI itself, a gateway, or
a model running on your own machine (Ollama, LM Studio, llama.cpp, vLLM).
No workspace is needed, and a local model usually needs no key:

```toml
[ai]
provider = "openai"
url = "http://localhost:11434/v1"
model = "llama3.1"
# secret = "env:OPENAI_API_KEY"
```

Amazon Bedrock:

```toml
[ai]
provider = "bedrock"
region = "eu-west-1"
model = "eu.anthropic.claude-sonnet-4-5-20250929-v1:0"
secret = "aws-sm:prod/ucnb/bedrock"
```

- The secret is looked up in the same stores as a source's. For Bedrock
  it is the same JSON keys as an S3 source; leave it out and AWS's usual
  places are tried (environment, profile, instance role).
- `url` must be `https://`, or `http://` on this machine only, so a key
  never travels in clear text. For Bedrock `url` is optional and replaces
  AWS's own address (a VPC endpoint, say).
- With a model on this machine nothing leaves it. With any other
  provider, your table and column names go to that provider.
- Tested against stand-in servers for all three. Not yet run against a
  real OpenAI-style server, a local model or Bedrock.

## Files inside archives

Put `zip://` or `tar://` in front of an archive's address and the file
you want after it:

```sql
SELECT * FROM read_csv('zip://s3://inbound/feeds/day.zip/prices/latest.csv');
SELECT * FROM read_json('tar://https://api.partner.example/dump.tar.gz/events/*.json');
SELECT * FROM 'zip:///home/me/downloads/day.zip';
```

- The last form, with no file named, lists what is inside (`name`, `size`).
- `*` and `?` match within a folder; `**` crosses folders.
- **Zip and plain tar are read in parts.** ucnb reads the index and then
  only the files you asked for; the rest of the archive is not
  downloaded. In the tests, one small file out of a 6 MB archive cost
  64 KB (zip) and 128 KB (tar). A `.tar.gz` / `.tgz` has no index, so it
  is read from the start, stopping early when one named file is found.
- Archives come from a local path, `https://` or `s3://`. A remote one is
  fetched with the credential of the `[sources]` entry that covers it;
  S3 needs `region` set on that source. Not yet: archives on SFTP or in
  Unity Catalog volumes, and password-protected zips.
- Files are unpacked into a private temporary folder for that query,
  deleted when the query ends. Nothing is cached between queries.
- An archive address that redirects is refused; use the final address.
  **Stop** takes effect before the next download request or file, and
  each request times out after two minutes.
- Guards: a member cannot be written outside that folder, and one query
  may unpack at most 50 GB and 50,000 files. A `.tar.gz` that expands to
  more than 50 GB while being read is refused, even if the file you want
  is small.
- **S3 partial reads are only tested against a stand-in**, which does not
  check the request signature the way AWS does.

## Limiting what SQL can reach

Off by default. With

```toml
[network]
mode = "enforce"
allow = ["s3://my-uc-table-bucket/", "/home/me/data/"]
```

SQL can read only from the workspaces and sources in the config plus the
`allow` entries, and from then on:

- any other host or bucket is refused before a request is made, including
  an address built from data;
- local files cannot be read or written, except folders in `allow`;
- `COPY ... TO` works only for the file given to `--out` (or the folder
  given to `--out-dir`);
- extensions cannot be installed, and none of this can be switched back
  from SQL.

Things to know:

- Rules are per host or per bucket. DuckDB compares addresses as text, so
  a rule for one folder of a host could be stepped around; ucnb therefore
  only accepts whole hosts and buckets.
- **The storage buckets behind your Unity Catalog tables must be listed in
  `allow`.** Whether Delta table reads obey the list at all is **not yet
  verified**: test on a real workspace before relying on it.
- Ask, Genie, notebook import/export and secret lookups are made by ucnb
  itself, not by SQL, and only ever go to the configured workspaces, AWS
  and, for Ask, the model server named in `[ai]`.
- If the list cannot be switched on, ucnb stops rather than run without it.

## Python cells

Off by default. Switch them on in the config, and install
[uv](https://docs.astral.sh/uv/):

```toml
[python]
enabled = true
packages = ["pandas", "numpy"]
```

A Python cell keeps its variables from cell to cell, like a notebook.
Data is reached through ucnb:

```python
import ucnb
t = ucnb.sql("SELECT sport, stake FROM prod_main.bets.settled WHERE day = '2026-12-23'")
total = 0
for row in t.to_pylist():
    total += row["stake"]
total
```

- `ucnb.sql()` returns a `pyarrow.Table` and is always read-only. A query
  that returns more than `max_rows` rows is an error, not a cut-off
  table, so a sum in Python is never quietly wrong.
- If the last line of a cell is a table (pyarrow, pandas or polars), it
  is shown in the grid and can be charted. Anything else is printed.
- **SQL and Python cells mix, both ways**, as in Databricks:
  - `_sqldf` is the result of the last SQL cell you ran in this
    notebook, as a `pyarrow.Table`. It is the result you saw, not a
    second run of the query. If that result was cut at `max_rows`,
    using `_sqldf` is an error that says so, rather than a short table.
    In a job with `--out-dir` it is read from the SQL cell's Parquet
    file, so it has that file's types (a sum of integers arrives as a
    float, as Parquet has no 128-bit integer).
  - `ucnb.table("name", data)` makes a pyarrow, pandas or polars table
    readable by later SQL cells as `name`, like
    `createOrReplaceTempView`. It is a local table inside ucnb: it
    replaces one of the same name, is gone when ucnb stops, and nothing
    is written to Unity Catalog.

  ```python
  import pyarrow as pa
  top = _sqldf.slice(0, 10)
  ucnb.table("top_ten", top)
  ```

  ```sql
  SELECT * FROM top_ten
  ```
- **Python is not sandboxed.** It runs on your computer as you: it can
  read your files and use the network. So ucnb asks once per notebook
  before running any Python, and only run notebooks you trust.
- What ucnb does do: Python gets none of ucnb's environment (no
  Databricks or cloud credentials) and its own empty home folder, and it
  can only query through a token made for that one process.
- Python cannot be switched on together with `network.mode = "enforce"`,
  because the allowlist does not cover what Python does.
- **Stop** ends the Python process, so its variables are lost. Opening or
  starting another notebook does the same.
- In job mode, `ucnb run notebook.ipynb --python` runs the Python cells
  too, in order with the SQL cells and with the same `ucnb.sql()`. The
  flag is your yes for that notebook: there is no prompt, so only use it
  on notebooks you trust. A failing Python cell fails the job. What a
  cell prints goes to the terminal; a table result is printed, or with
  `--out-dir` saved as `cell-NN.arrow` (capped by `max_rows`; a longer
  table is an error, so write big results to a file from Python).
- `display(x)` shows a table as the cell's result, as in Databricks;
  anything else is printed. There is no plotting from Python: chart the
  table in the grid.
- There is no operating-system sandbox, by decision: the protections are
  the ones listed above.

### PySpark-style code

```toml
[python]
enabled = true
spark = true
```

With `spark = true`, Python cells get a `spark` object, so code written
for Databricks often runs unchanged:

```python
from sqlframe.duckdb import functions as F
df = spark.table("prod_main.bets.settled")
top = df.filter(F.col("stake") > 100).groupBy("sport").agg(F.sum("stake").alias("total"))
display(top.orderBy(F.col("total").desc()))
```

- There is no Spark. [SQLFrame](https://github.com/eakmanrq/sqlframe)
  turns the DataFrame calls, and Spark SQL given to `spark.sql()`, into
  DuckDB SQL, and ucnb runs it. So it is read-only, it is as fast as the
  SQL, and ucnb is still the only route to the data.
- Import functions from `sqlframe.duckdb`, not `pyspark.sql`.
- What works: `spark.table`, `spark.sql`, select/filter/join/groupBy/
  window calls, temp views, `collect`, `count`, `show`, `toArrow`, and
  `toPandas` (add `pandas` to `packages`).
- What does not: anything that is not SQL underneath (RDDs, Python UDFs,
  streaming, MLlib), writing tables, and `dbutils`.
- A DataFrame shown as a cell's result or with `display()` is cut to
  `max_rows`. `collect()`, `toPandas()` and `ucnb.table()` refuse a
  result larger than `max_rows` instead of cutting it.
- Give a temp view a name of its own. One that shares a table's name
  breaks queries that name that table in full (a SQLFrame limit).
- It adds the `sqlframe` package to the Python environment, from your
  package index, the first time it is used.
- The first run builds a Python environment with uv (it needs your
  package index); later starts reuse it.

## Built-in functions

Rust functions compiled into the binary and callable from SQL. They are
listed in the Data panel; **+** inserts one into the selected cell.

| Function | Returns |
|---|---|
| `odds_to_decimal(text)` | decimal odds from `5/2`, `+250`, `-200`, `evens` or `3.5`; NULL when it cannot be read |

These exist only in ucnb: a query that uses one will not run on
Databricks. Add one in `src/udf.rs`.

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
  Databricks token;
- a source's credential is read from its secret store at run time, kept
  in memory, limited to that source's address, and never sent to the
  browser, written to a notebook or shown in an error.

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

### Releases

Pushing a tag `vX.Y.Z` that matches the version in `Cargo.toml` builds
ucnb for four platforms and publishes a GitHub release with one archive
each and a `SHA256SUMS` file:

| Archive | Platform |
|---|---|
| `linux-x86_64`, `linux-arm64` | Linux (built on Ubuntu 22.04) |
| `macos-arm64` | macOS on Apple silicon |
| `windows-x86_64` | Windows (also runs on Windows arm64, under emulation) |

```zsh
git tag v0.5.0
```

```zsh
git push origin v0.5.0
```

- Each binary has DuckDB and its `httpfs`, `delta` and `unity_catalog`
  extensions built in, so nothing is downloaded at run time.
- There is no build for Intel macOS or native Windows arm64: DuckDB does
  not publish its `unity_catalog` extension for them.
- The binaries are **not code-signed**. On macOS clear the quarantine
  flag after downloading; on Windows, SmartScreen asks before the first
  run.
- The same builds run, without publishing, on any pull request that
  changes the release workflow, and from "Run workflow" in the Actions
  tab.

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

```zsh
UCNB_BIN=target/release/ucnb node tests/e2e-sources.mjs
```

`e2e-uc` drives two stand-in workspaces through the real `unity_catalog`
extension, and `e2e-sources` reads a token-protected API and a signed
S3-compatible store through the real `httpfs` extension. Both need a
build with embedded extensions.

The UI is plain HTML and JS in `ui/`, compiled into the binary. Vendored
in `ui/vendor/`: Vega, Vega-Lite, Vega-Embed and Apache Arrow JS
(BSD-3-Clause / Apache-2.0) and CodeMirror 5 with its hint add-on (MIT).

## Dependencies

`Cargo.lock` only names crate versions that have been public for at least
48 hours, and never a yanked one. CI enforces both, plus advisories and
licences. After changing a dependency:

```zsh
python3 scripts/check-cooldown.py
```

```zsh
cargo deny check
```

The rules and the exception process are in `AGENTS.md`.

## Working in the notebook

- **Autocomplete** in SQL cells: names appear as you type, or on
  Ctrl + Space. After a dot you get what is under it (`catalog.` lists
  schemas, `catalog.schema.` tables, a table or its alias lists columns);
  elsewhere, the columns of the tables the query names, catalogs,
  built-in functions and SQL words. Names are inserted in double quotes,
  which is always safe. Nothing is suggested inside a comment or a text
  value. Python cells have none.
- **Text cells** show Markdown: headings, bold, italic, code, lists,
  quotes and links. Press Edit (or double-click) to change one, Done or
  Ctrl + Enter to show it. Tables, images and nested lists are not
  drawn. Nothing in a text cell is ever treated as HTML.
- **Statistics**: every result has a Statistics tab (values, empties,
  distinct, min, max, mean, worked out from the rows on the page). The Σ
  beside a table in the Data panel gives DuckDB's summary of each column,
  read from the table's first 100,000 rows.
- **Keep results in the file**: off unless you tick it. When on, saving
  writes the first 200 rows of each cell's last result (and what a Python
  cell printed) into the notebook, so they are there when it is opened
  again, without a run. They also go wherever the file goes, including
  "Save to Databricks", so leave it off for data that must not travel.
  Other tools show a kept result as plain tab-separated text. A cell
  edited since it last ran keeps no result. `ucnb run` never writes
  results into a notebook, ticked or not: a job puts data only where
  `--out` or `--out-dir` says, so nothing leaves by accident.

## Not yet

Autocomplete in Python cells, Markdown tables and images; for job files,
setting schedules, run history, dependencies at run time, the status page
and alerts (PLAN.md phases 19 to 23). See PLAN.md section 4.

## Licence

MIT. See [LICENSE](LICENSE).
