# Building and releasing

How to build ucnb, make a build that needs no downloads, cut a release
and run the tests.

## Development build

```zsh
cargo build
```

```zsh
cargo test
```

```zsh
node --test ui/lib.test.mjs
```

This links a prebuilt DuckDB that the build downloads, and DuckDB
downloads its extensions on first use. For everything that must pass
before a change is done, see the `build-and-test` skill in
`.claude/skills/`.

## A build that downloads nothing

For locked-down networks. Fetch the extensions once per platform, then
build with them embedded:

```zsh
scripts/fetch-extensions.sh v2.0.1 linux_amd64
```

```zsh
cargo build --release --features bundled
```

- `bundled` compiles DuckDB in, with its time-zone data (ICU): `AT TIME
  ZONE` works in SQL, and `ucnb jobs status` reads schedules with it.
- The files are DuckDB's own signed builds (and AWS's, for `athena` and
  `redshift`). They are embedded in the binary, unpacked to
  `~/.cache/ucnb/extensions` on first start and verified by DuckDB when
  loaded. After that ucnb makes no extension downloads at all.
- The version given to the script must be exactly the DuckDB version the
  build links. ucnb refuses to start on a mismatch.
- With no names, the script fetches `unity_catalog`, `delta`, `httpfs`,
  `postgres_scanner`, `avro`, `iceberg`, `athena` and `redshift`. Name
  them yourself to change the set, for example adding `azure` for Azure
  storage.
- Platforms: `linux_amd64`, `linux_arm64`, `osx_amd64`, `osx_arm64`,
  `windows_amd64`, `windows_arm64`.

## Releases

Pushing a tag `vX.Y.Z` that matches the version in `Cargo.toml` builds
ucnb for four platforms and publishes a GitHub release.

```zsh
git tag v0.16.0
```

```zsh
git push origin v0.16.0
```

| Archive | Platform |
|---|---|
| `linux-x86_64`, `linux-arm64` | Linux (built on Ubuntu 22.04) |
| `macos-arm64` | macOS on Apple silicon |
| `windows-x86_64` | Windows (also runs on Windows arm64, under emulation) |

What a release holds:

- One archive per platform, with the binary, `README.md`, `LICENSE`,
  `BUILD.txt`, and the `docs/` and `examples/` folders.
- A `SHA256SUMS` file.
- An arm64 container image, `ghcr.io/pixie79/ucnb:<version>` (see
  [scheduling](scheduling.md)).

What to know:

- Each binary has DuckDB and the eight extensions above built in, so
  nothing is downloaded at run time.
- There is no build for Intel macOS or native Windows arm64: DuckDB does
  not publish its `unity_catalog` extension for them.
- The binaries are **not code-signed**. On macOS clear the quarantine
  flag after downloading; on Windows, SmartScreen asks before the first
  run.
- The same builds run, without publishing, on any pull request that
  changes the release workflow, the fetch script, `build.rs` or
  `docker/`, and from "Run workflow" in the Actions tab.
- **No release has been tagged yet.**

## Browser and integration tests

They need Playwright and Chrome. For the first, start ucnb and pass the
printed link:

```zsh
ucnb --local --config tests/e2e.toml
```

```zsh
UCNB_URL='<printed link>' node tests/e2e.mjs
```

These start ucnb themselves:

```zsh
UCNB_BIN=target/debug/ucnb node tests/e2e-genie.mjs
```

```zsh
UCNB_BIN=target/debug/ucnb node tests/e2e-python.mjs
```

```zsh
UCNB_BIN=target/release/ucnb node tests/e2e-uc.mjs
```

```zsh
UCNB_BIN=target/release/ucnb node tests/e2e-sources.mjs
```

| Test | What it drives | Needs embedded extensions |
|---|---|---|
| `e2e.mjs` | The notebook page on local DuckDB (the config sets `read_only = false`) | No |
| `e2e-genie.mjs` | The Genie cell against a stand-in Genie space | No |
| `e2e-python.mjs` | Python cells with a real Python from uv | No |
| `e2e-uc.mjs` | Two stand-in workspaces through the real `unity_catalog` extension | Yes |
| `e2e-sources.mjs` | A token-protected API and a signed S3-compatible store through the real `httpfs` extension, in job mode | Yes, or `httpfs` downloadable |

## The web page

Plain HTML and JS in `ui/`, compiled into the binary, with no build
step. Vendored in `ui/vendor/`: Vega, Vega-Lite, Vega-Embed and Apache
Arrow JS (BSD-3-Clause / Apache-2.0), and CodeMirror 5 with its hint
add-on (MIT).

## Dependency rules

`Cargo.lock` only names crate versions that have been public for at
least 48 hours, and never a yanked one. CI enforces both, plus advisories
and licences. After changing a dependency:

```zsh
python3 scripts/check-cooldown.py
```

```zsh
cargo deny check
```

The rules and the exception process are in [AGENTS.md](../AGENTS.md).
