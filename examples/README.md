# Examples

Things to copy from. A test (`tests/examples.rs`) loads every config here,
runs the notebooks and checks the job files, so they stay correct.

| Folder | What is in it |
|---|---|
| [config/](config) | Config files, smallest first. Copy one to `~/.config/ucnb/config.toml` or pass it with `--config`. |
| [notebooks/](notebooks) | Notebooks that run with no workspace: `ucnb --local run examples/notebooks/first-look.ipynb`. The second also needs Python switched on. |
| [jobs-repo/](jobs-repo) | A repository of scheduled jobs as a team would keep it: job files by domain, their SQL and notebooks, and the platform file. |

## Configs

| File | For |
|---|---|
| [one-workspace.toml](config/one-workspace.toml) | The smallest useful config: one workspace, one catalog. |
| [two-workspaces.toml](config/two-workspaces.toml) | Prod beside UAT in one query. |
| [sources.toml](config/sources.toml) | Data outside Unity Catalog: an S3 folder, an API and a PostgreSQL database, with their secrets kept elsewhere. |
| [jobs.toml](config/jobs.toml) | A job container: a workspace, a run history and the model behind Ask. |
| [hub.toml](config/hub.toml) | `ucnb hub` on ECS behind an AWS load balancer, notebooks in a bucket. |

The full list of settings, with comments, is `ucnb --example-config`.

## Trying the jobs repository

```zsh
ucnb jobs check --root examples/jobs-repo
```

```zsh
ucnb jobs graph --root examples/jobs-repo
```

`ucnb jobs plan --root examples/jobs-repo` needs AWS credentials and the
resources named in `infra/platform.yaml`; change those names to yours first.
