# A repository of jobs

How a team keeps its scheduled ucnb jobs in Git.

```
jobs/<domain>/<job>.yaml   one file per job; give each domain its own code owners
sql/  notebooks/           what the jobs run
infra/platform.yaml        where jobs run; owned by the platform team
```

```mermaid
graph LR
  j0["risk/exposure"]
  j2 --> j0
  j1["risk/report"]
  j0 --> j1
  j2["trading/positions"]
```

- `trading/positions` builds a table every weekday morning.
- `risk/exposure` reads that table, so it must list `trading/positions`
  under `needs`: `ucnb jobs check` fails the pull request if it does not.
  At run time it waits for that morning's `trading/positions` to succeed.
- `risk/report` reads both, and needs only `risk/exposure`, which already
  waits for the other.

In CI, on every pull request:

```zsh
ucnb jobs check
```

After merging, to make the scheduler match:

```zsh
ucnb jobs apply
```
