# Scheduling jobs on AWS

ucnb sets the schedules itself, in EventBridge Scheduler, to match the
[job files](job-files.md). Jobs run from one container image, as a Lambda
function for short jobs or a Fargate task for long ones.

**Not yet run on AWS.** Schedules are tested against a stand-in for the
Scheduler API and Lambda against a stand-in for its runtime API. The
image is smoke-tested in the release build, including a Python cell run
with the file system read-only and the network cut off. The private-index
build step has not been run against a real Artifactory.

## 1. Build the job image

Each release publishes an arm64 image, `ghcr.io/pixie79/ucnb:<version>`,
holding ucnb, `uv` and a ready Python environment (pyarrow only). Build
your own on top of it with your config and repository, and push it to ECR
(Lambda only takes images from ECR):

```dockerfile
FROM ghcr.io/pixie79/ucnb:<version>
COPY config.toml /etc/ucnb/config.toml
COPY . /work
ENV UCNB_CONFIG=/etc/ucnb/config.toml
```

The same image runs on Fargate, on Lambda, and on any other container
platform.

### Python packages

A job cannot install anything when it runs (no writable disk on Lambda,
often no route to an index), so packages go in at build time. Name them
in the config, as `packages` or as a pinned `requirements` file, and add
one step that builds the environment:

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

- `UV_DEFAULT_INDEX` is your private index (Artifactory, a company PyPI)
  with its credentials, for example
  `https://<user>:<token>@<company>.jfrog.io/artifactory/api/pypi/<repo>/simple`.
  As a build secret it is used for that one step and is not kept in the
  image. Leave the mount out to install from PyPI.
- Any `UV_*` setting is passed to uv. Only ready-built wheels are
  installed, never source packages.
- The same `python-env` command and `requirements` setting work outside a
  container.

Python cells in a job can call APIs and anything else on the network.
What a job can reach is decided by where you run it (its subnet and
security group), not by ucnb or the image.

## 2. Describe the platform

Where jobs run is written once, by whoever runs the platform, in
`infra/platform.yaml`. It is a different folder from `jobs/` so that it
can have different code owners.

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
fold_history: lambda
```

| Field | Meaning |
|---|---|
| `schedule_group` | A schedule group for ucnb's jobs and nothing else. It must exist already. `default` is refused. |
| `scheduler_role` | The role EventBridge Scheduler uses to start a job. It must be allowed to invoke the function and to run the task, with `iam:PassRole` for the task's roles. |
| `job_root` | The folder in the image that holds the repository, so `sql/prices.sql` runs as `/work/sql/prices.sql`. |
| `lambda` | The one function that runs every Lambda job, with its memory and timeout: the ceiling for those jobs. Leave out if there is none. |
| `fargate` | Cluster, task definition, the container's name in it, subnets and security groups. `public_ip: true` if the subnets have no NAT. Leave out if there is none. |
| `fold_history` | `lambda` or `fargate`: keep an hourly schedule that runs `ucnb jobs fold` there (see [run history](run-history.md)). Leave out for none. |
| `stack` | What `ucnb jobs infra` makes (see [the infrastructure template](#the-infrastructure-template)). Leave out if all of the above is made some other way. |
| `hub` | A [hub](hub.md#on-aws-from-the-template) for the team, made by the same template. Needs `stack`. Leave out for none. |

## 3. Plan and apply

```zsh
ucnb jobs plan
```

```zsh
ucnb jobs apply
```

`plan` prints what would change and changes nothing. `apply` prints the
same lines and does them:

```
create  trading.daily-stakes  cron(15 6 * * ? *) Europe/London
update  risk.exposure  (ScheduleExpression, Target.Input)
delete  risk.retired
```

Both run every check first. The usual pipeline is `check` and `plan` on a
pull request and `apply` on merge.

- **A schedule with no job file is deleted.** That is how a removed job
  stops running, and why the group must be ucnb's alone.
- Each job gets one schedule named `domain.job`.
- `apply` stops at the first change AWS refuses. Run it again once the
  cause is fixed, and it carries on from what is left.
- AWS credentials come from the usual places (environment, profile, the
  CI job's role). They need `scheduler:ListSchedules`, `GetSchedule`,
  `CreateSchedule`, `UpdateSchedule` and `DeleteSchedule` on the group,
  and `iam:PassRole` on the scheduler role.

## How a job is started

| | Lambda | Fargate |
|---|---|---|
| For | Short jobs that should start fast. | Jobs of any length. |
| What ucnb sends | The event `{"job": ..., "args": [...]}`. Leave the image's default command (`lambda`) in place. | The same arguments as the container's command. |
| Time limit | The job's `timeout`. Without one, the function's own less ten seconds. | The job's `timeout`. Fargate has no limit of its own, so one is always set. |
| Memory | `--memory-limit` is 70% of the job's `memory_mb`. Without one, 70% of the function's memory. | CPU and memory for that run come from `memory_mb` (the smallest CPU size Fargate sells with that memory); `--memory-limit` is 70% of it. |

On Lambda each event runs as a fresh process, and an event can only run a
job, never the notebook server. A job that fails makes the invocation
fail, with the error type `ucnb.timeout`, `ucnb.out_of_memory`,
`ucnb.error` or `ucnb.bad_event`.

By hand, the same things look like this. A Fargate task's command:

```json
["--job", "daily-stakes", "--timeout", "3600", "--memory-limit", "6GB", "run", "/work/notebooks/daily.ipynb", "--out-dir", "/tmp/out"]
```

A Lambda event:

```json
{"job": "hourly-check", "args": ["sql", "--file", "/work/sql/hourly.sql"]}
```

## Retries

- If a job cannot be started, EventBridge tries 3 more times within an
  hour and then gives up.
- A job that starts and fails is not run again by the schedule.
- Lambda has a setting of its own that runs a failed function twice more:
  set the function's retry attempts to 0.

## The infrastructure template

```zsh
ucnb jobs infra > ucnb-jobs.template.json
```

prints a CloudFormation template (JSON) for everything the jobs run on,
from a `stack` section in `infra/platform.yaml`. ucnb only writes the
template: deploying it is your own pipeline's work.

```yaml
stack:
  image: 123456789012.dkr.ecr.eu-west-1.amazonaws.com/ucnb:0.21.0
  history_bucket: ucnb-history
  repository: ucnb
  access:
    secrets: ["arn:aws:secretsmanager:eu-west-1:123456789012:secret:ucnb/databricks-??????"]
    read: [trading-landing/prices]
    write: [risk-results]
  network:
    cidr: 10.40.0.0/16
    zones: 2
  log_retention_days: 30
  alerts:
    critical:
      - {protocol: https, endpoint: "https://events.pagerduty.com/integration/0123456789abcdef/enqueue"}
    high:
      - {protocol: email, endpoint: data-alerts@example.com}
