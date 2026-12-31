# Working on ucnb

ucnb is a single Rust binary: a local notebook server (and job runner) that
queries Databricks Unity Catalog with an embedded DuckDB. Read
[README.md](README.md) for what it is, [docs/](docs/README.md) for what
each part does, [PLAN.md](PLAN.md) for phases and
the test plan, and [docs/adr/](docs/adr/README.md) for why it is built
this way.

## Layout

| Path | What lives there |
|---|---|
| `src/config.rs` | TOML config and its validation |
| `src/auth.rs` | Sign-in through `community-databricks-core`, including its browser flow; token refresh decision |
| `src/engine.rs` | DuckDB: run, cancel, export, read-only guard, catalog browsing |
| `src/extensions.rs`, `build.rs` | Embedded DuckDB extensions |
| `src/sql.rs` | Statement splitting, quoting, the drag-and-drop query builder |
| `src/ipynb.rs` | `.ipynb` read/write; validation of cell settings |
| `src/dbx.rs` | Databricks REST: notebooks, Ask, Genie |
| `src/sources.rs` | External sources: secret references, secret stores, scoped DuckDB secrets |
| `src/archive.rs` | `zip://` and `tar://`: partial downloads, safe unpacking, SQL rewriting |
| `src/python.rs`, `src/runner.py` | Python cells: the uv environment, the Python process and its protocol |
| `src/spark.py` | The PySpark-style `spark` (SQLFrame): SQL only, and only through `ucnb.sql()` |
| `src/udf.rs` | Rust functions callable from SQL |
| `src/job.rs`, `src/main.rs` | Job mode and the command line; the job status line and exit codes |
| `src/jobs.rs` | Job files (`jobs/<domain>/<job>.yaml`): reading and checking them |
| `src/hub.rs` | `ucnb hub`: one ucnb per signed-in person, started on demand, stopped when idle |
| `src/store.rs` | A bucket over the S3 API, and the hub's notebooks in one: a folder per person |
| `src/history.rs` | Run history: a record per named run, and `ucnb jobs fold` into daily Parquet |
| `src/lineage.rs` | The tables a run's SQL read and wrote, taken from each statement's text |
| `src/ecs.rs`, `src/alb.rs` | The hub's AWS edges: sessions as ECS tasks; checking a load balancer's signed sign-in token |
| `src/schedule.rs` | `ucnb jobs plan` / `apply`: EventBridge Scheduler made to match the job files; `infra/platform.yaml` |
| `src/timezones.txt` | Time zone names, written by `scripts/timezones.py` |
| `src/lambda.rs`, `docker/` | AWS Lambda's runtime loop; the arm64 container image |
| `src/server.rs` | HTTP API, request guard, embedded UI |
| `ui/` | Plain HTML/JS, no build step; `ui/lib.mjs` is the pure, tested part |
| `scripts/check-cooldown.py`, `cooldown.toml`, `deny.toml` | Dependency rules |
| `tests/` | `http.rs`, `cli.rs`, `sources.rs` (cargo); `e2e*.mjs` (browser and stand-in workspaces) |
| `docs/` | The documentation, a page per area; `README.md` only says what ucnb is and links here |
| `docs/adr/` | Architecture decision records |
| `examples/` | Configs, notebooks and a repository of job files, all tried by `tests/examples.rs` |

Skills for common tasks are in `.claude/skills/`: for using ucnb
(`ucnb-query`, `ucnb-jobs`, `ucnb-sources`) and for working on it
(`build-and-test`, `adr`, `dependencies`, `offline-release`,
`live-checklist`).

## Rules that must not be broken

These are security properties with tests behind them. Change one only with
a new ADR.

1. The server binds `127.0.0.1` only, rejects non-loopback `Host` headers,
   and requires the session token on every `/api/*` route.
2. Databricks tokens stay in memory. Never log them, return them, write
   them to a notebook or put them in a persistent DuckDB secret. Errors
   that could contain one go through `sql::scrub`.
3. Each workspace has its own DuckDB secret. A token is only ever sent to
   its own workspace, and never to a storage or result link.
4. Read-only mode is enforced by DuckDB's parser (`Engine::check_select`),
   on the exact text that is then executed. Build, Ask and Genie cells are
   always read-only. Ask sends a model the question, table and column
   names, and a planning error from `Engine::dry_run`: never rows, so the
   model's SQL is planned, not run, when it is checked.
5. Notebook files are untrusted. Nothing from a file is rendered as HTML
   (the UI only uses `textContent` through `h()`/`put()`; Markdown is
   parsed into blocks by `ui/lib.mjs` and built the same way), cell
   settings pass through `ipynb::sanitize_meta` and a kept result through
   `ipynb::sanitize_output`. Rows are written into a notebook only when
   the notebook's `keep_outputs` is on.
