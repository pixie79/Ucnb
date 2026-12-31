# Jobs: running without the web page

`ucnb sql`, `run`, `ask` and `genie` run one thing and exit. There is no
server and no browser, and any failure is a non-zero exit code. A
workspace that cannot sign in is an error, not a warning.

Next steps: [job files](job-files.md) to keep jobs in Git,
[scheduling](scheduling.md) to run them on AWS, and
[run history](run-history.md) to see how they went.

## The four commands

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
ucnb ask "How many orders per sport last week?" --table main.sales.orders
```

```zsh
ucnb genie "What was total stake by sport last week?" --workspace prod
```

| Command | What it does | Good to know |
|---|---|---|
| `sql` | Runs SQL given on the line or with `--file`. | `--out` takes `.csv`, `.parquet` or `.json` and writes the whole result. |
| `run` | Runs a notebook's SQL cells in order and stops at the first failure. | Text and Genie cells are skipped and counted. Python cells too, unless you add `--python` (see [Python cells](python.md)). `--out-dir` saves each cell's result. |
| `ask` | Puts one question to the `[ai]` model about the tables named with `--table catalog.schema.table`. | Repeat `--table` for more tables; quote a part that has a dot in it. The model is sent the question and column names and types, never rows. Its SQL always runs read-only. `--sql-only` prints the SQL and runs nothing. |
| `genie` | Asks a configured Genie space one question (one warehouse query). | It only signs in and attaches no catalogs, so it starts fast. `--space <name>` picks the space when there is more than one. |

`ask` and `genie` print rows to the terminal or `--out`, and their words
and SQL to standard error, so the output can be piped.

## Options for any job

| Option | Environment | Meaning |
|---|---|---|
| `--workspace <names>` | `UCNB_WORKSPACE` | Use only these workspaces from the config (repeat, or separate with commas). Works for the notebook server too. |
| `--param name=value` | | Read in SQL as `getvariable('name')`. Repeatable. |
| `--write` | | Allow statements that change data. Build and Ask cells stay read-only. |
| `--job <name>` | `UCNB_JOB` | Name the run. It ends with one JSON line on standard error, and leaves a [run record](run-history.md) if `[history]` is configured. |
| `--needs <jobs>` | | Wait first for these jobs to have succeeded (see [job files](job-files.md#jobs-that-depend-on-each-other)). |
| `--timeout <seconds>` | `UCNB_TIMEOUT` | Stop when the time is up. |
| `--memory-limit <size>` | `UCNB_MEMORY_LIMIT` | Cap DuckDB's memory, such as `800MB` or `3GB`. What can spill to disk does. Works for the notebook server too. |

## How a job ends

| Exit code | `status` | Meaning |
|---|---|---|
| 0 | `ok` | Done. |
| 124 | `timeout` | `--timeout` passed. |
| 125 | `out_of_memory` | A query did not fit in `--memory-limit`, with DuckDB's own error. |
| 1 | `error` | Anything else; the reason is on standard error. |

With `--job`, the last line on standard error is:

```json
{"peak_memory_mb":310,"seconds":4.2,"status":"ok","ucnb_job":"daily"}
```

A failure adds a `message`. Peak memory is reported on Linux. With
`--importance critical` (scheduled jobs are given their job file's) the
line also carries `"importance":"critical"`, for
[alerts](scheduling.md#alerts).
