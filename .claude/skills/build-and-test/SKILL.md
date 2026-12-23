---
name: build-and-test
description: Build ucnb and run every automated check (cargo tests, lint, UI logic tests, browser and stand-in workspace tests). Use before claiming a change works, or when asked to build, test or verify ucnb.
---

# Build and test ucnb

Run these from the repository root. All of them must pass before a change
is called done.

## 1. Rust

```zsh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

`cargo build` links a prebuilt DuckDB that the build downloads. If that
download is blocked, either point at a local copy:

```zsh
export DUCKDB_LIB_DIR=/path/to/dir/with/libduckdb
export DUCKDB_DOWNLOAD_LIB=0
export LD_LIBRARY_PATH=$DUCKDB_LIB_DIR
```

or compile DuckDB in (slow, about half an hour on two cores):

```zsh
cargo test --features bundled
```

## 2. UI logic

```zsh
node --test ui/lib.test.mjs
```

## 3. Browser tests

These need Playwright and Chrome (`CHROME=/path/to/chrome` if it is not
on the default path).

Start a local server with writes allowed, then pass the printed link:

```zsh
target/debug/ucnb --local --config tests/e2e.toml
```

```zsh
UCNB_URL='<printed link>' node tests/e2e.mjs
```

The Genie test starts ucnb and a stand-in Genie space itself:

```zsh
UCNB_BIN=target/debug/ucnb node tests/e2e-genie.mjs
```

## 4. Unity Catalog through the real extension

`tests/e2e-uc.mjs` drives two stand-in workspaces through DuckDB's real
`unity_catalog` extension. It needs a build with embedded extensions (see
the `offline-release` skill) and prints "skipped" otherwise.

```zsh
UCNB_BIN=target/release/ucnb node tests/e2e-uc.mjs
```

`tests/e2e-sources.mjs` reads external sources (a token-protected API and
a signed S3-compatible store) through the real `httpfs` extension. Same
build needed.

```zsh
UCNB_BIN=target/release/ucnb node tests/e2e-sources.mjs
```

Python cells, with a real Python from uv (skipped if uv is missing):

```zsh
UCNB_BIN=target/debug/ucnb node tests/e2e-python.mjs
```

## 5. Dependencies

```zsh
python3 scripts/check-cooldown.py
```

```zsh
cargo deny check
```

## Reporting

State which of the four groups ran and passed. Anything touching auth,
attach, credential vending or storage is only proven by group 4 plus the
live checklist; say so if those did not run.
