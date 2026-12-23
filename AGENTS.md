# Working on ucnb

ucnb is a single Rust binary: a local notebook server (and job runner) that
queries Databricks Unity Catalog with an embedded DuckDB. Read
[README.md](README.md) for what it does, [PLAN.md](PLAN.md) for phases and
the test plan, and [docs/adr/](docs/adr/README.md) for why it is built
this way.

## Layout

| Path | What lives there |
|---|---|
| `src/config.rs` | TOML config and its validation |
| `src/auth.rs` | Sign-in through `community-databricks-core`; token refresh decision |
| `src/engine.rs` | DuckDB: run, cancel, export, read-only guard, catalog browsing |
| `src/extensions.rs`, `build.rs` | Embedded DuckDB extensions |
| `src/sql.rs` | Statement splitting, quoting, the drag-and-drop query builder |
| `src/ipynb.rs` | `.ipynb` read/write; validation of cell settings |
| `src/dbx.rs` | Databricks REST: notebooks, Ask, Genie |
| `src/job.rs`, `src/main.rs` | Job mode and the command line |
| `src/server.rs` | HTTP API, request guard, embedded UI |
| `ui/` | Plain HTML/JS, no build step; `ui/lib.mjs` is the pure, tested part |
| `tests/` | `http.rs`, `cli.rs` (cargo); `e2e*.mjs` (browser and stand-in workspaces) |
| `docs/adr/` | Architecture decision records |

Skills for common tasks are in `.claude/skills/`.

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
   always read-only.
5. Notebook files are untrusted. Nothing from a file is rendered as HTML
   (the UI only uses `textContent` through `h()`/`put()`), and cell
   settings pass through `ipynb::sanitize_meta`.
6. Anything interpolated into SQL is quoted with `quote_ident` /
   `quote_lit` or validated against a closed set first.
7. Identifiers from a server response that go into a URL path are
   validated before use.

## Things learned the hard way

- DuckDB will not attach a catalog as `main`, `temp`, `system` or
  `memory`; config requires a `prefix` for those.
- An attached Unity Catalog keeps the token it was attached with, so
  catalogs are re-attached when a token rotates.
- An all-NULL Arrow column has no validity bitmap: use `logical_nulls()`.
- `sum()` of an integer column is a 128-bit value; Parquet stores it as a
  double.
- `element.append(cond && node)` prints "false": always use `put()`.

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
- Bump the version in `Cargo.toml` for a user-visible change.