```

| Field | Meaning |
|---|---|
| `image` | The job image in ECR, with its tag. |
| `repository` | Optional. An ECR repository to make, in a template of its own (below). |
| `access` | Optional. What jobs may reach, each thing named: `secrets` (Secrets Manager ARNs), `read` and `write` (a bucket, or `bucket/prefix`). |
| `network` | Optional. A network to make for Fargate jobs: `cidr` (a /16 to /22) and `zones` (1 to 3, 2 if left out). |
| `history_bucket` | A bucket to make for the [run history](run-history.md). Private, encrypted, and kept if the stack is deleted. Leave out to use one of your own. |
| `job_policies` | Optional. Managed policies of your own, added to the roles jobs run as, for anything `access` cannot say. |
| `log_retention_days` | How long job logs are kept. 30 if left out. |
| `alerts` | Who is told when a job fails, by the job's `importance`. A level left out tells nobody. |

What it makes, named from the ARNs in the rest of the file so that the
schedules `ucnb jobs apply` sets point at them:

- the schedule group and the scheduler's role, allowed to start these
  jobs and nothing else
- for `lambda`: the function (arm64, from the image, retries off), its
  role and log group
- for `fargate`: the cluster, the task definition (arm64), its two roles
  and log group
- the history bucket, if named
- for each importance under `alerts`: an SNS topic with the
  subscriptions listed, and an alarm that tells it

### What is locked down

- **Jobs' roles** get their logs, the history bucket and what `access`
  names. `ucnb jobs check` refuses a bare wildcard: a secret is one ARN
  (its end may be `-??????`, the six characters AWS adds), a bucket is
  a name with an optional prefix.
- **The history bucket** is private, encrypted, refuses anything but
  TLS, and is kept if the stack is deleted.
- **The network**, if made: jobs run in private subnets with no public
  address. The security group lets nothing in and only HTTPS out. They
  reach out through one NAT gateway; S3 goes through a gateway endpoint
  and not through the NAT.
- **The repository**, if made: tags cannot be overwritten, images are
  scanned when pushed, the last 30 are kept, and only this Lambda
  function may pull as Lambda.

Not made: VPC flow logs, a second NAT gateway (one zone's failure stops
Fargate jobs reaching out), customer-managed keys.

### The order to deploy in

1. `ucnb jobs infra --repository` prints the repository's template.
   Deploy it and push the image: the function and task definition
   cannot be made without one.
2. `ucnb jobs infra` prints the rest. Deploy it.
3. If it made the network, copy its two outputs into the platform file:
   `Subnets` to `fargate.subnets` and `SecurityGroup` to
   `fargate.security_groups`. Until then `ucnb jobs plan` stops and
   says so.
4. `ucnb jobs apply`.

Without `repository` or `network`, steps 1 and 3 are yours.

### Alerts

Every scheduled job ends with a status line that carries its importance:

```json
{"importance":"critical","peak_memory_mb":310,"seconds":4.2,"status":"error","ucnb_job":"risk/exposure"}
```

For each importance under `alerts`, the template counts those lines
where `status` is not `ok` and raises an alarm to that level's topic.

- **The alert does not name the job.** It says a job of that importance
  failed; `ucnb jobs status --failed` says which and why.
- Several failures within a minute or two are one alert.
- A run the platform ended itself (Lambda's own timeout or memory limit,
  a Fargate task killed or never started) leaves no status line. Those
  go to the loudest topic there is, since the job is not known.
- The hourly fold of the run history counts as `high`.
- A run that never started at all raises nothing: `ucnb jobs status`
  shows it as `missed`.

`protocol` is one of `email`, `email-json`, `https`, `sms` or `sqs`, as
SNS takes them. PagerDuty: `https` with the integration's address. Slack:
`email` with the channel's email address, or through PagerDuty.

Schedules made before v0.20 do not pass the importance, so the next
`ucnb jobs plan` shows every schedule as changed. Apply it.

## Knowing why a job failed

ucnb stops inside the platform's limits, so the reason is in the last log
line whichever platform ran it (see
[how a job ends](jobs.md#how-a-job-ends)).

- A CloudWatch Logs metric filter on `{ $.ucnb_job = * }` with `status`
  as a dimension gives one success and failure count per job, for both
  platforms.
- A job the platform killed anyway (a limit set too close) leaves no
  line. Catch those with the Lambda `Errors` metric, and with an
  EventBridge rule on stopped ECS tasks whose container exit code is
  not 0.
- With `[history]` configured, every run also leaves a
  [record](run-history.md).