6. Anything interpolated into SQL is quoted with `quote_ident` /
   `quote_lit` or validated against a closed set first.
7. Identifiers from a server response that go into a URL path are
   validated before use.
8. A source's credential is fetched from its secret store at run time and
   goes only into a temporary DuckDB secret limited to that source's
   `scope`. Config holds where the credential is kept, never the value;
   `/api/status` returns neither. Errors pass through the source's
   `sensitive` list before they are shown.
9. With `network.mode = "enforce"`, start-up fails if the allowlist cannot
   be switched on. Allow rules are whole hosts, buckets or absolute
   folders only. Anything ucnb fetches itself for SQL (archives) checks
   the same list in Rust.
10. A member of an archive is only ever written under the engine's
    private folder: names go through `archive::safe`, sizes are counted
    as written, and a credential is only used for an archive inside its
    source's scope. Scopes always end in `/`. Archive downloads never
    follow redirects and never accept more bytes than they asked for.
    Each query unpacks into its own folder, removed when the query ends.
11. Python cells run unsandboxed, so: off unless `python.enabled`; a kernel
    only starts on a request carrying the user's consent; never together
    with the network allowlist; Python's environment is cleared; and
    `/py/sql` accepts only the running kernel's own token, is read-only
    and refuses a truncated result. `/py/table` takes the same token and
    only ever creates a table in local memory (`memory.main`), from a
    file in the kernel's own folder under a name ucnb has checked.
    `/py/sqldf` hands over only the owning notebook's last SQL result.
    `/py/preview` is for results that are only displayed: it may cut at
    `max_rows` and says when it has; nothing computes from it.
    Every `/py/*` call goes through `python_call`, so ending Python
    cancels it.

## Dependencies

Checked in CI (`supply-chain` job) and by `scripts/check-cooldown.py`.

1. **48-hour cool-down.** `Cargo.lock` may only name crate versions that
   were published at least 48 hours ago. After `cargo add` or
   `cargo update`, run `python3 scripts/check-cooldown.py`; if it fails,
   `python3 scripts/check-cooldown.py --pin` moves each too-new crate
   back to its newest version that is old enough.
2. **No yanked versions.** A yanked crate version fails the build
   (`check-cooldown.py` and `cargo deny`). Move off it; do not wait.
3. **Exceptions are written down.** Our own crates (`own` in
   `cooldown.toml`) skip the cool-down. Anything else, such as a security
   fix that cannot wait 48 hours, needs an `[[exception]]` in
   `cooldown.toml` with a reason and an expiry date.
4. `Cargo.lock` is committed and CI builds with it. crates.io is the only
   source; licences must be on the allow-list in `deny.toml`.
5. If ucnb is ever published: yank a release only when it is unsafe to
   use (a security or data-loss bug), publish the fix first, and never
   yank just to tidy up.

## Things learned the hard way

- DuckDB will not attach a catalog as `main`, `temp`, `system` or
  `memory`; config requires a `prefix` for those.
- An attached Unity Catalog keeps the token it was attached with, so
  catalogs are re-attached when a token rotates.
- An all-NULL Arrow column has no validity bitmap: use `logical_nulls()`.
- `sum()` of an integer column is a 128-bit value; Parquet stores it as a
  double.
- `element.append(cond && node)` prints "false": always use `put()`.
- A test that runs ucnb against stand-in servers in the same Node process
  must not use `spawnSync`: it stops the stand-ins answering.
- After `enable_external_access = false`, an extension that is already
  loaded can be loaded again, but a first `LOAD` or any `INSTALL` fails:
  `Engine::enforce` loads everything first.
- `cargo add` writes the newest version as the minimum, which `--pin`
  cannot go below: lower the version in `Cargo.toml` by hand first.
- DuckDB's `allowed_directories` matches a URL as text, so
  `https://host/ok/../other` passes a `https://host/ok/` rule. Only trust
  it per host or per bucket.

## Conventions

- Smallest change that fully solves the task; no speculative options.
- New logic gets a test. Run the full set in the `build-and-test` skill
  before saying something works, and say plainly what was not tested.
- A limit taken on purpose gets a comment: `shortcut: <limit>, <when to
  upgrade>`.
- Shell snippets in docs must paste into zsh: no `# comment` on the same
  line as a command.
- An architectural choice gets an ADR (see the `adr` skill). Update
  PLAN.md when a phase changes state.
- A user-visible change is written up in the page for its area under
  `docs/`, not in `README.md`. If it changes what people would copy,
  update `examples/` too.
- Bump the version in `Cargo.toml` for a user-visible change.
