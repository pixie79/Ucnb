# Hub: ucnb for a team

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

Set it up in this order:

1. [Who is asking](#who-is-asking): a proxy or load balancer signs people in.
2. [Signing in to Databricks](#signing-in-to-databricks): each person, as themselves.
3. [Notebooks that outlive a session](#notebooks-that-outlive-a-session): a bucket.
4. [Where sessions run](#where-sessions-run): processes on one machine, or a container each on ECS.

**Not yet run on AWS**: ECS, the load balancer's token and the bucket are
tested against stand-ins. On AWS, [the template](#on-aws-from-the-template)
makes all of it and sets steps 1, 3 and 4 for you.

| Setting | Meaning |
|---|---|
| `user_header` | The header in which the proxy in front names the signed-in person. Needed unless `[hub.alb]` is set (see below). |
| `idle_seconds` | A session nobody has used for this long is stopped. A running query counts as use. Default 1800. |
| `spare` | Sessions kept started and unclaimed, so the next person does not wait. Default 0. |
| `max_sessions` | The most sessions at once, spares included. One more person is told to try later. Default 20. |
| `wait_seconds` | How long a request waits for a session to start before the person is shown "starting" (the page then opens by itself). Keep it under the proxy's own time limit. Default 20. |

## How sessions behave

| | |
|---|---|
| Same config for everyone | Every session is started with the same config, so sources, limits and the allowlist are the same for everyone. |
| Signed out at the start | A session starts signed out of Databricks. The hub will not start if the config names a `profile`, since that would give everyone one person's access. On ECS, keep Databricks credentials out of the task definition for the same reason. |
| Nothing kept when it stops | A stopped session loses its tables and its files. Notebooks are kept if the hub has a bucket for them; otherwise save them to the Databricks workspace from the notebook. |
| Status | `GET /hub/status` returns how many sessions and spares are running. |

## Who is asking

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

## Signing in to Databricks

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

## Notebooks that outlive a session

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

## Where sessions run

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


## On AWS, from the template

`ucnb jobs infra` (see [the infrastructure template](scheduling.md#the-infrastructure-template))
makes a hub too, from a `hub` section in `infra/platform.yaml` beside
`stack`. The template has been checked with cfn-lint and never deployed.

```yaml
hub:
  name: ucnb-hub
  config: /etc/ucnb/config.toml
  domain: ucnb.example.com
  certificate: arn:aws:acm:eu-west-1:123456789012:certificate/0a1b2c3d-0000-4000-8000-000000000000
  allow: [10.0.0.0/8]
  vpc: vpc-0a1b2c3d
  subnets: [subnet-0a1b2c3d, subnet-1a2b3c4d]
  oidc:
    issuer: https://login.example.com/oauth2/default
    authorization_endpoint: https://login.example.com/oauth2/default/v1/authorize
    token_endpoint: https://login.example.com/oauth2/default/v1/token
    user_info_endpoint: https://login.example.com/oauth2/default/v1/userinfo
    client_id: 0oa1b2c3d4e5f6g7h8i9
    client_secret: arn:aws:secretsmanager:eu-west-1:123456789012:secret:ucnb/hub-oidc-AbCdEf
  notebooks_bucket: ucnb-notebooks
  session: {cpu: 1024, memory_mb: 4096}
  access:
    read: [trading-landing/prices]
```

| Field | Meaning |
|---|---|
| `name` | What its resources are called. `ucnb-hub` if left out. |
| `image` | The image the hub and sessions run. The stack's, if left out. |
| `config` | Where the config file is inside the image. |
| `domain`, `certificate` | The name people open it at, and the ACM certificate for that name. |
| `allow` | The address ranges let in to the load balancer. Nothing is assumed: an empty list is refused. |
| `internet_facing` | `true` for a load balancer the internet can reach. It is internal if left out, and then `0.0.0.0/0` under `allow` is refused. Needs `load_balancer_subnets`. |
| `vpc`, `subnets` | The network and the private subnets the hub and sessions run in, in two zones. Leave both out to use the network `stack` makes. |
| `load_balancer_subnets` | Subnets for the load balancer, in two zones. `subnets`, if left out. They must cover every zone `subnets` is in: the hub's one task may start in any of those. |
| `oidc` | Who signs people in: the provider's `issuer` and three endpoints, the `client_id`, and `client_secret`. `scope` (`openid email` if left out) and `claim` (`email`) can be set too. `claim` names each person's session and notebook folder for good: if your provider can give one person's email to another later, set `claim: sub`. |
| `notebooks_bucket` | A bucket to make for people's notebooks: lower-case letters, digits and `-`, no dots. Leave out for none. |
| `session` | Each person's session as a Fargate size. 1024 cpu and 4096 MB if left out. |
| `access` | What a session may reach, each thing named, as under [`stack`](scheduling.md#what-is-locked-down). |

What it makes: the load balancer with an HTTPS listener that signs
everyone in before anything reaches the hub; the hub as a service of one
task; the task definition a session runs as; a cluster, roles, log groups
and, if named, the notebooks bucket.

- **The client secret is never in the file or the template.**
  `client_secret` is the ARN of a Secrets Manager secret whose value is
  JSON with a `client_secret` key. CloudFormation reads it when the stack
  is made.
- **Three security groups, each let in only from the one before it**:
  people reach the load balancer on 443 from the ranges under `allow`,
  the load balancer reaches the hub, the hub reaches sessions. Nothing
  else gets in, and all three send only HTTPS out.
- **The hub alone reaches the notebooks bucket.** A session's role gets
  what `access` names and nothing else.
- **The hub's role** may start tasks of the session's task definition,
  and find, stop and tag tasks in the sessions' cluster. Its own task
  runs in a second cluster (`<name>-service`), out of its own reach.

### What you still set

The template tells the hub where it runs, through `UCNB_CONFIG_EXTRA`: a
piece of config laid over the file in the image. It sets `listen`,
`public_url`, `[hub.alb]`, `[hub.ecs]` and `[hub.notebooks]`, so leave
those out of the file. The file keeps what is yours: the workspaces,
`idle_seconds`, `spare`, `max_sessions` and the rest.

Then:

1. Register `https://<domain>/oauth2/idpresponse` as the redirect
   address with your sign-in provider.
2. Point the domain at the stack's `HubAddress` output.
3. For "Sign in with browser" to Databricks, register
   `https://<domain>/api/auth/callback` as in
   [Signing in to Databricks](#signing-in-to-databricks).

The load balancer must be able to reach the sign-in provider over HTTPS:
with an internal load balancer that means a route out (a NAT gateway)
from its subnets.
