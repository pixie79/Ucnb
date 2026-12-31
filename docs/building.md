# Building and releasing

Build from source, offline builds, releases, tests and the dependency rules.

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
